//! A per-path estimate for a write that can finish before the delivery
//! controller has had a full RTT to observe it. Long writes stay paced by
//! the controller. A completed sample needs reports for the entire burst.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const STEP: f64 = 1.25;
const GOOD: f64 = 1. / STEP;
const HISTORY: usize = 16;

/// Learned pacing state for short writes on one Streams path. Rates
/// are in bytes per second. A new session inherits completed samples.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BurstEstimate {
    pub rate: f64,
    pub held: bool,
    pub samples: usize,
    pub rounds_until_probe: usize,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Delivery {
    pub mss: usize,
    pub srtt: Duration,
    pub queue: Duration,
    pub bandwidth: f64,
    pub filled: bool,
    pub limited: bool,
    pub packets: u64,
    pub lost: u64,
}

struct Sample {
    rate: f64,
    loss: f64,
    bytes: usize,
}
struct Attempt {
    start: Instant,
    last: Instant,
    pace: f64,
    testing: bool,
    packets: usize,
    bytes: usize,
    tail: (usize, usize),
    settled: usize,
    lost: f64,
    queue: Option<Duration>,
    ended: bool,
}
#[derive(Default)]
pub(super) struct Bursts {
    rate: f64,
    held: bool,
    retry: f64,
    after: usize,
    good: usize,
    bad: usize,
    past: VecDeque<Sample>,
    current: Option<Attempt>,
    view: Delivery,
}
impl Bursts {
    pub fn mss(&self) -> usize {
        self.view.mss
    }
    pub fn estimate(&self) -> BurstEstimate {
        BurstEstimate {
            rate: self.rate,
            held: self.held,
            samples: self.past.len(),
            rounds_until_probe: self.after.saturating_sub(self.good),
        }
    }
    pub fn restart(&mut self) {
        self.current = None;
        self.view = Delivery::default();
    }
    pub fn active(&self) -> bool {
        self.current.as_ref().is_some_and(|b| !b.ended)
    }
    pub fn update(&mut self, v: Delivery, now: Instant, quiet: bool) {
        let prev = std::mem::replace(&mut self.view, v);
        let n = v.packets.saturating_sub(prev.packets);
        if n > 0 {
            self.receive(n, v.lost.saturating_sub(prev.lost).min(n));
        }
        self.expire(now, v.srtt, quiet);
    }
    pub fn expire(&mut self, now: Instant, trip: Duration, quiet: bool) {
        if let Some(b) = &self.current
            && !b.ended
            && (quiet || now.saturating_duration_since(b.start) > trip)
        {
            self.finish();
        }
    }
    fn begin(&mut self, pace: f64, first: f64, now: Instant) {
        let (pace, testing) = if self.rate == 0. {
            (pace.max(first), false)
        } else if self.retry > 0. {
            (self.retry, true)
        } else if !self.held {
            (pace.max(super::lane::INIT * self.rate), true)
        } else if self.good >= self.after {
            (STEP * self.rate, true)
        } else {
            (self.rate, false)
        };
        self.current = Some(Attempt {
            start: now,
            last: now,
            pace,
            testing,
            packets: 0,
            bytes: 0,
            tail: (0, 0),
            settled: 0,
            lost: 0.,
            queue: None,
            ended: false,
        });
    }
    fn record(&mut self, size: usize, member: bool, now: Instant) {
        let Some(b) = self.current.as_mut() else {
            return;
        };
        b.tail.0 += 1;
        b.tail.1 += size;
        if member {
            b.packets += b.tail.0;
            b.bytes += b.tail.1;
            b.tail = (0, 0);
            b.last = now;
        }
    }
    pub fn start(&mut self, pace: f64, first: f64, now: Instant) {
        if !self.active() {
            self.begin(pace, first, now);
        }
    }
    pub fn sent(
        &mut self,
        size: usize,
        member: bool,
        repair_from_burst: bool,
        now: Instant,
        normal: f64,
    ) -> f64 {
        if self.active() {
            self.record(size, member, now);
            self.current.as_ref().unwrap().pace
        } else if repair_from_burst && self.rate > 0. {
            self.rate
        } else if self.held && self.view.limited && !self.view.filled {
            normal.min(STEP * self.rate.max(self.view.bandwidth))
        } else {
            normal
        }
    }
    fn receive(&mut self, n: u64, lost: u64) {
        let Some(b) = self.current.as_mut() else {
            return;
        };
        if b.settled == b.packets || n == 0 {
            return;
        }
        b.queue.get_or_insert(self.view.queue);
        let used = n.min((b.packets - b.settled) as u64);
        b.settled += used as usize;
        b.lost += lost as f64 * used as f64 / n as f64;
        self.judge();
    }
    fn finish(&mut self) {
        if let Some(b) = self.current.as_mut() {
            b.ended = true;
            self.judge();
        }
    }
    fn set(&mut self, rate: f64) {
        self.rate = rate;
        self.retry = 0.;
        self.good = 0;
        self.bad = 0;
    }
    fn background(&self, s: &Sample) -> f64 {
        let (mut low, mut high) = (1.0_f64, 1.0_f64);
        for old in &self.past {
            if old.rate * STEP <= s.rate {
                low = low.min(old.loss)
            } else if old.rate >= s.rate * STEP && old.bytes >= s.bytes {
                high = high.min(old.loss)
            }
        }
        if high < 1. && s.loss >= GOOD * high {
            s.loss
        } else if low < 1. {
            low
        } else {
            0.
        }
    }
    // Size a high-confidence repair using comparable recent bursts.
    pub fn worst(&self) -> Option<f64> {
        let b = self.current.as_ref().filter(|b| !b.ended)?;
        Some(
            self.past
                .iter()
                .filter(|p| p.rate <= b.pace * super::lane::INIT)
                .map(|p| p.loss)
                .fold(0., f64::max),
        )
    }
    fn judge(&mut self) {
        if !self
            .current
            .as_ref()
            .is_some_and(|b| b.ended && b.settled >= b.packets)
        {
            return;
        }
        let b = self.current.take().unwrap();
        let v = self.view;
        if b.packets == 0
            || b.bytes as f64 * (b.packets as f64 - b.lost) / (b.packets as f64)
                < (10 * v.mss) as f64
        {
            return;
        }
        let ns = b
            .last
            .saturating_duration_since(b.start)
            .as_nanos()
            .max((b.bytes as f64 / b.pace * 1e9) as u128)
            .max(1);
        let sent = b.bytes as f64 / (ns as f64 / 1e9);
        let loss = b.lost / b.packets as f64;
        let sample = Sample {
            rate: sent,
            loss,
            bytes: b.bytes,
        };
        let own = self.background(&sample).min(0.8);
        self.past.push_back(sample);
        if self.past.len() > HISTORY {
            self.past.pop_front();
        }
        let mut grew = v
            .queue
            .saturating_sub(b.queue.unwrap_or_default())
            .as_nanos();
        if grew < (ns / 4).max(1_000_000) {
            grew = 0
        }
        let fraction = ((1. - loss) / (1. - own)).min(1.) * ns as f64 / (ns + grew) as f64;
        let arrived = (sent * fraction).max(v.bandwidth);
        let good = fraction >= GOOD;
        let brief = ns < v.srtt.as_nanos() / 32;
        if good && sent < GOOD * b.pace {
            return;
        }
        if good {
            self.bad = 0;
        } else {
            self.bad += 1;
        }
        if !self.held {
            if good {
                self.retry = 0.;
                if !brief {
                    self.rate = arrived
                } else if self.rate == 0. {
                    self.rate = arrived / super::lane::INIT
                }
            } else if self.bad < 2 {
                self.retry = b.pace;
            } else {
                self.held = true;
                self.after = 1;
                self.set(arrived);
            }
        } else if b.testing {
            if good && arrived > self.rate * (1. + STEP) / 2. {
                self.after = 1;
                self.set(arrived);
            } else {
                self.after = (self.after * 2).min(64);
                self.good = 0;
                self.bad = 0;
            }
        } else if self.bad > 2 || self.bad > 1 && self.good == 0 {
            self.set(arrived);
        } else if good && !brief {
            self.good += 1;
        }
    }
}

#[test]
fn burst_trace() {
    for a in 0..12 {
        let mut h = Bursts::default();
        for n in 0..64 {
            let now = Instant::now();
            h.view = Delivery {
                srtt: Duration::from_millis(3 + a * 15),
                mss: 1200,
                bandwidth: (n % 5) as f64 * 90000.,
                ..Default::default()
            };
            h.begin(750000. + a as f64 * 10000., 3000000., now);
            let worst = h.worst().unwrap();
            let b = h.current.as_ref().unwrap();
            let (pace, testing) = (b.pace, b.testing);
            let packets = if n % 13 == 7 { 5 } else { 40 };
            for j in 0..packets {
                h.record(
                    1200,
                    j % 5 != 2,
                    now + Duration::from_micros(j * (a + 1) * 75),
                );
            }
            h.record(800, false, now + Duration::from_secs(1));
            let mut loss = (n % 9 + a) % 5;
            if (n / 3 + a) % 5 == 1 || n % 8 == 4 {
                loss = 9
            }
            h.receive(20, loss);
            if n % 2 == 1 {
                h.finish();
            }
            if (n + a) % 4 == 1 {
                h.view.queue = Duration::from_millis(12)
            }
            h.receive(32, loss);
            h.finish();
            println!(
                "burst {a} {n} {pace:.3} {:.3} {testing} {} {:.3} {} {} {} {worst:.6} {}",
                h.rate,
                h.held,
                h.retry,
                h.after,
                h.good,
                h.bad,
                h.past.len()
            );
        }
    }
}

#[test]
fn judge_once_after_end_and_final_delivery_in_either_order() {
    let start = Instant::now();
    let mut h = Bursts::default();
    let mut v = Delivery {
        mss: 1200,
        srtt: Duration::from_millis(30),
        ..Default::default()
    };
    for i in 0..20 {
        let now = start + Duration::from_millis(i * 70);
        h.start(1000000., 1000000., now);
        for j in 0..20 {
            h.sent(1200, true, false, now + Duration::from_millis(j), 1000000.);
        }
        v.packets += 10;
        h.update(v, now + Duration::from_millis(21), i % 2 == 0);
        let before = h.estimate();
        v.packets += 10;
        h.update(v, now + Duration::from_millis(22), false);
        h.expire(now + Duration::from_millis(31), v.srtt, false);
        let result = h.estimate();
        assert_eq!(result.samples, (before.samples + 1).min(16));
        assert!(result.rate > 0.);
        h.update(v, now + Duration::from_millis(32), true);
        assert_eq!(h.estimate(), result);
    }
    let last = h.estimate();
    h.start(1000000., 1000000., start + Duration::from_secs(2));
    h.restart();
    assert!(!h.active());
    assert_eq!(last, h.estimate());
}
