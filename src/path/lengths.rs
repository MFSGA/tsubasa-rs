//! Infer which payload lengths consistently disappear from aggregate
//! packet and byte counts. Early sends are ambiguous across report edges.
mod hint;
const BINS: usize = 64;
const STEP: usize = 32;
const DOUBT: f64 = 1e-9;

#[derive(Default, Clone, Copy)]
struct Group {
    count: i64,
    bytes: i64,
    least: i64,
    most: i64,
}
impl Group {
    fn include(&mut self, g: Self) {
        if g.count == 0 {
            return;
        }
        if self.count == 0 || g.least < self.least {
            self.least = g.least;
        }
        self.most = self.most.max(g.most);
        self.bytes += g.bytes;
        self.count += g.count;
    }
    fn single(n: usize) -> Self {
        let n = n as i64;
        Self {
            count: 1,
            bytes: n,
            least: n,
            most: n,
        }
    }
    // Feasible range of losses from this group given all other
    // lengths, including the possible early arrivals in this bin.
    fn missing(self, other: Self, count: i64, bytes: i64) -> Option<(i64, i64)> {
        let mut min = None;
        let mut max = 0;
        for lost in (count - other.count).max(0)..=count.min(self.count) {
            let n = count - lost;
            if bytes >= lost * self.least + n * other.least
                && bytes <= lost * self.most + n * other.most
            {
                min.get_or_insert(lost);
                max = lost;
            }
        }
        min.map(|min| (min, max))
    }
}

#[derive(Default, Clone, Copy)]
struct Evidence {
    reports: u64,
    tested: i64,
    came: i64,
    controls: i64,
    missed: i64,
}
impl Evidence {
    fn add(&mut self, tested: i64, came: i64, controls: i64, missed: i64) {
        self.reports += 1;
        self.tested += tested;
        self.came += came;
        self.controls += controls;
        self.missed += missed;
    }
    fn chance(&self) -> f64 {
        (self.missed + 1) as f64 / (self.controls + 2) as f64
    }
    fn confirmed(&self) -> bool {
        self.reports >= 3 && self.tested as f64 >= DOUBT.ln() / self.chance().ln()
    }
    fn weight(&self) -> f64 {
        if self.reports < 3 {
            return 0.;
        }
        let p = 1. - self.chance();
        let q = self.came as f64 / self.tested as f64;
        if q >= p {
            return 0.;
        }
        let term = |x: f64, y: f64| if x == 0. { 0. } else { x * (x / y).ln() };
        self.tested as f64 * (term(q, p) + term(1. - q, 1. - p))
    }
}

pub(crate) struct Lengths {
    missing: [Evidence; BINS],
    hint: hint::Hint,
    longer: [Evidence; BINS],
    pub passed: usize,
    pub drops: usize,
}
impl Default for Lengths {
    fn default() -> Self {
        Self {
            missing: [Evidence::default(); BINS],
            hint: Default::default(),
            longer: [Evidence::default(); BINS],
            passed: 0,
            drops: 0,
        }
    }
}
#[derive(Default, Debug, Copy, Clone)]
pub(crate) struct Signal {
    pub delivered: usize,
    pub suspect: usize,
    pub vanished: usize,
    pub survey: bool,
}
fn bin(n: usize) -> usize {
    (n / STEP).min(BINS - 1)
}

pub(super) struct Interval {
    data: [Group; BINS],
    early: [Group; BINS],
    used: u64,
    all: u64,
    count: i64,
    bytes: i64,
}

impl Default for Interval {
    fn default() -> Self {
        Self {
            data: [Group::default(); BINS],
            early: [Group::default(); BINS],
            used: 0,
            all: 0,
            count: 0,
            bytes: 0,
        }
    }
}

impl Interval {
    pub(super) fn add(&mut self, n: usize, early: bool) {
        let k = bin(n);
        self.all |= 1 << k;
        self.count += 1;
        self.bytes += n as i64;
        if early {
            self.early[k].include(Group::single(n));
        } else {
            self.used |= 1 << k;
            self.data[k].include(Group::single(n));
        }
    }
    fn others(&self, skip: usize) -> Group {
        let mut left = self.all;
        let mut group = Group::default();
        while left != 0 {
            let i = left.trailing_zeros() as usize;
            left &= left - 1;
            if i != skip {
                group.include(self.data[i]);
            }
            group.include(self.early[i]);
        }
        group
    }
    fn suspect(&self, lost: i64, bytes: i64, passed: usize) -> usize {
        if self.all == 0 || lost < 4 || lost >= self.count {
            return 0;
        }
        let k = 63 - self.all.leading_zeros() as usize;
        let mut top = self.data[k];
        top.include(self.early[k]);
        if top.count < 4 || top.count > lost || top.least <= passed as i64 {
            return 0;
        }
        let mut rest = Group::default();
        for i in 0..k {
            rest.include(self.data[i]);
            rest.include(self.early[i]);
        }
        if top
            .missing(rest, lost, bytes)
            .is_some_and(|(lo, _)| lo < top.count)
        {
            0
        } else {
            (k * STEP).max(1)
        }
    }
}
impl Lengths {
    pub fn arrived(&mut self, size: usize) {
        let i = bin(size);
        self.missing[i] = Evidence::default();
        self.longer[..=i].fill(Evidence::default());
        self.passed = self.passed.max(size);
        if size >= self.drops {
            self.drops = 0;
        }
    }
    // Bound the number of longer packets that could have arrived at all
    // by the acknowledged byte count. A ceiling needs independent reports.
    fn ceiling(&mut self, span: &Interval, lost: i64, bytes: i64) -> usize {
        let arrived = span.count - lost;
        let delivered = span.bytes - bytes;
        let (mut small, mut early, mut sum) = (0, 0, span.bytes);
        let mut left = span.all;
        while left != 0 {
            let k = left.trailing_zeros() as usize;
            left &= left - 1;
            small += span.data[k].count;
            early += span.early[k].count;
        }
        let mut large = Group::default();
        let mut sent = 0;
        let (mut best, mut weight) = (0, -DOUBT.ln());
        for k in (1..BINS).rev() {
            let (t, e) = (span.data[k], span.early[k]);
            if t.count + e.count > 0 {
                large.include(t);
                large.include(e);
                sent += t.count;
                small -= t.count;
                early -= e.count;
                sum -= t.bytes + e.bytes;
                if arrived > small + early || delivered > sum {
                    self.arrived(large.least as usize);
                    break;
                }
            }
            if sent == 0 {
                continue;
            }
            let came = sent.min(delivered / large.least);
            let short = arrived - came - early;
            if short <= 0 {
                continue;
            }
            let g = &mut self.longer[k];
            g.add(sent, came, small, small - short);
            let w = g.weight();
            if w > weight {
                (best, weight) = (k * STEP, w);
            }
        }
        if best != 0 {
            self.longer.fill(Evidence::default());
            self.passed = 0;
            self.drops = best;
        }
        best
    }
    fn judge(&mut self, span: &Interval, lost: i64, bytes: i64) -> usize {
        if lost < 0 || span.used == 0 {
            return 0;
        }
        let mut vanished = self.ceiling(span, lost, bytes);
        let mut left = span.used;
        while left != 0 {
            let k = left.trailing_zeros() as usize;
            left &= left - 1;
            let group = span.data[k];
            let Some((min, max)) = group.missing(span.others(k), lost, bytes) else {
                continue;
            };
            if max < group.count {
                self.arrived(if lost == 0 { group.most } else { group.least } as usize);
            } else if min == group.count && lost < span.count {
                let g = &mut self.missing[k];
                g.add(group.count, 0, span.count - group.count, lost - group.count);
                if vanished == 0 && g.confirmed() {
                    *g = Evidence::default();
                    vanished = (k * STEP).max(1);
                    if self.passed <= vanished + STEP {
                        self.passed = 0;
                        self.drops = vanished;
                    }
                }
            }
        }
        vanished
    }
}

impl Lengths {
    // A report may cover counters for which the sender no longer has
    // records. Do not infer a length from an incomplete range. A single
    // late delivery with a known length is positive evidence.
    pub(super) fn classify(
        &mut self,
        span: &Interval,
        sent: u64,
        received: u64,
        delivered: u64,
        owed: u64,
    ) -> Signal {
        let mut lost = -1;
        let bytes = span.bytes - delivered.min(1 << 30) as i64;
        if sent == span.count as u64 && owed == 0 {
            if received <= sent {
                lost = (sent - received) as i64;
            } else if received == sent + 1 && bytes < 0 {
                self.arrived((-bytes) as usize);
            }
        }
        let suspect = if sent == span.count as u64 {
            span.suspect(sent.saturating_sub(received) as i64, bytes, self.passed)
        } else {
            0
        };
        Signal {
            delivered: 0,
            suspect,
            vanished: self.judge(span, lost, bytes),
            survey: self.hint.consider(span, lost, bytes),
        }
    }
}

#[test]
fn length_trace() {
    for case in 0..96_usize {
        let mut ls = Lengths::default();
        for round in 0..64 {
            let mut span = Interval::default();
            let mut lost = 0;
            let mut bytes = 0;
            for j in 0..(1 + (round * 5 + case * 3) % 45) {
                let k = (j * 3 + round * 5 + case) % 11;
                let n = match case % 6 {
                    0 => {
                        if k < 5 {
                            1352
                        } else {
                            300
                        }
                    }
                    1 => [64, 420, 1412, 440][j % 4],
                    2 => {
                        if k % 2 == 0 {
                            1439 + j % 4
                        } else {
                            77
                        }
                    }
                    3 => {
                        if k < 9 {
                            1088 + j * 17
                        } else {
                            83
                        }
                    }
                    _ => 32 + (case * 83 + j * 197 + round * 11) % 2016,
                };
                span.add(n, j < case % 5);
                if (round < 48 && (n > 1273 || case % 3 == 1 && (393..=536).contains(&n)))
                    || case % 4 >= 2 && (j * 173 + round * 23) % 47 == 1
                {
                    lost += 1;
                    bytes += n;
                }
            }
            let count = span.count as u64;
            let got = count - lost;
            let clue = ls.classify(&span, count, got, span.bytes as u64 - bytes as u64, 0);
            println!(
                "size {case} {round} {} {} {} {}",
                clue.suspect, clue.vanished, ls.passed, ls.drops
            );
        }
    }
}
