//! Compare packet arrival clocks across paths in one session. Each clock
//! has its own zero, so only differences in offsets have meaning.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug)]
struct Range {
    low: i64,
    high: i64,
}
impl Range {
    fn merge(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
        }
    }
}

#[derive(Default)]
pub(crate) struct Direction {
    current: Option<(Instant, Range)>,
    prior: Option<Range>,
    pub mean: i64,
}

impl Direction {
    pub fn sample(&mut self, now: Instant, previous: Option<Instant>, srtt: Duration, value: i64) {
        let sample = Range {
            low: value,
            high: value,
        };
        let window = (srtt * 8).max(Duration::from_secs(1));
        let (at, range) = self.current.get_or_insert((now, sample));
        if now.duration_since(*at) > window {
            self.prior = Some(*range);
            *range = sample;
            *at = now;
        }
        *range = range.merge(sample);
        let weight = previous.filter(|_| !srtt.is_zero()).map_or(1., |t| {
            (8. * now.duration_since(t).as_secs_f64() / srtt.as_secs_f64()).clamp(0.25, 1.)
        });
        let change = i128::from(value) - i128::from(self.mean);
        self.mean = (i128::from(self.mean) + (weight * change as f64) as i128)
            .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    }
    pub fn limits(&self) -> Option<(i64, i64)> {
        let current = self.current?.1;
        let v = self.prior.map_or(current, |old| current.merge(old));
        Some((v.low, v.high))
    }
}
#[test]
fn signed_offsets_move_with_the_path() {
    let mut d = Direction::default();
    let start = Instant::now();
    let trip = Duration::from_millis(20);
    for (ms, sample) in [(0, -50000), (3, -40000), (900, -50000), (1050, -20000)] {
        d.sample(start + Duration::from_millis(ms), None, trip, sample);
    }
    assert_eq!(d.limits(), Some((-50000, -20000)));
    d.sample(start + Duration::from_millis(2051), None, trip, -20000);
    assert_eq!(d.limits(), Some((-20000, -20000)));
    d.sample(start + Duration::from_secs(5), None, trip, 60000);
    assert_eq!(d.limits(), Some((-20000, 60000)));
    d.sample(start + Duration::from_secs(7), None, trip, 60000);
    assert_eq!(d.limits(), Some((60000, 60000)));
}
