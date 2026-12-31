//! Sizing a stripe uses packet counts from the path. A missing source
//! costs one whole symbol or two half symbols, a missing repair always one.
use crate::chance::{at_least, binomial, unusual};

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Loss {
    pub share: f64,
    pub(crate) total: u64,
    pub(crate) missing: u64,
    seen: usize,
    mask: u64,
    filled: usize,
    reset: usize,
    runs: usize,
    run: usize,
    dropped: f64,
    mean: f64,
    variance: f64,
}

impl Loss {
    pub(super) fn sampled(&self) -> bool {
        self.seen >= 64
    }
    pub fn feedback_loss(self, history: (u64, u64)) -> f64 {
        self.or_reverse(history).estimate(true, false)
    }
    fn or_reverse(self, (missing, passed): (u64, u64)) -> Self {
        if self.seen == 0 && passed > 0 {
            Self {
                share: missing as f64 / passed as f64,
                seen: passed.min(512) as usize,
                ..Default::default()
            }
        } else {
            self
        }
    }
    pub fn remember(&mut self, p: f64) {
        if p > 0. && self.seen == 0 {
            self.seen = 64;
            self.share = p;
        }
    }

    pub fn sample(&mut self, total: usize, missing: usize) {
        if total == 0 || missing > total {
            return;
        }
        // The path has a bounded history. Never expand an untrusted counter
        // jump to an unbounded loop.
        if total > 4096 {
            return;
        }
        self.total = self.total.saturating_add(total as u64);
        self.missing = self.missing.saturating_add(missing as u64);
        for i in 0..total {
            let lost = (i + 1) * missing / total > i * missing / total;
            self.seen = (self.seen + 1).min(512);
            self.share += (f64::from(lost) - self.share) / self.seen as f64;
            self.mask = self.mask << 1 | u64::from(lost);
            self.filled = (self.filled + 1).min(64);
            if self.filled == 64 {
                let k = self.mask.count_ones() as usize;
                let p = self.share.clamp(1. / 512., 511. / 512.);
                if self.reset > 0 {
                    self.reset -= 1;
                    if self.reset == 0 {
                        self.share = k as f64 / 64.;
                        self.seen = 64;
                    }
                } else if self.seen > 64 && unusual(64, k, p) {
                    self.reset = 64;
                    self.seen = 64;
                    self.share = k as f64 / 64.;
                }
            }
        }
        let mut left = total;
        while left != 0 {
            let count = (64 - self.run).min(left);
            self.dropped += missing as f64 * count as f64 / total as f64;
            left -= count;
            self.run += count;
            if self.run == 64 {
                self.runs = (self.runs + 1).min(64);
                let step = 1. / self.runs as f64;
                let diff = self.dropped / 64. - self.mean;
                self.mean += step * diff;
                self.variance = (1. - step) * (self.variance + step * diff * diff);
                self.dropped = 0.;
                self.run = 0;
            }
        }
    }

    pub fn estimate(&self, margin: bool, critical: bool) -> f64 {
        let mut p = self.share;
        if margin && self.seen > 0 {
            p += (p * (1. - p) / self.seen as f64).max(0.).sqrt();
        }
        if critical && self.runs >= 4 {
            let noise = self.mean * (1. - self.mean) / 64.;
            p += 2. * (self.variance - noise).max(0.).sqrt();
        }
        p.clamp(0., 0.8)
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Policy {
    pub loss: Loss,
    pub reverse: (u64, u64),
    pub spell_loss: f64,
    pub bdp: usize,
    pub mss: usize,
    pub passed: usize,
    pub compact: bool,
    pub limited: bool,
    pub drops: usize,
    pub background: Option<f64>,
    pub burst_loss: Option<f64>,
}

impl Policy {
    pub(super) fn sizing(&self) -> Loss {
        self.loss.or_reverse(self.reverse)
    }
    pub fn group(&self) -> usize {
        (self.bdp / self.mss.max(1)).clamp(64, 256)
    }
    pub fn whole(&self, mtu: usize) -> bool {
        self.compact
            && self.loss.share > 0.005
            && self.passed >= mtu * 15 / 16
            && (self.drops == 0 || mtu < self.drops)
    }
    pub(super) fn probes(&self, cut: usize, critical: bool) -> usize {
        let p = self.sizing().estimate(true, critical);
        let confidence = if critical { 0.999 } else { 0.97 };
        (cut * 2..16)
            .find(|&n| at_least(n, cut, 1. - p) >= confidence)
            .unwrap_or(16)
    }
    pub(super) fn budget(&self, job: &Demand) -> usize {
        self.grant(job, None, false, 0)
    }
    pub(super) fn brief_budget(&self, job: &Demand, again: f64) -> usize {
        self.grant(job, Some(again), false, 0)
    }
    pub(super) fn brief_retry(&self, job: &Demand, again: f64) -> usize {
        self.grant(job, Some(again), true, 0)
    }
    pub(super) fn tail_budget(&self, job: &Demand, credit: usize, held: bool) -> usize {
        if held && !self.limited {
            // The sender still has bulk work. Use the lower confidence
            // threshold with the tail's conservative loss estimate.
            let p = self
                .sizing()
                .estimate(true, false)
                .min(self.background.unwrap_or(1.));
            return Self::symbols(job, None, credit, 0.5, p);
        }
        self.grant(job, None, false, credit)
    }
    fn grant(&self, job: &Demand, again: Option<f64>, reactive: bool, credit: usize) -> usize {
        let conf = if job.critical {
            0.999
        } else if (self.limited || job.need > 0) && again.is_none() || job.tail || reactive {
            0.97
        } else {
            0.5
        };
        let mut p = self.sizing().estimate(job.tail || job.small, job.critical);
        if job.critical {
            p = p.max(self.burst_loss.unwrap_or_default()).min(0.8);
        }
        if conf < 0.97 {
            p = p.min(self.background.unwrap_or(1.));
        }
        if again.is_some() {
            p = p.max(self.spell_loss);
        }
        Self::symbols(job, again, credit, conf, p)
    }
    fn symbols(job: &Demand, again: Option<f64>, credit: usize, conf: f64, p: f64) -> usize {
        // When the preceding packet was lost, use the reported conditional
        // probability. Keep the long-run incidence of a run unchanged.
        let q = again.unwrap_or_default().min(0.8).max(p);
        let covered = |prob: f64| {
            if job.need == 0 && q > 0. {
                1. - p / q * (1. - prob) >= conf
            } else {
                prob >= conf
            }
        };
        let p = q;
        let cap = 2 * job.cut * job.k + 8;
        if p == 0. {
            return job.need.min(cap);
        }
        let sources = binomial(if job.cut == 1 { 0 } else { job.flying }, p);
        let enough = |count: usize| {
            if count < job.need {
                return false;
            }
            if job.cut == 1 || job.flying == 0 {
                return covered(at_least(
                    count + job.flying,
                    (job.need + job.flying).saturating_sub(credit),
                    1. - p,
                ));
            }
            let mut received = binomial(count, 1. - p);
            for i in (0..count).rev() {
                received[i] += received[i + 1];
            }
            let prob = sources
                .iter()
                .enumerate()
                .take_while(|(lost, _)| job.need + lost * job.cut <= count + credit)
                .map(|(lost, chance)| {
                    chance * received[(job.need + lost * job.cut).saturating_sub(credit)]
                })
                .sum::<f64>();
            covered(prob)
        };
        if enough(0) {
            return 0;
        }
        let (mut lo, mut hi) = (1, cap);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if enough(mid) { hi = mid } else { lo = mid + 1 }
        }
        lo
    }
}

pub(super) struct Demand {
    pub k: usize,
    pub cut: usize,
    pub flying: usize,
    pub need: usize,
    pub tail: bool,
    pub small: bool,
    pub critical: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_trace() {
        for n in [1, 32, 63, 64, 65, 100, 128, 255, 256, 257, 400] {
            let p = Policy {
                bdp: n * 1400 + 12,
                mss: 1400,
                ..Default::default()
            };
            println!("group {n} {}", p.group());
        }
        let mut loss = Loss::default();
        for i in 0..128 {
            let n = 17 + i % 37;
            let lost = if (i / 19) % 2 == 1 { 1 + i % 15 } else { i % 3 };
            loss.sample(n, lost);
            println!(
                "share {i} {:.9} {:.9}",
                loss.share,
                loss.estimate(true, true)
            );
        }
        for k in [1, 4, 8, 16, 64, 128, 192, 256] {
            for cut in [1, 2] {
                for rate in [0, 1, 5, 10, 50, 150, 330, 500, 750] {
                    for (case, (tail, critical, need)) in [
                        (false, false, 0),
                        (true, false, 0),
                        (true, true, 0),
                        (false, false, cut),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let mut p = Policy::default();
                        p.loss.remember(rate as f64 / 1000.);
                        let due = p.budget(&Demand {
                            k,
                            cut,
                            tail,
                            critical,
                            small: critical,
                            need,
                            flying: if need > 0 { 0 } else { k },
                        });
                        println!("budget {k} {cut} {rate} {case} {due}");
                    }
                }
            }
        }
    }

    #[test]
    fn initial_trace() {
        for i in 0..4096usize {
            let passed = [0usize, 5, 23, 74, 239, 512, 689, 4011][i / 16 % 8];
            let missing = passed * (3 + i * 47 % 375) / 1000;
            let mut policy = Policy {
                reverse: (missing as u64, passed as u64),
                ..Default::default()
            };
            match i / 128 % 4 {
                1 => policy.loss.sample(1, 0),
                2 => policy.loss.sample(23, 2),
                3 => policy.loss.remember(0.04),
                _ => {}
            }
            let k = [1, 4, 8, 16, 36, 64, 128, 237][i / 512];
            let cut = 1 + i / 4 % 2;
            let class = i % 4;
            let due = policy.budget(&Demand {
                k,
                cut,
                small: class == 2,
                tail: matches!(class, 1 | 2),
                critical: class == 2,
                need: if class == 3 { cut } else { 0 },
                flying: if class == 3 { 0 } else { k },
            });
            let p = policy.sizing().estimate(true, i & 8 != 0);
            let count = policy.probes(cut, i & 8 != 0);
            println!("basis {i} {p:.9} {due} {count} {:.9}", policy.loss.share);
        }
    }
}
