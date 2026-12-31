//! Attribute late reports to the gain and cycle at transmission.
#[cfg(test)]
use super::MSS;
use super::{Controller, Mode};
use std::time::Duration;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Origin {
    cycle: u64,
    phase: Option<usize>,
}
#[derive(Default, Clone, Copy)]
pub(super) struct Fate {
    pub sent: f64,
    pub lost: f64,
}
impl Origin {
    pub(super) fn cruised(self) -> bool {
        self.phase == Some(1)
    }
}
impl Fate {
    pub fn loss(self) -> f64 {
        self.lost / self.sent.max(1.)
    }
    fn add(&mut self, other: Self) {
        self.sent += other.sent;
        self.lost += other.lost;
    }
    fn age(&mut self, by: f64) {
        self.sent *= by;
        self.lost *= by;
    }
}
#[derive(Default, Clone, Copy)]
struct Cycle {
    id: u64,
    full: bool,
    cruise: f64,
    by_gain: [Fate; 3],
}
#[derive(Default)]
pub(super) struct History {
    pub(super) current: u64,
    first: u64,
    slots: [Cycle; 4],
    average: Cycle,
    weight: f64,
    cruise: Fate,
    rounds: u32,
    mean: f64,
    variance: f64,
    raised: bool,
    wait: u32,
    clean: u32,
    quiet: [Fate; 2],
}
impl Controller {
    pub fn origin(&mut self, limited: bool) -> Origin {
        let h = &mut self.history;
        let cycle = if self.mode != Mode::ProbeBw {
            0
        } else if limited {
            h.slots[h.current as usize % 4].full = false;
            0
        } else {
            h.current
        };
        let gain = self.gain();
        let phase = match self.mode {
            Mode::Startup => None,
            _ if limited && gain <= 1. => Some(0),
            Mode::ProbeBw => Some(if gain < 1. {
                0
            } else if gain > 1. {
                2
            } else {
                1
            }),
            _ => None,
        };
        Origin { cycle, phase }
    }
    pub(super) fn open_cycle(&mut self, full: bool) {
        let h = &mut self.history;
        h.current += 1;
        self.skip = !full || !h.current.is_multiple_of(1 << self.fruitless.min(3));
        h.slots[h.current as usize % 4] = Cycle {
            id: h.current,
            full: !self.skip,
            ..Default::default()
        };
    }
    pub(super) fn cruise(&mut self, elapsed: Duration) {
        let h = &mut self.history;
        h.slots[h.current as usize % 4].cruise += elapsed.as_secs_f64();
    }
    pub(crate) fn count(&mut self, origin: Origin, sent: f64, lost: f64) {
        let fate = Fate {
            sent,
            lost: lost.min(sent),
        };
        self.round_fate.add(fate);
        let Some(phase) = origin.phase else { return };
        let h = &mut self.history;
        if phase < 2 {
            h.quiet[phase].add(fate);
        }
        if phase == 1 {
            h.cruise.add(fate);
        }
        let cycle = &mut h.slots[origin.cycle as usize % 4];
        if origin.cycle != 0 && origin.cycle == cycle.id {
            cycle.by_gain[phase].add(fate);
        }
    }
    pub(super) fn finish_round(&mut self) {
        let mss = self.mss();
        let h = &mut self.history;
        if h.cruise.sent >= 30. * mss {
            h.rounds = (h.rounds + 1).min(32);
            let weight = 1. / f64::from(h.rounds);
            let delta = h.cruise.loss() - h.mean;
            h.mean += weight * delta;
            h.variance = (1. - weight) * (h.variance + weight * delta * delta);
            h.cruise = Fate::default();
        }
        if h.quiet[0].sent * 0.875 >= 64. * mss {
            for f in &mut h.quiet {
                f.age(0.875);
            }
        }
    }
    pub fn random_loss(&self) -> Option<f64> {
        let low = self.history.quiet[0];
        (low.sent >= self.first()).then(|| low.loss())
    }
    pub(super) fn seed_loss(&mut self, loss: f64) {
        if loss > 0. && self.random_loss().is_none() {
            self.history.quiet[0] = Fate {
                sent: 65536.,
                lost: loss * 65536.,
            };
        }
    }
    pub(super) fn loss_factor(&self) -> f64 {
        let [low, steady] = self.history.quiet;
        let loss = low.loss();
        if low.sent < self.first() || loss >= 1. || steady.loss() > loss + 0.02f64.max(loss / 2.) {
            1.
        } else {
            1. / (1. - loss)
        }
    }
    fn reset_ceiling(&mut self, value: f64) {
        self.ceiling = Some(value);
        self.rates.clear();
        self.rates.push_back((self.bw_round, value));
        let h = &mut self.history;
        h.clean = 0;
        h.first = h.current + 1;
        h.average = Cycle::default();
        h.weight = 0.;
    }
    pub(super) fn judge_probe(&mut self) {
        let mss = self.mss();
        // Wait through the next up and down phases before closing a sample.
        let h = &mut self.history;
        let last = h.slots[(h.current as usize + 3) % 4];
        if !last.full || last.id < h.first {
            return;
        }
        let a = &mut h.average;
        h.weight = 0.75 * h.weight + 1.;
        a.cruise = 0.75 * a.cruise + last.cruise;
        for (f, more) in a.by_gain.iter_mut().zip(last.by_gain) {
            f.age(0.75);
            f.add(more);
        }
        if a.cruise <= 0. || a.by_gain.iter().any(|f| f.sent < 30. * mss) {
            return;
        }
        let total = a.by_gain.iter().map(|f| f.sent).sum::<f64>();
        let pooled = a.by_gain.iter().map(|f| f.lost).sum::<f64>() / total;
        let [low, steady, up] = a.by_gain.map(Fate::loss);
        let errors: [f64; 3] = std::array::from_fn(|i| {
            let rounds = if i == 1 {
                (a.cruise / self.min_rtt.as_secs_f64()).max(1.)
            } else {
                h.weight
            };
            (h.variance / rounds + pooled * (1. - pooled) * mss / a.by_gain[i].sent).sqrt()
        });
        let congested = steady - low > 0.02f64.max(2. * errors[0].hypot(errors[1]));
        let extra = 5. * (1. - up) - 4. * (1. - steady);
        let uncertainty = 2. * (5. * errors[2]).hypot(4. * errors[1]);
        let full = extra + uncertainty < (1. - low) / 2.;
        let room = extra - uncertainty > (1. - low) / 2.;
        let delivered = (a.by_gain[1].sent - a.by_gain[1].lost) / a.cruise;
        if congested {
            if (full || h.raised) && delivered > 0. {
                if h.raised {
                    h.wait = (2 * h.wait.max(1)).min(64);
                }
                h.raised = false;
                self.fruitless = 0;
                self.step = 1. / 32.;
                self.reset_ceiling(delivered);
            }
        } else if let Some(cap) = self.ceiling
            && (room || h.raised)
        {
            self.fruitless = 0;
            if h.raised {
                h.raised = false;
                h.wait = 1;
                if self.step >= 0.25 {
                    self.ceiling = None;
                    return;
                }
            }
            if room {
                h.clean += 1;
                if h.clean >= h.wait {
                    h.raised = true;
                    let next = cap * (1. + self.step);
                    self.step = (self.step * 2.).min(0.25);
                    self.reset_ceiling(next);
                }
            }
        } else if full {
            self.fruitless = self.fruitless.saturating_add(1);
            h.clean = 0;
        } else if room {
            self.fruitless = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_feedback_and_probe_backoff() {
        let mut c = Controller {
            mode: Mode::ProbeBw,
            min_rtt: Duration::from_millis(20),
            ..Default::default()
        };
        c.open_cycle(true);
        c.cruise(Duration::from_secs(1));
        c.gain_delta = 0.25;
        let up = c.origin(false);
        c.phase = 1;
        let down = c.origin(false);
        c.phase = 2;
        let steady = c.origin(false);
        c.open_cycle(true);
        for origin in [down, steady, up] {
            c.count(
                origin,
                10000. * MSS,
                if origin.phase == Some(2) {
                    5000. * MSS
                } else {
                    0.
                },
            );
        }
        c.judge_probe();
        assert_eq!(c.fruitless, 1);
        c.open_cycle(true);
        assert!(c.skip);
        c.open_cycle(true);
        assert!(!c.skip);
        c.origin(true);
        assert!(!c.history.slots[0].full);
    }
}
