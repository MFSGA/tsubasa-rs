//! Packet numbers are global, but lateness on each path is local. A
//! faster leg can otherwise cause a repair storm on the slower one.
use super::*;
const HISTORY: usize = 4096;
const SAMPLE: usize = 512;

#[derive(Default)]
struct Order {
    peaks: VecDeque<(u64, Instant)>,
    pending: usize,
    passed: u64,
    gap: Option<u64>,
    current: Duration,
    prior: Duration,
    count: usize,
}
impl Order {
    fn delay(&self) -> Duration {
        self.current.max(self.prior)
    }
    fn advance(&mut self, limit: u64) {
        self.passed = self.passed.max(limit);
        while self
            .peaks
            .get(self.pending)
            .is_some_and(|&(pn, _)| pn < self.passed)
        {
            self.pending += 1;
        }
    }
    fn visit(&mut self, pn: u64, now: Instant) {
        self.count += 1;
        if self.count == SAMPLE {
            self.count = 0;
            self.prior = std::mem::take(&mut self.current);
        }
        if self.peaks.back().is_none_or(|&(last, _)| pn > last) {
            self.peaks.push_back((pn, now));
            if self.peaks.len() >= 2 * HISTORY {
                let end = self.peaks[HISTORY - 1].0 + 1;
                self.advance(end);
                self.peaks.drain(..HISTORY);
                self.pending -= HISTORY;
            }
        } else {
            let i = self.peaks.partition_point(|&(n, _)| n <= pn);
            if let Some(&(_, t)) = self.peaks.get(i) {
                self.current = self.current.max(now.saturating_duration_since(t));
            }
        }
    }
    fn expire(&mut self, now: Instant, wait: Duration) {
        while let Some(&(pn, at)) = self.peaks.get(self.pending) {
            if now.saturating_duration_since(at) < wait {
                break;
            }
            self.passed = self.passed.max(pn + 1);
            self.pending += 1;
        }
    }
    fn due(&self, wait: Duration) -> Option<Instant> {
        self.peaks.get(self.pending).map(|p| p.1 + wait)
    }
}

#[derive(Default)]
pub(super) struct Arrivals {
    all: Order,
    paths: BTreeMap<usize, Order>,
    first: u64,
    here: VecDeque<bool>,
    gaps: usize,
    wait: Duration,
    passed: u64,
    missing: u64,
    after: f64,
    repeated: f64,
    prior_loss: bool,
}

impl Arrivals {
    pub fn history(&self) -> (u64, u64) {
        (self.missing, self.passed)
    }
    pub fn settled(&self) -> u64 {
        self.first.max(1)
    }
    fn settle(&mut self, to: u64) -> bool {
        let first = self.settled();
        if first >= to {
            return false;
        }
        self.passed += to - first;
        self.first = to;
        let until = (to - first).min(self.here.len() as u64);
        let mut lost = until < to - first;
        self.missing += to - first - until;
        for arrived in self.here.drain(..until as usize) {
            if self.prior_loss {
                self.after += 1.;
                self.repeated += f64::from(!arrived);
                if self.after >= 128. {
                    self.after /= 2.;
                    self.repeated /= 2.;
                }
            }
            self.prior_loss = !arrived;
            if !arrived {
                lost = true;
                self.missing += 1;
                self.gaps -= 1;
            }
        }
        self.all.advance(to);
        lost
    }
    // The packet already counted towards the connection. Its second
    // arrival still advances this path's ordering clock.
    pub fn duplicate(&mut self, id: usize, pn: u64, now: Instant) {
        self.paths.entry(id).or_default().visit(pn, now);
    }
    pub fn note(&mut self, id: usize, pn: u64, now: Instant, gap: bool, trip: Duration) -> bool {
        let late = pn < self.settled();
        if !late {
            if pn - self.settled() >= 4 * HISTORY as u64 {
                self.settle(pn - HISTORY as u64);
            }
            let n = (pn - self.settled()) as usize;
            if n >= self.here.len() {
                self.gaps += 1 + n - self.here.len();
                self.here.resize(n + 1, false);
            }
            if !std::mem::replace(&mut self.here[n], true) {
                self.gaps -= 1;
            }
        }
        self.all.visit(pn, now);
        self.settle(self.all.passed);
        let path = self.paths.entry(id).or_default();
        path.visit(pn, now);
        if gap && pn >= path.passed {
            path.gap = Some(pn);
        }
        self.expire(now, trip) || late
    }
    pub fn expire(&mut self, now: Instant, trip: Duration) -> bool {
        let mut active = 0;
        let mut floor = u64::MAX;
        let mut gap = false;
        for p in self.paths.values_mut() {
            p.expire(now, p.delay());
            if p.gap.is_some_and(|n| n < p.passed) {
                gap = true;
                p.gap = None;
            }
            if p.peaks
                .back()
                .is_some_and(|&(_, t)| now.saturating_duration_since(t) < trip)
            {
                active += 1;
                floor = floor.min(p.passed);
            }
        }
        self.wait = self.all.delay();
        if active > 1 {
            self.all.advance(floor);
            self.wait = self.wait.max(trip);
        }
        self.all.expire(now, self.wait);
        self.settle(self.all.passed) || gap
    }
    pub fn due(&self) -> Option<Instant> {
        let general = if self.gaps > 0 {
            self.all.due(self.wait)
        } else {
            None
        };
        self.paths
            .values()
            .filter(|o| o.gap.is_some())
            .filter_map(|o| o.due(o.delay()))
            .chain(general)
            .min()
    }
    fn again(&self) -> u64 {
        if self.missing == 0 {
            return 0;
        }
        let loss = self.missing as f64 / self.passed.max(1) as f64;
        let after = (self.repeated + 8. * loss) / (self.after + 8.);
        (loss.max(after) * 1000.).round() as u64
    }
    pub fn append(&self, v: &mut Vec<u8>, high: u64) {
        numbers(v, &[18, self.again()]);
        let count = self
            .paths
            .values()
            .filter(|o| o.passed > self.settled())
            .count();
        if count > 0 {
            numbers(v, &[19, count as u64]);
            for (&id, o) in &self.paths {
                if o.passed > self.settled() {
                    v.push(id as u8);
                    put(v, high + 1 - o.passed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arrival_trace() {
        let start = Instant::now();
        let trip = Duration::from_millis(4);
        let mut a = Arrivals::default();
        for i in 0_u64..9000 {
            let pn = 1 + (i / 8) * 8 + [0, 2, 4, 6, 1, 3, 5, 7][i as usize % 8];
            if pn.is_multiple_of(97) {
                continue;
            }
            let at = start + Duration::from_micros(i * 100);
            a.note((pn % 2) as usize, pn, at, pn.is_multiple_of(83), trip);
            let mut ways = Vec::new();
            a.append(&mut ways, a.all.peaks.back().unwrap().0);
            let hex = ways.iter().map(|v| format!("{v:02x}")).collect::<String>();
            println!(
                "arrival {i} {} {} {} {} {hex}",
                a.settled(),
                a.gaps,
                a.all.delay().as_nanos(),
                a.wait.as_nanos()
            );
        }
        a.expire(start + Duration::from_secs(1), trip);
        assert_eq!(a.settled(), 9001);
        assert_eq!(a.gaps, 0);
    }
    #[test]
    fn late_gap_has_a_deadline_and_a_bounded_path_report() {
        let mut a = Arrivals::default();
        let start = Instant::now();
        let trip = Duration::from_millis(40);
        let at = |ms| start + Duration::from_millis(ms);
        a.note(0, 1, start, false, trip);
        a.note(1, 2, at(1), false, trip);
        a.note(1, 4, at(2), false, trip);
        assert_eq!(a.settled(), 2);
        assert!(a.due().is_some());
        let mut v = vec![];
        a.append(&mut v, 4);
        assert_eq!(v, [18, 0, 19, 1, 1, 0]);
        a.note(0, 3, at(20), false, trip);
        assert!(a.due().is_none());
        assert!(!a.expire(at(100), trip));
        assert_eq!(a.missing, 0);
        assert_eq!(a.settled(), 5);
    }
}
