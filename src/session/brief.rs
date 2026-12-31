//! Wire v2 §5.3. Counters are scoped to paths, the remote clock to the session.
use super::Stats;
use crate::{auth::PATHS, nearest};
use std::time::Instant;

pub(super) fn u24(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]])
}
pub(super) fn report(id: usize, s: &Stats, now: u64, brief: bool) -> (u8, Vec<u8>) {
    let mut v = vec![id as u8];
    let hold = now.saturating_sub(s.received);
    for (n, width) in [
        (s.highest, 3),
        (s.packets, 3),
        (s.bytes, 4),
        (s.received, 3),
    ] {
        v.extend(&n.to_be_bytes()[if brief { 8 - width } else { 0 }..]);
    }
    let width = if brief { 3 } else { 4 };
    v.extend(&hold.min((1 << (width * 8)) - 1).to_be_bytes()[8 - width..]);
    (if brief { 5 } else { 1 }, v)
}

#[derive(Default)]
struct History {
    last: Option<u64>,
    count: Option<(u64, u64)>,
    bytes: u64,
}
#[derive(Default)]
pub(super) struct Clock {
    paths: [History; PATHS],
    remote: Option<(Instant, u64)>,
}
impl Clock {
    pub(super) fn sent(&mut self, id: usize, ctr: u64) {
        self.paths[id].last = Some(ctr);
    }
    pub(super) fn expand(&mut self, v: &[u8], now: Instant) -> Option<Vec<u8>> {
        if !matches!(v.len(), 17 | 33) {
            return None;
        }
        let p = self.paths.get_mut(v[0] as usize)?;
        let last = p.last?;
        let low = u64::from(u24(&v[1..]));
        let n = (last & !0xffffff) | low;
        let ctr = if n > last { n.checked_sub(1 << 24)? } else { n };
        if (ctr ^ last) >> 56 != 0 {
            return None;
        }
        let num = ctr & ((1 << 56) - 1);
        let expected = p
            .count
            .map_or(num, |(prior, pkts)| (num + pkts).saturating_sub(prior));
        let packets = nearest(expected, u24(&v[4..]), 24);
        let bytes = nearest(p.bytes, u32::from_be_bytes(v[7..11].try_into().ok()?), 32);
        let hold = u24(&v[14..]);
        let remote = self.remote.map_or(1 << 32, |(at, t)| {
            t + now.duration_since(at).as_micros() as u64
        });
        let recv = nearest(remote.saturating_sub(hold.into()), u24(&v[11..]), 24);
        if p.count.is_none_or(|(prior, _)| num >= prior) {
            p.count = Some((num, packets));
            p.bytes = p.bytes.max(bytes);
        }
        let hold = if hold == 0xffffff {
            u32::MAX
        } else {
            self.remote = Some((now, recv + u64::from(hold)));
            hold
        };
        let mut full = vec![v[0]];
        for n in [ctr, packets, bytes, recv] {
            full.extend(n.to_be_bytes());
        }
        full.extend(hold.to_be_bytes());
        full.extend(&v[17..]);
        Some(full)
    }
}
#[test]
fn counters_clock_and_bitmap_wrap() {
    let mut clock = Clock::default();
    let t = Instant::now();
    clock.paths[2].count = Some((0xff_fffe, 0xff_fff0));
    clock.paths[2].bytes = 0xffff_fff0;
    clock.remote = Some((t, 0xfffff1));
    let s = Stats {
        highest: 0x8200_0000_0100_0002,
        packets: 0xff_fff4,
        bytes: 0x1_0000_0001,
        received: 0x1000001,
        ..Default::default()
    };
    let (_, mut v) = report(2, &s, s.received + 18, true);
    v.extend([7; 16]);
    assert!(clock.expand(&v, t).is_none());
    clock.sent(2, s.highest + 1);
    let mut expected = report(2, &s, s.received + 18, false).1;
    expected.extend([7; 16]);
    assert_eq!(clock.expand(&v, t).unwrap(), expected);
    v[14..17].fill(255);
    assert_eq!(&clock.expand(&v, t).unwrap()[33..37], &[255; 4]);
}
