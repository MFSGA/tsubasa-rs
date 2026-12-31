//! Request a reverse path cap during a transfer on two loopback sockets.
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    env,
    io::ErrorKind,
    net::{Ipv4Addr, UdpSocket},
    time::{Duration, Instant},
};
use tsubasa_wire_research::{
    keys::derive_psk,
    session::{R, dial},
};
use zeroize::Zeroizing;

const COUNT: usize = 1000;
const CAPS: [usize; 3] = [2, 1, 0];

fn main() -> R<()> {
    let port: u16 = env::args().nth(1).ok_or("missing local port")?.parse()?;
    let peer: std::net::SocketAddr = (Ipv4Addr::LOCALHOST, port).into();
    let open = || -> std::io::Result<UdpSocket> {
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        sock.connect(peer)?;
        Ok(sock)
    };
    let sockets = [open()?, open()?];
    let primary = &sockets[0];
    let key = Zeroizing::new(env::var("TSUBASA_PASSWORD")?);
    let psk = derive_psk(key.as_bytes()).map_err(|_| "KDF")?;
    let mut link = dial(primary, &psk)?;
    link.limit_paths(2)?;
    link.add_path(&sockets[1])?;
    for sock in &sockets {
        sock.set_nonblocking(true)?;
    }
    let start = Instant::now();
    let mut due = start;
    let mut n = 0usize;
    let mut payload = [0; 1024];
    let mut buf = [0; 2048];
    let mut pending = false;
    while start.elapsed() < Duration::from_secs(15) {
        let now = Instant::now();
        if !pending && now >= due {
            if n.is_multiple_of(COUNT) {
                link.request_peer_path_limit(CAPS[n / COUNT])?;
            }
            payload.fill(n as u8);
            payload[..2].copy_from_slice(&(n as u16).to_be_bytes());
            link.send(primary, n as u32, &payload)?;
            pending = true;
            due = now + Duration::from_millis(2);
        }
        link.flush(primary, peer)?;
        let timeout = Timespec::try_from(Duration::from_millis(1))?;
        let mut fds = sockets
            .each_ref()
            .map(|sock| PollFd::new(sock, PollFlags::IN));
        poll(&mut fds, Some(&timeout))?;
        for sock in &sockets {
            loop {
                let len = match sock.recv(&mut buf) {
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                };
                for (_, data) in link.receive(&buf[..len])? {
                    if !pending || data != payload.map(|v| !v) {
                        return Err("wrong path-limit reply".into());
                    }
                    n += 1;
                    pending = false;
                    if n.is_multiple_of(COUNT)
                        && link.confirmed_peer_path_limit() != Some(CAPS[n / COUNT - 1])
                    {
                        return Err("unconfirmed peer limit".into());
                    }
                    if n == COUNT * CAPS.len() {
                        return Ok(());
                    }
                }
                link.answer(primary, peer)?;
            }
        }
    }
    Err("path limit timeout".into())
}
