//! Go stripe members are coded as whole packets or two length-prefixed halves.
//! Solve only for unknown symbols so long stripes with a few gaps are cheap.
pub(super) mod brief;
#[cfg(test)]
mod interactive;
use super::*;
use crate::fec::{add_scaled, mixed_seed, recover_stripe, symbol, unpack_symbol};

#[derive(Default)]
pub(super) struct Stripe {
    pub members: BTreeMap<usize, Vec<u8>>,
    pub repairs: BTreeMap<u32, Vec<u8>>,
    pub whole: bool,
    shape: Option<(usize, usize, usize)>,
}
impl Stripe {
    pub fn repair(&mut self, r: &wire::Repair<'_>) -> R<()> {
        if self.whole {
            return Ok(());
        }
        if !(1..=256).contains(&r.k) || r.span >= 1024 || r.k > r.span + 1 || r.data.len() < 2 {
            return Err("stripe shape".into());
        }
        let shape = (r.k as usize, if r.whole { 1 } else { 2 }, r.data.len());
        if self.shape.is_some_and(|s| s.1 == 2 && r.whole) {
            // Reordered repairs from the earlier layout must not
            // discard the half symbols that superseded them.
            return Ok(());
        }
        if self.shape.is_some_and(|s| s != shape) {
            self.repairs.clear();
        }
        self.shape = Some(shape);
        if self.repairs.len() < shape.0 * shape.1 + 8 {
            self.repairs
                .entry(r.seed)
                .or_insert_with(|| r.data.to_vec());
        }
        Ok(())
    }
    pub fn rebuild(&mut self) -> R<Vec<Vec<u8>>> {
        let Some((k, cut, width)) = self.shape else {
            return Ok(vec![]);
        };
        if self.whole {
            return Ok(vec![]);
        }
        let missing: Vec<_> = (0..k).filter(|i| !self.members.contains_key(i)).collect();
        let need = missing.len() * cut;
        if self.repairs.len() < need {
            return Ok(vec![]);
        }
        let mut packets = vec![];
        if need > 0 {
            let mut known = vec![];
            for (&i, bytes) in &self.members {
                if i >= k {
                    return Err("invalid member".into());
                }
                let n = bytes.len().div_ceil(cut);
                for (j, part) in bytes.chunks(n).enumerate() {
                    known.push((
                        i * cut + j,
                        symbol(part, width).map_err(|_| "short repair")?,
                    ));
                }
            }
            let mut rows = vec![];
            for (&seed, coded) in &self.repairs {
                let cs = mixed_seed(seed, k * cut);
                let mut target = coded.clone();
                for (pos, data) in &known {
                    add_scaled(&mut target, data, cs[*pos]);
                }
                let mut row = Vec::with_capacity(need);
                for &i in &missing {
                    row.extend(&cs[i * cut..(i + 1) * cut]);
                }
                rows.push((row, target));
            }
            let Ok(solved) = recover_stripe(need, rows) else {
                return Ok(vec![]);
            };
            for parts in solved.chunks(cut) {
                let mut p = vec![];
                for part in parts {
                    p.extend(unpack_symbol(part).map_err(|_| "bad rebuilt symbol")?);
                }
                packets.push(p);
            }
        }
        self.whole = true;
        self.repairs.clear();
        self.members.clear();
        Ok(packets)
    }
}

use super::policy::{Demand, Policy};
use super::schedule::{Class, Packing};
use super::wire::{Held, Tally};

const QUIET: Duration = Duration::from_millis(2);

#[derive(Default)]
struct Block {
    brief: Option<brief::Brief>,
    interactive: bool,
    sooner: bool,
    lane: usize,
    policy: Policy,
    members: Vec<(u64, Vec<u8>)>,
    longest: usize,
    size: usize,
    // Zero while adding members. Closed groups code either halves or wholes.
    cut: usize,
    received: usize,
    repairs: VecDeque<(u64, usize)>,
    sent: u32,
    due: usize,
    last_missing: usize,
}

// Space for a full numbered header, repair header and symbol length.
const REPAIR_ROOM: usize = 42;

impl Block {
    fn critical(&self) -> bool {
        self.brief.as_ref().map_or(
            self.interactive || self.size <= 512 || self.sooner && self.members.len() <= 4,
            |d| !d.crowded,
        )
    }
    fn whole_size(&self, pn: u64, compact: bool, head: usize) -> usize {
        let first = self.members[0].0;
        let header = if compact && pn - first < 1 << 24 && self.sent < 1 << 16 {
            11
        } else {
            13 + wire::uv_len(first)
        };
        head + header + self.longest
    }
    fn halve(&mut self) -> bool {
        if self.brief.is_some() || self.cut != 1 {
            return false;
        }
        self.cut = 2;
        self.repairs.clear();
        self.due = self
            .due
            .max(self.last_missing)
            .saturating_mul(2)
            .min(4 * self.members.len() + 8);
        self.last_missing = 0;
        true
    }
    fn close(&mut self, policy: Policy, mtu: usize, tail: bool, ahead: bool) {
        if self.cut != 0 {
            return;
        }
        let next = self.members.last().unwrap().0 + 1;
        self.cut = if !self.interactive
            && policy.whole(mtu)
            && self.longest > mtu / 2
            && self.whole_size(
                next,
                policy.compact,
                wire::uv_len(next) + wire::uv_len(next - self.members[0].0),
            ) <= mtu
        {
            1
        } else {
            2
        };
        if ahead {
            let small = self.size <= 512;
            let policy = Policy {
                limited: policy.limited || self.sooner,
                ..policy
            };
            self.due = policy.budget(&Demand {
                k: self.members.len(),
                cut: self.cut,
                flying: self.members.len() - self.received,
                need: 0,
                tail,
                small,
                critical: tail && self.critical(),
            });
        }
    }

    fn repair(&mut self, pn: u64, lane: usize, compact: bool) -> Vec<u8> {
        let k = self.members.len();
        let first = self.members[0].0;
        let last = self.members[k - 1].0;
        let seed = crate::fec::seed(0, self.sent);
        let width = self.longest.div_ceil(self.cut) + 2;
        let mut f = wire::SymbolHeader {
            brief: self.brief.is_some() || self.interactive,
            first,
            span: last - first,
            k,
            index: self.sent,
            whole: self.cut == 1,
        }
        .encode(pn, compact, width);
        let start = f.len();
        f.resize(start + width, 0);
        let cs = mixed_seed(seed, k * self.cut);
        for (i, (_, packet)) in self.members.iter().enumerate() {
            let n = packet.len().div_ceil(self.cut);
            for (j, part) in packet.chunks(n).enumerate() {
                let c = cs[i * self.cut + j];
                let len = (part.len() as u16).to_be_bytes();
                add_scaled(&mut f[start..start + 2], &len, c);
                add_scaled(&mut f[start + 2..start + 2 + part.len()], part, c);
            }
        }
        self.due -= 1;
        self.sent += 1;
        self.repairs.push_back((pn, lane));
        f
    }
}

#[derive(Default)]
pub(super) struct Encoder {
    schedule: brief::Schedule,
    // Reliable replies have an early FEC deadline and no abandonment timer.
    interactive: Option<(u64, Instant, Instant)>,
    briefs: usize,
    again: f64,
    pub policy: Policy,
    blocks: BTreeMap<u64, Block>,
    pub lane: usize,
    open: [Option<(u64, Instant)>; crate::auth::PATHS],
    pub stats: CodingStats,
    pub burst_repair: bool,
    pub far: (u64, u64, u64),
    pub ways: [u64; crate::auth::PATHS],
}
impl Encoder {
    pub fn repairable(&self, mtu: usize) -> bool {
        self.blocks.values().all(|b| {
            b.brief.is_some()
                || b.received == b.members.len()
                || b.longest.div_ceil(2) + REPAIR_ROOM <= mtu
        })
    }
    pub fn shrink(&mut self, mtu: usize) {
        self.shrink_brief(mtu);
        self.close_interactive(mtu, true);
        for lane in 0..self.open.len() {
            self.close(lane, mtu, false, true);
        }
        for b in self.blocks.values_mut() {
            if b.whole_size(b.members.last().unwrap().0 + 1, self.policy.compact, 2) > mtu
                && b.halve()
            {
                self.stats.halved += 1;
            }
        }
    }
    pub fn halve_first(&mut self) {
        if let Some(b) = self.blocks.values_mut().next()
            && b.halve()
        {
            self.stats.halved += 1;
        }
    }
    pub fn active(&self) -> bool {
        !self.blocks.is_empty()
    }
    pub fn repairing(&self, pn: u64) -> bool {
        self.blocks
            .range(..=pn)
            .rev()
            .take_while(|(start, _)| pn - **start < 1024)
            .any(|(_, b)| {
                (b.due > 0 || !b.repairs.is_empty())
                    && b.members.binary_search_by_key(&pn, |m| m.0).is_ok()
            })
    }
    pub fn earliest(&self) -> Option<u64> {
        self.blocks.keys().next().copied()
    }
    pub fn quiet(&self) -> Option<Instant> {
        self.open
            .iter()
            .flatten()
            .map(|v| v.1)
            .chain(self.interactive.map(|(_, _, due)| due))
            .chain(self.brief_deadline())
            .min()
    }
    fn close_interactive(&mut self, mtu: usize, ahead: bool) {
        if let Some((first, _, _)) = self.interactive.take() {
            let b = self.blocks.get_mut(&first).unwrap();
            b.close(b.policy, mtu, true, ahead);
            self.stats.groups += 1;
            self.stats.interactive_groups += 1;
            self.stats.largest_group = self.stats.largest_group.max(b.members.len());
            if b.received == b.members.len() {
                self.blocks.remove(&first);
            }
        }
    }
    fn close(&mut self, lane: usize, mtu: usize, tail: bool, ahead: bool) {
        if let Some((first, _)) = self.open[lane].take() {
            let b = self.blocks.get_mut(&first).unwrap();
            b.close(b.policy, mtu, tail, ahead);
            self.stats.groups += 1;
            self.stats.largest_group = self.stats.largest_group.max(b.members.len());
            if b.received == b.members.len() {
                self.blocks.remove(&first);
            }
        }
    }
    pub fn waiting_groups(&self) -> usize {
        self.blocks.values().filter(|b| b.due > 0).count()
    }
    pub fn owed(&self) -> bool {
        self.blocks.values().any(|b| b.due > 0)
    }
    pub fn probe(&mut self, mtu: usize) {
        self.close_brief(mtu, false);
        self.close_interactive(mtu, false);
        for lane in 0..self.open.len() {
            self.close(lane, mtu, false, false);
        }
        if let Some(b) = self.blocks.values_mut().next() {
            let critical = b.critical();
            b.due = b.due.max(b.policy.probes(b.cut, critical));
        }
    }
    pub fn expire(&mut self, pn: u64, now: Instant, mtu: usize) {
        self.expire_brief(pn, now, mtu);
        if self
            .interactive
            .is_some_and(|(first, _, due)| now >= due || pn - first >= 1024)
        {
            self.close_interactive(mtu, true);
        }
        for lane in 0..self.open.len() {
            if self.open[lane].is_some_and(|(first, at)| at <= now || pn - first >= 1024) {
                self.close(lane, mtu, true, true);
            }
        }
    }
    pub fn parity(&mut self, pn: u64, now: Instant, mtu: usize, head: usize) -> Option<Vec<u8>> {
        self.expire(pn, now, mtu);
        let b = self
            .blocks
            .values_mut()
            .filter(|b| b.due > 0)
            .min_by_key(|b| (b.brief.is_none(), !b.sooner && b.size > 512))?;
        self.stats.interactive_repairs += u64::from(b.interactive);
        // The watermark can be in an older stripe than the one we
        // repair. Its larger varint also consumes packet space.
        let whole = b.whole_size(pn, self.policy.compact, head);
        if (whole > mtu || self.policy.drops != 0 && whole >= self.policy.drops) && b.halve() {
            self.stats.halved += 1;
        }
        self.stats.repairs += 1;
        if b.brief.is_some() {
            self.schedule.charging = Some(b.members[0].0);
            self.stats.datagram_repairs += 1;
        }
        if b.cut == 1 {
            self.stats.whole_repairs += 1;
        }
        self.burst_repair = b.policy.burst_loss.is_some();
        let f = b.repair(pn, self.lane, self.policy.compact);
        if f[0] >= 28 {
            self.stats.compact_repairs += 1;
        }
        Some(f)
    }
    pub fn member(
        &mut self,
        pn: u64,
        packet: &mut Vec<u8>,
        now: Instant,
        mtu: usize,
        boundary: bool,
        packed: Packing,
    ) {
        let last = packed.last;
        let interactive = packed.class == Class::Interactive;
        let first = if interactive {
            self.close_brief(mtu, true);
            if let Some((start, _, _)) = self.interactive
                && self.blocks[&start].lane != self.lane
            {
                self.close_interactive(mtu, true);
            }
            let slot = self.interactive.get_or_insert((pn, now, now));
            slot.2 = (slot.1 + packed.trip / 8).min(now + QUIET);
            slot.0
        } else {
            let slot = self.open[self.lane].get_or_insert((pn, now + QUIET));
            slot.1 = now + QUIET;
            slot.0
        };
        let b = self.blocks.entry(first).or_default();
        let burst = b.policy.burst_loss;
        b.policy = self.policy;
        b.policy.burst_loss = b.policy.burst_loss.or(burst);
        b.lane = self.lane;
        b.interactive = interactive;
        b.sooner |= packed.class != Class::Bulk;
        self.stats.interactive_sources += u64::from(interactive);
        wire::membership(packet, b.members.len(), pn - first, last, interactive);
        self.stats.compact_sources += u64::from(last);
        b.longest = b.longest.max(packet.len());
        b.size += packet.len();
        b.members.push((pn, packet.clone()));
        self.stats.sources += 1;
        if boundary || b.members.len() >= self.policy.group() || pn + 1 - first >= 1024 {
            if interactive {
                self.close_interactive(mtu, true);
            } else {
                self.close(self.lane, mtu, boundary, true);
            }
        }
    }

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
        if t.high >= t.next + 3 && sent.contains_key(&t.next) {
            if let Some((first, _, _)) = self.interactive {
                let b = &self.blocks[&first];
                if t.next < limit(b.lane)
                    && b.members.binary_search_by_key(&t.next, |m| m.0).is_ok()
                {
                    self.close_interactive(mtu, false);
                }
            }
            for lane in 0..self.open.len() {
                if let Some((first, _)) = self.open[lane]
                    && t.next < limit(lane)
                    && self.blocks[&first]
                        .members
                        .binary_search_by_key(&t.next, |m| m.0)
                        .is_ok()
                {
                    self.close(lane, mtu, false, false);
                    break;
                }
            }
        }
        self.blocks.retain(|&first, b| {
            let k = b.members.len();
            let below = b.members.partition_point(|(n, _)| *n < t.next);
            let (got, reps) = match t.stripes.get(&first) {
                Some(Held::Whole) if b.cut != 0 => (k, 0),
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
                if b.brief.is_none() || missing == 0 {
                    return true;
                }
                // The sender temporarily counts a datagram as required
                // when it enters a brief stripe. End a group early when a
                // gap is confirmed and protect it with split symbols.
                self.schedule.open = None;
                b.cut = 2;
                self.stats.groups += 1;
                self.stats.datagram_groups += 1;
                self.stats.largest_group = self.stats.largest_group.max(k);
            }
            b.repairs.retain(|&(pn, lane)| pn >= limit(lane));
            if missing != 0 && (missing != b.last_missing || b.repairs.is_empty() && b.due == 0) {
                let need = (missing * b.cut).saturating_sub(reps);
                let small = b.size <= 512;
                let work = Demand {
                    k,
                    cut: b.cut,
                    flying: 0,
                    need,
                    tail: false,
                    small,
                    critical: b.critical(),
                };
                let requested = if b.brief.is_some() {
                    b.policy.brief_retry(&work, self.again)
                } else {
                    b.policy.budget(&work)
                };
                let extra = requested.saturating_sub(b.repairs.len());
                if need > 0 {
                    b.due = extra;
                } else if b.repairs.is_empty() && b.due == 0 && b.sent < (4 * k + 8) as u32 {
                    b.due = 1;
                }
            }
            b.last_missing = missing;
            true
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_repair_reserves_the_actual_watermark_varint() {
        let mut e = Encoder::default();
        e.policy.compact = true;
        e.policy.passed = 1426;
        e.policy.loss.remember(0.03);
        let now = Instant::now();
        e.member(126, &mut vec![0; 1409], now, 1426, true, Packing::default());
        assert_eq!(e.blocks[&126].cut, 1);
        e.probe(1426);
        let mut p = Vec::new();
        numbers(&mut p, &[129, 128]);
        p.extend(e.parity(129, now, 1426, p.len()).unwrap());
        assert!(p.len() <= 1426);
        assert_eq!(e.stats.halved, 1);
        assert_eq!(e.stats.compact_repairs, 1);
    }

    #[test]
    fn late_whole_repair_does_not_erase_new_half_repairs() {
        for reason in 0..3 {
            let mut e = Encoder::default();
            e.policy.compact = true;
            e.policy.loss.remember(0.03);
            e.policy.passed = 1400;
            let now = Instant::now();
            let mut source = vec![1; 1234];
            e.member(1, &mut source, now, 1400, true, Packing::default());
            e.probe(1400);
            let mut old = vec![2, 1];
            old.extend(e.parity(2, now, 1400, 2).unwrap());
            let Item::Repair(previous) = wire::parse(&old).unwrap().items.remove(0) else {
                panic!()
            };
            assert!(previous.whole);
            let mut s = Stripe::default();
            match reason {
                0 => e.shrink(900),
                1 => e.policy.drops = 1230,
                _ => e.halve_first(),
            }
            e.probe(1400);
            for pn in 3..=4 {
                let mut p = vec![pn, pn - 1];
                p.extend(
                    e.parity(u64::from(pn), now, if reason == 0 { 900 } else { 1400 }, 2)
                        .unwrap(),
                );
                assert!(p.len() <= 900);
                let Item::Repair(r) = wire::parse(&p).unwrap().items.remove(0) else {
                    panic!()
                };
                assert!(!r.whole);
                s.repair(&r).unwrap();
                s.repair(&previous).unwrap();
            }
            assert_eq!(s.rebuild().unwrap(), vec![source]);
            assert_eq!(e.stats.halved, 1);
        }
    }

    #[test]
    fn wide_stripe_and_two_cuts() {
        for whole in [false, true] {
            let mut e = Encoder::default();
            e.policy.bdp = 256 * 1200;
            e.policy.mss = 1200;
            e.policy.passed = 1200;
            e.policy.compact = whole;
            e.policy.loss.remember(0.33);
            let mut s = Stripe::default();
            let mut lost = vec![];
            let now = Instant::now();
            for n in 1..=256 {
                let mut p = vec![];
                numbers(&mut p, &[n, n - 1]);
                p.resize(640 + n as usize % 7, n as u8);
                e.member(n, &mut p, now, 1200, false, Packing::default());
                if n <= 65 {
                    lost.push(p);
                } else {
                    s.members.insert(n as usize - 1, p);
                }
            }
            assert_eq!(e.stats.largest_group, 256);
            let mut rebuilt = Vec::new();
            for pn in 257..=600 {
                let Some(f) = e.parity(pn, now, 1200, 4) else {
                    break;
                };
                let mut wire = vec![];
                numbers(&mut wire, &[pn, pn - 1]);
                wire.extend(f);
                assert!(wire.len() <= 1200);
                let Item::Repair(r) = wire::parse(&wire).unwrap().items.remove(0) else {
                    panic!()
                };
                assert_eq!(r.whole, whole);
                s.repair(&r).unwrap();
                rebuilt = s.rebuild().unwrap();
                if !rebuilt.is_empty() {
                    break;
                }
            }
            assert_eq!(rebuilt, lost);
        }
    }
}

#[test]
fn interleaved_gaps_settle_on_their_own_path() {
    let mut encoder = Encoder::default();
    let mut flight = BTreeMap::new();
    let now = Instant::now();
    for pn in 1..=8 {
        encoder.lane = (pn as usize - 1) % 2;
        let mut packet = Vec::new();
        numbers(&mut packet, &[pn, pn - 1, 6]);
        encoder.member(pn, &mut packet, now, 1100, pn >= 7, Packing::default());
        flight.insert(
            pn,
            Sent {
                at: now,
                packet,
                tries: 0,
                fast: false,
            },
        );
    }
    assert_eq!(encoder.stats.groups, 2);
    let mut report = Tally {
        high: 8,
        settled: 1,
        next: 1,
        ..Default::default()
    };
    report.ways[1] = 9;
    report.stripes.insert(
        2,
        Held::Partial {
            packets: 3,
            repairs: 0,
        },
    );
    assert!(encoder.reported(&report, &mut flight, 1100));
    assert_eq!(encoder.blocks[&1].due, 0);
    assert_eq!(encoder.blocks[&2].due, 2);
    assert!(!encoder.repairing(3));
    assert!(encoder.repairing(4));
    report.stripes.insert(2, Held::Whole);
    report.ways[0] = 9;
    report.stripes.insert(
        1,
        Held::Partial {
            packets: 3,
            repairs: 0,
        },
    );
    assert!(encoder.reported(&report, &mut flight, 1100));
    assert_eq!(encoder.blocks[&1].due, 2);
    assert_eq!(flight.keys().copied().collect::<Vec<_>>(), [1, 3, 5, 7]);
    report.stripes.insert(1, Held::Whole);
    assert!(encoder.reported(&report, &mut flight, 1100));
    assert!(flight.is_empty() && !encoder.active());
}

#[test]
fn stalled_gap_can_still_emit_repairs_past_queue_limit() {
    let mut c = Connection::new(5, true);
    let now = Instant::now();
    let mut member = vec![1, 0, 6];
    c.encoder
        .member(1, &mut member, now, c.mtu, true, Packing::default());
    c.encoder.probe(c.mtu);
    c.pn = MAX_PACKETS as u64;
    let data = c.poll_transmit(now).unwrap();
    assert!(matches!(
        wire::parse(&data).unwrap().items[0],
        Item::Repair(_)
    ));
    assert_eq!(c.pn, 4097);
}

#[test]
fn lost_repair_before_lost_member_keeps_the_received_prefix() {
    let now = Instant::now();
    let mut a = Connection::new(7, true);
    let mut b = Connection::new(7, false);
    // A gap at 2 is not a member. Packet 1 has reached the receiver,
    // which still needs it to decode 3 from a repair of the same stripe.
    for pn in [1, 3, 4] {
        let mut bytes = vec![];
        numbers(&mut bytes, &[pn, pn - 1, 6]);
        a.encoder
            .member(pn, &mut bytes, now, a.mtu, pn == 4, Packing::default());
        a.sent.insert(
            pn,
            Sent {
                at: now,
                packet: bytes.clone(),
                tries: 0,
                fast: false,
            },
        );
        a.pn = pn;
        if pn != 3 {
            b.receive_at(&bytes, now).unwrap();
        }
    }
    let report = b.poll_transmit(now).unwrap();
    a.receive_at(&report, now).unwrap();
    assert_eq!(a.sent.keys().next(), Some(&3));
    assert_eq!(a.encoder.earliest(), Some(1));
    for _ in 0..4 {
        let Some(p) = a.poll_transmit(now) else { break };
        assert_eq!(wire::parse(&p).unwrap().watermark, 1);
        b.receive_at(&p, now).unwrap();
    }
    assert_eq!(b.rebuilt_packets(), 1);
    a.receive_at(&b.poll_transmit(now).unwrap(), now).unwrap();
    assert!(a.sent.is_empty() && !a.encoder.active());
}

#[test]
fn expanded_reports_fit_and_follow_the_eighth_trip_clock() {
    let now = Instant::now();
    let mut c = Connection::new(3, true);
    c.encoder.policy.compact = true;
    c.set_packet_limit(384).unwrap();
    c.high = 768;
    for first in 1..=768 {
        c.stripes.entry(first).or_default();
    }
    for (at, expected) in [(now, 50), (now, 32), (now + c.trip() / 8, 50)] {
        c.feedback.received(at, true, false);
        let p = c.poll_transmit(at).unwrap();
        assert!(p.len() <= c.mtu);
        let ack = wire::parse(&p).unwrap().ack.unwrap();
        assert_eq!(ack.stripes.len(), expected);
        assert!(ack.more);
    }
}

#[test]
#[ignore = "timed release comparison, run interop/compare-recovery.sh"]
fn recovery_trace() {
    use std::io::Write;
    let mut output = std::io::BufWriter::new(
        std::fs::File::create(std::env::var_os("SYMBOLS").unwrap()).unwrap(),
    );
    let packets: Vec<Vec<_>> = (0..256)
        .map(|i| {
            (0..1400 - i % 11)
                .map(|j| (j * 19 + i * 43 + j / 17) as u8)
                .collect()
        })
        .collect();
    for cut in [1, 2] {
        for lost in [1, 16, 64, 128, 256] {
            let count = lost * cut + 1;
            let width = 1400 / cut + 2;
            for run in 0..=5 {
                let mut b = Block {
                    members: packets
                        .iter()
                        .enumerate()
                        .map(|(i, p)| (i as u64 + 1, p.clone()))
                        .collect(),
                    cut,
                    longest: 1400,
                    due: count,
                    ..Default::default()
                };
                let start = Instant::now();
                let repairs: Vec<_> = (0..count)
                    .map(|i| b.repair(257 + i as u64, 0, true))
                    .collect();
                let encode = start.elapsed();
                let mut s = Stripe {
                    shape: Some((256, cut, width)),
                    ..Default::default()
                };
                for (i, r) in repairs.into_iter().enumerate() {
                    let data = &r[r.len() - width..];
                    if run == 0 {
                        output.write_all(data).unwrap();
                    }
                    s.repairs
                        .insert(crate::fec::seed(0, i as u32), data.to_vec());
                }
                for (i, p) in packets.iter().enumerate().skip(lost) {
                    s.members.insert(i, p.clone());
                }
                let start = Instant::now();
                let result = s.rebuild().unwrap();
                let decode = start.elapsed();
                assert_eq!(result.len(), lost);
                assert_eq!(result, packets[..lost]);
                if run > 0 {
                    println!(
                        "bench Rust,{run},{cut},{lost},{count},{},{}",
                        encode.as_nanos(),
                        decode.as_nanos()
                    );
                }
            }
        }
    }
    output.flush().unwrap();
}
