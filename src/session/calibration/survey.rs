//! Receiver-directed size survey. A response to a known-good control
//! distinguishes a dropped size from the loss of the request itself.
use super::*;

const GRID: [u16; 12] = [64, 128, 256, 320, 384, 448, 512, 576, 704, 896, 1152, 1400];
const MIN: u16 = 48;
const COUNT: u8 = 3;
const SILENCE: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NoAnswer;

#[derive(Default)]
struct Check {
    attempts: u8,
    empty: u8,
    sent: u16,
    came: u16,
    count: u8,
}
impl Check {
    fn next(&mut self, passed: bool, control: u8) -> Result<Option<bool>, NoAnswer> {
        if passed {
            return Ok(Some(true));
        }
        self.attempts += 1;
        if control == 0 {
            self.empty += 1;
        } else {
            self.empty = 0;
            self.sent += u16::from(self.count);
            self.came += u16::from(control.min(self.count));
            // Stop once random loss alone would account for this run
            // with probability at most one in a million.
            let loss = f64::from(self.sent - self.came + 1) / f64::from(self.sent + 2);
            let need = (1e-6_f64.ln() / loss.ln()).ceil() as u16;
            if self.sent >= need {
                return Ok(Some(false));
            }
            self.count = (need - self.sent).clamp(COUNT.into(), 16) as u8;
        }
        if self.empty >= SILENCE || self.attempts >= 24 {
            return Err(NoAnswer);
        }
        Ok(None)
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Grid,
    Verify(usize),
    Lower(u16, u16),
    Upper(u16, u16),
    Ceiling,
    Floor,
    Mtu(u16, u16),
}

pub(super) struct Survey {
    round: u32,
    grid: Vec<u16>,
    passed: Vec<bool>,
    stage: Stage,
    replies: BTreeMap<u16, u8>,
    check: Check,
    target: u16,
    control: u16,
    upper: Option<(u16, u16)>,
    result: Sizes,
    pub(super) due: Instant,
}

fn draw(n: u16) -> u16 {
    ((u64::from(OsRng.next_u32()) * u64::from(n)) >> 32) as u16
}

fn grid(max: u16) -> Vec<u16> {
    let mut base: Vec<_> = GRID.into_iter().map(|n| n.min(max)).collect();
    base.dedup();
    let mut out = Vec::new();
    for (i, &n) in base.iter().enumerate() {
        let prev = if i == 0 { 64 } else { n - base[i - 1] };
        let next = base.get(i + 1).map_or(64, |&v| v - n);
        let delta = prev.min(next).min(64) / 4;
        out.push((n - delta + draw(2 * delta + 1)).clamp(MIN, max));
    }
    out.dedup();
    out
}

impl Survey {
    pub(super) fn start(max: u16, now: Instant) -> Self {
        Self::with_grid(max, grid(max), now)
    }
    fn with_grid(max: u16, grid: Vec<u16>, now: Instant) -> Self {
        Self {
            round: OsRng.next_u32() & 0x7fff_ffff,
            passed: vec![false; grid.len()],
            grid,
            stage: Stage::Grid,
            replies: BTreeMap::new(),
            check: Check::default(),
            target: 0,
            control: 0,
            result: Sizes {
                largest: max,
                ..Sizes::default()
            },
            upper: None,
            due: now,
        }
    }
    pub(super) fn request(&mut self, now: Instant) -> Vec<u8> {
        self.round += 1;
        self.due = now + WAIT;
        let mut sizes = if matches!(self.stage, Stage::Grid) {
            self.grid.clone()
        } else if self.target == self.control {
            vec![self.target]
        } else {
            vec![self.target, self.control]
        };
        for i in (1..sizes.len()).rev() {
            sizes.swap(i, usize::from(draw(i as u16 + 1)));
        }
        self.replies.clear();
        let mut request = vec![4];
        request.extend(self.round.to_be_bytes());
        request.push(sizes.len() as u8);
        for n in sizes {
            self.replies.insert(n, 0);
            request.extend(n.to_be_bytes());
            request.push(self.check.count.max(COUNT));
        }
        request
    }
    pub(super) fn record(&mut self, round: u32, n: u16) {
        if round == self.round
            && let Some(count) = self.replies.get_mut(&n)
        {
            *count = count.saturating_add(1);
        }
    }
    // Consume a completed request. An inconclusive run must not change
    // the last declaration, even if the lower edge has already been found.
    pub(super) fn advance(&mut self) -> Result<Option<Sizes>, NoAnswer> {
        use Stage::*;
        let max = self.result.largest;
        if matches!(self.stage, Grid) {
            for (&n, pass) in self.grid.iter().zip(&mut self.passed) {
                *pass = self.replies[&n] > 0;
            }
            let Some(i) = self.passed.iter().position(|&p| p) else {
                self.check.empty += 1;
                return if self.check.empty >= SILENCE {
                    Err(NoAnswer)
                } else {
                    Ok(None)
                };
            };
            self.control = self.grid[i];
            self.stage = Verify(0);
        } else {
            let got = self.replies[&self.target] > 0;
            let Some(pass) = self.check.next(got, self.replies[&self.control])? else {
                return Ok(None);
            };
            let n = self.target;
            self.stage = match self.stage {
                Verify(i) => {
                    self.passed[i] = pass;
                    Verify(i + 1)
                }
                Lower(a, b) => {
                    if pass {
                        Lower(n, b)
                    } else {
                        Lower(a, n)
                    }
                }
                Upper(a, b) => {
                    if pass {
                        Upper(a, n)
                    } else {
                        Upper(n, b)
                    }
                }
                Ceiling if !pass && self.result.high + 1 < max => Floor,
                Floor if pass => Mtu(n, max),
                Ceiling | Floor => return Ok(Some(self.result)),
                Mtu(a, b) => {
                    if pass {
                        Mtu(n, b)
                    } else {
                        Mtu(a, n)
                    }
                }
                Grid => unreachable!(),
            };
        }
        self.check = Check {
            count: COUNT,
            ..Check::default()
        };
        loop {
            self.target = match self.stage {
                Verify(i) if i < self.grid.len() => {
                    if self.passed[i] {
                        self.stage = Verify(i + 1);
                        continue;
                    }
                    self.grid[i]
                }
                Verify(_) => {
                    // Measure only the first interior band. A later
                    // pass-to-drop transition can be a separate MTU ceiling.
                    if let Some(i) = self.passed.windows(2).position(|v| v == [true, false]) {
                        self.stage = Lower(self.grid[i], self.grid[i + 1]);
                        self.upper = (i + 1..self.grid.len() - 1)
                            .find(|&j| !self.passed[j] && self.passed[j + 1])
                            .map(|j| (self.grid[j], self.grid[j + 1]));
                    } else {
                        self.stage = Ceiling;
                    }
                    continue;
                }
                Lower(a, b) | Upper(a, b) | Mtu(a, b) if b - a > 1 => a.midpoint(b),
                Lower(_, b) => {
                    self.result.low = b;
                    self.result.high = max;
                    self.stage = self.upper.map_or(Ceiling, |(x, y)| Upper(x, y));
                    continue;
                }
                Upper(a, _) => {
                    self.result.high = a.max(self.result.low);
                    self.stage = Ceiling;
                    continue;
                }
                Ceiling => max,
                Floor => MIN.max(self.result.high + 1),
                Mtu(a, _) => {
                    self.result.largest = a;
                    return Ok(Some(self.result));
                }
                Grid => unreachable!(),
            };
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests;
