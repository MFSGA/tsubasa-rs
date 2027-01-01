//! Per-path timing from authenticated Wire v2 reports.
mod direction;
mod lengths;
mod loss;
use crate::pacing::history::{History, Stamp};
pub(crate) use lengths::Signal;
use lengths::{Interval, Lengths};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Report {
    counter: u64,
    packets: u64,
    bytes: u64,
    told: Instant,
}
#[derive(Default)]
pub(crate) struct Path {
    // One stamp per send. Removal, eviction and idle reset also
    // release its delivery clock, regardless of feedback order.
    sent: VecDeque<(u64, Instant, Stamp, usize)>,
    history: History,
    confirmed_prefix: usize,
    asked: Option<Instant>,
    long: VecDeque<u64>,
    pub srtt: Duration,
    seeded: bool,
    pub variance: Duration,
    pub pacer: Option<crate::pacing::Pacer>,
    pub minimum: Duration,
    pub rates: loss::Rates,
    pub measured_packets: u64,
    pub direction: direction::Direction,
    pub stream_loss: crate::streams::policy::Loss,
    pub lengths: Box<Lengths>,
    pub ceiling: Option<usize>,
    previous: Option<Report>,
    delivery_floor: crate::controller::Low<i128>,
    pub forward_delay: Duration,
    late: u64,
    pub last_answer: Option<Instant>,
}
impl Path {
    // A handshake is a starting clock only. Do not let it bias the
    // propagation minimum or smooth the first delivery observation.
    pub fn seed(&mut self, trip: Duration) {
        if self.srtt.is_zero() && !trip.is_zero() {
            self.srtt = trip;
            self.variance = trip / 2;
            self.seeded = true;
        }
    }
    pub fn mark(&mut self, frame: &mut [u8]) {
        if frame[0] & 0x40 != 0
            || matches!(frame[0] & 63, 1 | 2 | 7 | 8 | 15 | 19..=24)
                && self.asked.is_none_or(|at| {
                    at.elapsed()
                        >= if self.pacer.is_some() {
                            self.srtt
                                .clamp(Duration::from_millis(2), Duration::from_millis(50))
                        } else if matches!(frame[0] & 63, 23 | 24) {
                            Duration::from_millis(20)
                        } else {
                            Duration::from_millis(50)
                        }
                })
        {
            frame[0] |= 0x40;
            self.asked = Some(Instant::now());
        }
    }
    pub fn unconfirmed_since(&mut self, confirmed: u64) -> Option<Instant> {
        // The cumulative byte count normally moves only forward. Keep the
        // older entries for late RTT reports without searching them on
        // every wakeup. Control packets may share the same byte count.
        if self.confirmed_prefix != 0
            && self.sent[self.confirmed_prefix - 1].2.sent_total() > confirmed
        {
            self.confirmed_prefix = 0;
        }
        while let Some((_, at, tag, _)) = self.sent.get(self.confirmed_prefix) {
            if tag.sent_total() > confirmed {
                return Some(*at);
            }
            self.confirmed_prefix += 1;
        }
        None
    }
    // An idle keepalive starts a new history of packet timing. Preserve
    // the delivery totals, RTT, and bandwidth for the next burst.
    pub fn rest(&mut self, now: Instant) {
        if self
            .sent
            .back()
            .is_some_and(|p| now.duration_since(p.1) > Duration::from_secs(5))
        {
            self.sent = VecDeque::new();
            self.history = History::default();
            self.confirmed_prefix = 0;
        }
    }
    pub fn was_long(&self, ctr: u64) -> bool {
        self.long.contains(&ctr)
    }
    #[cfg(test)]
    pub fn record(&mut self, counter: u64, wire: &[u8], carries: bool) {
        self.record_at(counter, wire, carries, Instant::now());
    }
    pub fn record_at(&mut self, counter: u64, wire: &[u8], carries: bool, now: Instant) {
        if wire.len() >= 600 {
            if self.long.len() >= 128 {
                self.long.pop_front();
            }
            self.long.push_back(counter);
        }
        if self.sent.len() == crate::pacing::history::WINDOW {
            self.history.release(self.sent.pop_front().unwrap().2);
            self.confirmed_prefix = self.confirmed_prefix.saturating_sub(1);
        }
        let tag = self
            .pacer
            .as_mut()
            .map(|p| {
                let tag = p.tag(if carries { wire.len() } else { 0 }, self.srtt, now);
                self.history
                    .store(tag, self.sent.iter().rev().map(|r| &r.2))
            })
            .unwrap_or_default();
        self.sent.push_back((counter, now, tag, wire.len()));
    }
    fn interval(
        &mut self,
        last: Report,
        report: Report,
        index: usize,
        now: Instant,
    ) -> (Signal, f64) {
        let n = report.counter - last.counter;
        let received = report.packets - last.packets;
        let mut span = Interval::default();
        let mut above = 0;
        let mut pushed = 0;
        // Only walk recorded packets. A jump in the remote counter does
        // not allocate or synthesize a run of missing lengths.
        let start = self.sent.partition_point(|p| p.0 <= last.counter);
        let early = last.told + self.variance;
        for &(_, at, ref tag, size) in self.sent.range(start..=index) {
            span.add(size, at <= early);
            if self.ceiling.is_some_and(|limit| size > limit) {
                above += 1;
            } else if tag.pushed {
                pushed += 1;
            }
        }
        let signal =
            self.lengths
                .classify(&span, n, received, report.bytes - last.bytes, self.late);
        let got = self.late.saturating_add(received);
        self.late = got.saturating_sub(n);
        // Deliberately over-sized probes are evidence about the MTU,
        // not congestion or a need for extra repair packets.
        let counted = n - above.min(n.saturating_sub(got));
        let missing = counted.saturating_sub(got);
        self.rates.spell(now, counted, missing);
        self.rates
            .update(now, counted, n.saturating_sub(above + pushed), received);
        self.measured_packets = self.measured_packets.saturating_add(counted);
        if counted == 0 {
            return (signal, 0.);
        }
        self.stream_loss.sample(counted as usize, missing as usize);
        let share = missing as f64 / counted as f64;
        (signal, share)
    }
    #[cfg(test)]
    fn report(&mut self, v: &[u8], now: Instant, epoch: Instant) -> Signal {
        self.report_after(v, now, epoch, false)
    }
    pub fn report_after(
        &mut self,
        v: &[u8],
        now: Instant,
        epoch: Instant,
        returned: bool,
    ) -> Signal {
        self.forward_delay = Duration::ZERO;
        if !matches!(v.len(), 37 | 53) || v[0] != v[1] & 127 {
            return Signal::default();
        }
        let field = |i| u64::from_be_bytes(v[i..i + 8].try_into().unwrap());
        let counter = field(1);
        if let Some(last) = &mut self.previous
            && last.counter == counter
        {
            // Repeating the high counter cannot yield a second RTT sample.
            // More received bytes may nevertheless fill an earlier hole.
            if field(9) > last.packets && field(17) >= last.bytes {
                if returned {
                    // A late arrival can be the first sign of recovery.
                    // It starts a new count without releasing any flight.
                    self.rates.update(now, 0, 0, 0);
                    if let Some(pacer) = &mut self.pacer {
                        pacer.resume_late(field(9), field(17));
                    }
                } else {
                    let late = field(9) - last.packets;
                    self.late = self.late.saturating_add(late);
                    self.rates.late(late);
                }
                last.packets = field(9);
                last.bytes = field(17);
                self.last_answer = Some(now);
            }
            return Signal::default();
        }
        let hold = u32::from_be_bytes(v[33..37].try_into().unwrap());
        if hold == u32::MAX {
            return Signal::default();
        }
        let Ok(index) = self.sent.binary_search_by_key(&counter, |entry| entry.0) else {
            return Signal::default();
        };
        let (_, at, ref stamp, size) = self.sent[index];
        let tag = self.history.get(stamp);
        let receive = u64::from_be_bytes(v[25..33].try_into().unwrap());
        let difference = i128::from(receive) * 1000 - at.duration_since(epoch).as_nanos() as i128;
        let sample = now
            .duration_since(at)
            .saturating_sub(Duration::from_micros(hold.into()))
            .max(Duration::from_micros(1));
        if self.srtt.is_zero() || self.seeded {
            self.seeded = false;
            self.srtt = sample;
            self.minimum = sample;
            self.variance = sample / 2;
        } else {
            self.minimum = self.minimum.min(sample);
            self.variance = (self.variance * 3 + self.srtt.abs_diff(sample)) / 4;
            self.srtt = (self.srtt * 7 + sample) / 8;
        }
        // This observation is also needed by sliding FEC when the
        // host has not requested a congestion controller.
        let floor = self.delivery_floor.add(now, difference);
        self.forward_delay =
            Duration::from_nanos((difference - floor).min(i128::from(u64::MAX)) as u64);
        self.direction.sample(
            now,
            self.last_answer,
            self.srtt,
            difference.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
        );
        self.last_answer = Some(now);
        let mut signal = Signal::default();
        let mut share = None;
        let mark = Report {
            counter,
            packets: field(9),
            bytes: field(17),
            told: at + Duration::from_micros(hold.into()),
        };
        let last = self.previous.unwrap_or(Report {
            counter: counter & !((1u64 << 56) - 1),
            packets: 0,
            bytes: 0,
            told: epoch,
        });
        if counter > last.counter && mark.packets >= last.packets && mark.bytes >= last.bytes {
            if returned && self.previous.is_some() {
                // The first fresh counter after silence releases the old
                // flight. It starts the next loss and length interval.
                self.rates.update(now, 0, 0, 0);
                if let Some(pacer) = &mut self.pacer {
                    pacer.resume_reports(tag);
                }
            } else {
                let (s, fraction) = self.interval(last, mark, index, now);
                signal = s;
                share = Some(fraction);
            }
            self.previous = Some(mark);
        } else if self.previous.is_none() {
            self.previous = Some(mark);
        }
        self.history.release(self.sent.remove(index).unwrap().2);
        if index < self.confirmed_prefix {
            self.confirmed_prefix -= 1;
        }
        signal.delivered = size;
        if let Some(pacer) = &mut self.pacer {
            pacer.report(tag, v, at, now, sample, share);
        }
        signal
    }
}

#[test]
fn held_time_and_duplicate_reports() {
    let mut p = Path::default();
    let at = Instant::now();
    let mut v = [0; 37];
    v[33..].copy_from_slice(&2000u32.to_be_bytes());
    p.sent.push_back((0, at, Default::default(), 1200));
    p.report(&v, at + Duration::from_millis(22), at);
    p.report(&v, at + Duration::from_secs(1), at);
    assert_eq!(p.srtt, Duration::from_millis(20));
    p.sent.push_back((1, at, Default::default(), 1200));
    v[8] = 1;
    p.report(&v, at + Duration::from_millis(38), at);
    assert_eq!(p.srtt, Duration::from_millis(22));
    assert_eq!(p.variance, Duration::from_micros(11500));
    assert_eq!(p.minimum, Duration::from_millis(20));
}

#[test]
fn flight_cursor_tracks_reports_eviction_and_rest() {
    let start = Instant::now();
    let mut p = Path {
        pacer: Some(Default::default()),
        ..Default::default()
    };
    for i in 1_u64..=4097 {
        let at = start + Duration::from_micros(i * 100);
        p.record_at(i, &[0; 100], !i.is_multiple_of(3), at);
        if i > 24 && i.is_multiple_of(4) {
            // Remove entries on both sides of the confirmed frontier.
            let id = i - if i.is_multiple_of(8) { 2 } else { 22 };
            let mut ack = [0; 37];
            for (k, value) in [id, i, i * 100, i * 100 + 50].iter().enumerate() {
                ack[1 + k * 8..9 + k * 8].copy_from_slice(&value.to_be_bytes());
            }
            p.report(&ack, at, start);
        }
        let floor = (i - i / 3).saturating_sub(8) * 100;
        if i.is_multiple_of(79) {
            assert_eq!(p.unconfirmed_since(u64::MAX), None);
        }
        let expected = p
            .sent
            .iter()
            .find(|s| s.2.sent_total() > floor)
            .map(|s| s.1);
        assert_eq!(p.unconfirmed_since(floor), expected);
    }
    assert_eq!(p.sent.len(), 2048);
    assert!(p.history.reserved() <= 2048);
    p.rest(start + Duration::from_secs(6));
    assert_eq!(p.history.reserved(), 0);
    assert_eq!(p.unconfirmed_since(0), None);
    let next = start + Duration::from_secs(7);
    p.record_at(4098, &[0; 100], true, next);
    assert_eq!(p.unconfirmed_since(0), Some(next));
}

#[test]
fn stream_flight_trace() {
    let mut p = Path {
        pacer: Some(Default::default()),
        ..Default::default()
    };
    let start = Instant::now();
    let mut sizes = vec![0_u64];
    for i in 1_u64..=512 {
        let at = start + Duration::from_micros(i * 100);
        let n = if i % 5 < 2 { 72 } else { 1000 + i % 390 };
        let tag = p
            .pacer
            .as_mut()
            .unwrap()
            .tag(if i % 5 < 2 { 0 } else { n as usize }, p.srtt, at);
        let stamp = p.history.store(tag, p.sent.iter().rev().map(|r| &r.2));
        p.sent.push_back((i, at, stamp, n as usize));
        sizes.push(sizes.last().unwrap() + n);
        if i >= 16 && i % 4 == 0 {
            let mut ack = [0_u8; 37];
            let id = i - 9;
            for (k, value) in [id, id, sizes[id as usize], id * 100 + 500]
                .iter()
                .enumerate()
            {
                ack[1 + k * 8..9 + k * 8].copy_from_slice(&value.to_be_bytes());
            }
            p.report(&ack, at, start);
        }
        let (sum, bytes) = p.pacer.as_ref().unwrap().flight();
        let since = p
            .unconfirmed_since(sum)
            .map_or(0, |at| at.duration_since(start).as_micros());
        println!("flight {i} {bytes} {since}");
    }
}

#[test]
fn known_oversize_loss_and_extra_deliveries_are_not_congestion() {
    let mut p = Path {
        ceiling: Some(1100),
        ..Default::default()
    };
    let at = Instant::now();
    let mut count = 0_u64;
    let mut bytes = 0_u64;
    let mut send = |p: &mut Path, counter: u64, size: usize, got: u64, delivered: u64| {
        let sent = at + Duration::from_millis(counter * 10);
        p.sent.push_back((counter, sent, Default::default(), size));
        if got > 0 {
            let mut ack = [0; 37];
            count += got;
            bytes += delivered;
            for (k, value) in [counter, count, bytes, 10000 * counter + 1000]
                .iter()
                .enumerate()
            {
                ack[1 + k * 8..9 + k * 8].copy_from_slice(&value.to_be_bytes());
            }
            p.report(&ack, sent + Duration::from_millis(2), at);
        }
    };
    send(&mut p, 1, 64, 1, 64);
    send(&mut p, 2, 1400, 0, 0);
    send(&mut p, 3, 1000, 1, 1000);
    assert_eq!(p.measured_packets, 2);
    assert_eq!(p.stream_loss.share, 0.);
    send(&mut p, 4, 1100, 2, 2500);
    assert_eq!(p.late, 1);
    assert_eq!(p.lengths.passed, 1400);
    send(&mut p, 5, 1000, 0, 0);
    send(&mut p, 6, 1000, 1, 1000);
    assert_eq!(p.late, 0);
    assert_eq!(p.stream_loss.share, 0.);
    send(&mut p, 7, 1000, 0, 0);
    send(&mut p, 8, 1000, 1, 1000);
    assert!(p.stream_loss.share > 0.);
}

#[test]
fn rtt_trace() {
    for delay in [0, 50, 500, 1000, 5000, 25000, 300000, 1500000] {
        let start = Instant::now();
        let mut p = Path::default();
        p.seed(Duration::from_micros(delay));
        let rate = crate::controller::Controller::default().rate(p.srtt);
        println!(
            "seed {delay} {} {} {} {rate:.3}",
            p.srtt.as_nanos(),
            p.variance.as_nanos(),
            p.minimum.as_nanos()
        );
        let mut now = start + Duration::from_secs(1);
        for n in 1_u64..=128 {
            if n % 31 == 0 {
                now += Duration::from_secs(3)
            }
            now += Duration::from_micros(1300 + n * 5);
            let tx = now - Duration::from_micros(40000 + n * 47 % 10300);
            let recv = tx.duration_since(start).as_micros() as u64 + n * 331 % 12000 - 5000;
            p.sent.push_back((n, tx, Default::default(), 1200));
            let mut v = [0; 37];
            for (i, x) in [n, n, 1200 * n, recv].into_iter().enumerate() {
                v[i * 8 + 1..i * 8 + 9].copy_from_slice(&x.to_be_bytes());
            }
            v[33..].copy_from_slice(&((n * 199 % 32000) as u32).to_be_bytes());
            p.report(&v, now, start);
            if n % 13 == 0 {
                p.seed(Duration::from_millis(350));
            }
            println!(
                "measured {delay} {n} {} {} {} {}",
                p.srtt.as_nanos(),
                p.variance.as_nanos(),
                p.direction.mean,
                p.direction.limits().unwrap().0
            );
        }
    }
}

#[test]
fn idle_keepalive_releases_only_the_old_packet_history() {
    let mut path = Path {
        minimum: Duration::from_millis(23),
        ..Default::default()
    };
    path.record(1, &[0; 46], false);
    let at = path.sent.back().unwrap().1;
    let threshold = at + Duration::from_secs(5);
    path.rest(threshold);
    assert_eq!(path.sent.len(), 1);
    path.rest(threshold + Duration::from_nanos(1));
    assert_eq!(path.sent.capacity(), 0);
    assert_eq!(path.minimum, Duration::from_millis(23));
}
