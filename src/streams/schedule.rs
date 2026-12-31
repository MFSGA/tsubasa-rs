//! Sender clock and receiver reporting deadlines, independent of the socket.
//! Only numbered packets count against the byte window. Reports can leave
//! even when every byte of that window is in flight.
use super::*;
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
    fn trip(self) -> Duration {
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
pub(super) struct Clock {
    pub budget: Option<SendBudget>,
    next: Option<Instant>,
    flight: VecDeque<(u64, usize)>,
    bytes: usize,
    spoken: usize,
    pub wake: Option<Instant>,
    pub halve: Option<Instant>,
    pub repeat: Option<Instant>,
    pub probes: u32,
    pub last: Option<Instant>,
    burst: Option<(Instant, f64)>,
}

impl Clock {
    pub fn in_flight(&self) -> bool {
        !self.flight.is_empty()
    }
    pub fn progress(&mut self, reported: u64, now: Instant) {
        let before = self.bytes;
        while self.flight.front().is_some_and(|(pn, _)| *pn < reported) {
            self.bytes -= self.flight.pop_front().unwrap().1;
        }
        if self.bytes < before {
            self.probes = 0;
            self.repeat = self.budget.map(|b| now + b.probe_timeout());
        }
    }
    pub fn open(&mut self, now: Instant, size: usize, urgent: bool) -> bool {
        self.wake = None;
        let Some(b) = self.budget else { return true };
        if self.next.is_some_and(|at| at > now + 2 * QUANTUM) {
            self.wake = self.next.map(|at| at - QUANTUM);
            return false;
        }
        let windows = if urgent && !b.probing_rtt { 2 } else { 1 };
        self.bytes + size + b.overhead <= b.window.saturating_mul(windows)
    }
    pub fn charge(&mut self, pn: u64, size: usize, queued: usize, now: Instant) {
        let Some(b) = self.budget else { return };
        let wire = size + b.overhead;
        if pn == 0 {
            self.spoken = self.spoken.saturating_add(wire);
            return;
        }
        if self
            .last
            .is_none_or(|at| now.saturating_duration_since(at) > b.trip())
            && self.bytes < b.window / 8
        {
            let first = (queued + size).min(256 << 10) as f64 * 4. / b.trip().as_secs_f64();
            self.burst = Some((now, first));
        }
        self.last = Some(now);
        let rate = self
            .burst
            .filter(|(at, _)| now.saturating_duration_since(*at) < b.trip())
            .map_or(b.bytes_per_second, |(_, first)| {
                first.max(b.bytes_per_second)
            });
        let cost = wire + self.spoken.min(wire);
        self.spoken = 0;
        let begin = now.checked_sub(2 * QUANTUM).unwrap_or(now);
        let charge = Duration::from_secs_f64(cost as f64 / rate);
        self.next = Some(self.next.unwrap_or(begin).max(begin) + charge);
        self.flight.push_back((pn, wire));
        self.bytes += wire;
        if self.probes == 0 {
            self.repeat = Some(now + b.probe_timeout());
        }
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
    pub due: Option<Instant>,
    count: u64,
    sequence: u64,
    max_delay: Option<Duration>,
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
        self.count += 1;
        let due = if immediate
            || !clocked && self.every.is_none()
            || self.count >= self.every.unwrap_or(8)
        {
            now
        } else {
            now + self.max_delay.unwrap_or(MAX_ACK)
        };
        self.due = Some(self.due.map_or(due, |at| at.min(due)));
    }
    pub fn clear(&mut self) {
        self.count = 0;
        self.due = None;
    }
}

impl Connection {
    /// Install the byte window and pacing clock without discarding queued
    /// work. Call poll_transmit again after each delivery report.
    pub fn set_send_budget(&mut self, b: SendBudget) -> R<()> {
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
            self.clock.repeat = Some(sent.at + b.probe_timeout());
        }
        self.clock.budget = Some(b);
        self.set_rtt(b.srtt);
        self.desired_every = b.every(self.mtu);
        Ok(())
    }

    fn priority(&self, id: u64) -> (u8, u64) {
        let frame = &self.pending[&id][0];
        let priority = match frame[0] {
            3 | 4 => 0,
            10 => 1,
            _ => 2,
        };
        (priority, self.streams.get(&id).map_or(0, |s| s.lately))
    }

    pub(super) fn choose(&self) -> Option<usize> {
        self.scheduled
            .iter()
            .enumerate()
            .min_by_key(|&(_, id)| self.priority(*id))
            .map(|(i, _)| i)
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
        self.pending[&id].len() <= 4 && self.streams.values().any(|s| s.lately > 2 * recent)
    }
    pub(super) fn take_frames(&mut self) -> Option<Vec<u8>> {
        let mut packed = Vec::new();
        let mut controls = 0;
        while let Some(index) = self.choose() {
            let id = self.scheduled[index];
            let first = &self.pending[&id][0];
            if !packed.is_empty() && (packed.len() + first.len() + 70 > self.mtu || first[0] == 10)
            {
                break;
            }
            self.scheduled.remove(index);
            let queue = self.pending.get_mut(&id)?;
            let frame = queue.pop_front()?;
            if queue.is_empty() {
                self.pending.remove(&id);
            } else {
                self.scheduled.push_back(id);
            }
            self.frames -= 1;
            self.queued -= frame.len();
            if frame[0] == 1
                && frame[1] == 0
                && let Some(s) = self.streams.get_mut(&id)
            {
                s.lately = s.lately.saturating_add(frame.len() as u64);
            }
            let datagram = frame[0] == 10;
            packed.extend(frame);
            controls += 1;
            if datagram || self.clock.budget.is_none() || controls >= 64 {
                break;
            }
        }
        (!packed.is_empty()).then_some(packed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            last: Some(start),
            ..Default::default()
        };
        for i in 0..64 {
            let now = start + Duration::from_micros(i * 200);
            let size = 900 + (i % 5) * 40;
            c.charge(i + 1, size as usize, 0, now);
            let at = c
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
            clock.charge(pn, 1050, 0, now);
        }
        assert!(!clock.open(now + MAX_ACK, 1100, false));
        assert!(clock.open(now + MAX_ACK, 1100, true));
        clock.budget.as_mut().unwrap().probing_rtt = true;
        assert!(!clock.open(now + MAX_ACK, 1100, true));
        clock.progress(2, now + MAX_ACK);
        assert!(clock.open(now + MAX_ACK, 1100, false));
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
