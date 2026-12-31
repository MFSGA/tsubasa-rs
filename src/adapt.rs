//! Receiver-side Wire v2 generation repair budget.
use std::collections::VecDeque;

#[derive(Default)]
pub(crate) struct Adapt {
    samples: VecDeque<(usize, usize)>,
    pub version: u16,
    pub repairs: u16,
    pub loss: u16,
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
    pub fn sample(&mut self, k: usize, received: usize) -> bool {
        self.samples.push_back((k, k.saturating_sub(received)));
        if self.samples.len() > 64 {
            self.samples.pop_front();
        }
        let (total, missing) = self
            .samples
            .iter()
            .fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
        if total < 64 {
            return false;
        }
        let n = total as f64;
        let p = missing as f64 / n;
        let z = 1.645;
        let upper = (p + z * z / (2. * n) + z * ((p * (1. - p) + z * z / (4. * n)) / n).sqrt())
            / (1. + z * z / n);
        let repairs = budget(upper, total.div_ceil(self.samples.len()));
        let loss = (p * 65535.).round() as u16;
        if repairs == self.repairs.max(1) && loss.abs_diff(self.loss) < 655 {
            return false;
        }
        self.repairs = repairs;
        self.loss = loss;
        self.version = self.version.max(1).wrapping_add(1).max(1);
        true
    }
}

#[test]
fn loss_then_recovery() {
    let mut a = Adapt::default();
    for _ in 0..64 {
        a.sample(16, 14);
    }
    assert!(a.repairs >= 5);
    for _ in 0..64 {
        a.sample(16, 16);
    }
    assert_eq!(a.repairs, 1);
    assert_eq!(budget(0., 16), 1);
    assert_eq!(budget(1., 16), 16);
}
