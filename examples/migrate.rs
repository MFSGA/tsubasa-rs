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
fn serve(c: &mut Connection, flows: &mut BTreeMap<u64, Echo>, expected: usize) -> R<bool> {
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
                if f.size > if expected == 0 { SIZE } else { expected } {
                    return Err("too much data".into());
                }
                for v in &mut bytes {
                    *v = !*v;
                }
                f.out.push_back(bytes);
            }
            Event::Finished { id } => {
                let f = flows.get_mut(&id).ok_or("unexpected fin")?;
                if f.size != expected && !(expected == 0 && [SIZE, 16384].contains(&f.size)) {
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

fn server(addr: SocketAddr, expected: usize, mode: Option<&str>) -> R<()> {
    let s = UdpSocket::bind(addr)?;
    tune_buffers(&s);
    s.set_nonblocking(true)?;
    let mut hs = HybridResponder::with_streams();
    let mut waiting = BTreeMap::<u32, Session>::new();
    let mut active: Option<StreamPeer<()>> = None;
    let mut dest = addr;
    let mut buf = [0; 4096];
    let mut flows = BTreeMap::new();
    let mut seen_stale = 0_u16;
    let mut quiet = None;
    let mut checkpoints = [600, 2200].into_iter().peekable();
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
                let next = waiting.remove(&id).unwrap();
                if mode == Some("series") {
                    let stats = next.stream_queue_stats();
                    println!(
                        "queued {} {} {}",
                        stats.peak_packets, stats.peak_bytes, stats.dropped
                    );
                    std::io::Write::flush(&mut std::io::stdout())?;
                }
                if mode == Some("outage") {
                    a.replace_after_outage(&(), next, now)?;
                } else {
                    a.replace(&(), next, now)?;
                }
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
            if !serve(a.connection(), &mut flows, expected)? {
                active = None;
                flows.clear();
                continue;
            }
            work |= a.flush(&s, dest)? != 0;
            if mode == Some("retain") && flows.values().any(|flow| flow.size == expected / 2) {
                let elapsed = quiet.get_or_insert_with(Instant::now).elapsed();
                if let Some(&ms) = checkpoints.peek()
                    && elapsed >= Duration::from_millis(ms)
                {
                    let held = a.connection().retained_fec();
                    println!(
                        "held {ms} {} {} {} {}",
                        held.bytes, held.stripes, held.sources, held.repairs
                    );
                    std::io::Write::flush(&mut std::io::stdout())?;
                    checkpoints.next();
                }
            }
            if mode == Some("rest") {
                for p in a.session().paths() {
                    if p.stale && seen_stale & (1 << p.id) == 0 {
                        println!("stale {}", p.id);
                        seen_stale |= 1 << p.id;
                    }
                }
            }
            due = a.next_send();
        }
        if !work {
            idle(std::iter::once(&s), due)?;
        }
    }
    Err("server deadline".into())
}

fn client(addr: SocketAddr, mode: Option<&str>) -> R<()> {
    let two_paths = matches!(mode, Some("lanes" | "flip" | "gaps" | "rate"));
    let rpc = mode == Some("rpc");
    let moving = !rpc && !two_paths;
    let mut drain = None;
    let mut restarted = false;
    let mut known = None;
    let mut below = None;
    let count = if rpc { 4 } else { N };
    let (milestones, limits): (&[usize], &[usize]) = if mode == Some("series") {
        (
            &[
                (N * 80) << 10,
                (N * 160) << 10,
                (N * 240) << 10,
                (N * 320) << 10,
                (N * 400) << 10,
            ],
            &[112 << 10, 192 << 10, 272 << 10, 352 << 10, 432 << 10, SIZE],
        )
    } else {
        (&[TOTAL / 4, TOTAL * 2 / 3], &[288 << 10, 480 << 10, SIZE])
    };
    let mut sent_at = None;
    let mut resume = Instant::now();
    let mut times = Vec::new();
    let mut overlap = 0;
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
    let mut ids = (0..count)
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
            if mode == Some("outage") {
                active.replace_after_outage(&addr, next, Instant::now())?;
            } else {
                active.replace(&addr, next, Instant::now())?;
            }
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
                    if end > if j == count { 16384 } else { SIZE }
                        || !bytes
                            .iter()
                            .zip(&data[j][reads[j]..end])
                            .all(|(&x, &y)| x == !y)
                    {
                        return Err(format!("corrupt stream {id} at {}", reads[j]).into());
                    }
                    reads[j] = end;
                    if j == count && end == writes[j] {
                        times.push(
                            now.duration_since(sent_at.take().ok_or("unsolicited reply")?)
                                .as_micros(),
                        );
                        overlap += usize::from(reads[..count].iter().sum::<usize>() < count * SIZE);
                        resume = now + Duration::from_millis(6);
                    }
                }
                Event::Finished { id } => {
                    let j = ids.iter().position(|&v| id == v).ok_or("unknown fin")?;
                    if reads[j] != if j == count { 16384 } else { SIZE } || finished[j] {
                        return Err("unexpected fin".into());
                    }
                    finished[j] = true;
                }
                e => return Err(format!("unexpected client event {e:?}").into()),
            }
        }
        let got = reads.iter().sum::<usize>();
        if rpc && ids.len() == count && got >= 64 << 10 {
            ids.push(c.open("echo.test:7")?);
        }
        if moving && at.len() < milestones.len() && switch.is_none() && got >= milestones[at.len()]
        {
            at.push(got);
            switch = Some(thread::spawn(move || dial(addr)));
        }
        // Keep application data for each replacement even if the
        // handshake worker is delayed while the old socket keeps sending.
        let committed = at.len() - usize::from(switch.is_some());
        let limit = if !moving { SIZE } else { limits[committed] };
        for (j, &id) in ids.iter().enumerate() {
            if j == count {
                if sent_at.is_none() && times.len() < 16 && Instant::now() >= resume {
                    sent_at = Some(Instant::now());
                    let end = writes[j] + 1024;
                    if c.write(id, &data[j][writes[j]..end])? != 1024 {
                        return Err("short RPC write".into());
                    }
                    writes[j] = end;
                    if end == 16384 {
                        c.finish(id)?;
                    }
                }
                continue;
            }
            let end = limit.min(reads[j] + (128 << 10));
            if writes[j] < end {
                let n = c.write(id, &data[j][writes[j]..end])?;
                writes[j] += n;
                if writes[j] == SIZE {
                    c.finish(id)?;
                }
            }
        }
        work |= active.flush(&sockets.last().unwrap().1, addr)? != 0;
        if mode == Some("rate") {
            use tsubasa_wire_research::session::CongestionPhase;
            let path = active.session().paths().next().ok_or("missing path")?;
            match path.phase {
                Some(CongestionPhase::Drain) => {
                    drain.get_or_insert_with(|| start.elapsed().as_micros());
                }
                Some(CongestionPhase::Startup) if drain.is_some() => restarted = true,
                _ => {}
            }
            if let Some(loss) = path.line_loss {
                known.get_or_insert_with(|| start.elapsed().as_micros());
                below = Some(loss);
            }
        }
        if finished[..count + usize::from(rpc)].iter().all(|v| *v)
            && (!moving || switch.is_none() && at.len() == milestones.len())
        {
            let elapsed = start.elapsed().as_micros();
            let stats = active.connection().coding_stats();
            if rpc {
                print!("rpc {got} {elapsed} {overlap}");
                for ms in times {
                    print!(" {ms}");
                }
                println!(
                    " {} {} {} {}",
                    stats.sources, stats.groups, stats.repairs, stats.interactive_sources
                );
                return Ok(());
            }
            if two_paths {
                print!("lanes {N} {got} ");
                if mode == Some("gaps") {
                    print!("{} ", stats.gap_groups);
                }
                if mode == Some("rate") {
                    let hint = active.session().peer_line();
                    print!(
                        "{} {} {} ",
                        hint.map_or(0., |h| h.bandwidth),
                        hint.map_or(0., |h| h.aggregate),
                        hint.map_or(0, |h| h.minimum_rtt.as_millis())
                    );
                    print!(
                        "{} {} {} {:.6} ",
                        drain.unwrap_or_default(),
                        u8::from(restarted),
                        known.unwrap_or_default(),
                        below.unwrap_or(-1.)
                    );
                }
                if mode == Some("flip") {
                    print!("{} {} ", stats.helper_sources, stats.helper_repairs);
                }
            } else {
                print!("migrated {N} {got} ");
                for offset in at {
                    print!("{offset} ");
                }
            }
            println!(
                "{elapsed} {} {} {} {} {} {} {} {} {} {} {}",
                longest_gap.as_micros(),
                stats.sources,
                stats.groups,
                stats.largest_group,
                stats.repairs,
                stats.whole_repairs,
                stats.compact_sources,
                stats.compact_repairs,
                stats.halved,
                stats.departed_paths,
                stats.rerouted_repairs
            );
            return Ok(());
        }
        if !work {
            let timer = active.next_send();
            let wake = if rpc && ids.len() > count && sent_at.is_none() && times.len() < 16 {
                Some(timer.map_or(resume, |t| t.min(resume)))
            } else {
                timer
            };
            idle(sockets.iter().map(|entry| &entry.1), wake)?;
        }
    }
    Err(format!("deadline received {reads:?} written {writes:?}").into())
}
// Sixteen request/reply bursts share the same stream. Continue servicing
// reports and timers while the application pauses between requests.
fn bursts<const STEP: usize>(addr: SocketAddr, paired: bool, rest: bool, retain: bool) -> R<()> {
    let size = STEP * 16;
    let (socket, mut link) = dial(addr)?;
    let mut sockets = vec![socket];
    if paired {
        let extra = UdpSocket::bind("127.0.0.1:0")?;
        tune_buffers(&extra);
        extra.connect(addr)?;
        extra.set_nonblocking(true)?;
        link.add_path(&extra)?;
        sockets.push(extra);
    }
    let mut peer = StreamPeer::new(addr, link, 0x7a165782)?;
    let id = peer.connection().open("echo.test:7")?;
    let bytes: Vec<_> = (0..size).map(|i| byte(0, i)).collect();
    let start = Instant::now();
    let mut next = start;
    let mut issued = None;
    let mut times = Vec::new();
    let mut got = 0;
    let mut buf = [0; 4096];
    while start.elapsed() < Duration::from_secs(40) {
        for socket in &sockets {
            for _ in 0..32 {
                match socket.recv(&mut buf) {
                    Ok(n) => {
                        if n >= 4 && buf[..4] == peer.session().id().to_be_bytes() {
                            peer.receive(&buf[..n], addr, Instant::now())?;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let connection = peer.connection();
        while let Some(event) = connection.poll_event() {
            match event {
                Event::Data {
                    id: stream,
                    bytes: part,
                } if stream == id => {
                    let end = got + part.len();
                    if end > size
                        || end > (times.len() + 1) * STEP
                        || !part.iter().zip(&bytes[got..end]).all(|(&x, &y)| x == !y)
                    {
                        return Err("bad burst reply".into());
                    }
                    got = end;
                    if got % STEP == 0 {
                        let now = Instant::now();
                        times.push(
                            now.duration_since(issued.take().ok_or("unexpected data")?)
                                .as_micros(),
                        );
                        next = now
                            + if retain && times.len() == 8 {
                                Duration::from_millis(2500)
                            } else if rest && times.len() == 8 {
                                Duration::from_secs(23)
                            } else {
                                Duration::from_millis(6)
                            };
                    }
                }
                Event::Finished { id: stream } if stream == id && got == size => {
                    let state = connection.burst_estimate(0).unwrap();
                    print!("bursts {size}");
                    for us in times {
                        print!(" {us}");
                    }
                    print!(" {} {:.3} {}", state.samples, state.rate, state.held);
                    if retain {
                        print!(" {}", connection.coding_stats().watermark_pings);
                    }
                    if paired {
                        print!(" {}", connection.coding_stats().copies);
                    }
                    if rest {
                        print!(" {}", connection.coding_stats().idle_pings);
                    }
                    println!();
                    return Ok(());
                }
                _ => return Err("unexpected burst event".into()),
            }
        }
        if got < size && issued.is_none() && Instant::now() >= next {
            issued = Some(Instant::now());
            if connection.write(id, &bytes[got..got + STEP])? != STEP {
                return Err("short burst write".into());
            }
            if got + STEP == size {
                connection.finish(id)?;
            }
        }
        if peer.flush(&sockets[0], addr)? == 0 {
            let timer = peer
                .next_send()
                .into_iter()
                .chain((got < size && issued.is_none()).then_some(next))
                .min();
            idle(sockets.iter(), timer)?;
        }
    }
    Err("burst deadline".into())
}

fn main() -> R<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().ok_or("missing role")?;
    let addr: SocketAddr = args.next().ok_or("missing address")?.parse()?;
    if !addr.ip().is_loopback() {
        return Err("local fixture".into());
    }
    let case = args.next();
    match mode.as_str() {
        "client" => match case.as_deref() {
            Some("bursts") => bursts::<32768>(addr, false, false, false),
            Some("retain") => bursts::<{ 72 << 10 }>(addr, false, false, true),
            Some("quick") => bursts::<1024>(addr, true, false, false),
            Some("rest") => bursts::<1024>(addr, true, true, false),
            mode => client(addr, mode),
        },
        "server" => server(
            addr,
            match case.as_deref() {
                Some("quick" | "rest") => 16 * 1024,
                Some("rpc") => 0,
                Some("retain") => 16 * (72 << 10),
                _ => SIZE,
            },
            case.as_deref(),
        ),
        _ => Err("role".into()),
    }
}
