//! Optional per-session byte pacing. Deadlines are polled by the socket loop.
pub(crate) mod history;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use crate::controller::{Controller, Estimate, Low, Origin, ResumeStatus, Sample};
#[derive(Clone, Copy, Default)]
struct Report {
    bytes: u64,
    received: u64,
    packets: u64,

    sum: u64,
    sent: Option<Instant>,
    trial_bytes: u64,
    number: u64,
}
// A send only needs these two fields from the last delivery report.
// Packet and byte counters for the flight remain specific to each send.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Reference {
    sent: Option<Instant>,
    bytes: u64,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tag {
    pub pushed: bool,
    prior: Reference,
    sum: u64,
    limited: bool,
    origin: Origin,
    trial_bytes: u64,
    number: u64,
    clocked: bool,
    receive_origin: i128,
}
#[derive(Default)]
pub(crate) struct Pacer {
    model: Controller,
    epoch: Option<Instant>,
    last_payload: Option<Instant>,
    one_way: Low<i128>,
    baseline: Report,
    sent: u64,
    number: u64,
    trial_bytes: u64,
    phases: VecDeque<(u64, Origin)>,
    offset: Option<i128>,
    forward_queue: Duration,
    anchor: Option<Tag>,
    limited_until: Option<u64>,
    offered: bool,
    confirmed: u64,
    held: Option<Instant>,
}
impl Pacer {
    pub fn resize(&mut self, limit: u16) {
        self.model.resize(limit);
    }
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
    pub fn flight(&self) -> (u64, usize) {
        (
            self.confirmed,
            (self.sent - self.confirmed).min(usize::MAX as u64) as usize,
        )
    }
    pub fn bdp(&self) -> usize {
        self.model.bdp() as usize
    }
    pub fn path_action(&mut self, action: crate::streams::lane::Action, now: Instant) {
        use crate::streams::lane::Action;
        self.model.pause_probe(match action {
            Action::Hold(d) => Some(now + d),
            _ => None,
        });
        match action {
            Action::Seek => self.model.seek(now, false),
            Action::Reach => self.model.seek(now, true),
            _ => {}
        }
    }
    pub fn stream_view(
        &self,
        id: usize,
        path: &crate::path::Path,
        policy: crate::streams::policy::Policy,
        overhead: usize,
    ) -> crate::streams::lane::View {
        crate::streams::lane::View {
            stale: false,
            id,
            budget: self.stream_budget(path.srtt, path.variance, overhead),
            policy,
            bandwidth: self.bandwidth(),
            own_loss: path.rates.arrival_loss(),
            filled: self.model.filled(),
            steady: self.model.steady(),
            sought: self.sought(),
            capped: self.knee().is_some(),
            min_rtt: self.model.min_rtt(),
            low: path.direction.limits().map_or(0, |v| v.0),
            out: path.direction.mean,
            heard: path.last_answer,
            delivered: self.baseline.bytes,
            receiver_at: self.baseline.received,
            keep: self.model.keep(),
            stood: self.model.stood(),
            queue: self.forward_queue,
        }
    }
    pub fn filling(&self) -> bool {
        self.offered
            && self.limited_until.is_none()
            && !self.model.filled()
            && self.sent > self.confirmed
    }
    pub fn estimate(&self, loss: f64) -> Option<Estimate> {
        self.model.estimate(loss)
    }
    pub fn seed_resume(&mut self, trip: Duration) {
        self.model.seed_resume(trip);
    }
    pub fn resume(&mut self, hint: Estimate) {
        self.model.remember(hint);
    }
    pub fn status(&self) -> ResumeStatus {
        self.model.resume_status()
    }
    pub fn sought(&self) -> Option<Instant> {
        self.model.sought()
    }
    pub fn knee(&self) -> Option<f64> {
        self.model.knee()
    }
    pub fn phase(&self) -> crate::controller::Mode {
        self.model.phase()
    }
    pub fn random_loss(&self) -> Option<f64> {
        self.model.random_loss()
    }
    pub fn sustained(&self) -> f64 {
        self.model.sustained()
    }
    pub fn bandwidth(&self) -> f64 {
        self.model.bandwidth()
    }
    pub fn window(&self) -> u64 {
        self.model.window()
    }
    fn limit_for(&self, waiting: usize) -> u64 {
        self.baseline
            .bytes
            .saturating_add(self.sent - self.confirmed)
            .saturating_add(waiting as u64)
            .saturating_add(1)
    }
    pub fn application_limited(&self) -> bool {
        self.limited_until.is_some()
    }
    pub fn pacing_margin(&self) -> Duration {
        self.model.keep()
    }
    pub fn gap(&mut self, elapsed: Duration) {
        self.model.gap(elapsed);
    }
    pub fn dry(&mut self) {
        self.limited_until = Some(self.limit_for(0));
    }
    pub fn held(&mut self, now: Instant) {
        self.held = Some(now);
        self.limited_until = None;
    }
    // For ordinary UDP, the next application datagram has unknown size.
    // Distinguish a sender with no work from one held back by pacing or
    // by an existing forward queue.
    pub fn datagram_offer(&mut self, srtt: Duration, now: Instant) {
        self.offered = true;
        let trip = if srtt.is_zero() {
            Duration::from_millis(300)
        } else {
            srtt
        };
        let held = self
            .held
            .is_some_and(|at| now.saturating_duration_since(at) < trip);
        self.model.datagram_offer(now, held);
        let min = self.model.min_rtt();
        if held || min.is_zero() || self.forward_queue > min / 4 + Duration::from_millis(2) {
            self.limited_until = None;
        } else {
            self.limited_until = Some(self.limited_until.unwrap_or(0).max(self.limit_for(0)));
        }
    }
    pub fn offer(&mut self, waiting: usize, now: Instant) -> bool {
        self.offered = true;
        self.model.offer(now, waiting);
        let flight = self.sent - self.confirmed;
        if self.model.short_offer(flight, waiting as u64) {
            let until = self.limit_for(waiting);
            self.limited_until = Some(self.limited_until.unwrap_or_default().max(until));
        }
        self.limited_until.is_some()
    }
    pub fn tag(&mut self, bytes: usize, srtt: Duration, now: Instant) -> Tag {
        let epoch = *self.epoch.get_or_insert(now);
        let idle = self.sent == self.confirmed;
        let paused = self.model.paused(now);
        let pushed = paused
            || self.offered
                && self.limited_until.is_none()
                && !idle
                && self.model.probing_capacity();
        self.sent += bytes as u64;
        self.number += 1;
        let limited = bytes == 0
            || paused
            || self.model.probing_rtt()
            || if self.offered {
                self.limited_until.is_some()
            } else {
                !srtt.is_zero()
                    && self.held.is_none_or(|t| now.duration_since(t) >= srtt)
                    && self.sent - self.confirmed < self.model.window()
            };
        let mut origin = if bytes == 0 {
            self.model.filler()
        } else {
            if self.model.trial_packet(bytes as u64) {
                self.trial_bytes += bytes as u64;
            }
            let phase = self.model.origin(limited);
            let previous = self.last_payload.replace(now);
            // A short write can still burst at capacity. Do not treat
            // losses inside that burst as evidence of random path loss.
            if limited
                && !idle
                && phase.below_capacity()
                && previous.is_some_and(|at| {
                    now.saturating_duration_since(at).as_nanos() as f64 * self.model.rate(srtt)
                        < 2. * bytes as f64 * 1e9
                })
            {
                Origin::default()
            } else {
                phase
            }
        };
        if paused {
            origin = Origin::default();
        }
        // Reuse the send and delivery clocks for an unchanged run. A
        // different traffic classification starts from the most recent
        // delivery report, even before the first report comes back.
        let (prior, clocked, receive_origin) = if !idle
            && let Some(last) = self.anchor
            && (last.limited, last.pushed, last.origin) == (limited, pushed, origin)
        {
            (last.prior, last.clocked, last.receive_origin)
        } else {
            let mut prior = Reference {
                sent: self.baseline.sent,
                bytes: self.baseline.bytes,
            };
            if idle {
                prior.sent = Some(now);
                (
                    prior,
                    self.offset.is_some(),
                    now.saturating_duration_since(epoch).as_nanos() as i128
                        + self.offset.unwrap_or_default(),
                )
            } else {
                let measured = prior.sent.is_some();
                prior.sent.get_or_insert(epoch);
                (prior, measured, i128::from(self.baseline.received) * 1000)
            }
        };
        let tag = Tag {
            pushed,
            prior,
            sum: self.sent,
            limited,
            origin,
            trial_bytes: self.trial_bytes,
            number: self.number,
            clocked,
            receive_origin,
        };
        self.anchor = Some(tag);
        if bytes == 0 {
            return tag;
        }
        if let Some((end, _)) = self.phases.back_mut().filter(|(_, o)| *o == origin) {
            *end = self.sent;
        } else {
            if self.phases.len() == 2048 {
                self.phases.pop_front();
            }
            self.phases.push_back((self.sent, origin));
        }
        tag
    }
    pub fn start_at(&mut self, epoch: Instant) {
        self.epoch.get_or_insert(epoch);
    }
    pub fn resume_late(&mut self, packets: u64, bytes: u64) {
        self.model.interrupt_resume();
        self.baseline.packets = packets;
        self.baseline.bytes = bytes;
    }
    // A silent interval has no usable breakdown by rate or path
    // condition. Preserve later unconfirmed bytes, including any suffix
    // of a phase that extends past the returning report.
    pub fn resume_reports(&mut self, tag: Tag) {
        self.model.interrupt_resume();
        self.baseline.sum = tag.sum;
        self.baseline.trial_bytes = tag.trial_bytes;
        while self.phases.front().is_some_and(|(end, _)| *end <= tag.sum) {
            self.phases.pop_front();
        }
    }
    // The report gives a count for the entire interval, not individual
    // outcomes. Split its loss share over the phases in which the bytes left.
    fn settle(&mut self, ack: Report, interval_loss: Option<f64>) {
        let last = self.baseline;
        let packets = ack.number.saturating_sub(last.number);
        if packets == 0 {
            return;
        }
        let lost = packets.saturating_sub(ack.packets.saturating_sub(last.packets));
        let share = interval_loss.unwrap_or(lost as f64 / packets as f64);
        let mut start = last.sum;
        while start < ack.sum {
            let Some(&(end, origin)) = self.phases.front() else {
                break;
            };
            let bytes = end.min(ack.sum).saturating_sub(start) as f64;
            self.model.count(origin, bytes, share * bytes);
            if end <= ack.sum {
                self.phases.pop_front();
            }
            start = end;
        }
        self.model
            .settle(ack.trial_bytes.saturating_sub(last.trial_bytes), share);
    }
    pub fn report(
        &mut self,
        tag: Tag,
        v: &[u8],
        sent: Instant,
        now: Instant,
        rtt: Duration,
        interval_loss: Option<f64>,
    ) {
        let field = |at| u64::from_be_bytes(v[at..at + 8].try_into().unwrap());
        let ack = Report {
            sum: tag.sum,
            packets: field(9),
            bytes: field(17),
            received: field(25),
            sent: Some(sent),
            trial_bytes: tag.trial_bytes,
            number: tag.number,
        };
        let last = self.baseline;
        if last.sent.is_some()
            && (ack.number <= last.number || ack.packets < last.packets || ack.bytes < last.bytes)
        {
            return;
        }
        let prior = tag.prior;
        let base = prior.sent.unwrap_or(sent);
        let elapsed = if tag.clocked {
            let delta = (i128::from(ack.received) * 1000 - tag.receive_origin)
                .clamp(0, i128::from(u64::MAX));
            sent.saturating_duration_since(base)
                .max(Duration::from_nanos(delta as u64))
        } else {
            now.duration_since(base)
        };
        let floor = match self.model.min_rtt() {
            Duration::ZERO => Duration::from_millis(1),
            d => d,
        };
        let rate = if elapsed.is_zero() {
            0.
        } else {
            ack.bytes.saturating_sub(prior.bytes) as f64 / elapsed.max(floor / 2).as_secs_f64()
        };
        if self.limited_until.is_some_and(|n| ack.bytes > n) {
            self.limited_until = None;
        }
        self.confirmed = self.confirmed.max(tag.sum);
        // The two clocks can have arbitrary origins. Only the excess
        // over the minimum offset contributes to the forward queue.
        let offset = i128::from(ack.received) * 1000
            - sent
                .duration_since(*self.epoch.get_or_insert(sent))
                .as_nanos() as i128;
        let low = self.one_way.add(now, offset);
        self.offset = Some(low);
        let excess = offset - low;
        let queue = Duration::from_nanos(excess.min(i128::from(u64::MAX)) as u64);
        self.forward_queue = queue;
        let min = self.model.min_rtt();
        let least = if min.is_zero() { rtt } else { min.min(rtt) };
        self.model
            .resume_report(least.saturating_add(queue), ack.bytes, ack.received);
        self.settle(ack, interval_loss);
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
                // Already distributed across send phases in settle().
                bytes: 0,
                missing: 0,
                origin: tag.origin,
                queue: Some(queue),
            },
        );
        self.baseline = ack;
        self.anchor = None;
    }
    pub fn udp_rate(&self, srtt: Duration) -> Option<f64> {
        (!self.model.min_rtt().is_zero()).then(|| self.model.rate(srtt))
    }
}

#[test]
fn ordinary_udp_has_no_rate_until_the_first_measurement() {
    assert_eq!(Pacer::default().udp_rate(Duration::from_millis(20)), None);
}

#[test]
fn cross_phase_feedback_settles_only_the_test_interval() {
    let start = Instant::now();
    let rtt = Duration::from_millis(40);
    let mut p = Pacer::default();
    p.resume(Estimate {
        rate: 8e6,
        rtt,
        ..Default::default()
    });
    p.offer(100000, start);
    let mut v = [0; 37];
    let tag = p.tag(1000, rtt, start);
    let mut report = |p: &mut Pacer, tag: Tag, at: Instant, packets: u64| {
        v[9..17].copy_from_slice(&packets.to_be_bytes());
        v[17..25].copy_from_slice(&(packets * 1000).to_be_bytes());
        v[25..33].copy_from_slice(
            &((at.duration_since(start).as_micros() as u64) + 20000).to_be_bytes(),
        );
        p.report(tag, &v, at, at + rtt, rtt, None);
    };
    report(&mut p, tag, start, 1);
    assert!(!p.offer(1000000, start + rtt));
    assert_eq!(p.status(), ResumeStatus::Trial);
    for _ in 0..20 {
        p.tag(1000, rtt, start + rtt);
    }
    p.offer(0, start + rtt * 2);
    assert_eq!(p.status(), ResumeStatus::Validating);
    let mixed = p.tag(1000, rtt, start + rtt * 2);
    assert!(mixed.limited);
    report(&mut p, mixed, start + rtt * 2, 21);
    assert_eq!(p.status(), ResumeStatus::Validated);
    assert!(p.phases.is_empty());
    assert_eq!(p.confirmed, 22_000);
    // After a long idle, the interval begins at the first new send.
    let later = start + Duration::from_secs(5);
    p.tag(1000, rtt, later);
    let next = p.tag(1000, rtt, later + Duration::from_millis(2));
    assert_eq!(next.prior.sent, Some(later));
    assert!(next.clocked);
}

#[test]
fn capacity_probe_does_not_taint_path_quality() {
    let t = Instant::now();
    let rtt = Duration::from_millis(10);
    let mut p = Pacer::default();
    assert!(!p.offer(200000, t));
    assert!(!p.tag(1000, rtt, t).pushed);
    assert!(p.tag(1000, rtt, t).pushed);
    assert!(p.offer(10, t));
    assert!(!p.tag(1000, rtt, t).pushed);
    p.path_action(crate::streams::lane::Action::Hold(rtt), t);
    assert!(p.tag(1000, rtt, t).pushed);
    assert!(!p.tag(1000, rtt, t + rtt).pushed);
}

#[test]
fn supply_trace() {
    let t = Instant::now();
    let mut clock = Pacer::default();
    for i in 0..512u64 {
        let mut p = Pacer::default();
        let rtt = Duration::from_millis(40);
        if i % 4 != 0 {
            p.model.observe(
                t,
                Sample {
                    sent: t - rtt,
                    prior: 0,
                    delivered: 1200,
                    inflight: 0,
                    rate: 1e6,
                    rtt,
                    limited: true,
                    bytes: 1200,
                    missing: 0,
                    origin: Origin::default(),
                    queue: None,
                },
            );
        }
        p.baseline.bytes = i * 1783;
        p.confirmed = i * 117;
        p.sent = p.confirmed + i * 311 % 65537;
        p.forward_queue = Duration::from_micros([0, 7000, 12000, 12001, 31000][i as usize % 5]);
        let trip = if i % 13 == 0 { Duration::ZERO } else { rtt };
        if i % 11 != 0 {
            p.held(t);
        }
        let at = t + Duration::from_millis(i * 137 % 407);
        p.datagram_offer(trip, at);
        let offered = p.limited_until.unwrap_or(0);
        p.dry();
        println!("supply {i} {offered} {}", p.limited_until.unwrap());
        clock.gap(Duration::from_nanos(1 + i * 739283 % 4900000));
        println!("margin {i} {}", clock.pacing_margin().as_nanos());
    }
}

#[test]
fn held_and_dry_have_distinct_delivery_tags() {
    let t = Instant::now();
    let trip = Duration::from_millis(20);
    let mut p = Pacer::default();
    p.offer(10000, t);
    p.dry();
    assert!(p.tag(100, trip, t).limited);
    p.held(t);
    assert!(!p.tag(100, trip, t).limited);
}

#[cfg(test)]
mod feedback;

#[cfg(test)]
mod timing;
