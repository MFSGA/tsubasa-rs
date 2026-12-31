//! Receiver-side Wire v2 generation repair budget.
use std::time::{Duration, Instant};

pub(crate) const HARQ: u8 = 1;
pub(crate) const REST: u8 = 2;
pub(crate) const KEEP: u8 = 4;
pub(crate) const WIDE: u8 = 8;
const CLEAN: u64 = 3001;

#[derive(Default)]
pub(crate) struct Adapt {
    mean: f64,
    square: f64,
    expected: usize,
    received: usize,
    paths: [u64; 16],
    packets: u64,
    arrivals: u64,
    checkpoint: (u64, u64),
    clean: u64,
    wide_after: u64,
    rest_after: u64,
    judge: Option<(Instant, u64)>,
    last: Option<Instant>,
    due: Option<Instant>,
    look: Option<Instant>,
    pub version: u16,
    pub repairs: u16,
    pub loss: u16,
    flags: u8,
}

pub(crate) fn upper(p: f64, n: f64, z: f64) -> f64 {
    (p + z * z / (2. * n) + z * ((p * (1. - p) + z * z / (4. * n)) / n).sqrt()) / (1. + z * z / n)
}

fn budget(p: f64, k: usize) -> u16 {
    // A particular source is unrecoverable if it and at least r of the
    // remaining k+r-1 symbols are erased. Sum the binomial tail directly.
    for r in 1..16 {
        let n = k + r - 1;
        let mut choose = 1.;
        let mut tail = 0.;
        for i in 0..=n {
            if i >= r {
                tail += choose * p.powi(i as i32) * (1. - p).powi((n - i) as i32)
            }
            choose *= (n - i) as f64 / (i + 1) as f64;
        }
        if p * tail <= 0.001 {
            return r as u16;
        }
    }
    16
}
impl Adapt {
    pub fn flags(&self) -> u8 {
        if self.version == 0 {
            HARQ | KEEP
        } else {
            self.flags
        }
    }
    pub fn observe(&mut self, k: usize) {
        let k = k as f64;
        let weight = if self.mean == 0. { 1. } else { 1. / 64. };
        self.mean += (k - self.mean) * weight;
        self.square += (k * k - self.square) * weight;
    }
    pub fn sample(&mut self, k: Option<usize>, originals: usize) {
        let Some(size) =
            k.or_else(|| (self.mean > 0.).then(|| originals.max(self.mean.round() as usize)))
        else {
            return;
        };
        self.expected += size;
        self.received += originals.min(size);
        if self.expected > 4096 {
            self.expected /= 2;
            self.received /= 2;
        }
    }
    fn size(&self) -> f64 {
        if self.mean == 0. {
            16.
        } else {
            self.square / self.mean
        }
    }
    // Only accepted, replay-filtered packet numbers advance these counts.
    pub fn arrived(&mut self, counter: u64, now: Instant) {
        let path = ((counter >> 56) & 127) as usize;
        let Some(high) = self.paths.get_mut(path) else {
            return;
        };
        let next = (counter & ((1 << 56) - 1)) + 1;
        let delta = next.saturating_sub(*high);
        *high += delta;
        self.packets += delta;
        self.arrivals += 1;
        if delta > 1 {
            self.clean = 0;
            if self.flags & (REST | WIDE) != 0 && self.judge.is_none() {
                self.rest_after = (2 * self.rest_after.max(CLEAN)).min(64 * CLEAN);
                self.judge = Some((now + Duration::from_millis(60), 0));
            }
            if let Some((_, owed)) = &mut self.judge {
                *owed += delta - 1;
            }
        } else {
            self.clean += delta;
            if delta == 0 {
                self.recovered(1);
            }
        }
    }
    pub fn recovered(&mut self, count: u64) {
        if let Some((_, owed)) = &mut self.judge {
            *owed = owed.saturating_sub(count);
        }
    }

    pub fn symbol(&mut self, now: Instant, interval: impl FnOnce() -> Duration) {
        if self.due.is_none() {
            let d = interval();
            self.due = Some((*self.last.get_or_insert(now) + d).max(now + d / 2));
        }
    }
    fn declare(&mut self, r: u16, p: f64, flags: u8) -> bool {
        let loss = (p * 65535.).round() as u16;
        let flags = flags | HARQ;
        if (self.repairs.max(1), self.loss, self.flags()) == (r, loss, flags) {
            return false;
        }
        self.version = self.version.max(1).wrapping_add(1).max(1);
        self.repairs = r;
        self.loss = loss;
        self.flags = flags;
        true
    }
    pub fn poll(&mut self, now: Instant) -> bool {
        self.wide_after = self.wide_after.max(CLEAN);
        self.rest_after = self.rest_after.max(CLEAN);
        let revoke = self.judge.is_some() && self.flags & (REST | WIDE) != 0;
        if let Some((deadline, owed)) = self.judge
            && (owed == 0 || now >= deadline)
        {
            if owed > 0 {
                self.wide_after = (2 * self.wide_after).min(64 * CLEAN);
                self.rest_after = self.rest_after.max(self.wide_after);
            }
            self.judge = None;
        }
        let (sent, got) = self.checkpoint;
        let n = self.packets - sent;
        let missing = n.saturating_sub(self.arrivals - got);
        let k = self.size().round() as usize;
        let sparse = || budget((missing + 1) as f64 / (n + 2) as f64, k);
        if !revoke && self.due.is_none_or(|t| now < t) {
            if missing > 0 && self.size() <= 4. && self.look.is_none_or(|t| now >= t) {
                self.look = Some(now + now.saturating_duration_since(self.last.unwrap_or(now)));
                let loss = missing as f64 / n as f64;
                let lower = 1. - upper(1. - loss, n as f64, 2.6);
                if (self.flags() & KEEP != 0 || missing >= 3 && lower > self.loss as f64 / 65535.)
                    && sparse() > self.repairs
                {
                    return self.declare(sparse(), loss, 0);
                }
            }
            return false;
        }
        self.checkpoint = (self.packets, self.arrivals);
        self.last = Some(now);
        self.look = None;
        if self.due.is_some_and(|d| d <= now) {
            self.due = None;
        }
        if self.clean >= 8 * self.rest_after {
            self.rest_after = (self.rest_after / 2).max(self.wide_after);
        }
        if self.clean >= 8 * self.wide_after {
            self.wide_after = (self.wide_after / 2).max(CLEAN);
        }
        if !revoke && self.clean >= self.rest_after {
            return self.declare(1, 0., REST);
        }
        let flags = if !revoke && self.clean >= self.wide_after {
            WIDE
        } else {
            0
        };
        if self.expected == 0 {
            return self.declare(1, 0., KEEP | flags);
        }
        let loss = (self.expected - self.received) as f64 / self.expected as f64;
        let r = if k <= 4 {
            sparse()
        } else {
            budget(upper(loss, self.expected as f64, 1.645), k)
        };
        self.declare(r, loss, flags)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn symbol_weighted_loss_and_ageing() {
        let mut a = Adapt::default();
        a.observe(1);
        a.observe(64);
        assert_eq!(a.size().round(), 33.);
        a.sample(None, 1);
        assert_eq!((a.expected, a.received), (2, 1));
        for _ in 0..256 {
            a.sample(Some(16), 14);
        }
        assert_eq!((a.expected, a.received), (2049, 1792));
        let t = Instant::now();
        a.symbol(t, || Duration::from_secs(2));
        assert!(!a.poll(t + Duration::from_secs(1)));
        assert!(a.poll(t + Duration::from_secs(2)));
        assert!(a.repairs >= 5);
        assert_eq!(budget(0., 16), 1);
        assert_eq!(budget(1., 16), 16);
    }
    #[test]
    fn rest_then_revoke_and_judge_recovery() {
        for rebuilt in [0, 1] {
            let mut a = Adapt::default();
            let t = Instant::now();
            for i in 0..CLEAN {
                a.arrived(i, t);
            }
            a.symbol(t, || Duration::ZERO);
            assert!(a.poll(t));
            assert_eq!(a.flags(), HARQ | REST);
            a.arrived(CLEAN + 1, t);
            assert!(a.poll(t));
            assert_eq!(a.flags(), HARQ | KEEP);
            a.recovered(rebuilt);
            a.poll(t + Duration::from_millis(60));
            assert_eq!(a.rest_after, 2 * CLEAN);
            assert_eq!(a.wide_after, (2 - rebuilt) * CLEAN);
        }
    }
    #[test]
    fn sparse_gaps_raise_repairs_before_timer() {
        let mut a = Adapt::default();
        a.observe(2);
        let t = Instant::now();
        a.arrived(0, t);
        a.arrived(3, t);
        assert!(a.poll(t));
        assert_eq!(a.repairs, budget(0.5, 2));
    }
}
