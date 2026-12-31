//! A rate learned on an earlier session is a starting hypothesis. Test it
//! for one measured round trip and account for just that interval's sends.
use super::*;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResumeStatus {
    #[default]
    Fresh,
    Waiting,
    Trial,
    Validating,
    DifferentRtt,
    BelowInitial,
    Validated,
    Retreated,
}

#[derive(Default, Copy, Clone)]
pub(crate) struct Estimate {
    pub rate: f64,
    pub rtt: Duration,
    pub loss: f64,
    pub observed: f64,
    pub lower_bound: bool,
}

#[derive(Default)]
pub(super) struct Resume {
    pub status: ResumeStatus,
    hint: Estimate,
    start: Option<Instant>,
    interval: Duration,
    sent: u64,
    delivered: f64,
    lost: f64,
    worst: Duration,
    handshake: Duration,
    first_delivery: Option<(u64, u64)>,
    filled_at: Option<f64>,
}

impl Controller {
    pub fn estimate(&self, observed: f64) -> Option<Estimate> {
        let rate = self.bandwidth();
        (rate > 0. && !self.min_rtt.is_zero()).then(|| Estimate {
            rate,
            rtt: self.min_rtt,
            loss: self.random_loss().unwrap_or_default(),
            observed,
            lower_bound: !self.filled,
        })
    }
    pub fn resume_status(&self) -> ResumeStatus {
        self.resume.status
    }
    pub fn seed_resume(&mut self, trip: Duration) {
        self.resume.handshake = trip;
    }
    pub fn remember(&mut self, hint: Estimate) {
        if self.resume.status == ResumeStatus::Fresh && hint.rate > 0. && !hint.rtt.is_zero() {
            self.resume.hint = hint;
            self.resume.status = ResumeStatus::Waiting;
        }
    }
    pub(super) fn holding(&self) -> bool {
        matches!(
            self.resume.status,
            ResumeStatus::Trial | ResumeStatus::Validating
        )
    }
    pub(super) fn has_resume_ceiling(&self) -> bool {
        self.resume.filled_at.is_some()
    }
    pub(super) fn reached_previous_rate(&self) -> bool {
        self.resume
            .filled_at
            .is_some_and(|limit| self.bandwidth() >= limit)
    }
    pub fn datagram_offer(&mut self, now: Instant, held: bool) {
        if held {
            self.offer(now, self.first() as usize + 1);
        } else if self.resume.status == ResumeStatus::Trial {
            self.offer(now, 0);
        }
    }
    pub fn offer(&mut self, now: Instant, bytes: usize) {
        match self.resume.status {
            ResumeStatus::Waiting if bytes > self.first() as usize => {
                let prior = self.resume.hint;
                let rtt = if self.min_rtt.is_zero() {
                    self.resume.handshake
                } else {
                    self.min_rtt
                };
                if rtt.is_zero() {
                    return;
                }
                if rtt.saturating_mul(2) < prior.rtt || rtt > prior.rtt.saturating_mul(2) {
                    self.resume.status = ResumeStatus::DifferentRtt;
                    return;
                }
                let trial = prior.rate * 0.75;
                if prior.lower_bound && trial * rtt.as_secs_f64() < self.first() {
                    self.resume.status = ResumeStatus::BelowInitial;
                    return;
                }
                self.min_rtt = rtt;
                self.record_rate(trial);
                self.seed_loss(prior.loss);
                self.mode = Mode::Startup;
                self.resume.start = Some(now);
                self.resume.interval = rtt;
                self.resume.status = ResumeStatus::Trial;
            }
            ResumeStatus::Trial if self.resume.sent == 0 => {
                self.resume.start = Some(now);
                self.resume.interval = self.min_rtt;
            }
            ResumeStatus::Trial
                if self
                    .resume
                    .start
                    .is_some_and(|s| now.duration_since(s) >= self.resume.interval) =>
            {
                self.resume.status = ResumeStatus::Validating;
                self.evaluate();
            }
            _ => {}
        }
    }
    pub fn trial_packet(&mut self, bytes: u64) -> bool {
        if self.resume.status != ResumeStatus::Trial {
            return false;
        }
        self.resume.sent += bytes;
        true
    }
    fn queued(&self) -> bool {
        !self.min_rtt.is_zero()
            && self.resume.worst > self.min_rtt + self.min_rtt / 2 + Duration::from_millis(10)
    }
    // Use the receiver clock. ACK compression on the return path should
    // not mask a slow forward path during a trial.
    pub fn resume_report(&mut self, rtt: Duration, bytes: u64, received_us: u64) {
        if !self.holding() {
            return;
        }
        self.resume.worst = self.resume.worst.max(rtt);
        let &(from, at) = &*self
            .resume
            .first_delivery
            .get_or_insert((bytes, received_us));
        let took = Duration::from_micros(received_us.saturating_sub(at));
        if self.queued() && took > self.min_rtt / 4 && bytes >= from {
            let rate = (bytes - from) as f64 / took.as_secs_f64();
            if rate < self.bandwidth() / 1.25 {
                self.rates.clear();
                self.record_rate(rate);
                self.filled = true;
                self.resume.status = ResumeStatus::Retreated;
            }
        }
    }
    pub fn settle(&mut self, bytes: u64, loss: f64) {
        if bytes != 0 && self.holding() {
            self.resume.delivered += bytes as f64 * (1. - loss);
            self.resume.lost += bytes as f64 * loss;
            self.evaluate();
        }
    }
    pub fn interrupt_resume(&mut self) {
        if self.holding() {
            self.retreat(self.bandwidth() * 0.5);
        }
    }
    fn restart(&mut self) {
        self.mode = Mode::Startup;
        self.flat = 0;
        self.growth = 0.;
        self.inflated = 0;
    }
    fn retreat(&mut self, rate: f64) {
        self.restart();
        self.rates.clear();
        if rate > 0. {
            self.record_rate(rate);
        }
        self.filled = false;
        self.resume.filled_at = None;
        self.resume.status = ResumeStatus::Retreated;
    }
    fn evaluate(&mut self) {
        let r = &self.resume;
        if r.status != ResumeStatus::Validating
            || r.sent == 0
            || r.delivered + r.lost < r.sent as f64 - 0.5
        {
            return;
        }
        let normal = r.hint.loss.max(r.hint.observed);
        let overloaded =
            self.queued() || r.lost / (r.delivered + r.lost) > normal + 0.05f64.max(normal * 0.5);
        if overloaded {
            self.retreat(r.delivered * 0.5 / r.interval.max(self.min_rtt).as_secs_f64());
        } else {
            self.resume.filled_at = (!r.hint.lower_bound).then_some(r.hint.rate * 0.9);
            self.restart();
            self.resume.status = ResumeStatus::Validated;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_trace() {
        use ResumeStatus::*;
        let start = Instant::now();
        let mut case = 0;
        for rate in [2e6, 8e6] {
            for rtt in [19, 20, 40, 80, 81].map(Duration::from_millis) {
                for lower_bound in [false, true] {
                    for (loss, observed, miss, extra) in [
                        (0., 0., 0., 0),
                        (0., 0., 0.05, 0),
                        (0., 0., 0.051, 0),
                        (0., 0.2, 0.2, 0),
                        (0.2, 0., 0.32, 0),
                        (0., 0., 0., 1),
                        (0., 0., 0., 2),
                    ] {
                        let mut c = Controller::default();
                        c.remember(Estimate {
                            rate,
                            rtt: Duration::from_millis(40),
                            loss,
                            observed,
                            lower_bound,
                        });
                        let show = |step, c: &Controller| {
                            println!(
                                "resume {case} {step} {:?} {:.3} {} {:.0} {:.0}",
                                c.resume_status(),
                                c.gain(),
                                c.window(),
                                c.bandwidth(),
                                c.rate(rtt)
                            );
                        };
                        c.offer(start, 100000);
                        assert_eq!(c.resume_status(), Waiting);
                        c.min_rtt = rtt;
                        c.offer(start, FIRST as usize);
                        show(0, &c);
                        c.offer(start, FIRST as usize + 1);
                        show(1, &c);
                        let delayed = start + rtt * 3;
                        c.offer(delayed, 100000);
                        show(2, &c);
                        if c.trial_packet(100000) {
                            let q = rtt + rtt / 2 + Duration::from_millis(9 + extra);
                            c.resume_report(q, 40_000, rtt.as_micros() as u64);
                            c.settle(40000, miss);
                            c.offer(delayed + rtt, 0);
                            assert_eq!(c.resume_status(), Validating);
                            show(3, &c);
                            c.settle(60000, miss);
                            assert!(matches!(c.resume_status(), Validated | Retreated));
                            show(4, &c);
                        }
                        case += 1;
                    }
                }
            }
        }
        assert_eq!(case, 140);
    }

    #[test]
    fn use_handshake_before_first_ack_and_cap_a_growing_queue() {
        let mut c = Controller::default();
        let trip = Duration::from_millis(40);
        c.seed_resume(trip);
        c.remember(Estimate {
            rate: 8e6,
            rtt: trip,
            ..Default::default()
        });
        c.offer(Instant::now(), 100000);
        assert_eq!(c.bandwidth(), 6e6);
        assert_eq!(c.min_rtt, trip);
        c.resume_report(trip, 1000, 5000);
        c.resume_report(trip * 2, 2000, 15000);
        assert_eq!(c.resume_status(), ResumeStatus::Trial);
        c.resume_report(trip * 2, 21000, 25000);
        assert_eq!(c.resume_status(), ResumeStatus::Retreated);
        assert_eq!(c.bandwidth(), 1e6);
        assert!(c.filled());
    }

    #[test]
    fn a_silent_path_cannot_validate_a_handover() {
        for waiting in [false, true] {
            let at = Instant::now();
            let mut c = Controller {
                min_rtt: Duration::from_millis(37),
                ..Default::default()
            };
            c.remember(Estimate {
                rate: 12e6,
                rtt: c.min_rtt,
                ..Default::default()
            });
            c.offer(at, 128000);
            assert!(c.trial_packet(80000));
            if waiting {
                c.offer(at + c.min_rtt, 128000);
                assert_eq!(c.resume_status(), ResumeStatus::Validating);
            }
            let trial = c.bandwidth();
            c.interrupt_resume();
            c.settle(80000, 0.);
            assert_eq!(c.resume_status(), ResumeStatus::Retreated);
            assert_eq!(c.bandwidth(), trial * 0.5);
            c.interrupt_resume();
            assert_eq!(c.bandwidth(), trial * 0.5);
            assert!(!c.holding());
        }
    }

    #[test]
    fn complete_early_and_end_startup_only_at_a_known_ceiling() {
        for lower_bound in [false, true] {
            let now = Instant::now();
            let mut c = Controller {
                min_rtt: Duration::from_millis(40),
                ..Default::default()
            };
            c.remember(Estimate {
                rate: 8e6,
                rtt: c.min_rtt,
                lower_bound,
                ..Default::default()
            });
            c.offer(now, 50000);
            c.trial_packet(75000);
            c.settle(75000, 0.);
            assert_eq!(c.resume_status(), ResumeStatus::Trial);
            c.offer(now + c.min_rtt, 0);
            assert_eq!(c.resume_status(), ResumeStatus::Validated);
            c.record_rate(7_199_999.);
            assert!(!c.reached_previous_rate());
            c.record_rate(7_200_000.);
            assert_eq!(c.reached_previous_rate(), !lower_bound);
        }
    }
}
