use super::*;

mod admission;

fn pair() -> (Driver, StreamPeer<usize>, UdpSocket) {
    let (a, b) = crate::session::handshake_pair(true);
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    let listener = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    listener
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let driver = Driver::new(
        listener,
        sender.local_addr().unwrap(),
        StreamPeer::new(0, b, 7).unwrap(),
        0,
        Arc::new(Notify::new()),
    );
    (driver, StreamPeer::new(0, a, 7).unwrap(), sender)
}

fn datagrams(
    driver: &mut Driver,
    client: &mut StreamPeer<usize>,
    tx: &UdpSocket,
) -> (u64, Vec<Vec<u8>>) {
    let peer = driver.socket.local_addr().unwrap();
    let id = client.connection().open_udp("localhost:53").unwrap();
    client.flush(tx, peer).unwrap();
    let mut buf = [0; 2048];
    let (n, from) = driver.socket.recv_from(&mut buf).unwrap();
    driver.receive_listener(&mut buf[..n], from, Instant::now());
    let event = driver.shared.lock().link.connection().poll_event();
    assert!(matches!(event, Some(Event::Opened {id: n, ..}) if n == id));
    let mut frames = Vec::new();
    for seq in 0..3 {
        client
            .session_mut()
            .send_stream_datagram(tx, peer, seq, 7, id, &[seq as u8])
            .unwrap();
        let n = driver.socket.recv(&mut buf).unwrap();
        frames.push(buf[..n].to_vec());
    }
    (id, frames)
}

#[test]
fn a_busy_writer_preserves_datagram_order_until_the_end_of_the_turn() {
    let (mut driver, mut client, tx) = pair();
    let (id, mut frames) = datagrams(&mut driver, &mut client, &tx);
    let shared = Arc::clone(&driver.shared);
    let lock = shared.lock();
    let from = lock.remote;
    let initial = driver.heard;
    for frame in &mut frames[..2] {
        driver.receive_listener(frame, from, Instant::now());
    }
    drop(lock);
    assert_eq!(driver.heard, initial);
    assert_eq!(driver.pending.0.len(), 2);
    let at = Instant::now();
    driver.receive_listener(&mut frames[2], from, at);
    assert_eq!(driver.pending.0.len(), 3);
    assert!(shared.lock().link.connection().poll_event().is_none());
    driver.finish_input();
    assert_eq!(driver.heard, at);
    assert!(driver.pending.is_empty());
    for seq in 0..3u8 {
        let event = shared.lock().link.connection().poll_event();
        assert!(matches!(event, Some(Event::Datagram {id: n, bytes}) if n == id && bytes == [seq]));
    }
}

#[test]
fn finishing_input_preserves_the_last_authenticated_time_before_replacement() {
    let (mut driver, mut client, tx) = pair();
    let (id, mut frames) = datagrams(&mut driver, &mut client, &tx);
    let shared = Arc::clone(&driver.shared);
    let lock = shared.lock();
    let at = Instant::now();
    driver.receive_listener(&mut frames[0], lock.remote, at);
    // A replay in a later slot cannot renew the session.
    driver.receive_listener(&mut frames[0], lock.remote, at + Duration::from_secs(1));
    drop(lock);
    let (next, mut candidate) = crate::session::handshake_pair(true);
    let now = Instant::now();
    client.replace(&0, next, now).unwrap();
    client
        .flush(&tx, driver.socket.local_addr().unwrap())
        .unwrap();
    let mut data = [0; 2048];
    let n = driver.socket.recv(&mut data).unwrap();
    candidate.receive(&data[..n]).unwrap();
    assert_eq!(
        candidate.replaces(),
        Some(shared.lock().link.session().id())
    );

    driver.finish_input();
    assert_eq!(driver.heard, at);
    shared.lock().link.replace(&0, candidate, now).unwrap();
    let event = shared.lock().link.connection().poll_event();
    assert!(matches!(event, Some(Event::Datagram {id:n, bytes}) if n==id && bytes==[0]));
    assert!(shared.lock().link.connection().poll_event().is_none());
}

#[test]
fn invalid_held_input_does_not_renew_idle_or_arm_a_timer() {
    let (mut driver, _, tx) = pair();
    let from = tx.local_addr().unwrap();
    let shared = Arc::clone(&driver.shared);
    let initial = driver.heard;
    driver.next = None;
    shared.dirty.store(false, Ordering::Release);
    let due = driver.deadline();
    let now = Instant::now();
    let lock = shared.lock();
    for _ in 0..BATCH {
        driver.receive_listener(&mut [0; 4], from, now);
    }
    drop(lock);
    assert_eq!(driver.drive(now, None).unwrap(), 0);
    assert!(driver.pending.is_empty());
    assert_eq!(driver.heard, initial);
    assert_eq!(driver.deadline(), due);
}

#[test]
fn held_packets_drive_an_idle_reader_once_even_without_a_notification() {
    let (mut driver, mut client, tx) = pair();
    let (id, mut frames) = datagrams(&mut driver, &mut client, &tx);
    let shared = Arc::clone(&driver.shared);
    let queue = Inbox::default();
    driver.next = None;
    shared.dirty.store(false, Ordering::Release);
    let next = || {
        queue.poll(
            &mut Context::from_waker(Waker::noop()),
            &shared.closed,
            VecDeque::pop_front,
        )
    };
    assert!(next().is_pending());
    let mut state = shared.lock();
    state.flows.insert(
        id,
        Channel {
            udp: Some(queue.clone()),
            ..Channel::default()
        },
    );
    let now = Instant::now();
    for frame in &mut frames {
        driver.receive_listener(frame, state.remote, now);
    }
    drop(state);
    assert_eq!(driver.drive(now, None).unwrap(), 1);
    assert_eq!(driver.heard, now);
    assert!(driver.pending.is_empty());
    for seq in 0..3u8 {
        assert!(matches!(next(), Poll::Ready(Ok(bytes)) if bytes == [seq]));
    }
    assert!(next().is_pending());
}

#[test]
fn the_last_gro_group_cannot_overfill_the_pending_queue() {
    let (mut driver, mut client, tx) = pair();
    let (id, mut frames) = datagrams(&mut driver, &mut client, &tx);
    let shared = Arc::clone(&driver.shared);
    let state = shared.lock();
    let from = state.remote;
    let at = Instant::now();
    driver.receive_listener(&mut frames[0], from, at);
    for _ in 1..BATCH {
        driver.receive_listener(&mut [0; 4], from, at);
    }
    drop(state);
    assert_eq!(driver.pending.0.len(), BATCH);
    driver.receive_listener(&mut frames[1], from, Instant::now());
    assert!(driver.pending.is_empty());
    for seq in 0..2u8 {
        let event = shared.lock().link.connection().poll_event();
        assert!(matches!(event, Some(Event::Datagram {id: n, bytes}) if n == id && bytes == [seq]));
    }
}
