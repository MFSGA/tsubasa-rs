//! Versioned declarations share a measured round trip. An unconfirmed
//! declaration can ride again on traffic without pushing its timer back.
use super::*;
use std::time::Duration;

pub(super) const RIDE: Duration = Duration::from_millis(5);

#[derive(Default)]
pub(super) struct Declaration {
    version: u16,
    wire: Vec<u8>,
    first: Option<Instant>,
    attempts: u32,
    next: Option<Instant>,
}

impl Declaration {
    pub(super) fn publish(&mut self, tag: u8, value: &[u8], now: Instant) -> bool {
        if value.len() > 253 || self.wire.get(4..) == Some(value) {
            return false;
        }
        self.version = self.version.wrapping_add(1);
        self.wire.clear();
        self.wire.extend([tag, (value.len() + 2) as u8]);
        self.wire.extend(self.version.to_be_bytes());
        self.wire.extend(value);
        self.first = None;
        self.attempts = 0;
        self.next = Some(now + RIDE);
        true
    }
    pub(super) fn clear(&mut self) {
        self.next = None;
        self.wire.clear();
    }
    fn pending_bytes(&self) -> usize {
        if self.next.is_some() {
            self.wire.len()
        } else {
            0
        }
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next
    }
    pub(super) fn seen(&mut self, entry: &[u8; 3], now: Instant, round: &mut Duration) {
        if self.next.is_none()
            || Some(&entry[0]) != self.wire.first()
            || self.version.to_be_bytes() != entry[1..]
        {
            return;
        }
        self.next = None;
        if self.attempts == 1
            && let Some(first) = self.first
        {
            *round = now.saturating_duration_since(first);
        }
    }
    pub(super) fn gather(
        &mut self,
        dst: &mut Vec<u8>,
        room: usize,
        now: Instant,
        alone: bool,
        rtt: Duration,
    ) {
        let Some(by) = self.next else { return };
        if self.wire.len() > room {
            return;
        }
        dst.extend_from_slice(&self.wire);
        if self.attempts == 0 || alone && now >= by {
            self.first.get_or_insert(now);
            let wait = rtt
                .saturating_mul(2)
                .max(Duration::from_millis(20))
                .saturating_mul(1 << self.attempts.min(6));
            self.next = now.checked_add(wait);
            self.attempts = self.attempts.saturating_add(1);
        }
    }
}

impl Session {
    /// Last round trip of a declaration confirmed on its first attempt.
    /// Delivery reports on a data path have independent RTT estimates.
    pub fn declaration_rtt(&self) -> Option<Duration> {
        (!self.round.is_zero()).then_some(self.round)
    }
    // During migration the receiver needs the proof before it can
    // dispatch buffered Streams packets. Reserve its place after the
    // version confirmations and any size declaration that go first.
    pub(super) fn move_room(&self) -> usize {
        let place = self.migration.declaration.pending_bytes();
        if place == 0 {
            return 0;
        }
        let seen = if self.seen.is_empty() {
            0
        } else {
            2 + 3 * self.seen.len()
        };
        2 + seen
            + self.link.declaration.pending_bytes()
            + self.routes.declaration.pending_bytes()
            + place
    }
    pub(super) fn declarations(&mut self) -> [&mut Declaration; 5] {
        [
            &mut self.link.declaration,
            &mut self.routes.declaration,
            &mut self.migration.declaration,
            &mut self.reports.declaration,
            &mut self.line.declaration,
        ]
    }
    pub(super) fn confirm(&mut self, entries: &[u8], now: Instant) {
        let mut round = self.round;
        for entry in entries.as_chunks::<3>().0 {
            for d in self.declarations() {
                d.seen(entry, now, &mut round);
            }
        }
        self.round = round;
    }
    fn gather(&mut self, frame: &mut Vec<u8>, space: usize, now: Instant, alone: bool) {
        let rtt = self.declaration_rtt().unwrap_or(self.routes.handshake);
        let end = frame.len() + space;
        if !self.seen.is_empty() && self.seen.len() * 3 + 2 <= space {
            frame.extend([2, (self.seen.len() * 3) as u8]);
            for (tag, ver) in std::mem::take(&mut self.seen) {
                frame.push(tag);
                frame.extend(ver.to_be_bytes());
            }
        }
        for d in self.declarations() {
            d.gather(frame, end - frame.len(), now, alone, rtt);
        }
    }
    pub(super) fn ask_on_data(&mut self, frame: &mut Vec<u8>, now: Instant) {
        self.ask_at(frame, 0, now)
    }

    // A prepared packet already includes the outer header. The available
    // space and trailer length are relative to the frame inside it.
    pub(super) fn ask_at(&mut self, frame: &mut Vec<u8>, offset: usize, now: Instant) {
        self.reports.on_data(now);
        if self.seen.is_empty() && self.declarations().iter().all(|d| d.deadline().is_none()) {
            return;
        }
        let has_fields = frame[offset] & 128 != 0;
        let space = self.shape().behind(frame.len() - offset);
        if space < 4 {
            return;
        }
        let old = if has_fields {
            let pos = frame.len() - 2;
            let size = u16::from_be_bytes(frame[pos..].try_into().unwrap());
            frame.truncate(pos);
            size
        } else {
            0
        };
        let start = frame.len();
        self.gather(
            frame,
            if has_fields { space } else { space - 2 },
            now,
            false,
        );
        if has_fields || frame.len() > start {
            frame[offset] |= 128;
            frame.extend((old + (frame.len() - start) as u16).to_be_bytes());
        }
    }
    pub(super) fn send_request(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        let now = Instant::now();
        if self.seen.is_empty()
            && !self
                .declarations()
                .iter()
                .any(|d| d.deadline().is_some_and(|at| now >= at))
        {
            return Ok(());
        }
        // A fresh path often opens with WANT and a declaration together.
        // Return the combined acknowledgement on the requesting socket.
        let id = self
            .routes
            .entries
            .iter()
            .position(|route| route.open && route.stats.requested && route.stats.wait.is_none())
            .unwrap_or_else(|| self.routes.steady());
        let mut frame = vec![128];
        let room = self.outbound_max() as usize - self.overhead() - 3;
        self.gather(&mut frame, room, now, true);
        let len = frame.len() - 1;
        if len == 0 {
            return Ok(());
        }
        frame.extend((len as u16).to_be_bytes());
        self.ride_reports(id, &mut frame);
        let shape = self.shape();
        let pad = shape.padded(frame.len()) - frame.len();
        if pad > 0 {
            frame.splice(1..1, std::iter::repeat_n(0, pad));
        }
        self.send_on(id, sock, peer, frame)
    }
}

#[test]
fn declaration_trace() {
    let zero = Instant::now();
    let ms = Duration::from_millis;
    for case in 0..192 {
        let tags: &[u8] = match case {
            0..64 => &[17, 23],
            64..128 => &[17, 22, 23],
            _ => &[17, 18, 22, 23],
        };
        let mut ds = Vec::from_iter(tags.iter().map(|_| Declaration::default()));
        let mut round = Duration::ZERO;
        let handshake = ms((case * 7 % 140) as u64);
        let mut at = zero;
        for step in 0..40 {
            at += ms(((case * 13 + step * 31) % 65) as u64);
            if step == 0 || step == 13 || step == 25 {
                ds[0].publish(17, &[1, 137, 2, 24, 3, 180 + (step / 25) as u8], at);
            }
            if case >= 128 && matches!(step, 0 | 6 | 23) {
                ds[1].publish(18, &[0x40 + ((case + step) % 17) as u8], at);
            }
            if case >= 64 && matches!(step, 0 | 5 | 18) {
                ds[tags.len() - 2].publish(22, &[step as u8; 30], at);
            }
            if step == 0 || step == 9 || step == 21 || step == 34 {
                ds[tags.len() - 1].publish(23, &[0, 0, 78, 32 + step as u8], at);
            }
            if step % 4 == 2 {
                let k = (step / 4 + case) % tags.len();
                let [a, b] = ds[k]
                    .version
                    .wrapping_sub(u16::from((case + step) % 5 == 0))
                    .to_be_bytes();
                ds[k].seen(&[tags[k], a, b], at, &mut round);
            }
            let mut bytes = Vec::new();
            let i = (case * 7 + step * 3) % 10;
            let room = if case < 64 {
                [0, 7, 8, 9, 10, 11, 17, 18, 19, 48][i]
            } else {
                [0, 8, 10, 33, 34, 35, 42, 44, 51, 52][i]
            };
            let rtt = if round.is_zero() { handshake } else { round };
            for d in &mut ds {
                let left = room - bytes.len();
                d.gather(&mut bytes, left, at, step % 3 == 1, rtt);
            }
            let mut line = format!("declare {case} {step} {} {bytes:02x?}", round.as_micros());
            for d in &ds {
                let when = d
                    .next
                    .map_or(-1, |n| n.duration_since(zero).as_micros() as i64);
                line.push_str(&format!(" {} {} {when}", d.version, d.attempts));
            }
            println!("{line}");
        }
    }
}
