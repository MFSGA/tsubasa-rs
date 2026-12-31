//! Generation FEC (Wire v2 §5.5). Only authenticated frames enter here.
use crate::{
    Frame,
    adapt::{HARQ, KEEP, REST, WIDE},
    decode,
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
    pub short: bool,
    id: u32,
    grouping: Grouping,
    held: VecDeque<(Instant, Vec<u8>)>,
    peer_flags: u8,
    wanted: bool,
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
    solved: Option<Instant>,
    sources: BTreeMap<usize, Vec<u8>>,
    shape: Option<(usize, usize)>,
    repairs: BTreeMap<u32, Vec<u8>>,
}

fn inner(data: &[u8]) -> R<()> {
    if data.len() + 2 > MAX_WIDTH
        || !matches!(
            decode(data)?.frame,
            Frame::Data { .. }
                | Frame::Fragment { .. }
                | Frame::Other {
                    kind: 20,
                    body: [_, _, _, ..]
                }
        )
    {
        return Err("invalid FEC source".into());
    }
    Ok(())
}

const FLUSH: Duration = Duration::from_millis(25);

#[derive(Default)]
struct Grouping {
    last: Option<Instant>,
    gap: Duration,
    credit: Option<Instant>,
    epoch: Option<Instant>,
    count: usize,
    rate: f64,
    wide: bool,
    alone: bool,
}
impl Grouping {
    fn begin(
        &mut self,
        bytes: usize,
        parts: usize,
        now: Instant,
        flags: u8,
        pending: bool,
    ) -> bool {
        let epoch = self.epoch.get_or_insert(now);
        let intervals = now.duration_since(*epoch).as_millis() / FLUSH.as_millis();
        if intervals > 32 {
            *epoch = now;
            self.rate = 0.;
            self.count = 0;
        } else {
            for _ in 0..intervals {
                self.rate += (self.count as f64 - self.rate) / 4.;
                self.count = 0;
                *epoch += FLUSH;
            }
        }
        self.count += parts;
        self.wide = flags & (REST | WIDE) != 0 && self.rate >= 16.;
        if flags & REST != 0 && !self.wide && !pending {
            return false;
        }
        let gap = self.last.map_or(FLUSH, |t| now.duration_since(t));
        self.gap = if gap >= FLUSH {
            Duration::ZERO
        } else {
            gap.max(self.gap - self.gap / 16)
        };
        self.last = Some(now);
        let cost = Duration::from_nanos(bytes as u64 * 1_000_000_000 / 65536);
        let until = self.credit.unwrap_or(now).max(now) + cost;
        self.alone = !self.wide && until <= now + Duration::from_millis(100);
        if self.alone {
            self.credit = Some(until);
        }
        true
    }
    fn due(&self, first: Instant) -> Instant {
        let idle = (FLUSH / 2).max(self.gap * 5 / 4);
        (first + FLUSH).min(self.last.unwrap_or(first) + idle)
    }
}

impl Codec {
    pub fn arrived(&mut self, counter: u64) {
        self.adapt.arrived(counter, Instant::now());
    }
    // Short repairs carry a truncated generation and an implicit symbol
    // length. Use the full form when an interior drop band requires padding.
    pub(crate) fn expand_repair(&self, frame: &mut Vec<u8>) {
        let low = u16::from_be_bytes([frame[1], frame[2]]);
        let id = crate::nearest(self.id.into(), low.into(), 16) as u32;
        let mut full = vec![8];
        full.extend(id.to_be_bytes());
        full.extend((u16::from(frame[3]) + 1).to_be_bytes());
        full.extend(((frame.len() - 5) as u16).to_be_bytes());
        full.extend(crate::fec::seed(id, frame[4].into()).to_be_bytes());
        full.extend(&frame[5..]);
        *frame = full;
    }
    pub fn begin_message(&mut self, bytes: usize, parts: usize) -> bool {
        self.grouping.begin(
            bytes,
            parts,
            Instant::now(),
            self.peer_flags,
            !self.pending.is_empty(),
        )
    }
    pub fn end_message(&mut self) -> R<Vec<Vec<u8>>> {
        if let Some(first) = self.started {
            if self.grouping.alone {
                let frames = self.finish()?;
                let extra = self.sent.back_mut().unwrap().frame()?;
                self.held.push_back((Instant::now() + FLUSH, extra));
                return Ok(frames);
            }
            if first.elapsed() + self.grouping.gap >= FLUSH {
                return self.finish();
            }
        }
        Ok(vec![])
    }

    pub fn push(&mut self, data: Vec<u8>) -> R<Vec<Vec<u8>>> {
        self.started.get_or_insert_with(Instant::now);
        let mut frame = if self.short {
            let mut f = vec![21];
            f.extend((self.id as u16).to_be_bytes());
            f.push(self.pending.len() as u8);
            f
        } else {
            let mut f = vec![7];
            f.extend(self.id.to_be_bytes());
            f.extend((self.pending.len() as u16).to_be_bytes());
            f
        };
        frame.extend_from_slice(&data);
        self.pending.push(data);
        let mut output = vec![frame];
        if self.pending.len() >= if self.grouping.wide { MAX_K } else { 16 } {
            output.extend(self.finish()?)
        }
        Ok(output)
    }
    pub fn due(&mut self) -> R<Vec<Vec<u8>>> {
        let now = Instant::now();
        for (_, g) in &mut self.incoming {
            g.score(&mut self.adapt, now, false);
        }
        if self.adapt.poll(now) {
            self.acknowledged = false;
            self.declared = None;
        }
        let mut frames = self.feedback()?;
        while self.held.front().is_some_and(|(t, _)| *t <= now) {
            frames.push(self.held.pop_front().unwrap().1);
        }
        if self.started.is_some_and(|at| now >= self.grouping.due(at)) {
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
            which: self.short.then_some(0),
            answered: 0,
        };
        let frames = (0..self
            .redundancy
            .max(if k <= 4 && !self.wanted { 3 } else { 1 }))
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
        if matches!(kind, 21 | 22) {
            if body.len() < 4 {
                return Err("short compact FEC".into());
            }
            let low = u16::from_be_bytes([body[0], body[1]]);
            let id = crate::nearest(self.newest.unwrap_or_default().into(), low.into(), 16) as u32;
            let mut full = id.to_be_bytes().to_vec();
            if kind == 21 {
                full.extend([0, body[2]]);
                full.extend(&body[3..]);
                return self.receive(7, &full);
            }
            full.extend((1 + u16::from(body[2])).to_be_bytes());
            full.extend(u16::try_from(body.len() - 4)?.to_be_bytes());
            full.extend(crate::fec::seed(id, body[3].into()).to_be_bytes());
            full.extend(&body[4..]);
            return self.receive(8, &full);
        }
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
            self.incoming.retain_mut(|(old, g)| {
                let retire = id.wrapping_sub(*old) >= WINDOW as u32;
                if retire {
                    g.score(&mut self.adapt, Instant::now(), true);
                }
                !retire
            });
        }
        if newest.wrapping_sub(id) >= WINDOW as u32 {
            return Ok(vec![]);
        }
        self.adapt.symbol(Instant::now(), || {
            Duration::from_millis(
                1400 + u64::from(rand_core::RngCore::next_u32(&mut rand_core::OsRng) % 1201),
            )
        });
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
            if g.shape.is_none() {
                self.adapt.observe(n);
            }
            g.shape = Some((n, w));
            g.score(&mut self.adapt, Instant::now(), false);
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
            g.score(&mut self.adapt, Instant::now(), false);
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
        let count = g.sources.len();
        g.solve(&mut ready)?;
        if g.sources.len() > count {
            self.adapt.recovered((g.sources.len() - count) as u64);
            g.solved = Some(Instant::now());
        }
        Ok(ready)
    }
}
impl Group {
    fn score(&mut self, adapt: &mut crate::adapt::Adapt, now: Instant, retire: bool) {
        if self.sampled {
            return;
        }
        let arrived = self.original.count_ones() as usize;
        let size = self.shape.map(|s| s.0);
        if retire
            || size == Some(arrived)
            || self
                .solved
                .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(200))
        {
            adapt.sample(size, arrived);
            self.sampled = true;
        }
    }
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
    which: Option<u8>,
    answered: u8,
}
impl Sent {
    fn frame(&mut self) -> R<Vec<u8>> {
        if let Some(which) = self.which {
            self.which = which.checked_add(1);
            let mut f = vec![22];
            f.extend((self.id as u16).to_be_bytes());
            f.extend([(self.symbols.len() - 1) as u8, which]);
            f.extend(
                repair(&self.symbols, crate::fec::seed(self.id, which.into()))
                    .map_err(|_| "FEC repair")?,
            );
            return Ok(f);
        }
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
                self.peer_flags = field.value[6];
                self.wanted |= self.peer_flags & KEEP == 0;
                self.redundancy = if self.peer_flags & KEEP != 0 {
                    self.redundancy.max(r)
                } else {
                    r
                };
                self.peer_harq = self.peer_flags & HARQ != 0;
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
            config[6] = self.adapt.flags();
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
    fn sparse_datagram_gets_three_immediate_and_one_delayed_repair() {
        let mut tx = Codec::default();
        assert!(tx.begin_message(100, 1));
        tx.push(source(0)).unwrap();
        assert_eq!(tx.end_message().unwrap().len(), 3);
        assert_eq!(tx.held.len(), 1);
        tx.held[0].0 = Instant::now();
        assert_eq!(tx.due().unwrap().iter().filter(|v| v[0] == 8).count(), 1);
        assert!(tx.held.is_empty());
    }

    #[test]
    fn rest_wide_and_idle_close() {
        let mut g = Grouping::default();
        let t = Instant::now();
        assert!(!g.begin(100, 64, t, REST, false));
        assert!(g.begin(20000, 17, t + FLUSH, REST, false));
        assert!(g.wide && !g.alone);
        assert_eq!(g.due(t + FLUSH), t + FLUSH + FLUSH / 2);
        assert!(!g.begin(10, 1, t + FLUSH * 35, REST, false));
        assert!(!g.wide);
        let mut tx = Codec::default();
        tx.grouping.wide = true;
        for i in 0..127 {
            assert_eq!(tx.push(source(i)).unwrap().len(), 1);
        }
        assert_eq!(tx.push(source(127)).unwrap().len(), 2);
    }

    #[test]
    fn wait_for_late_originals() {
        let t = Instant::now();
        let mut g = Group {
            shape: Some((2, 10)),
            original: 1,
            solved: Some(t),
            ..Default::default()
        };
        let mut a = crate::adapt::Adapt::default();
        g.score(&mut a, t + Duration::from_millis(199), false);
        assert!(!g.sampled);
        g.score(&mut a, t + Duration::from_millis(200), false);
        assert!(g.sampled);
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
