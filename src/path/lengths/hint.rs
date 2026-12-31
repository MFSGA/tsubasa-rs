//! A short control packet can make a run of missing middle sizes
//! ambiguous in the coarse min/max model. Check packet and byte totals
//! before asking for a reverse survey. Only that survey changes the profile.
use super::*;

#[derive(Default)]
pub(super) struct Hint {
    size: usize,
    record: Evidence,
}
impl Interval {
    fn missing_middle(&self, lost: i64, bytes: i64) -> Option<usize> {
        // Require a complete report, a homogeneous lost bin and successful
        // traffic on both sides. Leave mixed or early packets to the normal
        // length classifier.
        if lost < 4 || lost >= self.count || bytes <= 0 || bytes % lost != 0 {
            return None;
        }
        let size = bytes / lost;
        let key = bin(size as usize);
        let target = self.data[key];
        if target.least != size || target.most != size || target.count != lost {
            return None;
        }
        let mut small = Group::default();
        let mut large = Group::default();
        let mut left = self.all;
        while left != 0 {
            let i = left.trailing_zeros() as usize;
            left &= left - 1;
            if self.early[i].count != 0 {
                return None;
            }
            if i < key {
                small.include(self.data[i]);
            } else if i > key {
                large.include(self.data[i]);
            }
        }
        if small.count == 0 || large.count == 0 {
            return None;
        }
        // Could r missing packets of this size be replaced by h long
        // packets and r-h short ones? Bound h by both byte extrema and the
        // available packet counts. Any feasible integer leaves doubt.
        for r in 1..=lost.min(small.count + large.count) {
            let num = r * (size - small.most);
            let den = large.most - small.most;
            let least = ((num + den - 1) / den).max(r - small.count);
            let most = (r * (size - small.least) / (large.least - small.least)).min(large.count);
            if least <= most {
                return None;
            }
        }
        Some(size as usize)
    }
}

impl Hint {
    pub(super) fn consider(&mut self, span: &Interval, lost: i64, bytes: i64) -> bool {
        let Some(size) = span.missing_middle(lost, bytes) else {
            if lost != 0 || span.all & (1 << bin(self.size)) != 0 {
                *self = Self::default();
            }
            return false;
        };
        if self.size != size {
            self.size = size;
            self.record = Evidence::default();
        }
        let e = &mut self.record;
        e.add(lost, 0, span.count - lost, 0);
        if e.confirmed() {
            *self = Self::default();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(sizes: &[usize]) -> Interval {
        let mut span = Interval::default();
        for &n in sizes {
            span.add(n, false);
        }
        span
    }

    #[test]
    fn control_packets_obscure_a_repeated_hole_but_do_not_set_a_ceiling() {
        let mut lengths = Lengths::default();
        let mut hints = Vec::new();
        for i in 0..6 {
            let mut report = span(&[25, 46, 1128, 1128]);
            for _ in 0..6 {
                report.add(438, false);
            }
            let s = lengths.classify(&report, 10, 4, 25 + 46 + 2256, 0);
            assert_eq!((s.vanished, s.suspect, lengths.drops), (0, 0, 0));
            if s.survey {
                hints.push(i);
            }
        }
        assert_eq!(hints, [2, 5]);
    }

    #[test]
    fn arrivals_incomplete_spans_and_other_sizes_cancel_the_hint() {
        let loss = span(&[25, 438, 438, 438, 438, 438, 438, 1128, 1128]);
        let mut early = span(&[25, 438, 438, 438, 438, 438, 438, 1128]);
        early.add(1128, true);
        let mut lengths = Lengths::default();
        for _ in 0..2 {
            assert!(!lengths.classify(&loss, 9, 3, 2281, 0).survey);
        }
        assert!(!lengths.classify(&loss, 9, 3, 2281, 1).survey);
        for _ in 0..2 {
            assert!(!lengths.classify(&loss, 9, 3, 2281, 0).survey);
        }
        assert!(!lengths.classify(&loss, 10, 4, 2281, 0).survey);
        for (other, k, bytes) in [
            (early, 6, 2628),
            (span(&[25, 1128, 420, 420, 420, 420, 420, 420]), 6, 2520),
            (span(&[438]), 0, 0),
            (span(&[1110, 438, 438, 438, 438, 438, 438]), 6, 2628),
            (span(&[100, 100, 400, 400, 400, 400, 700, 700]), 4, 1600),
        ] {
            let mut hint = Hint::default();
            for _ in 0..2 {
                assert!(!hint.consider(&loss, 6, 2628));
            }
            assert!(!hint.consider(&other, k, bytes));
            assert!(!hint.consider(&loss, 6, 2628));
        }
    }

    #[test]
    fn integral_bounds_match_an_exhaustive_count_on_three_lengths() {
        for small in [25, 46, 64, 120] {
            for middle in [384, 400, 438, 510, 720] {
                for large in [885, 951, 1128, 1234, 1452] {
                    for n in 4..=9 {
                        for low in 1..=5 {
                            for high in 1..=4 {
                                let mut report = Interval::default();
                                for (len, count) in [(small, low), (middle, n), (large, high)] {
                                    for _ in 0..count {
                                        report.add(len, false);
                                    }
                                }
                                let ambiguous = (1..=low).any(|a| {
                                    (1..=high).any(|b| {
                                        a + b <= n && a * small + b * large == (a + b) * middle
                                    })
                                });
                                assert_eq!(
                                    report.missing_middle(n as i64, (n * middle) as i64),
                                    (!ambiguous).then_some(middle)
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
