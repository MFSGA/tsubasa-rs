//! Per-path delivery model. Its clock is passed in by the report consumer.
mod cycle;
mod line;
mod queue;
mod resume;
pub(crate) use cycle::Origin;
use cycle::{Fate, History};
use rand_core::{OsRng, RngCore};
pub(crate) use resume::Estimate;
pub use resume::ResumeStatus;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const START: f64 = 2.885;
#[cfg(test)]
const MSS: f64 = crate::DEFAULT_WIRE as f64;
#[cfg(test)]
const FIRST: f64 = 32. * MSS;
const HORIZON: Duration = Duration::from_secs(10);

/// Phase of the delivery-rate controller on one path.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Mode {
    #[default]
    Startup,
    Drain,
    ProbeBw,
    ProbeRtt,
}

// Two adjacent time buckets bound memory and retain a low-water mark
// across a boundary. Signed values also support arbitrary clock offsets.
#[derive(Default)]
pub(crate) struct Low<T> {
    bucket: Option<(Instant, T)>,
    previous: Option<T>,
}
impl<T: Copy + Ord> Low<T> {
    pub fn add(&mut self, now: Instant, v: T) -> T {
        let (at, current) = self.bucket.get_or_insert((now, v));
        if now.duration_since(*at) > HORIZON {
            self.previous = Some(*current);
            *at = now;
            *current = v;
        }
        *current = (*current).min(v);
        self.previous.map_or(*current, |p| p.min(*current))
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
    pub bytes: u64,
    pub missing: u64,
    pub origin: Origin,
    pub queue: Option<Duration>,
}

#[derive(Default)]
pub(crate) struct Controller {
    ceiling_bytes: Option<std::num::NonZeroU16>,
    mode: Mode,
    still: Option<Instant>,
    resume: resume::Resume,
    trend: queue::Trend,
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
    history: History,
    line: line::Line,
    round_fate: Fate,
    round_at: Option<Instant>,
    delivered_rate: f64,
    inflated_rate: f64,
    sampled: bool,
    trip: Duration,
    back: Duration,
    delay: Option<(Duration, Duration)>,
    queue_min: Option<Duration>,
    last_queue: Duration,
    least: Low<Duration>,
    recent_min: Duration,
    own: Duration,
    probe_share: f64,
    previous: Option<(Instant, Duration)>,
    skip: bool,
    fruitless: u8,
    ceiling: Option<f64>,
    step: f64,
}
impl Controller {
    // The delivery history survives a change in UDP size. Only thresholds
    // expressed in packets are converted again at the new ceiling.
    #[cfg(test)]
    pub(crate) fn trace_state(&mut self, previous: &mut Mode) -> (&'static str, u64) {
        if self.mode == Mode::ProbeBw && *previous != Mode::ProbeBw {
            self.phase = 7;
        }
        *previous = self.mode;
        let name = match self.mode {
            Mode::Startup => "startup",
            Mode::Drain => "drain",
            Mode::ProbeBw => "probe-bw",
            Mode::ProbeRtt => "probe-rtt",
        };
        (name, self.round)
    }
    pub fn resize(&mut self, limit: u16) {
        self.ceiling_bytes = std::num::NonZeroU16::new(limit);
    }
    fn mss(&self) -> f64 {
        self.ceiling_bytes
            .map_or(crate::DEFAULT_WIRE as f64, |n| f64::from(n.get()))
    }
    fn first(&self) -> f64 {
        crate::INITIAL_PACKETS as f64 * self.mss()
    }
    pub(crate) fn phase(&self) -> Mode {
        self.mode
    }
    // Packets sent while probing for extra capacity cannot be used to
    // judge the underlying path against a lightly loaded alternative.
    pub fn probing_capacity(&self) -> bool {
        !self.steady() || self.gain() > 1.
    }
    pub fn steady(&self) -> bool {
        self.mode == Mode::ProbeBw
    }
    pub fn stood(&self) -> Duration {
        self.last_queue
    }
    pub fn pause_probe(&mut self, until: Option<Instant>) {
        self.still = until;
    }
    pub fn paused(&self, now: Instant) -> bool {
        self.still.is_some_and(|until| now < until)
    }
    pub fn seek(&mut self, now: Instant, grow: bool) {
        if grow {
            if self.bandwidth() == 0. || self.probing_rtt() || self.holding() {
                return;
            }
            if !self.steady() {
                self.filled = true;
                self.enter_bw(now);
            }
            self.gain_delta = 1.;
        } else if !self.steady() || self.phase < 2 || self.assess.is_some() {
            return;
        }
        self.fruitless = 0;
        self.begin_probe(now, self.last_queue);
    }
    pub fn filled(&self) -> bool {
        self.filled
    }
    pub fn probing_rtt(&self) -> bool {
        self.mode == Mode::ProbeRtt
    }
    pub fn bandwidth(&self) -> f64 {
        self.rates.iter().map(|&(_, rate)| rate).fold(0., f64::max)
    }
    fn record_rate(&mut self, rate: f64) {
        self.rates.retain(|(r, _)| self.bw_round - r < 10);
        if let Some((_, v)) = self.rates.back_mut().filter(|(r, _)| *r == self.bw_round) {
            *v = v.max(rate);
        } else {
            self.rates.push_back((self.bw_round, rate));
        }
    }
    pub fn min_rtt(&self) -> Duration {
        self.min_rtt
    }
    pub fn short_offer(&self, inflight: u64, waiting: u64) -> bool {
        if self.bandwidth() == 0. {
            waiting < self.mss() as u64 && inflight < self.window()
        } else {
            inflight.saturating_add(waiting) < (self.bdp() as u64).saturating_add(self.unheard())
        }
    }
    pub fn bdp(&self) -> f64 {
        let bw = self.bandwidth();
        if bw == 0. || self.min_rtt.is_zero() {
            self.first()
        } else {
            bw * self.min_rtt.as_secs_f64()
        }
    }
    pub fn gain(&self) -> f64 {
        match self.mode {
            Mode::Startup if self.holding() => 1.,
            Mode::Startup => START,
            Mode::Drain if self.line.drained => 0.75,
            Mode::Drain => 1. / START,
            Mode::ProbeBw if !self.skip && self.phase == 0 => 1. + self.gain_delta,
            Mode::ProbeBw if !self.skip && self.phase == 1 => (1. - self.gain_delta).max(0.25),
            _ => 1.,
        }
    }
    fn unheard(&self) -> u64 {
        (self.bandwidth() * self.back.as_secs_f64() * self.loss_factor()) as u64
    }
    fn flight(&self) -> u64 {
        let bw = self.bandwidth();
        let factor = self.loss_factor();
        if self.mode == Mode::ProbeRtt {
            return (self.probe_share * bw * self.recent_min.as_secs_f64() * factor)
                .max(4. * self.mss()) as u64;
        }
        let gain = if self.mode == Mode::ProbeBw || self.holding() {
            2.
        } else {
            START
        };
        let mut w = (gain * bw * self.min_rtt.as_secs_f64()).floor() * factor + 3. * self.mss();
        if self.mode == Mode::ProbeBw && !self.own.is_zero() && self.own < self.min_rtt {
            w = bw * (self.min_rtt + self.own).as_secs_f64() * factor + 3. * self.mss();
        }
        if self.mode == Mode::Startup {
            w += (bw * self.trip.saturating_sub(self.min_rtt).as_secs_f64()).floor();
        }
        if bw == 0. || !self.sampled && w < self.first() {
            w = self.first();
        }
        w.max(4. * self.mss()) as u64
    }
    pub fn window(&self) -> u64 {
        self.flight().saturating_add(self.unheard())
    }
    pub fn rate(&self, srtt: Duration) -> f64 {
        let rtt = if srtt.is_zero() {
            0.3
        } else {
            srtt.as_secs_f64()
        };
        let initial = self.effective_gain() * self.first() / rtt;
        let mut floor = (4. * self.mss()) / rtt;
        if !self.filled || self.bandwidth() == 0. {
            floor = floor.max(initial)
        }
        let factor = if self.mode == Mode::ProbeBw && self.gain() < 1. {
            1.
        } else {
            self.loss_factor()
        };
        (self.effective_gain() * self.bandwidth() * 0.988 * factor).max(floor)
    }
    fn enter_bw(&mut self, now: Instant) {
        self.mode = Mode::ProbeBw;
        self.phase = 2 + OsRng.next_u32() as usize % 6;
        self.since = Some(now);
        self.assess = None;
        self.gain_delta = 0.25;
        self.open_cycle(false);
    }
    fn begin_probe(&mut self, now: Instant, queue: Duration) {
        self.phase = 0;
        self.since = Some(now);
        self.open_cycle(true);
        self.probe_rate = self.bandwidth();
        self.probe_queue = queue;
    }
    fn advance(&mut self, now: Instant, s: &Sample, queue: Duration) {
        if self.assess.is_some_and(|time| s.sent > time) {
            self.assess = None;
            if !self.skip
                && self.ceiling.is_none()
                && self.bandwidth() > self.probe_rate * (1. + self.gain_delta / 2.)
                && queue <= self.probe_queue
            {
                self.origin(true);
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
        if self.gain() == 1. {
            self.cruise(elapsed);
        }
        self.phase = (self.phase + 1) % 8;
        self.since = Some(now);
        match self.phase {
            0 => self.begin_probe(now, queue),
            2 => {
                self.drained();
                self.judge_probe()
            }
            _ => {}
        }
    }
    fn round_start(&mut self, now: Instant, s: &Sample) {
        self.round += 1;
        self.boundary = s.delivered;
        let queue = self.queue_min.take();
        self.judge_queue(now);
        if self.fed {
            self.bw_round += if queue.is_some_and(|q| q > self.keep()) {
                3
            } else {
                1
            };
            self.fed = false;
        }
        if let Some((trip, back)) = self.delay.take() {
            self.trip = trip;
            self.back = back;
        }
        let elapsed = self
            .round_at
            .replace(now)
            .map_or(Duration::ZERO, |t| now.duration_since(t));
        let fate = std::mem::take(&mut self.round_fate);
        let prior = self.delivered_rate;
        self.delivered_rate = if elapsed.is_zero() {
            0.
        } else {
            (fate.sent - fate.lost) / elapsed.as_secs_f64()
        };
        self.line_round(fate);
        self.finish_round();
        let growth = queue.unwrap_or_default().saturating_sub(self.last_queue);
        if let Some(value) = queue {
            self.last_queue = value;
        }
        if self.mode != Mode::Startup || self.holding() {
            return;
        }
        let peak = self.bandwidth();
        if !s.limited && !self.filled {
            if self.reached_previous_rate() {
                self.filled = true;
            } else if peak >= 1.25 * self.growth {
                self.growth = peak;
                self.flat = 0;
            } else {
                self.flat += 1;
                self.filled = self.flat >= 3;
            }
            self.filled |= !elapsed.is_zero()
                && growth > elapsed / 2
                && growth > self.min_rtt / 4
                && self.delivered_rate <= 1.25 * prior;
            if !self.filled && queue.is_some() && !self.min_rtt.is_zero() {
                if self.trip > self.min_rtt * 5 / 4 + Duration::from_millis(2) {
                    if self.inflated == 0 {
                        self.inflated_rate = peak;
                    }
                    self.inflated += 1;
                    if self.inflated >= 3 {
                        self.filled = peak <= 1.25 * self.inflated_rate;
                        self.inflated = 0;
                    }
                } else {
                    self.inflated = 0;
                }
            }
        }
        let top = prior.max(self.delivered_rate);
        if self.losses >= 2 && top > 0. && prior.min(self.delivered_rate) >= 0.6 * top {
            if top < peak {
                self.rates.clear();
                self.rates.push_back((self.bw_round, top));
            }
            self.filled = true;
        }
    }
    fn probe_rtt(&mut self, share: f64) {
        self.mode = Mode::ProbeRtt;
        self.probe_share = share;
        self.probe_from = None;
        self.probe_min = None;
    }
    fn held(&self, rtt: Duration) -> bool {
        self.mode == Mode::ProbeBw && rtt > self.min_rtt + self.own + self.keep()
    }
    pub fn observe(&mut self, now: Instant, mut s: Sample) {
        s.inflight = s.inflight.saturating_sub(self.unheard());
        self.recent_min = self.least.add(now, s.rtt);
        let back = if let Some(q) = s.queue {
            self.queue_min = Some(self.queue_min.unwrap_or(q).min(q));
            s.rtt.saturating_sub(self.recent_min.saturating_add(q))
        } else {
            Duration::ZERO
        };
        s.rtt -= back;
        let (trip, ret) = self.delay.get_or_insert((s.rtt, back));
        *trip = (*trip).min(s.rtt);
        *ret = (*ret).min(back);
        self.sample_queue(&s);
        self.count(s.origin, s.bytes as f64, s.missing as f64);
        if s.prior >= self.boundary {
            self.round_start(now, &s);
        }
        if s.rate > 0. && (!s.limited || s.rate > self.bandwidth()) {
            let rate = s.rate.min(self.ceiling.unwrap_or(f64::MAX));
            self.record_rate(rate);
            self.fed |= !s.limited;
            self.sampled |= !s.limited;
        }
        let expired = self
            .min_at
            .is_some_and(|at| now.duration_since(at) > HORIZON);
        if let Some((sent, rtt)) = self.previous.replace((s.sent, s.rtt))
            && self.held(s.rtt)
        {
            let increase = s.rtt.saturating_sub(rtt);
            if increase > s.rtt.saturating_sub(self.min_rtt) / 2
                && increase > s.sent.saturating_duration_since(sent) * 2
            {
                self.min_rtt = s.rtt;
                self.min_at = Some(now);
            }
        }
        if self.min_rtt.is_zero()
            || s.rtt <= self.min_rtt
            || (expired && s.limited && self.mode != Mode::ProbeRtt)
        {
            if self.min_rtt.is_zero() || s.rtt > self.min_rtt || s.rtt < self.own {
                self.own = s.rtt;
            }
            self.min_rtt = s.rtt;
            self.min_at = Some(now);
        } else if s.rtt <= self.min_rtt + self.keep() && self.mode != Mode::ProbeRtt {
            self.min_at = Some(now);
        }
        match self.mode {
            Mode::Startup if self.filled => self.begin_drain(),
            Mode::Startup => {}
            Mode::Drain => {
                if s.inflight as f64 <= self.bdp().floor() * self.loss_factor() {
                    self.line.drained = true;
                    if !self.line.pending {
                        self.enter_bw(now);
                        if !s.limited && self.held(self.trip) {
                            self.probe_rtt(1.);
                        }
                    }
                }
            }
            Mode::ProbeBw if self.paused(now) => {}
            Mode::ProbeBw => self.advance(now, &s, self.last_queue),
            Mode::ProbeRtt => {
                if let Some(round) = self.probe_from {
                    self.probe_min = Some(self.probe_min.unwrap_or(s.rtt).min(s.rtt));
                    if self.round >= round {
                        self.min_rtt = self.probe_min.take().unwrap();
                        self.own = self.min_rtt;
                        self.trip = self.min_rtt;
                        self.min_at = Some(now);
                        self.probe_from = None;
                        if self.filled {
                            self.enter_bw(now)
                        } else {
                            self.mode = Mode::Startup
                        }
                    }
                } else if s.inflight <= self.flight() {
                    self.boundary = s.delivered;
                    self.probe_from = Some(self.round + 1)
                }
            }
        }
        if self.mode != Mode::ProbeRtt
            && !self.paused(now)
            && (self
                .min_at
                .is_some_and(|at| now.duration_since(at) > HORIZON)
                || !s.limited && self.held(self.trip))
        {
            self.probe_rtt(0.5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tick(c: &mut Controller, now: Instant, n: u64, ms: u64, limited: bool) {
        let rtt = Duration::from_millis(ms);
        let origin = c.origin(limited);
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
                bytes: 40000,
                missing: 0,
                origin,
                queue: None,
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
    fn size_trace() {
        let base = Instant::now();
        let trip = Duration::from_millis(40);
        for offset in 0..5 {
            let mut c = Controller::default();
            for n in 0..=16u64 {
                let size = [508, 948, 1273, 1452, 2048][(n as usize + offset) % 5];
                c.resize(size);
                if n == 0 {
                    assert_eq!(c.window(), u64::from(size) * 32);
                    assert!(c.short_offer(0, u64::from(size) - 1));
                    assert!(!c.short_offer(0, u64::from(size)));
                }
                println!(
                    "ceiling {offset} {n} {size} {} {} {} {:.3} {:.0}",
                    c.first() as usize,
                    c.window(),
                    c.bdp() as u64,
                    c.rate(trip),
                    c.bandwidth()
                );
                tick(&mut c, base + Duration::from_millis(n * 50), n, 40, false);
                if n == 5 {
                    c.phase = 7;
                }
            }
        }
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
    fn feedback_trace() {
        let base = Instant::now();
        for case in 0..4 {
            let mut c = Controller::default();
            for n in 0u64..24 {
                let now = base + Duration::from_millis(100 * n);
                let delay = match case {
                    0 => {
                        if n > 0 {
                            15
                        } else {
                            0
                        }
                    }
                    1 => 5 * (n % 5),
                    _ => 0,
                };
                let rtt = Duration::from_millis(40 + delay);
                let queue = Duration::from_millis(if case == 0 { delay } else { 0 });
                let rate = if case == 2 && n >= 7 {
                    1e6 * (1.4f64).powi(n.min(13) as i32 - 6)
                } else {
                    1e6
                };
                let limited = case == 3 && n < 8;
                let origin = c.origin(limited);
                c.observe(
                    now,
                    Sample {
                        sent: now - rtt,
                        prior: n * 40000,
                        delivered: (n + 1) * 40000,
                        inflight: 0,
                        rate,
                        rtt,
                        limited,
                        bytes: 40000,
                        missing: 0,
                        origin,
                        queue: Some(queue),
                    },
                );
                let mode = match c.mode {
                    Mode::Startup => "startup",
                    Mode::Drain => "drain",
                    Mode::ProbeBw => "probe-bw",
                    Mode::ProbeRtt => "probe-rtt",
                };
                println!(
                    "sample {case}.{n} {mode} {:.3} {} {:.0}",
                    c.gain(),
                    c.window(),
                    c.bandwidth()
                );
                if c.mode == Mode::ProbeBw && c.history.current == 1 {
                    c.phase = 7;
                }
            }
        }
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
