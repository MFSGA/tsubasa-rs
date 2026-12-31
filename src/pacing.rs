//! Optional per-session byte pacing. Deadlines are polled by the socket loop.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use crate::controller::{Controller, Low, Origin, Sample};
#[derive(Clone, Copy, Default)]
struct Report {
    bytes: u64,
    received: u64,
    packets: u64,
    counter: u64,
    sum: u64,
    sent: Option<Instant>,
}
#[derive(Clone, Copy, Default)]
pub(crate) struct Tag {
    prior: Report,
    sum: u64,
    limited: bool,
    origin: Origin,
}
#[derive(Default)]
pub(crate) struct Pacer {
    model: Controller,
    epoch: Option<Instant>,
    one_way: Low<i128>,
    baseline: Report,
    sent: u64,
    confirmed: u64,
    held: Option<Instant>,
    next: Option<Instant>,
    queue: VecDeque<(Instant, u32, Vec<u8>)>,
}
impl Pacer {
    pub fn stream_budget(
        &self,
        srtt: Duration,
        variation: Duration,
        overhead: usize,
    ) -> crate::streams::SendBudget {
        crate::streams::SendBudget {
            window: self.model.window() as usize,
            bytes_per_second: self.model.rate(srtt),
            overhead,
            srtt,
            variation,
            probing_rtt: self.model.probing_rtt(),
        }
    }
    pub fn bdp(&self) -> usize {
        self.model.bdp() as usize
    }
    pub fn tag(&mut self, bytes: usize, srtt: Duration, now: Instant) -> Tag {
        self.sent += bytes as u64;
        let limited = !srtt.is_zero()
            && self.queue.is_empty()
            && self.held.is_none_or(|t| now.duration_since(t) >= srtt)
            && self.sent - self.confirmed < self.model.window();
        Tag {
            prior: self.baseline,
            sum: self.sent,
            limited,
            origin: self.model.origin(limited),
        }
    }
    pub fn report(&mut self, tag: Tag, v: &[u8], sent: Instant, now: Instant, rtt: Duration) {
        let field = |at| u64::from_be_bytes(v[at..at + 8].try_into().unwrap());
        let ack = Report {
            counter: field(1),
            sum: tag.sum,
            packets: field(9),
            bytes: field(17),
            received: field(25),
            sent: Some(sent),
        };
        let last = self.baseline;
        if last.sent.is_some()
            && (ack.counter <= last.counter || ack.packets < last.packets || ack.bytes < last.bytes)
        {
            return;
        }
        let prior = tag.prior;
        let elapsed = if let Some(at) = prior.sent {
            sent.duration_since(at).max(Duration::from_micros(
                ack.received.saturating_sub(prior.received),
            ))
        } else {
            now.duration_since(sent)
        };
        let rate = ack.bytes.saturating_sub(prior.bytes) as f64
            / elapsed
                .max(rtt / 2)
                .max(Duration::from_micros(1))
                .as_secs_f64();
        self.confirmed = self.confirmed.max(tag.sum);
        // The two clocks can have arbitrary origins. Only the excess
        // over the minimum offset contributes to the forward queue.
        let offset = i128::from(ack.received) * 1000
            - sent
                .duration_since(*self.epoch.get_or_insert(sent))
                .as_nanos() as i128;
        let excess = offset - self.one_way.add(now, offset);
        let queue = Duration::from_nanos(excess.min(i128::from(u64::MAX)) as u64);
        let delivered = ack.bytes.saturating_sub(last.bytes);
        let sent_bytes = tag.sum.saturating_sub(last.sum);
        self.model.observe(
            now,
            Sample {
                sent,
                prior: prior.bytes,
                delivered: ack.bytes,
                rate,
                rtt,
                inflight: self.sent - self.confirmed,
                limited: tag.limited,
                bytes: sent_bytes,
                missing: sent_bytes.saturating_sub(delivered),
                origin: tag.origin,
                queue: Some(queue),
            },
        );
        self.baseline = ack;
    }
    pub fn enqueue(&mut self, seq: u32, data: &[u8], srtt: Duration, now: Instant) {
        let rate = self.model.rate(srtt);
        let cost = Duration::from_secs_f64(data.len() as f64 / rate);
        let credit =
            Duration::from_secs_f64((0.002 * rate).min(65536.).max(data.len() as f64) / rate);
        let start = self
            .next
            .unwrap_or(now)
            .max(now.checked_sub(credit).unwrap_or(now));
        let due = start + cost;
        if due > now {
            self.held = Some(now)
        }
        if self.queue.len() < 256 && due.saturating_duration_since(now) <= Duration::from_millis(50)
        {
            self.next = Some(due);
            self.queue.push_back((due, seq, data.to_vec()));
        }
    }
    pub fn pending(&self) -> Option<Instant> {
        self.queue.front().map(|entry| entry.0)
    }
    pub fn ready(&mut self, now: Instant) -> Option<(u32, Vec<u8>)> {
        if self.queue.front()?.0 > now {
            return None;
        }
        let (at, seq, data) = self.queue.pop_front()?;
        if !self.queue.is_empty() && now > at {
            self.model.gap(now - at);
        }
        Some((seq, data))
    }
}
#[test]
fn paced_burst_and_rate_growth() {
    let now = Instant::now();
    let mut p = Pacer::default();
    let rtt = Duration::from_millis(100);
    for i in 0..120 {
        p.enqueue(i, &[0; 1400], rtt, now);
    }
    assert!(p.queue.len() < 120);
    assert!(p.ready(now).is_none());
    assert_eq!(p.ready(now + Duration::from_millis(2)).unwrap().0, 0);
    assert!(p.held.is_some());
}
