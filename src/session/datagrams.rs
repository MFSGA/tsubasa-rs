//! One ordinary UDP pacer across the active path set. The socket owner
//! can service control traffic and the receive side during pacing waits.
use super::*;
use std::{collections::VecDeque, time::Duration};

const MAX_WAIT: Duration = Duration::from_millis(50);
const QUEUE: usize = 256;

#[derive(Debug, Default, Clone, Copy)]
pub struct DatagramStats {
    /// Application writes emitted through the ordinary paced UDP path.
    pub emitted: u64,
    pub payload_bytes: u64,
    /// Includes tunnel envelopes, fragmentation and synchronous repairs.
    pub wire_bytes: u64,
    /// Writes held by pacing, including those over the maximum delay.
    pub held: u64,
    pub dropped: u64,
    pub pending: usize,
}

#[derive(Default)]
struct Credit {
    tokens: f64,
    at: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Wait {
    rate: f64,
    until: Instant,
}
enum Plan {
    Send,
    Hold(Wait),
    Drop,
}
impl Credit {
    fn plan(&mut self, now: Instant, rate: f64, n: usize) -> Plan {
        if rate <= 0. {
            return Plan::Send;
        }
        let elapsed = now
            .saturating_duration_since(self.at.replace(now).unwrap_or(now))
            .as_secs_f64();
        let depth = (0.002 * rate).min(65536.).max(n as f64);
        self.tokens = (self.tokens + elapsed * rate).min(depth);
        if self.tokens >= n as f64 {
            self.tokens -= n as f64;
            return Plan::Send;
        }
        let duration = Duration::from_nanos(((n as f64 - self.tokens) / rate * 1e9) as u64);
        if duration > MAX_WAIT {
            return Plan::Drop;
        }
        Plan::Hold(Wait {
            rate,
            until: now + duration,
        })
    }
    fn release(&mut self, now: Instant, rate: f64, n: usize) {
        let elapsed = now.saturating_duration_since(self.at.replace(now).unwrap_or(now));
        self.tokens += rate * elapsed.as_secs_f64() - n as f64;
    }
    fn spend(&mut self, payload: usize, wire: usize) {
        self.tokens -= wire.saturating_sub(payload) as f64;
    }
}

struct Write {
    seq: u32,
    body: Vec<u8>,
    at: Instant,
}
#[derive(Default)]
pub(super) struct Outgoing {
    credit: Credit,
    queue: VecDeque<Write>,
    parked: Option<(Wait, usize)>,
    pub wire: u64,
    stats: DatagramStats,
}

impl Outgoing {
    pub fn begin(&mut self, now: Instant) {
        self.credit.at.get_or_insert(now);
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.parked
            .map(|(wait, _)| wait.until)
            .or_else(|| self.queue.front().map(|m| m.at))
    }
    pub fn push(&mut self, seq: u32, data: &[u8], now: Instant) {
        if self.queue.len() >= QUEUE {
            self.stats.dropped += 1;
            return;
        }
        self.queue.push_back(Write {
            seq,
            body: data.to_vec(),
            at: now,
        });
    }
}

impl Session {
    /// Ordinary UDP with CC only. Separate from Streams coding counters.
    pub fn datagram_stats(&self) -> DatagramStats {
        DatagramStats {
            pending: self.outgoing.queue.len(),
            ..self.outgoing.stats
        }
    }
    fn offer_udp(&mut self, id: usize, now: Instant) -> f64 {
        let mut sum = Some(0.);
        for (i, r) in self.routes.entries.iter_mut().enumerate() {
            if (i == id || r.open && r.active)
                && let Some(p) = &mut r.path.pacer
            {
                p.datagram_offer(r.path.srtt, now);
                sum = sum.zip(p.udp_rate(r.path.srtt)).map(|(a, b)| a + b);
            }
        }
        sum.unwrap_or_default()
    }
    fn held_udp(&mut self, id: usize, now: Instant) {
        for (i, r) in self.routes.entries.iter_mut().enumerate() {
            if (i == id || r.open && r.active)
                && let Some(p) = &mut r.path.pacer
            {
                p.held(now);
            }
        }
    }
    pub(super) fn flush_datagrams(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        while let Some(next) = self.outgoing.queue.front() {
            let n = next.body.len();
            let now = Instant::now();
            let id = if let Some((wait, id)) = self.outgoing.parked {
                if now < wait.until {
                    break;
                }
                self.outgoing.parked = None;
                self.outgoing.credit.release(now, wait.rate, n);
                self.held_udp(id, now);
                let r = &self.routes.entries[id];
                if r.open && r.active && !r.silent(now) {
                    id
                } else {
                    self.routes.pick(now)
                }
            } else {
                let id = self.routes.pick(now);
                self.refresh_mss();
                let rate = self.offer_udp(id, now);
                match self.outgoing.credit.plan(now, rate, n) {
                    Plan::Hold(wait) => {
                        self.outgoing.stats.held += 1;
                        self.outgoing.parked = Some((wait, id));
                        if wait.until > now {
                            break;
                        }
                        continue;
                    }
                    Plan::Drop => {
                        self.held_udp(id, now);
                        self.outgoing.queue.pop_front();
                        self.outgoing.stats.dropped += 1;
                        self.outgoing.stats.held += 1;
                        continue;
                    }
                    Plan::Send => id,
                }
            };
            let m = self.outgoing.queue.pop_front().unwrap();
            let before = self.outgoing.wire;
            let res = self.emit(&mut routes::Burst::single(sock, peer), m.seq, &m.body, id);
            let wire = self.outgoing.wire - before;
            self.outgoing.credit.spend(n, wire as usize);
            self.outgoing.stats.wire_bytes += wire;
            res?;
            self.outgoing.stats.emitted += 1;
            self.outgoing.stats.payload_bytes += n as u64;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credit_trace() {
        let mut now = Instant::now();
        let mut c = Credit {
            at: Some(now),
            tokens: 0.,
        };
        for i in 0..1024 {
            let rate = [0., 19_300., 72_580., 541_190., 1.5e6, 13e6, 200e6, 5e6][i % 8];
            let n = [0, 1, 75, 588, 1174, 1400, 4901, 65507, 32768][(i / 8) % 9];
            now += Duration::from_nanos((i * 1254937 % 4500000) as u64);
            let mut held = false;
            let mut drop = false;
            let mut delay = 0;
            match c.plan(now, rate, n) {
                Plan::Hold(w) => {
                    held = true;
                    delay = (w.until - now).as_nanos();
                    now = w.until;
                    c.release(now, rate, n);
                }
                Plan::Drop => {
                    held = true;
                    drop = true
                }
                Plan::Send => {}
            }
            if !drop {
                c.spend(n, n + 22 + i * 159 % 1632);
            }
            println!(
                "pace {i} {held} {drop} {delay} {}",
                (c.tokens * 1000.).round() as i64
            );
        }
    }

    #[test]
    fn cap_pending_writes_and_repay_wire_cost_once() {
        let now = Instant::now();
        let mut queue = Outgoing::default();
        queue.begin(now);
        for seq in 0..300 {
            queue.push(seq, &[1; 12], now);
        }
        assert_eq!(queue.stats.dropped, 44);
        assert_eq!(queue.queue.len(), QUEUE);
        assert_eq!(queue.queue.front().unwrap().seq, 0);
        assert_eq!(queue.deadline(), Some(now));

        let c = &mut queue.credit;
        assert!(matches!(c.plan(now, 1000., 51), Plan::Drop));
        let Plan::Hold(w) = c.plan(now, 1000., 50) else {
            panic!()
        };
        assert_eq!(w.until, now + MAX_WAIT);
        c.release(w.until, w.rate, 50);
        c.spend(50, 66);
        let Plan::Hold(w2) = c.plan(w.until, 1000., 9) else {
            panic!()
        };
        assert_eq!(w2.until, w.until + MAX_WAIT / 2);
        c.release(w2.until, w2.rate, 9);
        assert_eq!(c.tokens, 0.);
    }
}
