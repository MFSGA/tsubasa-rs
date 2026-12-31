//! Discrete probabilities shared by the transport estimators. Calculate
//! the most likely event in log space before walking out towards the tails.
use std::sync::LazyLock;

pub(crate) fn log_factorial(n: usize) -> f64 {
    static LOG: LazyLock<Vec<f64>> =
        LazyLock::new(|| (1..=1537).map(|i| libm::lgamma(i as f64)).collect());
    LOG.get(n)
        .copied()
        .unwrap_or_else(|| libm::lgamma((n + 1) as f64))
}
fn mass(n: usize, k: usize, p: f64) -> f64 {
    let choose = log_factorial(n) - log_factorial(k) - log_factorial(n - k);
    (choose + k as f64 * p.ln() + (n - k) as f64 * (-p).ln_1p()).exp()
}

pub(crate) fn binomial(n: usize, p: f64) -> Vec<f64> {
    let mut row = vec![0.; n + 1];
    let mode = (((n + 1) as f64 * p) as usize).min(n);
    if p <= 0. || p >= 1. || n == 0 {
        row[mode] = 1.;
        return row;
    }
    row[mode] = mass(n, mode, p);
    let ratio = p / (1. - p);
    for i in mode..n {
        if row[i] <= 1e-15 {
            break;
        }
        row[i + 1] = row[i] * ((n - i) as f64 / (i + 1) as f64 * ratio);
    }
    for i in (1..=mode).rev() {
        if row[i] <= 1e-15 {
            break;
        }
        row[i - 1] = row[i] * (i as f64 / (n + 1 - i) as f64 * (1. / ratio));
    }
    row
}

pub(crate) fn at_least(n: usize, k: usize, p: f64) -> f64 {
    if k == 0 {
        return 1.;
    }
    if k > n || p <= 0. {
        return 0.;
    }
    if p >= 1. {
        return 1.;
    }
    let complement = k as f64 <= (n + 1) as f64 * p;
    let (k, q) = if complement {
        (n - k + 1, 1. - p)
    } else {
        (k, p)
    };
    let mut part = mass(n, k, q);
    let mut tail = part;
    let odds = q / (1. - q);
    for i in k..n {
        if part <= tail * 1e-13 || tail >= 1. {
            break;
        }
        part *= (n - i) as f64 / (i + 1) as f64 * odds;
        tail += part;
    }
    if complement { 1. - tail } else { tail }
}

pub(crate) fn unusual(n: usize, k: usize, p: f64) -> bool {
    let mean = n as f64 * p;
    let delta = k as f64 - mean;
    if delta * delta <= 4. * mean * (1. - p) {
        return false;
    }
    let tail = if delta < 0. {
        at_least(n, n - k, 1. - p)
    } else {
        at_least(n, k, p)
    };
    tail < 0.0005
}
