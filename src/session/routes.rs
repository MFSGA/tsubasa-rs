//! Per-path routing for a single authenticated session. Wire v2 §4.1 and §5.3.
mod alarm;
mod select;
use super::*;
use crate::{auth::PATHS, path::Path};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Route {
    pub(super) open: bool,
    pub(super) active: bool,
    socket: Option<UdpSocket>,
    peer: Option<SocketAddr>,
    pub(super) path: Path,
    pub(super) reach: calibration::Reach,
    pub(super) stats: Stats,
    alarm: alarm::Feedback,
    last_question: Option<Instant>,
    waiting: Option<Instant>,
    questions: u32,
    need: u32,
    trust: Option<(u64, f64)>,
    retries: u32,
}

impl Route {
    pub(super) fn silent(&self, now: Instant) -> bool {
        let wait = if self.path.srtt.is_zero() {
            Duration::from_millis(300)
        } else {
            alarm::answer_time(&self.path)
        };
        self.questions >= self.need.max(2)
            && self.waiting.is_some_and(|t| now.duration_since(t) >= wait)
    }
    fn counts(&self) -> [(f64, f64); 2] {
        let span = if self.stats.packets == 0 {
            0
        } else {
            (self.stats.highest & ((1u64 << 56) - 1)) + 1
        };
        [
            (
                self.path.rates.loss() * self.path.rates.samples(),
                self.path.rates.samples(),
            ),
            (span.saturating_sub(self.stats.packets) as f64, span as f64),
        ]
    }
    fn probe_at(&self, now: Instant, busy: bool, capped: bool, multi: bool) -> Option<Instant> {
        if !self.open {
            return None;
        }
        if let Some(at) = self.alarm.deadline(&self.path) {
            if self.silent(now) {
                return self.last_question.map(|sent| {
                    sent + Duration::from_secs(if busy { 1 } else { 1 << self.retries.min(5) })
                });
            }
            if let (Some(_), Some(sent)) = (self.waiting, self.last_question) {
                return Some(sent + alarm::answer_time(&self.path));
            }
            return Some(at);
        }
        if !multi {
            return None;
        }
        let interval = if self.silent(now) {
            Duration::from_secs(1 << self.retries.min(5))
        } else if self.path.last_answer.is_none() && self.questions < 3
            || busy && self.path.measured_packets < if capped { 800 } else { 60 }
        {
            Duration::from_millis(10)
        } else if self.waiting.is_some() || busy {
            Duration::from_millis(if self.active { 250 } else { 100 })
        } else {
            Duration::from_secs(5)
        };
        Some(self.last_question.map_or(now, |at| at + interval))
    }
    fn report(&mut self, value: &[u8], now: Instant, epoch: Instant) -> crate::path::Signal {
        let last = self.path.last_answer;
        let prior_loss = self.path.rates;
        let prior_stream = self.path.stream_loss;
        let returning = self.silent(now);
        self.path.ceiling = self.reach.measured().map(usize::from);
        let signal = self.path.report(value, now, epoch);
        if self.path.last_answer != last {
            // Start a fresh interval on recovery. The missing counters span
            // an outage, not the loss rate of the path now answering again.
            if returning {
                self.path.rates = prior_loss;
                self.path.stream_loss = prior_stream;
            }
            self.alarm = alarm::Feedback::default();
            self.retries = 0;
            self.waiting = None;
            self.questions = 0;
        }
        signal
    }
}

pub(super) struct Routes {
    pub(super) entries: Vec<Route>,
    turn: usize,
    steady: usize,
    epoch: Instant,
    pub(super) handshake: Duration,
    evaluated: Option<Instant>,
    carry: usize,
    peer_limit: Option<(u16, usize)>,
    load: f64,
    load_rate: f64,
    rate: f64,
    traffic: u64,
    busy: Option<Instant>,
}
impl Default for Routes {
    fn default() -> Self {
        Self {
            entries: vec![Route {
                open: true,
                active: true,
                ..Default::default()
            }],
            turn: 0,
            steady: 0,
            epoch: Instant::now(),
            handshake: Duration::ZERO,
            evaluated: None,
            carry: 0,
            peer_limit: None,
            load: 0.,
            load_rate: 0.,
            rate: 0.,
            traffic: 0,
            busy: None,
        }
    }
}
impl Routes {
    pub(super) fn seed(&mut self, trip: Duration) {
        self.handshake = trip.min(Duration::from_secs(60));
        for route in &mut self.entries {
            route.path.seed(self.handshake)
        }
    }
    // The client repeats CARRY behind data until it is acknowledged.
    // A single-port server uses its limit only with the Few bit set.
    pub(super) fn carry_field(
        &mut self,
        field: &crate::Field<'_>,
        seen: &mut std::collections::BTreeMap<u8, u16>,
    ) {
        if field.tag != 0x12 || field.value.len() != 3 {
            return;
        }
        let v = u16::from_be_bytes([field.value[0], field.value[1]]);
        if self
            .peer_limit
            .is_none_or(|(old, _)| v.wrapping_sub(old) as i16 > 0)
        {
            let mode = field.value[2];
            let count = if mode & 0x40 != 0 {
                usize::from(mode & 0x3f).min(PATHS)
            } else {
                0
            };
            self.peer_limit = Some((v, count));
            self.evaluated = None;
        }
        seen.insert(field.tag, self.peer_limit.unwrap().0);
    }
    fn limit(&self) -> usize {
        match (self.carry, self.peer_limit.map_or(0, |v| v.1)) {
            (n, 0) | (0, n) => n,
            (n, m) => n.min(m),
        }
    }
    pub(super) fn stream_paths(&mut self, now: Instant, busy: bool) -> (Vec<usize>, usize) {
        if busy {
            self.busy = Some(now);
        }
        self.evaluate(now);
        let mut ids: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, r)| r.open && r.path.direction.limits().is_some() && !r.silent(now))
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            let fallback = self
                .entries
                .iter()
                .position(|r| r.open && !r.silent(now))
                .unwrap_or(self.steady);
            ids.push(fallback);
        }
        (ids, self.limit())
    }
    pub(super) fn steady(&self) -> usize {
        self.steady
    }
    fn busy_at(&self, now: Instant) -> bool {
        self.busy
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(2))
    }
    pub(super) fn next_probe(&self, now: Instant) -> Option<Instant> {
        let busy = self.busy_at(now);
        self.entries
            .iter()
            .filter_map(|r| r.probe_at(now, busy, self.limit() > 0, self.entries.len() > 1))
            .min()
    }
    pub(super) fn add(&mut self, socket: &UdpSocket) -> R<()> {
        socket.peer_addr()?;
        if self.entries.len() >= PATHS {
            return Err("invalid path".into());
        }
        let mut route = Route {
            open: true,
            socket: Some(socket.try_clone()?),
            ..Default::default()
        };
        if self.entries[0].path.pacer.is_some() {
            route.path.pacer = Some(Default::default());
        }
        route.path.seed(self.handshake);
        self.entries.push(route);
        Ok(())
    }
    // Only called after authentication and replay checks. Older packets on a
    // previous port may deliver data but must not move the return address.
    pub(super) fn learn(&mut self, id: usize, addr: Option<SocketAddr>, counter: u64) -> R<bool> {
        let mut changed = false;
        if id >= PATHS {
            return Err("path number".into());
        }
        if let Some(addr) = addr {
            let cc = self.entries[0].path.pacer.is_some();
            if id >= self.entries.len() {
                self.entries.resize_with(id + 1, Route::default);
            }
            let r = &mut self.entries[id];
            if r.stats.packets == 0 || counter > r.stats.highest {
                if r.peer.is_some_and(|old| old != addr) {
                    let stats = std::mem::take(&mut r.stats);
                    self.evaluated = None;
                    *r = Route {
                        stats,
                        ..Default::default()
                    };
                }
                if cc {
                    r.path.pacer.get_or_insert_with(Default::default);
                }
                if r.peer.is_none() {
                    changed = true;
                    r.path.seed(self.handshake);
                }
                r.peer = Some(addr);
                r.open = true;
            }
        }
        if !self.entries.get(id).is_some_and(|r| r.open) {
            return Err("unopened path".into());
        }
        Ok(changed)
    }
    pub(super) fn active_mask(&self) -> u16 {
        self.entries.iter().enumerate().fold(0, |mask, (id, r)| {
            mask | (u16::from(r.open && r.active) << id)
        })
    }
    pub(super) fn report(&mut self, id: usize, v: &[u8], now: Instant) -> crate::path::Signal {
        self.entries[id].report(v, now, self.epoch)
    }
    fn thresholds(&mut self) {
        // Add two observations at the other paths' loss rate before
        // estimating how many unanswered questions are evidence of a cut.
        let mut total = [(0., 0.); 2];
        for r in self.entries.iter().filter(|r| r.open) {
            for (sum, (lost, n)) in total.iter_mut().zip(r.counts()) {
                sum.0 += lost;
                sum.1 += n;
            }
        }
        for r in &mut self.entries {
            let mut answer = 1.;
            for ((all, count), (lost, n)) in total.into_iter().zip(r.counts()) {
                let prior = (all - lost + 1.) / (count - n + 2.);
                let loss = ((lost + 2. * prior) / (n + 2.)).max(1. / (count + 2.));
                answer *= 1. - loss;
            }
            if r.questions == 0 {
                r.need = (1e-6f64.ln() / (1. - answer).min(0.75).ln()).ceil() as u32;
            }
        }
    }
    pub(super) fn pick(&mut self, now: Instant) -> usize {
        if self.entries.len() == 1 {
            return 0;
        }
        self.busy = Some(now);
        self.evaluate(now);
        for _ in 0..self.entries.len() {
            let id = self.turn;
            self.turn = (id + 1) % self.entries.len();
            let r = &self.entries[id];
            if r.open && r.active && !r.silent(now) {
                return id;
            }
        }
        self.entries
            .iter()
            .position(|r| r.open && !r.silent(now))
            .unwrap_or(self.steady)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PathMetrics {
    pub id: u8,
    pub active: bool,
    pub steady: bool,
    pub silent: bool,
    pub srtt: Duration,
    pub rtt_variance: Duration,
    pub loss: f64,
    /// Loss and effective packet count outside capacity probes.
    pub own_loss: f64,
    pub own_samples: f64,
    /// Delivery model in bytes per second. Zero before the first rate sample.
    pub bandwidth: f64,
    pub congestion_window: u64,
    /// Application supply is currently limiting delivery measurements.
    pub application_limited: bool,
    /// Estimated scheduling delay to keep in reserve while pacing Streams.
    pub pacing_margin: Duration,
    /// Packet size used for congestion thresholds before temporary padding
    /// exclusions and FEC reservations. Shared across the active path set.
    pub mss: u16,
    pub resume: ResumeStatus,
    /// Provisional path ceiling in UDP payload bytes, before the profile limit.
    pub max_wire: Option<u16>,
    /// Longest confirmed length and first length inferred to disappear.
    /// Zero indicates that the corresponding evidence is absent.
    pub passed: usize,
    pub drops: usize,
    pub received_packets: u64,
    pub received_bytes: u64,
}
impl Session {
    /// Initial pacing hint, distinct from the measured delivery RTT.
    /// Responders need to hear the first authenticated packet.
    pub fn handshake_rtt(&self) -> Option<Duration> {
        (!self.routes.handshake.is_zero()).then_some(self.routes.handshake)
    }
    /// Snapshot for the embedding application's own diagnostics.
    pub fn paths(&self) -> impl Iterator<Item = PathMetrics> + '_ {
        let now = Instant::now();
        let mss = self.outbound_max();
        self.routes
            .entries
            .iter()
            .enumerate()
            .filter(|(_, r)| r.open)
            .map(move |(id, r)| PathMetrics {
                id: id as u8,
                active: r.active,
                steady: id == self.routes.steady,
                silent: r.silent(now),
                application_limited: r
                    .path
                    .pacer
                    .as_ref()
                    .is_some_and(|p| p.application_limited()),
                pacing_margin: r
                    .path
                    .pacer
                    .as_ref()
                    .map_or(Duration::ZERO, |p| p.pacing_margin()),
                srtt: r.path.srtt,
                rtt_variance: r.path.variance,
                loss: r.path.rates.loss(),
                own_loss: r.path.rates.selection().0,
                own_samples: r.path.rates.selection().1,
                bandwidth: r.path.pacer.as_ref().map_or(0., |p| p.bandwidth()),
                mss,
                congestion_window: r.path.pacer.as_ref().map_or(0, |p| p.window()),
                resume: r
                    .path
                    .pacer
                    .as_ref()
                    .map(|p| p.status())
                    .unwrap_or_default(),
                max_wire: r.reach.measured(),
                passed: r.path.lengths.passed,
                drops: r.path.lengths.drops,
                received_packets: r.stats.packets,
                received_bytes: r.stats.bytes,
            })
    }
    /// Limit the number of simultaneous data paths. Zero allows all open
    /// paths. Spare paths remain available for measurement and failover.
    pub fn limit_paths(&mut self, count: usize) -> R<()> {
        if count > PATHS {
            return Err("too many active paths".into());
        }
        self.routes.carry = count;
        self.routes.evaluated = None;
        self.routes.evaluate(Instant::now());
        self.refresh_mss();
        Ok(())
    }
    pub fn add_path(&mut self, socket: &UdpSocket) -> R<()> {
        self.routes.add(socket)?;
        self.refresh_mss();
        self.reports.arm(true, false, Instant::now());
        Ok(())
    }
    pub(super) fn probe_paths(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        if self.routes.entries.len() > 1 || self.routes.entries[0].alarm.pending() {
            self.routes.thresholds();
        }
        let now = Instant::now();
        let busy = self.routes.busy_at(now);
        for id in 0..self.routes.entries.len() {
            if self.routes.entries[id]
                .probe_at(
                    now,
                    busy,
                    self.routes.limit() > 0,
                    self.routes.entries.len() > 1,
                )
                .is_some_and(|at| now >= at)
            {
                self.send_on(id, sock, peer, vec![0x43])?;
            }
        }
        Ok(())
    }
    pub(super) fn send_on(
        &mut self,
        id: usize,
        sock: &UdpSocket,
        peer: SocketAddr,
        frame: Vec<u8>,
    ) -> R<()> {
        let carries = matches!(frame[0] & 63, 1 | 2 | 7 | 8 | 20..=24);
        self.write_on(id, sock, peer, frame, carries)
    }
    pub(super) fn write_on(
        &mut self,
        id: usize,
        sock: &UdpSocket,
        peer: SocketAddr,
        mut frame: Vec<u8>,
        carries: bool,
    ) -> R<()> {
        if self.chain.is_some() {
            return Err("upgrade pending".into());
        }
        if matches!(frame[0], 8 | 22 | 24) {
            self.shape_repair(&mut frame);
        }
        if carries {
            self.ask_on_data(id, &mut frame, Instant::now());
        }
        let r = &mut self.routes.entries[id];
        if !self.reports.confirmed() || frame[0] & 0x40 != 0 {
            r.path.mark(&mut frame);
        }
        let (wire, ctr) = self.tx.seal_counted(id, &frame).map_err(|_| "seal")?;
        let size = wire.len() as u16;
        let send = if let Some(wire_path) = &r.socket {
            wire_path.send(&wire)
        } else {
            sock.send_to(&wire, r.peer.unwrap_or(peer))
        };
        if let Err(e) = send {
            if e.raw_os_error() == Some(rustix::io::Errno::MSGSIZE.raw_os_error()) {
                if frame[0] & 63 != 5 {
                    r.reach.too_big(size);
                }
                return Ok(());
            }
            return Err(e.into());
        }
        self.routes.traffic = self.routes.traffic.saturating_add(size as u64);
        self.outgoing.wire = self.outgoing.wire.saturating_add(size as u64);
        if self.caps & calibration::PROBED != 0 {
            r.reach.note(ctr, size, &frame);
        }
        let now = Instant::now();
        if matches!(frame[0] & 63, 1..=3 | 7 | 8 | 15 | 19..=24) {
            r.alarm
                .sent(now, r.path.last_answer, self.reports.period(), size);
        }
        if frame[0] & 0x40 != 0 {
            if frame[0] & 63 == 3 && r.silent(now) {
                r.retries = r.retries.saturating_add(1);
            }
            r.waiting.get_or_insert(now);
            r.questions = r.questions.saturating_add(1);
            r.last_question = Some(now);
        }
        if let Some(along) = &mut self.along {
            along.sent(id, ctr);
        }
        self.brief.sent(id, ctr);
        if let Some(p) = &mut r.path.pacer {
            p.start_at(self.routes.epoch);
        }
        r.path.record(ctr, &wire, carries);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn avoid_silent_and_lossy_paths() {
        let mut routes = Routes::default();
        let t = Instant::now();
        routes.entries.push(Route {
            open: true,
            ..Default::default()
        });
        for r in &mut routes.entries {
            r.path.last_answer = Some(t);
            r.path.direction.sample(t, None, Duration::ZERO, 0);
            r.path.rates.set(300, 0);
        }
        assert_eq!(routes.pick(t), 0);
        assert_eq!(routes.pick(t), 1);
        routes.entries[0].questions = 3;
        routes.entries[0].waiting = Some(t);
        let later = t + Duration::from_millis(301);
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].waiting = None;
        routes.entries[0].path.rates.set(300, 30);
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].path.rates.set(300, 0);
        assert_eq!(routes.pick(later + Duration::from_secs(1)), 0);
    }
    #[test]
    fn confidence_and_response_deadline() {
        let t = Instant::now();
        let mut routes = Routes::default();
        let r = &mut routes.entries[0];
        r.path.rates.set(200, 0);
        r.stats.packets = 201;
        r.stats.highest = 200;
        r.path.srtt = Duration::from_millis(40);
        r.path.variance = Duration::from_millis(10);
        routes.thresholds();
        let r = &mut routes.entries[0];
        assert_eq!(r.need, 3);
        r.questions = 3;
        r.waiting = Some(t);
        assert!(!r.silent(t + Duration::from_millis(79)));
        assert!(r.silent(t + Duration::from_millis(80)));
        r.path.rates.set(200, 50);
        r.questions = 0;
        routes.thresholds();
        assert!(routes.entries[0].need > 3);
    }
    #[test]
    fn newer_counter_required_to_move_path() {
        let a = "127.0.0.1:4001".parse().unwrap();
        let b = "127.0.0.1:4002".parse().unwrap();
        let mut routes = Routes::default();
        let trip = Duration::from_millis(43);
        routes.seed(trip);
        routes.learn(2, Some(a), 4).unwrap();
        assert_eq!(routes.entries[2].path.srtt, trip);
        routes.entries[2].path.srtt = trip * 2;
        assert!(!routes.entries[1].open);
        routes.entries[2].stats.packets = 1;
        routes.entries[2].stats.highest = 4;
        routes.learn(2, Some(b), 3).unwrap();
        assert_eq!(routes.entries[2].peer, Some(a));
        assert_eq!(routes.entries[2].path.srtt, trip * 2);
        routes.learn(2, Some(b), 5).unwrap();
        assert_eq!(routes.entries[2].peer, Some(b));
        assert_eq!(routes.entries[2].path.srtt, trip);
    }
}

#[test]
fn carry_ack_does_not_relax_local_limit() {
    let mut routes = Routes {
        carry: 3,
        ..Default::default()
    };
    let mut seen = std::collections::BTreeMap::new();
    for (v, flags, effective, ack) in [
        (65535u16, 1, 3, 65535u16),
        (0, 0x42, 2, 0),
        (65535, 0, 2, 0),
        (1, 0x48, 3, 1),
        (2, 0x41, 1, 2),
    ] {
        let [a, b] = v.to_be_bytes();
        routes.carry_field(
            &crate::Field {
                tag: 0x12,
                value: &[a, b, flags],
            },
            &mut seen,
        );
        assert_eq!(routes.limit(), effective);
        assert_eq!(seen[&0x12], ack);
    }
}
