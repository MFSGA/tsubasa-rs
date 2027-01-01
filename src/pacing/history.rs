//! The sent window keeps per-packet totals, even across delayed reports.
//! Identical delivery clocks can be shared until the last packet leaves.
use super::{Origin, Reference, Tag};

pub(crate) const WINDOW: usize = 2048;

#[derive(Default)]
pub(crate) struct Stamp {
    pub pushed: bool,
    sum: u64,
    trial_bytes: u64,
    number: u64,
    slot: Option<u16>,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Clock {
    prior: Reference,
    limited: bool,
    origin: Origin,
    clocked: bool,
    receive_origin: i128,
}

impl Stamp {
    #[cfg(test)]
    pub fn tested(pushed: bool) -> Self {
        Self {
            pushed,
            ..Self::default()
        }
    }
    pub fn sent_total(&self) -> u64 {
        self.sum
    }
}

// The path owns the whole table. A live stamp pins its index, even
// after newer packets have been acknowledged. Both the number of
// indices and the references per index are bounded by the window.
const _: () = assert!(WINDOW <= u16::MAX as usize);
struct Record {
    clock: Clock,
    refs: u16,
    next: Option<u16>,
}
#[derive(Default)]
pub(crate) struct History {
    entries: Vec<Record>,
    free: Option<u16>,
}
impl History {
    #[cfg(test)]
    pub fn reserved(&self) -> usize {
        self.entries.capacity()
    }

    // Two probes also catch alternating data and filler. Missing a
    // match only costs a slot. Clocks are never approximated.
    fn retain<'a>(&mut self, clock: Clock, last: impl Iterator<Item = &'a Stamp>) -> u16 {
        for id in last.take(2).filter_map(|s| s.slot) {
            let record = &mut self.entries[usize::from(id)];
            if record.clock == clock {
                record.refs += 1;
                return id;
            }
        }
        let record = Record {
            clock,
            refs: 1,
            next: None,
        };
        if let Some(id) = self.free {
            let vacant = &mut self.entries[usize::from(id)];
            self.free = vacant.next;
            *vacant = record;
            id
        } else {
            let id = u16::try_from(self.entries.len()).expect("bounded by the sent window");
            self.entries.push(record);
            id
        }
    }

    pub fn release(&mut self, stamp: Stamp) {
        let Some(id) = stamp.slot else { return };
        let record = &mut self.entries[usize::from(id)];
        record.refs -= 1;
        if record.refs == 0 {
            record.next = self.free;
            self.free = Some(id);
        }
    }

    pub fn store<'a>(&mut self, tag: Tag, last: impl Iterator<Item = &'a Stamp>) -> Stamp {
        let Tag {
            pushed,
            sum,
            trial_bytes,
            number,
            prior,
            limited,
            origin,
            clocked,
            receive_origin,
        } = tag;
        let clock = Clock {
            prior,
            limited,
            origin,
            clocked,
            receive_origin,
        };
        Stamp {
            pushed,
            sum,
            trial_bytes,
            number,
            slot: Some(self.retain(clock, last)),
        }
    }

    pub fn get(&self, stamp: &Stamp) -> Tag {
        let Clock {
            prior,
            limited,
            origin,
            clocked,
            receive_origin,
        } = stamp
            .slot
            .map(|id| self.entries[usize::from(id)].clock)
            .unwrap_or_default();
        Tag {
            pushed: stamp.pushed,
            sum: stamp.sum,
            trial_bytes: stamp.trial_bytes,
            number: stamp.number,
            prior,
            limited,
            origin,
            clocked,
            receive_origin,
        }
    }
}

#[test]
fn late_stamps_pin_their_clocks_until_the_last_release() {
    use std::collections::VecDeque;

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        type Send = (u64, std::time::Instant, Stamp, usize);
        const _: () = assert!(size_of::<Send>() <= 64);
    }
    let mut history = History::default();
    let mut live: VecDeque<(Stamp, Tag)> = VecDeque::new();
    for n in 0..(WINDOW as u64 * 4) {
        // Alternating classes then a different clock on every packet.
        let tag = Tag {
            sum: n * 100,
            trial_bytes: n * 3,
            number: n,
            pushed: n % 7 == 1,
            limited: n.is_multiple_of(2),
            clocked: true,
            receive_origin: if n < WINDOW as u64 {
                -17
            } else {
                i128::from(n)
            },
            ..Default::default()
        };
        if live.len() == WINDOW {
            let index = if n.is_multiple_of(3) {
                0
            } else {
                (n as usize * 17) % WINDOW
            };
            let (stamp, want) = live.remove(index).unwrap();
            assert!(history.get(&stamp) == want);
            history.release(stamp);
        }
        let stamp = history.store(tag, live.iter().rev().map(|s| &s.0));
        live.push_back((stamp, tag));
        if n == WINDOW as u64 - 1 {
            assert_eq!(history.entries.len(), 2);
        }
    }
    for (stamp, want) in live.into_iter().rev() {
        assert!(history.get(&stamp) == want);
        history.release(stamp);
    }
    assert!(history.entries.iter().all(|r| r.refs == 0));
    assert!(history.entries.len() <= WINDOW);
}
