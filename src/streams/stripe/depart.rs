//! A path that stops answering cannot supply the symbols still on it.
//! Release only that path's outstanding packets. The stream byte ranges
//! and the packet numbers of the original stripe stay unchanged.
use super::*;

impl Block {
    fn demand(&self, missing: usize) -> Demand {
        Demand {
            k: self.members.len(),
            cut: self.cut,
            flying: 0,
            need: (missing * self.cut).saturating_sub(self.received_repairs),
            tail: false,
            small: self.size <= 512,
            critical: self.critical(),
        }
    }

    pub(super) fn replace_missing(&mut self, missing: usize, again: f64, retired: bool) {
        if missing > 0
            && (retired || missing != self.last_missing || self.repairs.is_empty() && self.due == 0)
        {
            let work = self.demand(missing);
            if work.need > 0 {
                let goal = if self.brief.is_some() {
                    self.policy.brief_retry(&work, again)
                } else {
                    self.policy.budget(&work)
                };
                self.due = goal.saturating_sub(self.repairs.len());
            } else if self.repairs.is_empty()
                && self.due == 0
                && self.sent < (4 * work.k + 8) as u32
            {
                self.due = 1;
            }
        }
        self.last_missing = missing;
    }
}

impl Encoder {
    pub(in crate::streams) fn depart(&mut self, mask: u16, next: u64) {
        if mask == 0 {
            return;
        }
        let gone = |id: usize| mask & (1 << id) != 0;
        for (lane, way) in self.ways.iter_mut().enumerate() {
            if gone(lane) {
                *way = (*way).max(next);
                self.open[lane] = None;
                self.stops[lane] = quiet::Stop::Done;
            }
        }
        if self
            .interactive
            .is_some_and(|(first, _, _)| gone(self.blocks[&first].lane))
        {
            self.interactive = None;
        }
        if self
            .schedule
            .open
            .is_some_and(|(first, _)| gone(self.blocks[&first].lane))
        {
            self.schedule.open = None;
        }
        let limit = |lane: usize| self.far.1.max(self.ways[lane]);
        self.blocks.retain(|_, b| {
            let k = b.members.len();
            if gone(b.lane) && b.cut == 0 {
                // The receiver has not seen a whole-packet repair for
                // an open stripe. Halves fit a narrower surviving path.
                b.cut = 2;
                self.stats.groups += 1;
                self.stats.datagram_groups += u64::from(b.brief.is_some());
                self.stats.interactive_groups += u64::from(b.interactive);
                self.stats.largest_group = self.stats.largest_group.max(k);
                if b.received == k {
                    if b.brief.is_some() {
                        self.briefs -= 1;
                    }
                    return false;
                }
            }
            let previous = b.repairs.len();
            b.repairs.retain(|&(pn, id)| pn >= limit(id));
            if let Some(brief) = &mut b.brief {
                brief.settle(false, limit);
            }
            if b.cut != 0 && (gone(b.lane) || previous != b.repairs.len()) {
                let passed = b.members.partition_point(|(pn, _)| *pn < limit(b.lane));
                let missing = passed.saturating_sub(b.received);
                let before = b.due;
                b.replace_missing(missing, self.again, true);
                self.stats.rerouted_repairs += b.due.saturating_sub(before) as u64;
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn departure_trace() {
        for i in 0..1024usize {
            let mut e = Encoder::default();
            let lane = i % 2;
            let k = 1 + i * 13 % 64;
            let got = i * 47 % k;
            let cut = if i % 3 == 0 { 1 } else { 2 };
            let n = i * 77 % 21;
            let mut b = Block {
                lane,
                cut,
                received: got,
                received_repairs: n / 2,
                members: (0..k).map(|j| (5 + 2 * j as u64, vec![])).collect(),
                repairs: (0..n).map(|j| (170 + j as u64, (i + j) % 2)).collect(),
                ..Default::default()
            };
            b.sent = n as u32;
            e.ways[0] = i as u64 * 91 % 193;
            e.ways[1] = i as u64 * 11 % 145;
            e.blocks.insert(5, b);
            e.depart(2, 201);
            let b = &e.blocks[&5];
            let fly = b
                .members
                .iter()
                .filter(|(pn, _)| *pn >= e.ways[lane])
                .count();
            let missing = k.saturating_sub(got + fly);
            let demand = b.demand(missing);
            println!(
                "depart {i} {} {} {fly} {} {} {missing} {}",
                e.ways[0],
                e.ways[1],
                b.repairs.len(),
                demand.cut,
                demand.need
            );
        }
    }

    #[test]
    fn lose_one_lane_then_move_on_a_resurrected_number() {
        let now = Instant::now();
        let mut e = Encoder::default();
        for i in 1..=6 {
            e.lane = i as usize % 2;
            e.member(i, &mut vec![1; 900], now, 1400, false, Packing::default());
        }
        e.blocks.get_mut(&1).unwrap().received = 1;
        e.depart(2, 7);
        assert_eq!(e.ways[0..2], [0, 7]);
        assert_eq!(e.blocks[&1].cut, 2);
        assert_eq!(e.blocks[&1].due, 4);
        assert_eq!(e.blocks[&2].cut, 0);
        assert_eq!(e.stats.rerouted_repairs, 4);
        e.lane = 0;
        assert!(e.parity(7, now, 1400, 2).is_some());
        e.depart(2, 8);
        assert_eq!(e.blocks[&1].due, 3);
        assert_eq!(e.stats.rerouted_repairs, 4);
        e.lane = 1;
        e.member(8, &mut vec![2; 900], now, 1400, false, Packing::default());
        assert_eq!(e.open[1].unwrap(), 8);
        assert_eq!(e.open[0].unwrap(), 2);
        assert_eq!(e.blocks[&8].received, 0);
        e.depart(1, 9);
        assert_eq!(e.blocks[&1].due, 4);
        assert_eq!(e.blocks[&2].due, 6);
        assert_eq!(e.stats.rerouted_repairs, 11);
    }

    #[test]
    fn leaving_a_path_closes_both_deadlines() {
        let mut e = Encoder::default();
        let now = Instant::now();
        let rtt = Duration::from_millis(15);
        e.datagram(1, &mut vec![1; 200], now, 1400, rtt);
        e.account_brief(1, 200);
        assert_eq!(e.brief_flight(32), 232);
        e.depart(1, 2);
        assert_eq!(e.brief_flight(32), 0);
        assert!(e.schedule.open.is_none());
        e.member(
            2,
            &mut vec![1; 800],
            now,
            1400,
            false,
            Packing {
                trip: rtt,
                class: Class::Interactive,
                last: false,
            },
        );
        e.depart(1, 3);
        assert_eq!(e.stats.interactive_groups, 1);
        assert_eq!(e.stats.datagram_groups, 1);
        e.expire(3, now + Duration::from_secs(2), 1400);
        assert!(!e.blocks.contains_key(&1));
        assert_eq!(e.blocks[&2].due, 2);
    }
}
