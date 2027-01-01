use super::*;

fn admit(
    driver: &mut Driver,
    at: Instant,
    tx: &mpsc::Sender<Incoming>,
    name: &str,
    remaining: &mut usize,
) {
    let user = Arc::from(name);
    let batch = Admission {
        tx,
        user: &user,
        remaining,
    };
    assert_eq!(driver.drive(at, Some(batch)).unwrap(), 0);
}

fn queue_opens(driver: &mut Driver, client: &mut StreamPeer<usize>, count: usize, now: Instant) {
    for _ in 0..count {
        client.connection().open_udp("localhost:53").unwrap();
    }
    deliver(driver, client, now);
}

fn deliver(driver: &mut Driver, client: &mut StreamPeer<usize>, now: Instant) {
    while let Some(packet) = client.connection().poll_transmit(now) {
        driver
            .shared
            .lock()
            .link
            .connection()
            .receive_at(&packet, now)
            .unwrap();
    }
}

#[test]
fn a_partial_admission_turn_resumes_without_new_input_or_a_reader() {
    let (mut driver, mut client, _tx) = pair();
    let (tx, mut rx) = mpsc::channel(2);
    let now = Instant::now();
    queue_opens(&mut driver, &mut client, 5, now);
    let mut held = Vec::new();
    for expected in [2, 2, 1] {
        let mut remaining = 2;
        admit(&mut driver, now, &tx, "one", &mut remaining);
        assert_eq!(remaining, 2 - expected);
        assert_eq!(rx.len(), expected);
        if remaining == 0 {
            assert!(driver.deadline() <= now);
        }
        while let Ok(flow) = rx.try_recv() {
            assert!(matches!(flow.flow, Flow::Udp(_)));
            held.push(flow);
        }
    }
    assert_eq!(held.len(), 5);
}

#[test]
fn a_full_incoming_queue_still_rejects_excess_opens() {
    let (mut driver, mut client, _tx) = pair();
    let (tx, mut rx) = mpsc::channel(1);
    let now = Instant::now();
    queue_opens(&mut driver, &mut client, 3, now);
    let mut remaining = 2;
    admit(&mut driver, now, &tx, "one", &mut remaining);
    assert_eq!(remaining, 1);
    assert!(rx.try_recv().is_ok());
    driver.activate(now);
    admit(&mut driver, now, &tx, "one", &mut remaining);
    assert!(rx.try_recv().is_err());
}

#[test]
fn rejecting_a_handoff_before_buffered_data_does_not_leak_the_stream_slot() {
    for udp in [true, false] {
        let (mut driver, mut client, _tx) = pair();
        let (tx, mut rx) = mpsc::channel(1);
        let at = Instant::now();
        let id = if udp {
            let id = client.connection().open_udp("host:53").unwrap();
            client.connection().send_datagram(id, b"pending").unwrap();
            id
        } else {
            let id = client.connection().open("host:80").unwrap();
            client.connection().write(id, b"pending").unwrap();
            id
        };
        deliver(&mut driver, &mut client, at);
        admit(&mut driver, at, &tx, "one", &mut 1);
        match rx.try_recv().unwrap().flow {
            Flow::Udp(f) => f.reset(),
            Flow::Tcp(s) => s.reset(),
        }
        assert!(!driver.shared.lock().flows.contains_key(&id));
        admit(&mut driver, at, &tx, "one", &mut 1);
        let mut state = driver.shared.lock();
        let conn = state.link.connection();
        let next = conn.take_event();
        let released = conn.finish(id).is_err();
        drop(state);
        assert!(next.is_none());
        assert!(released, "rejected flow is still present, udp={udp}");
    }
}

#[test]
fn sessions_share_the_remaining_handoffs_in_one_listener_turn() {
    let now = Instant::now();
    let (tx, mut rx) = mpsc::channel(4);
    let mut left = 3;
    let mut peers = [pair(), pair()];
    for (i, (driver, client, _)) in peers.iter_mut().enumerate() {
        queue_opens(driver, client, 2, now);
        let user = if i == 0 { "one" } else { "two" };
        admit(driver, now, &tx, user, &mut left);
    }
    assert_eq!(left, 0);
    assert_eq!(rx.len(), 3);
    left = 3;
    admit(&mut peers[1].0, now, &tx, "two", &mut left);
    assert_eq!(left, 2);
    for name in ["one", "one", "two", "two"] {
        assert_eq!(&*rx.try_recv().unwrap().user, name);
    }
}

#[test]
fn a_terminal_event_after_a_handoff_reaches_the_new_handle() {
    for reset in [false, true] {
        let (mut driver, mut client, _tx) = pair();
        let (tx, mut rx) = mpsc::channel(1);
        let at = Instant::now();
        let id = client.connection().open("host:80").unwrap();
        deliver(&mut driver, &mut client, at);
        if reset {
            client.connection().reset(id, 1).unwrap();
        } else {
            client.connection().finish(id).unwrap();
        }
        deliver(&mut driver, &mut client, at);
        admit(&mut driver, at, &tx, "one", &mut 1);
        let incoming = rx.try_recv().unwrap();
        assert!(!driver.shared.lock().flows[&id].eof);
        admit(&mut driver, at, &tx, "one", &mut 1);
        let flags = {
            let state = driver.shared.lock();
            (state.flows[&id].eof, state.flows[&id].error)
        };
        assert_eq!(flags, (true, reset));
        drop(incoming);
        assert!(driver.shared.lock().link.connection().finish(id).is_err());
    }
}
