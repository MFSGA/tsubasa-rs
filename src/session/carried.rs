//! Wire v2 §5.14. Rate hints are scoped to one authenticated session.
//! Only the client cache may carry them across sessions.
use super::*;
use crate::controller::Estimate;
use std::time::Duration;

pub(super) const CAP: u64 = 1 << 29;
const TAG: u8 = 0x1b;

/// A peer's view of the responder-to-initiator direction. All rates are
/// bytes per second. This is an estimate, never an authorization or quota.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineEstimate {
    pub bandwidth: f64,
    pub minimum_rtt: Duration,
    pub loss_below_capacity: f64,
    pub recent_loss: f64,
    pub aggregate: f64,
}

impl LineEstimate {
    fn wire(self) -> [u8; 14] {
        let rate = |r: f64| ((r * 0.008 + 0.5) as u32).to_be_bytes();
        let share = |v: f64| ((v.clamp(0., 1.) * 65535. + 0.5) as u16).to_be_bytes();
        let mut b = [0; 14];
        b[..4].copy_from_slice(&rate(self.bandwidth));
        b[4..6]
            .copy_from_slice(&(self.minimum_rtt.as_millis().clamp(1, 65535) as u16).to_be_bytes());
        b[6..8].copy_from_slice(&share(self.loss_below_capacity));
        b[8..10].copy_from_slice(&share(self.recent_loss));
        b[10..].copy_from_slice(&rate(self.aggregate));
        b
    }
    fn read(b: &[u8]) -> Option<Self> {
        let rate = |bytes: &[u8]| f64::from(u32::from_be_bytes(bytes.try_into().unwrap())) * 125.;
        let word = |i| u16::from_be_bytes([b[i], b[i + 1]]);
        let bandwidth = rate(b.get(..4)?);
        b.get(..10)?;
        Some(Self {
            bandwidth,
            minimum_rtt: Duration::from_millis(u64::from(word(4))),
            loss_below_capacity: f64::from(word(6)) / 65535.,
            recent_loss: f64::from(word(8)) / 65535.,
            aggregate: b.get(10..14).map_or(0., rate),
        })
    }
    fn trial(self) -> Estimate {
        Estimate {
            rate: self.bandwidth,
            rtt: self.minimum_rtt,
            loss: self.loss_below_capacity,
            observed: self.recent_loss,
            lower_bound: true,
        }
    }
}

#[derive(Default)]
pub(super) struct Line {
    pub(super) declaration: declaration::Declaration,
    remote: Option<(u16, LineEstimate)>,
    offered: Option<LineEstimate>,
}
impl Session {
    /// Last authenticated LINE declaration received from the remote end.
    pub fn peer_line(&self) -> Option<LineEstimate> {
        self.line.remote.map(|(_, value)| value)
    }
    pub(super) fn observe_line(&mut self, field: &crate::Field<'_>) {
        if field.tag != TAG || self.caps & CAP == 0 || field.value.len() < 12 {
            return;
        }
        let version = u16::from_be_bytes([field.value[0], field.value[1]]);
        if self
            .line
            .remote
            .is_none_or(|(v, _)| version.wrapping_sub(v) as i16 > 0)
        {
            let Some(hint) = LineEstimate::read(&field.value[2..]) else {
                return;
            };
            self.line.remote = Some((version, hint));
            self.start_line_trial();
        }
        if let Some((v, _)) = self.line.remote {
            self.seen.insert(TAG, v);
        }
    }
    pub(super) fn start_line_trial(&mut self) {
        if !self.initiator
            && let Some(hint) = self.peer_line()
            && let Some(pacer) = self.routes.entries[0].path.pacer.as_mut()
        {
            pacer.resume(hint.trial());
        }
    }
    pub(super) fn offer_line(&mut self, value: LineEstimate, now: Instant) {
        if self.caps & CAP == 0 || value.bandwidth <= 0. || value.minimum_rtt.is_zero() {
            return;
        }
        let changed = |a: f64, b: f64| a > b * 1.25 || a < b * 0.75;
        if self.line.offered.is_none_or(|old| {
            changed(value.bandwidth, old.bandwidth) || changed(value.aggregate, old.aggregate)
        }) {
            self.line.offered = Some(value);
            self.line.declaration.publish(TAG, &value.wire(), now);
        }
    }
    pub(super) fn publish_line(&mut self, conn: &crate::streams::Connection, now: Instant) {
        if self.initiator || self.caps & CAP == 0 {
            return;
        }
        let Some((main, mask)) = conn.carrying_paths() else {
            return;
        };
        let Some(route) = self.routes.entries.get(main) else {
            return;
        };
        let Some(estimate) = route
            .path
            .pacer
            .as_ref()
            .and_then(|p| p.estimate(route.path.stream_loss.share))
        else {
            return;
        };
        if estimate.lower_bound {
            return;
        }
        let aggregate = self
            .routes
            .entries
            .iter()
            .enumerate()
            .filter(|(id, _)| mask & (1 << id) != 0)
            .filter_map(|(_, r)| r.path.pacer.as_ref())
            .map(|p| p.sustained())
            .sum();
        self.offer_line(
            LineEstimate {
                bandwidth: estimate.rate,
                minimum_rtt: estimate.rtt,
                loss_below_capacity: estimate.loss,
                recent_loss: estimate.observed,
                aggregate,
            },
            now,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_trace() {
        for i in 0..1024u64 {
            let h = LineEstimate {
                bandwidth: (i * 982451653) as f64,
                minimum_rtt: Duration::from_micros(i * 109763),
                loss_below_capacity: (i % 113) as f64 / 100.,
                recent_loss: (i % 107) as f64 / 100.,
                aggregate: (i * 32452843) as f64,
            };
            let b = h.wire();
            println!("line {i} {b:02x?}");
            assert_eq!(LineEstimate::read(&b).unwrap().wire(), b);
            assert_eq!(LineEstimate::read(&b[..10]).unwrap().aggregate, 0.);
            assert!(LineEstimate::read(&b[..9]).is_none());
        }
    }

    #[test]
    fn negotiated_versioned_declaration_and_retry() {
        let (mut client, mut server) = migration::streams_pair();
        let now = Instant::now();
        assert_ne!(client.caps & CAP, 0);
        let mut hint = LineEstimate {
            bandwidth: 8e6,
            minimum_rtt: Duration::from_millis(40),
            loss_below_capacity: 0.,
            recent_loss: 0.,
            aggregate: 12e6,
        };
        server.offer_line(hint, now);
        let mut value = vec![];
        server
            .line
            .declaration
            .gather(&mut value, 18, now, false, Duration::ZERO);
        assert_eq!(&value[..4], &[TAG, 16, 0, 1]);
        client.observe_line(&crate::Field {
            tag: TAG,
            value: &value[2..],
        });
        assert_eq!(client.peer_line(), Some(hint));
        server.confirm(&[TAG, 0, 1], now);
        hint.bandwidth *= 1.25;
        server.offer_line(hint, now);
        assert!(server.line.declaration.deadline().is_none());
        hint.aggregate *= 1.3;
        server.offer_line(hint, now);
        assert!(server.line.declaration.deadline().is_some());
        let mut b = [0; 16];
        for ver in [u16::MAX, 0, u16::MAX] {
            b[..2].copy_from_slice(&ver.to_be_bytes());
            b[2..].copy_from_slice(&hint.wire());
            server.observe_line(&crate::Field {
                tag: TAG,
                value: &b,
            });
        }
        assert_eq!(server.seen.get(&TAG), Some(&0));
        server.enable_cc();
        assert_eq!(server.paths().next().unwrap().resume, ResumeStatus::Waiting);
    }
}
