//! Estimate delivery below capacity before interpreting startup losses.
//! The same below-rate sample feeds pacing and the next handover.
use super::*;

#[derive(Default)]
pub(super) struct Line {
    previous: Fate,
    top: Fate,
    pub(super) pending: bool,
    pub(super) drained: bool,
    measured: Option<f64>,
    congested: bool,
    by_rate: [Fate; 2],
}

impl Fate {
    fn packets(self, mss: f64) -> (usize, usize) {
        (
            (self.sent / mss).round() as usize,
            (self.lost / mss).round() as usize,
        )
    }
}

impl Controller {
    pub fn random_loss(&self) -> Option<f64> {
        self.line.measured
    }
    pub(super) fn seed_loss(&mut self, loss: f64) {
        if loss > 0. && self.random_loss().is_none() {
            self.line.measured = Some(loss);
            self.line.by_rate[0] = Fate {
                sent: 65536.,
                lost: loss * 65536.,
            };
        }
    }
    pub(super) fn loss_factor(&self) -> f64 {
        match self.line.measured {
            Some(loss) if !self.line.congested && loss < 1. => self.compensation(loss),
            _ => 1.,
        }
    }

    // Publish estimates on round boundaries, or as soon as there is
    // enough evidence to decide the first drain.
    fn measure_loss(&mut self) {
        let [low, steady] = self.line.by_rate;
        if self.line.measured.is_none() && low.sent < self.first() {
            return;
        }
        let loss = low.loss();
        self.line.measured = Some(loss);
        self.line.congested = steady.loss() > loss + 0.02f64.max(loss / 2.);
        if low.sent * 0.875 >= 2. * self.first() {
            for f in &mut self.line.by_rate {
                f.age(0.875);
            }
        }
    }
    pub(super) fn record_line(&mut self, phase: usize, sample: Fate) {
        self.line.by_rate[phase].add(sample);
        let low = self.line.by_rate[0];
        if self.line.measured.is_none() && low.sent >= self.first() {
            self.measure_loss();
            if std::mem::take(&mut self.line.pending) && self.mode == Mode::Drain {
                self.compare_startup(low);
            }
        }
    }
    pub(super) fn line_round(&mut self, fate: Fate) {
        if self.mode == Mode::Startup {
            self.line.top = std::mem::replace(&mut self.line.previous, fate);
            self.line.top.add(fate);
        }
        let excess = if let Some(loss) = self.line.measured.filter(|_| !self.line.congested) {
            let (n, k) = fate.packets(self.mss());
            let edge = 1. / (n as f64 + 2.);
            let p = loss.clamp(edge, 1. - edge);
            k as f64 > n as f64 * p && crate::chance::unusual(n, k, p)
        } else {
            fate.lost > fate.sent - fate.lost
        };
        self.losses = if fate.sent >= self.first() && excess {
            self.losses.saturating_add(1)
        } else {
            0
        };
        self.measure_loss();
    }
    pub(super) fn begin_drain(&mut self) {
        self.mode = Mode::Drain;
        self.line.drained = false;
        self.line.pending = self.line.measured.is_none()
            && self.line.top.lost > 0.
            && self.inflated == 0
            && self.last_queue <= self.min_rtt / 4
            && !self.has_resume_ceiling()
            && !self.holding();
        self.trend.queued = self.last_queue > self.keep();
    }

    fn compare_startup(&mut self, low: Fate) {
        let (n, k) = self.line.top.packets(self.mss());
        let (other, losses) = low.packets(self.mss());
        if crate::chance::higher_loss(n, k, other, losses) {
            let bw = self.bandwidth();
            if bw > 0. && !self.trend.queued && (self.bdp() * 0.75).floor() >= 30. * self.mss() {
                self.fruitless = 0;
                self.step = 1. / 32.;
                self.reset_ceiling(bw);
            }
        } else if losses > 0 {
            // Similar loss at both rates. Pool both samples and try growth
            // again with this baseline for the next two rounds.
            self.line.measured = Some((k + losses) as f64 / (n + other) as f64);
            self.line.by_rate[0] = Fate {
                sent: (n + other) as f64 * self.mss(),
                lost: (k + losses) as f64 * self.mss(),
            };
            self.filled = false;
            self.growth = 0.;
            self.flat = 0;
            self.losses = 0;
            self.inflated = 0;
            self.mode = Mode::Startup;
        }
    }
}

#[test]
fn low_rate_sample_can_restart_growth_or_limit_the_first_probe() {
    for (lost, expected) in [(0., Mode::Drain), (16., Mode::Startup)] {
        let mut c = Controller {
            min_rtt: Duration::from_millis(80),
            filled: true,
            ..Default::default()
        };
        let mss = c.mss();
        c.record_rate(1200. * mss);
        c.line.top = Fate {
            sent: 128. * mss,
            lost: 64. * mss,
        };
        c.begin_drain();
        assert!(c.line.pending);
        let before = c.origin(false);
        c.count(before, 32. * mss, 16. * mss);
        assert_eq!(c.random_loss(), None);
        c.line.drained = true;
        let origin = c.origin(false);
        c.count(origin, 31. * mss, lost * mss);
        assert!(c.line.pending);
        c.count(origin, mss, 0.);
        assert!(!c.line.pending);
        assert_eq!(c.mode, expected);
        assert_eq!(c.random_loss(), Some(lost / 32.));
        assert_eq!(c.ceiling.is_some(), lost == 0.);
        assert_eq!(c.filled, lost == 0.);
    }
}

#[test]
fn low_rate_estimate_is_stable_inside_a_round_and_queue_loss_cancels_boost() {
    let mut c = Controller::default();
    let n = c.first();
    c.record_line(
        0,
        Fate {
            sent: n,
            lost: n / 4.,
        },
    );
    c.record_line(0, Fate { sent: n, lost: 0. });
    assert_eq!(c.random_loss(), Some(0.25));
    assert_eq!(c.loss_factor(), 4. / 3.);
    c.record_line(
        1,
        Fate {
            sent: n,
            lost: n / 2.,
        },
    );
    c.line_round(Fate::default());
    assert_eq!(c.random_loss(), Some(0.125));
    assert_eq!(c.loss_factor(), 1.);
}

#[test]
fn loss_line_trace() {
    let start = Instant::now();
    for i in 0..1024 {
        let m = [1452u64, 948, 1200, 512][i % 4];
        let mut c = Controller::default();
        c.resize(m as u16);
        let mut previous = Mode::Startup;
        for j in 0..12u64 {
            let q = if i / 128 % 2 != 0 && j > 0 { 4 } else { 0 };
            let rtt = Duration::from_millis(50 + q);
            let now = start + Duration::from_millis(5000 + j * 60);
            let n = [12u64, 32, 72, 160][i / 4 % 4];
            let mut k = n * [0, 3, 24, 53, 74, 88, 41, 9][i / 16 % 8] / 100;
            let limited = i / 256 % 2 == 1 && (6..=7).contains(&j);
            if c.mode != Mode::Startup && i / 512 == 0 {
                k /= 8;
            }
            let rate = (m * if i % 3 == 0 { 480 } else { 1600 }) as f64;
            let origin = c.origin(limited);
            c.count(origin, (n * m) as f64, (k * m) as f64);
            c.observe(
                now,
                Sample {
                    sent: now - rtt,
                    prior: j * 40000,
                    delivered: (j + 1) * 40000,
                    inflight: 0,
                    rate,
                    rtt,
                    limited,
                    bytes: 0,
                    missing: 0,
                    origin,
                    queue: Some(Duration::from_millis(q)),
                },
            );
            let (mode, _) = c.trace_state(&mut previous);
            println!(
                "lossline {i} {j} {mode} {:.3} {:.8} {} {:.0} {:.0} {:.3}",
                c.gain(),
                c.loss_factor(),
                c.window(),
                c.bandwidth(),
                c.ceiling.unwrap_or_default(),
                c.sustained()
            );
        }
    }
}
