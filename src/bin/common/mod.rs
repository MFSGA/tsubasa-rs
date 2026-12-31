use std::{
    env,
    net::{SocketAddr, UdpSocket},
    sync::atomic::AtomicBool,
    time::Duration,
};
use tsubasa_wire_research::{
    keys::derive_psk,
    relay::{Client, Handshake, Server, Transport},
    session::R,
};
use zeroize::Zeroizing;
pub fn run(role: &str) -> R<()> {
    let client = role == "client";
    let args: Vec<_> = env::args().skip(1).collect();
    let option = if client { "-server" } else { "-upstream" };
    if let [arg] = args.as_slice() {
        match arg.as_str() {
            "-V" | "--version" => {
                println!("tsubasa-{role} {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "--help" => {
                let options = if client {
                    "[-paths 1..16] [-keepalive 15s] [-calibrate=true|false]"
                } else {
                    "[-idle 120s]"
                };
                println!(
                    "tsubasa-{role} {} — fixed-target UDP relay\n\
                     Usage: tsubasa-{role} -listen IP:PORT {option} IP:PORT [options]\n\
                     Set TSUBASA_PASSWORD on both ends. Use numeric addresses.\n\
                     Options: [-hybrid|-pq] [-cc] [-fec] [-mtu 508..2048] [-window auto|LO-HI] {options}\n\
                     Example: tsubasa-{role} -listen 127.0.0.1:{} {option} 127.0.0.1:{} -hybrid -cc -fec",
                    env!("CARGO_PKG_VERSION"),
                    if client { 15301 } else { 15300 },
                    if client { 15300 } else { 9000 },
                );
                return Ok(());
            }
            _ => {}
        }
    }
    if args.len() < 4 || args[0] != "-listen" || args[2] != option {
        return Err(format!("expected -listen IP:PORT {option} IP:PORT").into());
    }
    let listen: SocketAddr = args[1].parse()?;
    let dest: SocketAddr = args[3].parse()?;
    let mut paths = 1usize;
    let mut mtu = 0u16;
    let mut calibrate = client;
    let mut window = (0, 0);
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
        if flag == "-mtu" {
            mtu = options.next().ok_or("missing MTU")?.parse()?;
            if !(508..=2048).contains(&mtu) {
                return Err("MTU must be 508..=2048".into());
            }
            continue;
        }
        if flag == "-window" {
            let value = options.next().ok_or("missing window")?.trim();
            window = match value {
                "auto" | "0" | "none" | "" => (0, 0),
                _ => {
                    let (low, high) = value
                        .split_once('-')
                        .ok_or("window expects LO-HI (IPv4 total lengths)")?;
                    let low = low.trim().parse::<u16>()?;
                    let high = high.trim().parse::<u16>()?;
                    if low > high {
                        return Err("inverted window".into());
                    }
                    (low.saturating_sub(28), high.saturating_sub(28))
                }
            };
            continue;
        }
        if client && let Some(on) = flag.strip_prefix("-calibrate=") {
            calibrate = on.parse()?;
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
    let stop = AtomicBool::new(false);
    let transport = Transport {
        handshake: mode,
        mtu,
        calibrate,
        fec,
        cc,
    };
    if client {
        Client {
            server: dest,
            keepalive: interval,
            paths,
            transport,
        }
        .run_with_window(local, &psk, &stop, window)
    } else {
        Server {
            upstream: dest,
            idle: interval,
            transport,
        }
        .run_with_window(local, &psk, &stop, window)
    }
}
