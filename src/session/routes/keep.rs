//! Select a path for periodic UDP traffic using the most recent inbound
//! data and the time since the last outbound data or keepalive.
use super::*;

/// Result of one periodic check for a connected UDP initiator.
#[derive(Debug, Clone, Copy)]
pub struct KeepOpen {
    /// The path that carried a keepalive, if a transmission was due.
    pub sent_on: Option<u8>,
    /// Delay until the caller should check again.
    pub again: Duration,
}

impl Routes {
    pub(in crate::session) fn received_on(&mut self, id: usize, now: Instant) {
        self.entries[id].data_at = Some(now);
        self.activity(now, true);
    }
    fn nearest(&self, ids: &[usize]) -> usize {
        let trip = |i: usize| {
            let d = self.entries[i].path.minimum;
            if d.is_zero() {
                Duration::from_secs(3600)
            } else {
                d
            }
        };
        let mut best = ids[0];
        for &i in ids {
            if self.entries[i].watch.last_send > self.entries[best].watch.last_send {
                best = i;
            }
        }
        for &i in ids {
            if trip(i) + Duration::from_millis(5) < trip(best) {
                best = i;
            }
        }
        best
    }
    fn keep(&mut self, now: Instant, every: Duration) -> KeepOpen {
        let mut ways = Vec::new();
        if let Some(latest) = self.entries.iter().filter_map(|r| r.data_at).max() {
            for (id, r) in self.entries.iter().enumerate() {
                if r.data_at
                    .is_some_and(|t| latest.duration_since(t) < Duration::from_secs(2))
                    && r.open
                    && !r.silent(now)
                {
                    ways.push(id);
                }
            }
        }
        if ways.len() > 1 && self.compact {
            let best = self.nearest(&ways);
            ways.clear();
            ways.push(best);
        }
        if ways.is_empty() {
            ways.push(self.pick(now));
        }
        let mut next = KeepOpen {
            sent_on: None,
            again: every,
        };
        for id in ways {
            let quiet = self.entries[id]
                .watch
                .last_send
                .map_or(Duration::MAX, |t| now.duration_since(t));
            if quiet < every {
                next.again = next.again.min(every - quiet);
            } else if next.sent_on.is_none() {
                next.sent_on = Some(id as u8);
            } else {
                next.again = next.again.min((every / 8).max(Duration::from_nanos(1)));
            }
        }
        next
    }
}
impl Session {
    /// Maintain an idle mapping on a connected wire socket. Invoke after
    /// the first interval and then after each returned delay. Receiving
    /// data or sending a delivery report does not reset the send timer.
    /// This is independent of the keepalive within a Streams connection.
    pub fn keep_open(&mut self, socket: &UdpSocket, every: Duration) -> R<KeepOpen> {
        if every.is_zero() {
            return Err("empty keepalive interval".into());
        }
        let now = Instant::now();
        let next = self.routes.keep(now, every);
        if let Some(id) = next.sent_on {
            for route in &mut self.routes.entries {
                route.path.rest(now);
            }
            self.send_on(usize::from(id), socket, socket.peer_addr()?, vec![0x43])?;
        }
        Ok(next)
    }
}

#[test]
fn keep_trace() {
    let now = Instant::now();
    let ms = Duration::from_millis;
    for short in [false, true] {
        let mut r = Routes::new(false, short);
        r.entries.resize_with(4, Default::default);
        for i in 0..4 {
            r.entries[i].open = true;
            r.entries[i].path.minimum = ms([25, 20, 14, 0][i]);
        }
        for n in 0..1024 {
            for (i, p) in r.entries.iter_mut().enumerate() {
                let age = if i == 0 {
                    0
                } else {
                    [0, 1, 1999, 2000, 2001, 4000][(n * 13 + i * 7 + n / 11) % 6]
                };
                let sent = (n * 47 + i * 91 + n / 7) % 601;
                p.watch.last_send = Some(now - ms(sent as u64));
                p.data_at = Some(now - ms(age));
                p.watch.simulate(
                    now - ms(100),
                    u32::from(i > 0 && (n * (i + 3) / 17) % 7 == 1),
                    1,
                    ms(20),
                );
            }
            let plan = r.keep(now, ms(250));
            println!(
                "beat {short} {n} {} {}",
                plan.sent_on.map_or(-1, i32::from),
                plan.again.as_micros()
            );
        }
    }
}

#[test]
fn keep_only_accounts_for_the_outgoing_clock() {
    let now = Instant::now();
    let period = Duration::from_secs(1);
    let mut r = Routes::new(false, true);
    r.entries[0].watch.last_send = Some(now);
    r.received_on(0, now + period);
    assert_eq!(r.keep(now + period, period).sent_on, Some(0));
    r.entries[0].watch.last_send = Some(now + period);
    let next = r.keep(now + period + period / 2, period);
    assert_eq!(next.sent_on, None);
    assert_eq!(next.again, period / 2);
    r.entries[0].data_at = None;
    assert_eq!(r.keep(now + period * 2, period).sent_on, Some(0));
}
