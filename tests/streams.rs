use std::time::{Duration, Instant};
use tsubasa_wire_research::streams::{Connection, Event};

fn collect(c: &mut Connection, now: Instant) -> Vec<Vec<u8>> {
    std::iter::from_fn(|| c.poll_transmit(now)).collect()
}
#[test]
fn rebuild_open_after_reorder_and_fin() {
    let mut c = Connection::new(1, true);
    let mut s = Connection::new(1, false);
    let id = c.open("test:80").unwrap();
    c.write(id, b"request").unwrap();
    c.finish(id).unwrap();
    let now = Instant::now();
    let p = collect(&mut c, now);
    assert_eq!(p.len(), 4);
    for n in [2, 1, 1, 3, 0] {
        s.receive(&p[n]).unwrap();
    }
    assert_eq!(s.rebuilt_packets(), 1);
    assert_eq!(
        s.poll_event(),
        Some(Event::Opened {
            id,
            target: "test:80".into()
        })
    );
    assert_eq!(
        s.poll_event(),
        Some(Event::Data {
            id,
            bytes: b"request".to_vec()
        })
    );
    assert_eq!(s.poll_event(), Some(Event::Finished { id }));
    assert_eq!(s.poll_event(), None);
    assert!(s.release(id).is_err());
    s.finish(id).unwrap();
    s.release(id).unwrap();
    for r in collect(&mut s, now) {
        c.receive(&r).unwrap();
    }
    assert_eq!(c.poll_event(), Some(Event::Finished { id }));
    assert!(c.next_send().is_none());
    c.release(id).unwrap();
}

#[test]
fn credit_updates() {
    let mut c = Connection::new(42, true);
    c.receive(&[1, 0, 14, 4, 7]).unwrap();
    let a = c.open("one").unwrap();
    let b = c.open("two").unwrap();
    assert_eq!(c.write(a, b"012345").unwrap(), 4);
    assert_eq!(c.write(b, b"abcd").unwrap(), 3);
    assert_eq!(c.write(b, b"x").unwrap(), 0);
    c.receive(&[2, 0, 3, 0, 20, 3, 3, 10]).unwrap();
    assert_eq!(c.write(b, b"x").unwrap(), 1);
}
#[test]
fn reset_and_fairness() {
    let mut c = Connection::new(42, true);
    let a = c.open("one").unwrap();
    c.write(a, b"first").unwrap();
    let b = c.open("two").unwrap();
    let mut s = Connection::new(42, false);
    let now = Instant::now();
    let p = collect(&mut c, now);
    for packet in &p {
        s.receive(packet).unwrap();
    }
    assert!(matches!(s.poll_event(),Some(Event::Opened{id,..}) if id==a));
    assert!(matches!(s.poll_event(),Some(Event::Opened{id,..}) if id==b));
    s.reset(a, 5).unwrap();
    for r in collect(&mut s, now) {
        c.receive(&r).unwrap();
    }
    assert_eq!(c.poll_event(), Some(Event::Reset { id: a, code: 5 }));
    c.receive(&s.close()).unwrap();
    assert_eq!(c.poll_event(), Some(Event::Closed));
    assert!(c.open("closed").is_err());
}

#[test]
fn timed_recovery_of_multiple_losses() {
    let mut c = Connection::new(5, true);
    let mut s = Connection::new(5, false);
    let id = c.open("echo").unwrap();
    c.write(id, &[4; 1234]).unwrap();
    c.finish(id).unwrap();
    let now = Instant::now();
    let p = collect(&mut c, now);
    for packet in &p[2..] {
        s.receive(packet).unwrap();
    }
    assert!(s.poll_event().is_none());
    assert!(collect(&mut c, now + Duration::from_millis(59)).is_empty());
    for packet in collect(&mut c, now + Duration::from_millis(60)) {
        s.receive(&packet).unwrap();
    }
    assert!(matches!(s.poll_event(), Some(Event::Opened { .. })));
    let mut body = vec![];
    while let Some(Event::Data { bytes, .. }) = s.poll_event() {
        body.extend(bytes);
    }
    assert_eq!(body, vec![4; 1234]);
    assert!(s.poll_event().is_none());
}
#[test]
fn bounded_parser() {
    for bad in [
        vec![],
        vec![255; 20],
        vec![1, 2],
        vec![0, 9, 1],
        vec![1, 0, 24, 1, 1, 0],
        vec![1, 0, 1, 0, 1, 0, 5, 4],
        vec![0; 2049],
    ] {
        assert!(Connection::new(3, false).receive(&bad).is_err());
    }
}
