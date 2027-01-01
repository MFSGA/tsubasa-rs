//! The competing Rust client and common UDP echo target run in separate processes.
#![forbid(unsafe_code)]
use std::{
    io::{self, Write},
    net::UdpSocket,
    sync::Arc,
    time::Instant,
};
use tokio::sync::Barrier;
use tsubasa_wire_research::{profiles::ClientObject, transport::Client};

fn main() {
    if std::env::args().nth(1).as_deref() == Some("echo") {
        echo();
    } else {
        load();
    }
}

fn command(expected: &str) {
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    assert_eq!(line, format!("{expected}\n"));
}

// Time every echo from submission of its 16-message burst. Sequence numbers
// disambiguate reordered replies, including packets with identical lengths.
async fn bursts(
    flow: &mut tsubasa_wire_research::transport::Datagram,
    sizes: &[usize],
    payload: &[u8],
    expected: &mut [u8],
    count: usize,
    samples: &mut Vec<u64>,
) {
    let mut packets: [Vec<u8>; 16] =
        std::array::from_fn(|j| payload[..sizes[j % sizes.len()]].to_vec());
    for base in (0..count).step_by(packets.len()) {
        for (j, p) in packets.iter_mut().enumerate() {
            p[4..8].copy_from_slice(&((base + j + 1) as u32).to_be_bytes());
        }
        let mut seen = [false; 16];
        let batch = packets.each_ref().map(Vec::as_slice);
        let started = Instant::now();
        assert_eq!(flow.send_batch_if_fits(&batch).unwrap(), packets.len());
        for _ in &batch {
            let data = flow.recv().await.unwrap();
            let ns = started.elapsed().as_nanos() as u64;
            assert!(data.len() >= 8, "truncated burst reply");
            let seq = !u32::from_be_bytes(data[4..8].try_into().unwrap());
            let j = (seq as usize)
                .checked_sub(base + 1)
                .expect("stale burst reply");
            assert!(j < packets.len() && !seen[j], "unexpected burst sequence");
            seen[j] = true;
            expected[4..8].copy_from_slice(&(!seq).to_be_bytes());
            assert_eq!(data, expected[..packets[j].len()], "wrong burst echo");
            samples.push(ns);
        }
    }
}

// Respect the CPU affinity of this process, including four-core controls.
#[tokio::main]
async fn load() {
    let args = std::env::args().collect::<Vec<_>>();
    let batch = args.len() == 10 && args[9] == "burst";
    assert!(args.len() == 9 || batch);
    let port = args[1].parse::<u16>().unwrap();
    let target = args[2].parse::<u16>().unwrap();
    assert!(port > 0 && target > 0);
    let dest = format!("127.0.0.1:{target}");
    let sessions = args[3].parse::<usize>().unwrap();
    let total = args[4].parse::<usize>().unwrap();
    let count = args[5].parse::<usize>().unwrap();
    let sizes = args[6]
        .split(',')
        .map(|s| s.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    assert!((1..=4).contains(&sizes.len()) && count.is_multiple_of(sizes.len()));
    assert!(sizes.iter().all(|n| (8..=1200).contains(n)));
    let capacity = *sizes.iter().max().unwrap();
    assert!((1..=128).contains(&sessions) && (1..=1024).contains(&total));
    assert!(total.is_multiple_of(sessions));
    assert!((1..=524288 / total).contains(&count));
    let profile = serde_json::json!({
        "type":"tsubasa","name":"fixture","server":"127.0.0.1","port":port,
        "password":std::env::var("TSUBASA_PASSWORD").unwrap(),"udp":true,
        "mtu":1452,"paths":1,"cc":false
    });
    let ClientObject::Tsubasa(cfg) = serde_json::from_value(profile).unwrap();
    let key = cfg.key().await.unwrap();
    let mut clients = Vec::new();
    for _ in 0..sessions {
        clients.push(
            Client::connect(
                ([127, 0, 0, 1], port).into(),
                key.clone(),
                cfg.validate().unwrap(),
            )
            .await
            .unwrap(),
        );
    }
    let wave = args[8].parse::<usize>().unwrap();
    assert!((1..=512).contains(&wave));
    let mut ready = Vec::with_capacity(wave);
    let start = Arc::new(Barrier::new(total + 1));
    let mut handles = Vec::new();
    let step = std::time::Duration::from_micros(args[7].parse::<u64>().unwrap());
    assert!(step <= std::time::Duration::from_secs(1));
    if batch {
        assert!(step.is_zero() && count.is_multiple_of(16) && 16_usize.is_multiple_of(sizes.len()));
    }
    let (timer, watch) = tokio::sync::watch::channel((0, Instant::now()));
    for id in 0..total {
        let mut flow = clients[id % sessions].open_udp(&dest).unwrap();
        let (warmed, signal) = tokio::sync::oneshot::channel();
        ready.push(signal);
        let start = start.clone();
        let mut ticks = watch.clone();
        let sizes = sizes.clone();
        handles.push(tokio::spawn(async move {
            let mut payload = vec![id as u8; capacity];
            let offset = id ^ (id / sessions);
            payload[..4].copy_from_slice(&(id as u32).to_be_bytes());
            let mut expected = payload.iter().map(|v| !*v).collect::<Vec<_>>();
            let mut samples = Vec::with_capacity(count);
            let mut warmed = Some(warmed);
            for i in 0..=count {
                if i == 1 {
                    warmed.take().unwrap().send(()).unwrap();
                    start.wait().await;
                    if batch {
                        bursts(
                            &mut flow,
                            &sizes,
                            &payload,
                            &mut expected,
                            count,
                            &mut samples,
                        )
                        .await;
                        break;
                    }
                }
                payload[4..8].copy_from_slice(&(i as u32).to_be_bytes());
                expected[4..8].copy_from_slice(&(!(i as u32)).to_be_bytes());
                let n = sizes[(offset + i) % sizes.len()];
                let now = if i == 0 || step.is_zero() {
                    Instant::now()
                } else {
                    let (_, begin) = *ticks.wait_for(|(n, _)| *n >= i).await.unwrap();
                    begin + step * (i as u32 - 1)
                };
                flow.send(&payload[..n]).unwrap();
                let data = flow.recv().await.unwrap();
                let ns = now.elapsed().as_nanos() as u64;
                assert!(data == expected[..n], "wrong echo {id} at {i}");
                if i != 0 {
                    samples.push(ns);
                }
            }
            (flow, samples, Instant::now())
        }));
        if ready.len() == wave || id + 1 == total {
            for signal in ready.drain(..) {
                signal.await.expect("warmup task failed");
            }
        }
    }
    println!("READY");
    io::stdout().flush().unwrap();
    command("RUN");
    let begin = Instant::now();
    start.wait().await;
    // Keep the original scheduled time for each request, including a
    // late wakeup or a previous request that finished after the deadline.
    if !step.is_zero() {
        for i in 1..=count {
            let deadline = begin + step * (i as u32 - 1);
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            timer.send((i, begin)).unwrap();
        }
    }
    // Retain the flow handles until all clients have received their replies.
    let mut complete = Vec::with_capacity(total);
    for handle in handles {
        complete.push(handle.await.unwrap());
    }
    println!("DONE");
    io::stdout().flush().unwrap();
    command("REPORT");
    let mut flows = Vec::new();
    let mut samples = Vec::with_capacity(total * count);
    let mut elapsed = 0;
    for (f, mut s, end) in complete {
        flows.push(f);
        samples.append(&mut s);
        elapsed = elapsed.max((end - begin).as_nanos() as u64);
    }
    samples.sort_unstable();
    let pct = |p: usize| samples[(samples.len() * p).div_ceil(1000) - 1];
    let tail = &samples[samples.len() - samples.len().div_ceil(100)..];
    println!(
        "{} {} {} {} {} {} {} {}",
        samples.len(),
        elapsed,
        pct(500),
        pct(950),
        pct(990),
        pct(999),
        pct(1000),
        tail.iter().sum::<u64>() / tail.len() as u64
    );
    io::stdout().flush().unwrap();
    command("END");
}

// Reject shared ports and source changes. The clients
// independently verify the complete inverted payload and sequence number.
fn echo() {
    use nix::sys::socket::{
        setsockopt,
        sockopt::{RcvBuf, SndBuf},
    };
    use std::{collections::HashMap, net::SocketAddr};
    let s = UdpSocket::bind("127.0.0.1:0").unwrap();
    setsockopt(&s, RcvBuf, &(4 << 20)).unwrap();
    setsockopt(&s, SndBuf, &(4 << 20)).unwrap();
    println!("{}", s.local_addr().unwrap().port());
    io::stdout().flush().unwrap();
    let mut buf = [0u8; 65536];
    let mut seen = HashMap::<u32, SocketAddr>::new();
    let mut ports = HashMap::<SocketAddr, u32>::new();
    loop {
        let (n, addr) = s.recv_from(&mut buf).unwrap();
        assert!(addr.ip().is_loopback());
        assert!(n >= 8);
        let id = u32::from_be_bytes(buf[0..4].try_into().unwrap());
        assert_eq!(*seen.entry(id).or_insert(addr), addr, "source changed");
        assert_eq!(*ports.entry(addr).or_insert(id), id, "shared flow port");
        for c in &mut buf[..n] {
            *c = !*c;
        }
        assert_eq!(s.send_to(&buf[..n], addr).unwrap(), n);
    }
}
