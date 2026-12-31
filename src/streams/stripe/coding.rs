//! Coding is independent of the packet number, path and header chosen
//! when a repair actually leaves. Only cache the next symbols of a
//! closed group, and never compute more symbols than are already due.
use super::{Block, R, Stripe};
use crate::fec::{add_scaled, batch, mixed_seed, recover_stripe, seed, symbol};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Repairs {
    // The first packet identifies a closed group. An MTU change can
    // still switch it from whole packets to halves between two sends.
    next: (u64, usize, u32),
    ready: VecDeque<Vec<u8>>,
}

impl Repairs {
    pub(super) fn take(&mut self, b: &Block, width: usize) -> Option<Vec<u8>> {
        let first = b.members[0].0;
        if self.next != (first, b.cut, b.sent) {
            self.ready.clear();
        }
        if self.ready.is_empty() {
            let inputs = b.members.len() * b.cut;
            if !batch::worthwhile(b.due, inputs, width) {
                return None;
            }
            let count = b.due.min(batch::TILE);
            let padded = width.next_multiple_of(batch::TILE);
            let mut sources = Vec::with_capacity(inputs);
            for (_, packet) in &b.members {
                for part in packet.chunks(packet.len().div_ceil(b.cut)) {
                    sources.push(symbol(part, padded).ok()?);
                }
            }
            if sources.len() != inputs {
                return None;
            }
            let coefficients: Vec<_> = (0..count)
                .map(|i| mixed_seed(seed(0, b.sent.wrapping_add(i as u32)), inputs))
                .collect();
            let mut bodies = vec![vec![0; padded]; count];
            batch::add(&mut bodies, &sources, &coefficients, 0);
            self.ready = bodies.into();
        }
        self.next = (first, b.cut, b.sent.wrapping_add(1));
        let mut body = self.ready.pop_front()?;
        body.truncate(width);
        Some(body)
    }
}

// A single repair or a small number of erasures needs no padded copies
// of the known packets. Length bytes precede the payload on the wire.
fn add_part(out: &mut [u8], part: &[u8], factor: u8) {
    add_scaled(&mut out[..2], &(part.len() as u16).to_be_bytes(), factor);
    add_scaled(&mut out[2..], part, factor);
}

impl Block {
    pub(super) fn single(&self, out: &mut [u8]) {
        let cs = mixed_seed(seed(0, self.sent), self.members.len() * self.cut);
        for (i, (_, packet)) in self.members.iter().enumerate() {
            let n = packet.len().div_ceil(self.cut);
            for (j, part) in packet.chunks(n).enumerate() {
                add_part(out, part, cs[i * self.cut + j]);
            }
        }
    }
}

impl Stripe {
    pub(super) fn recover_missing(
        &self,
        k: usize,
        cut: usize,
        width: usize,
        missing: &[usize],
    ) -> R<Option<Vec<Vec<u8>>>> {
        if !(2..=2048).contains(&width) {
            return Ok(None);
        }
        let need = missing.len() * cut;
        let mut known = Vec::with_capacity(self.members.len() * cut);
        for (&i, bytes) in &self.members {
            if i >= k || bytes.is_empty() {
                return Err("invalid member".into());
            }
            for (j, part) in bytes.chunks(bytes.len().div_ceil(cut)).enumerate() {
                if part.len() + 2 > width {
                    return Err("short repair".into());
                }
                known.push((i * cut + j, part));
            }
        }

        let count = self.repairs.len();
        let many = batch::worthwhile(count, known.len(), width);
        let stride = if many {
            width.next_multiple_of(batch::TILE)
        } else {
            width
        };
        let mut factors = Vec::with_capacity(count);
        let mut bodies = Vec::with_capacity(count);
        let mut selected = Vec::new();
        for (&seed, coded) in &self.repairs {
            let cs = mixed_seed(seed, k * cut);
            let mut target = Vec::with_capacity(stride);
            target.extend_from_slice(coded);
            if many {
                selected.push(known.iter().map(|&(pos, _)| cs[pos]).collect());
                target.resize(stride, 0);
            } else {
                for &(pos, part) in &known {
                    add_part(&mut target, part, cs[pos]);
                }
            }
            if need == cs.len() {
                factors.push(cs);
            } else {
                let mut row = Vec::with_capacity(need);
                for &i in missing {
                    row.extend_from_slice(&cs[i * cut..(i + 1) * cut]);
                }
                factors.push(row);
            }
            bodies.push(target);
        }
        if many {
            let sources = known
                .iter()
                .map(|&(_, part)| symbol(part, stride))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "short repair")?;
            batch::add(&mut bodies, &sources, &selected, 0);
            for body in &mut bodies {
                body.truncate(width);
            }
        }
        let rows = factors.into_iter().zip(bodies).collect();
        Ok(recover_stripe(need, rows).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(first: u64) -> Block {
        Block {
            members: (0..65)
                .map(|i| {
                    (
                        first + i,
                        vec![(first + i) as u8; 257 - (i as usize % 11)].into(),
                    )
                })
                .collect(),
            longest: 257,
            cut: 1,
            sent: 65_530,
            due: 130,
            ..Default::default()
        }
    }

    fn check(b: &mut Block, cache: &mut Repairs, pn: u64) {
        let width = b.longest.div_ceil(b.cut) + 2;
        let mut expected = vec![0; width];
        b.single(&mut expected);
        let sent = b.sent;
        let due = b.due;
        let packet = b.repair(pn, 1, true, cache);
        assert_eq!(&packet[packet.len() - width..], expected);
        assert_eq!(b.sent, sent + 1);
        assert_eq!(b.due, due - 1);
        assert_eq!(b.repairs.back(), Some(&(pn, 1)));
        assert!(cache.ready.len() < batch::TILE);
    }

    #[test]
    fn cached_symbols_follow_group_cut_and_repair_index() {
        let mut a = block(1);
        let mut b = block(101);
        let mut cache = Repairs::default();
        check(&mut a, &mut cache, 200);
        if batch::worthwhile(130, 65, 259) {
            assert_eq!(cache.ready.len(), batch::TILE - 1);
        }
        // Same repair index, different source group.
        check(&mut b, &mut cache, 201);
        check(&mut a, &mut cache, 202);
        assert!(a.halve());
        check(&mut a, &mut cache, 203);
        // A skipped index cannot reuse the previous symbol.
        a.sent += 2;
        for pn in 204..275 {
            check(&mut a, &mut cache, pn);
        }
    }
}
