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
    relay::tune_buffers,
    session::{HybridCache, HybridResponder, R, Session},
    streams::{Connection, Event},
};

const PSK: [u8; 32] = [42; 32];
const SIZE: usize = 65536;
fn accept(sock: &UdpSocket, mode: Option<bool>) -> R<Session> {
    let mut responder = mode.map_or_else(
        HybridResponder::with_streams,
        HybridResponder::with_stream_datagrams,
    );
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
    tune_buffers(&sock);
    let brief = args.get(3).is_some_and(|s| s == "brief");
    let mixed = args.get(3).is_some_and(|s| s == "mixed");
    let mut seen = 0u64;
    let mut first_udp = None;
    let mut last_udp = 0;
    let mut tcp_us = 0;
    let mut longest = 0;
    let mut waiting = BTreeMap::new();
    let mut delayed = vec![];
    let mut last = 0;
    let mode = args.get(3).map(|mode| mode == "packet");
    let mut session = if client {
        sock.connect(addr)?;
        if let Some(separate) = mode {
            HybridCache::default().dial_datagrams(&sock, &PSK, separate)?
        } else {
            HybridCache::default().dial_streams(&sock, &PSK)?
        }
    } else {
        accept(&sock, mode)?
    };
    if mode != Some(true) {
        session.enable_cc();
    }
    let peer = sock.peer_addr()?;
    sock.set_read_timeout(Some(Duration::from_millis(1)))?;
    let mut b = [0; 4096];
    let mut requests = BTreeMap::<u64, u8>::new();
    let mut outgoing = vec![];
    let mut seq = 0;
    if let Some(packets) = mode {
        assert_eq!(session.separate_datagrams(), packets);
    }
    let mut contents = BTreeMap::<u64, Vec<u8>>::new();
    let test_last = std::env::var_os("TSUBASA_TEST_LAST").is_some();
    let mut backgrounds = 0;
    let mut conn = None;
    let mut done = 0;
    let start = Instant::now();
    if client {
        let mut c = Connection::new(0x13572468, true);
        if test_last {
            session.update_stream(&mut c)?;
        }
        for j in 0..if mixed { 8 } else { 4 } {
            if mode.is_some() && (!mixed || j >= 4) {
                let j = j % 4;
                let id = c.open_udp("echo.test:7")?;
                requests.insert(id, (16 * j) as u8);
                for i in 0..if brief { 16 } else { 1 } {
                    let batch = if mixed { &mut delayed } else { &mut outgoing };
                    batch.push((id, vec![(16 * j + i) as u8; 512]));
                }
                continue;
            }
            let id = if test_last && j == 3 {
                c.open_last("echo.test:7")?
            } else {
                c.open("echo.test:7")?
            };
            contents.insert(id, vec![]);
            assert_eq!(c.write(id, &pattern(j))?, SIZE);
            c.finish(id)?;
        }
        conn = Some(c);
    }
    'serve: while start.elapsed() < Duration::from_secs(30) {
        session.flush(&sock, peer)?;
        if let Some(c) = &mut conn {
            while let Some(e) = c.poll_event() {
                match e {
                    Event::Opened { target, .. } if !client && target == "udp:echo.test:7" => {}
                    Event::Datagram { id, mut bytes } => {
                        bytes.iter_mut().for_each(|b| *b ^= 255);
                        if client {
                            let index = requests.get_mut(&id).ok_or("unknown UDP flow")?;
                            if brief {
                                let n = bytes[0];
                                assert_eq!(n / 16, *index / 16);
                                assert_eq!(bytes, vec![n; 512]);
                                assert_eq!(seen & (1 << n), 0);
                                seen |= 1 << n;
                                last = start.elapsed().as_micros();
                                continue;
                            }
                            if mixed {
                                last_udp = start.elapsed().as_micros();
                                first_udp.get_or_insert(last_udp);
                                longest = longest.max(last_udp - waiting.remove(&id).unwrap());
                            }
                            assert_eq!(bytes, vec![*index; 512]);
                            *index += 1;
                            if *index % 16 == 0 {
                                c.finish(id)?;
                                done += 1;
                            } else {
                                outgoing.push((id, vec![*index; 512]));
                            }
                        } else {
                            outgoing.push((id, bytes));
                        }
                    }
                    Event::Opened { id, target } if !client && target == "echo.test:7" => {
                        backgrounds += usize::from(c.is_last(id));
                        contents.insert(id, vec![]);
                        if test_last && contents.len() + done == 4 {
                            assert_eq!(backgrounds, 1);
                        }
                    }
                    Event::Data { id, bytes } => {
                        contents.get_mut(&id).ok_or("unopened")?.extend(bytes)
                    }
                    Event::Finished { id } if mode.is_some() && !contents.contains_key(&id) => {
                        c.finish(id)?;
                        c.release(id)?;
                    }
                    Event::Finished { id } => {
                        let mut body = contents.remove(&id).ok_or("missing stream")?;
                        if body.len() != SIZE {
                            return Err("stream size mismatch".into());
                        }
                        body.iter_mut().for_each(|x| *x ^= 255);
                        if client {
                            tcp_us = start.elapsed().as_micros();
                            if body != pattern((id as usize - 1) / 2) {
                                return Err("content mismatch".into());
                            }
                        } else {
                            assert_eq!(c.write(id, &body)?, SIZE);
                            c.finish(id)?;
                        }
                        done += 1;
                    }
                    Event::Closed if !client => {
                        // The peer has sent GONE. Keep the authenticated session
                        // available for a fresh token, dropping this token's work.
                        conn = None;
                        contents.clear();
                        outgoing.clear();
                        continue 'serve;
                    }
                    e => return Err(format!("unexpected stream event {e:?}").into()),
                }
            }
            if mixed && start.elapsed() >= Duration::from_millis(8) {
                outgoing.append(&mut delayed);
            }
            if !session.separate_datagrams() {
                for (id, payload) in outgoing.drain(..) {
                    if client && mixed {
                        waiting.insert(id, start.elapsed().as_micros());
                    }
                    c.send_datagram(id, &payload)?;
                }
            }
            session.update_stream(c)?;
            while let Some(p) = c.poll_transmit(Instant::now()) {
                session.send_stream_packet(&sock, peer, c.token(), &p)?;
            }
            for (id, payload) in outgoing.drain(..) {
                session.send_stream_datagram(&sock, peer, seq, c.token(), id, &payload)?;
                seq += 1;
            }
            if client && brief && start.elapsed() >= Duration::from_millis(1100) {
                let a = c.coding_stats();
                println!(
                    "verified 4 {} {last} {} {} {} {} {} {}",
                    seen.count_ones() * 512,
                    a.datagram_sources,
                    a.datagram_groups,
                    a.datagram_repairs,
                    a.dropped_datagrams,
                    a.abandoned_datagrams,
                    c.rebuilt_packets()
                );
                return Ok(());
            }
            if client && mixed && done == 8 {
                println!(
                    "verified 8 294912 {} {tcp_us} {} {last_udp} {longest}",
                    start.elapsed().as_micros(),
                    first_udp.unwrap()
                );
                return Ok(());
            }
            if client && !mixed && done == 4 && mode.is_some() {
                println!("verified 4 32768 {}", start.elapsed().as_micros());
                return Ok(());
            }
            if client && !mixed && done == 4 {
                println!("verified 4 {} {}", 4 * SIZE, start.elapsed().as_micros());
                return Ok(());
            }
        }
        match sock.recv(&mut b) {
            Ok(n) if n >= 4 && b[..4] == session.id().to_be_bytes() => {
                for (_, data) in session.receive(&b[..n])? {
                    let token = tsubasa_wire_research::streams::datagram_token(&data)?;
                    conn.get_or_insert_with(|| Connection::new(token, false))
                        .receive_datagram_packet(&data)?;
                }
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
