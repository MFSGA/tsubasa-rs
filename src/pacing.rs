//! Optional per-session byte pacing. Deadlines are polled by the socket loop.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Pacer {
    baseline: Option<(u64, u64, Instant)>,
    rates: VecDeque<f64>,
    peak: f64,
    flat: u8,
    filled: bool,
    next: Option<Instant>,
    queue: VecDeque<(Instant, u32, Vec<u8>)>,
}
impl Pacer {
    pub fn report(&mut self, bytes: u64, received: u64, sent: Instant) {
        if let Some((old, time, start)) = self.baseline {
            if bytes <= old || received <= time || sent <= start {
                return;
            }
            let elapsed = sent
                .duration_since(start)
                .max(Duration::from_micros(received - time));
            let rate = (bytes - old) as f64 / elapsed.as_secs_f64();
            if self.rates.len() == 10 {
                self.rates.pop_front();
            }
            self.rates.push_back(rate);
            if rate >= self.peak * 1.25 {
                self.peak = rate;
                self.flat = 0
            } else {
                self.flat = self.flat.saturating_add(1);
                self.filled |= self.flat >= 3;
            }
        }
        self.baseline = Some((bytes, received, sent));
    }
    fn rate(&self, srtt: Duration) -> f64 {
        let rtt = if srtt.is_zero() {
            0.3
        } else {
            srtt.as_secs_f64()
        };
        let bandwidth = self.rates.iter().copied().fold(0., f64::max) * 0.988;
        if self.filled {
            bandwidth.max(4. * 1452. / rtt)
        } else {
            2.885 * bandwidth.max(32. * 1452. / rtt)
        }
    }
    pub fn enqueue(&mut self, seq: u32, data: &[u8], srtt: Duration, now: Instant) {
        let rate = self.rate(srtt);
        let cost = Duration::from_secs_f64(data.len() as f64 / rate);
        let credit =
            Duration::from_secs_f64((0.002 * rate).min(65536.).max(data.len() as f64) / rate);
        let start = self
            .next
            .unwrap_or(now)
            .max(now.checked_sub(credit).unwrap_or(now));
        let due = start + cost;
        if self.queue.len() < 256 && due.saturating_duration_since(now) <= Duration::from_millis(50)
        {
            self.next = Some(due);
            self.queue.push_back((due, seq, data.to_vec()));
        }
    }
    pub fn ready(&mut self, now: Instant) -> Option<(u32, Vec<u8>)> {
        if self.queue.front()?.0 > now {
            return None;
        }
        self.queue.pop_front().map(|(_, seq, data)| (seq, data))
    }
}
#[test]
fn paced_burst_and_rate_growth() {
    let now = Instant::now();
    let mut p = Pacer::default();
    let rtt = Duration::from_millis(100);
    let initial = p.rate(rtt);
    for i in 0..120 {
        p.enqueue(i, &[0; 1400], rtt, now);
    }
    assert!(p.queue.len() < 120);
    assert!(p.ready(now).is_none());
    assert_eq!(p.ready(now + Duration::from_millis(2)).unwrap().0, 0);
    for i in 0..6 {
        p.report(i * 200000, i * 100000, now + Duration::from_millis(i * 100));
    }
    assert!(p.filled);
    assert!(p.rate(rtt) > initial);
}
