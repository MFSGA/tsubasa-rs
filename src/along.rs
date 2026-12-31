//! Wire v2 §5.12. Sliding repairs use a stream of source numbers per direction.
use crate::{
    Frame, decode,
    fec::{mixed, mul, recover, unpack_symbol},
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

fn nearest(reference: u64, end: u32, bits: u32) -> u64 {
    let width = 1u64 << bits;
    let base = (reference & !(width - 1)) | u64::from(end);
    if base + width / 2 < reference {
        base + width
    } else if base > reference + width / 2 && base >= width {
        base - width
    } else {
        base
    }
}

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

#[derive(Default)]
struct PathLoss {
    sent: u64,
    last: Option<Instant>,
    gap: f64,
    judged: u64,
    at: Option<Instant>,
    count: f64,
    lost: f64,
    dispersion: f64,
    clean: f64,
}
impl PathLoss {
    fn sent(&mut self, n: u64, now: Instant) {
        let gap = self
            .last
            .replace(now)
            .map_or(0.02, |t| now.duration_since(t).as_secs_f64().min(0.02));
        self.gap += (gap - self.gap) / 32.;
        self.sent = n;
    }
    fn report(&mut self, n: u64, bits: u128, now: Instant) {
        if bits == 0 || n > self.sent || n <= self.judged {
            return;
        }
        // Leave a short tail for packets that were overtaken in flight.
        let defer = ((0.003 / self.gap.max(1e-6)) as u64)
            .min((n - self.judged) / 2)
            .min(64);
        let first = (self.judged + 1).max(n.saturating_sub(127));
        let last = n - defer;
        let mut holes = 0.;
        let mut missing = 0.;
        let mut previous = true;
        for i in first..=last {
            let here = bits >> (n - i) & 1 != 0;
            if !here {
                missing += 1.;
                if previous {
                    holes += 1.;
                }
            }
            previous = here;
        }
        self.judged = last;
        let total = (last - first + 1) as f64;
        let fade = self
            .at
            .replace(now)
            .map_or(1., |at| (-now.duration_since(at).as_secs_f64() / 2.).exp());
        self.count *= fade;
        self.lost *= fade;
        self.dispersion *= fade;
        let expected = self.lost.max(1.) / self.count.max(1.) * total;
        if holes > expected + 4. * expected.sqrt() + 1. {
            self.count = 0.;
            self.lost = 0.;
            self.dispersion = 0.;
        }
        self.count += total;
        self.lost += missing;
        self.dispersion += (missing - total * self.lost / self.count).powi(2);
        self.clean = if missing > 0. {
            0.
        } else {
            (self.clean + total).min(1e5)
        };
    }
}

#[derive(Default)]
struct Weather(Vec<PathLoss>);
impl Weather {
    fn update(&mut self, v: &[u8]) {
        if v.len() != 53 || v[0] != v[1] & 127 {
            return;
        }
        let get = |at| u64::from_be_bytes(v[at..at + 8].try_into().unwrap());
        if let Some(path) = self.0.get_mut(v[0] as usize) {
            path.report(
                get(1) & ((1 << 56) - 1),
                (u128::from(get(45)) << 64) | u128::from(get(37)),
                Instant::now(),
            );
        }
    }
    fn estimate(&self) -> (f64, f64) {
        let (mut weight, mut lost, mut clump) = (0f64, 0f64, 1f64);
        for path in &self.0 {
            if path.lost < 0.01 {
                weight += path.count.max(path.clean);
            } else {
                weight += path.count;
                lost += path.lost;
                let variance = path.lost * (1. - path.lost / path.count);
                if variance > 0. {
                    clump = clump.max(path.dispersion / variance);
                }
            }
        }
        let n = weight.max(0.001);
        let p = lost / n;
        (
            crate::adapt::upper(p, n, 1.645)
                .min(0.1f64.max(p * 1.5))
                .min(0.6),
            clump,
        )
    }
}

struct Saved {
    at: Instant,
    frame: Vec<u8>,
    seed: u8,
}
#[derive(Default)]
struct Outgoing {
    next: u64,
    history: VecDeque<Saved>,
    weather: Weather,
    run: f64,
    credit: f64,
    asked: Option<u16>,
    spent: usize,
    repaired: VecDeque<u64>,
    close: Option<Instant>,
    delayed: Option<Instant>,
}
impl Outgoing {
    fn span(&self, at: Instant, ms: u64) -> usize {
        let d = Duration::from_millis(ms);
        self.history
            .iter()
            .rev()
            .take_while(|s| at.duration_since(s.at) < d)
            .count()
    }
    fn repairs(&mut self, last: u64, k: usize, count: usize, out: &mut Vec<Vec<u8>>) -> R<()> {
        let base = self.next - self.history.len() as u64;
        if last < base || last >= self.next || k == 0 {
            return Ok(());
        }
        let index = (last - base) as usize;
        let mut code = 1;
        while code < 63 && reach(code) < k && reach(code + 1) <= index + 1 {
            code += 1;
        }
        let mut how = code << 10;
        while reach(code).saturating_sub(32) >> (how >> 7 & 7) > 96 {
            how += 128;
        }
        for _ in 0..count.min(32) {
            let sent = &mut self.history[index];
            let how = how | u16::from(sent.seed);
            sent.seed = (sent.seed + 1) & 127;
            let mut f = vec![24];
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
        let id = self.next;
        self.next += 1;
        let mut wire = vec![23];
        wire.extend(&(id as u32).to_be_bytes()[1..]);
        wire.extend(&frame);
        self.history.push_back(Saved {
            at: now,
            frame,
            seed: 0,
        });
        if self.history.len() > KEEP as usize {
            self.history.pop_front();
        }
        self.spent = self.spent.saturating_sub(1);
        let mut out = vec![wire];
        let soon = self.span(now, 8) as f64;
        self.run = soon.max(self.run * (1. - 1. / (2. * self.run + 8.)));
        let sure = self.run.max(self.span(now, 40) as f64);
        let (p, c) = self.weather.estimate();
        let quota = |n: f64, target: f64, max: f64| enough(p, c, n, (n * target).min(max)) / n;
        let mut share = quota(self.run, 0.002, 0.02).max(quota(sure, 0.0001, 0.001));
        if self.run > 16. {
            share = share.max(enough(p / c, 1., 16., 0.01) / 16.);
        }
        self.credit += share.min(1f64.max(16. / self.run).max(2. * p / (1. - p)));
        let count = self.credit.floor() as usize;
        self.credit -= count as f64;
        if count > 0 {
            self.repairs(id, self.span(now, 60), count, &mut out)?
        }
        self.close = Some(now + Duration::from_millis(2));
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
            let (p, c) = self.weather.estimate();
            let mut need = 0usize;
            let mut n = 1usize;
            while n <= self.span(at, 8) {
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
            self.repairs(self.next - 1, self.span(at, 60), need, out)?;
            if enough(p, c, 1., 0.002) > 0. {
                self.delayed = Some(at + Duration::from_millis(25));
            }
        }
        if self.delayed.is_some_and(|t| now >= t) {
            self.delayed = None;
            self.repairs(self.next - 1, self.span(at, 60), 1, out)?;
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
            let (p, c) = self.weather.estimate();
            let count = (need + enough(p / c, 1., need as f64, 0.05) as usize).min(32);
            if self.spent + 2 * count > 512 {
                continue;
            }
            self.asked = Some(serial);
            self.spent += 2 * count;
            self.repairs(last, span, count, out)?;
        }
        Ok(())
    }
}

fn subtract(value: &mut [u8], data: &[u8], coefficient: u8) {
    for (dst, x) in value.iter_mut().zip(
        (data.len() as u16)
            .to_be_bytes()
            .into_iter()
            .chain(data.iter().copied()),
    ) {
        *dst ^= mul(coefficient, x);
    }
}
struct Equation {
    unknown: BTreeMap<u64, u8>,
    value: Vec<u8>,
}
#[derive(Default)]
struct Incoming {
    seq: u64,
    next: u64,
    data: BTreeMap<u64, Vec<u8>>,
    missing: BTreeMap<u64, Instant>,
    rows: VecDeque<Equation>,
    asked: Option<Instant>,
    serial: u16,
    repeat: Option<Vec<u8>>,
}
impl Incoming {
    fn advance(&mut self, id: u64, now: Instant) {
        if id < self.next {
            return;
        }
        for missing in self.next.max(id.saturating_sub(512))..id {
            self.missing.insert(missing, now);
        }
        self.next = id + 1;
        while self
            .data
            .first_key_value()
            .is_some_and(|(&k, _)| k + KEEP < self.next)
        {
            self.data.pop_first();
        }
        while self
            .missing
            .first_key_value()
            .is_some_and(|(&k, _)| k + 512 < self.next)
        {
            self.missing.pop_first();
        }
    }
    fn save(&mut self, id: u64, data: Vec<u8>, out: &mut Vec<Vec<u8>>) -> R<()> {
        if id + KEEP < self.next || self.data.contains_key(&id) {
            return Ok(());
        }
        if data.len() + 2 > MAX_WIDTH {
            return Err("sliding source length".into());
        }
        // A SOURCE may carry the short DATA form even on a full-header
        // session. Keep the original bytes for future equations.
        let delivered = match decode(&data)?.frame {
            Frame::Data { seq, .. } | Frame::Fragment { seq, .. } => {
                self.seq = self.seq.max(u64::from(seq));
                data.clone()
            }
            Frame::Other { kind: 20, body } if body.len() >= 3 => {
                let end = u32::from_be_bytes([0, body[0], body[1], body[2]]);
                let seq = nearest(self.seq, end, 24);
                self.seq = self.seq.max(seq);
                let mut full = vec![1];
                full.extend(((body.len() - 3) as u16).to_be_bytes());
                full.extend((seq as u32).to_be_bytes());
                full.extend(&body[3..]);
                full
            }
            _ => return Err("invalid sliding source".into()),
        };
        self.missing.remove(&id);
        for eq in &mut self.rows {
            if let Some(c) = eq.unknown.remove(&id) {
                subtract(&mut eq.value, &data, c);
            }
        }
        self.rows.retain(|e| !e.unknown.is_empty());
        out.push(delivered);
        self.data.insert(id, data);
        Ok(())
    }
    fn solve(&mut self, out: &mut Vec<Vec<u8>>) -> R<()> {
        while let Some(eq) = self.rows.iter().find(|r| r.unknown.len() == 1) {
            let (&id, &c) = eq.unknown.first_key_value().unwrap();
            let data = recover(1, &[(vec![c], eq.value.clone())]).map_err(|_| "repair")?;
            self.save(
                id,
                unpack_symbol(&data[0]).map_err(|_| "symbol")?.to_vec(),
                out,
            )?;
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
                self.save(
                    id,
                    unpack_symbol(&value).map_err(|_| "symbol")?.to_vec(),
                    out,
                )?;
            }
        }
        Ok(())
    }
    fn input(&mut self, kind: u8, body: &[u8], now: Instant) -> R<Vec<Vec<u8>>> {
        if body.len() < 4 {
            return Err("short sliding frame".into());
        }
        let mut ready = Vec::new();
        let latest = self.next.saturating_sub(1);
        if kind == 23 {
            let id = nearest(
                latest,
                u32::from_be_bytes([0, body[0], body[1], body[2]]),
                24,
            );
            self.advance(id, now);
            self.save(id, body[3..].to_vec(), &mut ready)?;
        } else {
            if !(6..=MAX_WIDTH + 4).contains(&body.len()) {
                return Err("repair length".into());
            }
            let last = nearest(latest, u16::from_be_bytes([body[0], body[1]]).into(), 16);
            let how = u16::from_be_bytes([body[2], body[3]]);
            let mut e = Equation {
                unknown: BTreeMap::new(),
                value: body[4..].to_vec(),
            };
            for (n, c) in terms(last, how)? {
                if n + KEEP < self.next {
                    return Ok(ready);
                }
                if !self.data.contains_key(&n) {
                    e.unknown.insert(n, c);
                }
            }
            if e.unknown.is_empty() || e.unknown.len() > 128 {
                return Ok(ready);
            }
            self.advance(last, now);
            if !self.data.contains_key(&last) {
                self.missing.entry(last).or_insert(now);
            }
            for (n, c) in terms(last, how)? {
                if let Some(data) = self.data.get(&n) {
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
        self.solve(&mut ready)?;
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
        let paths = &mut self.tx.weather.0;
        if paths.len() <= id {
            paths.resize_with(id + 1, Default::default);
        }
        paths[id].sent(counter & ((1 << 56) - 1), Instant::now());
    }
    pub fn report(&mut self, v: &[u8]) {
        self.tx.weather.update(v);
    }
    pub fn due(&mut self, now: Instant) -> R<Vec<Vec<u8>>> {
        let mut out = std::mem::take(&mut self.extra);
        self.tx.flush(now, &mut out)?;
        self.rx.request(now, &mut out);
        Ok(out)
    }
    pub fn receive(&mut self, kind: u8, body: &[u8], now: Instant) -> R<Vec<Vec<u8>>> {
        if kind == 13 {
            self.tx.answer(body, &mut self.extra)?;
            Ok(vec![])
        } else {
            self.rx.input(kind, body, now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(i: u8) -> Vec<u8> {
        vec![1, 0, 1, 0, 0, 0, i, i]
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
        tx.repairs(4, 5, 4, &mut repairs).unwrap();
        let mut got = vec![];
        for i in [4, 1, 3] {
            got.extend(rx.input(23, &frames[i][1..], t).unwrap());
        }
        for r in repairs {
            got.extend(rx.input(24, &r[1..], t).unwrap());
        }
        got.sort();
        assert_eq!(got, (0..5).map(source).collect::<Vec<_>>());
        for f in frames {
            assert!(rx.input(23, &f[1..], t).unwrap().is_empty());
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
        assert_eq!(b.receive(23, &frame[1..], t).unwrap(), [source(1)]);
        let request = b.due(t + ASK).unwrap().remove(0);
        assert_eq!(request, [13, 1, 0, 1, 0, 0, 0, 1, 1]);
        a.receive(13, &request[1..], t).unwrap();
        let n = a.extra.len();
        a.receive(13, &request[1..], t).unwrap();
        assert_eq!(a.extra.len(), n);
        assert_eq!(b.receive(24, &a.extra[0][1..], t).unwrap(), [source(0)]);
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
