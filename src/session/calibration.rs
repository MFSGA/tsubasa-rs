//! Active Wire v2 §5.4 measurements. Every probe and declaration is authenticated.
use super::*;
use std::{collections::BTreeMap, time::Duration};

const FLOOR: u16 = 508;
use crate::DEFAULT_WIRE as DEFAULT;
pub(super) const PROBED: u64 = 1 << 21;
const WAIT: Duration = Duration::from_millis(600);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    pub low: u16,
    pub high: u16,
    pub largest: u16,
}
mod reach;
pub(super) use reach::{Reach, SentFrame};
#[cfg(target_os = "linux")]
pub(super) fn delivery_probe(overhead: usize) -> Vec<u8> {
    let mut frame = reach::probe(u32::MAX, 100 + (OsRng.next_u32() % 100) as u16, overhead);
    frame[0] |= 0x40;
    frame
}

pub(super) fn arrival_bitmap(report: &[u8]) -> u128 {
    if report.len() != 53 {
        return 0;
    }
    let low = u64::from_be_bytes(report[37..45].try_into().unwrap());
    let high = u64::from_be_bytes(report[45..53].try_into().unwrap());
    (u128::from(high) << 64) | u128::from(low)
}
mod shape;
mod survey;
use survey::Survey;

const RETRY: Duration = Duration::from_secs(15);
const PERIOD: Duration = Duration::from_secs(300);

fn interval() -> Duration {
    // Rechecks are spread across four to six minutes.
    Duration::from_millis(240_000 + u64::from(OsRng.next_u32() % 120_000))
}

#[derive(Default)]
pub(super) struct Link {
    configured: u16,
    local: Sizes,
    active: Sizes,
    remote: Option<(u16, Sizes)>,
    pub(super) declaration: declaration::Declaration,
    next: Option<Instant>,
    enabled: bool,
    watched: bool,
    ready: Option<Instant>,
    retry: Duration,
    quiet: Duration,
    hinted: Option<Instant>,
    survey: Option<Survey>,
    replies: Vec<(usize, Vec<u8>)>,
}
impl Link {
    pub(super) fn deadline(&self) -> Option<Instant> {
        if !self.replies.is_empty() {
            return Some(Instant::now());
        }
        self.declaration
            .deadline()
            .into_iter()
            .chain(self.survey.as_ref().map(|s| s.due).or(self.next))
            .min()
    }
    fn needs_survey(&mut self, changed: bool, hint: bool, now: Instant) -> bool {
        if changed
            || (hint
                && self.watched
                && self.hinted.is_none_or(|at| now.duration_since(at) >= RETRY))
        {
            self.hinted = Some(now);
            true
        } else {
            false
        }
    }
    fn look(&mut self, now: Instant) {
        if self.enabled && self.survey.is_none() {
            self.next = Some(self.ready.unwrap_or(now).max(now));
        }
    }
    fn max(&self) -> u16 {
        if self.configured == 0 {
            DEFAULT
        } else {
            self.configured
        }
    }
    pub(super) fn limit(&self) -> u16 {
        let size = self.active.largest;
        if size == 0 {
            self.max()
        } else {
            size.min(self.max())
        }
    }
    fn declare(&mut self, s: Sizes, now: Instant) {
        if s.largest < FLOOR || s.high >= s.largest && s.low <= 64 {
            return;
        }
        self.active = s;
        if s == self.local {
            return;
        }
        self.local = s;
        let mut value = [0; 6];
        for (dst, n) in value
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip([s.low, s.high, s.largest])
        {
            dst.copy_from_slice(&n.to_be_bytes());
        }
        self.declaration.publish(17, &value, now);
    }
    pub(super) fn field(&mut self, field: &crate::Field<'_>, seen: &mut BTreeMap<u8, u16>) {
        let v = field.value;
        if field.tag == 17 && v.len() == 8 {
            let read = |i: usize| u16::from_be_bytes([v[i], v[i + 1]]);
            let (ver, low, high, largest) = (read(0), read(2), read(4), read(6));
            let top = if largest == 0 {
                self.max()
            } else {
                self.max().min(largest)
            };
            if largest != 0 && largest < FLOOR || low > high || high >= top && low <= 64 {
                return;
            }
            if self
                .remote
                .is_none_or(|(old, _)| ver.wrapping_sub(old) as i16 > 0)
            {
                self.active = Sizes {
                    low,
                    high,
                    largest: if largest == 0 { self.max() } else { largest },
                };
                self.remote = Some((ver, self.active));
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
            if round == 0 {
                self.look(Instant::now());
            } else if let Some(survey) = &mut self.survey {
                survey.record(round, size as u16);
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
                self.replies.push((id, reach::probe(round, n, overhead)));
            }
        }
    }
    fn due(&mut self, now: Instant) -> R<Vec<(usize, Vec<u8>)>> {
        let mut out = std::mem::take(&mut self.replies);
        if self.next.is_some_and(|at| at <= now) && self.survey.is_none() {
            self.next = None;
            let mut survey = Survey::start(self.max(), now);
            out.push((0, survey.request(now)));
            self.survey = Some(survey);
        }
        if let Some(s) = &mut self.survey
            && s.due <= now
        {
            match s.advance() {
                Ok(None) => out.push((0, s.request(now))),
                Ok(Some(sizes)) => {
                    self.survey = None;
                    self.declare(sizes, now);
                    self.retry = RETRY;
                    let found = sizes.high > 0 || sizes.largest < self.max();
                    if found {
                        self.quiet = RETRY;
                    }
                    self.ready = Some(now + self.quiet);
                    if !found {
                        self.quiet = (2 * self.quiet).min(PERIOD);
                    }
                    self.next = (found || !self.watched).then(|| now + interval());
                }
                Err(_) => {
                    self.survey = None;
                    self.next = Some(now + self.retry.min(interval()));
                    self.retry = (2 * self.retry).min(Duration::from_secs(600));
                }
            }
        }
        Ok(out)
    }
}
impl Session {
    pub(super) fn outbound_max(&self) -> u16 {
        self.routes
            .entries
            .iter()
            .filter(|r| r.open && r.active)
            .fold(self.link.limit(), |n, r| n.min(r.reach.limit()))
    }
    // The temporary size window and FEC reserve affect packetization,
    // not the packet count used for the congestion window.
    pub(super) fn refresh_mss(&mut self) {
        if self.routes.entries[0].path.pacer.is_none() {
            return;
        }
        let mss = self.outbound_max();
        for route in &mut self.routes.entries {
            if let Some(p) = &mut route.path.pacer {
                p.resize(mss);
            }
        }
    }
    pub fn wire_limit(&self) -> usize {
        self.link
            .shape(self.outbound_max() as usize, self.overhead())
            .limit
    }
    pub(super) fn measure_report(&mut self, v: &[u8], now: Instant) {
        if !matches!(v.len(), 37 | 53) || v[0] != v[1] & 127 {
            return;
        }
        let id = v[0] as usize;
        if id >= self.routes.entries.len() || !self.routes.entries[id].open {
            return;
        }
        let signal = self.routes.report(id, v, now);
        let limits = reach::Limits {
            current: self.outbound_max(),
            longest: self.link.limit(),
            probed: self.caps & PROBED != 0,
        };
        let r = &mut self.routes.entries[id];
        if let Some(along) = &mut self.along {
            along.report(v, r.path.forward_delay, now);
        }
        let gap = signal.vanished > 0 && signal.vanished != r.path.lengths.drops;
        let found = r.reach.report(v, now, &mut r.path, signal, limits);
        self.refresh_mss();
        if self.link.needs_survey(found || gap, signal.survey, now) {
            if self.initiator {
                self.link.look(now);
            } else if self.link.replies.len() <= 93 {
                let overhead = self.overhead();
                for _ in 0..3 {
                    self.link.replies.push((
                        id,
                        reach::probe(0, 100 + (OsRng.next_u32() % 100) as u16, overhead),
                    ));
                }
            }
        }
    }
    pub(super) fn inherit_reach(&mut self, old: &Self, now: Instant) {
        if self.caps & PROBED == 0 {
            return;
        }
        let max = self.link.limit();
        for (new, prior) in self.routes.entries.iter_mut().zip(&old.routes.entries) {
            new.reach.inherit(&prior.reach, max, now);
        }
        self.refresh_mss();
    }
    pub(super) fn reach_deadline(&self) -> Option<Instant> {
        if self.caps & PROBED == 0 {
            return None;
        }
        let now = Instant::now();
        self.routes
            .entries
            .iter()
            .filter(|r| r.open && r.active && (self.routes.entries.len() == 1 || !r.silent(now)))
            .filter_map(|r| r.reach.deadline())
            .min()
    }
    /// Last size profile requested by the peer for data sent to it.
    pub fn requested_sizes(&self) -> Option<Sizes> {
        self.link.remote.map(|(_, sizes)| sizes)
    }
    /// Most recent profile declared to the peer, including an explicit ceiling.
    pub fn measured_sizes(&self) -> Option<Sizes> {
        (self.link.local.largest != 0).then_some(self.link.local)
    }
    /// Maximum UDP payload, excluding IP and UDP headers. Zero selects the default.
    pub fn configure_link(&mut self, max: u16, calibrate: bool) -> R<()> {
        self.configure_profile(
            Sizes {
                largest: max,
                ..Sizes::default()
            },
            calibrate,
        )
    }
    /// Start with an inclusive UDP payload interval and ceiling locally.
    /// Short-header peers watch delivery counts instead of surveying
    /// healthy links on startup. Explicit requests still start a survey.
    /// Successful surveys apply the result locally and ask the peer to
    /// use it as well. A zero ceiling selects 1452.
    pub fn configure_profile(&mut self, mut sizes: Sizes, calibrate: bool) -> R<()> {
        let max = sizes.largest;
        if max != 0 && !(FLOOR..=2048).contains(&max) {
            return Err("wire size must be 508..=2048".into());
        }
        if max == 0 {
            sizes.largest = DEFAULT;
        }
        if sizes.low > sizes.high || sizes.high >= sizes.largest && sizes.low <= 64 {
            return Err("invalid wire size window".into());
        }
        self.link.configured = max;
        let now = Instant::now();
        self.reports.arm(self.initiator, false, now);
        self.link.enabled = calibrate;
        self.link.ready = None;
        self.link.hinted = None;
        self.link.retry = RETRY;
        self.link.quiet = RETRY;
        self.link.watched = self.caps & SHORT != 0;
        self.link.next = (calibrate && !self.link.watched).then_some(now);
        self.link.survey = None;
        self.link.replies.clear();
        for route in &mut self.routes.entries {
            route.reach = Reach::default();
            *route.path.lengths = Default::default();
            route.path.ceiling = None;
        }
        // A manual window is an egress setting. Keep the explicit
        // MTU-only declaration used by configure_link.
        self.link.active = sizes;
        if sizes.high == 0 && (max != 0 || self.link.local.largest != 0) {
            self.link.declare(sizes, now);
        } else {
            self.link.declaration.clear();
            self.link.local = Sizes::default();
        }
        self.refresh_mss();
        Ok(())
    }
    /// Request a new reverse survey when calibration is enabled. An
    /// in-progress survey continues and the cooldown after success applies.
    pub fn request_calibration(&mut self) {
        self.link.look(Instant::now());
    }
    pub(super) fn overhead(&self) -> usize {
        self.tx.header_len() + 16
    }
    pub(super) fn flush_link(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        if self.caps & PROBED != 0 {
            let overhead = self.overhead();
            let max = self.link.limit();
            for id in 0..self.routes.entries.len() {
                // The sole path has no alternate liveness timer. When a
                // long report request is lost it needs the short probe most.
                let single = self.routes.entries.len() == 1;
                let r = &mut self.routes.entries[id];
                let now = Instant::now();
                if !single {
                    r.reach.multipath(r.active && r.open);
                }
                if !r.open || !r.active || !single && r.silent(now) {
                    continue;
                }
                let pending = r.reach.due(now, max, overhead);
                if !pending.is_empty() {
                    for f in pending {
                        self.send_on(id, sock, peer, f)?;
                    }
                    if let Some(along) = &mut self.along {
                        along.after_probe(id);
                    }
                }
            }
        }
        let frames = self.link.due(Instant::now())?;
        self.refresh_mss();
        for (id, frame) in frames {
            self.send_on(id, sock, peer, frame)?;
        }
        Ok(())
    }
}
#[test]
fn declarations_retry_until_seen_and_ignore_old_sizes() {
    let mut sender = Link::default();
    let mut receiver = Link::default();
    let mut seen = BTreeMap::new();
    let t = Instant::now();
    let first = Sizes {
        low: 393,
        high: 536,
        largest: 1273,
    };
    sender.declare(first, t);
    let ms = Duration::from_millis;
    let request = |s: &mut Link, at| {
        let mut f = vec![128];
        s.declaration.gather(&mut f, 100, at, true, ms(0));
        f.extend(10u16.to_be_bytes());
        f
    };
    assert_eq!(sender.deadline(), Some(t + ms(5)));
    let old = request(&mut sender, t + ms(5));
    assert_eq!(sender.deadline(), Some(t + ms(25)));
    let copy = request(&mut sender, t + ms(25));
    assert_eq!(copy, old);
    receiver.field(&decode(&copy).unwrap().fields[0], &mut seen);
    assert_eq!(receiver.limit(), 1273);
    assert_eq!(receiver.shape(1273, 24).padded(380), 513);
    assert_eq!(receiver.shape(508, 24).limit, 392);
    sender.declare(
        Sizes {
            largest: 1452,
            ..Default::default()
        },
        t,
    );
    let new = request(&mut sender, t);
    receiver.field(&decode(&new).unwrap().fields[0], &mut seen);
    receiver.field(&decode(&copy).unwrap().fields[0], &mut seen);
    assert_eq!(receiver.limit(), 1452);
    assert_eq!(seen[&17], 2);
    let mut round = Duration::ZERO;
    sender.declaration.seen(&[17, 0, 1], t + ms(24), &mut round);
    assert!(sender.deadline().is_some());
    sender.declaration.seen(&[17, 0, 2], t + ms(26), &mut round);
    assert_eq!(round, ms(26));
    assert!(sender.deadline().is_none());
}

#[test]
fn extra_survey_requests_obey_backoff_but_normal_discovery_is_immediate() {
    let mut link = Link::default();
    let at = Instant::now();
    assert!(!link.needs_survey(false, true, at));
    link.watched = true;
    assert!(link.needs_survey(false, true, at));
    assert!(!link.needs_survey(false, true, at + RETRY / 2));
    assert!(link.needs_survey(true, false, at + RETRY / 2));
    assert!(!link.needs_survey(false, true, at + RETRY));
    assert!(link.needs_survey(false, true, at + 2 * RETRY));
    link.look(at);
    assert!(link.next.is_none());
}
