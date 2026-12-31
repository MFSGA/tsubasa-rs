//! Per-path delivery model. Its clock is passed in by the report consumer.
use rand_core::{OsRng, RngCore};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const START: f64 = 2.885;
const MSS: f64 = 1452.;
const FIRST: f64 = 32. * MSS;
const FLOOR: f64 = 4. * MSS;
const HORIZON: Duration = Duration::from_secs(10);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Startup,
    Drain,
    ProbeBw,
    ProbeRtt,
}

#[derive(Default, Clone, Copy)]
struct Fate {
    packets: u64,
    missing: u64,
}
impl Fate {
    fn loss(self) -> f64 {
        self.missing as f64 / self.packets.max(1) as f64
    }
    fn add(&mut self, n: u64, lost: u64) {
        self.packets += n;
        self.missing += lost.min(n);
    }
}

pub(crate) struct Sample {
    pub sent: Instant,
    pub prior: u64,
    pub delivered: u64,
    pub inflight: u64,
    pub rate: f64,
    pub rtt: Duration,
    pub limited: bool,
    pub packets: u64,
    pub lost: u64,
    pub gain: f64,
}

#[derive(Default)]
pub(crate) struct Controller {
    mode: Mode,
    min_rtt: Duration,
    min_at: Option<Instant>,
    round: u64,
    boundary: u64,
    fed: bool,
    bw_round: u64,
    rates: VecDeque<(u64, f64)>,
    growth: f64,
    flat: u8,
    inflated: u8,
    filled: bool,
    losses: u8,
    phase: usize,
    since: Option<Instant>,
    probe_rate: f64,
    probe_queue: Duration,
    gain_delta: f64,
    assess: Option<Instant>,
    probe_from: Option<u64>,
    probe_min: Option<Duration>,
    quiet: [Fate; 2],
    cycle: [Fate; 3],
    cycles: u64,
    skip: bool,
    fruitless: u8,
    ceiling: Option<f64>,
    step: f64,
    held_round: bool,
}
impl Controller {
    pub fn bandwidth(&self) -> f64 {
        self.rates.iter().map(|&(_, rate)| rate).fold(0., f64::max)
    }
    fn bdp(&self) -> f64 {
        let bw = self.bandwidth();
        if bw == 0. || self.min_rtt.is_zero() {
            FIRST
        } else {
            bw * self.min_rtt.as_secs_f64()
        }
    }
    pub fn gain(&self) -> f64 {
        match self.mode {
            Mode::Startup => START,
            Mode::Drain => 1. / START,
            Mode::ProbeBw if !self.skip && self.phase == 0 => 1. + self.gain_delta,
            Mode::ProbeBw if !self.skip && self.phase == 1 => (1. - self.gain_delta).max(0.25),
            _ => 1.,
        }
    }
    fn loss_factor(&self) -> f64 {
        let [down, cruise] = self.quiet;
        let loss = down.loss();
        if down.packets < 32 || loss >= 1. || cruise.loss() > loss + 0.02f64.max(loss / 2.) {
            1.
        } else {
            1. / (1. - loss)
        }
    }
    pub fn window(&self) -> u64 {
        let bdp = self.bdp() * self.loss_factor();
        let bytes = match self.mode {
            Mode::ProbeRtt => bdp * 0.5,
            _ if self.bandwidth() == 0. => FIRST,
            Mode::Startup | Mode::Drain => {
                (START * self.bandwidth() * self.min_rtt.as_secs_f64()).floor() * self.loss_factor()
                    + 3. * MSS
            }
            Mode::ProbeBw => 2. * bdp + 3. * MSS,
        };
        bytes.max(FLOOR) as u64
    }
    pub fn rate(&self, srtt: Duration) -> f64 {
        let rtt = if srtt.is_zero() {
            0.3
        } else {
            srtt.as_secs_f64()
        };
        let initial = self.gain() * FIRST / rtt;
        let mut floor = FLOOR / rtt;
        if !self.filled || self.bandwidth() == 0. {
            floor = floor.max(initial)
        }
        let factor = if self.mode == Mode::ProbeBw && self.gain() < 1. {
            1.
        } else {
            self.loss_factor()
        };
        (self.gain() * self.bandwidth() * 0.988 * factor).max(floor)
    }
    fn enter_bw(&mut self, now: Instant) {
        self.mode = Mode::ProbeBw;
        self.phase = 2 + OsRng.next_u32() as usize % 6;
        self.since = Some(now);
        self.assess = None;
        self.gain_delta = 0.25;
        self.skip = true;
        self.cycle = Default::default();
    }
    fn begin_probe(&mut self, now: Instant, queue: Duration) {
        self.phase = 0;
        self.since = Some(now);
        self.cycles += 1;
        self.skip = !self.cycles.is_multiple_of(1 << self.fruitless.min(3));
        self.probe_rate = self.bandwidth();
        self.probe_queue = queue;
    }
    fn judge_probe(&mut self) {
        let [down, cruise, up] = self.cycle;
        if self.skip || self.cycle.iter().any(|f| f.packets < 30) {
            return;
        }
        self.cycle = Default::default();
        let loss = cruise.loss();
        let extra = (1.25 * (1. - up.loss()) - (1. - loss)) / 0.25;
        let base = down.loss();
        let confidence = 2.
            * (loss * (1. - loss) / cruise.packets as f64
                + base * (1. - base) / down.packets as f64)
                .sqrt();
        if extra < (1. - base) / 2. {
            self.fruitless = self.fruitless.saturating_add(1);
            if loss > base + confidence.max(0.02) {
                self.ceiling = Some(self.bandwidth() * (1. - loss));
                self.step = 1. / 32.;
            }
        } else {
            self.fruitless = 0;
            if let Some(limit) = self.ceiling {
                self.ceiling = (self.step < 0.25).then_some(limit * (1. + self.step));
                self.step = (self.step * 2.).min(0.25);
            }
        }
        if let Some(cap) = self.ceiling {
            for (_, v) in &mut self.rates {
                *v = v.min(cap)
            }
        }
    }
    fn advance(&mut self, now: Instant, s: &Sample, queue: Duration) {
        if self.assess.is_some_and(|time| s.sent > time) {
            self.assess = None;
            if self.ceiling.is_none()
                && self.bandwidth() > self.probe_rate * (1. + self.gain_delta / 2.)
                && queue <= self.probe_queue
            {
                self.gain_delta = (self.gain_delta * 2.).min(START - 1.);
                self.begin_probe(now, queue);
                return;
            }
            self.gain_delta = 0.25;
        }
        let elapsed = now.duration_since(self.since.unwrap());
        if self.gain() < 1. {
            let drain = self.min_rtt.mul_f64(self.gain_delta / (1. - self.gain()));
            if elapsed <= drain && s.inflight as f64 > self.bdp() * self.loss_factor() {
                return;
            }
        } else if elapsed <= self.min_rtt {
            return;
        }
        if self.gain() > 1. {
            self.assess = Some(now)
        }
        self.phase = (self.phase + 1) % 8;
        self.since = Some(now);
        match self.phase {
            0 => self.begin_probe(now, queue),
            2 => self.judge_probe(),
            _ => {}
        }
    }
    fn round_start(&mut self, s: &Sample, queue: Duration) {
        self.round += 1;
        self.boundary = s.delivered;
        if self.fed {
            self.bw_round += if queue > Duration::from_millis(2) {
                3
            } else {
                1
            };
            self.fed = false;
        }
        if self.mode != Mode::Startup || s.limited {
            return;
        }
        let peak = self.bandwidth();
        if peak >= 1.25 * self.growth {
            self.growth = peak;
            self.flat = 0
        } else {
            self.flat += 1;
        }
        if queue > self.min_rtt / 4 + Duration::from_millis(2) {
            self.inflated += 1
        } else {
            self.inflated = 0
        }
        if s.packets >= 32 && s.lost > s.packets / 2 {
            self.losses += 1
        } else {
            self.losses = 0
        }
        self.filled = self.flat >= 3 || self.inflated >= 3 || self.losses >= 2;
    }
    pub fn observe(&mut self, now: Instant, s: Sample) {
        let queue = if self.min_rtt.is_zero() {
            Duration::ZERO
        } else {
            s.rtt.saturating_sub(self.min_rtt)
        };
        let phase = if s.limited || s.gain < 1. {
            0
        } else if s.gain > 1. {
            2
        } else {
            1
        };
        if phase < 2 {
            let f = &mut self.quiet[phase];
            f.add(s.packets, s.lost);
            if f.packets > 4096 {
                f.packets /= 2;
                f.missing /= 2
            }
        }
        if self.mode == Mode::ProbeBw && !s.limited {
            self.cycle[phase].add(s.packets, s.lost)
        }
        if s.prior >= self.boundary {
            self.round_start(&s, queue)
        }
        if s.rate > 0. && (!s.limited || s.rate > self.bandwidth()) {
            let rate = s.rate.min(self.ceiling.unwrap_or(f64::MAX));
            self.rates.retain(|(r, _)| self.bw_round - r < 10);
            if let Some((_, v)) = self.rates.back_mut().filter(|(r, _)| *r == self.bw_round) {
                *v = v.max(rate);
            } else {
                self.rates.push_back((self.bw_round, rate))
            }
            self.fed |= !s.limited;
        }
        let expired = self
            .min_at
            .is_some_and(|at| now.duration_since(at) > HORIZON);
        if self.min_rtt.is_zero()
            || s.rtt <= self.min_rtt
            || (expired && s.limited && self.mode != Mode::ProbeRtt)
        {
            self.min_rtt = s.rtt;
            self.min_at = Some(now);
        }
        match self.mode {
            Mode::Startup if self.filled => self.mode = Mode::Drain,
            Mode::Startup => {}
            Mode::Drain => {
                if s.inflight as f64 <= self.bdp() * self.loss_factor() {
                    self.enter_bw(now)
                }
            }
            Mode::ProbeBw => self.advance(now, &s, queue),
            Mode::ProbeRtt => {
                if let Some(round) = self.probe_from {
                    self.probe_min = Some(self.probe_min.unwrap_or(s.rtt).min(s.rtt));
                    if self.round >= round {
                        self.min_rtt = self.probe_min.take().unwrap();
                        self.min_at = Some(now);
                        self.probe_from = None;
                        if self.filled {
                            self.enter_bw(now)
                        } else {
                            self.mode = Mode::Startup
                        }
                    }
                } else if s.inflight <= self.window() {
                    self.probe_from = Some(self.round + 1)
                }
            }
        }
        let persistent = self.mode == Mode::ProbeBw && !s.limited && queue > self.min_rtt;
        if self.mode != Mode::ProbeRtt
            && (self
                .min_at
                .is_some_and(|at| now.duration_since(at) > HORIZON)
                || persistent && self.held_round)
        {
            self.mode = Mode::ProbeRtt;
            self.probe_min = None;
            self.probe_from = None;
        }
        self.held_round = persistent;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tick(c: &mut Controller, now: Instant, n: u64, ms: u64, limited: bool) {
        let rtt = Duration::from_millis(ms);
        c.observe(
            now,
            Sample {
                sent: now - rtt,
                prior: n * 40000,
                delivered: (n + 1) * 40000,
                inflight: 0,
                rate: 1e6,
                rtt,
                limited,
                packets: 40,
                lost: 0,
                gain: c.gain(),
            },
        );
        let name = match c.mode {
            Mode::Startup => "startup",
            Mode::Drain => "drain",
            Mode::ProbeBw => "probe-bw",
            Mode::ProbeRtt => "probe-rtt",
        };
        println!("sample {n} {name} {:.3} {}", c.gain(), c.window());
    }
    #[test]
    fn full_cycle() {
        let mut c = Controller::default();
        let base = Instant::now();
        for n in 0..5 {
            tick(&mut c, base + Duration::from_millis(n * 50), n, 40, false)
        }
        assert_eq!(c.mode, Mode::Drain);
        tick(&mut c, base + Duration::from_millis(250), 5, 40, false);
        assert_eq!(c.mode, Mode::ProbeBw);
        c.phase = 7;
        for (n, gain) in [1.25, 0.75, 1., 1., 1., 1., 1., 1.].into_iter().enumerate() {
            tick(
                &mut c,
                base + Duration::from_millis(300 + n as u64 * 50),
                6 + n as u64,
                40,
                false,
            );
            assert_eq!(c.gain(), gain);
        }
        tick(&mut c, base + Duration::from_secs(12), 14, 45, false);
        assert_eq!(c.mode, Mode::ProbeRtt);
        tick(&mut c, base + Duration::from_secs(13), 15, 45, false);
        tick(&mut c, base + Duration::from_secs(14), 16, 43, false);
        assert_eq!(c.mode, Mode::ProbeBw);
        assert_eq!(c.min_rtt, Duration::from_millis(43));
    }
    #[test]
    fn application_limited_rounds_do_not_fill_pipe() {
        let mut c = Controller::default();
        let base = Instant::now();
        for n in 0..30 {
            tick(&mut c, base + Duration::from_millis(50 * n), n, 40, true)
        }
        assert_eq!(c.mode, Mode::Startup);
        assert_eq!(c.bw_round, 0);
    }
}
