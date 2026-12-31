//! Sender clock and receiver reporting deadlines, independent of the socket.
//! Only numbered packets count against the byte window. Reports can leave
//! even when every byte of that window is in flight.
use super::*;
mod flight;
#[cfg(test)]
mod probes;
mod repeat;
pub(super) use flight::Service;
const QUANTUM: Duration = Duration::from_millis(1);
const MAX_ACK: Duration = Duration::from_millis(5);

/// Delivery estimates for one send path. Sizes include the tunnel envelope.
/// Set from the host transport or with `Session::update_stream`.
#[derive(Clone, Copy, Debug)]
pub struct SendBudget {
    pub window: usize,
    pub bytes_per_second: f64,
    pub overhead: usize,
    pub srtt: Duration,
    pub variation: Duration,
    pub probing_rtt: bool,
}

impl SendBudget {
    pub(super) fn trip(self) -> Duration {
        if self.srtt.is_zero() {
            Duration::from_millis(300)
        } else {
            self.srtt
        }
    }
    pub(super) fn probe_timeout(self) -> Duration {
        let variance = if self.srtt.is_zero() {
            self.trip() / 2
        } else {
            self.variation
        };
        self.trip() + variance.saturating_mul(4).max(QUANTUM) + MAX_ACK
    }
    fn every(self, mtu: usize) -> u64 {
        (self.window / (4 * mtu)).clamp(1, 8) as u64
    }
}

#[derive(Default)]
pub(super) struct Tick {
    pub next: Option<Instant>,
    held_at: Option<Instant>,
    gap: Option<Duration>,
    flight: VecDeque<(u64, usize, Instant)>,
    tunnel: Option<(u64, Option<Instant>)>,
    pub bytes: usize,
    spoken: usize,
    pub last: Option<Instant>,
    pub run: Option<Instant>,
    pub bursts: burst::Bursts,
}
impl Tick {
    pub fn since(&self) -> Option<Instant> {
        self.tunnel
            .map_or_else(|| self.flight.front().map(|f| f.2), |entry| entry.1)
    }
    pub fn pace(&mut self, bytes: usize, rate: f64, now: Instant) {
        let begin = now.checked_sub(2 * QUANTUM).unwrap_or(now);
        let charge = Duration::from_secs_f64(bytes as f64 / rate);
        self.next = Some(self.next.unwrap_or(begin).max(begin) + charge);
    }
}

#[derive(Default)]
pub(super) struct Clock {
    pub listed: flight::Listed,
    pub budget: Option<SendBudget>,
    pub lane: usize,
    pub ticks: [Tick; crate::auth::PATHS],
    pub wake: Option<Instant>,
    pub halve: Option<Instant>,
    pub eliciting: Option<Instant>,
    pub slow: Option<SendBudget>,
    pub forced: u8,
    pub first_probe: usize,
    pub probes: u32,
    pub long: bool,
    pub last_rate: f64,
}

#[derive(PartialEq, Eq)]
pub(super) enum Kind {
    Other,
    Member,
    Repair,
    Payload,
}

impl Clock {
    // The timer is anchored to a send. A later tunnel delivery can
    // lower the backoff, but cannot move the anchor forward.
    pub fn timeout(&self) -> Option<Duration> {
        let mut b = self.budget?;
        if let Some(other) = self.slow
            && other.variation * 4 + other.srtt > b.variation * 4 + b.srtt
        {
            b = other;
        }
        Some(b.probe_timeout() * (1 << self.probes))
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.eliciting?.checked_add(self.timeout()?)
    }
    pub fn fire(&mut self, now: Instant) -> bool {
        if self.forced != 0 || self.deadline().is_none_or(|at| now < at) {
            return false;
        }
        self.probes = (self.probes + 1).min(10);
        self.forced = 2;
        self.eliciting = Some(now);
        true
    }
    pub fn in_flight(&self) -> bool {
        self.ticks.iter().any(|t| t.bytes != 0)
    }
    pub fn progress(&mut self, reported: u64, ways: &[u64; crate::auth::PATHS]) {
        self.listed.settle(reported, ways);
        let mut progress = false;
        for (t, way) in self.ticks.iter_mut().zip(ways) {
            let reported = reported.max(*way);
            while t.flight.front().is_some_and(|(pn, ..)| *pn < reported) {
                t.bytes -= t.flight.pop_front().unwrap().1;
                progress = true;
            }
        }
        if progress {
            self.probes = 0;
        }
    }
    pub fn unsettled(&self) -> usize {
        self.listed.bytes()
    }
    pub fn open(&mut self, now: Instant, size: usize, service: Service) -> bool {
        self.wake = None;
        let Some(b) = self.budget else { return true };
        let tick = &mut self.ticks[self.lane];
        if !service.admits(tick.bytes, size, b) {
            return false;
        }
        if tick
            .next
            .is_some_and(|at| !service.paced(at.saturating_duration_since(now)))
        {
            tick.held_at.get_or_insert(now);
            self.wake = tick.next.map(|at| at - QUANTUM);
            return false;
        }
        true
    }
    pub fn charge(
        &mut self,
        pn: u64,
        size: usize,
        report: usize,
        queued: usize,
        now: Instant,
        kind: Kind,
    ) {
        let Some(b) = self.budget else { return };
        let wire = size + b.overhead + report;
        let t = &mut self.ticks[self.lane];
        if pn == 0 {
            t.spoken = t.spoken.saturating_add(wire);
            return;
        }
        if let Some(held) = t.held_at.take() {
            t.gap = Some(now.saturating_duration_since(held));
        }
        let first_window = lane::initial(t.bursts.mss());
        if t.last
            .is_none_or(|at| now.saturating_duration_since(at) > b.srtt)
            && t.bytes < first_window / 8
        {
            t.run = Some(now);
        }
        t.last = Some(now);
        t.bursts.expire(now, b.trip(), false);
        let rested =
            t.bytes == 0 || self.listed.bytes() < t.bursts.mss() && t.bytes < first_window / 2;
        self.listed.sent(pn, self.lane, size);
        if kind != Kind::Other && rested && !self.long {
            let first = (queued + size).min(256 << 10) as f64 * 4. / b.trip().as_secs_f64();
            t.bursts.start(b.bytes_per_second, first, now);
        }
        let rate = t.bursts.sent(
            size,
            kind == Kind::Member,
            kind == Kind::Repair,
            now,
            b.bytes_per_second,
        );
        self.last_rate = rate;
        let cost = wire + t.spoken.min(wire);
        t.spoken = 0;
        t.pace(cost, rate, now);
        if let Some((_, since)) = &mut t.tunnel {
            since.get_or_insert(now);
        } else {
            t.flight.push_back((pn, wire, now));
        }
        t.bytes += wire;
        self.eliciting = Some(now);
        if self.forced == 2 {
            self.first_probe = self.lane;
        }
        self.forced = self.forced.saturating_sub(1);
    }
    pub fn trips(&mut self, now: Instant) -> u32 {
        let Some(b) = self.budget else {
            return 0;
        };
        let start = self.halve.get_or_insert(now);
        let n = now.saturating_duration_since(*start).as_nanos() / b.trip().max(QUANTUM).as_nanos();
        if n > 0 {
            *start = now;
        }
        n.min(63) as u32
    }
}

#[derive(Default)]
pub(super) struct Feedback {
    pub(super) repeated: repeat::Repeated,
    pub due: Option<Instant>,
    count: u64,
    sequence: u64,
    max_delay: Option<Duration>,
    expanded: Option<Instant>,
    every: Option<u64>,
}
impl Feedback {
    pub fn request(&mut self, seq: u64, every: u64, us: u64) {
        if seq > self.sequence {
            self.sequence = seq;
            self.every = Some(every.clamp(1, 8));
            self.max_delay = Some(Duration::from_micros(us).min(MAX_ACK));
        }
    }
    pub fn received(&mut self, now: Instant, immediate: bool, clocked: bool) {
        if self.repeated.received() {
            self.due = None;
        }
        self.count += 1;
        let due = if immediate
            || !clocked && self.every.is_none()
            || self.count >= self.every.unwrap_or(8) && !self.repeated.queued
        {
            now
        } else {
            now + self.max_delay.unwrap_or(MAX_ACK)
        };
        self.due = Some(self.due.map_or(due, |at| at.min(due)));
    }
    pub fn can_expand(&self, now: Instant, trip: Duration) -> bool {
        self.expanded
            .is_none_or(|at| now.saturating_duration_since(at) >= trip / 8)
    }
    pub fn clear(&mut self, now: Instant, expanded: bool) {
        if expanded {
            self.expanded = Some(now);
        }
        self.count = 0;
        self.due = None;
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Class {
    #[default]
    Bulk,
    Sooner,
    Interactive,
}
#[derive(Default, Clone, Copy)]
pub(super) struct Packing {
    pub class: Class,
    pub last: bool,
    pub interactive_span: Duration,
}

impl super::Stream {
    fn class(&self, busiest: u64, worth: u64) -> Class {
        if self.last || self.lately.saturating_mul(2) >= busiest {
            Class::Bulk
        } else if self.answered < worth {
            Class::Interactive
        } else {
            Class::Sooner
        }
    }
    pub(super) fn age(&mut self, trips: u32, worth: u64) {
        self.lately >>= trips;
        if self.waiting_bytes > 0 {
            return;
        }
        self.answered = self
            .answered
            .saturating_sub(worth.saturating_mul(u64::from(trips)) / 16);
    }
}
impl Connection {
    pub(super) fn worth(&self) -> u64 {
        if self.encoder.policy.compact {
            self.active_bdp.max(self.encoder.policy.bdp) as u64
        } else {
            0
        }
    }
}
impl Connection {
    /// A pacing wait ends only when a numbered packet leaves. An ACK
    /// alone, a closed congestion window or idle time cannot start one.
    pub(crate) fn take_pacing_gap(&mut self, id: usize) -> Option<Duration> {
        self.clock.ticks[id].gap.take()
    }
    pub(crate) fn has_capacity(&self, id: usize, b: SendBudget) -> bool {
        let tick = &self.clock.ticks[id];
        tick.held_at.is_none() && tick.bytes.saturating_add(self.mtu + b.overhead) <= b.window
    }
    // A TALLY may arrive over a different, faster leg. When a session
    // owns the clock, only its per-path delivery samples free byte credit.
    pub(crate) fn tunnel_flight(
        &mut self,
        id: usize,
        confirmed: u64,
        bytes: usize,
        since: Option<Instant>,
    ) {
        let t = &mut self.clock.ticks[id];
        if t.tunnel.is_some_and(|(n, _)| confirmed > n) {
            self.clock.probes = 0;
        }
        t.tunnel = Some((confirmed, since));
        t.flight.clear();
        t.bytes = bytes;
    }
    /// Install the byte window and pacing clock without discarding queued
    /// work. Call poll_transmit again after each delivery report.
    pub fn set_send_budget(&mut self, b: SendBudget) -> R<()> {
        self.install_budget(b)?;
        self.active_bdp = 0;
        // A caller resuming manual packet production has no way to
        // deliver further tunnel counters. Return to packet acknowledgements.
        if self.clock.ticks[self.clock.lane].tunnel.is_some() {
            self.clock.ticks = Default::default();
            self.clock.slow = None;
            self.clock.lane = 0;
            self.encoder.lane = 0;
            self.picker = Default::default();
        }
        Ok(())
    }
    pub(super) fn install_budget(&mut self, b: SendBudget) -> R<()> {
        if !b.bytes_per_second.is_finite()
            || b.bytes_per_second < 1.
            || b.overhead > 4096
            || b.window < self.mtu + b.overhead
            || b.srtt > Duration::from_secs(60)
            || b.variation > Duration::from_secs(60)
        {
            return Err("invalid send budget".into());
        }
        if self.clock.budget.is_none()
            && let Some(sent) = self.sent.values().next()
        {
            self.clock.eliciting = Some(sent.at);
        }
        self.clock.budget = Some(b);
        self.set_rtt(b.srtt);
        self.desired_every = b.every(self.mtu);
        Ok(())
    }

    fn priority(&self, id: u64) -> (u8, u64) {
        let frame = &self.pending[&id][0];
        let stream = self.streams.get(&id);
        let priority = match frame.tag() {
            3 | 4 => 0,
            10 => 1,
            _ if stream.is_some_and(|s| s.last) => 3,
            _ => 2,
        };
        (priority, stream.map_or(0, |s| s.lately))
    }

    pub(super) fn choose(&self) -> Option<usize> {
        let mut first = None;
        let mut background = None;
        for (i, id) in self.scheduled.iter().enumerate() {
            let (rank, bytes) = self.priority(*id);
            let key = (rank, bytes, i);
            if rank == 3 {
                background = Some(background.map_or(key, |old| key.min(old)));
            } else {
                first = Some(first.map_or(key, |old| key.min(old)));
            }
        }
        // Once every fifteen payloads let a backlogged low-priority
        // stream make progress. Short replies still take precedence.
        if let (Some((2, recent, _)), Some((_, _, i))) = (first, background)
            && self.since_last >= 15 * self.mtu
            && !self
                .streams
                .values()
                .any(|s| s.lately > recent.saturating_mul(2))
        {
            return Some(i);
        }
        first.or(background).map(|(_, _, i)| i)
    }
    // A helper has room while the preferred path is pacing. Keep the
    // short reply, control frames and feedback on the preferred path.
    pub(super) fn behind(&self) -> Option<usize> {
        self.scheduled
            .iter()
            .enumerate()
            .filter(|&(_, id)| matches!(self.pending[id][0].tag(), 1 | 5))
            .max_by_key(|&(_, id)| self.streams.get(id).map_or(0, |s| s.lately))
            .map(|(index, _)| index)
    }
    pub(super) fn defer_bulk_repair(&self) -> bool {
        self.encoder.bulk_owed() && self.waiting()
    }
    pub(super) fn prompt_send(&self) -> bool {
        self.defer_bulk_repair() || self.encoder.prompt().unwrap_or_else(|| self.waiting())
    }
    pub(super) fn datagram_waits(&self) -> bool {
        self.clock.budget.is_some()
            && self.encoder.policy.compact
            && !self.datagram_order.is_empty()
            && self
                .choose()
                .is_some_and(|i| self.pending[&self.scheduled[i]][0].tag() == 10)
    }
    pub(super) fn service(&self, datagram: bool) -> Service {
        if let Some(b) = self.clock.budget
            && (datagram || self.encoder.owes_brief())
        {
            Service::Brief(self.encoder.brief_flight(b.overhead))
        } else if self.prompt_send() {
            Service::Prompt
        } else {
            Service::Ordinary
        }
    }
    pub(super) fn interactive_span(&self) -> Duration {
        // At low rates an isolated packet per stripe would spend most
        // of the link on repairs. Allow time for sixteen packets.
        let Some(b) = self.clock.budget else {
            return Duration::from_secs(1);
        };
        let seconds = (16. * self.mtu as f64 / b.bytes_per_second).min(1.);
        (b.srtt / 8).max(Duration::from_nanos((seconds * 1e9) as u64))
    }
    pub(super) fn interactive_pending(&self) -> bool {
        self.choose().is_some_and(|i| {
            let id = self.scheduled[i];
            let busiest = self.streams.values().map(|s| s.lately).max().unwrap_or(0);
            matches!(self.pending[&id][0].tag(), 1 | 5)
                && self
                    .streams
                    .get(&id)
                    .is_some_and(|s| s.class(busiest, self.worth()) == Class::Interactive)
        })
    }
    pub(super) fn waiting(&self) -> bool {
        let Some(i) = self.choose() else {
            return false;
        };
        let id = self.scheduled[i];
        let (rank, recent) = self.priority(id);
        if rank < 2 {
            return true;
        }
        self.streams
            .get(&id)
            .is_some_and(|s| !s.last && s.waiting_bytes <= 4 * self.mtu)
            && self
                .streams
                .values()
                .any(|s| s.lately > recent.saturating_mul(2))
    }
    fn debit(&mut self, id: u64, index: usize, n: usize, done: bool) {
        self.scheduled.remove(index);
        self.queued -= n;
        if let Some(s) = self.streams.get_mut(&id) {
            s.waiting_bytes -= n;
        }
        let q = self.pending.get_mut(&id).unwrap();
        if done {
            self.frames -= 1;
            q.pop_front();
        }
        if q.is_empty() {
            self.pending.remove(&id);
        } else {
            self.scheduled.push_back(id);
        }
    }
    // Only the last frame can omit its data length and include the
    // membership in a fixed three-byte trailer.
    pub(super) fn take_frames(
        &mut self,
        packet: &mut Vec<u8>,
        room: usize,
        helper: bool,
    ) -> Option<Packing> {
        let begin = packet.len();
        let mut last = false;
        let mut class = None;
        let busiest = self.streams.values().map(|s| s.lately).max().unwrap_or(0);
        let worth = self.worth();
        for _ in 0..64 {
            let Some(index) = (if helper { self.behind() } else { self.choose() }) else {
                break;
            };
            let id = self.scheduled[index];
            let available = room.saturating_sub(packet.len());
            let next = self.pending.get_mut(&id)?.front_mut()?;
            let old = next.len();
            // Control frames can ride with either class. Once stream
            // content starts, keep the two recovery deadlines separate.
            let kind = if !helper && matches!(next.tag(), 1 | 5) {
                self.streams.get(&id).map(|s| s.class(busiest, worth))
            } else {
                None
            };
            if let (Some(a), Some(b)) = (class, kind)
                && (a == Class::Interactive) != (b == Class::Interactive)
            {
                break;
            }
            let consumed = match next {
                Pending::Datagram(..) => break,
                Pending::Frame(f) => {
                    if f.len() > available {
                        break;
                    }
                    packet.extend_from_slice(f);
                    old
                }
                Pending::Bytes { offset, data, fin } => {
                    let head =
                        2 + wire::uv_len(id) + wire::uv_len(*offset) + wire::uv_len(room as u64);
                    if available <= head {
                        break;
                    }
                    let normal = available - head;
                    last = self.encoder.policy.compact && data.len() > normal;
                    let take = if last {
                        // The shorter header and marker use all remaining
                        // space, including the six reserved marker bytes.
                        available + 6 - (1 + wire::uv_len(id) + wire::uv_len(*offset)) - 3
                    } else {
                        normal
                    };
                    let n = take.min(data.len());
                    let finish = *fin && n == data.len();
                    let at = packet.len();
                    wire::stream_header(packet, id, *offset, n, finish, last);
                    if last && kind == Some(Class::Interactive) {
                        packet[at] |= 2;
                    }
                    let (a, b) = data.as_slices();
                    packet.extend_from_slice(&a[..a.len().min(n)]);
                    if n > a.len() {
                        packet.extend_from_slice(&b[..n - a.len()]);
                    }
                    data.drain(..n);
                    if !data.is_empty()
                        && data.capacity() > 65536
                        && data.capacity() > data.len() * 4
                    {
                        data.shrink_to_fit();
                    }
                    *offset += n as u64;
                    if let Some(s) = self.streams.get_mut(&id) {
                        if n > 0 {
                            self.since_last = if s.last {
                                0
                            } else {
                                self.since_last.saturating_add(n)
                            };
                            self.lull.asks(id);
                        }
                        s.lately = s.lately.saturating_add(n as u64);
                        s.answered = s.answered.saturating_add(n as u64);
                    }
                    n + usize::from(finish)
                }
            };
            if let Some(k) = kind
                && (class.is_none() || k != Class::Bulk)
            {
                class = Some(k);
            }
            self.debit(id, index, consumed, consumed == old);
            if last || self.clock.budget.is_none() {
                break;
            }
        }
        (packet.len() > begin).then(|| Packing {
            last,
            class: class.unwrap_or_default(),
            interactive_span: self.interactive_span(),
        })
    }
    // Keep the age limit across streams, even behind a pending OPEN.
    pub(super) fn drop_oldest(&mut self) {
        let id = self.datagram_order.pop_front().unwrap();
        let q = self.pending.get_mut(&id).unwrap();
        let at = q
            .iter()
            .position(|f| matches!(f, Pending::Datagram(..)))
            .unwrap();
        let n = q.remove(at).unwrap().len();
        self.frames -= 1;
        self.queued -= n;
        if let Some(s) = self.streams.get_mut(&id) {
            s.waiting_bytes -= n;
        }
        if q.is_empty() {
            self.pending.remove(&id);
            self.scheduled.retain(|&i| i != id);
        }
        self.encoder.stats.dropped_datagrams += 1;
    }
    pub(super) fn take_datagram(&mut self, packet: &mut Vec<u8>, now: Instant) -> bool {
        let start = packet.len();
        let limit = self.mtu
            - if self.encoder.policy.compact && self.clock.budget.is_some() {
                6
            } else {
                0
            };
        while let Some(&first) = self.datagram_order.front() {
            let Some(best) = self.choose() else { break };
            if self.priority(self.scheduled[best]).0 != 1 {
                break;
            }
            let index = if self.priority(first).0 == 1 {
                self.scheduled.iter().position(|&id| id == first).unwrap()
            } else {
                best
            };
            let id = self.scheduled[index];
            let Pending::Datagram(f, at) = &self.pending[&id][0] else {
                unreachable!()
            };
            let n = f.len();
            let age = now.saturating_duration_since(*at);
            if age > Duration::from_millis(50) {
                self.encoder.crowded(now);
                self.encoder.stats.dropped_datagrams += 1;
            } else if start + n > limit {
                self.encoder.stats.oversized_datagrams += 1;
            } else if packet.len() + n > limit {
                break;
            } else {
                if age > stripe::brief::SPAN {
                    self.encoder.crowded(now);
                }
                packet.extend_from_slice(f);
            }
            self.datagram_order
                .remove(self.datagram_order.iter().position(|&i| i == id).unwrap());
            self.debit(id, index, n, true);
        }
        packet.len() > start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_prefix_requires_peer_support_and_never_leaks_to_the_target() {
        for support in [false, true] {
            let mut c = Connection::new(1, true);
            let mut peer = Connection::new(1, false);
            c.negotiated_last(support);
            assert!(c.open_last(&"a".repeat(251)).is_err());
            let target = "z".repeat(250);
            let id = c.open_last(&target).unwrap();
            assert!(c.is_last(id));
            peer.receive(&c.poll_transmit(Instant::now()).unwrap())
                .unwrap();
            assert_eq!(peer.poll_event(), Some(Event::Opened { id, target }));
            assert_eq!(peer.is_last(id), support);
        }
    }
    #[test]
    fn background_yields_to_interactive_but_gets_a_turn_among_bulk() {
        let mut c = Connection::new(1, true);
        let late = c.open_last("late").unwrap();
        let heavy = c.open("heavy").unwrap();
        c.streams.get_mut(&heavy).unwrap().lately = 10000;
        let pick = |c: &Connection| c.scheduled[c.choose().unwrap()];
        assert_eq!(pick(&c), heavy);
        c.since_last = c.mtu * 15;
        assert_eq!(pick(&c), late);
        assert!(!c.waiting());
        let fast = c.open("fast").unwrap();
        assert_eq!(pick(&c), fast);
        assert!(c.waiting());
    }
    #[test]
    fn background_budget_counts_payload_and_resets_after_sending() {
        let mut c = Connection::new(1, true);
        let slow = c.open_last("slow").unwrap();
        let bulk = c.open("bulk").unwrap();
        let size = c.mtu;
        c.write(bulk, &vec![0; size * 40]).unwrap();
        c.write(slow, &vec![1; size * 10]).unwrap();
        for _ in 0..20 {
            c.take_frames(&mut Vec::new(), size, false).unwrap();
            if c.streams[&slow].lately > 0 {
                break;
            }
        }
        assert!((15 * size as u64..16 * size as u64).contains(&c.streams[&bulk].lately));
        assert!(c.streams[&slow].lately > 0);
        assert_eq!(c.since_last, 0);
        assert_eq!(c.scheduled[c.choose().unwrap()], bulk);
    }
    fn example() -> SendBudget {
        SendBudget {
            window: 4800,
            bytes_per_second: 1_000_000.,
            overhead: 31,
            srtt: Duration::from_millis(20),
            variation: Duration::from_millis(1),
            probing_rtt: false,
        }
    }

    #[test]
    fn first_report_requests_ack_frequency_before_the_app_replies() {
        let mut a = Connection::new(1, true);
        let mut b = Connection::new(1, false);
        b.set_send_budget(example()).unwrap();
        let now = Instant::now();
        assert!(b.poll_transmit(now).is_none());
        a.open("test:7").unwrap();
        b.receive_at(&a.poll_transmit(now).unwrap(), now).unwrap();
        let reply = b.poll_transmit(now).unwrap();
        let packet = wire::parse(&reply).unwrap();
        assert!(packet.ack.is_some());
        assert!(
            packet
                .items
                .iter()
                .any(|f| matches!(f, Item::Frequency(1, 1, 5000)))
        );
        assert_eq!(b.request_seq, 1);
        a.receive_at(&reply, now).unwrap();
        assert_eq!(a.feedback.every, Some(1));
    }

    #[test]
    fn compact_members_share_space_with_reports_but_code_only_numbered_data() {
        for mtu in [320, 384, 508, 948, 1100, 1426, 2048] {
            let mut c = Connection::new(1, true);
            let mut peer = Connection::new(1, false);
            c.set_packet_limit(mtu).unwrap();
            c.set_send_budget(example()).unwrap();
            c.encoder.policy.compact = true;
            let now = Instant::now();
            let id = c.open("echo").unwrap();
            for _ in 0..400 {
                c.write(id, b"abcde12").unwrap();
            }
            c.finish(id).unwrap();
            assert_eq!(c.frames, 2);
            let remote = peer.open("other").unwrap();
            peer.write(remote, b"incoming").unwrap();
            c.receive_at(&peer.poll_transmit(now).unwrap(), now)
                .unwrap();
            let p = c.poll_transmit(now).unwrap();
            assert_eq!(p.len(), mtu);
            let packet = wire::parse(&p).unwrap();
            assert!(packet.ack.is_some());
            assert_eq!(packet.own, c.sent[&packet.pn].packet.as_ref());
            assert_eq!(packet.member, Some((1, 0)));
            assert_eq!(c.coding_stats().compact_sources, 1);
            // Recover this packet from compact repair symbols.
            c.encoder.probe(mtu);
            let mut received = Vec::new();
            let mut fin = false;
            for i in 1..=100 {
                let t = now + Duration::from_millis(i);
                while let Some(p) = c.poll_transmit(t) {
                    assert!(p.len() <= mtu);
                    peer.receive_at(&p, t).unwrap();
                }
                while let Some(p) = peer.poll_transmit(t) {
                    c.receive_at(&p, t).unwrap();
                }
                while let Some(e) = peer.poll_event() {
                    match e {
                        Event::Data { bytes, .. } => received.extend(bytes),
                        Event::Finished { .. } => fin = true,
                        _ => (),
                    }
                }
            }
            assert_eq!(received, b"abcde12".repeat(400));
            assert!(fin && peer.rebuilt_packets() > 0);
            assert!(c.coding_stats().compact_repairs >= 2);
        }
    }

    #[test]
    fn smaller_session_preserves_numbered_data_credit_and_unsent_bytes() {
        for budget in [true, false] {
            let mut c = Connection::new(1, true);
            let mut peer = Connection::new(1, false);
            let start = Instant::now();
            if budget {
                c.set_send_budget(example()).unwrap();
            }
            let id = c.open("echo").unwrap();
            let buf: Vec<_> = (0..16000).map(|n| (n * 7 % 251) as u8).collect();
            assert_eq!(c.write(id, &buf).unwrap(), buf.len());
            c.finish(id).unwrap();
            while c.poll_transmit(start).unwrap().len() < 800 {}
            assert!(c.queued > 0 && !c.sent.is_empty());
            let written = c.written;
            c.check_move(700, 700).unwrap();
            c.follow_limit(700).unwrap();
            c.moved(start);
            if budget {
                c.set_send_budget(example()).unwrap();
            }
            let mut received = Vec::new();
            let mut finished = 0;
            for n in 1..=200 {
                let t = start + Duration::from_millis(n);
                while let Some(p) = c.poll_transmit(t) {
                    assert!(p.len() <= 700);
                    peer.receive_at(&p, t).unwrap();
                }
                while let Some(p) = peer.poll_transmit(t) {
                    c.receive_at(&p, t).unwrap();
                }
                while let Some(e) = peer.poll_event() {
                    match e {
                        Event::Data { bytes, .. } => received.extend(bytes),
                        Event::Finished { .. } => finished += 1,
                        Event::Opened { .. } => (),
                        e => panic!("{e:?}"),
                    }
                }
            }
            assert_eq!(received, buf);
            assert_eq!(finished, 1);
            assert!(peer.rebuilt_packets() >= 1);
            assert_eq!(c.written, written);
            assert_eq!(
                (c.queued, c.frames, c.streams[&id].waiting_bytes),
                (0, 0, 0)
            );
            assert!(c.sent.is_empty());
        }
    }

    #[test]
    fn shrink_discards_only_incompatible_inline_datagrams() {
        let mut c = Connection::new(1, true);
        let id = c.open_udp("echo").unwrap();
        c.send_datagram(id, &[42; 900]).unwrap();
        c.send_datagram(id, b"ok").unwrap();
        c.follow_limit(640).unwrap();
        let mut found = vec![];
        while let Some(p) = c.poll_transmit(Instant::now()) {
            assert!(p.len() <= 640);
            for item in wire::parse(&p).unwrap().items {
                if let Item::Datagram(_, data) = item {
                    found.push(data.to_vec());
                }
            }
        }
        assert_eq!(found, vec![b"ok"]);
        assert_eq!(c.coding_stats().oversized_datagrams, 1);
        assert_eq!((c.queued, c.frames), (0, 0));
    }

    #[test]
    fn dropped_datagrams_only_trigger_a_ping() {
        let mut c = Connection::new(1, true);
        let mut peer = Connection::new(1, false);
        let t = Instant::now();
        c.set_send_budget(example()).unwrap();
        let id = c.open_udp("echo").unwrap();
        peer.receive_at(&c.poll_transmit(t).unwrap(), t).unwrap();
        c.receive_at(&peer.poll_transmit(t).unwrap(), t).unwrap();
        for i in 0..20 {
            c.send_datagram(id, &[i; 1000]).unwrap();
        }
        let mut sent = 0;
        while c.poll_transmit(t).is_some() {
            sent += 1;
        }
        assert!(sent > 0 && sent < 20);
        let time = t + Duration::from_millis(30);
        let probe = c.poll_transmit(time).unwrap();
        assert!(wire::parse(&probe).unwrap().items.is_empty());
        peer.receive_at(&probe, time).unwrap();
        c.receive_at(&peer.poll_transmit(time).unwrap(), time)
            .unwrap();
        let packet = c.poll_transmit(time).unwrap();
        let Item::Datagram(_, data) = wire::parse(&packet).unwrap().items.remove(0) else {
            panic!()
        };
        assert_eq!(data[0], sent);
    }

    #[test]
    fn bounded_datagram_queue_respects_global_age_and_credit() {
        let mut c = Connection::new(11, true);
        let now = Instant::now();
        let ids = [c.open_udp("a").unwrap(), c.open_udp("b").unwrap()];
        for i in 0..66 {
            c.send_datagram_at(ids[i % 2], &[i as u8], now).unwrap();
        }
        assert_eq!(c.datagram_order.len(), 64);
        assert_eq!(c.coding_stats().dropped_datagrams, 2);
        let later = now + Duration::from_millis(51);
        while let Some(p) = c.poll_transmit(later) {
            assert!(
                wire::parse(&p)
                    .unwrap()
                    .items
                    .iter()
                    .all(|f| matches!(f, Item::Open(..)))
            );
        }
        assert_eq!(c.coding_stats().dropped_datagrams, 66);
        assert_eq!((c.frames, c.queued, c.datagram_order.len()), (0, 0, 0));
        assert!(c.streams.values().all(|s| s.waiting_bytes == 0));
        for i in 0..4 {
            c.send_datagram_at(ids[i % 2], &[i as u8], later).unwrap();
        }
        let packet = c.poll_transmit(later).unwrap();
        let events = wire::parse(&packet).unwrap().items;
        assert_eq!(events.len(), 4);
        for (i, event) in events.iter().enumerate() {
            assert!(matches!(event,Item::Datagram(id,data) if *id==ids[i%2] && *data==[i as u8]));
        }
    }

    #[test]
    fn brief_repairs_without_replaying_datagrams_or_extending_lifetime() {
        for size in [400, 1000] {
            let mut c = Connection::new(5, true);
            let mut peer = Connection::new(5, false);
            let t = Instant::now();
            c.set_send_budget(SendBudget {
                window: 50000,
                ..example()
            })
            .unwrap();
            c.encoder.policy.compact = true;
            let id = c.open_udp("echo").unwrap();
            peer.receive_at(&c.poll_transmit(t).unwrap(), t).unwrap();
            c.receive_at(&peer.poll_transmit(t).unwrap(), t).unwrap();
            assert!(matches!(peer.poll_event(), Some(Event::Opened { .. })));
            c.set_initial_path(20000, 1200, 0.05).unwrap();
            let bytes = vec![42; size];
            c.send_datagram_at(id, &bytes, t).unwrap();
            let original = c.poll_transmit(t).unwrap();
            let pn = wire::parse(&original).unwrap().pn;
            assert_eq!(wire::parse(&original).unwrap().member, Some((pn, 0)));
            for ms in 0..12 {
                let at = t + Duration::from_millis(ms);
                while let Some(repair) = c.poll_transmit(at) {
                    assert!(
                        !wire::parse(&repair)
                            .unwrap()
                            .items
                            .iter()
                            .any(|f| matches!(f, Item::Datagram(..)))
                    );
                    peer.receive_at(&repair, at).unwrap();
                }
            }
            assert_eq!(peer.rebuilt_packets(), 1);
            peer.receive_at(&original, t + Duration::from_millis(15))
                .unwrap();
            assert!(
                matches!(peer.poll_event(),Some(Event::Datagram{id:i,bytes:b}) if i==id && b==bytes)
            );
            assert!(peer.poll_event().is_none());
            assert!(c.coding_stats().datagram_repairs > 0);
            let sent = c.coding_stats().datagram_repairs;
            for ms in [35, 80, 180, 600] {
                let at = t + Duration::from_millis(ms);
                while let Some(p) = c.poll_transmit(at) {
                    assert!(
                        wire::parse(&p)
                            .unwrap()
                            .items
                            .iter()
                            .all(|f| matches!(f, Item::Repair(_)))
                    );
                }
            }
            assert!(c.coding_stats().datagram_repairs > sent);
            let at = t + Duration::from_millis(1100);
            while let Some(p) = c.poll_transmit(at) {
                assert!(wire::parse(&p).unwrap().items.is_empty());
            }
            assert_eq!(c.coding_stats().abandoned_datagrams, 1);
            assert!(c.encoder.earliest().is_none());
        }
    }

    #[test]
    fn account_a_pacing_gap_once_and_only_for_numbered_transmissions() {
        let now = Instant::now();
        let mut c = Connection::new(9, true);
        c.set_send_budget(example()).unwrap();
        c.clock.ticks[0].bytes = 10000;
        c.clock.ticks[0].next = Some(now + Duration::from_millis(7));
        assert!(!c.clock.open(now, 1100, Service::Ordinary));
        assert!(c.clock.ticks[0].held_at.is_none());
        c.clock.ticks[0].bytes = 0;
        assert!(!c.clock.open(now + QUANTUM, 1100, Service::Ordinary));
        c.clock.charge(0, 100, 0, 0, now + 3 * QUANTUM, Kind::Other);
        assert_eq!(c.take_pacing_gap(0), None);
        assert!(c.clock.open(now + 6 * QUANTUM, 1100, Service::Ordinary));
        c.clock
            .charge(1, 1100, 0, 0, now + 6 * QUANTUM, Kind::Payload);
        assert_eq!(c.take_pacing_gap(0), Some(5 * QUANTUM));
        assert_eq!(c.take_pacing_gap(0), None);
    }

    #[test]
    fn scheduling_trace() {
        let mut b = example();
        for mtu in [384, 1100, 1452] {
            for packets in 1..=40 {
                let window = mtu * packets;
                b.window = window;
                println!("frequency {window} {mtu} {}", b.every(mtu));
            }
        }
        for rtt in [0, 1, 5, 20, 50, 100, 250] {
            for var in [0, 1, 3, 20] {
                b.srtt = Duration::from_millis(rtt);
                b.variation = Duration::from_millis(var);
                println!("probe {rtt} {var} {}", b.probe_timeout().as_micros());
            }
        }
        let start = Instant::now();
        let mut c = Clock {
            budget: Some(example()),
            ..Default::default()
        };
        c.ticks[0].last = Some(start);
        for i in 0..64 {
            let now = start + Duration::from_micros(i * 200);
            let size = 900 + (i % 5) * 40;
            c.charge(i + 1, size as usize, 0, 0, now, Kind::Other);
            let at = c.ticks[0]
                .next
                .unwrap()
                .duration_since(start - Duration::from_millis(2))
                .as_micros();
            println!("paced {i} {at}");
        }
    }

    #[test]
    fn reporting_deadline_and_window() {
        let mut clock = Clock {
            budget: Some(example()),
            ..Default::default()
        };
        let now = Instant::now();
        for pn in 1..=4 {
            clock.charge(pn, 1050, 0, 0, now, Kind::Other);
        }
        assert!(!clock.open(now + MAX_ACK, 1100, Service::Ordinary));
        assert!(clock.open(now + MAX_ACK, 1100, Service::Prompt));
        clock.budget.as_mut().unwrap().probing_rtt = true;
        assert!(!clock.open(now + MAX_ACK, 1100, Service::Prompt));
        clock.progress(2, &Default::default());
        assert!(clock.open(now + MAX_ACK, 1100, Service::Ordinary));
        let mut f = Feedback::default();
        f.request(2, 3, 1500);
        f.request(1, 1, 0);
        f.received(now, false, true);
        f.received(now, false, true);
        assert_eq!(f.due, Some(now + Duration::from_micros(1500)));
        f.received(now, false, true);
        assert_eq!(f.due, Some(now));
    }

    #[test]
    fn spare_window_for_short_request_and_early_timer() {
        let mut c = Connection::new(1, true);
        let t = Instant::now();
        c.set_send_budget(example()).unwrap();
        let big = c.open("big").unwrap();
        c.write(big, &[7; 32768]).unwrap();
        let mut first = 0;
        while c.poll_transmit(t).is_some() {
            first += 1;
        }
        assert_eq!(first, 4);
        let little = c.open("tiny").unwrap();
        c.write(little, b"hi").unwrap();
        c.finish(little).unwrap();
        let p = c.poll_transmit(t + Duration::from_millis(3)).unwrap();
        let packet = wire::parse(&p).unwrap();
        assert!(
            packet
                .items
                .iter()
                .any(|f| matches!(f, Item::Data(id,_,b"hi",_) if *id==little))
        );
        assert!(c.poll_transmit(t + Duration::from_millis(3)).is_none());
        assert!(c.poll_transmit(t + Duration::from_millis(6)).is_none());
        let probe = c.next_send().unwrap();
        assert_eq!(probe, t + Duration::from_millis(32));
        assert!(c.poll_transmit(probe).is_some());
    }
}
