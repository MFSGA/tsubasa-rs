//! Blocking UDP adapters for embedding. Call on dedicated worker threads.
//! The caller owns configuration, password derivation, binding and shutdown.
use crate::session::{
    HybridCache, HybridResponder, R, Session, Sizes, dial_with_policy, respond_with_policy,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    io::ErrorKind,
    net::{SocketAddr, UdpSocket},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn poll_inputs<'a>(
    sockets: impl Iterator<Item = &'a UdpSocket>,
    timeout: &Timespec,
) -> rustix::io::Result<usize> {
    let mut fds = sockets.map(|sock| PollFd::new(sock, PollFlags::IN));
    let Some(first) = fds.next() else {
        return Ok(0);
    };
    // The common case is one application socket and one or two paths.
    // Poll only the populated prefix. Never register the same fd twice.
    let mut stack = [first.clone(), first.clone(), first.clone(), first];
    let mut count = 1;
    for (dest, src) in stack[1..].iter_mut().zip(&mut fds) {
        *dest = src;
        count += 1;
    }
    if let Some(extra) = fds.next() {
        let mut all = Vec::with_capacity(stack.len() + 1 + fds.size_hint().0);
        all.extend(stack);
        all.push(extra);
        all.extend(fds);
        poll(&mut all, Some(timeout))
    } else {
        poll(&mut stack[..count], Some(timeout))
    }
}

// Wait for socket readiness without adding a full timer tick to every datagram.
fn wait_for_io<'a>(sockets: impl Iterator<Item = &'a UdpSocket>, due: Option<Instant>) -> R<()> {
    let tick = Duration::from_millis(1);
    let timeout = due.map_or(tick, |at| {
        tick.min(at.saturating_duration_since(Instant::now()))
    });
    if !timeout.is_zero() {
        let timeout = Timespec::try_from(timeout)?;
        match poll_inputs(sockets, &timeout) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum Handshake {
    #[default]
    Ordinary,
    Upgrade,
    Hybrid,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Transport {
    pub handshake: Handshake,
    pub fec: bool,
    pub cc: bool,
    pub mtu: u16,
    pub calibrate: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct Client {
    pub server: SocketAddr,
    pub paths: usize,
    pub keepalive: Duration,
    pub transport: Transport,
}
#[derive(Clone, Copy, Debug)]
pub struct Server {
    pub upstream: SocketAddr,
    pub idle: Duration,
    pub transport: Transport,
}
fn check(dest: SocketAddr) -> R<()> {
    if dest.port() == 0 || dest.ip().is_unspecified() {
        return Err("expected a concrete destination address and port".into());
    }
    Ok(())
}
/// Request room for a burst of wire packets on an application-owned socket.
/// The OS can clamp these hints. The caller retains the socket and its
/// blocking mode. Session and StreamPeer never change the buffer settings.
pub fn tune_buffers(sock: &UdpSocket) {
    use rustix::net::sockopt::{set_socket_recv_buffer_size, set_socket_send_buffer_size};
    for set in [
        set_socket_recv_buffer_size::<&UdpSocket>,
        set_socket_send_buffer_size::<&UdpSocket>,
    ] {
        let mut n = 8 << 20;
        while n >= 64 << 10 && set(sock, n).is_err() {
            n = n * 3 / 4;
        }
    }
}
pub(crate) fn prepare_wire(sock: &UdpSocket) -> R<()> {
    tune_buffers(sock);
    #[cfg(target_os = "linux")]
    {
        use rustix::net::sockopt::{
            Ipv4PathMtuDiscovery, Ipv6PathMtuDiscovery, set_ip_mtu_discover, set_ipv6_mtu_discover,
        };
        if sock.local_addr()?.is_ipv4() {
            set_ip_mtu_discover(sock, Ipv4PathMtuDiscovery::DO)?;
        } else {
            set_ipv6_mtu_discover(sock, Ipv6PathMtuDiscovery::DO)?;
        }
    }
    Ok(())
}
fn outbound(dest: SocketAddr) -> R<UdpSocket> {
    let socket = UdpSocket::bind(if dest.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })?;
    socket.connect(dest)?;
    Ok(socket)
}
impl Client {
    /// Forward one application endpoint until stopped. An in-progress handshake
    /// can delay shutdown until its deadline. Reconnects retain the application socket.
    pub fn run(self, local: UdpSocket, psk: &[u8; 32], stop: &AtomicBool) -> R<()> {
        self.run_with_window(local, psk, stop, (0, 0))
    }
    /// As run, with an initial inclusive interval of unavailable UDP
    /// payload lengths. (0, 0) disables the initial interval.
    pub fn run_with_window(
        self,
        local: UdpSocket,
        psk: &[u8; 32],
        stop: &AtomicBool,
        (low, high): (u16, u16),
    ) -> R<()> {
        let Self {
            server: dest,
            paths,
            keepalive: interval,
            transport:
                Transport {
                    cc,
                    fec,
                    handshake: mode,
                    mtu,
                    calibrate,
                },
        } = self;
        check(dest)?;
        if !(1..=16).contains(&paths) {
            return Err("expected 1 to 16 paths".into());
        }
        if cc {
            tune_buffers(&local);
        }
        local.set_nonblocking(true)?;
        let mut connected = false;
        let mut cache = HybridCache::default();
        while !stop.load(Ordering::Relaxed) {
            let wire = outbound(dest)?;
            prepare_wire(&wire)?;
            let result = if mode == Handshake::Hybrid {
                cache.dial(&wire, psk, fec)
            } else {
                dial_with_policy(&wire, psk, mode == Handshake::Upgrade)
            };
            if let Ok(mut session) = result {
                session.configure_profile(
                    Sizes {
                        low,
                        high,
                        largest: mtu,
                    },
                    calibrate,
                )?;
                if cc {
                    session.enable_cc()
                }
                if fec {
                    session.enable_fec()
                }
                wire.set_nonblocking(true)?;
                let mut wires = vec![wire];
                for _ in 1..paths {
                    let extra = outbound(dest)?;
                    prepare_wire(&extra)?;
                    extra.set_nonblocking(true)?;
                    session.add_path(&extra)?;
                    wires.push(extra);
                }
                let _ = exchange(&local, &wires, &mut session, interval, &mut connected, stop);
                cache.observe(&wires[0], &session)?;
            }
        }
        Ok(())
    }
}

pub(crate) mod heartbeat;

// Share each turn between application traffic and returning wire packets.
// A single pending credit wait ends the application drain immediately.
// After a burst, check for replies once more before sleeping. The next
// turn starts with a fresh flag so an idle socket cannot cause a spin.
// Each turn still services timers and respects every socket's allowance.
const DRAIN: usize = 16;
fn share(active: usize) -> usize {
    (DRAIN / active.max(1)).max(1)
}

#[test]
fn polling_counts_each_ready_socket_once_including_the_overflow() {
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sockets: Vec<_> = (0..17)
        .map(|_| UdpSocket::bind("127.0.0.1:0").unwrap())
        .collect();
    let timeout = Timespec::try_from(Duration::from_secs(1)).unwrap();
    for n in [1, 2, 3, 4, 5, 17] {
        let last = &sockets[n - 1];
        tx.send_to(&[n as u8], last.local_addr().unwrap()).unwrap();
        assert_eq!(poll_inputs(sockets[..n].iter(), &timeout).unwrap(), 1);
        let mut payload = [0];
        assert_eq!(last.recv_from(&mut payload).unwrap().0, 1);
        assert_eq!(payload[0], n as u8);
    }
}

fn exchange(
    app: &UdpSocket,
    wires: &[UdpSocket],
    session: &mut Session,
    interval: Duration,
    connected: &mut bool,
    stop: &AtomicBool,
) -> R<()> {
    let wire = &wires[0];
    let addr = wire.peer_addr()?;
    let per_path = share(wires.len());
    let mut beat = heartbeat::Beat::new(interval, Instant::now());
    let mut seq = 0u32;
    let mut buf = [0; 65536];
    while !stop.load(Ordering::Relaxed) {
        let mut drain_again = false;
        beat.tick(session, wire)?;
        session.flush(wire, addr)?;
        for slot in 1..=per_path {
            if session.datagram_stats().pending != 0 {
                break;
            }
            let incoming = if *connected {
                app.recv(&mut buf)
            } else {
                match app.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        app.connect(peer)?;
                        *connected = true;
                        Ok(n)
                    }
                    Err(e) => Err(e),
                }
            };
            match incoming {
                Ok(n) => {
                    session.send_to(wire, addr, seq, &buf[..n])?;
                    seq = seq.wrapping_add(1);
                    drain_again |= slot == per_path.min(2);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        for inbound in wires {
            for slot in 1..=per_path {
                match inbound.recv(&mut buf) {
                    Ok(n) => {
                        if let Ok(data) =
                            session.receive_view(crate::auth::Input::Socket(&mut buf[..n]), None)
                        {
                            if session.closed() {
                                return Ok(());
                            }
                            beat.heard(Instant::now());
                            session.answer(wire, addr)?;
                            if *connected {
                                for message in data.messages() {
                                    app.send(message)?;
                                }
                            }
                        }
                        drain_again |= slot == per_path.min(2);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        if !drain_again {
            let ready = (session.datagram_stats().pending == 0).then_some(app);
            wait_for_io(ready.into_iter().chain(wires), session.next_send())?;
        }
    }
    Ok(())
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

impl Server {
    /// Serve authenticated sessions with a separate connected upstream per session.
    pub fn run(self, wire: UdpSocket, psk: &[u8; 32], stop: &AtomicBool) -> R<()> {
        self.run_with_window(wire, psk, stop, (0, 0))
    }
    /// As run, with an initial inclusive interval of unavailable UDP
    /// payload lengths. An authenticated peer can update the interval.
    pub fn run_with_window(
        self,
        wire: UdpSocket,
        psk: &[u8; 32],
        stop: &AtomicBool,
        (low, high): (u16, u16),
    ) -> R<()> {
        let Self {
            upstream: dest,
            idle,
            transport:
                Transport {
                    cc,
                    fec,
                    handshake: mode,
                    mtu,
                    calibrate,
                },
        } = self;
        check(dest)?;
        let timeout = if idle.is_zero() {
            Duration::from_secs(120)
        } else {
            idle
        };
        use std::{collections::HashMap, time::Instant};
        prepare_wire(&wire)?;
        let mut peers = HashMap::<u32, Peer>::new();
        let mut hybrid = HybridResponder::with_fec(fec);
        let mut seen = HashMap::<[u8; 32], Instant>::new();
        wire.set_nonblocking(true)?;
        let mut buf = [0; 65536];
        while !stop.load(Ordering::Relaxed) {
            let mut drain_again = false;
            peers.retain(|_, p| p.last.elapsed() < timeout);
            for slot in 1..=DRAIN {
                match wire.recv_from(&mut buf) {
                    Ok((n, addr)) => {
                        drain_again |= slot == DRAIN.min(2);
                        if n < 4 {
                            continue;
                        }
                        let packet = &buf[..n];
                        // An authenticated path can arrive from a different IP. The id
                        // selects the candidate only. receive_from authenticates before learning.
                        let key = u32::from_be_bytes(packet[..4].try_into()?);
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
                                if peers.contains_key(&session.id()) {
                                    continue;
                                }
                                session.configure_profile(
                                    Sizes {
                                        low,
                                        high,
                                        largest: mtu,
                                    },
                                    calibrate,
                                )?;
                                if cc {
                                    session.enable_cc()
                                }
                                if fec {
                                    session.enable_fec()
                                }
                                let upstream = outbound(dest)?;
                                if cc {
                                    tune_buffers(&upstream);
                                }
                                upstream.set_nonblocking(true)?;

                                seen.insert(public, Instant::now());
                                peers.insert(
                                    session.id(),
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
                            && let Ok(data) = peer
                                .session
                                .receive_view(crate::auth::Input::Socket(&mut buf[..n]), Some(addr))
                        {
                            peer.last = Instant::now();
                            if peer.session.closed() {
                                peers.remove(&key);
                                continue;
                            }
                            peer.session.answer(&wire, peer.initial)?;
                            for data in data.messages() {
                                let _ = peer.upstream.send(data);
                            }
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                }
            }
            let limit = share(peers.len());
            for peer in peers.values_mut() {
                let addr = peer.initial;
                peer.session.flush(&wire, addr)?;
                for slot in 1..=limit {
                    if peer.session.datagram_stats().pending != 0 {
                        break;
                    }
                    let Ok(n) = peer.upstream.recv(&mut buf) else {
                        break;
                    };
                    peer.session.send_to(&wire, addr, peer.seq, &buf[..n])?;
                    peer.last = Instant::now();
                    peer.seq = peer.seq.wrapping_add(1);
                    drain_again |= slot == limit.min(2);
                }
            }
            if !drain_again {
                wait_for_io(
                    std::iter::once(&wire).chain(
                        peers
                            .values()
                            .filter(|p| p.session.datagram_stats().pending == 0)
                            .map(|p| &p.upstream),
                    ),
                    peers.values().filter_map(|p| p.session.next_send()).min(),
                )?;
            }
        }
        Ok(())
    }
}
