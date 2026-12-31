//! Review every reported stripe against the counters for its own lane.
//! A missing prefix on a slow path cannot stall work on a faster one.
use super::*;

impl Block {
    pub(super) fn demand(&self, missing: usize) -> Demand {
        Demand {
            k: self.members.len(),
            cut: self.cut,
            flying: 0,
            need: (missing * self.cut).saturating_sub(self.received_repairs),
            tail: self.tail,
            small: self.size <= 512,
            critical: self.critical(),
        }
    }

    pub(super) fn replace_missing(&mut self, missing: usize, again: f64, retired: bool) {
        let unchanged = self.last_missing == missing;
        self.last_missing = missing;
        if missing == 0 || unchanged && !retired && self.due != 0 {
            return;
        }
        let work = self.demand(missing);
        let flying = self.repairs.len();
        if work.need == 0 {
            // Enough symbols were reported but decoding could still need
            // one independent equation. Wait for sources and repairs
            // already in flight before sending this one extra symbol.
            if missing + self.received == work.k
                && flying == 0
                && self.due == 0
                && self.sent < (4 * work.k + 8) as u32
            {
                self.due = 1;
            }
            return;
        }
        if self.due == 0 && flying >= work.need {
            let p = self.policy.sizing().estimate(false, false);
            let sure = if work.critical { 0.999 } else { 0.97 };
            if crate::chance::at_least(flying, work.need, 1. - p) >= 1. - sure {
                return;
            }
        }
        let goal = if self.brief.is_some() {
            self.policy.brief_retry(&work, again)
        } else {
            self.policy.budget(&work)
        };
        self.due = goal.saturating_sub(flying);
    }
}

impl Encoder {
    // A closed stripe reported whole can be retired even with a hole in
    // front of it. A truncated report makes no statement about later stripes.
    pub fn reported(&mut self, t: &Tally, sent: &mut BTreeMap<u64, Sent>, mtu: usize) -> bool {
        if t.high < self.far.0 || t.settled < self.far.1 || t.next < self.far.2 {
            return false;
        }
        self.far = (t.high, t.settled, t.next);
        if let Some(n) = t.again {
            self.again = n as f64 / 1000.;
        }
        for (old, new) in self.ways.iter_mut().zip(t.ways) {
            *old = (*old).max(new);
        }
        let ways = self.ways;
        let limit = |lane: usize| t.settled.max(ways[lane]);
        sent.retain(|&pn, _| pn >= t.next);
        let named = t.stripes.keys().next_back().copied().unwrap_or(0);
        self.blocks.retain(|&first, b| {
            let k = b.members.len();
            let below = b.members.partition_point(|(n, _)| *n < t.next);
            let (got, reps) = match t.stripes.get(&first) {
                Some(Held::Whole) if b.cut != 0 => (k, 0),
                // An open stripe can grow after the receiver reports it.
                Some(Held::Whole) => return true,
                Some(Held::Partial { packets, repairs }) => {
                    ((*packets).min(k).max(below), *repairs)
                }
                _ if below == k => (k, 0),
                _ if first < limit(b.lane) && (!t.more || first < named) => (below, 0),
                _ => return true,
            };
            if let Some(d) = &mut b.brief {
                d.settle(got == k, limit);
            }
            b.received = got;
            b.received_repairs = reps;
            if got == k {
                for (pn, _) in &b.members {
                    sent.remove(pn);
                }
                if b.cut != 0 && b.brief.is_some() {
                    self.briefs -= 1;
                }
                // The next member may extend a fully received open stripe.
                return b.cut == 0;
            }
            let passed = b.members.partition_point(|(pn, _)| *pn < limit(b.lane));
            let missing = passed.saturating_sub(got);
            if b.cut == 0 {
                if missing == 0 {
                    return true;
                }
                // A TALLY can prove gaps on several lanes at once. Count
                // only members already past this lane's reorder boundary.
                // This does not depend on which lane owns the global hole.
                if b.brief.is_some() {
                    self.schedule.open = None;
                    b.cut = 2;
                    self.stats.datagram_groups += 1;
                } else {
                    if b.interactive {
                        self.interactive = None;
                        self.stats.interactive_groups += 1;
                    } else {
                        self.open[b.lane] = None;
                    }
                    b.close(b.policy, mtu, false, false);
                }
                self.stats.groups += 1;
                self.stats.gap_groups += 1;
                self.stats.largest_group = self.stats.largest_group.max(k);
            }
            b.repairs.retain(|&(pn, lane)| pn >= limit(lane));
            self.estimates.apply(b);
            b.replace_missing(missing, self.again, false);
            true
        });
        true
    }
}

#[test]
fn review_trace() {
    let now = Instant::now();
    for n in 0..2048usize {
        let k = 3 + n * 17 % 29;
        let high = 4 * k;
        let next = 1 + n * 7 % (high / 2);
        let mut e = Encoder::default();
        let mut sent = BTreeMap::new();
        let mut t = Tally {
            high: high as u64,
            next: next as u64,
            settled: (1 + n * 31 % (high + 1)) as u64,
            more: n % 5 == 1,
            ..Default::default()
        };
        for (j, way) in t.ways.iter_mut().take(3).enumerate() {
            *way = ((n * 13 + j * 41) % (high + 2)) as u64;
        }
        for j in 0..4 {
            let lane = j % 3;
            let mut below = 0;
            e.lane = lane;
            e.policy.loss = Default::default();
            e.policy
                .loss
                .remember(((n * 19 + lane * 31) % 237) as f64 / 1000.);
            for m in 0..k {
                let pn = (1 + j + 4 * m) as u64;
                below += usize::from(pn < t.next);
                let mut packet = vec![0; 300];
                let pack = Packing {
                    class: if j == 3 {
                        Class::Interactive
                    } else {
                        Class::Bulk
                    },
                    ..Default::default()
                };
                let packet = e.member(pn, &mut packet, now, 1452, false, pack);
                sent.insert(
                    pn,
                    Sent {
                        at: now,
                        packet,
                        tries: 0,
                        fast: false,
                    },
                );
            }
            if !(n + j).is_multiple_of(7) && (!t.more || j <= n / 5 % 3) {
                let packets = below.max((n * 41 + j * 17) % (k + 1));
                t.stripes.insert(
                    (j + 1) as u64,
                    Held::Partial {
                        packets,
                        repairs: 0,
                    },
                );
            }
        }
        assert_eq!(e.blocks.len(), 4);
        assert!(e.reported(&t, &mut sent, 1452));
        for j in 0..4 {
            let Some(b) = e.blocks.get(&(1 + j)) else {
                println!("review {n} {j} true 0 0");
                continue;
            };
            println!("review {n} {j} {} {} {}", b.cut != 0, b.last_missing, b.due);
        }
    }

    for n in 0..4096usize {
        let k = 3 + n * 17 % 61;
        let fly = n * 37 % (k - 1);
        let miss = 1 + n * 47 % (k - fly).min(9);
        let interactive = n % 7 == 0;
        let cut = if !interactive && n % 5 == 2 { 1 } else { 2 };
        let mut b = Block {
            members: vec![(0, Arc::default()); k],
            received: k - fly - miss,
            received_repairs: n * 73 % (miss * cut + 3),
            repairs: vec![(0, 0); n * 13 % (miss * cut + 5)].into(),
            size: 300 * k,
            interactive,
            tail: n % 3 == 1,
            cut,
            ..Default::default()
        };
        b.policy.loss.remember((n * 19 % 473) as f64 / 1000.);
        b.replace_missing(miss, 0., false);
        println!("flying {n} {}", b.due);
    }
}

#[test]
fn a_missing_ping_does_not_pin_other_lanes_and_a_truncated_tail_waits() {
    let mut e = Encoder::default();
    let mut sent = BTreeMap::new();
    let now = Instant::now();
    // The oldest gap is a PING, outside all three stripes.
    for pn in 2..=13 {
        e.lane = (pn - 2) as usize % 3;
        let mut packet = vec![0; 300];
        let packet = e.member(pn, &mut packet, now, 1452, false, Packing::default());
        sent.insert(
            pn,
            Sent {
                at: now,
                packet,
                tries: 0,
                fast: false,
            },
        );
    }
    let mut t = Tally {
        high: 13,
        settled: 1,
        next: 1,
        more: true,
        ..Default::default()
    };
    t.ways[..3].fill(14);
    t.stripes.insert(
        2,
        Held::Partial {
            packets: 2,
            repairs: 0,
        },
    );
    t.stripes.insert(
        3,
        Held::Partial {
            packets: 3,
            repairs: 0,
        },
    );
    assert!(e.reported(&t, &mut sent, 1452));
    assert_eq!(e.stats.gap_groups, 2);
    assert_eq!(&e.open[..3], &[None, None, Some(4)]);
    assert_eq!(e.blocks[&2].due, 4);
    assert_eq!(e.blocks[&3].due, 2);
    assert_eq!(e.blocks[&4].due, 0);
    // Repeating the same report is idempotent. The complete report
    // finally establishes that the receiver saw none of stripe four.
    assert!(e.reported(&t, &mut sent, 1452));
    assert_eq!(e.stats.gap_groups, 2);
    t.more = false;
    assert!(e.reported(&t, &mut sent, 1452));
    assert_eq!(e.stats.gap_groups, 3);
    assert_eq!(e.blocks[&4].due, 8);
    assert_eq!(&e.open[..3], &[None; 3]);
}
