//! Estimate loss on uncongested transmissions. Extra FEC for a queue
//! overflow can otherwise cause still more overflow on the same path.
use std::time::{Duration, Instant};

const HISTORY: usize = 32768;

#[derive(Clone, Copy, Debug)]
pub(super) struct Line {
    pub loss: f64,
    pub clump: f64,
    pub full: bool,
}
impl Default for Line {
    fn default() -> Self {
        Self {
            loss: 0.,
            clump: 1.,
            full: false,
        }
    }
}

#[derive(Default)]
struct Samples {
    count: f64,
    lost: f64,
    dispersion: f64,
}
impl Samples {
    fn decay(&mut self, weight: f64) {
        self.count *= weight;
        self.lost *= weight;
        self.dispersion *= weight;
    }
    fn add(&mut self, n: f64, missing: f64) {
        if n > 0. {
            self.count += n;
            self.lost += missing;
            self.dispersion += (missing - self.lost / self.count * n).powi(2);
        }
    }
    fn estimate(&self) -> Line {
        if self.lost < 0.01 {
            return Line::default();
        }
        let loss = (self.lost / self.count).min(1.);
        let variance = self.count * loss * (1. - loss);
        let clump = if variance > 0. {
            (self.dispersion / variance).max(1.)
        } else {
            1.
        };
        Line {
            loss,
            clump,
            full: false,
        }
    }
}

#[derive(Default)]
struct PathLoss {
    sent: u64,
    last: Option<Instant>,
    gap: f64,
    spaced: Vec<u64>,
    judged: u64,
    at: Option<Instant>,
    total: Samples,
    relaxed: Samples,
    clean: f64,
    standing: u8,
}
impl PathLoss {
    fn sent(&mut self, n: u64, now: Instant) {
        let gap = self
            .last
            .replace(now)
            .map_or(f64::INFINITY, |t| now.duration_since(t).as_secs_f64());
        if self.spaced.is_empty() {
            self.spaced.resize(HISTORY / 64, 0);
        }
        let bit = 1 << (n % 64);
        let word = &mut self.spaced[n as usize % HISTORY / 64];
        if gap > self.gap {
            *word |= bit;
        } else {
            *word &= !bit;
        }
        self.gap += (gap.min(0.02) - self.gap) / 32.;
        self.sent = self.sent.max(n);
    }
    fn report(&mut self, n: u64, bits: u128, queue: Duration, now: Instant) {
        self.standing = if queue > Duration::from_millis(3) {
            (self.standing + 1).min(4)
        } else {
            0
        };
        if bits == 0 || n > self.sent || n <= self.judged {
            return;
        }
        let defer = ((0.003 / self.gap.max(1e-6)) as u64)
            .min((n - self.judged) / 2)
            .min(64);
        let first = (self.judged + 1)
            .max(n.saturating_sub(127))
            .max(self.sent.saturating_sub((HISTORY - 1) as u64));
        let last = n - defer;
        if first > last {
            return;
        }
        let (mut holes, mut missing, mut spaced, mut gone) = (0., 0., 0., 0.);
        let mut previous = true;
        for i in first..=last {
            let here = bits >> (n - i) & 1 != 0;
            if self.spaced[i as usize % HISTORY / 64] >> (i % 64) & 1 != 0 {
                spaced += 1.;
                if !here {
                    gone += 1.;
                }
            }
            if !here {
                missing += 1.;
                if previous {
                    holes += 1.;
                }
            }
            previous = here;
        }
        self.judged = last;
        let total = (last - first + 1) as f64;
        let fade = self
            .at
            .replace(now)
            .map_or(1., |at| (-now.duration_since(at).as_secs_f64() / 2.).exp());
        self.total.decay(fade);
        self.relaxed.decay(fade);
        let expected = self.total.lost.max(1.) / self.total.count.max(1.) * total;
        if holes > expected + 4. * expected.sqrt() + 1. {
            self.total = Samples::default();
            self.relaxed = Samples::default();
        }
        self.total.add(total, missing);
        self.relaxed.add(spaced, gone);
        self.clean = if missing > 0. {
            0.
        } else {
            (self.clean + total).min(1e5)
        };
    }
    fn estimate(&self) -> (Line, f64) {
        let mut all = self.total.estimate();
        all.full = self.standing >= 4;
        if all.loss == 0. {
            return (all, self.total.count.max(self.clean));
        }
        let after = self.relaxed.estimate();
        let n = self.relaxed.count;
        if n > 0.
            && after.loss + 2. * (all.loss * (1. - all.loss) * after.clump / n).sqrt() < all.loss
        {
            return (
                Line {
                    full: true,
                    ..after
                },
                self.total.count,
            );
        }
        (all, self.total.count)
    }
}

#[derive(Default)]
pub(super) struct Weather {
    paths: Vec<PathLoss>,
    pub active: u16,
}
impl Weather {
    pub fn sent(&mut self, id: usize, counter: u64, now: Instant) {
        if self.paths.len() <= id {
            self.paths.resize_with(id + 1, Default::default);
        }
        self.paths[id].sent(counter & ((1 << 56) - 1), now);
    }
    pub fn after_probe(&mut self, id: usize) {
        if let Some(p) = self.paths.get_mut(id) {
            p.judged = p.sent;
        }
    }
    pub fn update(&mut self, v: &[u8], queue: Duration, now: Instant) {
        // The session has already checked the path number and report length.
        let get = |at| u64::from_be_bytes(v[at..at + 8].try_into().unwrap());
        if let Some(path) = self.paths.get_mut(v[0] as usize) {
            let bits = if v.len() == 53 {
                (u128::from(get(45)) << 64) | u128::from(get(37))
            } else {
                0
            };
            path.report(get(1) & ((1 << 56) - 1), bits, queue, now);
        }
    }
    pub fn estimate(&self) -> Line {
        let mut sum = Line::default();
        let mut n = 0.;
        for (id, path) in self.paths.iter().enumerate() {
            if self.active != 0 && self.active & (1 << id) == 0 {
                continue;
            }
            let (v, weight) = path.estimate();
            if weight > 0. {
                n += weight;
                sum.loss += (v.loss - sum.loss) * weight / n;
                sum.clump = sum.clump.max(v.clump);
                sum.full |= v.full;
            }
        }
        sum.loss = crate::adapt::upper(sum.loss, n.max(0.001), 1.645)
            .min(0.1f64.max(sum.loss * 1.5))
            .min(0.6);
        sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_tightly_spaced_packets_are_lost() {
        let mut weather = Weather::default();
        let mut now = Instant::now();
        let mut bitmap = 0;
        for i in 1..=256 {
            now += Duration::from_micros(if i % 2 == 1 { 2900 } else { 150 });
            weather.sent(0, i, now);
            bitmap = bitmap << 1 | (i % 2) as u128;
            if i % 32 == 0 {
                weather.paths[0].report(i, bitmap, Duration::ZERO, now);
            }
        }
        assert!(weather.paths[0].total.estimate().loss > 0.45);
        let line = weather.estimate();
        assert!(line.loss < 0.02 && line.full);
        let n = weather.paths[0].judged;
        weather.after_probe(0);
        assert!(weather.paths[0].judged > n);
        weather.sent(1, 1, now);
        weather.active = 2;
        let line = weather.estimate();
        assert_eq!(line.loss, 0.1);
        assert!(!line.full);
    }
    #[test]
    fn line_trace() {
        let mut p = PathLoss::default();
        let mut now = Instant::now();
        let mut bits = 0u128;
        for i in 1..=2048u64 {
            for n in (i - 1) * 23 + 1..=i * 23 {
                now += Duration::from_micros(if n % 7 == 0 { 4700 } else { n * 313 % 500 + 1 });
                p.sent(n, now);
                let lost = match i / 64 % 4 {
                    0 => n % 127 == 10,
                    1 => n % 7 != 0 && n % 3 == 0,
                    2 => n % 71 < 12,
                    _ => false,
                };
                bits = (bits << 1) | u128::from(!lost);
            }
            if i % 151 == 0 {
                p.judged = p.sent;
            }
            let high = if i % 137 == 0 { 23 } else { p.sent };
            let queue = Duration::from_micros(i * 191 % 6900);
            p.report(high, if i % 61 == 0 { 0 } else { bits }, queue, now);
            let (line, n) = p.estimate();
            println!(
                "line {i} {} {} {} {} {}",
                p.judged,
                (line.loss * 1e7).round() as i64,
                (line.clump * 1e6).round() as i64,
                line.full,
                (n * 1e5).round() as i64
            );
        }
    }
}
