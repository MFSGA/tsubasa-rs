//! Reliable, multiplexed byte streams over an authenticated session.
//!
//! Keep a connection per peer and token across UDP session replacements.
//! Deliver packets from Session::take_stream_packet to receive, drain events,
//! then send poll_transmit output with Session::send_stream_packet. The
//! application decides which targets to accept and owns its sockets.
mod arrival;
mod burst;
pub use burst::BurstEstimate;
pub(crate) mod lane;
mod lull;
pub(crate) mod policy;
mod queue;
mod schedule;
pub use schedule::SendBudget;
mod stripe;
mod watermark;
pub use watermark::Retained;
mod wire;
use crate::session::R;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use stripe::Stripe;
use wire::{Item, numbers, put};
pub(crate) use wire::{carries, idle};

const BUFFER: usize = 8 << 20;
const WINDOW: u64 = 8 << 20;
pub(crate) const CONNECTION: u64 = 32 << 20;
pub(crate) const MAX_STREAMS: usize = 256;
const MAX_PACKETS: usize = 4096;
// Allow a 508-byte ceiling with a 393..=536 exclusion. Even the
// longest OPEN, frequency request and membership marker fit together.
const MIN_PACKET: usize = 320;
pub(crate) const RECEIVE_SPAN: u64 = 1 << 18;

/// The current packet or flow size limit rejects this datagram only.
/// An application can continue with a smaller message on the same flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatagramTooLarge;
impl std::fmt::Display for DatagramTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("datagram exceeds the current packet size limit")
    }
}
impl std::error::Error for DatagramTooLarge {}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Opened { id: u64, target: String },
    Data { id: u64, bytes: Vec<u8> },
    Datagram { id: u64, bytes: Vec<u8> },
    Finished { id: u64 },
    Reset { id: u64, code: u8 },
    Closed,
}
const LAST_PREFIX: &str = "last/";
struct Stream {
    last: bool,
    opened: bool,
    sending: u64,
    lately: u64,
    answered: u64,
    waiting_bytes: usize,
    finished: bool,
    offset: u64,
    end: Option<u64>,
    ended: bool,
    pieces: BTreeMap<u64, Vec<u8>>,
    early: VecDeque<Vec<u8>>,
    limit: u64,
    consumed: u64,
}
impl Stream {
    fn new(opened: bool, limit: u64) -> Self {
        Self {
            opened,
            last: false,
            sending: 0,
            lately: 0,
            answered: 0,
            waiting_bytes: 0,
            finished: false,
            offset: 0,
            end: None,
            ended: false,
            pieces: BTreeMap::new(),
            early: VecDeque::new(),
            limit,
            consumed: 0,
        }
    }
    fn drain(&mut self, id: u64, events: &mut VecDeque<Event>) {
        if !self.opened || self.ended {
            return;
        }
        for bytes in self.early.drain(..) {
            events.push_back(Event::Datagram { id, bytes });
        }
        while let Some(bytes) = self.pieces.remove(&self.offset) {
            self.offset += bytes.len() as u64;
            events.push_back(Event::Data { id, bytes });
        }
        if self.end == Some(self.offset) {
            self.ended = true;
            events.push_back(Event::Finished { id });
        }
    }
}

/// Cumulative sender-side coding counters for the current stream token.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodingStats {
    /// Reports repeated in the absence of fresh packet arrivals.
    pub repeated_reports: u64,
    /// Numbered PINGs sent during a lull with an open stream.
    pub idle_pings: u64,
    /// PINGs used to release a peer's final FEC group after an upload.
    pub watermark_pings: u64,
    pub sources: u64,
    pub groups: u64,
    /// Open groups closed early by a selective report proving a gap.
    pub gap_groups: u64,
    pub largest_group: usize,
    pub repairs: u64,
    /// Extra symbols scheduled when a lane or an old transport disappears.
    pub rerouted_repairs: u64,
    /// Disappearances from the active Streams path set.
    pub departed_paths: u64,
    /// Bulk packets sent when the preferred path was blocked.
    pub helper_sources: u64,
    /// Repair packets sent on an eligible helper while the first path waited.
    pub helper_repairs: u64,
    pub whole_repairs: u64,
    /// Reliable replies protected separately during bulk transfers.
    pub interactive_sources: u64,
    pub interactive_groups: u64,
    pub interactive_repairs: u64,
    pub compact_sources: u64,
    pub compact_repairs: u64,
    /// Closed stripes whose repairs switched to halves after a size change or timeout.
    pub halved: u64,
    /// Queued in-band datagrams that no longer fit the current path.
    pub oversized_datagrams: u64,
    /// Additional transmissions of a numbered packet on a second path.
    pub copies: u64,
    /// Inline datagrams use an independent stripe and a bounded recovery time.
    pub datagram_sources: u64,
    pub datagram_groups: u64,
    pub datagram_repairs: u64,
    pub dropped_datagrams: u64,
    /// Already sent packets still unconfirmed when their stripe expired.
    pub abandoned_datagrams: u64,
}

/// Defer byte framing until the path and packet header are known. A stream
/// queue can also contain OPEN, control traffic and inline datagrams.
enum Pending {
    Frame(Vec<u8>),
    Datagram(Vec<u8>, Instant),
    Bytes {
        offset: u64,
        data: queue::Bytes,
        fin: bool,
    },
}
impl Pending {
    fn tag(&self) -> u8 {
        match self {
            Self::Frame(f) => f[0],
            Self::Datagram(..) => 10,
            Self::Bytes { .. } => 1,
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Frame(f) | Self::Datagram(f, _) => f.len(),
            Self::Bytes { data, fin, .. } => data.len() + usize::from(*fin),
        }
    }
}
struct Sent {
    at: Instant,
    packet: Arc<[u8]>,
    tries: u8,
    fast: bool,
}

/// A transport-independent stream connection. The initiator selects the token.
pub struct Connection {
    peer_last: bool,
    since_last: usize,
    token: u32,
    next_id: u64,
    streams: BTreeMap<u64, Stream>,
    events: VecDeque<Event>,
    buffered: usize,
    consumed: u64,
    credit: u64,
    written: u64,
    initial: u64,
    pending: BTreeMap<u64, VecDeque<Pending>>,
    scheduled: VecDeque<u64>,
    datagram_order: VecDeque<u64>,
    frames: usize,
    queued: usize,
    sent: BTreeMap<u64, Sent>,
    encoder: stripe::Encoder,
    pn: u64,
    next: u64,
    high: u64,
    retained: u64,
    seen: BTreeSet<u64>,
    stripes: BTreeMap<u64, Stripe>,
    feedback: schedule::Feedback,
    arrivals: arrival::Arrivals,
    clock: schedule::Clock,
    lull: lull::Lull,
    marks: watermark::Marks,
    picker: lane::Picker,
    active_bdp: usize,
    requested_every: u64,
    desired_every: u64,
    announce: bool,
    moved: bool,
    announced: u64,
    closed: bool,
    mtu: usize,
    packet_cap: usize,
    rto: Duration,
    request_seq: u64,
    requested_delay: u64,
    desired_delay: u64,
    repaired: u64,
}
impl Connection {
    pub fn new(token: u32, initiator: bool) -> Self {
        Self {
            token,
            peer_last: false,
            since_last: 0,
            next_id: if initiator { 1 } else { 2 },
            streams: BTreeMap::new(),
            events: VecDeque::new(),
            buffered: 0,
            consumed: 0,
            credit: CONNECTION,
            written: 0,
            initial: WINDOW,
            pending: BTreeMap::new(),
            scheduled: VecDeque::new(),
            datagram_order: VecDeque::new(),
            frames: 0,
            queued: 0,
            sent: BTreeMap::new(),
            encoder: Default::default(),
            pn: 0,
            next: 1,
            high: 0,
            retained: 1,
            seen: BTreeSet::new(),
            stripes: BTreeMap::new(),
            feedback: Default::default(),
            arrivals: Default::default(),
            clock: Default::default(),
            lull: lull::Lull::new(initiator),
            marks: watermark::Marks::new(initiator),
            active_bdp: 0,
            picker: Default::default(),
            requested_every: 0,
            desired_every: 8,
            announce: false,
            moved: false,
            announced: 0,
            closed: false,
            mtu: 1100,
            packet_cap: 2048,
            rto: Duration::from_millis(60),
            request_seq: 0,
            requested_delay: 0,
            desired_delay: 0,
            repaired: 0,
        }
    }
    pub fn token(&self) -> u32 {
        self.token
    }
    pub(crate) fn check_move(&self, limit: usize, repair_limit: usize) -> R<()> {
        if self.closed {
            return Err("cannot migrate closed streams".into());
        }
        if self.packet_cap.min(limit) < MIN_PACKET {
            return Err("replacement has no room for a stream packet".into());
        }
        if !self.encoder.repairable(self.packet_cap.min(repair_limit)) {
            return Err("replacement cannot carry outstanding repairs".into());
        }
        Ok(())
    }
    /// Current maximum packet length inside a STREAM frame. Sessions
    /// adjust it as delivery reports refine the path ceiling.
    pub fn packet_limit(&self) -> usize {
        self.mtu
    }
    pub(crate) fn follow_limit(&mut self, limit: usize) -> R<()> {
        let n = self.packet_cap.min(limit);
        if n < MIN_PACKET {
            return Err("no room for a stream packet".into());
        }
        if n < self.mtu {
            self.encoder.shrink(n);
        }
        self.mtu = n;
        Ok(())
    }
    pub(crate) fn moved(&mut self, now: Instant) {
        self.active_bdp = 0;
        self.encoder.estimates = Default::default();
        self.moved = true;
        self.requested_delay = 0;
        self.requested_every = 0;
        let old = std::mem::take(&mut self.clock);
        for (previous, current) in old.ticks.into_iter().zip(&mut self.clock.ticks) {
            current.bursts = previous.bursts;
            current.bursts.restart();
        }
        self.picker = Default::default();
        self.encoder.lane = 0;
        self.announced = 0;
        self.announce = false;
        if self.high != 0 {
            self.feedback.received(now, true, true);
        }
        if !self.sent.is_empty() && !self.encoder.owed() {
            self.encoder.probe(self.mtu);
        }
    }
    pub(crate) fn receive_late(&mut self, packet: &[u8], now: Instant) -> R<()> {
        if wire::parse(packet)?.gone {
            return Ok(());
        }
        self.receive_at(packet, now)
    }
    /// Snapshot of pacing learned from short writes on a negotiated path.
    pub fn burst_estimate(&self, path: u8) -> Option<BurstEstimate> {
        self.clock
            .ticks
            .get(usize::from(path))
            .map(|t| t.bursts.estimate())
    }
    pub fn coding_stats(&self) -> CodingStats {
        self.encoder.stats
    }

    /// Bytes in numbered Streams packets still awaiting a contiguous
    /// delivery report. Excludes tunnel envelopes and unnumbered reports
    /// sent on their own. The estimate begins when a send budget is set.
    pub fn unsettled_bytes(&self) -> usize {
        self.clock.unsettled()
    }

    /// Bytes charged to the independent in-band datagram window.
    pub fn datagram_flight(&self) -> usize {
        self.clock
            .budget
            .map_or(0, |b| self.encoder.brief_flight(b.overhead))
    }

    pub(crate) fn backlog(&self) -> usize {
        self.queued + self.mtu * self.encoder.waiting_groups()
    }

    pub(crate) fn set_policy(&mut self, policy: policy::Policy) {
        self.encoder.policy = policy;
    }

    /// Seed the estimate before the first path reports arrive. Loss is a
    /// fraction, not a percentage. The path may have no prior history.
    pub fn set_initial_path(&mut self, bdp_bytes: usize, mss: usize, loss: f64) -> R<()> {
        if mss == 0 || !(0.0..=1.0).contains(&loss) {
            return Err("invalid path estimate".into());
        }
        self.active_bdp = 0;
        self.encoder.policy.bdp = bdp_bytes;
        self.encoder.policy.mss = mss;
        self.encoder.policy.loss.remember(loss);
        Ok(())
    }
    pub fn rebuilt_packets(&self) -> u64 {
        self.repaired
    }
    /// Set before writing. Includes stream packet overhead inside the STREAM frame.
    pub fn set_packet_limit(&mut self, n: usize) -> R<()> {
        if !(MIN_PACKET..=2048).contains(&n)
            || self.encoder.active()
            || !self.sent.is_empty()
            || !self.pending.is_empty()
        {
            return Err("invalid packet limit or outstanding writes".into());
        }
        self.packet_cap = n;
        self.mtu = n;
        Ok(())
    }
    pub fn set_rtt(&mut self, rtt: Duration) {
        if !rtt.is_zero() {
            self.desired_delay = (rtt.as_micros() / 4).clamp(1000, 5000) as u64;
        }
        self.rto = (rtt.saturating_mul(3)).clamp(Duration::from_millis(40), Duration::from_secs(3));
    }
    pub(crate) fn negotiated_last(&mut self, enabled: bool) {
        self.peer_last = enabled;
    }
    pub fn open(&mut self, target: &str) -> R<u64> {
        self.open_stream(target, false)
    }
    /// Queue a background stream. A peer advertising CapLast will also
    /// give replies lower priority. Call Session::update_stream before
    /// opening it when driving a Connection without StreamPeer.
    pub fn open_last(&mut self, target: &str) -> R<u64> {
        self.open_stream(target, true)
    }
    #[cfg(feature = "transport")]
    pub(crate) fn has_pending(&self, id: u64) -> bool {
        self.pending.contains_key(&id)
    }
    /// Whether outgoing data on this stream yields to ordinary streams.
    pub fn is_last(&self, id: u64) -> bool {
        self.streams.get(&id).is_some_and(|s| s.last)
    }
    fn open_stream(&mut self, target: &str, last: bool) -> R<u64> {
        if self.closed
            || self.frames >= MAX_PACKETS
            || target.is_empty()
            || target.len() > 255
            || (last && target.len() > 255 - LAST_PREFIX.len())
            || self.streams.len() >= MAX_STREAMS
        {
            return Err("invalid target or stream limit".into());
        }
        let id = self.next_id;
        self.next_id += 2;
        let mut s = Stream::new(true, self.initial);
        s.last = last;
        self.streams.insert(id, s);
        let prefix = if last && self.peer_last {
            LAST_PREFIX
        } else {
            ""
        };
        let mut frame = Vec::with_capacity(12 + prefix.len() + target.len());
        frame.push(5);
        put(&mut frame, id);
        frame.push((prefix.len() + target.len()) as u8);
        frame.extend_from_slice(prefix.as_bytes());
        frame.extend(target.as_bytes());
        self.enqueue(id, frame);
        Ok(id)
    }
    fn enqueue(&mut self, id: u64, frame: Vec<u8>) {
        self.queue(id, Pending::Frame(frame));
    }
    fn queue(&mut self, id: u64, frame: Pending) {
        self.queued += frame.len();
        if let Some(s) = self.streams.get_mut(&id) {
            s.waiting_bytes += frame.len();
        }
        self.frames += 1;
        let q = self.pending.entry(id).or_default();
        if q.is_empty() {
            self.scheduled.push_back(id);
        }
        q.push_back(frame);
    }
    /// Accept bytes up to the connection and stream credit. Zero means backpressure.
    pub fn write(&mut self, id: u64, data: &[u8]) -> R<usize> {
        let s = self.streams.get_mut(&id).ok_or("unknown stream")?;
        if self.closed || s.finished || !s.opened {
            return Err("write side closed".into());
        }
        let n = data
            .len()
            .min(BUFFER.saturating_sub(self.queued))
            .min(if self.frames < MAX_PACKETS { BUFFER } else { 0 })
            .min(s.limit.saturating_sub(s.sending) as usize)
            .min(self.credit.saturating_sub(self.written) as usize);
        if n == 0 {
            return Ok(0);
        }
        let offset = s.sending;
        s.sending += n as u64;
        self.written += n as u64;
        if let Some(Pending::Bytes {
            data: tail,
            fin: false,
            ..
        }) = self.pending.get_mut(&id).and_then(|q| q.back_mut())
        {
            tail.append(&data[..n]);
            s.waiting_bytes += n;
            self.queued += n;
        } else {
            let mut bytes = queue::Bytes::default();
            bytes.append(&data[..n]);
            self.queue(
                id,
                Pending::Bytes {
                    offset,
                    data: bytes,
                    fin: false,
                },
            );
        }
        Ok(n)
    }
    pub fn open_udp(&mut self, target: &str) -> R<u64> {
        if target.is_empty() {
            return Err("missing UDP target".into());
        }
        self.open(&format!("udp:{target}"))
    }
    /// Best-effort in-band datagram. With Cap312, parity can fill gaps
    /// temporarily. The application datagram is never sent as a retry.
    pub fn send_datagram(&mut self, id: u64, data: &[u8]) -> R<()> {
        self.send_datagram_at(id, data, Instant::now())
    }
    /// Queue an in-band datagram using the same clock as poll_transmit.
    pub fn send_datagram_at(&mut self, id: u64, data: &[u8], now: Instant) -> R<()> {
        let s = self.streams.get(&id).ok_or("unknown stream")?;
        if self.closed || !s.opened || s.finished || self.frames >= MAX_PACKETS {
            return Err("datagram unavailable".into());
        }
        if data.len() > self.mtu.saturating_sub(64) {
            return Err(DatagramTooLarge.into());
        }
        let mut f = vec![10];
        numbers(&mut f, &[id, data.len() as u64]);
        f.extend(data);
        if self.datagram_order.len() >= 64 {
            self.drop_oldest();
        }
        self.datagram_order.push_back(id);
        self.queue(id, Pending::Datagram(f, now));
        Ok(())
    }
    fn datagram(&mut self, id: u64, data: &[u8]) -> R<()> {
        if self.closed
            || self.buffered + data.len() > CONNECTION as usize
            || self.events.len() >= MAX_PACKETS
        {
            return Err("datagram buffer full".into());
        }
        let s = self.remote(id)?;
        if s.ended {
            return Ok(());
        }
        if !s.opened {
            if s.early.len() >= 32 {
                return Err("too many datagrams before OPEN".into());
            }
            s.early.push_back(data.to_vec());
        } else {
            self.events.push_back(Event::Datagram {
                id,
                bytes: data.to_vec(),
            });
        }
        self.buffered += data.len();
        Ok(())
    }
    /// Accept one ordinary DATA payload when Session::separate_datagrams is true.
    pub fn receive_datagram_packet(&mut self, packet: &[u8]) -> R<()> {
        let (token, id, payload) = wire::parse_datagram(packet)?;
        if token != self.token {
            return Err("wrong stream token".into());
        }
        self.datagram(id, payload)
    }
    pub fn finish(&mut self, id: u64) -> R<()> {
        let s = self.streams.get_mut(&id).ok_or("unknown stream")?;
        if !s.finished {
            s.finished = true;
            let offset = s.sending;
            if self.clock.budget.is_some()
                && let Some(Pending::Bytes { fin, .. }) =
                    self.pending.get_mut(&id).and_then(|q| q.back_mut())
            {
                *fin = true;
                s.waiting_bytes += 1;
                self.queued += 1;
            } else {
                self.queue(
                    id,
                    Pending::Bytes {
                        offset,
                        data: queue::Bytes::default(),
                        fin: true,
                    },
                );
            }
        }
        Ok(())
    }
    /// Release an application handle after consuming its terminal event and
    /// closing both halves. Queued frames retain their own bytes.
    pub fn release(&mut self, id: u64) -> R<()> {
        let pending = self.events.iter().any(|event| match event {
            Event::Datagram { id: n, .. }
            | Event::Data { id: n, .. }
            | Event::Opened { id: n, .. }
            | Event::Finished { id: n }
            | Event::Reset { id: n, .. } => *n == id,
            Event::Closed => false,
        });
        if pending || !self.streams.get(&id).is_some_and(|s| s.ended && s.finished) {
            return Err("stream still active".into());
        }
        self.streams.remove(&id);
        self.lull.answered(id);
        Ok(())
    }
    pub fn reset(&mut self, id: u64, code: u8) -> R<()> {
        let s = self.streams.get_mut(&id).ok_or("unknown stream")?;
        if s.ended && s.finished {
            return Ok(());
        }
        s.finished = true;
        s.ended = true;
        self.buffered -= s
            .pieces
            .values()
            .chain(&s.early)
            .map(Vec::len)
            .sum::<usize>();
        s.pieces.clear();
        s.early.clear();
        let mut f = vec![4];
        put(&mut f, id);
        f.push(code);
        self.enqueue(id, f);
        Ok(())
    }
    pub fn poll_event(&mut self) -> Option<Event> {
        let event = self.take_event()?;
        if let Event::Data { id, bytes } = &event {
            self.consumed_by_app(*id, bytes.len());
        }
        Some(event)
    }
    // An async adapter may have to hold these bytes until a reader
    // actually consumes them. Never grant credit just for queueing them.
    pub(crate) fn take_event(&mut self) -> Option<Event> {
        let event = self.events.pop_front()?;
        if let Event::Datagram { bytes, .. } = &event {
            self.buffered -= bytes.len();
        }
        Some(event)
    }
    pub(crate) fn consumed_by_app(&mut self, id: u64, count: usize) {
        if count == 0 {
            return;
        }
        self.buffered -= count;
        let n = count as u64;
        let Some(s) = self.streams.get_mut(&id) else {
            return;
        };
        let mut f = vec![];
        s.consumed += n;
        self.consumed += n;
        for (key, at, step) in [(id, s.consumed, WINDOW), (0, self.consumed, CONNECTION)] {
            if at / (step / 8) != (at - n) / (step / 8) {
                f.push(3);
                numbers(&mut f, &[key, at + step]);
            }
        }
        if !f.is_empty() {
            self.enqueue(0, f);
        }
    }
    fn remote(&mut self, id: u64) -> R<&mut Stream> {
        if id == 0 {
            return Err("reserved stream id".into());
        }
        let full = self.streams.len() >= MAX_STREAMS;
        match self.streams.entry(id) {
            std::collections::btree_map::Entry::Occupied(s) => Ok(s.into_mut()),
            std::collections::btree_map::Entry::Vacant(s) => {
                if id % 2 == self.next_id % 2 || full {
                    return Err("unexpected stream id".into());
                }
                Ok(s.insert(Stream::new(false, self.initial)))
            }
        }
    }
    fn data(&mut self, id: u64, off: u64, data: &[u8], fin: bool) -> R<()> {
        let end = off.checked_add(data.len() as u64).ok_or("stream offset")?;
        let s = self.remote(id)?;
        if s.ended {
            return Ok(());
        }
        if s.end.is_some_and(|old| end > old || fin && old != end)
            || end > s.consumed + WINDOW
            || fin && end < s.offset
        {
            return Err("invalid stream boundary".into());
        }
        if fin {
            s.end = Some(end);
        }
        if !data.is_empty() {
            s.answered = 0;
        }
        if !data.is_empty() && end > s.offset {
            if off < s.offset {
                return Err("overlapping stream data".into());
            }
            // Most packets extend an open stream without a gap. Deliver
            // them without inserting and immediately removing a tree node.
            if s.opened && s.offset == off && s.pieces.is_empty() && s.early.is_empty() {
                s.offset = end;
                self.events.push_back(Event::Data {
                    id,
                    bytes: data.to_vec(),
                });
                self.buffered += data.len();
            } else if let Some(old) = s.pieces.get(&off) {
                if old != data {
                    return Err("inconsistent stream data".into());
                }
            } else {
                if s.pieces.len() >= MAX_PACKETS
                    || s.pieces
                        .range(..end)
                        .next_back()
                        .is_some_and(|(&pos, v)| pos + v.len() as u64 > off)
                {
                    return Err("overlap or excessive stream gaps".into());
                }
                s.pieces.insert(off, data.to_vec());
                self.buffered += data.len();
            }
        }
        self.streams
            .get_mut(&id)
            .unwrap()
            .drain(id, &mut self.events);
        Ok(())
    }
    pub fn receive(&mut self, packet: &[u8]) -> R<()> {
        self.receive_at(packet, Instant::now())
    }
    pub fn receive_at(&mut self, packet: &[u8], now: Instant) -> R<()> {
        self.receive_on(0, packet, now)
    }
    /// Pass the path ID returned by Session::take_stream_packet_on.
    pub fn receive_on(&mut self, path: u8, packet: &[u8], now: Instant) -> R<()> {
        if self.closed || path as usize >= crate::auth::PATHS {
            return Err("connection closed or invalid path".into());
        }
        self.process(path as usize, packet, false, now)
    }
    fn trip(&self) -> Duration {
        self.clock
            .budget
            .map_or(Duration::from_millis(300), |b| b.trip())
    }
    fn process(&mut self, id: usize, bytes: &[u8], rebuilt: bool, now: Instant) -> R<()> {
        let packet = wire::parse(bytes)?;
        if !rebuilt {
            self.lull.heard = Some(now);
            if packet.gone {
                self.closed = true;
                self.release_coding();
                self.events.push_back(Event::Closed);
                return Ok(());
            }
            if let Some(ref tally) = packet.ack {
                let (high, next) = (tally.high, tally.next);
                if high > self.pn || next > self.pn + 1 {
                    return Err("ack beyond sent packets".into());
                }
                self.encoder.estimates.reverse = self.arrivals.history();
                if self.encoder.reported(tally, &mut self.sent, self.mtu) {
                    self.marks.heard(high);
                    self.marks.settled(now, self.encoder.active());
                    self.clock
                        .progress(tally.settled.max(tally.next), &self.encoder.ways);
                    // An untracked repair or datagram can leave a hole.
                    // Even a reported prefix is needed to decode the rest
                    // of its stripe. Never release just that prefix.
                    let keep = self.encoder.earliest().unwrap_or(self.pn + 1);
                    if (next < keep && keep <= high && keep > self.announced)
                        || tally.more && tally.stripes.keys().next().is_some_and(|&x| x < keep)
                    {
                        self.announce = true;
                    }
                    // Three later packets are evidence for an early retry. A
                    // reordered report must never initiate a second fast retry.
                    if high >= next + 3
                        && !self.encoder.repairing(next)
                        && let Some(missing) = self.sent.get_mut(&next)
                        && missing.tries == 0
                    {
                        missing.fast = true;
                    }
                }
            }
        }
        let pn = packet.pn;
        if pn == 0 {
            return Ok(());
        }
        if pn < self.next || self.seen.contains(&pn) {
            if !rebuilt {
                self.arrivals.duplicate(id, pn, now);
            }
            self.feedback
                .received(now, true, self.clock.budget.is_some());
            return Ok(());
        }
        if self.buffered + bytes.len() > CONNECTION as usize || self.events.len() >= MAX_PACKETS {
            return Err("stream reader backpressure".into());
        }
        if !rebuilt {
            if packet.watermark == 0 || pn - packet.watermark > RECEIVE_SPAN {
                return Err("invalid stream retention window".into());
            }
            self.retained = self.retained.max(packet.watermark);
            self.next = self.next.max(self.retained);
            while self.seen.first().is_some_and(|&n| n < self.next) {
                self.seen.pop_first();
            }
            while self
                .stripes
                .first_key_value()
                .is_some_and(|(&n, _)| n < self.retained)
            {
                self.stripes.pop_first();
            }
        }
        if pn - self.next > RECEIVE_SPAN {
            return Err("packet window".into());
        }
        let gap = !packet.copy
            && packet.member.is_some_and(|(first, index)| {
                let expected = self
                    .stripes
                    .get(&first)
                    .and_then(|b| b.members.keys().next_back())
                    .map_or(0, |i| i + 1);
                index > expected
            });
        let immediate = rebuilt || self.arrivals.note(id, pn, now, gap, self.trip());
        self.feedback.received(
            now,
            immediate || self.high == 0,
            self.clock.budget.is_some(),
        );
        self.high = self.high.max(pn);
        if pn == self.next {
            self.next += 1;
        } else {
            self.seen.insert(pn);
        }
        while self.seen.first() == Some(&self.next) {
            self.seen.pop_first();
            self.next += 1;
        }
        let mut touched = BTreeSet::new();
        if let Some((first, index)) = packet.member
            && !rebuilt
            && first >= self.retained
        {
            let set = self.stripes.entry(first).or_default();
            if !set.whole {
                set.members
                    .entry(index)
                    .or_insert_with(|| packet.own.to_vec());
                // No reconstruction is possible until a repair defines the
                // stripe. A repair below also marks its own stripe.
                if !set.repairs.is_empty() {
                    touched.insert(first);
                }
            }
        }
        let mut tail = None;
        for f in packet.items {
            match f {
                Item::Open(id, target) => {
                    let s = self.remote(id)?;
                    if !s.opened {
                        let plain = target.strip_prefix(LAST_PREFIX);
                        let target = plain.unwrap_or(target);
                        if target.is_empty() {
                            return Err("missing stream target".into());
                        }
                        s.last = plain.is_some();
                        s.opened = true;
                        self.events.push_back(Event::Opened {
                            id,
                            target: target.into(),
                        });
                        self.streams
                            .get_mut(&id)
                            .unwrap()
                            .drain(id, &mut self.events);
                    }
                }
                Item::Frequency(seq, every, us) => self.feedback.request(seq, every, us),
                Item::Datagram(id, data) => self.datagram(id, data)?,
                Item::Data(id, off, data, fin) => {
                    self.data(id, off, data, fin)?;
                    if !data.is_empty() {
                        self.lull.answered(id);
                    }
                    tail = Some(fin);
                }
                Item::Reset(id, code) => {
                    let s = self.remote(id)?;
                    if !s.ended || !s.finished {
                        s.ended = true;
                        s.finished = true;
                        let released = s
                            .pieces
                            .values()
                            .chain(&s.early)
                            .map(Vec::len)
                            .sum::<usize>();
                        s.pieces.clear();
                        s.early.clear();
                        self.buffered -= released;
                        self.events.push_back(Event::Reset { id, code });
                    }
                }
                Item::Windows(w, c) => {
                    self.initial = w;
                    self.credit = c;
                    for s in self.streams.values_mut() {
                        if s.limit == WINDOW {
                            s.limit = w;
                        }
                    }
                }
                Item::Max(0, n) => self.credit = self.credit.max(n),
                Item::Max(id, n) => {
                    if let Some(s) = self.streams.get_mut(&id) {
                        s.limit = s.limit.max(n);
                    }
                }
                Item::Repair(r) => {
                    if rebuilt || r.first == 0 || r.first >= pn || r.first < self.retained {
                        continue;
                    }
                    if self.stripes.len() > MAX_PACKETS {
                        return Err("excessive stripe count".into());
                    }
                    let stripe = self.stripes.entry(r.first).or_default();
                    if stripe.whole {
                        self.feedback.complete(now, r.brief, false);
                        continue;
                    }
                    stripe.repair(&r)?;
                    touched.insert(r.first);
                }
            }
        }
        if let Some(fin) = tail {
            self.lull.expects(bytes.len(), fin);
        }
        for first in touched {
            let set = self.stripes.get_mut(&first).unwrap();
            let before = set.whole;
            let rebuilt = set.rebuild()?;
            if !before && set.whole {
                self.feedback.complete(now, set.brief, !rebuilt.is_empty());
            }
            for p in rebuilt {
                self.process(id, &p, true, now)?;
                self.repaired += 1;
            }
        }
        Ok(())
    }
    fn tally(&self, now: Instant) -> (Vec<u8>, bool) {
        let expanded = self.encoder.policy.compact
            && self.stripes.len() > 32
            && self.feedback.can_expand(now, self.trip());
        let mut room = self.mtu.saturating_sub(84);
        let mut v = vec![13];
        let mut selected = vec![];
        let mut previous = self.high;
        let mut count = 0;
        let mut more = false;
        for (&first, s) in &self.stripes {
            let cost = if s.whole { 3 } else { 6 };
            if selected.len() + 108 > self.mtu
                || count >= 32 && (!expanded || cost > room || count >= 400)
            {
                more = true;
                break;
            }
            room = room.saturating_sub(cost);
            put(&mut selected, first.abs_diff(previous));
            if s.whole {
                selected.push(0);
            } else {
                numbers(
                    &mut selected,
                    &[1 + s.members.len() as u64, s.repairs.len() as u64],
                );
            }
            count += 1;
            previous = first;
        }
        numbers(
            &mut v,
            &[
                self.high,
                self.high + 1 - self.arrivals.settled(),
                self.high + 1 - self.next,
                2 * count + u64::from(more),
            ],
        );
        v.extend(selected);
        if self.encoder.policy.compact {
            self.arrivals.append(&mut v, self.high);
        }
        let mut p = vec![0];
        put(&mut p, v.len() as u64);
        p.extend(v);
        (p, expanded)
    }
    /// Drain until None on input, writes and timer expiry. A retransmission uses
    /// a fresh authenticated tunnel counter and retains its stream packet number.
    pub fn poll_transmit(&mut self, now: Instant) -> Option<Vec<u8>> {
        self.poll_reserved(now, 0, 0, None)
    }
    fn poll_reserved(
        &mut self,
        now: Instant,
        room: usize,
        link: usize,
        helper: Option<u16>,
    ) -> Option<Vec<u8>> {
        if self.closed {
            return None;
        }
        if self.arrivals.expire(now, self.trip()) {
            self.feedback
                .received(now, true, self.clock.budget.is_some());
        }
        self.encoder.estimates.reverse = self.arrivals.history();
        let trips = self.clock.trips(now);
        if trips > 0 {
            let worth = self.worth();
            for stream in self.streams.values_mut() {
                stream.age(trips, worth);
            }
        }
        // Unnumbered reports precede the reliable region. Budget them
        // before filling a LAST, but keep them out of the coded bytes.
        let report = self.feedback.due.filter(|_| helper.is_none()).map(|at| {
            let (ack, expanded) = self.tally(now);
            (ack, expanded, self.clock.budget.is_none() || at <= now)
        });
        let reserve = report.as_ref().map_or(0, |(ack, ..)| ack.len());
        // The TALLY and its accompanying path feedback are outside the
        // numbered bytes. Leave their room before coalescing stream frames.
        let link = if report.is_some() && room + reserve + link + 64 <= self.mtu {
            link
        } else {
            0
        };
        let before = self.pn;
        if let Some(next) = self.clock.ticks[self.clock.lane].next
            && next > now
            && self.encoder.interactive_due(now)
            && self.interactive_pending()
        {
            self.encoder
                .extend_interactive(now, next, self.interactive_span());
        }
        self.encoder.expire(self.pn + 1, now, self.mtu);
        if !self.encoder.owed() && self.pending.is_empty() {
            self.encoder.certainty();
        }
        // All numbered packets, including PINGs under a full congestion
        // window, protect the same oldest repairable prefix.
        let first = self
            .sent
            .keys()
            .next()
            .copied()
            .into_iter()
            .chain(self.encoder.earliest())
            .min()
            .unwrap_or(self.pn + 1);
        let sources = self.encoder.stats.sources;
        let mut data = if report.as_ref().is_some_and(|(_, _, due)| *due)
            && (reserve > self.mtu / 2
                || self.encoder.owed()
                || self
                    .choose()
                    .is_some_and(|i| self.pending[&self.scheduled[i]][0].tag() == 10))
        {
            None
        } else {
            self.poll_numbered(now, reserve + room + link, helper, first)
        };
        if self.pending.is_empty() && !self.encoder.owed() {
            self.encoder.stop(now, false, self.mtu);
        }
        if self.pn != before {
            self.marks
                .sent(self.pn, first, self.encoder.stats.sources != sources);
        }
        self.marks.settled(now, self.encoder.active());
        if let Some((mut ack, expanded, due)) = report {
            if let Some(ref packet) = data {
                if ack.len() + packet.len() + room <= self.mtu {
                    ack.extend(packet);
                    data = Some(ack);
                    self.report_sent(now, expanded);
                }
            } else if due {
                self.report_sent(now, expanded);
                self.clock
                    .charge(0, ack.len(), link, 0, now, schedule::Kind::Other);
                return Some(ack);
            }
        }
        if self.pn != before
            && let Some(ref p) = data
        {
            self.lull.sent(now);
            let kind = if self.sent.contains_key(&self.pn) {
                schedule::Kind::Member
            } else if self.encoder.burst_repair {
                schedule::Kind::Repair
            } else if wire::carries(p) {
                schedule::Kind::Payload
            } else {
                schedule::Kind::Other
            };
            self.encoder.account_brief(self.pn, p.len());
            let report_bytes = if p[0] == 0 && p.len() + link <= self.mtu {
                link
            } else {
                0
            };
            self.clock
                .charge(self.pn, p.len(), report_bytes, self.queued, now, kind);
        }
        data
    }
    fn needs_probe(&self) -> bool {
        self.clock.unsettled() > 0
            || !self.sent.is_empty()
            || self.encoder.has_brief()
            || self.clock.in_flight() && !self.pending.is_empty()
    }
    fn write_frequency(&self, packet: &mut Vec<u8>) {
        numbers(
            packet,
            &[
                9,
                self.request_seq + 1,
                self.desired_every,
                self.desired_delay,
            ],
        );
    }
    fn record_frequency(&mut self) {
        self.request_seq += 1;
        self.requested_delay = self.desired_delay;
        self.requested_every = self.desired_every;
    }
    fn poll_numbered(
        &mut self,
        now: Instant,
        reserve: usize,
        helper: Option<u16>,
        first: u64,
    ) -> Option<Vec<u8>> {
        self.encoder.burst_repair = false;
        self.marks.tick(now);
        self.check_lull(now);
        if std::mem::take(&mut self.moved) | std::mem::take(&mut self.announce) {
            self.pn += 1;
            self.announced = first;
            let mut ping = Vec::new();
            numbers(&mut ping, &[self.pn, self.pn - first, 6]);
            return Some(ping);
        }
        if self.needs_probe() && self.clock.fire(now) {
            if self.clock.probes >= 2 {
                self.encoder.halve_first();
            }
            if !self.encoder.owed() {
                self.encoder.probe(self.mtu);
            }
        }
        let probe = self.clock.forced > 0;
        if probe && !self.encoder.owed() && (self.pending.is_empty() || self.clock.forced == 2) {
            self.pn += 1;
            let mut p = vec![];
            numbers(&mut p, &[self.pn, self.pn - first, 6]);
            return Some(p);
        }
        if self.clock.budget.is_none() {
            for sent in self.sent.values_mut() {
                if std::mem::take(&mut sent.fast)
                    || now.duration_since(sent.at) >= self.rto * (1 << sent.tries.min(4))
                {
                    sent.at = now;
                    sent.tries = sent.tries.saturating_add(1);
                    self.announced = 0;
                    if sent.packet.len() > self.mtu {
                        // The original number is already a stripe member.
                        // Send its smaller repair symbols instead of a new
                        // packet number carrying a duplicate byte range.
                        self.encoder.probe(self.mtu);
                        break;
                    }
                    return Some(sent.packet.to_vec());
                }
            }
        }
        // The first ACK frequency request must reach an uploading peer
        // before our application has a response. Otherwise the first
        // download window can wait for its full default ACK timeout.
        if self.request_seq == 0
            && self.desired_delay != 0
            && self.high != 0
            && self.pending.is_empty()
            && self.clock.budget.is_some()
            && helper.is_none()
        {
            let mut request = vec![];
            self.write_frequency(&mut request);
            self.record_frequency();
            self.enqueue(0, request);
        }
        // Limit new source data separately from the wire's far larger
        // retention span. Repairs must still be able to close the gap.
        if !self.encoder.owed()
            && (self.sent.len() >= MAX_PACKETS
                || self
                    .encoder
                    .earliest()
                    .is_some_and(|first| self.pn + 1 - first >= RECEIVE_SPAN - 1024))
        {
            self.clock.wake = None;
            return None;
        }
        if !self.encoder.owed() && self.pending.is_empty() && !self.lull.due && !self.marks.ping {
            self.clock.wake = None;
            return None;
        }
        let datagram = helper.is_none() && self.datagram_waits() && !self.encoder.owes_brief();
        let service = if helper.is_some() {
            schedule::Service::Ordinary
        } else {
            self.service(datagram)
        };
        if !probe && !self.clock.open(now, self.mtu, service) {
            if self.clock.wake.is_none() {
                let n = self.mtu + self.clock.budget.map_or(0, |b| b.overhead);
                self.encoder.stop(now, true, n);
                self.clock.eliciting.get_or_insert(now);
            }
            return None;
        }
        let pn = self.pn + 1;
        let mut p = Vec::with_capacity(self.mtu);
        numbers(&mut p, &[pn, pn - first]);
        if (self.marks.ping || self.lull.due)
            && self.pending.is_empty()
            && !self.encoder.owed()
            && helper.is_none()
        {
            self.encoder.stats.watermark_pings += u64::from(self.marks.ping);
            self.encoder.stats.idle_pings += u64::from(self.lull.due);
            p.push(6);
            self.pn = pn;
            return Some(p);
        }
        if datagram {
            if self.take_datagram(&mut p, now) {
                self.encoder
                    .datagram(pn, &mut p, now, self.mtu, self.trip());
                self.pn = pn;
                return Some(p);
            }
            // All datagrams may have expired while waiting. Bulk work
            // must still qualify for the ordinary pacing and byte limits.
            if !probe && !self.clock.open(now, self.mtu, self.service(false)) {
                return None;
            }
        }
        if (probe || helper.is_some() || !self.defer_bulk_repair())
            && let Some(f) = self
                .encoder
                .repair_on(pn, self.mtu, p.len(), helper.unwrap_or(0))
        {
            p.extend(f);
            self.pn = pn;
            return Some(p);
        }
        if self.clock.budget.is_none() && self.sent.len() >= 32 {
            self.encoder.stop(now, true, self.mtu);
            return None;
        }
        if helper.is_none() && self.take_datagram(&mut p, now) {
            self.pn = pn;
            return Some(p);
        }
        let mut room = self.mtu - 6;
        if self.encoder.policy.whole(self.mtu) {
            room -= p.len() + 1 + 11;
        }
        let request = helper.is_none()
            && self.desired_delay != 0
            && (self.desired_every != self.requested_every
                || self.desired_delay.abs_diff(self.requested_delay) * 4 >= self.requested_delay);
        if request {
            self.write_frequency(&mut p);
        }
        let packed = self.take_frames(&mut p, room.saturating_sub(reserve), helper.is_some())?;
        if request {
            self.record_frequency();
        }
        self.pn = pn;
        let boundary = self
            .scheduled
            .front()
            .and_then(|id| self.pending.get(id)?.front())
            .is_some_and(|next| next.tag() == 10);
        self.encoder.policy.burst_loss = self.clock.ticks[self.clock.lane].bursts.worst();
        let packet = self
            .encoder
            .member(pn, &mut p, now, self.mtu, boundary, packed);
        debug_assert!(p.len() <= self.mtu);
        self.sent.insert(
            self.pn,
            Sent {
                at: now,
                packet,
                tries: 0,
                fast: false,
            },
        );
        Some(p)
    }
    /// Return the final GONE report to send on this token.
    pub fn close(&mut self) -> Vec<u8> {
        self.closed = true;
        self.release_coding();
        self.pending.clear();
        self.scheduled.clear();
        self.datagram_order.clear();
        self.streams.clear();
        self.events.clear();
        vec![0, 1, 15]
    }
    pub fn next_send(&self) -> Option<Instant> {
        if self.closed {
            return None;
        }
        let retry = if self.clock.budget.is_some() {
            self.clock.deadline().filter(|_| self.needs_probe())
        } else {
            self.sent
                .values()
                .map(|s| s.at + self.rto * (1 << s.tries.min(4)))
                .min()
        };
        [
            retry,
            self.ping_at(),
            self.marks.due,
            self.encoder.quiet(),
            self.clock.wake,
            self.feedback.due,
            self.arrivals.due(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

/// A §5.13 DATA payload. Validate before selecting a path or consuming a
/// sequence number. Fragmentation and FEC still need a contiguous payload.
pub(crate) struct DatagramPacket<'a> {
    token: u32,
    id: u64,
    data: &'a [u8],
}
impl<'a> DatagramPacket<'a> {
    pub(crate) fn new(token: u32, id: u64, data: &'a [u8]) -> R<Self> {
        if id == 0 || id > i64::MAX as u64 {
            return Err("invalid UDP flow".into());
        }
        if data.len() > 65507 {
            return Err(DatagramTooLarge.into());
        }
        Ok(Self { token, id, data })
    }
    pub(crate) fn len(&self) -> usize {
        5 + wire::uv_len(self.id) + self.data.len()
    }
    pub(crate) fn append(&self, out: &mut Vec<u8>) {
        out.push(1);
        out.extend(self.token.to_be_bytes());
        put(out, self.id);
        out.extend_from_slice(self.data);
    }
    pub(crate) fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        self.append(&mut out);
        out
    }
}
#[test]
fn ordered_delivery_preserves_gap_fin_and_read_credit() {
    let mut c = Connection::new(1, true);
    let id = c.open("example.org:443").unwrap();
    c.data(id, 0, b"first", false).unwrap();
    c.data(id, 0, b"first", false).unwrap();
    assert!(c.data(id, 4, b"overlap", false).is_err());
    c.data(id, 9, b"last", true).unwrap();
    assert_eq!(c.buffered, 9);
    assert_eq!(c.consumed, 0);
    assert_eq!(
        c.take_event(),
        Some(Event::Data {
            id,
            bytes: b"first".to_vec()
        })
    );
    assert_eq!(c.take_event(), None);
    assert_eq!(c.buffered, 9);
    c.consumed_by_app(id, 5);
    c.data(id, 5, b"next", false).unwrap();
    for part in [b"next", b"last"] {
        assert_eq!(
            c.poll_event(),
            Some(Event::Data {
                id,
                bytes: part.to_vec()
            })
        );
    }
    assert_eq!(c.poll_event(), Some(Event::Finished { id }));
    assert_eq!(c.poll_event(), None);
    assert_eq!((c.buffered, c.consumed), (0, 13));
    let id = c.open("example.org:80").unwrap();
    c.data(id, 0, b"x", true).unwrap();
    assert_eq!(
        c.poll_event(),
        Some(Event::Data {
            id,
            bytes: vec![b'x']
        })
    );
    assert_eq!(c.poll_event(), Some(Event::Finished { id }));
    assert_eq!(c.buffered, 0);
}

/// Route a §5.13 DATA payload to its owner's connection before decoding.
pub fn datagram_token(packet: &[u8]) -> R<u32> {
    Ok(wire::parse_datagram(packet)?.0)
}
