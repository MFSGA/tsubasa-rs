//! Per-path timing from authenticated Wire v2 reports.
mod direction;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Path {
    sent: VecDeque<(u64, Instant, crate::pacing::Tag, usize)>,
    asked: Option<Instant>,
    long: VecDeque<u64>,
    pub srtt: Duration,
    pub variance: Duration,
    pub pacer: Option<crate::pacing::Pacer>,
    pub minimum: Duration,
    pub loss: f64,
    pub samples: f64,
    pub measured_packets: u64,
    pub direction: direction::Direction,
    pub stream_loss: crate::streams::policy::Loss,
    pub passed: usize,
    previous: Option<(u64, u64)>,
    pub last_answer: Option<Instant>,
}
impl Path {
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
    pub fn unconfirmed_since(&self, confirmed: u64) -> Option<Instant> {
        let i = self
            .sent
            .partition_point(|(_, _, tag, _)| tag.sent_total() <= confirmed);
        self.sent.get(i).map(|s| s.1)
    }
    pub fn was_long(&self, ctr: u64) -> bool {
        self.long.contains(&ctr)
    }
    pub fn record(&mut self, counter: u64, wire: &[u8], carries: bool) {
        if wire.len() >= 600 {
            if self.long.len() >= 128 {
                self.long.pop_front();
            }
            self.long.push_back(counter);
        }
        if self.sent.len() == 2048 {
            self.sent.pop_front();
        }
        let now = Instant::now();
        let tag = self
            .pacer
            .as_mut()
            .map(|p| p.tag(if carries { wire.len() } else { 0 }, self.srtt, now))
            .unwrap_or_default();
        self.sent.push_back((counter, now, tag, wire.len()));
    }
    pub fn report(&mut self, v: &[u8], now: Instant, epoch: Instant) {
        if !matches!(v.len(), 37 | 53) || v[0] != v[1] & 127 {
            return;
        }
        let counter = u64::from_be_bytes(v[1..9].try_into().unwrap());
        let hold = u32::from_be_bytes(v[33..37].try_into().unwrap());
        if hold == u32::MAX {
            return;
        }
        let Some(index) = self.sent.iter().position(|(id, ..)| *id == counter) else {
            return;
        };
        let (_, at, tag, size) = self.sent.remove(index).unwrap();
        self.passed = self.passed.max(size);
        let receive = u64::from_be_bytes(v[25..33].try_into().unwrap());
        let difference = i128::from(receive) * 1000 - at.duration_since(epoch).as_nanos() as i128;
        self.direction.sample(
            now,
            self.last_answer,
            self.srtt,
            difference.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
        );
        self.last_answer = Some(now);
        let packets = u64::from_be_bytes(v[9..17].try_into().unwrap());
        if let Some((prior, got)) = self.previous
            && counter > prior
            && packets >= got
        {
            let span = counter - prior;
            self.measured_packets = self.measured_packets.saturating_add(span);
            let missing = span.saturating_sub(packets - got);
            self.stream_loss.sample(span as usize, missing as usize);
            self.samples = (self.samples + span as f64).min(512.);
            let weight = 1. - (-((span as f64) / 128.)).exp();
            self.loss += (missing as f64 / span as f64 - self.loss) * weight;
        }
        if self.previous.is_none_or(|(p, _)| counter > p) {
            self.previous = Some((counter, packets));
        }
        let sample = now
            .duration_since(at)
            .saturating_sub(Duration::from_micros(hold.into()))
            .max(Duration::from_micros(1));
        if let Some(pacer) = &mut self.pacer {
            pacer.report(tag, v, at, now, sample);
        }
        if self.srtt.is_zero() {
            self.srtt = sample;
            self.minimum = sample;
            self.variance = sample / 2;
        } else {
            self.minimum = self.minimum.min(sample);
            self.variance = (self.variance * 3 + self.srtt.abs_diff(sample)) / 4;
            self.srtt = (self.srtt * 7 + sample) / 8;
        }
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
        p.sent.push_back((i, at, tag, n as usize));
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
