//! Request periodic delivery counters, retry the version until acknowledged,
//! and let data carry the declaration if there is room before its deadline.
use super::*;
use std::time::Duration;

const FIELD: u8 = 0x17;
const MEASURE: u32 = 20_000;
const WATCH: u32 = 250_000;
const RIDE: Duration = Duration::from_millis(5);

#[derive(Default)]
pub(super) struct Request {
    version: u16,
    micros: u32,
    attempts: u32,
    next: Option<Instant>,
    deferred: bool,
}
impl Request {
    pub(super) fn arm(&mut self, initiator: bool, measuring: bool, now: Instant) {
        if !initiator && !measuring {
            self.deferred = self.micros == 0;
            return;
        }
        let micros = if measuring { MEASURE } else { WATCH };
        if self.micros != 0 && micros >= self.micros {
            return;
        }
        self.deferred = false;
        self.version = self.version.wrapping_add(1);
        self.micros = micros;
        self.attempts = 0;
        self.next = Some(now + RIDE);
    }
    pub(super) fn period(&self) -> Duration {
        Duration::from_micros(self.micros.into())
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next
    }
    pub(super) fn confirmed(&self) -> bool {
        self.micros != 0 && self.next.is_none()
    }
    pub(super) fn observe(&mut self, field: &crate::Field<'_>) {
        if field.tag == 2
            && field
                .value
                .as_chunks::<3>()
                .0
                .iter()
                .any(|v| v[0] == FIELD && v[1..] == self.version.to_be_bytes())
        {
            self.next = None;
        }
    }
    fn bytes(&self) -> [u8; 6] {
        let [a, b] = self.version.to_be_bytes();
        let [c, d, e, f] = self.micros.to_be_bytes();
        [a, b, c, d, e, f]
    }
    pub(super) fn worth(since: Duration, period: Duration, bytes: u64) -> bool {
        !period.is_zero()
            && since >= period
            && (bytes >= 3200 || since >= Duration::from_millis(250))
    }
    fn sent(&mut self, now: Instant, rtt: Duration) {
        let wait = (rtt * 2).max(Duration::from_millis(20)) * (1 << self.attempts.min(6));
        self.next = Some(now + wait);
        self.attempts = self.attempts.saturating_add(1);
    }
}
impl Session {
    pub(super) fn ask_on_data(&mut self, id: usize, frame: &mut Vec<u8>, now: Instant) {
        if self.reports.deferred {
            self.reports.arm(true, false, now);
        }
        let Some(deadline) = self.reports.next else {
            return;
        };
        if self.reports.attempts != 0 && now < deadline {
            return;
        }
        let extra = if frame[0] & 128 == 0 { 10 } else { 8 };
        let shape = self.shape();
        let size = frame.len() + extra;
        if !shape.fits(size) || shape.padded(size) != size {
            return;
        }
        let mut length = 8;
        if extra == 8 {
            let at = frame.len() - 2;
            length += u16::from_be_bytes(frame[at..].try_into().unwrap());
            frame.truncate(at);
        }
        frame[0] |= 128;
        frame.extend([FIELD, 6]);
        frame.extend(self.reports.bytes());
        frame.extend(length.to_be_bytes());
        self.reports.sent(now, self.routes.entries[id].path.srtt);
    }
    pub(super) fn send_request(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        let now = Instant::now();
        if self.reports.next.is_none_or(|at| now < at) {
            return Ok(());
        }
        let id = self.routes.steady();
        let bytes = encode(&Packet {
            frame: Frame::Empty,
            report_requested: false,
            fields: vec![crate::Field {
                tag: FIELD,
                value: &self.reports.bytes(),
            }],
        })?;
        self.send_on(id, sock, peer, bytes)?;
        self.reports.sent(now, self.routes.entries[id].path.srtt);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versioned_frequency_only_accepts_the_corresponding_ack() {
        let mut req = Request::default();
        let t = Instant::now();
        req.arm(false, false, t);
        assert_eq!(req.deadline(), None);
        req.arm(true, false, t);
        assert_eq!(req.deadline(), Some(t + RIDE));
        let ack = crate::Field {
            tag: 2,
            value: &[FIELD, 0, 1],
        };
        req.sent(t, Duration::from_millis(7));
        assert_eq!(req.deadline(), Some(t + Duration::from_millis(20)));
        req.arm(false, true, t);
        req.observe(&ack);
        assert!(!req.confirmed());
        assert_eq!(req.bytes(), [0, 2, 0, 0, 78, 32]);
        for k in 0..9 {
            req.sent(t, Duration::from_millis(40));
            assert_eq!(
                req.deadline(),
                Some(t + Duration::from_millis(80 << k.min(6)))
            );
        }
        req.observe(&crate::Field {
            tag: 2,
            value: &[17, 0, 1, FIELD, 0, 2],
        });
        assert!(req.confirmed());
        req.arm(true, false, t);
        assert!(req.confirmed());
    }

    #[test]
    fn every_trace() {
        let now = Instant::now();
        for us in [
            0, 1, 8000, 9999, 10000, 10001, 20000, 40000, 500000, 2000000,
        ] {
            let mut r = Request::default();
            for i in 1..=12 {
                r.sent(now, Duration::from_micros(us));
                println!(
                    "again {us} {i} {}",
                    r.deadline().unwrap().duration_since(now).as_micros()
                );
            }
        }
        for period in [0, 1, 2000, 20000, 50000, 250000, 500000] {
            for elapsed in [0, 1, 1999, 2000, 19999, 20000, 249999, 250000, 500000] {
                for bytes in [0, 32, 1452, 3199, 3200, 3201, 6000] {
                    let tell = Request::worth(
                        Duration::from_micros(elapsed),
                        Duration::from_micros(period),
                        bytes,
                    );
                    println!("worth {period} {elapsed} {bytes} {tell}");
                }
            }
        }
    }
}
