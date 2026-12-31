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
