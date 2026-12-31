//! Determine whether a spare path adds capacity. Compare forward queue
//! samples at matching receiver times, then run alternating send rounds.
use super::*;
use crate::auth::PATHS;

const TRIP: Duration = Duration::from_millis(20);
const SHARE: f64 = 0.25;
const MIN_SHARE: f64 = 1. / 16.;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    #[default]
    Normal,
    Hold(Duration),
    Seek,
    Reach,
}
#[derive(Default)]
struct Track {
    samples: VecDeque<(u64, i64)>,
    seen: bool,
    alike: bool,
    helps: bool,
    pinned: Option<Instant>,
    retry: Option<Instant>,
    backoff: Duration,
    action: Action,
}

impl Track {
    fn sample(&mut self, p: View, gap: u64) -> bool {
        let t = p.receiver_at;
        if self.samples.back().is_some_and(|&(last, _)| last > t) {
            self.samples.clear();
        }
        if self.samples.back().is_some_and(|&(last, _)| t - last < gap) {
            return false;
        }
        if self.samples.len() == 128 {
            self.samples.pop_front();
        }
        self.samples.push_back((t, p.out));
        true
    }
    fn correlation(&self, other: &Self, base: Duration) -> (bool, bool) {
        if other.samples.len() < 2 {
            return (false, false);
        }
        let mut moments = [0.; 5];
        let mut n = 0.;
        let mut j = 0;
        let a0 = self.samples.back().map_or(0, |p| p.1);
        let b0 = other.samples.back().unwrap().1;
        for &(t, y) in &self.samples {
            while j + 1 < other.samples.len() && other.samples[j + 1].0 < t {
                j += 1;
            }
            if j + 1 >= other.samples.len() {
                break;
            }
            let (from, a) = other.samples[j];
            let (until, b) = other.samples[j + 1];
            if from > t || until == from {
                continue;
            }
            let weight = (t - from) as f64 / (until - from) as f64;
            let x = (a as f64 - b0 as f64 + weight * (b as f64 - a as f64)) * 1e-9;
            let y = (y as f64 - a0 as f64) * 1e-9;
            n += 1.;
            for (m, value) in moments.iter_mut().zip([x, y, x * x, y * y, x * y]) {
                *m += value;
            }
        }
        if n < 4. {
            return (false, false);
        }
        let [x, y, xx, yy, xy] = moments;
        let var_x = (xx / n - (x / n).powi(2)).max(0.);
        let var_y = (yy / n - (y / n).powi(2)).max(0.);
        let cov = xy / n - (x / n) * (y / n);
        (
            var_x.sqrt() > base.max(TRIP).as_secs_f64() * SHARE / 2.,
            4. * cov > var_x + var_y,
        )
    }
    fn fraction(&self, p: View, main: View) -> f64 {
        if !self.alike || !self.helps || p.id == main.id {
            return 1.;
        }
        let shared = p
            .stood
            .min(main.stood)
            .saturating_sub(p.stood.abs_diff(main.stood))
            .saturating_sub(p.keep);
        (1. - 4. * shared.as_secs_f64() / (p.min_rtt.as_secs_f64() + 1e-9)).clamp(MIN_SHARE, 1.)
    }
    fn defer(&mut self, now: Instant) {
        self.helps = false;
        self.pinned = None;
        self.backoff = (self.backoff * 2).clamp(Duration::from_secs(10), Duration::from_secs(600));
        self.retry = Some(now + self.backoff);
    }
}

#[derive(Default)]
struct Gain {
    n: u8,
    sum: f64,
    square: f64,
}
impl Gain {
    fn add(&mut self, before: f64, total: f64, extra: f64) {
        let delta = total - before - extra * 0.5;
        self.n += 1;
        self.sum += delta;
        self.square += delta * delta;
    }
    fn verdict(&self) -> Option<bool> {
        if self.n < 2 {
            return None;
        }
        let n = self.n as f64;
        let mean = self.sum / n;
        let band =
            ((self.square / n - mean * mean).max(0.) / (n - 1.)).sqrt() * (1. + 2. / (n - 1.));
        (mean.abs() > band).then_some(mean > 0.)
    }
}

struct Trial {
    id: usize,
    start: Instant,
    next: Option<Instant>,
    trip: Duration,
    previous: [Option<(u64, u64)>; PATHS],
    base: Option<f64>,
    gain: Gain,
    borrowed: usize,
}
impl Trial {
    fn start(id: usize, now: Instant) -> Self {
        Self {
            id,
            start: now,
            next: None,
            trip: TRIP,
            previous: [None; PATHS],
            base: None,
            gain: Gain::default(),
            borrowed: 0,
        }
    }
    fn observe(&mut self, views: &[View], main: View, peers: &[Track; PATHS], now: Instant) {
        if self.next.is_some_and(|due| now < due) {
            return;
        }
        let participants = || {
            views
                .iter()
                .filter(|p| p.id == self.id || p.id == main.id || peers[p.id].helps)
        };
        if self.next.is_some()
            && participants().any(|p| self.previous[p.id].is_some_and(|(t, _)| t >= p.receiver_at))
        {
            return;
        }
        let mut rate = 0.;
        let mut its = 0.;
        for p in participants() {
            self.trip = self.trip.max(p.min_rtt);
            if let Some((then, total)) = self.previous[p.id].replace((p.receiver_at, p.delivered))
                && p.receiver_at > then
            {
                let share =
                    p.delivered.saturating_sub(total) as f64 * 1e6 / (p.receiver_at - then) as f64;
                rate += share;
                if p.id == self.id {
                    its = share;
                }
            }
        }
        if self.next.is_some() {
            if let Some(low) = self.base.take() {
                self.gain.add(low, rate, its);
            } else {
                self.base = Some(rate);
            }
        }
        self.next = Some(now + self.trip);
    }
}

#[derive(Default)]
pub(super) struct Search {
    tracks: [Track; PATHS],
    trial: Option<Trial>,
    long: Option<Instant>,
}
impl Search {
    pub fn retire(&mut self, id: usize) {
        self.tracks[id] = Track::default();
        if self.trial.as_ref().is_some_and(|t| t.id == id) {
            self.trial = None;
        }
    }
    pub fn change(&mut self, old: Option<usize>, new: usize) {
        self.trial = None;
        let helped = std::mem::take(&mut self.tracks[new].helps);
        if let Some(id) = old {
            self.tracks[id].helps = helped;
        }
    }
    #[cfg(test)]
    pub(super) fn allow_helper(&mut self, id: usize) {
        self.tracks[id].helps = true;
    }
    pub fn uses(&self, id: usize) -> bool {
        self.tracks[id].helps || self.trial.as_ref().is_some_and(|t| t.id == id)
    }
    pub fn action(&mut self, id: usize) -> Action {
        std::mem::take(&mut self.tracks[id].action)
    }
    fn listen(&mut self, views: &[View], main: View) {
        let gap = (main.budget.srtt / 4).as_micros().max(31_250) as u64;
        let mut changed = false;
        for p in views {
            changed |= self.tracks[p.id].sample(*p, gap);
        }
        if !changed {
            return;
        }
        for p in views.iter().filter(|v| v.id != main.id) {
            (self.tracks[p.id].seen, self.tracks[p.id].alike) =
                self.tracks[p.id].correlation(&self.tracks[main.id], main.min_rtt);
        }
    }
    pub fn refresh(
        &mut self,
        views: &[View],
        main: View,
        clock: &mut Clock,
        limit: usize,
        backlog: usize,
        now: Instant,
    ) {
        let room = if limit == 0 {
            views.len()
        } else {
            limit.min(views.len())
        };
        if room <= 1 {
            self.trial = None;
            for t in &mut self.tracks {
                t.helps = false;
            }
            return;
        }
        self.listen(views, main);
        if backlog == 0 && !clock.in_flight() {
            self.long = None;
            self.trial = None;
        }
        let primary = lane(clock, &main);
        if primary.finish(backlog) > nanos(main.budget.trip()) * 3 {
            self.long.get_or_insert(now);
        }
        if self.long.is_none() {
            return;
        }
        if self
            .trial
            .as_ref()
            .is_some_and(|t| !views.iter().any(|v| v.id == t.id))
        {
            self.trial = None;
        }
        let mut used = 1;
        let mut stable = main.steady && primary.wait_for_report(now).1 == 0;
        for p in views {
            let t = &mut self.tracks[p.id];
            if !t.helps || p.id == main.id {
                continue;
            }
            if t.fraction(*p, main) > MIN_SHARE {
                t.pinned = None;
            } else if now.duration_since(*t.pinned.get_or_insert(now)) > p.budget.trip() * 8 {
                t.defer(now);
                continue;
            }
            if used >= room {
                t.helps = false;
            } else {
                used += 1;
                stable &= p.steady;
            }
        }
        if used >= room {
            self.trial = None;
            return;
        }
        let choose = |independent: bool| {
            views
                .iter()
                .filter(|v| {
                    v.id != main.id
                        && !self.tracks[v.id].helps
                        && self.tracks[v.id].retry.is_none_or(|at| now >= at)
                        && (!independent || self.tracks[v.id].seen && !self.tracks[v.id].alike)
                })
                .min_by_key(|v| v.low)
                .copied()
        };
        if let Some(p) = choose(true) {
            self.tracks[p.id].helps = true;
            self.trial = None;
            return;
        }
        if self.trial.is_none() && stable {
            // Only a complete, unsuccessful probe since the long write
            // began is evidence the main path needs help. A measured rate
            // ceiling supplies that evidence without another probe.
            if !main.capped && main.sought <= self.long {
                self.tracks[main.id].action = Action::Seek;
            } else if let Some(p) = choose(false) {
                self.trial = Some(Trial::start(p.id, now));
            }
        }
        let Some(t) = self.trial.as_mut() else { return };
        let Some(other) = views.iter().find(|p| p.id == t.id) else {
            return;
        };
        if !stable {
            t.next = None;
            t.base = None;
            t.previous.fill(None);
        } else if other.steady
            || !other.filled && other.budget.bytes_per_second >= main.bandwidth * SHARE
        {
            t.observe(views, main, &self.tracks, now);
        }
        let timeout = t.gain.n >= 8 || now.duration_since(t.start) > Duration::from_secs(5);
        let decision = t.gain.verdict().or_else(|| {
            timeout.then_some(t.gain.sum > 0. || !self.tracks[t.id].alike && other.bandwidth > 0.)
        });
        if let Some(help) = decision {
            let track = &mut self.tracks[t.id];
            if help {
                track.helps = true;
                track.action = Action::Reach;
            } else {
                track.defer(now);
                clock.ticks[main.id].pace(t.borrowed, main.budget.bytes_per_second, now);
            }
            self.trial = None;
        } else {
            for p in views {
                if p.id == main.id || p.id == t.id || self.tracks[p.id].helps {
                    self.tracks[p.id].action = Action::Hold(2 * t.trip.max(p.budget.trip()));
                }
            }
        }
    }
    pub fn adjust(&self, mut p: View, main: View) -> View {
        let rate = p.budget.bytes_per_second;
        let ratio = self.tracks[p.id].fraction(p, main);
        let limit = if self.trial.as_ref().is_some_and(|t| t.id == p.id) {
            main.bandwidth * SHARE
        } else {
            rate
        };
        p.budget.bytes_per_second = (rate.min(limit) * ratio).max(1.);
        p
    }
    pub fn charge(&mut self, main: &View, id: usize, wire: usize, clock: &mut Clock, now: Instant) {
        if id == main.id || self.tracks[id].helps || !main.filled {
            return;
        }
        if let Some(t) = &mut self.trial
            && id == t.id
            && t.base.is_some()
        {
            t.borrowed = t.borrowed.saturating_add(wire);
        } else {
            clock.ticks[main.id].pace(wire, main.budget.bytes_per_second, now);
        }
    }
}

#[test]
fn helper_trace() {
    for i in 0..48 {
        let mut g = Gain::default();
        for j in 0..8 {
            let extra = ((i + 3) * (j + 5) * 7 % 27) as f64 + (i % 5) as f64;
            g.add(50., 50. + extra, 30.);
            let decision = g.verdict().map_or(0, |v| if v { 1 } else { -1 });
            println!("trial {i} {j} {decision}");
        }
        let mut t = Track {
            alike: true,
            helps: true,
            ..Default::default()
        };
        let mut main = example(0);
        main.stood = Duration::from_millis(10);
        let mut p = example(1);
        p.stood = Duration::from_micros(i * 500);
        p.keep = Duration::from_millis(1);
        println!("yield {i} {:.8}", t.fraction(p, main));
        let now = Instant::now();
        for j in 0..10 {
            t.defer(now);
            assert!(!t.helps);
            assert_eq!(t.backoff.as_secs(), (10 << j).min(600));
        }
    }
}

#[test]
fn separate_queues_and_shared_delays() {
    let mut a = Track::default();
    let mut b = Track::default();
    for (i, x) in [1, 4, 9, 14, 3, 19, 1].into_iter().enumerate() {
        a.samples.push_back((i as u64 * 40000, x * 1_000_000));
        b.samples
            .push_back((i as u64 * 40000, 50000000 + x * 1_000_000));
    }
    assert_eq!(a.correlation(&b, TRIP), (true, true));
    for (_, x) in &mut b.samples {
        *x = -*x;
    }
    assert_eq!(a.correlation(&b, TRIP), (true, false));
}

#[test]
fn start_trial_on_a_result_from_this_write_or_a_known_ceiling() {
    let t = Instant::now();
    let mut views = [example(0), example(1)];
    for capped in [false, true] {
        let mut search = Search::default();
        let mut clock = Clock::default();
        views[0].sought = Some(t);
        views[0].capped = false;
        search.refresh(&views, views[0], &mut clock, 2, 1_000_000, t);
        assert_eq!(search.action(0), Action::Seek);
        let later = t + Duration::from_secs(2);
        search.refresh(&views, views[0], &mut clock, 2, 1_000_000, later);
        assert_eq!(search.action(0), Action::Seek);
        assert!(!search.uses(1));
        views[0].capped = capped;
        views[0].sought = (!capped).then_some(t + TRIP);
        search.refresh(&views, views[0], &mut clock, 2, 1_000_000, later);
        assert!(search.uses(1));
        assert!(matches!(search.action(1), Action::Hold(_)));
    }
}
