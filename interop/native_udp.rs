//! Native loopback driver for compare_relays.py, independent of either relay.
//! Print the echo port once. Each input line gives the application port,
//! serial sample count and bulk packet count for one fresh socket.
#![forbid(unsafe_code)]
use std::{
    io::{self, BufRead, Write},
    net::{Ipv4Addr, UdpSocket},
    time::{Duration, Instant},
};

const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
const DEPTH: usize = 16;
const BYTES: usize = 1200;

fn echo(sock: UdpSocket) -> io::Result<()> {
    let mut buf = [0; 65536];
    loop {
        let (n, addr) = sock.recv_from(&mut buf)?;
        if addr.ip() != HOST {
            continue;
        }
        for b in &mut buf[..n] {
            *b = !*b;
        }
        sock.send_to(&buf[..n], addr)?;
    }
}

fn serial(i: usize, count: usize) -> [u8; 128] {
    if count <= 256 {
        return [i as u8; 128];
    }
    let mut packet = [0; 128];
    for pair in packet.as_chunks_mut::<2>().0 {
        pair.copy_from_slice(&(i as u16).to_be_bytes());
    }
    packet
}

fn packet(i: usize) -> [u8; BYTES] {
    let mut data = [(i % 251) as u8; BYTES];
    data[..4].copy_from_slice(&(i as u32).to_be_bytes());
    data
}

fn check(data: &mut [u8], request: &[u8]) -> io::Result<()> {
    for b in &mut *data {
        *b = !*b;
    }
    if data != request {
        return Err(io::Error::other("corrupt UDP response"));
    }
    Ok(())
}

fn accept(data: &mut [u8], sent: &[[u8; BYTES]], seen: &mut [bool]) -> io::Result<()> {
    if data.len() != BYTES {
        return Err(io::Error::other("incorrect UDP reply length"));
    }
    let index = (!u32::from_be_bytes(data[..4].try_into().unwrap())) as usize;
    if index >= sent.len() || seen[index] {
        return Err(io::Error::other("unexpected or duplicate UDP reply"));
    }
    check(data, &sent[index])?;
    seen[index] = true;
    Ok(())
}

fn measure(port: u16, probes: usize, count: usize) -> io::Result<()> {
    let sock = UdpSocket::bind((HOST, 0))?;
    sock.connect((HOST, port))?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = [0; 65536];
    let mut samples = Vec::with_capacity(probes);
    let mut first = Duration::ZERO;
    for i in 0u32..16 {
        let mut request = [b'w'; 128];
        request[..4].copy_from_slice(&i.to_be_bytes());
        let start = Instant::now();
        sock.send(&request)?;
        let n = sock.recv(&mut buf)?;
        if i == 0 {
            first = start.elapsed();
        }
        check(&mut buf[..n], &request)?;
    }
    for i in 0..probes {
        let request = serial(i, probes);
        let start = Instant::now();
        sock.send(&request)?;
        let n = sock.recv(&mut buf)?;
        samples.push(start.elapsed());
        check(&mut buf[..n], &request)?;
    }
    let messages: Vec<_> = (0..count).map(packet).collect();
    let mut seen = vec![false; count];
    let mut sent = 0;
    let start = Instant::now();
    // An accepted reply consumes exactly one credit, even after reordering.
    // The timed region includes validation, matching Traffic.udp in Python.
    for received in 0..count {
        while sent < count && sent - received < DEPTH {
            sock.send(&messages[sent])?;
            sent += 1;
        }
        let n = sock.recv(&mut buf)?;
        accept(&mut buf[..n], &messages[..sent], &mut seen)?;
    }
    let rate = 8e-6 * (count * BYTES) as f64 / start.elapsed().as_secs_f64();
    samples.sort_unstable();
    let ms = |p: usize| samples[(p * probes).div_ceil(100) - 1].as_secs_f64() * 1000.;
    println!(
        "{:.4} {:.4} {:.4} {} {:.3} {:.4}",
        ms(50),
        ms(95),
        ms(99),
        probes + count,
        rate,
        first.as_secs_f64() * 1000.
    );
    Ok(())
}

#[test]
fn serial_numbers_do_not_repeat_after_256() {
    assert_eq!(serial(255, 256), [255; 128]);
    assert_ne!(serial(0, 257), serial(256, 257));
    assert_eq!(serial(65535, 65536), [255; 128]);
}

#[test]
fn replies_may_reorder_but_must_match_exactly_once() {
    let messages = [packet(0), packet(1), packet(2)];
    let sent = &messages[..2];
    let mut seen = [false; 3];
    let reply = |i| packet(i).map(|v| !v);
    assert!(accept(&mut reply(2), sent, &mut seen).is_err());
    assert!(accept(&mut reply(1)[..4], sent, &mut seen).is_err());
    let mut damaged = reply(1);
    damaged[700] ^= 1;
    assert!(accept(&mut damaged, sent, &mut seen).is_err());
    accept(&mut reply(1), sent, &mut seen).unwrap();
    assert!(accept(&mut reply(1), sent, &mut seen).is_err());
    accept(&mut reply(0), sent, &mut seen).unwrap();
    assert_eq!(seen, [true, true, false]);
}

fn main() -> io::Result<()> {
    let target = UdpSocket::bind((HOST, 0))?;
    println!("{}", target.local_addr()?.port());
    io::stdout().flush()?;
    std::thread::spawn(|| echo(target).expect("loopback echo socket"));
    for line in io::stdin().lock().lines() {
        let fields: Vec<usize> = line?
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(io::Error::other)?;
        let [port @ 1..=65535, probes @ 1..=65536, count @ 1..=65536] = fields[..] else {
            return Err(io::Error::other(
                "expected local port, sample count and packet count",
            ));
        };
        measure(port as u16, probes, count)?;
        io::stdout().flush()?;
    }
    Ok(())
}
