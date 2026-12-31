use std::{net::UdpSocket, time::Duration};
use tsubasa_wire_research::session::{accept, initiate, respond};

fn local() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
}

#[test]
fn fragmented_round_trip() {
    let server = local();
    let client = local();
    client.connect(server.local_addr().unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        let mut session = accept(&server, &[42; 32]).unwrap();
        let mut buf = [0; 1500];
        loop {
            let n = server.recv(&mut buf).unwrap();
            if let Some((seq, data)) = session.open_sequenced(&buf[..n]).unwrap() {
                assert_eq!(seq, 123);
                assert_eq!(data, vec![0xcd; 4096]);
                session.send(&server, 0, b"ack").unwrap();
                break;
            }
        }
    });
    let mut session = initiate(&client, &[42; 32]).unwrap();
    session.send(&client, 123, &[0xcd; 4096]).unwrap();
    let mut buf = [0; 1500];
    let n = client.recv(&mut buf).unwrap();
    assert_eq!(session.open(&buf[..n]).unwrap().unwrap(), b"ack");
    assert!(session.open(&buf[..n]).is_err());
    worker.join().unwrap();
}

#[test]
fn wrong_key_and_invalid_response_are_rejected() {
    let server = local();
    let client = local();
    client.connect(server.local_addr().unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        let mut buf = [0; 281];
        let (n, peer) = server.recv_from(&mut buf).unwrap();
        assert!(respond(&buf[..n], &[43; 32]).is_err());
        let (mut reply, _) = respond(&buf[..n], &[42; 32]).unwrap();
        reply[45] ^= 1;
        server.send_to(&reply, peer).unwrap();
    });
    assert!(initiate(&client, &[42; 32]).is_err());
    worker.join().unwrap();
}

#[test]
fn paced_datagram_reports_all_fragment_bytes() {
    let server = local();
    let client = local();
    client.connect(server.local_addr().unwrap()).unwrap();
    let worker = std::thread::spawn(move || {
        let mut session = accept(&server, &[73; 32]).unwrap();
        let mut wire = 0;
        let mut parts = 0;
        let mut buf = [0; 1600];
        loop {
            let n = server.recv(&mut buf).unwrap();
            wire += n as u64;
            parts += 1;
            if let Some((seq, body)) = session.open_sequenced(&buf[..n]).unwrap() {
                assert_eq!(seq, 42);
                assert_eq!(body, vec![81; 4096]);
                return (wire, parts);
            }
        }
    });
    let mut client_session = initiate(&client, &[73; 32]).unwrap();
    client_session.enable_cc();
    client_session.send(&client, 42, &[81; 4096]).unwrap();
    let (wire, parts) = worker.join().unwrap();
    let stats = client_session.datagram_stats();
    assert!(parts >= 3);
    assert_eq!(stats.emitted, 1);
    assert_eq!(stats.payload_bytes, 4096);
    assert!(stats.wire_bytes > 4096);
    assert_eq!(stats.wire_bytes, wire);
    assert_eq!((stats.held, stats.pending, stats.dropped), (0, 0, 0));
}
