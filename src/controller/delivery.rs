//! Peak delivery and the rate available after a burst. Keep the arrival
//! fraction of the winning sample, even as other rounds lose more data.
use super::{Controller, Duration, Fate};

const ROUNDS: usize = 10;
const ALIKE: f64 = 0.6;

#[derive(Clone, Copy, Default)]
struct Sample {
    round: u64,
    rate: f64,
    arrival: f64,
}

#[derive(Default)]
pub(super) struct Peak {
    slots: [Sample; ROUNDS],
    best: Sample,
}

impl Peak {
    pub(super) fn update(&mut self, round: u64, rate: f64, arrival: f64) {
        let slot = &mut self.slots[round as usize % ROUNDS];
        if slot.round != round || slot.rate < rate {
            *slot = Sample {
                round,
                rate,
                arrival,
            };
        }
        // Readers include the send clock, loss model and byte window.
        // Recompute only on an update. Ties use the first slot as in Go.
        let mut best = Sample::default();
        for sample in &self.slots {
            if round - sample.round < ROUNDS as u64 && sample.rate > best.rate {
                best = *sample;
            }
        }
        self.best = best;
    }

    pub(super) fn scale(&mut self, by: f64) {
        for entry in &mut self.slots {
            entry.rate *= by;
        }
        self.best.rate *= by;
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub(super) struct Sustained {
    bytes: f64,
    seconds: f64,
    rate: f64,
    previous: Fate,
}

impl Controller {
    pub fn bandwidth(&self) -> f64 {
        self.rates.best.rate
    }
    pub fn sustained(&self) -> f64 {
        if self.sustained.rate > 0. {
            self.bandwidth().min(self.sustained.rate)
        } else {
            self.bandwidth()
        }
    }
    pub(super) fn compensation(&self, loss: f64) -> f64 {
        1. / (1. - loss).max(ALIKE * self.rates.best.arrival)
    }
    pub(super) fn record_rate(&mut self, rate: f64) {
        self.rates.update(self.bw_round, rate, 0.);
    }
    pub(super) fn reset_peak(&mut self, rate: f64) {
        self.rates.clear();
        self.rates.update(
            self.bw_round,
            rate,
            1. - self.random_loss().unwrap_or_default(),
        );
    }
    pub(super) fn record_delivery(&mut self, rate: f64) {
        let mut recent = self.sustained.previous;
        recent.add(self.round_fate);
        let arrival = (recent.sent - recent.lost) / recent.sent.max(1.);
        self.rates.update(self.bw_round, rate, arrival);
    }
    pub(super) fn continuous_round(&mut self, elapsed: Duration) {
        let fate = self.round_fate;
        self.sustained.previous = fate;
        if elapsed.is_zero() || self.previous.is_none_or(|(_, rtt)| elapsed >= rtt * 2) {
            return;
        }
        let seconds = elapsed.as_secs_f64();
        let arrived = fate.sent - fate.lost;
        // One gain cycle of history. A pause must not reduce the estimate.
        self.sustained.bytes = self.sustained.bytes * 0.875 + arrived;
        self.sustained.seconds = self.sustained.seconds * 0.875 + seconds;
        let expected = (fate.sent * self.rates.best.arrival).min(self.bandwidth() * seconds);
        if fate.sent >= self.first() && arrived < ALIKE * expected {
            self.fed = true;
            self.sustained.rate = self.sustained.bytes / self.sustained.seconds;
            self.rates
                .update(self.bw_round, arrived / seconds, arrived / fate.sent);
        }
    }
    pub(super) fn check_recovery(&mut self, prior: f64) {
        if self.delivered_rate.min(prior) > 1.25 * self.sustained.rate {
            self.sustained.rate = 0.;
        }
    }
}

#[test]
fn pause_and_single_burst_do_not_remove_a_sustained_limit() {
    use std::time::Instant;
    let mut c = Controller {
        previous: Some((Instant::now(), Duration::from_millis(40))),
        ..Default::default()
    };
    c.rates.update(0, 5e6, 1.);
    c.round_fate = Fate {
        sent: 200_000.,
        lost: 180_000.,
    };
    c.continuous_round(Duration::from_millis(80));
    assert_eq!(c.sustained(), 5e6);
    c.continuous_round(Duration::from_millis(40));
    assert_eq!(c.sustained(), 500_000.);
    assert_eq!(c.compensation(0.95), 1. / ALIKE);
    c.delivered_rate = 5e6;
    c.check_recovery(500_000.);
    assert_eq!(c.sustained(), 500_000.);
    c.check_recovery(5e6);
    assert_eq!(c.sustained(), 5e6);
}

#[test]
fn loss_bound_tracks_the_winning_round_through_wrap_and_scale() {
    let mut c = Controller::default();
    c.rates.update(0, 1e6, 1.);
    c.rates.update(1, 2e6, 0.5);
    c.rates.update(2, 1e6, 0.2);
    c.rates.scale(0.8);
    assert_eq!(c.bandwidth(), 1.6e6);
    assert_eq!(c.compensation(0.95), 1. / 0.3);
    c.rates.update(11, 500_000., 0.7);
    assert_eq!(c.bandwidth(), 800_000.);
    assert_eq!(c.compensation(0.95), 1. / 0.12);
}
