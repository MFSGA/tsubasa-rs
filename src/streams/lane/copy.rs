//! A short reliable write may benefit from one more delivery path.
//! The copy shares its packet number and coded region with the original.
use super::*;
use rand_core::{OsRng, RngCore};

pub(super) const ROOM: usize = 4;
const OLD_NEWS: Duration = Duration::from_secs(1);

pub(crate) struct Transmission {
    pub id: usize,
    pub data: Vec<u8>,
    pub copies: Vec<(usize, Vec<u8>)>,
}

// The gain of a timely alternate is the chance it saves a round trip,
// discounted by its extra arrival delay and transmission time. Stale
// alternatives are sampled once, stopping at the first current path.
fn alternatives(
    clock: &Clock,
    views: &[View],
    first: View,
    size: usize,
    max: usize,
    now: Instant,
) -> Vec<usize> {
    let at = lane(clock, &first).arrival(size, 2, now);
    let mut used = 1u32 << first.id;
    let mut ids = Vec::new();
    for _ in 0..max {
        let Some((l, soonest)) = views
            .iter()
            .filter(|o| !o.stale && used & (1 << o.id) == 0)
            .map(|p| {
                let l = lane(clock, p);
                (l, l.arrival(size, 2, now))
            })
            .min_by_key(|&(_, at)| at)
        else {
            break;
        };
        let old = l
            .path
            .heard
            .is_none_or(|t| now.saturating_duration_since(t) > OLD_NEWS);
        let saved = nanos(first.budget.srtt).saturating_sub(soonest.saturating_sub(at).max(0));
        if !old
            && first.own_loss * (1. - l.path.own_loss) * (saved as f64) < l.duration(size) as f64
        {
            break;
        }
        used |= 1 << l.path.id;
        ids.push(l.path.id);
        if !old {
            break;
        }
    }
    ids
}

impl Connection {
    pub(super) fn copies(
        &mut self,
        views: &[View],
        primary: View,
        packet: &[u8],
        count: usize,
        now: Instant,
    ) -> R<Vec<(usize, Vec<u8>)>> {
        let (reports, own) = wire::parts(packet)?;
        let size = reports.len() + own.len();
        let Some(room) = self.mtu.checked_sub(size + ROOM) else {
            return Ok(vec![]);
        };
        let paths = alternatives(&self.clock, views, primary, size, count, now);
        let mut out = Vec::with_capacity(paths.len());
        for id in paths {
            let extra = 1 + room.min(OsRng.next_u32() as usize % (8 * ROOM));
            let mut data = Vec::with_capacity(size + ROOM + extra);
            data.push(0);
            put(&mut data, (reports.len() + extra) as u64);
            data.extend(reports);
            data.resize(data.len() + extra, 21);
            data.extend(own);
            debug_assert!(data.len() <= self.mtu);
            let wire = data.len() + primary.budget.overhead;
            let t = &mut self.clock.ticks[id];
            t.last = Some(now);
            t.pace(wire, self.clock.last_rate, now);
            t.bytes = t.bytes.saturating_add(wire);
            self.encoder.stats.copies += 1;
            out.push((id, data));
        }
        Ok(out)
    }
}

#[test]
fn copy_choices() {
    let now = Instant::now();
    for n in 0..512 {
        let clock = Clock::default();
        let mut paths = vec![];
        for id in 0..4 {
            let mut p = example(id);
            let k = (n + 1) * (id + 1);
            p.own_loss = (k % 24) as f64 / 100.;
            p.budget.srtt = Duration::from_millis((10 + k % 45) as u64);
            p.bandwidth = (1 + k % 11) as f64 * 500000.;
            p.low = (k % 19) as i64 * 500000;
            p.out = p.low;
            p.heard = Some(now - Duration::from_millis((k % 4 * 450) as u64));
            paths.push(p);
        }
        let chosen = alternatives(
            &clock,
            &paths,
            paths[0],
            (n * 101) % 1400 + 1,
            (n % 4).max(1),
            now,
        );
        let code = chosen.iter().fold(0, |a, id| a * 10 + id);
        println!("copies {n} {code}");
    }
}

#[test]
fn duplicate_is_coded_once_and_can_arrive_in_either_order() {
    for first in [false, true] {
        let now = Instant::now();
        let mut c = Connection::new(5, true);
        let id = c.open("echo:7").unwrap();
        c.write(id, &[98; 2000]).unwrap();
        let mut v = [example(0), example(1)];
        for p in &mut v {
            p.policy.compact = true;
        }
        c.prepare_paths(&v, 2, now);
        let tx = c.poll_on(&v, now, 2, 0, 0).unwrap().unwrap();
        assert_eq!(tx.copies.len(), 1);
        let (other, copy) = &tx.copies[0];
        assert_ne!(tx.id, *other);
        assert!(copy.len() <= c.packet_limit());
        let original = wire::parse(&tx.data).unwrap();
        let decoded = wire::parse(copy).unwrap();
        assert!(decoded.copy);
        assert_eq!(decoded.own, original.own);
        assert_eq!(c.coding_stats().sources, 1);
        assert_eq!(c.coding_stats().copies, 1);
        let mut peer = Connection::new(5, false);
        let mut transmissions = [(tx.id, &tx.data), (*other, copy)];
        if first {
            transmissions.reverse();
        }
        for (path, bytes) in transmissions {
            peer.receive_on(path as u8, bytes, now).unwrap();
        }
        let mut count = 0;
        while let Some(e) = peer.poll_event() {
            if matches!(e, Event::Data { .. }) {
                count += 1;
            }
        }
        assert_eq!(count, 1);
    }
}

#[test]
fn alternate_keeps_report_prefix_and_respects_limit() {
    let mut c = Connection::new(5, true);
    c.set_packet_limit(1200).unwrap();
    c.clock.last_rate = 1e6;
    let v = [example(0), example(1)];
    // Prefix with 126 one-byte COPY markers to exercise a length varint
    // that may grow by one byte when the next copy is marked.
    let mut data = vec![0, 126];
    data.resize(128, 21);
    data.extend([2, 0, 6]);
    let copy = c.copies(&v, v[0], &data, 1, Instant::now()).unwrap();
    let parsed = wire::parse(&copy[0].1).unwrap();
    assert!(parsed.copy);
    assert_eq!(parsed.own, &[2, 0, 6]);
    let (reports, _) = wire::parts(&copy[0].1).unwrap();
    assert!(reports.len() > 126 && reports.iter().all(|&b| b == 21));
    data.resize(1200, 6);
    assert!(
        c.copies(&v, v[0], &data, 1, Instant::now())
            .unwrap()
            .is_empty()
    );
}
