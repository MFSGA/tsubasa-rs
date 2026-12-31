//! Delivery questions and idle path samples have different costs. A
//! question needs a report. A sample only keeps the estimates current.
use super::{Duration, Instant, Route, Routes, alarm::answer_time};
use rand_core::{OsRng, RngCore};

fn jitter() -> f64 {
    0.5 + f64::from(OsRng.next_u32()) / 4294967296.
}

pub(super) fn probe(ask: bool) -> Vec<u8> {
    if ask {
        return vec![0x43];
    }
    let mut frame = vec![0; 1 + OsRng.next_u32() as usize % 8];
    frame[0] = 3;
    frame
}

#[derive(Default)]
pub(super) struct Inbound {
    last: Option<u64>,
    aged: Option<Instant>,
    sent: f64,
    received: f64,
}
impl Inbound {
    pub(super) fn add(&mut self, packet: u64, now: Instant) {
        if let Some(at) = self.aged {
            let dt = now.saturating_duration_since(at);
            if dt > Duration::from_millis(15) {
                let decay = (-dt.as_secs_f64() / 15.).exp();
                self.sent *= decay;
                self.received *= decay;
                self.aged = Some(now);
            }
        } else {
            self.aged = Some(now);
        }
        if let Some(high) = self.last {
            self.sent += packet.saturating_sub(high) as f64;
            self.received += 1.;
            self.last = Some(high.max(packet));
        } else {
            self.last = Some(packet);
        }
    }
    pub(super) fn samples(&self) -> f64 {
        self.sent
    }
    pub(super) fn loss(&self) -> f64 {
        if self.sent > 0. {
            (1. - self.received / self.sent).clamp(0., 1.)
        } else {
            0.
        }
    }
}

#[derive(Default)]
pub(super) struct Watch {
    pub(super) inbound: Inbound,
    pub(super) last_send: Option<Instant>,
    pub(super) questions: u32,
    pub(super) total: u64,
    asked: Option<Instant>,
    wait: Duration,
    need: u32,
    down: bool,
    crossed: u64,
    draw: Option<f64>,
}
impl Watch {
    pub(super) fn answered(&mut self) {
        self.asked = None;
        self.questions = 0;
        self.down = false;
    }
    pub(super) fn sampled(&mut self, crossed: u64) {
        self.draw = Some(jitter());
        self.crossed = crossed;
    }
    fn dead(&self, now: Instant) -> bool {
        self.down
            || self.questions > 0
                && self.questions >= self.need
                && self
                    .asked
                    .is_some_and(|at| now.duration_since(at) >= self.wait)
    }
    fn retry(&self, now: Instant, busy: bool, rest: bool) -> Option<Instant> {
        let at = self.asked?;
        if !self.dead(now) {
            return Some(at + self.wait);
        }
        if rest {
            return None;
        }
        let shift = if busy {
            0
        } else {
            self.questions.saturating_sub(self.need).min(5)
        };
        Some(at + Duration::from_millis((1000 << shift) - 3))
    }
    #[cfg(test)]
    pub(super) fn simulate(&mut self, at: Instant, n: u32, need: u32, wait: Duration) {
        self.asked = (n > 0).then_some(at);
        self.questions = n;
        self.need = need;
        self.wait = wait;
    }
}
impl Route {
    pub(in crate::session) fn silent(&self, now: Instant) -> bool {
        self.watch.dead(now)
    }
    fn counts(&self) -> [(f64, f64); 2] {
        let p = &self.path.rates;
        let back = &self.watch.inbound;
        [
            (p.loss() * p.samples(), p.samples()),
            (back.loss() * back.samples(), back.samples()),
        ]
    }
}
fn threshold(ways: [(f64, f64); 2], total: [(f64, f64); 2]) -> u32 {
    let mut answer = 1.;
    for ((all, count), (lost, n)) in total.into_iter().zip(ways) {
        let prior = (all - lost + 1.) / (count - n + 2.);
        let loss = ((lost + 2. * prior) / (n + 2.)).max(1. / (count + 2.));
        answer *= 1. - loss;
    }
    ((1e-6f64.ln() / (1. - answer).min(0.75).ln()).ceil() as u32).max(1)
}
impl Routes {
    pub(super) fn need(&self, id: usize, now: Instant) -> u32 {
        let mut total = [(0., 0.); 2];
        let mut last = None;
        for r in self.entries.iter().filter(|r| r.open) {
            last = last.max(r.high_at);
            for (sum, (lost, n)) in total.iter_mut().zip(r.counts()) {
                sum.0 += lost;
                sum.1 += n;
            }
        }
        let need = threshold(self.entries[id].counts(), total);
        if last.is_some_and(|at| now.duration_since(at) > Duration::from_secs(60)) {
            need.min(2)
        } else {
            need
        }
    }
    pub(super) fn asked(&mut self, id: usize, now: Instant) {
        if self.entries[id].watch.questions == 0 {
            let need = self.need(id, now);
            let r = &mut self.entries[id];
            let wait = answer_time(&r.path);
            r.watch.need = need;
            r.watch.wait = if r.path.minimum.is_zero() {
                wait.min(Duration::from_millis(250))
            } else {
                wait
            };
        }
        let w = &mut self.entries[id].watch;
        w.down = w.dead(now);
        w.asked = Some(now);
        w.questions = w.questions.saturating_add(1);
        w.total = w.total.saturating_add(1);
    }
    pub(super) fn resting(&self, now: Instant) -> bool {
        !self.busy_at(now)
            && self
                .entries
                .iter()
                .any(|r| r.open && r.active && !r.silent(now))
    }
    pub(super) fn probe_at(&self, id: usize, now: Instant, rest: bool) -> Option<(Instant, bool)> {
        let r = &self.entries[id];
        if !r.open {
            return None;
        }
        // A locally attached socket must teach the far end its return
        // address even when no streams are busy. The first KEEP requests
        // counters. Later samples use the ordinary question clock.
        if id != 0 && r.socket.is_some() && r.watch.total == 0 {
            return Some((self.epoch, true));
        }
        let busy = self.busy_at(now);
        let w = &r.watch;
        let query = if w.asked.is_some() {
            w.retry(now, busy, rest)
        } else {
            r.alarm.deadline(&r.path)
        };
        let sample = if rest || self.entries.len() == 1 || r.stale || r.silent(now) {
            None
        } else {
            let last = w.last_send.unwrap_or(self.epoch);
            let (base, ms, worth) = if !busy {
                (last, 5000, 0)
            } else if let Some(began) = self.began
                && w.last_send.is_none_or(|t| t < began)
            {
                (began, 10, 0)
            } else if self.limit() > 0 && r.path.measured_packets < 800 {
                (last, 10, 0)
            } else if r.path.rates.samples() < 60. {
                (last, 10, 4)
            } else {
                (last, 100, 4)
            };
            let at = base + Duration::from_millis(ms).mul_f64(w.draw.unwrap_or(1.));
            (at > now || self.crossed.saturating_sub(w.crossed) >= worth).then_some(at)
        };
        match (query, sample) {
            (Some(at), Some(s)) if s < at => Some((s, false)),
            (Some(at), _) => Some((at, true)),
            (_, Some(at)) => Some((at, false)),
            _ => None,
        }
    }
    pub(in crate::session) fn next_probe(&self, now: Instant) -> Option<Instant> {
        let rest = self.resting(now);
        (0..self.entries.len())
            .filter_map(|i| self.probe_at(i, now, rest).map(|v| v.0))
            .min()
    }
}

#[test]
fn watch_trace() {
    let mut at = Instant::now();
    for n in 0_u64..32 {
        let mut back = Inbound::default();
        let mut high = 0;
        for i in 0..64 {
            if i % 7 != 4 {
                high += 1 + (i * 19 + n * 11) % 4;
            }
            at += Duration::from_micros((i * 1767 + n * 831) % 32141);
            back.add(high, at);
            println!("in {n} {i} {:.6} {:.6}", back.loss(), back.samples());
            let paths = [
                ((n % 5) as f64, (n * 23 + 6) as f64),
                ((i % 8) as f64, (i * 3 + 9) as f64),
            ];
            let total = [
                (paths[0].0 + (i % 4) as f64, paths[0].1 + (i * 7) as f64),
                (paths[1].0 + (n % 7) as f64, paths[1].1 + (n * 19) as f64),
            ];
            let mut w = Watch::default();
            w.simulate(
                at,
                i as u32 + 1,
                threshold(paths, total),
                Duration::from_millis(20 + n * 2),
            );
            let now = at + Duration::from_millis(i * 7 % 115);
            let ms = w
                .retry(now, i % 3 == 1, i % 3 == 0)
                .map_or(-1, |t| t.duration_since(at).as_millis() as i64);
            println!("watch {n} {i} {} {} {ms}", w.need, w.dead(now));
        }
    }
}
