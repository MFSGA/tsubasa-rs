//! Go stripe members are coded as whole packets or two length-prefixed halves.
//! Solve only for unknown symbols so long stripes with a few gaps are cheap.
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
            let Ok(solved) = recover_stripe(need, &rows) else {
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
use super::wire::{Held, Tally};

const QUIET: Duration = Duration::from_millis(2);

#[derive(Default)]
struct Block {
    members: Vec<(u64, Vec<u8>)>,
    longest: usize,
    size: usize,
    // Zero while adding members. Closed groups code either halves or wholes.
    cut: usize,
    received: usize,
    repairs: VecDeque<u64>,
    sent: u32,
    due: usize,
    last_missing: usize,
}

impl Block {
    fn close(&mut self, policy: Policy, mtu: usize, tail: bool, ahead: bool) {
        if self.cut != 0 {
            return;
        }
        self.cut = if policy.whole(self.longest, mtu) {
            1
        } else {
            2
        };
        if ahead {
            let small = self.size <= 512;
            self.due = policy.budget(&Demand {
                k: self.members.len(),
                cut: self.cut,
                flying: self.members.len() - self.received,
                need: 0,
                tail,
                small,
                critical: tail && small,
            });
        }
    }

    fn repair(&mut self, pn: u64) -> Vec<u8> {
        let k = self.members.len();
        let first = self.members[0].0;
        let last = self.members[k - 1].0;
        let seed = crate::fec::seed(0, self.sent);
        let mut f = vec![if self.cut == 1 { 20 } else { 7 }];
        numbers(&mut f, &[first, last - first, k as u64]);
        f.extend(seed.to_be_bytes());
        let width = self.longest.div_ceil(self.cut) + 2;
        put(&mut f, width as u64);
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
        self.repairs.push_back(pn);
        f
    }
}

#[derive(Default)]
pub(super) struct Encoder {
    pub policy: Policy,
    blocks: BTreeMap<u64, Block>,
    open: Option<u64>,
    pub quiet: Option<Instant>,
    pub stats: CodingStats,
    pub far: (u64, u64, u64),
}
impl Encoder {
    pub fn active(&self) -> bool {
        !self.blocks.is_empty()
    }
    pub fn repairing(&self, pn: u64) -> bool {
        self.blocks.range(..=pn).next_back().is_some_and(|(_, b)| {
            (b.due > 0 || !b.repairs.is_empty()) && b.members.last().is_some_and(|m| pn <= m.0)
        })
    }
    pub fn earliest(&self) -> Option<u64> {
        self.blocks.keys().next().copied()
    }
    fn close(&mut self, mtu: usize, tail: bool, ahead: bool) {
        if let Some(first) = self.open.take() {
            self.quiet = None;
            let b = self.blocks.get_mut(&first).unwrap();
            b.close(self.policy, mtu, tail, ahead);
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
        self.close(mtu, false, false);
        if let Some(b) = self.blocks.values_mut().next() {
            b.due = b.due.max(2 * b.cut);
        }
    }
    pub fn expire(&mut self, pn: u64, now: Instant, mtu: usize) {
        if self.quiet.is_some_and(|at| at <= now)
            || self.open.is_some_and(|first| pn - first >= 1024)
        {
            self.close(mtu, true, true);
        }
    }
    pub fn parity(&mut self, pn: u64, now: Instant, mtu: usize) -> Option<Vec<u8>> {
        self.expire(pn, now, mtu);
        let b = self.blocks.values_mut().find(|b| b.due > 0)?;
        self.stats.repairs += 1;
        if b.cut == 1 {
            self.stats.whole_repairs += 1;
        }
        Some(b.repair(pn))
    }
    pub fn member(
        &mut self,
        pn: u64,
        packet: &mut Vec<u8>,
        now: Instant,
        mtu: usize,
        boundary: bool,
    ) {
        let first = *self.open.get_or_insert(pn);
        let b = self.blocks.entry(first).or_default();
        packet.push(11);
        numbers(packet, &[b.members.len() as u64, pn - first]);
        b.longest = b.longest.max(packet.len());
        b.size += packet.len();
        b.members.push((pn, packet.clone()));
        self.stats.sources += 1;
        self.quiet = Some(now + QUIET);
        if boundary || b.members.len() >= self.policy.group() || pn + 1 - first >= 1024 {
            self.close(mtu, boundary, true);
        }
    }

    // A closed stripe reported whole can be retired even with a hole in
    // front of it. A truncated report makes no statement about later stripes.
    pub fn reported(&mut self, t: &Tally, sent: &mut BTreeMap<u64, Sent>, mtu: usize) -> bool {
        if t.high < self.far.0 || t.settled < self.far.1 || t.next < self.far.2 {
            return false;
        }
        self.far = (t.high, t.settled, t.next);
        sent.retain(|&pn, _| pn >= t.next);
        let named = t.stripes.keys().next_back().copied().unwrap_or(0);
        if let Some(first) = self.open
            && first <= t.next
            && t.next < t.settled
            && t.high >= t.next + 3
            && sent.contains_key(&t.next)
        {
            self.close(mtu, false, false);
        }
        let policy = self.policy;
        self.blocks.retain(|&first, b| {
            let k = b.members.len();
            let below = b.members.partition_point(|(n, _)| *n < t.next);
            let (got, reps) = match t.stripes.get(&first) {
                Some(Held::Whole) if b.cut != 0 => (k, 0),
                Some(Held::Partial { packets, repairs }) => {
                    ((*packets).min(k).max(below), *repairs)
                }
                _ if below == k => (k, 0),
                _ if first < t.settled && (!t.more || first < named) => (below, 0),
                _ => return true,
            };
            b.received = got;
            if b.cut == 0 {
                return true;
            }
            if got == k {
                for (pn, _) in &b.members {
                    sent.remove(pn);
                }
                return false;
            }
            let passed = b.members.partition_point(|(pn, _)| *pn < t.settled);
            let missing = passed.saturating_sub(got);
            while b.repairs.front().is_some_and(|&n| n < t.settled) {
                b.repairs.pop_front();
            }
            if missing != 0 && (missing != b.last_missing || b.repairs.is_empty() && b.due == 0) {
                let need = (missing * b.cut).saturating_sub(reps);
                let small = b.size <= 512;
                let requested = policy.budget(&Demand {
                    k,
                    cut: b.cut,
                    flying: 0,
                    need,
                    tail: false,
                    small,
                    critical: small,
                });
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
                e.member(n, &mut p, now, 1200, false);
                if n <= 65 {
                    lost.push(p);
                } else {
                    s.members.insert(n as usize - 1, p);
                }
            }
            assert_eq!(e.stats.largest_group, 256);
            let mut rebuilt = Vec::new();
            for pn in 257..=600 {
                let Some(f) = e.parity(pn, now, 1200) else {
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
