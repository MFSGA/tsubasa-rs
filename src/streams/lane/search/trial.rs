//! On alternate intervals the candidate may send on top of the
//! primary's budget. Settle each interval separately on each path.
use super::*;

#[derive(Default)]
struct Receiver {
    id: usize,
    next: usize,
    at: u64,
    delivered: u64,
}

#[derive(Default, Copy, Clone)]
struct Rate {
    total: f64,
    extra: f64,
}

pub(super) struct Trial {
    pub id: usize,
    pub start: Instant,
    pub trip: Duration,
    pub gain: Gain,
    pub borrowed: usize,
    pub high: bool,
    began: Option<Instant>,
    receivers: Vec<Receiver>,
    rates: [Rate; 16],
    pairs: usize,
}
impl Trial {
    pub fn start(id: usize, start: Instant) -> Self {
        Self {
            id,
            start,
            trip: Duration::ZERO,
            gain: Gain::default(),
            borrowed: 0,
            high: false,
            began: None,
            receivers: Vec::new(),
            rates: Default::default(),
            pairs: 0,
        }
    }
    pub fn running(&self) -> bool {
        self.began.is_some()
    }
    pub fn reset(&mut self) {
        self.began = None;
        self.high = false;
    }

    // Preserve completed pairs and the amount to repay if a change in
    // the main path's queue makes us abandon a partial measurement.
    pub fn begin(&mut self, views: &[View], main: View, peers: &[Track; PATHS], now: Instant) {
        self.receivers.clear();
        self.rates.fill(Rate::default());
        self.began = Some(now);
        self.high = false;
        self.trip = TRIP;
        self.pairs = 0;
        for path in views {
            if path.id == main.id || path.id == self.id || peers[path.id].helps {
                self.receivers.push(Receiver {
                    id: path.id,
                    ..Default::default()
                });
                self.trip = self.trip.max(path.min_rtt);
            }
        }
    }

    pub fn observe(&mut self, views: &[View], clock: &Clock, now: Instant) {
        let Some(start) = self.began else { return };
        self.high = now.duration_since(start).as_nanos() / self.trip.as_nanos() % 2 == 1;
        let mut complete = self.rates.len();
        for r in &mut self.receivers {
            let Some(view) = views.iter().find(|p| p.id == r.id) else {
                self.reset();
                return;
            };
            let since = clock.ticks[r.id].since();
            while r.next <= self.rates.len() {
                let end = start + self.trip * r.next as u32;
                // An old unconfirmed datagram leaves this window open.
                // Other paths can advance their own observations meanwhile.
                if now < end || since.is_some_and(|first| first < end) {
                    break;
                }
                if r.next != 0 && view.receiver_at > r.at {
                    let elapsed = (view.receiver_at - r.at) as f64 / 1e6;
                    let rate = view.delivered.saturating_sub(r.delivered) as f64 / elapsed;
                    let interval = &mut self.rates[r.next - 1];
                    interval.total += rate;
                    if r.id == self.id {
                        interval.extra = rate;
                    }
                }
                r.delivered = view.delivered;
                r.at = view.receiver_at;
                r.next += 1;
            }
            complete = complete.min(r.next.saturating_sub(1));
        }
        while self.pairs < complete / 2 && self.gain.n < 8 {
            let low = self.rates[2 * self.pairs];
            let high = self.rates[2 * self.pairs + 1];
            self.gain.add(low.total, high.total, high.extra);
            self.pairs += 1;
        }
    }
}

#[test]
fn rounds_trace() {
    for i in 0..128 {
        let start = Instant::now() + Duration::from_secs(1);
        let mut views: Vec<_> = (0..2 + i % 2)
            .map(|j| {
                let mut p = example(j);
                p.min_rtt = Duration::from_millis((6 + (i * 13 + j * 7) % 41) as u64);
                p
            })
            .collect();
        let mut tracks: [Track; PATHS] = Default::default();
        tracks[2].helps = true;
        let mut conn = Connection::new(12, true);
        let mut t = Trial::start(1, start);
        for step in 0..96 {
            let now = start + Duration::from_millis((step * 11) as u64);
            for (j, p) in views.iter_mut().enumerate() {
                let k = i + step * (j + 2);
                let lag = (k * 3 + j * 11) % 70;
                let since =
                    (!k.is_multiple_of(13)).then(|| now - Duration::from_millis(lag as u64));
                conn.tunnel_flight(j, 0, 1200, since);
                if !k.is_multiple_of(5) {
                    p.delivered += (128 + ((k + 3) * 53 + j * 17) % 4217) as u64;
                    p.receiver_at += ((4 + k % 15) * 1000) as u64;
                }
            }
            if step == 0 || i % 7 == 0 && step == 23 {
                t.begin(&views, views[0], &tracks, now);
            }
            t.observe(&views, &conn.clock, now);
            let high = t.high;
            let says = t.gain.verdict().map_or(0, |b| if b { 1 } else { -1 });
            println!(
                "rounds {i} {step} {high} {} {:.1} {says}",
                t.gain.n,
                t.gain.sum + 1e-7
            );
        }
    }
}
