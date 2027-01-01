//! Carry any delivery reports owed to the other endpoint on ordinary
//! traffic, without changing an authenticated length probe.
use super::*;

pub(super) fn report_size(short: bool, bitmap: bool) -> usize {
    // One type octet, one length, the counters and optional delivery map.
    2 + if short { 17 } else { 37 } + if bitmap { 16 } else { 0 }
}

impl Stats {
    pub(super) fn request(&mut self, now: Instant, keep: bool) {
        // A subsequent KEEP must not postpone the first one's deadline.
        // A report due for data always takes precedence.
        if !keep {
            self.wait = None;
        } else if !self.requested {
            self.wait = Some(now + std::time::Duration::from_millis(20));
        }
        self.requested = true;
    }
}

#[test]
fn keep_feedback_yields_to_data_and_never_moves_later() {
    let mut s = Stats::default();
    let now = Instant::now();
    let ms = std::time::Duration::from_millis;
    s.request(now, true);
    s.request(now + ms(8), true);
    assert_eq!(s.wait, Some(now + ms(20)));
    s.request(now + ms(11), false);
    assert!(s.requested && s.wait.is_none());
    s.request(now + ms(16), true);
    assert!(s.requested && s.wait.is_none());
}

impl Session {
    pub(super) fn ride_reports(&mut self, path: usize, frame: &mut Vec<u8>) {
        self.ride_reports_at(path, frame, 0)
    }
    pub(super) fn ride_reports_at(&mut self, path: usize, frame: &mut Vec<u8>, offset: usize) {
        if !self.routes.entries.iter().any(|r| r.stats.requested) {
            return;
        }
        let has_fields = frame[offset] & 128 != 0;
        let short = self.caps & BRIEF != 0;
        let mut room = self.shape().behind(frame.len() - offset);
        if !has_fields {
            room = room.saturating_sub(2);
        }
        let mut length = 0u16;
        for id in std::iter::once(path).chain((0..self.routes.entries.len()).filter(|i| *i != path))
        {
            if room < report_size(short, false) {
                break;
            }
            let s = &mut self.routes.entries[id].stats;
            if !std::mem::take(&mut s.requested) {
                continue;
            }
            if length == 0 && has_fields {
                let pos = frame.len() - 2;
                length = u16::from_be_bytes(frame[pos..].try_into().unwrap());
                frame.truncate(pos);
            }
            let (tag, value) = self.delivery_report(id, room >= report_size(short, true));
            length += (2 + value.len()) as u16;
            room -= 2 + value.len();
            frame.extend([tag, value.len() as u8]);
            frame.extend(value);
        }
        if length != 0 {
            frame[offset] |= 128;
            frame.extend(length.to_be_bytes());
        }
    }
}

#[test]
fn delivery_reports_travel_with_data_and_respect_the_limit() {
    let (mut session, _) = migration::streams_pair();
    session.caps |= BRIEF;
    let now = Instant::now();
    let cap = session.outbound_max() as usize - session.overhead();
    let mut f = vec![1; cap - 20];
    let s = &mut session.routes.entries[0].stats;
    s.packets = 1;
    s.probe = true;
    s.request(now, true);
    session.ride_reports(0, &mut f);
    assert_eq!(f[0], 1);
    assert!(session.routes.entries[0].stats.requested);
    f.pop();
    session.ride_reports(0, &mut f);
    assert_eq!(f.len(), cap);
    assert_eq!(&f[cap - 21..cap - 19], &[5, 17]);
    let s = &mut session.routes.entries[0].stats;
    assert!(!s.requested && s.wait.is_none() && s.probe);
    s.request(now, true);
    let mut f = vec![0x83, 23, 6, 0, 1, 0, 0, 1, 0, 0, 8];
    session.ride_reports(0, &mut f);
    let d = decode(&f).unwrap();
    assert_eq!(d.fields.len(), 2);
    assert_eq!(d.fields[0].tag, 23);
    assert_eq!(d.fields[1].value.len(), 33);
    assert!(!session.routes.entries[0].stats.probe);
}

#[test]
fn opening_trace() {
    let (mut client, mut server) = migration::streams_pair();
    let addr = "127.0.0.1:4009".parse().unwrap();
    for i in 0..512 {
        let id = i % crate::auth::PATHS;
        let want = i / crate::auth::PATHS % 2 == 0;
        let mut keep = vec![0; 1 + if want { 0 } else { i % 8 }];
        keep[0] = if want { 0x43 } else { 3 };
        let (msg, _) = client.tx.seal_counted(id, &keep).unwrap();
        server.receive_from(&msg, addr).unwrap();
        let mut answered = -1;
        for (path, route) in server.routes.entries.iter_mut().enumerate() {
            let s = &mut route.stats;
            if s.requested && s.wait.is_none() {
                s.requested = false;
                answered = path as i32;
            }
        }
        println!("hello {i} {id} {want} {answered}");
    }
}
