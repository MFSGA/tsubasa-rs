//! One-shot test of the ordinary authenticated format, local loopback only.
//! Not a proxy server: accepts one test datagram, echoes it, closes;
//! no destination selection, external bind, persistence, forwarding or disguise.
use std::{
    net::{Ipv4Addr, UdpSocket},
    process::Command,
    time::Duration,
};
use tsubasa_wire_research::{
    keys::derive_psk,
    session::{R, accept},
};
fn respond_once(sock: &UdpSocket) -> R<()> {
    let psk = derive_psk(b"offline-cross-test-only").map_err(|_| "KDF")?;
    let mut session = accept(sock, &psk)?;
    let mut buf = [0; 4096];
    let n = sock.recv(&mut buf)?;
    let (seq, payload) = session.open_sequenced(&buf[..n])?.ok_or("expected DATA")?;
    if seq != 7 || payload != b"synthetic-local-echo" {
        return Err("unexpected payload".into());
    }
    session.send(sock, 7, &payload)
}
#[test]
#[ignore = "requires pinned official Go client-core local test executable"]
fn official_go_client_core_echo() {
    let executable =
        std::env::var_os("TSUBASA_LOCAL_GO_ORACLE").expect("local test executable path");
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let mut child = Command::new(executable)
        .arg(port.to_string())
        .spawn()
        .unwrap();
    let result = respond_once(&socket);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    result.unwrap();
    assert!(status.success());
}
