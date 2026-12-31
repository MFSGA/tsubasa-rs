//! Repeat delivery counters when the sender could otherwise wait through
//! a loss of the last report. An entire reliable stripe gets three reports.
use super::*;

#[derive(Default)]
pub(in crate::streams) struct Repeated {
    whole: u8,
    remaining: u8,
    news: bool,
    again: bool,
    pub(in crate::streams) queued: bool,
}

fn times(loss: f64) -> u8 {
    let mut miss = loss;
    let mut count = 1;
    while count < 16 && miss > 0.03 {
        miss *= loss;
        count += 1;
    }
    count
}

impl Repeated {
    pub(super) fn received(&mut self) -> bool {
        self.news = true;
        if self.again && self.whole == 0 {
            self.again = false;
            true
        } else {
            false
        }
    }
    fn sent(&mut self, now: Instant, loss: f64, trip: Duration) -> Option<Instant> {
        if std::mem::take(&mut self.news) {
            self.remaining = self.remaining.max(times(loss));
        }
        self.whole = self.whole.saturating_sub(1);
        self.remaining = self.remaining.saturating_sub(1);
        self.again = self.whole > 0 || self.remaining > 0;
        let ms = Duration::from_millis;
        self.again.then(|| now + (trip / 16).clamp(ms(2), ms(20)))
    }
}
impl Feedback {
    pub(in crate::streams) fn complete(&mut self, now: Instant, brief: bool, rebuilt: bool) {
        if !brief {
            self.repeated.whole = 3;
        }
        if !brief || rebuilt {
            self.due = Some(now);
            self.repeated.news = true;
        }
    }
}
impl Connection {
    pub(crate) fn repeat_report(&self) -> bool {
        let r = &self.feedback.repeated;
        r.again && !r.news
    }
    pub(in crate::streams) fn report_sent(&mut self, now: Instant, expanded: bool) {
        self.feedback.clear(now, expanded);
        if self.clock.budget.is_some() {
            let loss = self
                .encoder
                .policy
                .loss
                .feedback_loss(self.arrivals.history());
            let trip = self.trip();
            if self.repeat_report() {
                self.encoder.stats.repeated_reports += 1;
            }
            self.feedback.due = self.feedback.repeated.sent(now, loss, trip);
        }
    }
}

#[test]
fn repeat_trace() {
    let t = Instant::now();
    for i in 0..128u64 {
        let mut feedback = Feedback::default();
        let mut loss = policy::Loss::default();
        let trip = Duration::from_micros(1 + i * 4237);
        let history = if i % 3 == 0 {
            let passed = 1 + i * 7;
            (passed * i / 128, passed)
        } else {
            if i % 5 != 0 {
                loss.remember(i as f64 / 128.);
            }
            (0, 0)
        };
        for j in 0..32 {
            if (i + j) % 13 == 0 {
                feedback.complete(t, false, false);
            }
            if j % 9 == 0 {
                feedback.repeated.received();
            }
            let r = &mut feedback.repeated;
            let due = r.sent(t, loss.feedback_loss(history), trip);
            let delay = due.map_or(0, |d| (d - t).as_micros());
            println!(
                "report {i} {j} {} {} {} {delay}",
                r.whole, r.remaining, r.again
            );
        }
    }
}

#[test]
fn final_ack_retries_are_spaced_and_cancel_when_ordinary_traffic_returns() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut c = Connection::new(4, true);
    c.set_send_budget(SendBudget {
        window: 65536,
        bytes_per_second: 5e6,
        overhead: 30,
        srtt: ms(80),
        variation: ms(1),
        probing_rtt: false,
    })
    .unwrap();
    c.feedback.complete(t, false, true);
    c.report_sent(t, false);
    assert_eq!(c.feedback.due, Some(t + ms(5)));
    assert!(c.repeat_report());
    c.report_sent(t + ms(5), false);
    assert_eq!(c.feedback.due, Some(t + ms(10)));
    c.report_sent(t + ms(10), false);
    assert_eq!(c.feedback.due, None);
    assert_eq!(c.coding_stats().repeated_reports, 2);
    c.feedback.complete(t, true, false);
    assert_eq!(c.feedback.due, None);
    c.encoder.policy.loss.remember(0.3);
    c.feedback.received(t, true, true);
    c.report_sent(t, false);
    assert!(c.repeat_report());
    c.feedback.received(t + ms(2), false, true);
    assert!(!c.repeat_report());
    assert_eq!(c.feedback.due, Some(t + ms(7)));
}
