//! A full byte window can pause one lane while other paths still send.
//! An empty application queue instead protects the end of the whole
//! transfer, including stripes that happened to close at their limit.
use super::*;

#[derive(Clone, Copy, Default)]
pub(super) enum Stop {
    #[default]
    Done,
    Running,
    Waiting {
        at: Instant,
        held: bool,
    },
}

impl Stop {
    pub(super) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Waiting { at, .. } => Some(*at),
            _ => None,
        }
    }
    fn mark(&mut self, now: Instant, held: bool, size: usize, full: usize) {
        match self {
            Self::Running => {
                let wait = if held && size < full.saturating_mul(15) / 16 {
                    Duration::from_nanos((QUIET.as_nanos() * size as u128 / full as u128) as u64)
                } else {
                    QUIET
                };
                *self = Self::Waiting {
                    at: now + wait,
                    held,
                };
            }
            Self::Waiting { held: old, .. } => *old &= held,
            Self::Done => {}
        }
    }
}

impl Block {
    fn protect(&mut self, past: u64, held: bool, final_pass: bool) {
        if self.cut == 0 || self.brief.is_some() {
            return;
        }
        self.tail = true;
        let k = self.members.len();
        if self.received == k {
            return;
        }
        let passed = self.members.partition_point(|(pn, _)| *pn < past);
        let missing = passed.saturating_sub(self.received) * self.cut;
        let job = Demand {
            k,
            cut: self.cut,
            flying: k - passed,
            need: missing.saturating_sub(self.received_repairs),
            tail: true,
            small: self.size <= 512,
            critical: final_pass || !held && self.critical(),
        };
        let credit = self.received_repairs.saturating_sub(missing);
        let policy = Policy {
            limited: self.policy.limited || self.sooner,
            ..self.policy
        };
        let goal = policy.tail_budget(&job, credit, held);
        self.due = self.due.max(goal.saturating_sub(self.repairs.len()));
    }
}

impl Encoder {
    pub(super) fn next_repair(&self, avoid: u16) -> Option<&Block> {
        self.blocks
            .values()
            .filter(|b| b.due > 0 && avoid & (1 << b.lane) == 0)
            .min_by_key(|b| (b.brief.is_none(), !b.sooner && b.size > 512))
    }

    pub(in crate::streams) fn bulk_owed(&self) -> bool {
        self.next_repair(0)
            .is_some_and(|b| b.brief.is_none() && !b.sooner && b.size > 512)
    }

    pub(in crate::streams) fn prompt(&self) -> Option<bool> {
        self.next_repair(0).map(|b| b.tail)
    }

    pub(in crate::streams) fn stop(&mut self, now: Instant, held: bool, size: usize) {
        if !self.active() {
            return;
        }
        if held {
            self.stops[self.lane].mark(now, true, size, self.policy.mss);
        } else {
            for state in &mut self.stops {
                state.mark(now, false, size, self.policy.mss);
            }
        }
    }

    pub(super) fn expire_stop(&mut self, lane: usize, now: Instant, mtu: usize) {
        let Stop::Waiting { at, held } = self.stops[lane] else {
            return;
        };
        if now < at {
            return;
        }
        self.stops[lane] = Stop::Done;
        let open = self.open[lane];
        self.close(lane, mtu, false, false);
        let past = self.far.1.max(self.ways[lane]);
        if held {
            if let Some(b) = open.and_then(|n| self.blocks.get_mut(&n)) {
                self.estimates.apply(b);
                b.protect(past, true, false);
            }
        } else {
            self.certify = true;
            for b in self.blocks.values_mut().filter(|b| b.lane == lane) {
                self.estimates.apply(b);
                b.protect(past, false, false);
            }
        }
    }

    // Run once the first round of repairs and all other work have left.
    pub(in crate::streams) fn certainty(&mut self) {
        if !std::mem::take(&mut self.certify) {
            return;
        }
        for b in self.blocks.values_mut().filter(|b| b.tail) {
            self.estimates.apply(b);
            b.protect(self.far.1.max(self.ways[b.lane]), false, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_trace() {
        let at = Instant::now();
        for i in 0..1024usize {
            let mut e = Encoder::default();
            let mtu = 560 + i * 107 % 853;
            e.policy.mss = 1452;
            e.policy.limited = i % 5 == 2;
            e.policy.loss.remember((i * 7 % 211) as f64 / 1000.);
            let k = 1 + i * 11 % 64;
            let passed = i * 13 % (k + 1);
            e.ways[0] = passed as u64 + 1;
            e.blocks.insert(
                1,
                Block {
                    policy: e.policy,
                    received: passed.saturating_sub(i % 3),
                    received_repairs: i % 5,
                    repairs: VecDeque::from(vec![(100, 0); i % 7]),
                    cut: if i % 3 == 1 { 1 } else { 2 },
                    size: k * 300,
                    members: (1..=k as u64).map(|n| (n, Arc::default())).collect(),
                    ..Block::default()
                },
            );
            let more = 1 + i * 13 % 17;
            let first = 1 + k as u64;
            e.open[0] = Some(first);
            e.stops[0] = Stop::Running;
            e.blocks.insert(
                first,
                Block {
                    policy: e.policy,
                    sooner: i % 11 < 3,
                    size: more * 200,
                    longest: 200,
                    members: (first..first + more as u64)
                        .map(|n| (n, Arc::default()))
                        .collect(),
                    ..Block::default()
                },
            );
            e.stop(at, i % 4 != 0, mtu + 40);
            if i % 4 == 1 {
                e.stop(at + Duration::from_micros(1), false, mtu + 40);
            }
            let when = e.quiet().unwrap();
            e.expire_stop(0, when, mtu);
            print!("quiet {i} {}", (when - at).as_nanos());
            for _ in 0..2 {
                for b in e.blocks.values_mut() {
                    print!(" {} {}", b.tail, b.due);
                    b.repairs.extend(std::iter::repeat_n((101, 0), b.due));
                    b.due = 0;
                }
                e.certainty();
            }
            println!();
        }
    }

    #[test]
    fn pacing_wait_keeps_partial_groups_and_drained_exact_group_gets_protected() {
        let mut e = Encoder::default();
        let now = Instant::now();
        e.policy.loss.remember(0.005);
        e.member(1, &mut vec![1; 900], now, 1400, false, Packing::default());
        e.expire(2, now + QUIET * 4, 1400);
        assert_eq!(e.open[0], Some(1));
        e.stop(now + QUIET * 4, true, 1400);
        for pn in 2..=64 {
            e.member(
                pn,
                &mut vec![1; 900],
                now + QUIET * 4,
                1400,
                false,
                Packing::default(),
            );
        }
        assert!(e.quiet().is_none());
        assert!(!e.owed());
        e.stop(now + QUIET * 4, false, 1400);
        e.expire(65, now + QUIET * 5, 1400);
        assert!(e.blocks[&1].tail && e.owed());
        assert_eq!(e.prompt(), Some(true));
        assert!(e.quiet().is_none());
    }
}
