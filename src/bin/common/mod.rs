use std::{
    env,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
};
use tsubasa_wire_research::{
    keys::derive_psk,
    session::{HybridResponder, R, Session, dial_hybrid, dial_with_policy, respond_with_policy},
};
use zeroize::Zeroizing;

// Wait for socket readiness without adding a full timer tick to every datagram.
fn wait_for_io<'a>(sockets: impl Iterator<Item = &'a UdpSocket>, due: Option<Instant>) -> R<()> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds: Vec<_> = sockets
        .map(|sock| PollFd::new(sock, PollFlags::IN))
        .collect();
    let tick = Duration::from_millis(1);
    let timeout = due.map_or(tick, |at| {
        tick.min(at.saturating_duration_since(Instant::now()))
    });
    if !timeout.is_zero() {
        match poll(&mut fds, Some(&Timespec::try_from(timeout)?)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[derive(Copy, Clone, PartialEq)]
enum Handshake {
    Ordinary,
    Upgrade,
    Hybrid,
}

pub fn run(role: &str) -> R<()> {
    let client = role == "client";
    let args: Vec<_> = env::args().skip(1).collect();
    let option = if client { "-server" } else { "-upstream" };
    if args.len() < 4 || args[0] != "-listen" || args[2] != option {
        return Err(format!("expected -listen 127.0.0.1:PORT {option} 127.0.0.1:PORT").into());
    }
    let listen: SocketAddrV4 = args[1].parse()?;
    let dest: SocketAddrV4 = args[3].parse()?;
    if !listen.ip().is_loopback() || !dest.ip().is_loopback() || dest.port() == 0 {
        return Err("loopback addresses required".into());
    }
    let mut paths = 1usize;
    let mut mode = Handshake::Ordinary;
    let mut cc = false;
    let mut fec = false;
    let mut interval = Duration::from_secs(if client { 15 } else { 120 });
    let mut options = args[4..].iter();
    while let Some(flag) = options.next() {
        if matches!(flag.as_str(), "-pq" | "-hybrid") {
            if mode != Handshake::Ordinary {
                return Err("choose one handshake policy".into());
            }
            mode = if flag == "-pq" {
                Handshake::Upgrade
            } else {
                Handshake::Hybrid
            };
            continue;
        }
        if client && flag == "-paths" {
            paths = options.next().ok_or("missing path count")?.parse()?;
            if !(1..=16).contains(&paths) {
                return Err("expected 1 to 16 paths".into());
            }
            continue;
        }
        if flag == "-cc" {
            cc = true;
            continue;
        }
        if flag == "-fec" {
            fec = true;
            continue;
        }
        if flag != if client { "-keepalive" } else { "-idle" } {
            return Err("unsupported option".into());
        }
        let v = options.next().ok_or("missing duration")?;
        interval = if let Some(ms) = v.strip_suffix("ms") {
            Duration::from_millis(ms.parse()?)
        } else {
            Duration::from_secs(v.strip_suffix('s').unwrap_or(v).parse()?)
        };
    }
    let password = Zeroizing::new(env::var("TSUBASA_PASSWORD")?);
    if password.is_empty() {
        return Err("empty password".into());
    }
    let psk = derive_psk(password.as_bytes()).map_err(|_| "KDF")?;
    drop(password);
    let local = UdpSocket::bind(listen)?;
    if !client {
        if interval.is_zero() {
            interval = Duration::from_secs(120);
        }
        return serve(local, dest, &psk, interval, fec, cc, mode);
    }
    local.set_nonblocking(true)?;
    let mut connected = false;
    loop {
        let wire = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        wire.connect(dest)?;
        let result = if mode == Handshake::Hybrid {
            dial_hybrid(&wire, &psk, fec)
        } else {
            dial_with_policy(&wire, &psk, mode == Handshake::Upgrade)
        };
        if let Ok(mut session) = result {
            if cc {
                session.enable_cc()
            }
            if fec {
                session.enable_fec()
            }
            wire.set_nonblocking(true)?;
            let mut wires = vec![wire];
            for _ in 1..paths {
                let extra = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
                extra.connect(dest)?;
                extra.set_nonblocking(true)?;
                session.add_path(&extra)?;
                wires.push(extra);
            }
            if let Err(e) = exchange(&local, &wires, session, interval, &mut connected) {
                eprintln!("session ended: {e}");
            }
        }
    }
}

fn exchange(
    app: &UdpSocket,
    wires: &[UdpSocket],
    mut session: Session,
    interval: Duration,
    connected: &mut bool,
) -> R<()> {
    let wire = &wires[0];
    let addr = wire.peer_addr()?;
    let mut last = Instant::now();
    let mut missed = 0;
    let mut seq = 0u32;
    let mut buf = [0; 65536];
    loop {
        let mut idle = true;
        if !interval.is_zero()
            && last.elapsed()
                >= if missed == 0 {
                    interval
                } else {
                    interval.min(Duration::from_secs(1))
                }
        {
            if missed >= 3 {
                return Err("unanswered probes".into());
            }
            session.probe(wire)?;
            missed += 1;
            last = Instant::now();
        }
        session.flush(wire, addr)?;
        match app.recv_from(&mut buf) {
            Ok((n, peer)) => {
                if !*connected {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    app.connect(peer)?;
                    *connected = true;
                }
                session.send(wire, seq, &buf[..n])?;
                seq = seq.wrapping_add(1);
                idle = false;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        for inbound in wires {
            match inbound.recv(&mut buf) {
                Ok(n) => {
                    if let Ok(data) = session.receive(&buf[..n]) {
                        if session.closed() {
                            return Ok(());
                        }
                        missed = 0;
                        last = Instant::now();
                        session.answer(wire, wire.peer_addr()?)?;
                        if *connected {
                            for (_, message) in data {
                                app.send(&message)?;
                            }
                        }
                    }
                    idle = false;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
        }
        if idle {
            wait_for_io(std::iter::once(app).chain(wires), session.next_send())?;
        }
    }
}

struct Peer {
    session: Session,
    initial: std::net::SocketAddr,
    upstream: UdpSocket,
    seq: u32,
    last: std::time::Instant,
    hello: Vec<u8>,
    reply: Vec<u8>,
}

fn serve(
    wire: UdpSocket,
    dest: SocketAddrV4,
    psk: &[u8; 32],
    timeout: Duration,
    fec: bool,
    cc: bool,
    mode: Handshake,
) -> R<()> {
    use std::{collections::HashMap, net::IpAddr, time::Instant};
    let mut peers = HashMap::<(IpAddr, u32), Peer>::new();
    let mut hybrid = HybridResponder::with_fec(fec);
    let mut seen = HashMap::<[u8; 32], Instant>::new();
    wire.set_nonblocking(true)?;
    let mut buf = [0; 65536];
    loop {
        let mut idle = true;
        peers.retain(|_, p| p.last.elapsed() < timeout);
        match wire.recv_from(&mut buf) {
            Ok((n, addr)) if addr.ip().is_loopback() => {
                idle = false;
                if n < 4 {
                    continue;
                }
                let packet = &buf[..n];
                let key = (addr.ip(), u32::from_be_bytes(packet[..4].try_into()?));
                if packet.starts_with(&[0; 4]) && (128..=600).contains(&n) {
                    if mode != Handshake::Hybrid
                        && let Some((_, peer)) = peers
                            .iter()
                            .find(|(_, p)| p.initial == addr && p.hello == packet)
                    {
                        wire.send_to(&peer.reply, addr)?;
                        continue;
                    }
                    let public = packet[4..36].try_into()?;
                    seen.retain(|_, at| at.elapsed() < Duration::from_secs(241));
                    let used = seen.contains_key(&public);
                    if !used && (seen.len() >= 4096 || peers.len() >= 32) {
                        continue;
                    }
                    let result = if mode == Handshake::Hybrid {
                        hybrid.receive(addr.ip(), packet, psk, used)
                    } else if used {
                        continue;
                    } else {
                        respond_with_policy(packet, psk, mode == Handshake::Upgrade)
                            .map(|(reply, s)| (vec![reply], Some(s)))
                    };
                    let Ok((replies, new)) = result else { continue };
                    if let Some(mut session) = new {
                        if peers.contains_key(&(addr.ip(), session.id())) {
                            continue;
                        }
                        if cc {
                            session.enable_cc()
                        }
                        if fec {
                            session.enable_fec()
                        }
                        let upstream = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
                        upstream.connect(dest)?;
                        upstream.set_nonblocking(true)?;

                        seen.insert(public, Instant::now());
                        peers.insert(
                            (addr.ip(), session.id()),
                            Peer {
                                session,
                                initial: addr,
                                upstream,
                                seq: 0,
                                last: Instant::now(),
                                hello: packet.to_vec(),
                                reply: replies[0].clone(),
                            },
                        );
                    }
                    for reply in replies {
                        wire.send_to(&reply, addr)?;
                    }
                } else if let Some(peer) = peers.get_mut(&key)
                    && let Ok(data) = peer.session.receive_from(packet, addr)
                {
                    peer.last = Instant::now();
                    if peer.session.closed() {
                        peers.remove(&key);
                        continue;
                    }
                    peer.session.answer(&wire, peer.initial)?;
                    for (_, data) in data {
                        let _ = peer.upstream.send(&data);
                    }
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        for peer in peers.values_mut() {
            let addr = peer.initial;
            peer.session.flush(&wire, addr)?;
            if let Ok(n) = peer.upstream.recv(&mut buf) {
                peer.session.send_to(&wire, addr, peer.seq, &buf[..n])?;
                peer.last = Instant::now();
                peer.seq = peer.seq.wrapping_add(1);
                idle = false;
            }
        }
        if idle {
            wait_for_io(
                std::iter::once(&wire).chain(peers.values().map(|p| &p.upstream)),
                peers.values().filter_map(|p| p.session.next_send()).min(),
            )?;
        }
    }
}
