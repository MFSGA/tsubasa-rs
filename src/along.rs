//! Wire v2 §5.12. Sliding repairs use a stream of source numbers per direction.
use crate::{
    Frame, decode,
    fec::{add_scaled, mixed, recover, unpack_symbol},
    session::R,
};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const KEEP: u64 = 4096;
const RETAIN: Duration = Duration::from_millis(400);
const ASK: Duration = Duration::from_millis(12);
const MAX_WIDTH: usize = 2048;

fn reach(v: u16) -> usize {
    if v < 16 {
        v as usize
    } else {
        ((8 + v % 8) as usize) << (v / 8 - 1)
    }
}
fn terms(last: u64, how: u16) -> R<Vec<(u64, u8)>> {
    let k = reach(how >> 10);
    if k == 0 || k as u64 > last + 1 {
        return Err("repair reach".into());
    }
    let step = (how >> 7) & 7;
    let recent = k.min(32);
    let turns = (k - recent) >> step;
    let n = recent + turns;
    let c = mixed(u32::from(last as u16), how.into(), n + turns);
    Ok((0..n)
        .map(|i| {
            let back = if i < recent {
                i
            } else {
                let turn = i - recent;
                recent + (turn << step) + (usize::from(c[n + turn]) >> (8 - step))
            };
            (last - back as u64, c[i])
        })
        .collect())
}

use crate::nearest;

// Number of extra transmissions before k successes at the requested tail.
fn enough(p: f64, clump: f64, k: f64, miss: f64) -> f64 {
    if p <= 0. || k <= 0. {
        return 0.;
    }
    if k > 512. {
        return enough(p, clump, 512., miss) * k / 512.;
    }
    let q = (1. - p) / clump;
    let shape = k * p / (clump - 1. + p);
    let mut term = q.powf(shape);
    let mut tail = 1. - term;
    let mut r = 0.;
    while tail > miss && r < 4096. {
        term *= (1. - q) * (shape + r) / (r + 1.);
        tail -= term;
        r += 1.;
    }
    r
}

mod plan;
use plan::Budget;
mod weather;
use weather::{Line, Weather};

struct Saved {
    at: Instant,
    frame: Vec<u8>,
    seed: u8,
}
// Track the first source strictly inside a trailing window. Each cursor
// advances once per expired source and skips retired history in one step.
#[derive(Default)]
struct Window<const MS: u64>(u64);
impl<const MS: u64> Window<MS> {
    fn count(&mut self, history: &VecDeque<Saved>, next: u64) -> usize {
        let Some(last) = history.back() else { return 0 };
        let first = next - history.len() as u64;
        self.0 = self.0.max(first);
        while let Some(item) = history.get((self.0 - first) as usize)
            && last.at.duration_since(item.at) >= Duration::from_millis(MS)
        {
            self.0 += 1;
        }
        (next - self.0) as usize
    }
}

#[derive(Default)]
struct Outgoing {
    soon: Window<8>,
    sure: Window<40>,
    back: Window<60>,
    next: u64,
    history: VecDeque<Saved>,
    weather: Weather,
    run: f64,
    sized: Option<(Instant, f64)>,
    gap: Duration,
    budget: Budget,
    credit: f64,
    asked: Option<u16>,
    spent: usize,
    repaired: VecDeque<u64>,
    close: Option<Instant>,
    delayed: Option<Instant>,
}
impl Outgoing {
    fn repairs(
        &mut self,
        last: u64,
        k: usize,
        count: usize,
        budget: Budget,
        out: &mut Vec<Vec<u8>>,
    ) -> R<()> {
        let base = self.next - self.history.len() as u64;
        if last < base || last >= self.next || k == 0 {
            return Ok(());
        }
        let index = (last - base) as usize;
        let how = budget.header(k, index + 1);
        for _ in 0..count.min(32) {
            let sent = &mut self.history[index];
            let how = how | u16::from(sent.seed);
            sent.seed = (sent.seed + 1) & 127;
            let mut f = Vec::with_capacity(7 + sent.frame.len());
            f.push(24);
            f.extend((last as u16).to_be_bytes());
            f.extend(how.to_be_bytes());
            for (n, c) in terms(last, how)? {
                let data = &self.history[(n - base) as usize].frame;
                if f.len() < 7 + data.len() {
                    f.resize(7 + data.len(), 0);
                }
                subtract(&mut f[5..], data, c);
            }
            out.push(f);
            if last + 1 == self.next {
                self.repaired.push_back(last);
                if self.repaired.len() > 64 {
                    self.repaired.pop_front();
                }
            }
        }
        Ok(())
    }
    fn push(&mut self, frame: Vec<u8>, now: Instant) -> R<Vec<Vec<u8>>> {
        let wait = self.spacing(now);
        let id = self.next;
        self.next += 1;
        let mut wire = Vec::with_capacity(4 + frame.len());
        wire.push(23);
        wire.extend(&(id as u32).to_be_bytes()[1..]);
        wire.extend_from_slice(&frame);
        if self.history.len() == KEEP as usize {
            self.history.pop_front();
        }
        self.history.push_back(Saved {
            at: now,
            frame,
            seed: 0,
        });
        self.spent = self.spent.saturating_sub(1);
        let mut out = vec![wire];
        self.size(now);
        self.credit += self.budget.share;
        let count = self.credit.floor() as usize;
        self.credit -= count as f64;
        if count > 0 {
            let k = self.back.count(&self.history, self.next);
            self.repairs(id, k, count, self.budget, &mut out)?
        }
        self.close = Some(now + wait);
        self.delayed = None;
        Ok(out)
    }
    fn flush(&mut self, now: Instant, out: &mut Vec<Vec<u8>>) -> R<()> {
        let Some(last) = self.history.back() else {
            return Ok(());
        };
        let at = last.at;
        if now.duration_since(at) > RETAIN {
            self.history.clear();
            self.repaired.clear();
            self.close = None;
            self.delayed = None;
            return Ok(());
        }
        if self.close.is_some_and(|t| now >= t) {
            self.close = None;
            self.credit = 0.;
            let Line {
                loss: p, clump: c, ..
            } = self.weather.estimate();
            let mut need = 0usize;
            let mut n = 1usize;
            let soon = self.soon.count(&self.history, self.next);
            while n <= soon {
                let made = self
                    .repaired
                    .iter()
                    .rev()
                    .take_while(|&&id| id + n as u64 >= self.next)
                    .count();
                let want = enough(p, c, n as f64, (0.002 * n as f64).min(0.01)).min(16.) as usize;
                need = need.max(want.saturating_sub(made));
                n += 1 + n / 4;
            }
            let k = self.back.count(&self.history, self.next);
            self.repairs(
                self.next - 1,
                k,
                need,
                self.budget.final_burst(need, k),
                out,
            )?;
            if enough(p, c, 1., 0.002) > 0. {
                self.delayed = Some(at + Duration::from_millis(25));
            }
        }
        if self.delayed.is_some_and(|t| now >= t) {
            self.delayed = None;
            let k = self.back.count(&self.history, self.next);
            self.repairs(self.next - 1, k, 1, self.budget, out)?;
        }
        Ok(())
    }
    fn answer(&mut self, body: &[u8], out: &mut Vec<Vec<u8>>) -> R<()> {
        let (&n, rest) = body.split_first().ok_or("empty request")?;
        let entries = rest.get(..7 * usize::from(n)).ok_or("short request")?;
        for e in entries.as_chunks::<7>().0 {
            let serial = u16::from_be_bytes([e[0], e[1]]);
            if self
                .asked
                .is_some_and(|a| serial.wrapping_sub(a) as i16 <= 0)
                || self.next == 0
            {
                continue;
            }
            let last = nearest(self.next - 1, u16::from_be_bytes([e[2], e[3]]).into(), 16);
            let span = u16::from_be_bytes([e[4], e[5]]) as usize;
            let need = e[6] as usize;
            if need == 0 || need > 16 || span < need || span > 256 {
                continue;
            }
            let Line {
                loss: p, clump: c, ..
            } = self.weather.estimate();
            let count = (need + enough(p / c, 1., need as f64, 0.05) as usize).min(32);
            if self.spent + 2 * count > 512 {
                continue;
            }
            self.asked = Some(serial);
            self.spent += 2 * count;
            self.repairs(last, span, count, Budget::requested(count, span), out)?;
        }
        Ok(())
    }
}

fn subtract(value: &mut [u8], data: &[u8], coefficient: u8) {
    add_scaled(
        &mut value[..2],
        &(data.len() as u16).to_be_bytes(),
        coefficient,
    );
    add_scaled(&mut value[2..], data, coefficient);
}
struct Equation {
    unknown: BTreeMap<u64, u8>,
    value: Vec<u8>,
}
#[derive(Default)]
struct Incoming {
    seq: u64,
    next: u64,
    // A full source number disambiguates slots after wrap and large gaps.
    data: Vec<(u64, Vec<u8>)>,
    missing: BTreeMap<u64, Instant>,
    rows: VecDeque<Equation>,
    asked: Option<Instant>,
    serial: u16,
    repeat: Option<Vec<u8>>,
}
// The systematic packet borrows the already-authenticated input. Only
// symbols solved from independent repair equations need owned storage.
#[derive(Default)]
pub(crate) struct Arrivals<'a> {
    pub direct: Option<Frame<'a>>,
    pub recovered: Vec<Vec<u8>>,
}

fn encoded(frame: Frame<'_>) -> R<Vec<u8>> {
    Ok(crate::encode(&crate::Packet {
        frame,
        report_requested: false,
        fields: Vec::new(),
    })?)
}

impl Incoming {
    fn source(&self, id: u64) -> Option<&[u8]> {
        if id + KEEP < self.next {
            return None;
        }
        let (number, bytes) = self.data.get((id % KEEP) as usize)?;
        (*number == id && !bytes.is_empty()).then_some(bytes)
    }
    fn advance(&mut self, id: u64, now: Instant) {
        if id < self.next {
            return;
        }
        for missing in self.next.max(id.saturating_sub(512))..id {
            self.missing.insert(missing, now);
        }
        self.next = id + 1;
        while self
            .missing
            .first_key_value()
            .is_some_and(|(&k, _)| k + 512 < self.next)
        {
            self.missing.pop_first();
        }
    }
    fn save<'a>(&mut self, id: u64, data: &'a [u8]) -> R<Option<Frame<'a>>> {
        if id + KEEP < self.next || self.source(id).is_some() {
            return Ok(None);
        }
        if data.len() + 2 > MAX_WIDTH {
            return Err("sliding source length".into());
        }
        // A SOURCE may carry the short DATA form even on a full-header
        // session. Keep the original bytes for future equations.
        let delivered = match decode(data)?.frame {
            frame @ (Frame::Data { seq, .. } | Frame::Fragment { seq, .. }) => {
                self.seq = self.seq.max(u64::from(seq));
                frame
            }
            Frame::Other { kind: 20, body } if body.len() >= 3 => {
                let end = u32::from_be_bytes([0, body[0], body[1], body[2]]);
                let seq = nearest(self.seq, end, 24);
                self.seq = self.seq.max(seq);
                Frame::Data {
                    seq: seq as u32,
                    payload: &body[3..],
                }
            }
            _ => return Err("invalid sliding source".into()),
        };
        self.missing.remove(&id);
        for eq in &mut self.rows {
            if let Some(c) = eq.unknown.remove(&id) {
                subtract(&mut eq.value, data, c);
            }
        }
        self.rows.retain(|e| !e.unknown.is_empty());
        let index = (id % KEEP) as usize;
        if index >= self.data.len() {
            self.data.resize_with(index + 1, Default::default);
        }
        let (number, slot) = &mut self.data[index];
        *number = id;
        slot.clear();
        // Reuse the slot for this turn of the ring, keeping capacity at
        // most MAX_WIDTH even if the next source is slightly larger.
        slot.reserve_exact(data.len().next_multiple_of(64));
        slot.extend_from_slice(data);
        Ok(Some(delivered))
    }
    fn restore(&mut self, id: u64, data: &[u8], out: &mut Vec<Vec<u8>>) -> R<()> {
        if let Some(frame) = self.save(id, data)? {
            out.push(encoded(frame)?);
        }
        Ok(())
    }
    fn solve(&mut self, out: &mut Vec<Vec<u8>>) -> R<()> {
        while let Some(eq) = self.rows.iter().find(|r| r.unknown.len() == 1) {
            let (&id, &c) = eq.unknown.first_key_value().unwrap();
            let data = recover(1, &[(vec![c], eq.value.clone())]).map_err(|_| "repair")?;
            self.restore(id, unpack_symbol(&data[0]).map_err(|_| "symbol")?, out)?;
        }
        if self.rows.len() < 2 {
            return Ok(());
        }
        let mut ids: Vec<_> = self
            .rows
            .iter()
            .flat_map(|e| e.unknown.keys().copied())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() > self.rows.len() {
            return Ok(());
        }
        let width = self.rows.iter().map(|r| r.value.len()).max().unwrap();
        let rows: Vec<_> = self
            .rows
            .iter()
            .map(|r| {
                let mut value = r.value.clone();
                value.resize(width, 0);
                (
                    ids.iter()
                        .map(|n| r.unknown.get(n).copied().unwrap_or(0))
                        .collect(),
                    value,
                )
            })
            .collect();
        if let Ok(solved) = recover(ids.len(), &rows) {
            for (id, value) in ids.into_iter().zip(solved) {
                self.restore(id, unpack_symbol(&value).map_err(|_| "symbol")?, out)?;
            }
        }
        Ok(())
    }
    fn input<'a>(&mut self, kind: u8, body: &'a [u8], now: Instant) -> R<Arrivals<'a>> {
        if body.len() < 4 {
            return Err("short sliding frame".into());
        }
        let mut ready = Arrivals::default();
        let latest = self.next.saturating_sub(1);
        if kind == 23 {
            let id = nearest(
                latest,
                u32::from_be_bytes([0, body[0], body[1], body[2]]),
                24,
            );
            self.advance(id, now);
            ready.direct = self.save(id, &body[3..])?;
        } else {
            if !(6..=MAX_WIDTH + 4).contains(&body.len()) {
                return Err("repair length".into());
            }
            let last = nearest(latest, u16::from_be_bytes([body[0], body[1]]).into(), 16);
            let how = u16::from_be_bytes([body[2], body[3]]);
            let coefficients = terms(last, how)?;
            let mut unknown = BTreeMap::new();
            for &(n, c) in &coefficients {
                if n + KEEP < self.next {
                    return Ok(ready);
                }
                if self.source(n).is_none() {
                    unknown.insert(n, c);
                }
            }
            if unknown.is_empty() || unknown.len() > 128 {
                return Ok(ready);
            }
            self.advance(last, now);
            if self.source(last).is_none() {
                self.missing.entry(last).or_insert(now);
            }
            let mut e = Equation {
                unknown,
                value: body[4..].to_vec(),
            };
            for (n, c) in coefficients {
                if let Some(data) = self.source(n) {
                    subtract(&mut e.value, data, c);
                }
            }
            self.rows.push_back(e);
            if self.rows.len() > 64 {
                self.rows.pop_front();
            }
        }
        self.rows
            .retain(|e| e.unknown.keys().all(|n| *n + KEEP >= self.next));
        self.solve(&mut ready.recovered)?;
        Ok(ready)
    }
    fn request(&mut self, now: Instant, out: &mut Vec<Vec<u8>>) {
        if self.missing.is_empty() {
            self.repeat = None;
            return;
        }
        if self.asked.is_some_and(|t| now.duration_since(t) < ASK) {
            return;
        }
        self.missing.retain(|_, t| now.duration_since(*t) < RETAIN);
        if let Some(duplicate) = self.repeat.take() {
            self.asked = Some(now);
            out.push(duplicate);
            return;
        }
        let mut ids = self
            .missing
            .iter()
            .filter_map(|(&id, &t)| (now.duration_since(t) >= ASK).then_some(id));
        let Some(first) = ids.next() else { return };
        let mut last = first;
        let mut count = 1;
        for id in ids.take(15).take_while(|id| id - first < 256) {
            last = id;
            count += 1;
        }
        self.serial = self.serial.wrapping_add(1);
        let mut nack = vec![13, 1];
        nack.extend(self.serial.to_be_bytes());
        nack.extend((last as u16).to_be_bytes());
        nack.extend(((last - first + 1) as u16).to_be_bytes());
        nack.push(count);
        self.asked = Some(now);
        self.repeat = Some(nack.clone());
        out.push(nack);
    }
}
#[derive(Default)]
pub(crate) struct Along {
    tx: Outgoing,
    rx: Incoming,
    extra: Vec<Vec<u8>>,
}
impl Along {
    pub fn push(&mut self, frame: Vec<u8>, now: Instant) -> R<Vec<Vec<u8>>> {
        self.tx.push(frame, now)
    }
    pub fn sent(&mut self, id: usize, counter: u64) {
        self.tx.weather.sent(id, counter, Instant::now());
    }
    pub fn after_probe(&mut self, id: usize) {
        self.tx.weather.after_probe(id);
    }
    pub fn active(&mut self, paths: u16) {
        self.tx.weather.active = paths;
    }
    pub fn report(&mut self, v: &[u8], queue: Duration, now: Instant) {
        self.tx.weather.update(v, queue, now);
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.tx.close.or(self.tx.delayed)
    }
    pub fn due(&mut self, now: Instant) -> R<Vec<Vec<u8>>> {
        let mut out = std::mem::take(&mut self.extra);
        self.tx.flush(now, &mut out)?;
        self.rx.request(now, &mut out);
        Ok(out)
    }
    pub fn receive<'a>(&mut self, kind: u8, body: &'a [u8], now: Instant) -> R<Arrivals<'a>> {
        if kind == 13 {
            self.tx.answer(body, &mut self.extra)?;
            Ok(Arrivals::default())
        } else {
            self.rx.input(kind, body, now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    impl Arrivals<'_> {
        fn into_frames(mut self) -> Vec<Vec<u8>> {
            if let Some(direct) = self.direct {
                self.recovered.insert(0, encoded(direct).unwrap());
            }
            self.recovered
        }
    }
    fn source(i: u8) -> Vec<u8> {
        vec![1, 0, 1, 0, 0, 0, i, i]
    }
    #[test]
    fn direct_short_source_can_unlock_an_older_owned_repair() {
        let mut tx = Outgoing::default();
        let mut rx = Incoming::default();
        let t = Instant::now();
        let first = tx.push(vec![20, 0, 0, 1, 1], t).unwrap().remove(0);
        let second = tx.push(vec![20, 0, 0, 2, 2], t).unwrap().remove(0);
        let mut repairs = Vec::new();
        tx.repairs(1, 2, 1, tx.budget, &mut repairs).unwrap();
        let pending = rx.input(24, &repairs[0][1..], t).unwrap();
        assert!(pending.direct.is_none() && pending.recovered.is_empty());
        let got = rx.input(23, &second[1..], t).unwrap();
        assert_eq!(
            got.direct,
            Some(Frame::Data {
                seq: 2,
                payload: &[2]
            })
        );
        assert_eq!(got.recovered, [source(1)]);
        assert_eq!(got.into_frames(), [source(2), source(1)]);
        assert_eq!(rx.source(1), Some(&second[4..]));
        let late = rx.input(23, &first[1..], t).unwrap();
        assert!(late.direct.is_none() && late.recovered.is_empty());
    }

    #[test]
    fn cursors_match_strict_windows_after_eviction_and_idle() {
        let mut s = Outgoing::default();
        let mut at = Instant::now();
        for i in 0..(KEEP + 32) {
            if i == KEEP + 10 {
                s.history.clear();
            }
            at += Duration::from_micros(if i < KEEP {
                1
            } else {
                [8000, 0, 32000, 20000, 60000][i as usize % 5]
            });
            if s.history.len() == KEEP as usize {
                s.history.pop_front();
            }
            s.history.push_back(Saved {
                at,
                frame: vec![],
                seed: 0,
            });
            s.next += 1;
            if i % 101 == 0 || i >= KEEP {
                let count = |ms| {
                    s.history
                        .iter()
                        .filter(|p| at.duration_since(p.at) < Duration::from_millis(ms))
                        .count()
                };
                assert_eq!(s.soon.count(&s.history, s.next), count(8));
                assert_eq!(s.sure.count(&s.history, s.next), count(40));
                assert_eq!(s.back.count(&s.history, s.next), count(60));
            }
        }
    }

    #[test]
    fn sliding_sources_do_not_alias_after_gaps_or_reordering() {
        let t = Instant::now();
        let mut rx = Incoming::default();
        let input = |r: &mut Incoming, id: u32, value| {
            let mut body = id.to_be_bytes()[1..].to_vec();
            body.extend(source(value));
            r.input(23, &body, t).unwrap().into_frames()
        };
        assert_eq!(input(&mut rx, 0, 1), [source(1)]);
        assert_eq!(input(&mut rx, KEEP as u32 - 1, 2), [source(2)]);
        assert!(input(&mut rx, 0, 3).is_empty());
        assert_eq!(rx.source(0), Some(source(1).as_slice()));
        assert_eq!(input(&mut rx, KEEP as u32 + 1, 4), [source(4)]);
        assert_eq!(rx.source(0), None);
        assert_eq!(input(&mut rx, KEEP as u32, 5), [source(5)]);
        assert!(input(&mut rx, 0, 6).is_empty());
        assert_eq!(rx.source(KEEP), Some(source(5).as_slice()));
        assert_eq!(input(&mut rx, 1_000_000, 7), [source(7)]);
        assert_eq!(rx.source(KEEP), None);
        assert!(rx.data.len() <= KEEP as usize);
    }

    #[test]
    fn recover_across_a_source_number_wrap_then_ignore_late_original() {
        let t = Instant::now();
        let start = (1u64 << 24) - 2;
        let mut tx = Outgoing {
            next: start,
            ..Default::default()
        };
        let mut rx = Incoming::default();
        rx.advance(start - 1, t);
        let inputs: Vec<_> = (0..4)
            .map(|i| tx.push(source(i), t).unwrap().remove(0))
            .collect();
        for i in [0, 3, 1] {
            assert_eq!(
                rx.input(23, &inputs[i][1..], t).unwrap().into_frames(),
                [source(i as u8)]
            );
        }
        let mut repairs = Vec::new();
        tx.repairs(start + 3, 4, 1, tx.budget, &mut repairs)
            .unwrap();
        assert_eq!(
            rx.input(24, &repairs[0][1..], t).unwrap().into_frames(),
            [source(2)]
        );
        assert!(
            rx.input(23, &inputs[2][1..], t)
                .unwrap()
                .into_frames()
                .is_empty()
        );
        assert_eq!(rx.source(start + 2), Some(source(2).as_slice()));
    }

    #[test]
    fn repair_mixed_widths_and_suppress_late_duplicates() {
        let t = Instant::now();
        let mut tx = Outgoing::default();
        let mut rx = Incoming::default();
        let mut frames = vec![];
        for i in 0..5 {
            let inner = if i == 2 {
                vec![20, 0, 0, 2, 2]
            } else {
                source(i)
            };
            frames.push(tx.push(inner, t).unwrap().remove(0));
        }
        let mut repairs = Vec::new();
        tx.repairs(4, 5, 4, tx.budget, &mut repairs).unwrap();
        let mut got = vec![];
        for i in [4, 1, 3] {
            got.extend(rx.input(23, &frames[i][1..], t).unwrap().into_frames());
        }
        for r in repairs {
            got.extend(rx.input(24, &r[1..], t).unwrap().into_frames());
        }
        got.sort();
        assert_eq!(got, (0..5).map(source).collect::<Vec<_>>());
        for f in frames {
            assert!(rx.input(23, &f[1..], t).unwrap().into_frames().is_empty());
        }
        assert!(rx.missing.is_empty());
    }
    #[test]
    fn request_lost_source_and_ignore_repeated_lot() {
        let t = Instant::now();
        let mut a = Along::default();
        let mut b = Along::default();
        a.push(source(0), t).unwrap();
        let frame = a.push(source(1), t).unwrap().remove(0);
        assert_eq!(
            b.receive(23, &frame[1..], t).unwrap().into_frames(),
            [source(1)]
        );
        let request = b.due(t + ASK).unwrap().remove(0);
        assert_eq!(request, [13, 1, 0, 1, 0, 0, 0, 1, 1]);
        a.receive(13, &request[1..], t).unwrap();
        let n = a.extra.len();
        a.receive(13, &request[1..], t).unwrap();
        assert_eq!(a.extra.len(), n);
        assert_eq!(
            b.receive(24, &a.extra[0][1..], t).unwrap().into_frames(),
            [source(0)]
        );
        assert!(b.due(t + ASK * 2).unwrap().is_empty());
    }
    #[test]
    fn counter_wrap_and_thinning() {
        assert_eq!(nearest(0xffffff, 0, 24), 1 << 24);
        assert_eq!(nearest(65538, 65534, 16), 65534);
        assert!(terms(2, 0).is_err());
        assert!(terms(2, 4 << 10).is_err());
        for bits in 0..8 {
            let items = terms(1000, (63 << 10) | (bits << 7)).unwrap();
            assert_eq!(items.len(), 32 + ((960 - 32) >> bits));
            assert!(items.windows(2).all(|p| p[0].0 > p[1].0));
        }
    }
    #[test]
    fn sizing_trace() {
        for k in [1, 4, 8, 16, 32, 64, 128, 256, 512] {
            for p in [0.0005, 0.01, 0.05, 0.1, 0.2, 0.4, 0.6] {
                for clump in [1., 1.5, 2., 4.] {
                    for target in [0.0001, 0.001, 0.02, 0.05] {
                        println!("sliding {k} {:.0}", enough(p, clump, k as f64, target));
                    }
                }
            }
        }
    }
}
