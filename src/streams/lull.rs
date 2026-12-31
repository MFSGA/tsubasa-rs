//! Ping a quiet open stream after a request or an apparently unfinished
//! response. This is separate from retransmitting data already in flight.
use super::*;
use rand_core::{OsRng, RngCore};

pub(super) struct Lull {
    client: bool,
    longest: usize,
    asking: BTreeSet<u64>,
    intervals: u32,
    sent: Option<Instant>,
    pub heard: Option<Instant>,
    keep: Option<Duration>,
    jitter: bool,
    pub due: bool,
}

fn draw() -> Duration {
    Duration::from_millis(35_000 + ((u64::from(OsRng.next_u32()) * 15_000) >> 32))
}
impl Lull {
    pub fn new(client: bool) -> Self {
        Self {
            client,
            longest: 0,
            asking: BTreeSet::new(),
            intervals: 0,
            sent: None,
            heard: None,
            keep: client.then(draw),
            jitter: client,
            due: false,
        }
    }
    pub fn asks(&mut self, id: u64) {
        if self.client && self.asking.insert(id) && self.intervals == 0 {
            self.intervals = 4;
        }
    }
    pub fn answered(&mut self, id: u64) {
        self.asking.remove(&id);
    }
    pub fn expects(&mut self, size: usize, fin: bool) {
        self.longest = self.longest.max(size);
        self.intervals = if !fin && size >= 1000.max(self.longest * 15 / 16) {
            1
        } else if !self.asking.is_empty() {
            4
        } else {
            0
        };
    }
    pub fn sent(&mut self, now: Instant) {
        self.due = false;
        self.sent = Some(now);
    }
    fn deadline(&self, timeout: Duration) -> Option<Instant> {
        if self.due {
            return None;
        }
        let sent = self.sent?;
        let keep = self.keep.and_then(|every| sent.checked_add(every));
        if !self.client || self.intervals == 0 {
            return keep;
        }
        let since = sent.max(self.heard.unwrap_or(sent));
        since
            .checked_add(timeout.saturating_mul(self.intervals))
            .into_iter()
            .chain(keep)
            .min()
    }
    fn fire(&mut self, timeout: Duration) {
        self.due = true;
        self.intervals = self.intervals.saturating_mul(2);
        if timeout.saturating_mul(self.intervals) > Duration::from_secs(2) {
            self.intervals = 0;
        }
        if self.jitter {
            self.keep = Some(draw());
        }
    }
}
impl Connection {
    /// Set an interval for idle, open, clocked connections. Initiators
    /// default to 35–50 seconds, responders to disabled. None disables
    /// the periodic timer. Probes for a pending response are independent.
    pub fn set_keepalive(&mut self, interval: Option<Duration>) -> R<()> {
        if interval.is_some_and(|d| d.is_zero()) {
            return Err("zero stream keepalive interval".into());
        }
        self.lull.keep = interval;
        self.lull.jitter = false;
        Ok(())
    }
    pub(super) fn ping_at(&self) -> Option<Instant> {
        if self.clock.unsettled() != 0 || self.streams.is_empty() {
            return None;
        }
        self.lull.deadline(self.clock.timeout()?)
    }
    pub(super) fn check_lull(&mut self, now: Instant) {
        if self.ping_at().is_some_and(|at| now >= at) {
            self.lull.fire(self.clock.timeout().unwrap());
        }
    }
}

#[test]
fn lull_trace() {
    for n in 0..128 {
        let mut c = Connection::new(1, n % 5 != 0);
        c.set_keepalive((n % 3 == 0).then_some(Duration::from_secs(37)))
            .unwrap();
        c.streams.insert(1, Stream::new(true, WINDOW));
        c.streams.insert(3, Stream::new(true, WINDOW));
        c.set_send_budget(SendBudget {
            srtt: Duration::from_micros(n * 729 % 69000),
            variation: Duration::from_micros(n * 439 % 18600),
            window: 65536,
            bytes_per_second: 2e6,
            overhead: 26,
            probing_rtt: false,
        })
        .unwrap();
        c.clock.probes = (n % 4) as u32;
        for i in 0..16 {
            let now = Instant::now();
            c.lull.sent(now);
            c.lull.heard = Some(now + Duration::from_millis(i % 3 * 5));
            if i == 0 || i == 9 {
                c.lull.asks(1);
            }
            if i == 1 {
                c.lull.asks(3);
            }
            if i == 2 || i == 11 {
                c.lull.answered(1);
                c.lull.expects(1452, n % 9 == 0);
            }
            if i == 3 || i == 12 {
                c.lull.answered(3);
                c.lull.expects(
                    [999, 1000, 1360, 1361, 1400, 1452][n as usize % 6],
                    n % 7 == 0,
                );
            }
            if i == 7 {
                c.clock.listed.sent(10, 0, 17);
            }
            if i == 8 {
                c.clock.progress(11, &[0; crate::auth::PATHS]);
            }
            let due = c.ping_at();
            let delta = due.map_or(-1, |at| at.duration_since(now).as_micros() as i64);
            if let Some(at) = due {
                c.check_lull(at - Duration::from_nanos(1));
                assert!(!c.lull.due);
                c.check_lull(at);
            }
            println!("ping {n} {i} {delta} {}", c.lull.due);
        }
    }
}

#[test]
fn periodic_ping_is_numbered_and_cannot_delay_new_data() {
    let mut c = Connection::new(1, true);
    assert!(c.set_keepalive(Some(Duration::ZERO)).is_err());
    let at = Instant::now();
    c.set_keepalive(Some(Duration::from_secs(3))).unwrap();
    c.set_send_budget(SendBudget {
        srtt: Duration::from_millis(6),
        variation: Duration::from_millis(1),
        bytes_per_second: 5e5,
        window: 32000,
        overhead: 26,
        probing_rtt: false,
    })
    .unwrap();
    c.lull.sent(at);
    assert_eq!(c.ping_at(), None);
    c.streams.insert(1, Stream::new(true, WINDOW));
    let due = at + Duration::from_secs(3);
    assert_eq!(c.ping_at(), Some(due));
    assert!(c.poll_transmit(due - Duration::from_micros(1)).is_none());
    let first = c.poll_transmit(due).unwrap();
    assert_eq!(first, [1, 0, 6]);
    assert_eq!(c.coding_stats().idle_pings, 1);
    assert!(c.ping_at().is_none());
    c.clock.progress(2, &[0; crate::auth::PATHS]);
    assert_eq!(c.write(1, b"some work").unwrap(), 9);
    let next = c.ping_at().unwrap();
    let second = c.poll_transmit(next).unwrap();
    assert!(wire::carries(&second));
    assert_eq!(c.coding_stats().idle_pings, 1);
}

#[test]
fn disable_periodic_timer_preserves_pending_response_probe() {
    let now = Instant::now();
    let mut lull = Lull::new(true);
    assert!((Duration::from_secs(35)..Duration::from_secs(50)).contains(&lull.keep.unwrap()));
    lull.sent(now);
    lull.keep = None;
    lull.jitter = false;
    let pto = Duration::from_millis(20);
    assert_eq!(lull.deadline(pto), None);
    lull.asks(1);
    assert_eq!(lull.deadline(pto), Some(now + 4 * pto));
    lull.answered(1);
    lull.expects(1300, false);
    assert_eq!(lull.deadline(pto), Some(now + pto));
    lull.expects(1299, true);
    assert_eq!(lull.deadline(pto), None);
}
