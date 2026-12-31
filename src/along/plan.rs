//! Sliding-window repair cost and the time to await the next source.
use super::{Line, Outgoing, enough, reach};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    pub share: f64,
    reads: f64,
}
impl Budget {
    pub fn requested(count: usize, span: usize) -> Self {
        Self {
            share: count as f64 / span as f64,
            reads: 32.,
        }
    }
    pub fn final_burst(mut self, count: usize, span: usize) -> Self {
        self.share += count as f64 / span.max(1) as f64;
        self
    }
    pub fn header(self, k: usize, available: usize) -> u16 {
        let mut code = 1;
        while code < 63 && reach(code) < k && reach(code + 1) <= available {
            code += 1;
        }
        let mut cost = self.share * reach(code).saturating_sub(32) as f64;
        let mut thin = 0;
        while cost > self.reads && thin < 7 {
            cost *= 0.5;
            thin += 1;
        }
        code << 10 | thin << 7
    }
}

impl Outgoing {
    pub(super) fn spacing(&mut self, now: Instant) -> Duration {
        let max_gap = Duration::from_millis(25);
        let gap = self.history.back().map_or(max_gap, |last| {
            now.saturating_duration_since(last.at).min(max_gap)
        });
        self.gap = gap.max(self.gap - self.gap / 16);
        if self.gap >= Duration::from_millis(8) {
            Duration::from_millis(2)
        } else {
            (self.gap * 5 / 4).clamp(Duration::from_millis(2), Duration::from_millis(8))
        }
    }
    pub(super) fn size(&mut self, now: Instant) {
        let soon = self.soon.count(&self.history, self.next) as f64;
        self.run = soon.max(self.run * (1. - 1. / (2. * self.run + 8.)));
        if self.sized.is_some_and(|(at, n)| {
            now.saturating_duration_since(at) < Duration::from_millis(1) && self.run < n * 1.125
        }) {
            return;
        }
        self.sized = Some((now, self.run));
        let sure = self
            .run
            .max(self.sure.count(&self.history, self.next) as f64);
        let Line {
            loss: p,
            clump: c,
            full,
        } = self.weather.estimate();
        let quota = |n: f64, target: f64, max: f64| enough(p, c, n, (n * target).min(max)) / n;
        let mut share = quota(self.run, 0.002, 0.02).max(quota(sure, 0.0001, 0.001));
        if self.run > 16. && !full {
            share = share.max(enough(p / c, 1., 16., 0.01) / 16.);
        }
        self.budget = Budget {
            share: share.min(1f64.max(16. / self.run).max(2. * p / (1. - p))),
            reads: (800. / self.run).min(32.),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_trace() {
        let mut now = Instant::now();
        let mut tx = Outgoing::default();
        for i in 0..8192u64 {
            // Fill the entire send history, then hit exact window boundaries.
            let us = match i {
                0..1024 => [1, 20, 43, 182, 744, 1430, 2300, 5700][i as usize / 128] + i * 17 % 41,
                1024..6144 => 1,
                _ => [8000, 0, 32000, 20000, 40000, 60000, 1, 2000][i as usize % 8],
            };
            now += Duration::from_micros(us);
            tx.push(vec![1, 0, 0, 0, 0, 0, 0], now).unwrap();
            let b = tx.budget;
            println!(
                "plan {i} {} {} {} {}",
                (tx.close.unwrap() - now).as_nanos(),
                (tx.run * 1e6).round() as i64,
                (b.share * 1e8).round() as i64,
                (b.reads * 1e6).round() as i64
            );
            let most = (i + 1).min(super::super::KEEP) as usize;
            let k = 1 + i as usize * 1011 % most;
            let b = Budget {
                share: (i * 113 % 2201) as f64 / 1000.,
                reads: (i * 7 % 321) as f64 / 10.,
            };
            println!("thin {i} {}", b.header(k, most));
        }
    }
}
