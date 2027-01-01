//! Per-path routing for a single authenticated session. Wire v2 §4.1 and §5.3.
mod alarm;
mod burst;
pub(super) use burst::Burst;
mod idle;
mod keep;
mod limits;
#[cfg(test)]
mod rejoin;
#[cfg(target_os = "linux")]
mod segments;
pub use keep::KeepOpen;
mod select;
mod watch;
use super::*;
use crate::{auth::PATHS, path::Path};
use std::time::{Duration, Instant};

const MAX_REUSABLE_WIRE: usize = 2048;

// A Linux burst can hold several prepared packets at once. Keep the
// overflow on the worker, independent of the number of idle peers.
// Fifteen spare allocations plus the session buffer cover 16 replies.
#[cfg(target_os = "linux")]
const SPARES: usize = 15;
#[cfg(target_os = "linux")]
thread_local! {
    static SENT_BUFFERS: std::cell::RefCell<Vec<Vec<u8>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[derive(Default)]
pub(super) struct Route {
    pub(super) open: bool,
    pub(super) active: bool,
    pub(super) stale: bool,
    high_at: Option<Instant>,
    pub(super) data_at: Option<Instant>,
    socket: Option<UdpSocket>,
    peer: Option<SocketAddr>,
    pub(super) path: Path,
    pub(super) reach: calibration::Reach,
    #[cfg(target_os = "linux")]
    segments: segments::State,
    pub(super) stats: Stats,
    alarm: alarm::Feedback,
    watch: watch::Watch,
    trust: Option<f64>,
}

impl Route {
    fn report(&mut self, value: &[u8], now: Instant, epoch: Instant) -> crate::path::Signal {
        #[cfg(target_os = "linux")]
        self.segments.report(value);
        let last = self.path.last_answer;
        let returned = self.silent(now);
        self.path.ceiling = self.reach.measured().map(usize::from);
        let signal = self.path.report_after(value, now, epoch, returned);
        if self.path.last_answer != last {
            self.alarm = alarm::Feedback::default();
            self.watch.answered();
        }
        signal
    }
}

pub(super) struct Routes {
    pub(super) entries: Vec<Route>,
    turn: usize,
    responder: bool,
    compact: bool,
    held: usize,
    steady: usize,
    epoch: Instant,
    pub(super) handshake: Duration,
    evaluated: Option<Instant>,
    carry: usize,
    configured: bool,
    requested: Option<usize>,
    pub(super) declaration: declaration::Declaration,
    peer_limit: Option<(u16, usize)>,
    load: f64,
    load_rate: f64,
    rate: f64,
    traffic: u64,
    busy: Option<Instant>,
    began: Option<Instant>,
    crossed: u64,
    wire_buffer: Vec<u8>,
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
            responder: false,
            compact: true,
            held: 0,
            steady: 0,
            epoch: Instant::now(),
            handshake: Duration::ZERO,
            evaluated: None,
            carry: 0,
            configured: false,
            requested: None,
            declaration: declaration::Declaration::default(),
            peer_limit: None,
            load: 0.,
            load_rate: 0.,
            rate: 0.,
            traffic: 0,
            busy: None,
            began: None,
            crossed: 0,
            wire_buffer: Vec::new(),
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
            // On a single server port only CarryFew changes the sending
            // cap. Other versions still advance the acknowledgement.
            let count = if mode & limits::FEW != 0 {
                usize::from(mode & 0x3f).min(PATHS)
            } else {
                self.peer_limit.map_or(0, |v| v.1)
            };
            // Keep the last selection time. A policy update is visible
            // immediately but the active set changes on its normal tick.
            self.peer_limit = Some((v, count));
        }
        seen.insert(field.tag, self.peer_limit.unwrap().0);
    }
    fn limit(&self) -> usize {
        match (self.carry, self.peer_limit.map_or(0, |v| v.1)) {
            (n, 0) | (0, n) => n,
            (n, m) => n.min(m),
        }
    }
    pub(super) fn steady(&self) -> usize {
        self.steady
    }
    fn busy_at(&self, now: Instant) -> bool {
        self.busy
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(2))
    }
    fn begin_comparison(&mut self, id: usize) {
        for (other, route) in self.entries.iter_mut().enumerate() {
            if other != id && route.open {
                route.path.rates.mark(id);
            }
        }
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
        self.begin_comparison(self.entries.len());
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
            let r = &self.entries[id];
            if r.stats.packets == 0 || counter > r.stats.highest {
                if r.peer.is_some_and(|old| old != addr) {
                    self.begin_comparison(id);
                    let r = &mut self.entries[id];
                    let stats = std::mem::take(&mut r.stats);
                    self.evaluated = None;
                    *r = Route {
                        stats,
                        ..Default::default()
                    };
                }
                let r = &mut self.entries[id];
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
    pub(super) fn pick(&mut self, now: Instant) -> usize {
        if self.entries.len() == 1 {
            return 0;
        }
        self.activity(now, false);
        self.evaluate(now);
        for _ in 0..self.entries.len() {
            let id = self.turn;
            self.turn = (id + 1) % self.entries.len();
            let r = &self.entries[id];
            if r.open && r.active && !r.stale && !r.silent(now) {
                return id;
            }
        }
        if self.entries.iter().any(|r| r.stale) && self.entries[self.held].open {
            return self.held;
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
    /// After a rest, another path has heard more recently from the peer.
    /// A packet arriving on this path clears the flag.
    pub stale: bool,
    pub srtt: Duration,
    pub rtt_variance: Duration,
    pub loss: f64,
    /// Recent loss inferred from authenticated incoming packet counters.
    pub incoming_loss: f64,
    /// Effective inbound sample size after time decay.
    pub incoming_samples: f64,
    /// Consecutive explicit questions since a delivery report.
    pub unanswered: u32,
    /// Total explicit questions sent on this route.
    pub questions: u64,
    /// Loss and effective packet count outside capacity probes.
    pub own_loss: f64,
    pub own_samples: f64,
    /// Delivery model in bytes per second. Zero before the first rate sample.
    pub bandwidth: f64,
    /// Delivery rate after a burst, in bytes per second.
    pub sustained_bandwidth: f64,
    pub congestion_window: u64,
    /// No phase until congestion control is enabled on this path.
    pub phase: Option<CongestionPhase>,
    /// Loss estimate below capacity. None until the first measurement
    /// or an accepted estimate from the previous session.
    pub line_loss: Option<f64>,
    /// Start of the most recently evaluated full probe that found no
    /// extra capacity. Compared against the start of a bulk write.
    pub sought: Option<Instant>,
    /// Delivery rate ceiling inferred by comparing low and high rates.
    pub bandwidth_ceiling: Option<f64>,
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
    /// Loss share and effective sample count on `path` in the comparison
    /// interval for `other`. A new local socket or a peer address change
    /// begins that interval again. It excludes capacity probe traffic.
    pub fn path_loss_since(&self, path: u8, other: u8) -> Option<(f64, f64)> {
        let routes = &self.routes.entries;
        if path == other || !routes.get(other as usize)?.open {
            return None;
        }
        let r = routes.get(path as usize)?;
        r.open.then(|| r.path.rates.since(other as usize))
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
                stale: r.stale,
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
                incoming_loss: r.watch.inbound.loss(),
                incoming_samples: r.watch.inbound.samples(),
                unanswered: r.watch.questions,
                questions: r.watch.total,
                own_loss: r.path.rates.selection().0,
                own_samples: r.path.rates.selection().1,
                sustained_bandwidth: r.path.pacer.as_ref().map_or(0., |p| p.sustained()),
                bandwidth: r.path.pacer.as_ref().map_or(0., |p| p.bandwidth()),
                mss,
                phase: r.path.pacer.as_ref().map(|p| p.phase()),
                sought: r.path.pacer.as_ref().and_then(|p| p.sought()),
                bandwidth_ceiling: r.path.pacer.as_ref().and_then(|p| p.knee()),
                line_loss: r.path.pacer.as_ref().and_then(|p| p.random_loss()),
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
        self.routes.configured = true;
        self.routes.carry = count;
        self.routes.evaluate(Instant::now());
        self.refresh_mss();
        Ok(())
    }
    /// Attach a connected UDP socket. Drive the session's next deadline
    /// immediately so the peer can learn this path before application data.
    pub fn add_path(&mut self, socket: &UdpSocket) -> R<()> {
        self.routes.add(socket)?;
        self.refresh_mss();
        self.reports.arm(true, false, Instant::now());
        Ok(())
    }
    pub(super) fn probe_paths(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        let now = Instant::now();
        let rest = self.routes.resting(now);
        for id in 0..self.routes.entries.len() {
            if let Some((at, ask)) = self.routes.probe_at(id, now, rest)
                && now >= at
            {
                let frame = watch::probe(ask);
                self.send_on(id, sock, peer, frame)?;
                if !ask {
                    self.routes.entries[id].watch.sampled(self.routes.crossed);
                }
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
        let pkt = self.seal_for_send(id, frame, carries)?;
        self.send_one(id, sock, peer, pkt)
    }

    pub(super) fn start_packet(&mut self, size: usize) -> R<Vec<u8>> {
        let buffer = std::mem::take(&mut self.routes.wire_buffer);
        #[cfg(target_os = "linux")]
        let buffer =
            if buffer.capacity() == 0 && size <= MAX_REUSABLE_WIRE - self.tx.header_len() - 16 {
                SENT_BUFFERS
                    .try_with(|pool| pool.borrow_mut().pop())
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            } else {
                buffer
            };
        self.tx
            .start_packet(buffer, size)
            .map_err(|_| "packet bounds".into())
    }

    fn mark_for_send(&mut self, id: usize, frame: &mut [u8]) -> calibration::SentFrame {
        if !self.reports.confirmed() || frame[0] & 0x40 != 0 {
            self.routes.entries[id].path.mark(frame);
        }
        calibration::SentFrame::new(frame)
    }

    fn seal_for_send(&mut self, id: usize, mut frame: Vec<u8>, carries: bool) -> R<Sealed> {
        if self.chain.is_some() {
            return Err("upgrade pending".into());
        }
        if matches!(frame[0], 8 | 22 | 24) {
            self.shape_repair(&mut frame);
        }
        if carries || matches!(frame[0] & 63, 3 | 15 | 19) {
            self.ask_on_data(&mut frame, Instant::now());
        }
        if matches!(frame[0] & 63, 1..=3 | 7 | 8 | 20..=24) {
            self.ride_reports(id, &mut frame);
        }
        let sent = self.mark_for_send(id, &mut frame);
        let (wire, ctr) = self
            .tx
            .seal_into(id, &frame, std::mem::take(&mut self.routes.wire_buffer))
            .map_err(|_| "seal")?;
        Ok(Sealed {
            wire,
            ctr,
            frame: sent,
            carries,
        })
    }

    fn send_one(&mut self, id: usize, sock: &UdpSocket, peer: SocketAddr, pkt: Sealed) -> R<()> {
        let r = &mut self.routes.entries[id];
        let sent_at = Instant::now();
        let send = if let Some(wire_path) = &r.socket {
            wire_path.send(&pkt.wire)
        } else {
            send_wire(sock, r.peer.unwrap_or(peer), &pkt.wire)
        };
        if let Err(e) = send {
            if e.raw_os_error() == Some(rustix::io::Errno::MSGSIZE.raw_os_error()) {
                if pkt.frame.flags & 63 != 5 {
                    r.reach.too_big(pkt.wire.len() as u16);
                }
                return Ok(());
            }
            return Err(e.into());
        }
        self.record_write(id, pkt, sent_at);
        Ok(())
    }

    fn record_write(&mut self, id: usize, pkt: Sealed, now: Instant) {
        let single = self.routes.entries.len() == 1;
        let r = &mut self.routes.entries[id];
        let Sealed {
            wire,
            ctr,
            frame,
            carries,
        } = pkt;
        let size = wire.len() as u16;
        self.routes.traffic = self.routes.traffic.saturating_add(size as u64);
        self.outgoing.wire = self.outgoing.wire.saturating_add(size as u64);
        // Silence alone can start a size sweep only on the sole path.
        // Multipath requires length evidence or an explicit socket error.
        if self.caps & calibration::PROBED != 0 && (single || frame.flags & 63 == 5) {
            r.reach.note(ctr, size, &frame);
        }
        if matches!(frame.flags & 63, 1..=3 | 7 | 8 | 15 | 19..=24) {
            r.watch.last_send = Some(now);
            r.alarm
                .sent(now, r.path.last_answer, self.reports.period(), size);
        }
        if let Some(along) = &mut self.along {
            along.sent(id, ctr);
        }
        self.brief.sent(id, ctr);
        if let Some(p) = &mut r.path.pacer {
            p.start_at(self.routes.epoch);
        }
        r.path.record_at(ctr, &wire, carries, now);
        // Retain one ordinary MTU-sized buffer. Large probes and bursts
        // must not multiply the idle memory cost per peer.
        if wire.capacity() <= MAX_REUSABLE_WIRE {
            if wire.capacity() > self.routes.wire_buffer.capacity() {
                self.routes.wire_buffer = wire;
            } else {
                #[cfg(target_os = "linux")]
                let _ = SENT_BUFFERS.try_with(|pool| {
                    let mut pool = pool.borrow_mut();
                    if pool.len() < SPARES {
                        let mut spare = wire;
                        spare.clear();
                        pool.push(spare);
                    }
                });
            }
        }
        if frame.flags & 0x40 != 0 {
            self.routes.asked(id, now);
        }
        if carries {
            self.routes.activity(now, true);
        }
    }
}

struct Sealed {
    wire: Vec<u8>,
    ctr: u64,
    frame: calibration::SentFrame,
    carries: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reuse_one_sent_packet_but_release_large_allocations() {
        let (mut session, _) = migration::streams_pair();
        let now = Instant::now();
        let normal = session.seal_for_send(0, vec![0; 1200], false).unwrap();
        let ptr = normal.wire.as_ptr();
        let capacity = normal.wire.capacity();
        session.record_write(0, normal, now);
        let small = session.seal_for_send(0, vec![0; 64], false).unwrap();
        assert_eq!(small.wire.as_ptr(), ptr);
        assert_eq!(session.routes.wire_buffer.capacity(), 0);
        let other = session.seal_for_send(0, vec![0; 32], false).unwrap();
        assert_ne!(other.wire.as_ptr(), ptr);
        session.record_write(0, small, now);
        session.record_write(0, other, now);
        assert_eq!(session.routes.wire_buffer.capacity(), capacity);
        let large = session.seal_for_send(0, vec![0; 4096], false).unwrap();
        session.record_write(0, large, now);
        assert_eq!(session.routes.wire_buffer.capacity(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn spare_storage_is_bounded_and_reinitialised_between_peers() {
        SENT_BUFFERS.with(|pool| pool.borrow_mut().clear());
        let (mut a, mut b) = migration::streams_pair();
        let now = Instant::now();
        let frames: Vec<_> = (0..SPARES + 3)
            .map(|_| a.seal_for_send(0, vec![0; 1200], false).unwrap())
            .collect();
        for frame in frames {
            a.record_write(0, frame, now);
        }
        let old = SENT_BUFFERS.with(|pool| {
            let pool = pool.borrow();
            assert_eq!(pool.len(), SPARES);
            assert!(
                pool.iter()
                    .all(|buf| buf.is_empty() && buf.capacity() <= MAX_REUSABLE_WIRE)
            );
            pool.last().unwrap().as_ptr()
        });
        let large = b.start_packet(4096).unwrap();
        assert_ne!(large.as_ptr(), old);
        let next = b.start_packet(128).unwrap();
        assert_eq!(next.as_ptr(), old);
        assert_eq!(next, vec![0; b.tx.header_len()]);
        SENT_BUFFERS.with(|pool| assert_eq!(pool.borrow().len(), SPARES - 1));
    }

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
        routes.entries[0]
            .watch
            .simulate(t, 3, 2, Duration::from_millis(300));
        let later = t + Duration::from_millis(301);
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].watch.answered();
        routes.entries[0].path.rates.set(300, 30);
        assert_eq!(routes.pick(later), 1);
        routes.entries[0].path.rates.set(300, 0);
        assert_eq!(routes.pick(later + Duration::from_secs(1)), 0);
    }
    #[test]
    fn opening_keep_teaches_an_idle_peer_the_new_socket_only_once() {
        let (mut client, mut server) = super::super::migration::streams_pair();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let dest = receiver.local_addr().unwrap();
        let main = UdpSocket::bind("127.0.0.1:0").unwrap();
        let extra = UdpSocket::bind("127.0.0.1:0").unwrap();
        extra.connect(dest).unwrap();
        client.add_path(&extra).unwrap();
        let now = Instant::now();
        assert!(client.next_send().is_some_and(|at| at <= now));
        assert_eq!(
            client.routes.probe_at(1, now, true),
            Some((client.routes.epoch, true))
        );
        client.flush(&main, dest).unwrap();
        let mut buf = [0; 2048];
        loop {
            let (n, addr) = receiver.recv_from(&mut buf).unwrap();
            server.receive_from(&buf[..n], addr).unwrap();
            if addr == extra.local_addr().unwrap() {
                break;
            }
        }
        assert_eq!(client.routes.entries[1].watch.total, 1);
        assert_eq!(
            server.routes.entries[1].peer,
            Some(extra.local_addr().unwrap())
        );
        assert!(server.routes.entries[1].stats.requested);
        assert!(server.routes.entries[1].stats.wait.is_none());
        assert_eq!(server.routes.probe_at(1, now, true), None);
        server
            .answer(&receiver, main.local_addr().unwrap())
            .unwrap();
        extra
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let n = extra.recv(&mut buf).unwrap();
        client.receive(&buf[..n]).unwrap();
        assert_eq!(client.routes.entries[1].watch.questions, 0);
        let now = Instant::now();
        // Another alarm may be armed for a future reporting period.
        assert!(
            client
                .routes
                .probe_at(1, now, true)
                .is_none_or(|(at, _)| at > now)
        );
    }
    #[test]
    fn confidence_and_response_deadline() {
        let t = Instant::now();
        let mut routes = Routes::default();
        let r = &mut routes.entries[0];
        r.path.rates.set(200, 0);
        r.watch.inbound.add(0, t);
        for i in 1..=200 {
            r.watch.inbound.add(i, t);
        }
        r.path.srtt = Duration::from_millis(40);
        r.path.variance = Duration::from_millis(10);
        assert_eq!(routes.need(0, t), 3);
        for _ in 0..3 {
            routes.asked(0, t);
        }
        let r = &mut routes.entries[0];
        assert!(!r.silent(t + Duration::from_millis(79)));
        assert!(r.silent(t + Duration::from_millis(80)));
        r.path.rates.set(200, 50);
        r.watch.answered();
        assert!(routes.need(0, t) > 3);
    }
    #[test]
    fn local_open_and_authenticated_move_start_distinct_comparisons() {
        let mut routes = Routes::default();
        let one = "127.0.0.1:4001".parse().unwrap();
        let two = "127.0.0.1:4002".parse().unwrap();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(one).unwrap();
        routes.entries[0].path.rates.set(500, 128);
        let all = routes.entries[0].path.rates.selection();
        routes.add(&sock).unwrap();
        assert_eq!(routes.entries[0].path.rates.since(1), (0., 0.));
        assert_eq!(routes.entries[0].path.rates.since(2), all);
        routes.learn(2, Some(one), 5).unwrap();
        routes.entries[2].stats.packets = 1;
        routes.entries[2].stats.highest = 5;
        routes.learn(2, Some(two), 4).unwrap();
        assert_eq!(routes.entries[0].path.rates.since(2), all);
        routes.learn(2, Some(two), 6).unwrap();
        assert_eq!(routes.entries[0].path.rates.since(2), (0., 0.));
        assert_eq!(routes.entries[0].path.rates.selection(), all);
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
        (3, 4, 1, 3),
        (4, 0x40, 3, 4),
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
