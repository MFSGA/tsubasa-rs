//! A responder can lose a return route during an idle interval. Prefer
//! recently heard paths without retiring or renumbering existing lanes.
use super::{Duration, Instant, Routes};

impl Routes {
    pub(in crate::session) fn new(responder: bool, compact: bool) -> Self {
        Self {
            responder,
            compact,
            ..Self::default()
        }
    }
    pub(in crate::session) fn heard(&mut self, id: usize, now: Instant, counter: u64) {
        let r = &mut self.entries[id];
        r.watch.inbound.add(counter & ((1u64 << 56) - 1), now);
        if r.stats.packets == 0 || counter > r.stats.highest {
            r.high_at = Some(now);
        }
        r.stale = false;
    }
    fn age(&mut self, now: Instant) {
        let mut latest = None;
        for (i, r) in self.entries.iter().enumerate() {
            if r.high_at > latest {
                latest = r.high_at;
                self.held = i;
            }
        }
        let Some(latest) = latest else { return };
        for r in &mut self.entries {
            r.stale = r.high_at.is_some_and(|at| {
                now.duration_since(at) > Duration::from_secs(20)
                    && latest.saturating_duration_since(at) > Duration::from_secs(2)
            });
        }
    }
    pub(in crate::session) fn activity(&mut self, now: Instant, busy: bool) {
        if !self.busy_at(now) {
            if self.responder && self.entries.len() > 1 {
                self.age(now);
            }
            if busy {
                self.began = Some(now);
            }
        }
        if busy {
            self.busy = Some(now);
            self.crossed = self.crossed.saturating_add(1);
        }
    }
    pub(in crate::session) fn stream_paths(&mut self, now: Instant) -> (u16, usize, u16) {
        self.activity(now, false);
        self.evaluate(now);
        let timed = self.entries.iter().enumerate().fold(0u16, |bits, (i, r)| {
            bits | (u16::from(r.path.direction.limits().is_some()) << i)
        });
        let (ids, stale) = self.candidates(now, timed);
        (ids, self.limit(), stale)
    }
    fn candidates(&self, now: Instant, timed: u16) -> (u16, u16) {
        let mut stale = 0u16;
        if self.responder && self.compact {
            for (i, r) in self.entries.iter().enumerate() {
                stale |= u16::from(r.stale) << i;
            }
        }
        let mut ids = 0u16;
        let primary = &self.entries[self.steady];
        if self.compact
            && timed.count_ones() > 1
            && (timed & (1 << self.steady) != 0 || primary.silent(now))
        {
            for (i, r) in self.entries.iter().enumerate() {
                if timed & (1 << i) != 0 && r.open && !r.silent(now) {
                    ids |= 1 << i;
                }
            }
        }
        if ids == 0 {
            ids = 1
                << if stale & (1 << self.steady) != 0 {
                    self.held
                } else {
                    self.steady
                };
        }
        if ids & !stale == 0 {
            // A newly heard return route may have no delivery timing yet.
            if stale & (1 << self.held) == 0 {
                ids = 1 << self.held;
            }
            stale = 0;
        }
        (ids, stale)
    }
}

#[test]
fn idle_trace() {
    let mut routes = Routes::new(true, true);
    routes.entries.resize_with(4, Default::default);
    let ages = [
        0, 1, 2000, 2001, 3000, 18999, 19999, 20000, 20001, 22000, 22001, 32000,
    ];
    let now = Instant::now() + Duration::from_secs(40);
    for n in 0..2048 {
        routes.steady = n % 4;
        let timed = (n * 11 / 4) % 16;
        let dead = (n * 7 / 26) % 16;
        for (i, r) in routes.entries.iter_mut().enumerate() {
            let ms = ages[(n * (i + 1) + i * 7 + n / 3) % ages.len()];
            r.high_at = Some(now - Duration::from_millis(ms));
            r.open = true;
            r.watch.simulate(
                now - Duration::from_secs(1),
                if dead & (1 << i) != 0 { 4 } else { 0 },
                3,
                Duration::from_millis(20),
            );
        }
        routes.age(now);
        let stale = routes
            .entries
            .iter()
            .enumerate()
            .fold(0, |m, (i, r)| m | (usize::from(r.stale) << i));
        let (mask, doubt) = routes.candidates(now, timed as u16);
        println!("idle {n} {} {stale} {mask} {doubt}", routes.held);
    }
}

#[test]
fn candidate_mask_includes_the_last_route_and_a_fallback() {
    let now = Instant::now();
    let mut routes = Routes::new(true, true);
    routes
        .entries
        .resize_with(crate::auth::PATHS, Default::default);
    for id in 0..crate::auth::PATHS {
        routes.entries[id].open = true;
        routes.heard(id, now, 1);
    }
    routes.steady = crate::auth::PATHS - 1;
    assert_eq!(routes.candidates(now, u16::MAX), (u16::MAX, 0));
    assert_eq!(routes.candidates(now, 0), (1 << routes.steady, 0));
}

#[test]
fn another_arrival_restores_a_return_path() {
    let start = Instant::now();
    let mut routes = Routes::new(true, true);
    routes.entries.resize_with(2, Default::default);
    for r in &mut routes.entries {
        r.open = true;
    }
    routes.heard(0, start, 1);
    let now = start + Duration::from_secs(21);
    routes.heard(1, now, 1);
    routes.activity(now, true);
    assert_eq!(routes.pick(now), 1);
    assert_eq!(routes.candidates(now, 3), (0b11, 1));
    routes.heard(0, now, 2);
    assert_eq!(routes.candidates(now, 3), (0b11, 0));
    routes.compact = false;
    assert_eq!(routes.candidates(now, 3), (0b01, 0));
}
