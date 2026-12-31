//! Local interop example. In production the embedding application owns keys,
//! address policy, peer selection and timeouts. This fixture never dials targets.
use std::{
    collections::BTreeMap,
    env,
    io::ErrorKind,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};
use tsubasa_wire_research::{
    session::{HybridCache, HybridResponder, R, Session},
    streams::{Connection, Event},
};

const PSK: [u8; 32] = [42; 32];
const SIZE: usize = 65536;
fn accept(sock: &UdpSocket) -> R<Session> {
    let mut responder = HybridResponder::with_streams();
    let mut b = [0; 601];
    loop {
        let (n, addr) = sock.recv_from(&mut b)?;
        let (replies, s) = responder.receive(addr.ip(), &b[..n], &PSK, false)?;
        for p in replies {
            sock.send_to(&p, addr)?;
        }
        if let Some(s) = s {
            sock.connect(addr)?;
            return Ok(s);
        }
    }
}
fn pattern(j: usize) -> Vec<u8> {
    (0..SIZE).map(|i| ((31 * i + 7 * j) % 251) as u8).collect()
}
fn main() -> R<()> {
    let args: Vec<_> = env::args().collect();
    let client = args[1] == "client";
    let addr: SocketAddr = args[2].parse()?;
    if !addr.ip().is_loopback() {
        return Err("local fixture".into());
    }
    let sock = UdpSocket::bind(if client { "127.0.0.1:0".parse()? } else { addr })?;
    let mut session = if client {
        sock.connect(addr)?;
        HybridCache::default().dial_streams(&sock, &PSK)?
    } else {
        accept(&sock)?
    };
    let peer = sock.peer_addr()?;
    sock.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut b = [0; 4096];
    let mut contents = BTreeMap::<u64, Vec<u8>>::new();
    let mut conn = None;
    let mut done = 0;
    let start = Instant::now();
    if client {
        let mut c = Connection::new(0x13572468, true);
        for j in 0..4 {
            let id = c.open("echo.test:7")?;
            contents.insert(id, vec![]);
            assert_eq!(c.write(id, &pattern(j))?, SIZE);
            c.finish(id)?;
        }
        conn = Some(c);
    }
    while start.elapsed() < Duration::from_secs(30) {
        session.flush(&sock, peer)?;
        if let Some(c) = &mut conn {
            while let Some(e) = c.poll_event() {
                match e {
                    Event::Opened { id, target } if !client && target == "echo.test:7" => {
                        contents.insert(id, vec![]);
                    }
                    Event::Data { id, bytes } => {
                        contents.get_mut(&id).ok_or("unopened")?.extend(bytes)
                    }
                    Event::Finished { id } => {
                        let mut body = contents.remove(&id).ok_or("missing stream")?;
                        if body.len() != SIZE {
                            return Err("stream size mismatch".into());
                        }
                        body.iter_mut().for_each(|x| *x ^= 255);
                        if client {
                            if body != pattern((id as usize - 1) / 2) {
                                return Err("content mismatch".into());
                            }
                        } else {
                            assert_eq!(c.write(id, &body)?, SIZE);
                            c.finish(id)?;
                        }
                        done += 1;
                    }
                    e => return Err(format!("unexpected stream event {e:?}").into()),
                }
            }
            c.set_rtt(session.smoothed_rtt());
            while let Some(p) = c.poll_transmit(Instant::now()) {
                session.send_stream_packet(&sock, peer, c.token(), &p)?;
            }
            if client && done == 4 {
                println!("verified 4 {} {}", 4 * SIZE, start.elapsed().as_micros());
                return Ok(());
            }
        }
        match sock.recv(&mut b) {
            Ok(n) if n >= 4 && b[..4] == session.id().to_be_bytes() => {
                session.receive(&b[..n])?;
                session.answer(&sock, peer)?;
                while let Some((token, p)) = session.take_stream_packet() {
                    let c = conn.get_or_insert_with(|| Connection::new(token, false));
                    if token != c.token() {
                        return Err("mismatched stream token".into());
                    }
                    c.receive(&p)?;
                }
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err("streams deadline".into())
}
