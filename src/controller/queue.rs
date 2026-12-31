//! Distinguish a persistent queue trend from an isolated scheduling delay.
use super::*;

#[derive(Default)]
pub(super) struct Trend {
    range: Option<(Instant, Duration)>,
    low: [Option<Duration>; 3],
    mixed: bool,
    cut: Option<Instant>,
    mean: Duration,
    dev: Duration,
    pub(super) peak: Duration,
    pub(super) queued: bool,
}
impl Controller {
    pub(crate) fn gap(&mut self, delay: Duration) {
        let t = &mut self.trend;
        if t.mean.is_zero() {
            t.mean = delay;
            t.dev = delay / 2;
        } else {
            // Update by signed differences. A decreasing sample rounds
            // back toward the current estimate at nanosecond precision.
            fn smooth(value: Duration, sample: Duration, denom: u32) -> Duration {
                if value <= sample {
                    value + (sample - value) / denom
                } else {
                    value - (value - sample) / denom
                }
            }
            t.dev = smooth(t.dev, t.mean.abs_diff(delay), 4);
            t.mean = smooth(t.mean, delay, 8);
        }
    }
    pub(crate) fn keep(&self) -> Duration {
        self.trend.mean + 2 * self.trend.dev
    }
    pub(super) fn effective_gain(&self) -> f64 {
        let g = self.gain();
        if self.mode != Mode::ProbeBw
            || g != 1.
            || !self.trend.queued
            || self.ceiling.is_some()
            || self.min_rtt.is_zero()
        {
            return g;
        }
        g + (self.keep().saturating_sub(self.last_queue).as_secs_f64() / self.min_rtt.as_secs_f64())
            .min(0.25)
    }
    pub(super) fn sample_queue(&mut self, s: &Sample) {
        let Some(q) = s.queue else {
            return;
        };
        let t = &mut self.trend;
        if self.mode == Mode::ProbeBw && self.phase < 2 {
            t.peak = t.peak.max(q);
        }
        let Some((start, span)) = t.range else {
            return;
        };
        if !s.origin.cruised() {
            t.mixed = true;
            return;
        }
        if let Some(elapsed) = s.sent.checked_duration_since(start)
            && elapsed < span
        {
            let third = (3 * elapsed.as_nanos() / span.as_nanos()) as usize;
            t.low[third] = Some(t.low[third].unwrap_or(q).min(q));
        }
    }
    pub(super) fn judge_queue(&mut self, now: Instant) {
        let range = std::mem::replace(
            &mut self.trend.range,
            self.round_at.map(|at| (at, now.duration_since(at))),
        );
        let low = std::mem::take(&mut self.trend.low);
        let mixed = std::mem::take(&mut self.trend.mixed);
        let Some((start, span)) = range else {
            return;
        };
        if mixed
            || self.mode != Mode::ProbeBw
            || span.is_zero()
            || self.trend.cut.is_some_and(|at| start < at)
        {
            return;
        }
        let [Some(a), Some(b), Some(c)] = low else {
            return;
        };
        let k = self.keep();
        if a > b + k && b > c + k && self.phase >= 2 && self.assess.is_none() {
            self.begin_probe(now, self.last_queue);
            return;
        }
        let rise = b
            .max(k)
            .saturating_sub(a.max(k))
            .min(c.max(k).saturating_sub(b.max(k)));
        if !rise.is_zero() {
            let factor = 1. / (1. + 3. * rise.as_secs_f64() / span.as_secs_f64());
            for (_, bw) in &mut self.rates {
                *bw *= factor;
            }
            self.trend.cut = Some(now);
        }
    }
    pub(super) fn drained(&mut self) {
        self.trend.queued = self.trend.peak > self.keep();
        self.trend.peak = Duration::ZERO;
    }
}

#[test]
fn trends() {
    let now = Instant::now();
    for (i, values) in [[1, 3, 7], [8, 5, 1], [1, 12, 1], [1, 6, 7]]
        .into_iter()
        .enumerate()
    {
        let mut c = Controller {
            mode: Mode::ProbeBw,
            phase: 4,
            gain_delta: 0.25,
            ..Default::default()
        };
        c.rates.push_back((1, 1e6));
        c.trend.range = Some((now, Duration::from_millis(60)));
        c.trend.low = values.map(|ms| Some(Duration::from_millis(ms)));
        if i == 3 {
            c.gap(Duration::from_millis(4));
        }
        c.judge_queue(now + Duration::from_millis(70));
        println!("trend {i} {} {:.0}", c.phase, c.bandwidth());
        assert_eq!(c.phase, if i == 1 { 0 } else { 4 });
        assert_eq!(c.bandwidth().round(), if i == 0 { 909091. } else { 1e6 });
    }
}
