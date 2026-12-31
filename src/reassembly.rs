//! Bounded offline reassembly of normal UDP application fragments.
use crate::{Error, Frame};
use std::collections::{BTreeMap, VecDeque};

struct Partial {
    seq: u32,
    data: Vec<u8>,
    seen: Vec<bool>,
    count: usize,
}
pub struct Reassembler {
    partial: BTreeMap<u16, Partial>,
    order: VecDeque<u16>,
    capacity: usize,
    budget: usize,
    used: usize,
}
impl Reassembler {
    pub fn new(capacity: usize) -> Self {
        Self::with_budget(capacity, 8 * 1024 * 1024)
    }
    /// Restrict aggregate payload and coverage storage.
    pub fn with_budget(capacity: usize, budget: usize) -> Self {
        Self {
            partial: BTreeMap::new(),
            order: VecDeque::new(),
            capacity: capacity.clamp(1, 512),
            budget: budget.min(8 * 1024 * 1024),
            used: 0,
        }
    }
    fn remove(&mut self, id: u16) -> Option<Partial> {
        self.order.retain(|x| *x != id);
        let p = self.partial.remove(&id)?;
        self.used -= 2 * p.data.len();
        Some(p)
    }
    pub fn push(&mut self, frame: &Frame<'_>) -> Result<Option<Vec<u8>>, Error> {
        let Frame::Fragment {
            message,
            seq,
            offset,
            total,
            payload,
        } = frame
        else {
            return Ok(None);
        };
        let (id, seq, offset, total) = (*message, *seq, usize::from(*offset), usize::from(*total));
        if offset.checked_add(payload.len()).is_none_or(|n| n > total) {
            return Err(Error::InvalidFragment);
        }
        if total == 0 {
            self.remove(id);
            return Ok(Some(Vec::new()));
        }
        let old = self
            .partial
            .get(&id)
            .is_some_and(|p| p.seq != seq || p.data.len() != total);
        if old {
            self.remove(id);
        }
        if !self.partial.contains_key(&id) {
            let charge = 2 * total;
            if charge > self.budget {
                return Err(Error::ResourceLimit);
            }
            while self.partial.len() >= self.capacity || self.used + charge > self.budget {
                let oldest = *self.order.front().ok_or(Error::ResourceLimit)?;
                self.remove(oldest);
            }
            self.used += charge;
            self.partial.insert(
                id,
                Partial {
                    seq,
                    data: vec![0; total],
                    seen: vec![false; total],
                    count: 0,
                },
            );
            self.order.push_back(id);
        }
        let p = self.partial.get_mut(&id).expect("entry inserted");
        for (i, &value) in payload.iter().enumerate() {
            let pos = offset + i;
            if !p.seen[pos] {
                p.seen[pos] = true;
                p.data[pos] = value;
                p.count += 1;
            }
        }
        if p.count == total {
            Ok(self.remove(id).map(|p| p.data))
        } else {
            Ok(None)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn fragment(seq: u32, offset: u16, total: u16, data: &[u8]) -> Frame<'_> {
        Frame::Fragment {
            message: 7,
            seq,
            offset,
            total,
            payload: data,
        }
    }
    #[test]
    fn reordered_duplicate_and_overlap() {
        let mut r = Reassembler::new(8);
        assert_eq!(r.push(&fragment(1, 2, 5, b"cde")).unwrap(), None);
        assert_eq!(r.push(&fragment(1, 2, 5, b"cde")).unwrap(), None);
        assert_eq!(
            r.push(&fragment(1, 0, 5, b"abc")).unwrap(),
            Some(b"abcde".to_vec())
        );
    }
    #[test]
    fn reused_id_separated() {
        let mut r = Reassembler::new(8);
        assert_eq!(r.push(&fragment(1, 0, 4, b"ab")).unwrap(), None);
        assert_eq!(r.push(&fragment(2, 2, 4, b"yz")).unwrap(), None);
        assert_eq!(
            r.push(&fragment(2, 0, 4, b"wx")).unwrap(),
            Some(b"wxyz".to_vec())
        );
    }
    #[test]
    fn invalid_fragment_does_not_allocate() {
        let mut r = Reassembler::new(8);
        assert_eq!(
            r.push(&fragment(1, 3, 4, b"ab")),
            Err(Error::InvalidFragment)
        );
        assert!(r.partial.is_empty());
    }
}
