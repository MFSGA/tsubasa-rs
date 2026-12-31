//! Outbound size discovery from per-path delivery counts and the 128-bit
//! receive bitmap. The short markers at both ends bracket a shuffled sweep.
use super::*;
use crate::path::{Path, Signal};
const STEPS: u16 = 8;
const RECHECK: Duration = Duration::from_secs(30);
const MAX_REST: Duration = Duration::from_secs(600);
const PROBE: u32 = u32::MAX;
// Only these fields are needed after a successful socket write.
// In particular, a Streams burst need not retain its plaintext.
pub(in crate::session) struct SentFrame {
    pub(in crate::session) flags: u8,
    probe: bool,
}
impl SentFrame {
    pub(in crate::session) fn new(frame: &[u8]) -> Self {
        Self {
            flags: frame[0],
            probe: frame[0] & 63 == 5 && frame.get(1..5) == Some(&PROBE.to_be_bytes()),
        }
    }
}

struct Trial {
    counter: u64,
    size: u16,
    arrived: bool,
}

#[derive(Default)]
pub(in crate::session) struct Reach {
    limit: Option<u16>,
    under: u16,
    over: u16,
    came: u16,
    whole: bool,
    tried: Vec<Trial>,
    waiting: Option<Instant>,
    stale: bool,
    next: Option<Instant>,
    guesses: u8,
    rest: Duration,
    answered: Option<Instant>,
    unanswered: u8,
    // Also cover a single path where all large datagrams vanish and
    // there is no mixed-size report to initiate the search.
    pending: Option<(Instant, u16)>,
}
pub(super) fn probe(round: u32, size: u16, overhead: usize) -> Vec<u8> {
    let mut v = vec![5];
    v.extend(round.to_be_bytes());
    v.extend(size.to_be_bytes());
    v.resize(size as usize - overhead, 0);
    v
}
impl Reach {
    pub(in crate::session) fn measured(&self) -> Option<u16> {
        self.limit
    }
    pub(super) fn limit(&self) -> u16 {
        self.limit.unwrap_or(u16::MAX)
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.waiting
            .or(self.next)
            .or_else(|| self.pending.map(|(at, _)| at + WAIT))
    }
    fn resting(&self, now: Instant) -> bool {
        self.answered
            .is_some_and(|at| now.saturating_duration_since(at) < self.rest)
    }
    pub(in crate::session) fn note(&mut self, ctr: u64, size: u16, frame: &SentFrame) {
        if frame.probe {
            if self.waiting.is_some() && self.tried.len() < 10 {
                self.tried.push(Trial {
                    counter: ctr,
                    size,
                    arrived: false,
                });
            }
        } else if size > FLOOR
            && matches!(frame.flags & 63, 1 | 2 | 7 | 8 | 15 | 19..=24)
            && self.waiting.is_none()
            && self.next.is_none()
            && !self.resting(Instant::now())
        {
            let (_, largest) = self.pending.get_or_insert_with(|| (Instant::now(), size));
            *largest = (*largest).max(size);
        }
    }
    pub(in crate::session) fn too_big(&mut self, size: u16) {
        self.begin(size.saturating_sub(1).max(FLOOR), Instant::now());
    }
    fn begin(&mut self, max: u16, now: Instant) {
        let under = (max / 2 + 48).max(FLOOR).min(max);
        self.limit = Some(under);
        self.under = under;
        self.over = max;
        self.came = 0;
        self.whole = false;
        self.next = Some(now);
        self.waiting = None;
        self.unanswered = 0;
        self.pending = None;
    }
    pub(super) fn inherit(&mut self, old: &Self, longest: u16, now: Instant) {
        if let Some(n) = old.limit.filter(|&n| n < longest) {
            *self = Self {
                limit: Some(n),
                under: n,
                over: longest,
                came: n,
                whole: true,
                next: Some(now),
                ..Default::default()
            };
        }
    }
    fn mark(&mut self, ctr: u64, bitmap: u128) -> bool {
        let mut longer = false;
        for t in &mut self.tried {
            if !t.arrived
                && let Some(delta) = ctr.checked_sub(t.counter)
                && delta < 128
                && bitmap & (1_u128 << delta) != 0
            {
                t.arrived = true;
                longer |= self.limit.is_some_and(|n| t.size > n);
            }
        }
        longer
    }
    fn suspend(&mut self, now: Instant, delay: Duration) {
        self.rest = delay.min(MAX_REST);
        self.answered = Some(now);
        self.next = Some(now + self.rest);
    }
    // True means this is the first confirmed limit for this sweep. A
    // delayed report may still extend it using the retained bitmap.
    fn answer(&mut self, longest: u16, now: Instant, path: &mut Path) -> bool {
        let most = self
            .tried
            .iter()
            .filter(|t| t.arrived)
            .map(|t| t.size)
            .max()
            .unwrap_or_default();
        let over = self
            .tried
            .iter()
            .map(|t| t.size)
            .filter(|&n| n > most)
            .min()
            .unwrap_or_default();
        if most > 0 {
            path.lengths.arrived(usize::from(most));
        }
        self.waiting = None;
        self.next = Some(now);
        self.unanswered = 0;
        if most >= longest {
            *self = Self {
                answered: Some(now),
                rest: (2 * self.rest).clamp(Duration::from_secs(1), MAX_REST),
                ..Default::default()
            };
        } else if most == 0 && self.came > 0 {
            self.came = 0;
        } else if most == 0 && self.under > FLOOR {
            self.under = (self.under / 2).max(FLOOR);
            self.over = over.max(self.under);
            self.whole = false;
            self.limit = Some(self.under);
        } else if most <= self.under && self.whole {
            if path.rates.loss() > 0.125 && self.guesses < 7 {
                self.suspend(now, Duration::from_millis(250 << self.guesses));
                self.guesses += 1;
            } else {
                self.guesses = 0;
                let first = self.rest < RECHECK;
                self.suspend(now, (2 * self.rest).max(RECHECK));
                return first;
            }
        } else {
            self.came = most.max(FLOOR);
            self.limit = Some(self.came);
            self.under = self.came;
            self.whole = over.saturating_sub(self.came) <= STEPS;
            self.over = if self.whole { longest } else { over };
        }
        false
    }
    pub(super) fn report(
        &mut self,
        v: &[u8],
        now: Instant,
        path: &mut Path,
        signal: Signal,
        limits: Limits,
    ) -> bool {
        if self
            .pending
            .is_some_and(|(_, n)| signal.delivered >= n as usize)
        {
            self.pending = None;
        }
        let gone = path.lengths.drops > 0 && path.lengths.drops <= limits.current as usize;
        if !limits.probed {
            if gone {
                self.limit = Some(
                    (path.lengths.drops as u16)
                        .saturating_sub(1)
                        .clamp(FLOOR, 1220),
                );
            }
            return gone;
        }
        let ctr = u64::from_be_bytes(v[1..9].try_into().unwrap());
        let asked = self.waiting.is_some() && self.tried.last().is_some_and(|t| ctr >= t.counter);
        if asked && !self.stale && ctr - self.tried[0].counter > 127 {
            self.waiting = None;
            self.stale = true;
            self.next = Some(now);
            return false;
        }
        let larger = self.mark(ctr, super::arrival_bitmap(v));
        if (larger && self.waiting.is_none()) || asked {
            self.stale = false;
            return self.answer(limits.longest, now, path);
        }
        let suspect =
            signal.suspect > 0 && signal.suspect <= limits.current as usize && !self.resting(now);
        if self.waiting.is_none() && (gone || suspect) && self.next.is_none_or(|t| t > now) {
            self.begin(limits.current, now);
        }
        false
    }

    pub(super) fn multipath(&mut self, active: bool) {
        // The first path may already have armed the single-path timer.
        self.pending = None;
        // Go drops an unanswered provisional limit when a path leaves
        // the active set. A confirmed ceiling and its recheck survive.
        if !active && self.came == 0 && self.limit.is_some() {
            *self = Self::default();
        }
    }
    pub(super) fn due(&mut self, now: Instant, max: u16, overhead: usize) -> Vec<Vec<u8>> {
        if self
            .pending
            .is_some_and(|(at, _)| now.saturating_duration_since(at) >= WAIT)
            && self.next.is_none()
            && self.waiting.is_none()
        {
            self.begin(max, now);
        }
        if let Some(deadline) = self.waiting
            && now >= deadline
        {
            self.waiting = None;
            self.unanswered += 1;
            if self.unanswered >= 4 {
                // The last marker can also be lost. Do not busy-loop or
                // leave a provisional ceiling installed indefinitely.
                self.suspend(now, RECHECK);
                return vec![];
            }
            self.next = Some(now);
            if self.came == 0 {
                self.under = FLOOR;
            }
        }
        if self.next.is_none_or(|at| at > now) {
            return vec![];
        }
        self.next = None;
        self.waiting = Some(now + WAIT);
        self.tried.clear();
        self.under = self.under.clamp(FLOOR, max);
        self.over = self.over.clamp(self.under, max);
        let mut sizes = [self.under; 10];
        for i in 1..=STEPS as usize {
            sizes[i] = self.under + (self.over - self.under) * i as u16 / STEPS;
            let j = 1 + (OsRng.next_u32() as usize % i);
            sizes.swap(i, j);
        }
        let mut frames: Vec<_> = sizes
            .into_iter()
            .map(|size| probe(PROBE, size, overhead))
            .collect();
        frames.last_mut().unwrap()[0] |= 0x40;
        frames
    }
}
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) current: u16,
    pub(super) longest: u16,
    pub(super) probed: bool,
}

#[cfg(test)]
mod tests;
