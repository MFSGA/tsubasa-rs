//! Separate route quality from loss under a sender's own capacity probe.
//! Decay both populations on the report clock, including idle periods.
use super::*;
use crate::auth::PATHS;

#[derive(Default, Clone, Copy)]
struct Count {
    sent: f64,
    received: f64,
}
impl Count {
    fn loss(self) -> f64 {
        if self.sent == 0. {
            return 0.;
        }
        (1. - self.received / self.sent).clamp(0., 1.)
    }
    fn add(&mut self, weight: f64, sent: f64, received: f64) {
        self.sent = self.sent * weight + sent;
        self.received = self.received * weight + received;
    }
    fn late(&mut self, n: u64) {
        self.received += (n as f64).min((self.sent - self.received).max(0.));
    }
}

#[derive(Default, Clone)]
pub(crate) struct Rates {
    last: Option<Instant>,
    all: Count,
    own: Count,
    // No extra state on a single path. An unmarked interval equals
    // the path's own history up to the first reset for that peer.
    intervals: Option<Box<[Option<Count>; PATHS]>>,
    spells: Count,
    previous: Option<Instant>,
}
impl Rates {
    pub fn spells(&self) -> f64 {
        self.spells.loss().min(0.8)
    }
    pub(super) fn spell(&mut self, now: Instant, sent: u64, lost: u64) {
        if sent > 0 {
            let weight = self.previous.replace(now).map_or(1., |t| {
                (-now.saturating_duration_since(t).as_secs_f64() / 10.).exp()
            });
            self.spells.add(weight, sent as f64, (sent - lost) as f64);
        }
    }
    pub fn loss(&self) -> f64 {
        self.all.loss()
    }
    pub fn samples(&self) -> f64 {
        self.all.sent
    }
    pub fn selection(&self) -> (f64, f64) {
        (self.own.loss(), self.own.sent)
    }
    pub fn mark(&mut self, id: usize) {
        self.intervals.get_or_insert_with(Default::default)[id] = Some(Count::default());
    }
    pub fn since(&self, id: usize) -> (f64, f64) {
        let count = self
            .intervals
            .as_ref()
            .and_then(|a| a[id])
            .unwrap_or(self.own);
        (count.loss(), count.sent)
    }
    // Include a prior success and a prior loss until the link is known.
    pub fn arrival_loss(&self) -> f64 {
        ((self.own.sent - self.own.received + 1.) / (self.own.sent + 2.)).clamp(0., 1.)
    }
    pub(super) fn update(&mut self, now: Instant, sent: u64, own: u64, received: u64) {
        let weight = self.last.replace(now).map_or(1., |t| {
            (-now.saturating_duration_since(t).as_secs_f64() / 15.).exp()
        });
        self.all.add(weight, sent as f64, received as f64);
        let share = own as f64 * received as f64 / sent.max(1) as f64;
        self.own.add(weight, own as f64, share);
        if let Some(intervals) = &mut self.intervals {
            for count in intervals.iter_mut().flatten() {
                count.add(weight, own as f64, share);
            }
        }
    }
    pub(super) fn late(&mut self, n: u64) {
        self.all.late(n);
        self.own.late(n);
        if let Some(intervals) = &mut self.intervals {
            for count in intervals.iter_mut().flatten() {
                count.late(n);
            }
        }
    }
    #[cfg(test)]
    pub fn set(&mut self, sent: u64, lost: u64) {
        *self = Self::default();
        self.update(Instant::now(), sent, sent, sent - lost);
    }
}

#[test]
fn loss_trace() {
    let start = Instant::now();
    let mut p = Path::default();
    let mut pn = 0;
    let mut delivered = 0;
    let mut now = start;
    for n in 1u64..=768 {
        now += Duration::from_micros(430 + n * 1163 % 41000);
        if n % 77 == 0 {
            now += Duration::from_secs(23);
        }
        if n.is_multiple_of(7) {
            p.rates.mark((n * 7 % 16) as usize);
        }
        let num = if n % 17 == 0 { 0 } else { 1 + n * 7 % 31 };
        let extra = if num == 0 { 1 } else { 0 };
        for i in 0..num {
            pn += 1;
            let tag = crate::pacing::history::Stamp::tested((pn * 9 + n) % 7 < 2);
            p.sent
                .push_back((pn, now - Duration::from_micros(100 + i), tag, 1200));
        }
        delivered += extra + num - (num * (n % 19) / 53);
        let mut v = [0; 37];
        for (i, x) in [
            pn,
            delivered,
            1200 * delivered,
            now.duration_since(start).as_micros() as u64,
        ]
        .into_iter()
        .enumerate()
        {
            v[1 + 8 * i..9 + 8 * i].copy_from_slice(&x.to_be_bytes());
        }
        p.report(&v, now, start);
        let (loss, samples) = p.rates.selection();
        println!(
            "route {n} {:.6} {:.6} {loss:.6} {samples:.6} {:.6} {} {}",
            p.rates.loss(),
            p.rates.samples(),
            p.rates.arrival_loss(),
            p.stream_loss.total,
            p.stream_loss.missing
        );
        for id in 0..16 {
            let (part, weight) = p.rates.since(id);
            println!("since {n} {id} {part:.6} {weight:.6}");
        }
    }
}

#[test]
fn selective_loss_separates_probe_traffic_and_credits_reordering() {
    let t = Instant::now();
    let mut rates = Rates::default();
    rates.update(t, 100, 100, 100);
    rates.update(t, 100, 0, 50);
    assert_eq!(rates.selection(), (0., 100.));
    assert_eq!(rates.loss(), 0.25);
    rates.late(60);
    assert_eq!(rates.loss(), 0.);
    assert_eq!(rates.selection(), (0., 100.));
    rates.update(t + Duration::from_secs(60), 10, 10, 9);
    assert!(rates.selection().1 < 12.);
    assert!(rates.selection().0 > 0.08);
}
