//! Request periodic delivery counters, retry the version until acknowledged,
//! and let data carry the declaration if there is room before its deadline.
use super::*;
use std::time::Duration;

const FIELD: u8 = 0x17;
const MEASURE: u32 = 20_000;
const WATCH: u32 = 250_000;

#[derive(Default)]
pub(super) struct Request {
    pub(super) declaration: declaration::Declaration,
    micros: u32,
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
        self.micros = micros;
        self.declaration.publish(FIELD, &micros.to_be_bytes(), now);
    }
    pub(super) fn on_data(&mut self, now: Instant) {
        if self.deferred {
            self.arm(true, false, now);
        }
    }
    pub(super) fn period(&self) -> Duration {
        Duration::from_micros(self.micros.into())
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.declaration.deadline()
    }
    pub(super) fn confirmed(&self) -> bool {
        self.micros != 0 && self.deadline().is_none()
    }
    pub(super) fn worth(since: Duration, period: Duration, bytes: u64) -> bool {
        !period.is_zero()
            && since >= period
            && (bytes >= 3200 || since >= Duration::from_millis(250))
    }
}

#[cfg(test)]
mod tests {
    use super::declaration::RIDE;
    use super::*;
    #[test]
    fn sliding_repairs_request_frequent_reports_on_first_send_without_pacing() {
        let (client, server) = migration::streams_pair();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = sock.local_addr().unwrap();
        for mut sender in [client, server] {
            sender.reports.arm(true, false, Instant::now());
            assert!(sender.routes.entries[0].path.pacer.is_none());
            sender.send_to(&sock, peer, 0, b"plain").unwrap();
            assert_eq!(sender.reports.period(), Duration::from_millis(250));
            sender.along = Some(Default::default());
            sender.send_to(&sock, peer, 1, b"protected").unwrap();
            assert_eq!(sender.reports.period(), Duration::from_millis(20));
            sender.send_to(&sock, peer, 2, b"again").unwrap();
            sender.reports.declaration.seen(
                &[FIELD, 0, 2],
                Instant::now(),
                &mut Duration::default(),
            );
            assert!(sender.reports.confirmed());
        }
    }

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
        req.declaration
            .gather(&mut Vec::new(), 100, t, true, Duration::from_millis(7));
        assert_eq!(req.deadline(), Some(t + Duration::from_millis(20)));
        req.arm(false, true, t);
        req.declaration
            .seen(ack.value.try_into().unwrap(), t, &mut Duration::default());
        assert!(!req.confirmed());
        let mut now = t;
        for k in 0..9 {
            let mut bytes = Vec::new();
            req.declaration
                .gather(&mut bytes, 100, now, true, Duration::from_millis(40));
            assert_eq!(bytes, [FIELD, 6, 0, 2, 0, 0, 78, 32]);
            assert_eq!(
                req.deadline(),
                Some(now + Duration::from_millis(80 << k.min(6)))
            );
            now = req.deadline().unwrap();
        }
        req.declaration
            .seen(&[FIELD, 0, 2], now, &mut Duration::default());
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
            r.arm(true, true, now);
            let mut now = now;
            for i in 1..=12 {
                r.declaration
                    .gather(&mut Vec::new(), 100, now, true, Duration::from_micros(us));
                println!(
                    "again {us} {i} {}",
                    r.deadline().unwrap().duration_since(now).as_micros()
                );
                now = r.deadline().unwrap();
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
