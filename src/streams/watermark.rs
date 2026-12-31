//! A sender advertises the oldest packet whose stripe can still need
//! repairs. After a long upload, one more watermark lets an idle receiver
//! discard its last retained stripe even if no new application data follows.
use super::*;
use rand_core::{OsRng, RngCore};

const MIN_PACKETS: u64 = 32;

#[derive(Default)]
pub(super) struct Marks {
    client: bool,
    // Watermarks are monotonic. Keep only their change points until
    // the peer identifies a packet at or beyond the change.
    history: VecDeque<(u64, u64)>,
    heard: u64,
    latest: u64,
    live: bool,
    pub due: Option<Instant>,
    pub ping: bool,
}

impl Marks {
    pub fn new(client: bool) -> Self {
        Self {
            client,
            ..Default::default()
        }
    }
    pub fn sent(&mut self, pn: u64, first: u64, member: bool) {
        if !self.client {
            return;
        }
        if member {
            self.latest = pn;
            self.live = true;
        }
        self.ping = false;
        let last = self.history.back().map_or(self.heard, |&(_, w)| w);
        if first > last {
            if self.history.len() >= RECEIVE_SPAN as usize {
                self.history.pop_front();
            }
            self.history.push_back((pn, first));
        }
    }
    pub fn heard(&mut self, high: u64) {
        while self.history.front().is_some_and(|&(pn, _)| pn <= high) {
            self.heard = self.history.pop_front().unwrap().1;
        }
    }
    fn needed(&self) -> bool {
        self.client && !self.live && self.latest.saturating_sub(self.heard) >= MIN_PACKETS
    }
    pub fn settled(&mut self, now: Instant, active: bool) {
        if self.live && !active {
            self.live = false;
            if self.needed() {
                let jitter = (u64::from(OsRng.next_u32()) * 1_000_000_000) >> 32;
                self.due = Some(now + Duration::from_nanos(1_000_000_000 + jitter));
            }
        }
    }
    pub fn tick(&mut self, now: Instant) {
        if self.due.is_some_and(|at| now >= at) {
            self.due = None;
            self.ping |= self.needed();
        }
    }
}

/// Receiver storage for FEC symbols. Byte counts exclude map entries,
/// application buffers, and spare allocation capacity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Retained {
    pub stripes: usize,
    pub sources: usize,
    pub repairs: usize,
    pub bytes: usize,
}

impl Connection {
    // Keep statistics and already delivered events available after a peer
    // sends GONE. No more reports or repairs can be sent on this token.
    pub(super) fn release_coding(&mut self) {
        let stats = self.encoder.stats;
        self.encoder = Default::default();
        self.encoder.stats = stats;
        self.marks = Default::default();
        self.sent.clear();
        self.seen.clear();
        self.stripes.clear();
    }

    /// Inspect the stored stripe bodies on demand. This walks the live stripes.
    pub fn retained_fec(&self) -> Retained {
        let mut state = Retained {
            stripes: self.stripes.len(),
            ..Default::default()
        };
        for stripe in self.stripes.values() {
            state.sources += stripe.members.len();
            state.repairs += stripe.repairs.len();
            state.bytes += stripe
                .members
                .values()
                .chain(stripe.repairs.values())
                .map(Vec::len)
                .sum::<usize>();
        }
        state
    }
}

#[test]
fn mark_trace() {
    let t = Instant::now();
    for n in 0..4096u64 {
        let mut m = Marks::new(n % 4 != 0);
        m.live = n % 5 == 0;
        m.latest = n * 71 % 1001;
        let delta = n % 91;
        if m.latest > delta {
            m.heard = m.latest - delta;
        }
        m.heard = m.heard.max(n % 13);
        if n % 7 != 0 {
            m.due = Some(t + Duration::from_millis(n % 3) - Duration::from_millis(1));
        }
        m.ping = n % 29 == 0;
        m.tick(t);
        println!("mark {n} {} {} {}", m.needed(), m.ping, m.due.is_none());
    }
}

#[test]
fn hearing_a_new_watermark_cancels_a_quiet_ping() {
    let t = Instant::now();
    let mut m = Marks::new(true);
    for pn in 1..=64 {
        m.sent(pn, 1, true);
    }
    assert_eq!(m.history.len(), 1);
    m.heard(64);
    m.settled(t, false);
    let at = m.due.unwrap();
    assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&(at - t)));
    m.sent(65, 65, false);
    m.heard(64);
    assert_eq!(m.heard, 1);
    m.heard(65);
    assert_eq!(m.heard, 65);
    m.tick(at);
    assert!(!m.ping);
}

#[test]
fn ping_reclaims_idle_receiver_storage_only_after_every_stripe_is_settled() {
    let t = Instant::now();
    let mut src = Connection::new(2, true);
    let mut dst = Connection::new(2, false);
    src.set_keepalive(None).unwrap();
    let id = src.open("echo").unwrap();
    src.write(id, &[9; 48 * 1024]).unwrap();
    // Allow more than the watermark threshold in one flight.
    src.set_send_budget(SendBudget {
        window: 512 << 10,
        bytes_per_second: 1e9,
        overhead: 30,
        srtt: Duration::from_millis(600),
        variation: Duration::from_millis(10),
        probing_rtt: false,
    })
    .unwrap();
    for i in 0..8 {
        let now = t + Duration::from_millis(i * 5);
        while let Some(p) = src.poll_transmit(now) {
            dst.receive_at(&p, now).unwrap();
        }
        while let Some(p) = dst.poll_transmit(now) {
            src.receive_at(&p, now).unwrap();
        }
    }
    assert!(!src.encoder.active());
    assert!(dst.retained_fec().stripes > 0);
    let at = src.marks.due.unwrap();
    assert!(src.poll_transmit(at - Duration::from_nanos(1)).is_none());
    let p = src.poll_transmit(at).unwrap();
    assert_eq!(src.coding_stats().watermark_pings, 1);
    dst.receive_at(&p, at).unwrap();
    assert_eq!(dst.retained_fec(), Retained::default());
    assert_eq!(src.marks.due, None);
}

#[test]
fn window_probe_does_not_discard_unsettled_prefix() {
    let mut c = Connection::new(4, true);
    let t = Instant::now();
    let id = c.open("pending").unwrap();
    c.write(id, b"not settled").unwrap();
    let p = c.poll_transmit(t).unwrap();
    let pn = wire::parse(&p).unwrap().pn;
    c.clock.forced = 2;
    c.encoder = Default::default();
    let ping = c.poll_transmit(t).unwrap();
    assert_eq!(wire::parse(&ping).unwrap().watermark, pn);
}

#[test]
fn gone_releases_symbols_without_losing_delivered_events_or_counters() {
    let now = Instant::now();
    let mut c = Connection::new(9, true);
    let mut s = Connection::new(9, false);
    let id = c.open("echo").unwrap();
    c.write(id, b"delivered").unwrap();
    while let Some(bytes) = c.poll_transmit(now) {
        s.receive_at(&bytes, now).unwrap();
    }
    assert!(c.encoder.active());
    assert!(s.retained_fec().bytes > 0);
    let sources = c.coding_stats().sources;
    s.receive_at(&c.close(), now).unwrap();
    assert!(!c.encoder.active());
    assert_eq!(c.coding_stats().sources, sources);
    assert_eq!(s.retained_fec(), Retained::default());
    assert!(matches!(s.poll_event(), Some(Event::Opened { .. })));
    assert!(matches!(s.poll_event(), Some(Event::Data { bytes, .. }) if bytes == b"delivered"));
    assert_eq!(s.poll_event(), Some(Event::Closed));
    assert!(s.next_send().is_none());
}
