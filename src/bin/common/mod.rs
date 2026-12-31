use std::{
    env,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::Duration,
};
use tsubasa_wire_research::{
    keys::derive_psk,
    session::{R, Session, initiate, respond},
};
use zeroize::Zeroizing;

pub fn run(role: &str) -> R<()> {
    let client = role == "client";
    let args: Vec<_> = env::args().skip(1).collect();
    let option = if client { "-server" } else { "-upstream" };
    if args.len() != 4 || args[0] != "-listen" || args[2] != option {
        return Err(format!("expected -listen 127.0.0.1:PORT {option} 127.0.0.1:PORT").into());
    }
    let listen: SocketAddrV4 = args[1].parse()?;
    let dest: SocketAddrV4 = args[3].parse()?;
    if !listen.ip().is_loopback() || !dest.ip().is_loopback() || dest.port() == 0 {
        return Err("loopback addresses required".into());
    }
    let password = Zeroizing::new(env::var("TSUBASA_PASSWORD")?);
    if password.is_empty() {
        return Err("empty password".into());
    }
    let psk = derive_psk(password.as_bytes()).map_err(|_| "KDF")?;
    drop(password);
    let local = UdpSocket::bind(listen)?;
    if !client {
        return serve(local, dest, &psk);
    }
    let remote = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    remote.connect(dest)?;
    remote.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut session = initiate(&remote, &psk)?;
    let (app, wire) = (local, remote);
    drop(psk);
    app.set_nonblocking(true)?;
    wire.set_nonblocking(true)?;
    let mut connected = false;
    let mut seq = 0u32;
    let mut buf = [0; 65536];
    loop {
        let mut idle = true;
        match app.recv_from(&mut buf) {
            Ok((n, peer)) => {
                if !connected {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    app.connect(peer)?;
                    connected = true;
                }
                session.send(&wire, seq, &buf[..n])?;
                seq = seq.wrapping_add(1);
                idle = false;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        match wire.recv(&mut buf) {
            Ok(n) => {
                if let Ok(Some(data)) = session.open(&buf[..n])
                    && connected
                {
                    app.send(&data)?;
                }
                idle = false;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        if idle {
            std::thread::sleep(Duration::from_millis(1))
        }
    }
}

struct Peer {
    session: Session,
    upstream: UdpSocket,
    seq: u32,
    last: std::time::Instant,
    hello: Vec<u8>,
    reply: Vec<u8>,
}

fn serve(wire: UdpSocket, dest: SocketAddrV4, psk: &[u8; 32]) -> R<()> {
    use std::{collections::HashMap, net::SocketAddr, time::Instant};
    let mut peers = HashMap::<SocketAddr, Peer>::new();
    let mut seen = HashMap::<[u8; 32], Instant>::new();
    wire.set_nonblocking(true)?;
    let mut buf = [0; 65536];
    loop {
        let mut idle = true;
        peers.retain(|_, p| p.last.elapsed() < Duration::from_secs(120));
        match wire.recv_from(&mut buf) {
            Ok((n, addr)) if addr.ip().is_loopback() => {
                idle = false;
                let packet = &buf[..n];
                if packet.starts_with(&[0; 4]) && (128..=280).contains(&n) {
                    if let Some(peer) = peers.get(&addr)
                        && peer.hello == packet
                    {
                        wire.send_to(&peer.reply, addr)?;
                        continue;
                    }
                    let public = packet[4..36].try_into()?;
                    seen.retain(|_, at| at.elapsed() < Duration::from_secs(241));
                    if seen.contains_key(&public)
                        || seen.len() >= 4096
                        || (peers.len() >= 32 && !peers.contains_key(&addr))
                    {
                        continue;
                    }
                    if let Ok((reply, session)) = respond(packet, psk) {
                        let upstream = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
                        upstream.connect(dest)?;
                        upstream.set_nonblocking(true)?;
                        wire.send_to(&reply, addr)?;
                        seen.insert(public, Instant::now());
                        peers.insert(
                            addr,
                            Peer {
                                session,
                                upstream,
                                seq: 0,
                                last: Instant::now(),
                                hello: packet.to_vec(),
                                reply,
                            },
                        );
                    }
                } else if let Some(peer) = peers.get_mut(&addr)
                    && let Ok(data) = peer.session.open(packet)
                {
                    peer.last = Instant::now();
                    if let Some(data) = data {
                        let _ = peer.upstream.send(&data);
                    }
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        for (&addr, peer) in &mut peers {
            if let Ok(n) = peer.upstream.recv(&mut buf) {
                peer.session.send_to(&wire, addr, peer.seq, &buf[..n])?;
                peer.seq = peer.seq.wrapping_add(1);
                idle = false;
            }
        }
        if idle {
            std::thread::sleep(Duration::from_millis(1))
        }
    }
}
