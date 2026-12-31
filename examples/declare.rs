//! Local interoperability peer for lost size declarations.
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

fn main() -> R<()> {
    let port: u16 = env::args().nth(1).ok_or("missing local port")?.parse()?;
    let wait: u64 = env::args().nth(2).ok_or("missing delay")?.parse()?;
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    s.connect((Ipv4Addr::LOCALHOST, port))?;
    let key = Zeroizing::new(env::var("TSUBASA_PASSWORD")?);
    let psk = derive_psk(key.as_bytes()).map_err(|_| "KDF")?;
    let mut link = dial(&s, &psk)?;
    link.configure_link(948, false)?;
    let peer = s.peer_addr()?;
    s.set_read_timeout(Some(Duration::from_millis(1)))?;
    let start = Instant::now();
    let mut next = Some(start + Duration::from_millis(wait));
    let mut received = 0u8;
    let mut buf = [0; 2048];
    while start.elapsed() < Duration::from_secs(4) {
        link.flush(&s, peer)?;
        if next.is_some_and(|t| Instant::now() >= t) {
            link.send(&s, received.into(), &[received; 128])?;
            next = None;
        }
        match s.recv(&mut buf) {
            Ok(n) => {
                for (_, data) in link.receive(&buf[..n])? {
                    if next.is_some() || data != [255 - received; 4132] {
                        return Err("wrong reply".into());
                    }
                    received += 1;
                    if received == 12 {
                        return Ok(());
                    }
                    next = Some(Instant::now());
                }
                link.answer(&s, peer)?;
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err("size declaration timeout".into())
}
