//! Go stripe members are coded as whole packets or two length-prefixed halves.
//! Solve only for unknown symbols so long stripes with a few gaps are cheap.
use super::*;
use crate::fec::{add_scaled, mixed_seed, recover, symbol, unpack_symbol};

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
        if self.repairs.len() < 128 {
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
            let Ok(solved) = recover(need, &rows) else {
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

/// Bound coding work per burst. An entire short tail can recover one
/// erasure without a round trip. Repeated losses use the send timer.
#[derive(Default)]
pub(super) struct Encoder {
    first: u64,
    data: Vec<Vec<u8>>,
    parity: Option<Vec<u8>>,
}
impl Encoder {
    pub fn active(&self) -> bool {
        !self.data.is_empty() || self.parity.is_some()
    }
    pub fn parity(&mut self) -> Option<Vec<u8>> {
        self.parity.take()
    }
    pub fn earliest(&self) -> Option<u64> {
        self.active().then_some(self.first)
    }
    pub fn member(&mut self, pn: u64, packet: &mut Vec<u8>, last: bool) {
        if self.data.is_empty() {
            self.first = pn;
        }
        let index = self.data.len() as u64;
        packet.push(11);
        numbers(packet, &[index, pn - self.first]);
        self.data.push(packet.clone());
        if !last && self.data.len() < 8 {
            return;
        }
        let mut body = vec![20];
        numbers(&mut body, &[self.first, pn - self.first, index + 1]);
        let seed = crate::fec::seed(0, 0);
        body.extend(seed.to_be_bytes());
        let width = self.data.iter().map(Vec::len).max().unwrap() + 2;
        let mut coded = vec![0; width];
        for (part, c) in self
            .data
            .drain(..)
            .zip(mixed_seed(seed, index as usize + 1))
        {
            let len = (part.len() as u16).to_be_bytes();
            add_scaled(&mut coded[..2], &len, c);
            add_scaled(&mut coded[2..2 + part.len()], &part, c);
        }
        put(&mut body, width as u64);
        body.extend(coded);
        self.parity = Some(body);
    }
}
