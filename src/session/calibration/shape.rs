//! Plan the envelope before FEC. A short header ends at the last payload
//! byte, so padding always needs the length-bearing form of the header.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::session) struct Shape {
    pub(in crate::session) limit: usize,
    around: usize,
    low: usize,
    high: usize,
}
impl Shape {
    fn new(sizes: Sizes, max: usize, around: usize) -> Self {
        let low = usize::from(sizes.low);
        let high = usize::from(sizes.high);
        let limit = if high >= max && low <= max {
            low.saturating_sub(1)
        } else {
            max
        };
        Self {
            limit,
            around,
            low,
            high,
        }
    }
    pub(in crate::session) fn padded(self, plain: usize) -> usize {
        let size = plain + self.around;
        if self.low <= size && size <= self.high && self.high < self.limit {
            self.high + 1 - self.around
        } else {
            plain
        }
    }
    pub(in crate::session) fn fits(self, plain: usize) -> bool {
        plain + self.around <= self.limit
    }
    /// Keep fields below a forbidden size band when a frame starts there.
    pub(in crate::session) fn behind(self, plain: usize) -> usize {
        let wire = plain + self.around;
        let cap = if self.low <= self.high && wire < self.low {
            self.limit.min(self.low - 1)
        } else {
            self.limit
        };
        cap.saturating_sub(wire)
    }
    pub(in crate::session) fn header(self, n: usize, short: Option<usize>) -> Option<usize> {
        if let Some(h) = short
            && self.fits(n + h)
            && self.padded(n + h) == n + h
        {
            return Some(h);
        }
        self.fits(n + 7).then_some(7)
    }
    pub(in crate::session) fn chunk(self) -> R<usize> {
        self.limit
            .checked_sub(self.around + 13)
            .filter(|n| *n > 0)
            .ok_or_else(|| "no room for a fragment".into())
    }
}
impl Link {
    pub(in crate::session) fn shape(&self, max: usize, around: usize) -> Shape {
        Shape::new(self.active, max, around)
    }
}
impl Session {
    pub(in crate::session) fn shape(&self) -> Shape {
        self.link.shape(self.wire_limit(), self.overhead())
    }
    pub(in crate::session) fn sources(&self) -> Shape {
        // A repair includes two coded length bytes. Reserve only the
        // difference between its header and the source wrapper here.
        let (source, extra) = if self.along.is_some() || self.fec.is_some() && self.tx.short {
            (4, 3)
        } else if self.fec.is_some() {
            (7, 8)
        } else {
            (0, 0)
        };
        self.link.shape(
            self.wire_limit().saturating_sub(extra),
            self.overhead() + source,
        )
    }
    pub(in crate::session) fn shape_repair(&self, frame: &mut Vec<u8>) {
        let shape = self.shape();
        if shape.padded(frame.len()) == frame.len() {
            return;
        }
        if frame[0] == 22
            && let Some(codec) = &self.fec
        {
            codec.expand_repair(frame);
        }
        frame.resize(shape.padded(frame.len()), 0);
    }
}

#[test]
fn shape_trace() {
    let trace = std::env::var_os("TSUBASA_SHAPE_TRACE").is_some();
    for (low, high, largest) in [
        (0, 0, 1452),
        (393, 536, 1273),
        (1250, 1452, 1452),
        (380, 384, 508),
        (790, 799, 800),
        (1210, 1452, 1273),
    ] {
        let sizes = Sizes { low, high, largest };
        for (overhead, short) in [(24, 4), (28, 7), (31, 7), (28, 4), (24, 2)] {
            let shape = Shape::new(sizes, usize::from(largest), overhead);
            for n in (0..=1500).chain([4096, 65507]) {
                let direct = shape.header(n, Some(short));
                let per = shape.chunk().unwrap();
                let count = if direct.is_none() { n.div_ceil(per) } else { 1 };
                let first = direct.map_or(per + 13, |h| h + n);
                let last = direct.map_or(n - per * (count - 1) + 13, |h| h + n);
                let a = shape.padded(first) + overhead;
                let b = shape.padded(last) + overhead;
                for size in [a, b] {
                    assert!(size <= usize::from(largest));
                    assert!(!(low..=high).contains(&(size as u16)));
                }
                if trace {
                    println!("shape {n} {count} {} {a} {b}", direct.unwrap_or(13));
                }
            }
        }
    }
}
