//! Active Wire v2 §5.4 measurements. Every probe and declaration is authenticated.
use super::*;
use std::{collections::BTreeMap, time::Duration};

const FLOOR: u16 = 508;
const DEFAULT: u16 = 1452;
pub(super) const PROBED: u64 = 1 << 21;
const WAIT: Duration = Duration::from_millis(600);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub low: u16,
    pub high: u16,
    pub largest: u16,
}
impl Sizes {
    fn cap(self) -> u16 {
        if self.low >= 128 && self.high >= self.low {
            self.largest.min(self.low - 1)
        } else {
            self.largest
        }
    }
}

// Probe the coarse grid in one round. Bisect every observed pass/fail
// transition, retaining a known-good control size on each retry.
struct Survey {
    round: u32,
    marks: BTreeMap<u16, bool>,
    asked: BTreeMap<u16, bool>,
    due: Instant,
    retries: u8,
}
impl Survey {
    fn start(max: u16, now: Instant) -> Self {
        let mut s = Self {
            round: 1,
            marks: BTreeMap::new(),
            asked: BTreeMap::new(),
            due: now,
            retries: 0,
        };
        for n in [
            64, 128, 256, 320, 384, 448, 508, 512, 576, 704, 896, 1152, 1400, max,
        ] {
            if n <= max {
                s.asked.insert(n, false);
            }
        }
        s
    }
    fn request(&mut self, now: Instant) -> Vec<u8> {
        self.round = self.round.wrapping_add(1);
        self.due = now + WAIT;
        let mut request = vec![4];
        request.extend(self.round.to_be_bytes());
        request.push(self.asked.len() as u8);
        for &n in self.asked.keys() {
            request.extend(n.to_be_bytes());
            request.push(3);
        }
        request
    }
    fn advance(&mut self) -> Option<Sizes> {
        if !self.asked.values().any(|&x| x) {
            self.retries += 1;
            return None;
        }
        self.retries = 0;
        for (size, passed) in std::mem::take(&mut self.asked) {
            self.marks
                .entry(size)
                .and_modify(|p| *p |= passed)
                .or_insert(passed);
        }
        let mut prev = None;
        let mut largest = 0;
        for (&n, &pass) in &self.marks {
            if let Some((p, ok)) = prev
                && ok != pass
                && n > p + 1
            {
                self.asked.insert((n + p) / 2, false);
            }
            prev = Some((n, pass));
            if pass {
                largest = n;
            }
        }
        if !self.asked.is_empty() {
            self.asked.insert(largest, false);
            return None;
        }
        let mut failures = self
            .marks
            .iter()
            .filter_map(|(&n, &ok)| (!ok && n < largest).then_some(n));
        let low = failures.next().unwrap_or(0);
        Some(Sizes {
            low,
            high: failures.next_back().unwrap_or(low),
            largest,
        })
    }
}

#[derive(Default)]
pub(super) struct Link {
    configured: u16,
    local: Sizes,
    remote: Option<(u16, Sizes)>,
    declaration: Option<(Instant, Duration)>,
    version: u16,
    next: Option<Instant>,
    survey: Option<Survey>,
    replies: Vec<(usize, Vec<u8>)>,
}
impl Link {
    fn max(&self) -> u16 {
        if self.configured == 0 {
            DEFAULT
        } else {
            self.configured
        }
    }
    pub(super) fn limit(&self) -> u16 {
        self.remote
            .map_or(self.max(), |(_, s)| self.max().min(s.cap()))
    }
    fn declare(&mut self, s: Sizes, now: Instant) {
        if s.largest < FLOOR || s == self.local {
            return;
        }
        self.local = s;
        self.version = self.version.wrapping_add(1);
        self.declaration = Some((now, Duration::from_millis(100)));
    }
    pub(super) fn field(&mut self, field: &crate::Field<'_>, seen: &mut BTreeMap<u8, u16>) {
        let v = field.value;
        if field.tag == 2 {
            if v.as_chunks::<3>()
                .0
                .iter()
                .any(|b| b[0] == 17 && b[1..] == self.version.to_be_bytes())
            {
                self.declaration = None;
            }
        } else if field.tag == 17 && v.len() == 8 {
            let read = |i: usize| u16::from_be_bytes([v[i], v[i + 1]]);
            let (ver, low, high, largest) = (read(0), read(2), read(4), read(6));
            if largest != 0 && largest < FLOOR || low > high {
                return;
            }
            if self
                .remote
                .is_none_or(|(old, _)| ver.wrapping_sub(old) as i16 > 0)
            {
                self.remote = Some((
                    ver,
                    Sizes {
                        low,
                        high,
                        largest: if largest == 0 { self.max() } else { largest },
                    },
                ));
            }
            seen.insert(17, self.remote.unwrap().0);
        }
    }
    pub(super) fn incoming(&mut self, id: usize, frame: &Frame<'_>, size: usize, overhead: usize) {
        let Frame::Other {
            kind: kind @ (4 | 5),
            body,
        } = *frame
        else {
            return;
        };
        if body.len() < 5 {
            return;
        }
        let round = u32::from_be_bytes(body[..4].try_into().unwrap());
        if kind == 4 && matches!(round, 0 | u32::MAX) {
            return;
        }
        if kind == 5 {
            if body.len() < 6 || u16::from_be_bytes([body[4], body[5]]) as usize != size {
                return;
            }
            if round == 0 && self.next.is_some() {
                self.next = Some(Instant::now());
            }
            if let Some(s) = &mut self.survey
                && s.round == round
                && let Some(pass) = s.asked.get_mut(&(size as u16))
            {
                *pass = true;
            }
            return;
        }
        let Some(specs) = body.get(5..5 + 3 * usize::from(body[4])) else {
            return;
        };
        for spec in specs.as_chunks::<3>().0 {
            let n = u16::from_be_bytes([spec[0], spec[1]]);
            if !(48..=self.max()).contains(&n) {
                continue;
            }
            for _ in 0..spec[2].min(16) {
                if self.replies.len() >= 96 {
                    return;
                }
                let mut probe = vec![5];
                probe.extend(round.to_be_bytes());
                probe.extend(n.to_be_bytes());
                probe.resize(n as usize - overhead, 0);
                self.replies.push((id, probe));
            }
        }
    }
    fn due(&mut self, now: Instant) -> R<Vec<(usize, Vec<u8>)>> {
        let mut out = std::mem::take(&mut self.replies);
        if self.next.is_some_and(|at| at <= now) && self.survey.is_none() {
            let mut s = Survey::start(self.max(), now);
            s.round = OsRng.next_u32() & 0x7fff_ffff;
            out.push((0, s.request(now)));
            self.survey = Some(s);
        }
        if let Some(s) = &mut self.survey
            && s.due <= now
        {
            if let Some(sizes) = s.advance() {
                self.declare(sizes, now);
                self.survey = None;
                self.next = Some(now + Duration::from_secs(300));
            } else if s.retries >= 8 {
                self.survey = None;
                self.next = Some(now + Duration::from_secs(15));
            } else {
                out.push((0, s.request(now)));
            }
        }
        if let Some((at, delay)) = self.declaration
            && at <= now
        {
            let mut v = vec![];
            for n in [
                self.version,
                self.local.low,
                self.local.high,
                self.local.largest,
            ] {
                v.extend(n.to_be_bytes());
            }
            let frame = encode(&Packet {
                frame: Frame::Empty,
                report_requested: false,
                fields: vec![crate::Field { tag: 17, value: &v }],
            })?;
            out.push((0, frame));
            self.declaration = Some((now + delay, (delay * 2).min(Duration::from_secs(5))));
        }
        Ok(out)
    }
}
impl Session {
    pub fn wire_limit(&self) -> usize {
        self.routes
            .entries
            .iter()
            .fold(self.link.limit(), |n, r| n.min(r.reach.limit())) as usize
    }
    pub fn measured_sizes(&self) -> Option<Sizes> {
        (self.link.version != 0).then_some(self.link.local)
    }
    /// Maximum UDP payload, excluding IP and UDP headers. Zero selects the default.
    pub fn configure_link(&mut self, max: u16, calibrate: bool) -> R<()> {
        if max != 0 && !(FLOOR..=2048).contains(&max) {
            return Err("wire size must be 508..=2048".into());
        }
        self.link.configured = max;
        let now = Instant::now();
        self.link.next = calibrate.then_some(now);
        self.link.survey = None;
        if calibrate && self.caps & PROBED != 0 {
            self.routes.entries[0].reach.begin(self.link.max(), now);
        }
        if max != 0 {
            self.link.declare(
                Sizes {
                    largest: max,
                    ..Default::default()
                },
                now,
            );
        }
        Ok(())
    }
    pub(super) fn overhead(&self) -> usize {
        if self.tx.short { 24 } else { 28 }
    }
    pub(super) fn flush_link(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        if self.caps & PROBED != 0 {
            let overhead = self.overhead();
            let max = self.link.limit();
            for id in 0..self.routes.entries.len() {
                if self.routes.entries[id].silent(Instant::now()) {
                    continue;
                }
                let pending = self.routes.entries[id]
                    .reach
                    .due(Instant::now(), max, overhead);
                for f in pending {
                    self.send_on(id, sock, peer, f)?;
                }
            }
        }
        for (id, frame) in self.link.due(Instant::now())? {
            self.send_on(id, sock, peer, frame)?;
        }
        Ok(())
    }
}
#[test]
fn grid_and_bisection() {
    let mut s = Survey::start(DEFAULT, Instant::now());
    for _ in 0..16 {
        for (&size, pass) in &mut s.asked {
            *pass = size <= 1273 && !(393..=536).contains(&size);
        }
        if let Some(result) = s.advance() {
            assert_eq!(
                result,
                Sizes {
                    low: 393,
                    high: 536,
                    largest: 1273
                }
            );
            return;
        }
    }
    panic!("survey failed to converge");
}

// Outgoing discovery is independent of the reverse survey. Probe a range,
// ending on a short packet so an ACK can still get back across a smaller link.
#[derive(Default)]
pub(super) struct Reach {
    range: Option<(u16, u16)>,
    passed: Option<u16>,
    sent: Vec<(u64, u16)>,
    due: Option<Instant>,
    unanswered: u8,
    pending: Option<Instant>,
    long: std::collections::VecDeque<(u64, u16)>,
    longest: u16,
    checked: Option<Instant>,
}
impl Reach {
    pub(super) fn limit(&self) -> u16 {
        self.passed.unwrap_or(u16::MAX)
    }
    pub(super) fn note(&mut self, ctr: u64, size: u16, frame: &[u8]) {
        if frame[0] & 63 == 5 && frame[1..5] == [255; 4] {
            if self.range.is_some() && self.sent.len() < 10 {
                self.sent.push((ctr, size));
            }
        } else if size > FLOOR && matches!(frame[0] & 63, 1 | 2 | 7 | 8 | 15 | 19..=24) {
            self.longest = self.longest.max(size);
            if self.long.len() == 128 {
                self.long.pop_front();
            }
            self.long.push_back((ctr, size));
            self.pending.get_or_insert_with(Instant::now);
        }
    }
    pub(super) fn too_big(&mut self, size: u16) {
        self.passed = Some(self.limit().min((size / 2 + 48).max(FLOOR)));
        self.range = Some((FLOOR, size.saturating_sub(1).max(FLOOR)));
        self.due = Some(Instant::now());
    }
    pub(super) fn begin(&mut self, max: u16, now: Instant) {
        self.range = Some(((max / 2 + 48).max(FLOOR).min(max), max));
        self.due = Some(now);
        self.unanswered = 0;
    }
    pub(super) fn report(&mut self, v: &[u8], now: Instant) {
        if !matches!(v.len(), 37 | 53) {
            return;
        }
        let ctr = u64::from_be_bytes(v[1..9].try_into().unwrap());
        if self
            .long
            .iter()
            .any(|&(n, len)| n == ctr && len >= self.longest)
        {
            self.pending = None;
            self.longest = 0;
            self.long.clear();
        }
        if v.len() != 53 || self.sent.last().is_none_or(|&(n, _)| ctr < n) {
            return;
        }
        let came = |n: u64| {
            let d = ctr - n;
            if d >= 128 {
                return false;
            }
            let start = 37 + 8 * (d / 64) as usize;
            u64::from_be_bytes(v[start..start + 8].try_into().unwrap()) & (1 << (d % 64)) != 0
        };
        let Some(largest) = self
            .sent
            .iter()
            .filter(|&&(n, _)| came(n))
            .map(|&(_, s)| s)
            .max()
        else {
            return;
        };
        let next = self
            .sent
            .iter()
            .map(|&(_, s)| s)
            .filter(|&s| s > largest)
            .min();
        self.sent.clear();
        self.unanswered = 0;
        self.longest = 0;
        self.pending = None;
        self.long.clear();
        self.passed = Some(largest);
        self.range = next.filter(|&n| n > largest + 1).map(|n| (largest, n - 1));
        self.due = self.range.map(|_| now);
        self.checked = Some(now);
    }
    pub(super) fn due(&mut self, now: Instant, max: u16, overhead: usize) -> Vec<Vec<u8>> {
        if self.pending.is_some_and(|t| now.duration_since(t) >= WAIT)
            && self.range.is_none()
            && self
                .checked
                .is_none_or(|t| now.duration_since(t) > Duration::from_secs(30))
        {
            self.begin(max, now);
        }
        if self.due.is_none_or(|at| at > now) {
            return vec![];
        }
        if self.unanswered >= 4 {
            self.range = None;
            self.due = None;
            self.checked = Some(now);
            self.sent.clear();
            return vec![];
        }
        let Some((mut low, high)) = self.range else {
            return vec![];
        };
        if self.unanswered > 0 {
            low = FLOOR.min(high);
        }
        self.pending = None;
        self.sent.clear();
        self.unanswered += 1;
        self.due = Some(now + WAIT);
        let mut out = vec![];
        for i in 0..=9 {
            let size = if i == 9 {
                low
            } else {
                low + (high - low) * i / 8
            };
            if (size as usize) < overhead + 7 {
                continue;
            }
            let mut v = vec![if i == 9 { 0x45 } else { 5 }, 255, 255, 255, 255];
            v.extend(size.to_be_bytes());
            v.resize(size as usize - overhead, 0);
            out.push(v);
        }
        out
    }
}
#[test]
fn bitmap_discovers_outbound_ceiling() {
    let t = Instant::now();
    let mut r = Reach::default();
    r.begin(1452, t);
    for _ in 0..5 {
        let mut bits = 0u64;
        for (n, f) in r.due(t, 1452, 24).iter().enumerate() {
            let size = (f.len() + 24) as u16;
            r.note(n as u64, size, f);
            if size <= 1273 {
                bits |= 1 << (9 - n);
            }
        }
        let mut v = [0; 53];
        v[8] = 9;
        v[37..45].copy_from_slice(&bits.to_be_bytes());
        r.report(&v, t);
        if r.range.is_none() {
            break;
        }
    }
    assert_eq!(r.limit(), 1273);
}
