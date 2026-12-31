//! TALLY settles a contiguous prefix across paths. This is different
//! from a tunnel counter, which can release an individual path early.
use super::*;

#[derive(Default)]
pub(in crate::streams) struct Listed {
    // Packet numbers increase by one for each newly encoded packet.
    first: u64,
    records: VecDeque<(u8, u16)>,
    bytes: usize,
}
impl Listed {
    pub fn sent(&mut self, pn: u64, path: usize, n: usize) {
        // Starting a packet clock after unclocked transmissions can leave a
        // gap. The old records predate the new delivery estimates.
        if self.records.is_empty() || self.first + self.records.len() as u64 != pn {
            self.records.clear();
            self.bytes = 0;
            self.first = pn;
        }
        if self.records.len() >= RECEIVE_SPAN as usize {
            self.release();
        }
        self.records.push_back((path as u8, n as u16));
        self.bytes += n;
    }
    fn release(&mut self) {
        self.bytes -= self.records.pop_front().unwrap().1 as usize;
        self.first += 1;
    }
    pub fn settle(&mut self, past: u64, ways: &[u64; crate::auth::PATHS]) {
        while let Some(&(lane, _)) = self.records.front() {
            if self.first >= past.max(ways[lane as usize]) {
                break;
            }
            self.release();
        }
    }
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Clone, Copy)]
pub(in crate::streams) enum Service {
    Ordinary,
    Prompt,
    Brief(usize),
}

impl Service {
    // Brief traffic may borrow less than eight milliseconds of pacing
    // time but gets only one window of its own. Prompt stream traffic
    // may use two regular windows except in ProbeRTT.
    pub(super) fn admits(self, flight: usize, size: usize, b: SendBudget) -> bool {
        let window = if matches!(self, Self::Prompt) && !b.probing_rtt {
            b.window.saturating_mul(2)
        } else {
            b.window
        };
        let sent = if let Self::Brief(n) = self { n } else { flight };
        sent.saturating_add(size + b.overhead) <= window
    }
    pub(super) fn paced(self, delay: Duration) -> bool {
        delay <= 2 * QUANTUM || matches!(self, Self::Brief(_)) && delay < stripe::brief::SPAN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flight_trace() {
        let mut q = Listed::default();
        let mut ways = [0; crate::auth::PATHS];
        for i in 1u64..=512 {
            let lane = ((i * 7 / 3) % 3) as usize;
            q.sent(i, lane, (80 + i * 123 % 1250) as usize);
            ways[lane] = ways[lane].max(i.saturating_sub(i * 17 % 24));
            let settled = i.saturating_sub(27);
            let next = i.saturating_sub(5 + i % 35);
            q.settle(settled.max(next), &ways);
            println!("prefix {i} {}", q.bytes());
        }

        for i in 0..512 {
            let mut c = Clock {
                budget: Some(SendBudget {
                    bytes_per_second: 1e6,
                    window: 5200,
                    overhead: 37,
                    srtt: Duration::from_millis(25),
                    variation: Duration::ZERO,
                    probing_rtt: false,
                }),
                ..Default::default()
            };
            let now = Instant::now();
            c.ticks[0].bytes = i * 119 % 12500;
            c.ticks[0].next = Some(
                now + Duration::from_micros([0, 2000, 2001, 4555, 7999, 8000, 8001, 10420][i % 8]),
            );
            let brief = Service::Brief(i * 223 % 7100);
            println!("allow {i} {}", c.open(now, 1300, brief));
        }
    }

    #[test]
    fn a_slow_data_path_does_not_consume_the_brief_window() {
        let mut c = Connection::new(13, true);
        let now = Instant::now();
        let b = SendBudget {
            window: 3600,
            bytes_per_second: 500000.,
            overhead: 35,
            srtt: Duration::from_millis(30),
            variation: Duration::ZERO,
            probing_rtt: false,
        };
        c.set_send_budget(b).unwrap();
        c.encoder.policy.compact = true;
        let id = c.open_udp("echo").unwrap();
        let open = c.poll_transmit(now).unwrap();
        assert_eq!(c.unsettled_bytes(), open.len());
        c.clock.ticks[0].bytes = 10000;
        c.clock.ticks[0].next = Some(now + Duration::from_millis(5));
        for _ in 0..12 {
            c.send_datagram_at(id, &[9; 1000], now).unwrap();
        }
        let p = c.poll_transmit(now).unwrap();
        assert_eq!(c.datagram_flight(), p.len() + b.overhead);
        assert_eq!(c.unsettled_bytes(), open.len() + p.len());
        assert!(c.poll_transmit(now).is_some());
        assert!(c.poll_transmit(now).is_none());
        let mut peer = Connection::new(13, false);
        peer.receive_at(&open, now).unwrap();
        peer.receive_at(&p, now).unwrap();
        c.receive_at(&peer.poll_transmit(now).unwrap(), now)
            .unwrap();
        assert!(c.datagram_flight() < 2 * (p.len() + b.overhead));
        assert!(c.unsettled_bytes() < open.len() + p.len() * 2);
        assert!(c.poll_transmit(now + Duration::from_millis(3)).is_some());
    }
}
