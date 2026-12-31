//! Choose eligible UDP paths separately from the stream scheduler. A path
//! needs enough samples to join and a larger sample to displace a working
//! path when the application limits how many may carry traffic.
use super::*;

const JOIN: f64 = 60.;
const JOIN_DELAY: i64 = 15_000_000;
const STAY_DELAY: i64 = 25_000_000;
const MOVE_DELAY: i64 = 5_000_000;

#[derive(Clone, Copy, Debug, Default)]
struct Candidate {
    id: usize,
    current: bool,
    known: bool,
    silent: bool,
    judged: bool,
    trusted: bool,
    filling: bool,
    loss: f64,
    samples: f64,
    // Comparisons cover the period when both paths existed. Joining a
    // set still uses the full sample, including periods of low traffic.
    since: [(f64, f64); PATHS],
    near: i64,
    far: i64,
}

impl Candidate {
    fn variance(loss: f64, samples: f64) -> f64 {
        if samples <= 0. {
            0.
        } else {
            loss * (1. - loss) / samples
        }
    }
    fn joins(&self, best: &Self, margin: f64, stay: bool) -> bool {
        let extra = if stay { STAY_DELAY } else { JOIN_DELAY };
        let loss = if stay { 2. * margin } else { margin };
        self.near.saturating_sub(best.near) <= extra
            && self.loss - 1.5 * Self::variance(self.loss, self.samples).sqrt() <= best.loss + loss
    }
    fn wins_delay(&self, than: &Self, by: i64, ours: f64, theirs: f64) -> bool {
        let advantage = than
            .near
            .saturating_sub(self.near.max(self.far))
            .saturating_sub(by);
        !than.filling && advantage > 0 && ours <= theirs + 0.01_f64.max(advantage as f64 / 1.5e9)
    }
    fn faster(&self, than: &Self, by: i64) -> bool {
        let (ours, our_n) = self.since[than.id];
        let (theirs, their_n) = than.since[self.id];
        our_n >= JOIN && their_n >= JOIN && self.wins_delay(than, by, ours, theirs)
    }
    fn better(&self, than: &Self, load: f64) -> bool {
        let (ours, our_n) = self.since[than.id];
        let (theirs, their_n) = than.since[self.id];
        if our_n < JOIN || their_n < JOIN {
            return false;
        }
        let loaded = 1. - (1. - ours) * (1. - load);
        let difference = theirs - loaded;
        let variance = Self::variance(loaded, our_n) + Self::variance(theirs, their_n);
        self.wins_delay(than, JOIN_DELAY, loaded, theirs)
            || (difference > 0.01 + 2. * variance.sqrt()
                && self.near.saturating_sub(than.near) < (difference * 1.5e9) as i64)
    }
}

fn by_cost(a: &Candidate, b: &Candidate) -> std::cmp::Ordering {
    a.loss
        .total_cmp(&b.loss)
        .then(a.near.cmp(&b.near))
        .then(a.id.cmp(&b.id))
}

fn choose(paths: &[Candidate], carry: usize, load: f64) -> Vec<usize> {
    let mut measured: Vec<_> = paths.iter().filter(|p| p.known && !p.silent).collect();
    measured.sort_unstable_by(|a, b| by_cost(a, b));
    let Some(&best) = measured.first() else {
        let mut keep: Vec<_> = paths
            .iter()
            .filter(|p| p.current && !p.silent)
            .map(|p| p.id)
            .collect();
        if keep.is_empty() {
            if let Some(next) = paths.iter().find(|p| !p.silent) {
                keep.push(next.id);
            } else {
                keep.extend(paths.iter().filter(|p| p.current).map(|p| p.id));
            }
        }
        return keep;
    };
    let margin = 0.02_f64.max(best.loss / 4.);
    let mut out = Vec::new();
    if carry == 0 {
        out.extend(
            measured
                .into_iter()
                .filter(|c| c.id == best.id || c.joins(best, margin, c.current))
                .map(|c| c.id),
        );
    } else {
        out.extend(
            paths
                .iter()
                .filter(|c| c.current && !c.known && !c.silent)
                .take(carry)
                .map(|c| c.id),
        );
        let room = carry - out.len();
        let mut keep: Vec<_> = measured
            .iter()
            .copied()
            .filter(|c| c.current)
            .take(room)
            .collect();
        for candidate in measured.into_iter().filter(|p| !p.current) {
            if keep.len() < room {
                if keep.is_empty() || candidate.joins(keep[0], margin, false) {
                    keep.push(candidate);
                }
                continue;
            }
            if !candidate.judged {
                continue;
            }
            let mut replace: Option<usize> = None;
            for (i, &used) in keep.iter().enumerate() {
                let wins = candidate.faster(used, JOIN_DELAY)
                    || !used.trusted && candidate.better(used, load);
                if wins
                    && replace.is_none_or(|j| {
                        used.loss > keep[j].loss
                            || used.loss == keep[j].loss && used.near > keep[j].near
                    })
                {
                    replace = Some(i);
                }
            }
            if let Some(i) = replace {
                keep[i] = candidate;
            }
        }
        out.extend(keep.into_iter().map(|p| p.id));
    }
    out.sort_unstable();
    out
}

fn steady(paths: &[Candidate], ids: &[usize], prior: usize, load: f64) -> usize {
    let old = paths.iter().find(|c| c.id == prior && ids.contains(&prior));
    let mut best: Option<&Candidate> = None;
    for p in paths.iter().filter(|c| c.known && ids.contains(&c.id)) {
        if let Some(old) = old
            && (!old.known || !p.judged || !p.faster(old, MOVE_DELAY) && !p.better(old, load))
        {
            continue;
        }
        if best.is_none_or(|b| {
            p.faster(b, MOVE_DELAY) || !b.faster(p, MOVE_DELAY) && by_cost(p, b).is_lt()
        }) {
            best = Some(p);
        }
    }
    best.or(old)
        .map_or_else(|| ids.first().copied().unwrap_or_default(), |p| p.id)
}

impl Routes {
    pub(super) fn evaluate(&mut self, now: Instant) {
        if self.entries.len() == 1 {
            return;
        }
        if self
            .evaluated
            .is_some_and(|at| now.duration_since(at) < Duration::from_millis(250))
            && self
                .entries
                .iter()
                .any(|r| r.active && r.open && !r.silent(now))
        {
            return;
        }
        if let Some(dt) = self.evaluated.replace(now).map(|at| now.duration_since(at))
            && !dt.is_zero()
        {
            self.rate += 0.25 * (self.traffic as f64 / dt.as_secs_f64() - self.rate);
        }
        self.traffic = 0;
        let load = if self.load_rate > self.rate {
            self.load * self.rate / self.load_rate
        } else {
            self.load
        };
        let paths: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, r)| r.open)
            .map(|(id, r)| {
                let p = &r.path;
                let offsets = p.direction.limits();
                let (loss, samples) = p.rates.selection();
                let (near, far) = offsets.unwrap_or_default();
                Candidate {
                    id,
                    current: r.active,
                    silent: r.silent(now),
                    known: offsets.is_some() && samples >= JOIN,
                    trusted: r.trust.is_some(),
                    judged: p.measured_packets >= 800,
                    filling: p.pacer.as_ref().is_some_and(|p| p.filling()),
                    loss,
                    samples,
                    since: std::array::from_fn(|j| p.rates.since(j)),
                    near,
                    far,
                }
            })
            .collect();
        let ids = choose(&paths, self.limit(), load);
        self.steady = steady(&paths, &ids, self.steady, load);
        for c in &paths {
            let r = &mut self.entries[c.id];
            r.active = ids.contains(&c.id);
            if !r.active {
                r.trust = None;
            } else if !c.current && c.known {
                r.trust = Some(c.loss);
                r.path.rates.mark(c.id);
            } else if let Some(promised) = r.trust
                && let (measured, samples) = r.path.rates.since(c.id)
                && samples >= 800.
            {
                self.load_rate = self.rate;
                self.load = (1. - (1. - measured) / (1. - promised).max(1e-9)).max(0.);
                r.trust = None;
            }
        }
    }
}

#[test]
fn selection_trace() {
    for n in 0_usize..2048 {
        let paths: Vec<_> = (0..4)
            .map(|id| {
                let k = (n + 1) * (id + 11);
                let near = ((k * 7 % 81) as i64 - 40) * 1_000_000;
                Candidate {
                    id,
                    current: n & (1 << id) != 0 || id == 0,
                    known: k % 5 != 0,
                    silent: k % 17 == 1,
                    judged: k % 3 != 1,
                    trusted: k % 11 == 3,
                    filling: k % 17 == 4,
                    loss: (k * 11 % 23) as f64 / 100.,
                    samples: [60., 110., 800., 1600.][k % 4],
                    since: std::array::from_fn(|j| {
                        if n < 512 {
                            return ((k * 11 % 23) as f64 / 100., [60., 110., 800., 1600.][k % 4]);
                        }
                        let u = k + 47 * j + n / 9;
                        (
                            (u * 17 % 33) as f64 / 100.,
                            [0., 20., 60., 120., 800., 1550.][u % 6],
                        )
                    }),
                    near,
                    far: near + (k % 7) as i64 * 2_000_000,
                }
            })
            .collect();
        for carry in 0..=3 {
            let load = (n % 5) as f64 / 100.;
            let ids = choose(&paths, carry, load);
            let next = steady(&paths, &ids, n % 4, load);
            let active = ids.iter().fold(0, |mask, id| mask | 1 << id);
            assert_ne!(active, 0);
            assert!(ids.contains(&next));
            println!("paths {n} {carry} {active} {next}");
        }
    }
}
