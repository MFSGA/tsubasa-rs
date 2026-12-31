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
    sent: VecDeque<Sent>,
    extra: Vec<Vec<u8>>,
    peer_harq: bool,
    declared: Option<Instant>,
    acknowledged: bool,
    ack: Option<[u8; 3]>,
    // Half-token units. Each new source earns half a repair, up to 256.
    spent: usize,
    pub retry: Duration,
    adapt: crate::adapt::Adapt,
    remote_version: Option<u16>,
    redundancy: usize,
}

#[derive(Default)]
struct Group {
    first: Option<Instant>,
    last: Option<Instant>,
    copies: u8,
    original: u128,
    sampled: bool,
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
        let mut frames = self.feedback()?;
        if self
            .started
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(25))
        {
            frames.extend(self.finish()?);
        }
        Ok(frames)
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
        let mut sent = Sent {
            id: self.id,
            at: Instant::now(),
            symbols,
            next_seed: seed,
            answered: 0,
        };
        let frames = (0..self.redundancy.clamp(1, k))
            .map(|_| sent.frame())
            .collect::<R<Vec<_>>>()?;
        self.spent = self.spent.saturating_sub(k);
        if self.sent.len() == WINDOW {
            self.sent.pop_front();
        }
        self.sent.push_back(sent);
        self.pending.clear();
        self.id = self.id.wrapping_add(1);
        self.started = None;
        Ok(frames)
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
            for (old, g) in &mut self.incoming {
                if !g.sampled
                    && id.wrapping_sub(*old) >= 2
                    && let Some((k, _)) = g.shape
                {
                    g.sampled = true;
                    if self.adapt.sample(k, g.original.count_ones() as usize) {
                        self.acknowledged = false;
                        self.declared = None;
                    }
                }
            }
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
            g.original |= 1u128 << n;
            if g.sources.contains_key(&n) {
                return Ok(ready);
            }
            g.sources.insert(n, body[6..].to_vec());
            ready.push(body[6..].to_vec());
        }
        g.first.get_or_insert_with(Instant::now);
        if g.copies == 0 {
            g.last = Some(Instant::now())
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

struct Sent {
    id: u32,
    at: Instant,
    symbols: Vec<Vec<u8>>,
    next_seed: u32,
    answered: u8,
}
impl Sent {
    fn frame(&mut self) -> R<Vec<u8>> {
        let seed = self.next_seed;
        self.next_seed = seed.wrapping_add(1);
        let mut frame = vec![8];
        frame.extend(self.id.to_be_bytes());
        frame.extend((self.symbols.len() as u16).to_be_bytes());
        frame.extend((self.symbols[0].len() as u16).to_be_bytes());
        frame.extend(seed.to_be_bytes());
        frame.extend(repair(&self.symbols, seed).map_err(|_| "FEC repair")?);
        Ok(frame)
    }
}

impl Codec {
    pub fn control(&mut self, packet: &crate::Packet<'_>) -> R<()> {
        for field in &packet.fields {
            if field.tag == 0x10 && field.value.len() == 7 {
                let version = &field.value[..2];
                let serial = u16::from_be_bytes(version.try_into()?);
                if self
                    .remote_version
                    .is_some_and(|v| (serial.wrapping_sub(v) as i16) < 0)
                {
                    continue;
                }
                self.remote_version = Some(serial);
                let r = u16::from_be_bytes(field.value[2..4].try_into()?).clamp(1, 16) as usize;
                self.redundancy = if field.value[6] & 4 != 0 {
                    self.redundancy.max(r)
                } else {
                    r
                };
                self.peer_harq = field.value[6] & 1 != 0;
                self.ack = Some([0x10, version[0], version[1]]);
            }
            if field.tag == 2
                && field.value.as_chunks::<3>().0.iter().any(|v| {
                    v[0] == 16 && u16::from_be_bytes([v[1], v[2]]) == self.adapt.version.max(1)
                })
            {
                self.acknowledged = true;
            }
        }
        let Frame::Other { kind: 13, body } = packet.frame else {
            return Ok(());
        };
        let (&count, entries) = body.split_first().ok_or("empty NACK")?;
        let entries = entries.get(..7 * count as usize).ok_or("short NACK")?;
        for entry in entries.as_chunks::<7>().0 {
            let id = u32::from_be_bytes(entry[..4].try_into()?);
            let have = u16::from_be_bytes(entry[4..6].try_into()?) as usize;
            let attempt = entry[6];
            if let Some(sent) = self
                .sent
                .iter_mut()
                .find(|s| s.id == id && s.at.elapsed() < Duration::from_millis(800))
            {
                if attempt < sent.answered || attempt >= 3 {
                    continue;
                }
                let amount = (sent.symbols.len().saturating_sub(have) + usize::from(attempt > 0))
                    .max(1)
                    .min((512 - self.spent) / 2);
                if amount > 0 {
                    for _ in 0..amount {
                        self.extra.push(sent.frame()?)
                    }
                    self.spent += amount * 2;
                    sent.answered = attempt + 1;
                }
            }
        }
        Ok(())
    }
    fn feedback(&mut self) -> R<Vec<Vec<u8>>> {
        let mut out = std::mem::take(&mut self.extra);
        while self
            .sent
            .front()
            .is_some_and(|s| s.at.elapsed() >= Duration::from_millis(800))
        {
            self.sent.pop_front();
        }
        let ack = self.ack.take();
        let mut fields = Vec::new();
        if let Some(ref value) = ack {
            fields.push(crate::Field { tag: 2, value })
        }
        let mut config = [0u8; 7];
        if !self.acknowledged
            && self
                .declared
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.declared = Some(Instant::now());
            config[..2].copy_from_slice(&self.adapt.version.max(1).to_be_bytes());
            config[2..4].copy_from_slice(&self.adapt.repairs.max(1).to_be_bytes());
            config[4..6].copy_from_slice(&self.adapt.loss.to_be_bytes());
            config[6] = 1;
            fields.push(crate::Field {
                tag: 0x10,
                value: &config,
            });
        }
        if !fields.is_empty() {
            out.push(crate::encode(&crate::Packet {
                frame: Frame::Empty,
                report_requested: false,
                fields,
            })?)
        }
        if self.peer_harq {
            let mut request = vec![13, 0];
            for (id, g) in &mut self.incoming {
                let Some((k, _)) = g.shape else { continue };
                let Some(first) = g.first else { continue };
                if g.sources.len() == k
                    || first.elapsed() >= Duration::from_millis(400)
                    || g.copies >= 6
                {
                    continue;
                }
                let delay = match g.copies {
                    0 => 50,
                    1 | 3 | 5 => 20,
                    _ => self.retry.as_millis().max(60) as u64,
                };
                if g.last.unwrap_or(first).elapsed() < Duration::from_millis(delay) {
                    continue;
                }
                request[1] += 1;
                request.extend(id.to_be_bytes());
                request.extend(((g.sources.len() + g.repairs.len()) as u16).to_be_bytes());
                request.push(g.copies / 2);
                g.copies += 1;
                g.last = Some(Instant::now());
            }
            if request[1] > 0 {
                out.push(request)
            }
        }
        Ok(out)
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

#[cfg(test)]
mod feedback_tests {
    use super::*;

    #[test]
    fn extra_repairs_require_advertisement_and_deduplicate_requests() {
        let mut sender = Codec::default();
        let mut receiver = Codec::default();
        let mut sources = vec![];
        for i in 0..4 {
            let frame = vec![1, 0, 1, 0, 0, 0, i, i];
            sources.push(sender.push(frame).unwrap().remove(0));
        }
        for source in &sources[2..] {
            receiver.receive(7, &source[1..]).unwrap();
        }
        let initial = sender.finish().unwrap().remove(0);
        receiver.receive(8, &initial[1..]).unwrap();
        let before = Instant::now() - Duration::from_millis(55);
        receiver.incoming[0].1.last = Some(before);
        let feedback = receiver.feedback().unwrap();
        assert!(feedback.iter().all(|f| f[0] != 13));
        let announcement = sender.feedback().unwrap().remove(0);
        receiver.control(&decode(&announcement).unwrap()).unwrap();
        let request = receiver
            .feedback()
            .unwrap()
            .into_iter()
            .find(|f| f[0] == 13)
            .unwrap();
        assert_eq!(request, [13, 1, 0, 0, 0, 0, 0, 3, 0]);
        for _ in 0..2 {
            sender.control(&decode(&request).unwrap()).unwrap();
        }
        let extra = sender.feedback().unwrap();
        assert_eq!(extra.len(), 1);
        assert_ne!(initial[9..13], extra[0][9..13]);
        sender.sent[0].at = Instant::now() - Duration::from_secs(1);
        let mut retry = request;
        retry[8] = 1;
        sender.control(&decode(&retry).unwrap()).unwrap();
        assert!(sender.feedback().unwrap().is_empty());
        assert!(sender.sent.is_empty());
    }
}
