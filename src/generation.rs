//! Full-header generation FEC (Wire v2 §5.5). Only authenticated frames enter here.
use crate::{
    Frame, decode,
    fec::{coefficients, recover, repair, symbol, unpack_symbol},
    session::R,
};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const MAX_WIDTH: usize = 2048;
const MAX_K: usize = 128;
const WINDOW: usize = 16;

#[derive(Default)]
pub(crate) struct Codec {
    id: u32,
    pending: Vec<Vec<u8>>,
    started: Option<Instant>,
    incoming: VecDeque<(u32, Group)>,
    newest: Option<u32>,
}

#[derive(Default)]
struct Group {
    sources: BTreeMap<usize, Vec<u8>>,
    shape: Option<(usize, usize)>,
    repairs: BTreeMap<u32, Vec<u8>>,
}

fn inner(data: &[u8]) -> R<()> {
    if data.len() + 2 > MAX_WIDTH
        || !matches!(
            decode(data)?.frame,
            Frame::Data { .. } | Frame::Fragment { .. }
        )
    {
        return Err("invalid FEC source".into());
    }
    Ok(())
}

impl Codec {
    pub fn push(&mut self, data: Vec<u8>) -> R<Vec<Vec<u8>>> {
        self.started.get_or_insert_with(Instant::now);
        let mut frame = vec![7];
        frame.extend(self.id.to_be_bytes());
        frame.extend((self.pending.len() as u16).to_be_bytes());
        frame.extend_from_slice(&data);
        self.pending.push(data);
        let mut output = vec![frame];
        if self.pending.len() == 16 {
            output.extend(self.finish()?)
        }
        Ok(output)
    }
    pub fn due(&mut self) -> R<Vec<Vec<u8>>> {
        if self
            .started
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(25))
        {
            self.finish()
        } else {
            Ok(vec![])
        }
    }
    fn finish(&mut self) -> R<Vec<Vec<u8>>> {
        let k = self.pending.len();
        let width = 2 + self
            .pending
            .iter()
            .map(Vec::len)
            .max()
            .ok_or("empty generation")?;
        let symbols = self
            .pending
            .iter()
            .map(|v| symbol(v, width))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "FEC symbol")?;
        let seed = rand_core::RngCore::next_u32(&mut rand_core::OsRng);
        let mut frame = vec![8];
        frame.extend(self.id.to_be_bytes());
        frame.extend((k as u16).to_be_bytes());
        frame.extend((width as u16).to_be_bytes());
        frame.extend(seed.to_be_bytes());
        frame.extend(repair(&symbols, seed).map_err(|_| "FEC repair")?);
        self.pending.clear();
        self.id = self.id.wrapping_add(1);
        self.started = None;
        Ok(vec![frame])
    }

    pub fn receive(&mut self, kind: u8, body: &[u8]) -> R<Vec<Vec<u8>>> {
        if body.len() < 6 {
            return Err("short FEC header".into());
        }
        let id = u32::from_be_bytes(body[..4].try_into()?);
        let n = u16::from_be_bytes(body[4..6].try_into()?) as usize;
        let item = if kind == 7 {
            if n >= MAX_K {
                return Err("source index".into());
            }
            inner(&body[6..])?;
            None
        } else {
            if body.len() < 12 || !(1..=MAX_K).contains(&n) {
                return Err("repair bounds".into());
            }
            let width = u16::from_be_bytes(body[6..8].try_into()?) as usize;
            if !(2..=MAX_WIDTH).contains(&width) || body.len() < 12 + width {
                return Err("repair width".into());
            }
            Some((width, u32::from_be_bytes(body[8..12].try_into()?)))
        };
        let newest = self.newest.get_or_insert(id);
        if (id.wrapping_sub(*newest) as i32) > 0 {
            *newest = id;
            self.incoming
                .retain(|(old, _)| id.wrapping_sub(*old) < WINDOW as u32);
        }
        if newest.wrapping_sub(id) >= WINDOW as u32 {
            return Ok(vec![]);
        }
        if !self.incoming.iter().any(|(i, _)| *i == id) {
            self.incoming.push_back((id, Group::default()))
        }
        let g = &mut self.incoming.iter_mut().find(|(i, _)| *i == id).unwrap().1;
        let mut ready = vec![];
        if let Some((w, seed)) = item {
            if g.shape.is_some_and(|shape| shape != (n, w))
                || g.sources.iter().any(|(&i, v)| i >= n || v.len() + 2 > w)
            {
                return Err("inconsistent generation".into());
            }
            g.shape = Some((n, w));
            if g.sources.len() == n || g.repairs.len() >= MAX_K || g.repairs.contains_key(&seed) {
                return Ok(ready);
            }
            g.repairs.insert(seed, body[12..12 + w].to_vec());
        } else {
            if g.shape
                .is_some_and(|(k, w)| n >= k || body.len() - 6 + 2 > w)
            {
                return Err("inconsistent source".into());
            }
            if g.sources.contains_key(&n) {
                return Ok(ready);
            }
            g.sources.insert(n, body[6..].to_vec());
            ready.push(body[6..].to_vec());
        }
        g.solve(&mut ready)?;
        Ok(ready)
    }
}
impl Group {
    fn solve(&mut self, ready: &mut Vec<Vec<u8>>) -> R<()> {
        let Some((k, w)) = self.shape else {
            return Ok(());
        };
        if self.sources.len() == k {
            self.repairs.clear();
            return Ok(());
        }
        if self.sources.len() + self.repairs.len() < k {
            return Ok(());
        }
        let mut rows = vec![];
        for (&index, data) in &self.sources {
            let mut row = vec![0; k];
            row[index] = 1;
            rows.push((row, symbol(data, w).map_err(|_| "source width")?));
        }
        for (&seed, data) in &self.repairs {
            rows.push((
                coefficients(k, seed).map_err(|_| "repair size")?,
                data.clone(),
            ));
        }
        let Ok(solved) = recover(k, &rows) else {
            return Ok(());
        };
        let mut recovered = vec![];
        for (index, value) in solved.iter().enumerate() {
            if !self.sources.contains_key(&index) {
                let frame = unpack_symbol(value).map_err(|_| "bad FEC symbol")?;
                inner(frame)?;
                recovered.push((index, frame.to_vec()));
            }
        }
        for (i, data) in recovered {
            self.sources.insert(i, data.clone());
            ready.push(data);
        }
        self.repairs.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(index: u8) -> Vec<u8> {
        vec![1, 0, 1, 0, 0, 0, index, index]
    }

    #[test]
    fn repair_first_and_late_source_only_deliver_once() {
        let mut tx = Codec::default();
        let mut rx = Codec::default();
        let mut frames = vec![];
        for i in 0..16 {
            frames.extend(tx.push(source(i)).unwrap());
        }
        assert_eq!(frames.len(), 17);
        let mut output = vec![];
        for index in [
            16, 16, 0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 7, 7,
        ] {
            let frame = &frames[index];
            output.extend(rx.receive(frame[0], &frame[1..]).unwrap());
        }
        output.sort();
        assert_eq!(output, (0..16).map(source).collect::<Vec<_>>());
    }

    #[test]
    fn bounded_window_wrap_and_bad_headers() {
        let mut tx = Codec {
            id: u32::MAX,
            ..Default::default()
        };
        let mut rx = Codec::default();
        let first = tx.push(source(0)).unwrap().remove(0);
        assert_eq!(rx.receive(7, &first[1..]).unwrap().len(), 1);
        for i in 0..32 {
            tx.finish().unwrap();
            let frame = tx.push(source(i)).unwrap().remove(0);
            assert_eq!(rx.receive(7, &frame[1..]).unwrap().len(), 1);
        }
        assert_eq!(rx.incoming.len(), WINDOW);
        assert!(rx.receive(7, &first[1..]).unwrap().is_empty());
        assert!(rx.receive(7, &[0; 5]).is_err());
        assert!(rx.receive(8, &[0; 12]).is_err());
    }
}
