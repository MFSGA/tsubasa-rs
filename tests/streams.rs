use std::time::{Duration, Instant};
use tsubasa_wire_research::streams::{Connection, Event};

fn collect(c: &mut Connection, now: Instant) -> Vec<Vec<u8>> {
    std::iter::from_fn(|| c.poll_transmit(now)).collect()
}
#[test]
fn rebuild_open_after_reorder_and_fin() {
    let mut c = Connection::new(1, true);
    let mut s = Connection::new(1, false);
    c.set_initial_path(0, 1200, 0.03).unwrap();
    let id = c.open("test:80").unwrap();
    c.write(id, b"request").unwrap();
    c.finish(id).unwrap();
    let now = Instant::now();
    let mut p = collect(&mut c, now);
    assert_eq!(p.len(), 3);
    p.extend(collect(&mut c, now + Duration::from_millis(2)));
    assert!(p.len() >= 5);
    for n in [2, 1, 1, 3, 4, 0] {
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
    let final_report = c.poll_transmit(now).unwrap();
    assert_eq!(final_report[0], 0);
    s.receive(&final_report).unwrap();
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

#[test]
fn datagram_queued_before_open_and_delivered_once() {
    let mut c = Connection::new(111, true);
    let mut s = Connection::new(111, false);
    let id = c.open_udp("echo:7").unwrap();
    c.send_datagram(id, b"hello").unwrap();
    let t = Instant::now();
    let packets = collect(&mut c, t);
    assert_eq!(packets.len(), 2); // no proactive repairs on a clean path
    s.receive(&packets[1]).unwrap();
    assert!(s.poll_event().is_none());
    s.receive(&packets[0]).unwrap();
    s.receive(&packets[1]).unwrap();
    assert_eq!(
        s.poll_event(),
        Some(Event::Opened {
            id,
            target: "udp:echo:7".into()
        })
    );
    assert_eq!(
        s.poll_event(),
        Some(Event::Datagram {
            id,
            bytes: b"hello".to_vec()
        })
    );
    assert!(s.poll_event().is_none());
    let retried = collect(&mut c, t + Duration::from_millis(90));
    assert_eq!(retried, vec![packets[0].clone()]);
    let external = [1, 0, 0, 0, 111, 1, 11, 22];
    assert_eq!(
        tsubasa_wire_research::streams::datagram_token(&external).unwrap(),
        111
    );
    assert!(
        Connection::new(42, false)
            .receive_datagram_packet(&external)
            .is_err()
    );
    s.receive_datagram_packet(&external).unwrap();
    assert_eq!(
        s.poll_event(),
        Some(Event::Datagram {
            id,
            bytes: vec![11, 22]
        })
    );
}
#[test]
fn lost_datagram_and_parity_do_not_block_fin() {
    let mut c = Connection::new(7, true);
    c.set_initial_path(0, 1200, 0.03).unwrap();
    let mut s = Connection::new(7, false);
    let id = c.open_udp("echo:7").unwrap();
    c.send_datagram(id, b"lost").unwrap();
    c.finish(id).unwrap();
    let now = Instant::now();
    let p = collect(&mut c, now);
    assert!(p.len() >= 5); // OPEN, repairs, datagram, FIN
    s.receive(&p[0]).unwrap();
    s.receive(p.last().unwrap()).unwrap();
    assert!(matches!(s.poll_event(), Some(Event::Opened { .. })));
    assert_eq!(s.poll_event(), Some(Event::Finished { id }));
    assert_eq!(s.poll_event(), None);
    let report = s.poll_transmit(now).unwrap();
    c.receive(&report).unwrap();
    let ping = c.poll_transmit(now).unwrap();
    assert_eq!(ping, vec![p.len() as u8 + 1, 1, 6]);
    c.receive(&report).unwrap();
    assert!(c.poll_transmit(now).is_none());
    s.receive(&ping).unwrap();
    c.receive(&s.poll_transmit(now).unwrap()).unwrap();
    assert!(collect(&mut c, now + Duration::from_secs(1)).is_empty());
    c.set_packet_limit(1200).unwrap();
}
#[test]
fn gap_feedback_retries_before_timer() {
    let mut a = Connection::new(2, true);
    let mut b = Connection::new(2, false);
    let id = a.open("target").unwrap();
    a.write(id, &[7; 8192]).unwrap();
    let t = Instant::now();
    let p = collect(&mut a, t);
    for pkt in &p[1..] {
        b.receive(pkt).unwrap();
    }
    let report = b.poll_transmit(t).unwrap();
    a.receive(&report).unwrap();
    let repairs = collect(&mut a, t);
    assert_eq!(repairs.len(), 2);
    for pkt in repairs {
        assert_ne!(&pkt, &p[0]);
        b.receive(&pkt).unwrap();
    }
    assert_eq!(b.rebuilt_packets(), 1);
    assert!(matches!(b.poll_event(), Some(Event::Opened { .. })));
    a.receive(&report).unwrap();
    assert_eq!(a.poll_transmit(t), None);
}
