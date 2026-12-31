//! Same-service replacement fixture. Connections & keys are local test material.
//! The application retains its streams and services old sockets until grace expires.
use std::{
    collections::{BTreeMap, VecDeque},
    io::ErrorKind,
    net::{SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};
use tsubasa_wire_research::{
    relay::tune_buffers,
    session::{HybridCache, HybridResponder, R, Session, StreamPeer},
    streams::{Connection, Event},
};
const KEY: [u8; 32] = [42; 32];
const N: usize = 16;
const SIZE: usize = 512 << 10;
const TOTAL: usize = SIZE * N;
fn byte(j: usize, n: usize) -> u8 {
    ((j * 7 + n * 31 + (n >> 8) * 19) % 251) as u8
}
fn dial(addr: SocketAddr) -> R<(UdpSocket, Session)> {
    let s = UdpSocket::bind("127.0.0.1:0")?;
    tune_buffers(&s);
    s.connect(addr)?;
    let link = HybridCache::default().dial_streams(&s, &KEY)?;
    s.set_nonblocking(true)?;
    Ok((s, link))
}
fn idle<'a>(sockets: impl Iterator<Item = &'a UdpSocket>, due: Option<Instant>) -> R<()> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds: Vec<_> = sockets.map(|s| PollFd::new(s, PollFlags::IN)).collect();
    let max = Duration::from_millis(2);
    let d = due.map_or(max, |at| {
        at.saturating_duration_since(Instant::now()).min(max)
    });
    if !d.is_zero() {
        poll(&mut fds, Some(&Timespec::try_from(d)?))?;
    }
    Ok(())
}

#[derive(Default)]
struct Echo {
    size: usize,
    out: VecDeque<Vec<u8>>,
    fin: bool,
}
fn serve(c: &mut Connection, flows: &mut BTreeMap<u64, Echo>) -> R<bool> {
    while let Some(e) = c.poll_event() {
        match e {
            Event::Opened { id, target } if target == "echo.test:7" => {
                if flows.len() >= N || flows.insert(id, Echo::default()).is_some() {
                    return Err("unexpected open".into());
                }
            }
            Event::Data { id, mut bytes } => {
                let f = flows.get_mut(&id).ok_or("unopened stream")?;
                f.size += bytes.len();
                if f.size > SIZE {
                    return Err("too much data".into());
                }
                for v in &mut bytes {
                    *v = !*v;
                }
                f.out.push_back(bytes);
            }
            Event::Finished { id } => {
                let f = flows.get_mut(&id).ok_or("unexpected fin")?;
                if f.size != SIZE {
                    return Err("early fin".into());
                }
                f.fin = true;
            }
            Event::Closed => return Ok(false),
            e => return Err(format!("unexpected server event {e:?}").into()),
        }
    }
    for (&id, f) in flows.iter_mut() {
        while let Some(buf) = f.out.front_mut() {
            let n = c.write(id, buf)?;
            if n < buf.len() {
                buf.drain(..n);
                break;
            }
            f.out.pop_front();
        }
        if f.out.is_empty() && f.fin {
            c.finish(id)?;
            f.fin = false;
        }
    }
    Ok(true)
}

fn server(addr: SocketAddr) -> R<()> {
    let s = UdpSocket::bind(addr)?;
    tune_buffers(&s);
    s.set_nonblocking(true)?;
    let mut hs = HybridResponder::with_streams();
    let mut waiting = BTreeMap::<u32, Session>::new();
    let mut active: Option<StreamPeer<()>> = None;
    let mut dest = addr;
    let mut buf = [0; 4096];
    let mut flows = BTreeMap::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        let mut work = false;
        for _ in 0..32 {
            let (n, from) = match s.recv_from(&mut buf) {
                Ok(v) => v,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            };
            work = true;
            if n < 4 {
                continue;
            }
            let id = u32::from_be_bytes(buf[..4].try_into()?);
            if id == 0 {
                let (reply, new) = hs.receive(from.ip(), &buf[..n], &KEY, false)?;
                for b in reply {
                    s.send_to(&b, from)?;
                }
                if let Some(link) = new {
                    if waiting.len() >= 16 {
                        return Err("too many candidates".into());
                    }
                    waiting.insert(link.id(), link);
                }
                continue;
            }
            let now = Instant::now();
            if let Some(a) = &mut active
                && a.accepts(id, now)
            {
                a.receive(&buf[..n], from, now)?;
                continue;
            }
            let Some(next) = waiting.get_mut(&id) else {
                continue;
            };
            next.receive_from(&buf[..n], from)?;
            next.answer(&s, from)?;
            if let Some(a) = &mut active {
                if next.replaces() != Some(a.session().id()) {
                    continue;
                }
                a.replace(&(), waiting.remove(&id).unwrap(), now)?;
                a.dispatch(now)?;
                dest = from;
            } else if let Some(token) = next.pending_stream_token() {
                let mut a = StreamPeer::new((), waiting.remove(&id).unwrap(), token)?;
                a.dispatch(now)?;
                active = Some(a);
                dest = from;
            }
        }
        let mut due = None;
        if let Some(a) = &mut active {
            if !serve(a.connection(), &mut flows)? {
                active = None;
                flows.clear();
                continue;
            }
            work |= a.flush(&s, dest)? != 0;
            due = a.next_send();
        }
        if !work {
            idle(std::iter::once(&s), due)?;
        }
    }
    Err("server deadline".into())
}

fn client(addr: SocketAddr, two_paths: bool) -> R<()> {
    let (first, mut link) = dial(addr)?;
    let mut sockets = Vec::new();
    if two_paths {
        let extra = UdpSocket::bind("127.0.0.1:0")?;
        tune_buffers(&extra);
        extra.connect(addr)?;
        extra.set_nonblocking(true)?;
        link.add_path(&extra)?;
        sockets.push((link.id(), extra));
    }
    sockets.push((link.id(), first));
    let mut active = StreamPeer::new(addr, link, 0x7a165782)?;
    let mut reads = [0; N];
    let mut writes = [0; N];
    let mut finished = [false; N];
    let data: Vec<Vec<u8>> = (0..N)
        .map(|j| (0..SIZE).map(|n| byte(j, n)).collect())
        .collect();
    let start = Instant::now();
    let ids = (0..N)
        .map(|_| active.connection().open("echo.test:7"))
        .collect::<R<Vec<_>>>()?;
    let mut at = Vec::new();
    let mut last_reply = None;
    let mut longest_gap = Duration::ZERO;
    let mut switch: Option<thread::JoinHandle<R<(UdpSocket, Session)>>> = None;
    let mut buf = [0; 4096];
    while start.elapsed() < Duration::from_secs(50) {
        let mut work = false;
        if switch.as_ref().is_some_and(|h| h.is_finished()) {
            let (s, next) = switch
                .take()
                .unwrap()
                .join()
                .map_err(|_| "handshake thread")??;
            active.replace(&addr, next, Instant::now())?;
            sockets.push((active.session().id(), s));
        }
        let t = Instant::now();
        sockets.retain(|(sid, _)| active.accepts(*sid, t));
        for (sid, s) in &sockets {
            for _ in 0..32 {
                let n = match s.recv(&mut buf) {
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                };
                work = true;
                if n >= 4 && buf[..4] == sid.to_be_bytes() {
                    active.receive(&buf[..n], addr, Instant::now())?;
                }
            }
        }
        let c = active.connection();
        while let Some(e) = c.poll_event() {
            match e {
                Event::Data { id, bytes } => {
                    let j = ids.iter().position(|&v| id == v).ok_or("unknown stream")?;
                    let now = Instant::now();
                    if !bytes.is_empty()
                        && let Some(prev) = last_reply.replace(now)
                    {
                        longest_gap = longest_gap.max(now.duration_since(prev));
                    }
                    let end = reads[j] + bytes.len();
                    if end > SIZE
                        || !bytes
                            .iter()
                            .zip(&data[j][reads[j]..end])
                            .all(|(&x, &y)| x == !y)
                    {
                        return Err(format!("corrupt stream {id} at {}", reads[j]).into());
                    }
                    reads[j] = end;
                }
                Event::Finished { id } => {
                    let j = ids.iter().position(|&v| id == v).ok_or("unknown fin")?;
                    if reads[j] != SIZE || finished[j] {
                        return Err("unexpected fin".into());
                    }
                    finished[j] = true;
                }
                e => return Err(format!("unexpected client event {e:?}").into()),
            }
        }
        let got = reads.iter().sum::<usize>();
        if !two_paths
            && at.len() < 2
            && switch.is_none()
            && got >= [TOTAL / 4, TOTAL * 2 / 3][at.len()]
        {
            at.push(got);
            switch = Some(thread::spawn(move || dial(addr)));
        }
        for (j, &id) in ids.iter().enumerate() {
            let end = SIZE.min(reads[j] + (128 << 10));
            if writes[j] < end {
                let n = c.write(id, &data[j][writes[j]..end])?;
                writes[j] += n;
                if writes[j] == SIZE {
                    c.finish(id)?;
                }
            }
        }
        work |= active.flush(&sockets.last().unwrap().1, addr)? != 0;
        if finished.iter().all(|v| *v) && (two_paths || switch.is_none() && at.len() == 2) {
            let elapsed = start.elapsed().as_micros();
            let stats = active.connection().coding_stats();
            if two_paths {
                print!("lanes {N} {got} ");
            } else {
                print!("migrated {N} {got} {} {} ", at[0], at[1]);
            }
            println!(
                "{elapsed} {} {} {} {} {} {} {} {} {}",
                longest_gap.as_micros(),
                stats.sources,
                stats.groups,
                stats.largest_group,
                stats.repairs,
                stats.whole_repairs,
                stats.compact_sources,
                stats.compact_repairs,
                stats.halved
            );
            return Ok(());
        }
        if !work {
            idle(sockets.iter().map(|entry| &entry.1), active.next_send())?;
        }
    }
    Err(format!("deadline received {reads:?} written {writes:?}").into())
}
fn main() -> R<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or("missing role")?;
    let addr: SocketAddr = args.next().ok_or("missing address")?.parse()?;
    if !addr.ip().is_loopback() {
        return Err("local fixture".into());
    }
    match mode.as_str() {
        "client" => client(addr, args.next().as_deref() == Some("lanes")),
        "server" => server(addr),
        _ => Err("role".into()),
    }
}
