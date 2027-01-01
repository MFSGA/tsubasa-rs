//! Ordinary Wire v2, one authenticated peer per session. Optional ML-KEM key upgrade.
mod brief;
mod carried;
pub use carried::LineEstimate;
mod datagrams;
mod declaration;
mod every;
pub use datagrams::DatagramStats;
use datagrams::{Datagrams, Message};
mod migration;
mod stream;
pub use migration::StreamPeer;
#[cfg(all(test, feature = "transport"))]
pub(crate) use migration::handshake_pair;
pub use stream::StreamQueueStats;
pub(crate) const STREAM_BURST: usize = 64;
const LAST: u64 = 1 << 32;
const STREAM: u64 = 1 << 3;
const DATAGRAM: u64 = 1 << 4;
const PACKET: u64 = 1 << 19;
mod calibration;
pub use calibration::Sizes;
mod hybrid;
const SHORT: u64 = 1 << 15;
const BRIEF: u64 = 1 << 25;
const COMMON: u64 = SHORT | BRIEF | calibration::PROBED;
const THIRDS: u64 = 1 << 24;
mod routes;
pub use crate::controller::{Mode as CongestionPhase, ResumeStatus};
pub use routes::{KeepOpen, PathMetrics};
mod upgrade;
use crate::{
    Frame, Packet,
    auth::{Input, Receiver, Sender},
    decode, encode,
    negotiation::{negotiate, parse_offer, validate_timestamp},
    reassembly::Reassembler,
};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
pub use hybrid::{HybridCache, HybridResponder, dial_hybrid};
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use std::{
    borrow::Cow,
    net::{SocketAddr, UdpSocket},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;
pub type R<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// Darwin rejects sendto on an already connected UDP socket, even if
// the address matches. Only use send for the intended connected peer.
// Unconnected listeners still address each authenticated path separately.
fn send_wire(sock: &UdpSocket, peer: SocketAddr, bytes: &[u8]) -> std::io::Result<usize> {
    #[cfg(target_vendor = "apple")]
    if sock.peer_addr().is_ok_and(|connected| connected == peer) {
        return sock.send(bytes);
    }
    sock.send_to(bytes, peer)
}

fn expand(prk: &[u8], label: &[u8], suffix: &[u8]) -> R<Zeroizing<[u8; 32]>> {
    let hk = Hkdf::<Sha256>::from_prk(prk).map_err(|_| "invalid PRK")?;
    let mut info = label.to_vec();
    info.extend_from_slice(suffix);
    let mut key = Zeroizing::new([0; 32]);
    hk.expand(&info, &mut *key).map_err(|_| "expand failed")?;
    Ok(key)
}
fn now() -> R<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
pub fn accept(sock: &UdpSocket, psk: &[u8; 32]) -> R<Session> {
    let mut buf = vec![0u8; 4096];
    let (n, peer) = sock.recv_from(&mut buf)?;
    let (reply, session) = respond(&buf[..n], psk)?;
    sock.connect(peer)?;
    sock.send(&reply)?;
    Ok(session)
}

pub fn respond(buf: &[u8], psk: &[u8; 32]) -> R<(Vec<u8>, Session)> {
    respond_with_policy(buf, psk, false)
}
pub fn respond_with_policy(buf: &[u8], psk: &[u8; 32], pq: bool) -> R<(Vec<u8>, Session)> {
    let n = buf.len();
    if !(128..=280).contains(&n) || buf[..4] != [0, 0, 0, 0] {
        return Err("invalid greeting".into());
    }
    let client_public: [u8; 32] = buf[4..36].try_into()?;
    let key = expand(psk, b"tsubasa-handshake-v1|", &client_public)?;
    let aead = Aes256Gcm::new_from_slice(&*key).map_err(|_| "key")?;
    let plaintext = aead
        .decrypt(
            Nonce::from_slice(&buf[36..48]),
            Payload {
                msg: &buf[48..n],
                aad: &client_public,
            },
        )
        .map_err(|_| "greeting authentication failed")?;
    if plaintext.len() < 64 {
        return Err("short greeting".into());
    }
    let timestamp = u64::from_be_bytes(plaintext[..8].try_into()?);
    validate_timestamp(timestamp, now()?).map_err(|_| "greeting time")?;
    let offer = parse_offer(&plaintext[8..]).map_err(|_| "greeting fields")?;
    if pq && offer.capabilities & 1 == 0 {
        return Err("PQ required".into());
    }
    let caps = negotiate(offer, COMMON | u64::from(pq))
        .map_err(|_| "unsupported version")?
        .capabilities;
    let secret = StaticSecret::random_from_rng(OsRng);
    let srv_public = PublicKey::from(&secret).to_bytes();
    let shared = secret.diffie_hellman(&PublicKey::from(client_public));
    if !shared.was_contributory() {
        return Err("invalid public key".into());
    }
    let mut random = OsRng;
    let sid = loop {
        let v = random.next_u32();
        if v != 0 {
            break v;
        }
    };
    let mut transcript = Vec::with_capacity(65);
    transcript.extend_from_slice(&client_public);
    transcript.extend_from_slice(&srv_public);
    let response_key = expand(psk, b"tsubasa-handshake-v1|", &transcript)?;
    let cipher = Aes256Gcm::new_from_slice(&*response_key).map_err(|_| "key")?;
    let mut response_plain = vec![0; 68];
    response_plain[..8].copy_from_slice(&now()?.to_be_bytes());
    response_plain[8..12].copy_from_slice(&sid.to_be_bytes());
    response_plain[12..15].copy_from_slice(&[1, 1, 2]);
    response_plain[17..25].copy_from_slice(&caps.to_le_bytes());
    response_plain[15..17].copy_from_slice(&[2, 8]);
    let mut nonce = [0; 12];
    random.fill_bytes(&mut nonce);
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &response_plain,
                aad: &srv_public,
            },
        )
        .map_err(|_| "response encryption")?;
    let mut response = srv_public.to_vec();
    response.extend_from_slice(&nonce);
    response.extend_from_slice(&sealed);
    Ok((
        response,
        session(psk, shared, transcript, sid, false, caps)?,
    ))
}

fn session(
    psk: &[u8; 32],
    shared: x25519_dalek::SharedSecret,
    mut transcript: Vec<u8>,
    sid: u32,
    client: bool,
    caps: u64,
) -> R<Session> {
    transcript.push(2);
    let (prk, _) = Hkdf::<Sha256>::extract(Some(psk), shared.as_bytes());
    let c2s = expand(&prk, b"tsubasa key c2s v0|", &transcript)?;
    let s2c = expand(&prk, b"tsubasa key s2c v0|", &transcript)?;

    let (send, receive) = if client { (c2s, s2c) } else { (s2c, c2s) };
    let chain = if caps & 1 != 0 {
        transcript.extend(caps.to_le_bytes());
        Some(expand(&prk, b"tsubasa chain v1|", &transcript)?)
    } else {
        None
    };
    let mut rx = Receiver::new(sid, &receive).map_err(|_| "receive session")?;
    let mut tx = Sender::new(sid, &send).map_err(|_| "send session")?;
    tx.short = caps & SHORT != 0;
    rx.short = tx.short;
    Ok(Session {
        initiator: client,
        outgoing: Default::default(),
        migration: Default::default(),
        line: Default::default(),
        caps,
        brief: Default::default(),
        highest_seq: 0,
        link: Default::default(),
        streams: Default::default(),
        long_received: false,
        long_confirmed: false,
        started: Instant::now(),
        every: None,
        reports: Default::default(),
        round: Default::default(),
        seen: Default::default(),
        chain,
        upgraded: false,
        retry_keys: None,
        symbols: Default::default(),
        replies: vec![],
        rx,
        tx,
        fragments: Reassembler::new(64),
        id: sid,
        routes: routes::Routes::new(!client, caps & SHORT != 0),
        fec: None,
        along: (caps & (1 << 17) != 0).then(|| Box::new(crate::along::Along::default())),
    })
}
pub fn initiate(sock: &UdpSocket, psk: &[u8; 32]) -> R<Session> {
    let attempt = Attempt::send(sock, psk, false)?;
    let mut buf = [0; 281];
    let n = sock.recv(&mut buf)?;
    attempt.finish(&buf[..n], psk)
}

/// Keep every outstanding ordinary greeting until the five-second dial expires.
pub fn dial(sock: &UdpSocket, psk: &[u8; 32]) -> R<Session> {
    dial_with_policy(sock, psk, false)
}
pub fn dial_with_policy(sock: &UdpSocket, psk: &[u8; 32], pq: bool) -> R<Session> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut wait = Duration::from_millis(250);
    let mut pending = Vec::new();
    let mut buf = [0; 281];
    while Instant::now() < deadline {
        let next = deadline.min(Instant::now() + wait);
        wait *= 2;
        match Attempt::send(sock, psk, pq) {
            Ok(attempt) => pending.push(attempt),
            Err(e) => {
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                return Err(e);
            }
        }
        loop {
            let left = next.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            sock.set_read_timeout(Some(left))?;
            match sock.recv(&mut buf) {
                Ok(n) => {
                    for attempt in pending.iter().rev() {
                        if let Ok(mut session) = attempt.finish(&buf[..n], psk) {
                            if pq {
                                let before = Instant::now();
                                session.exchange_kem(sock)?;
                                session
                                    .routes
                                    .seed(session.routes.handshake.min(before.elapsed()));
                            }
                            return Ok(session);
                        }
                    }
                }
                Err(_) => {
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    break;
                }
            }
        }
    }
    Err("handshake timeout".into())
}

struct Attempt {
    sent: Instant,
    pq: bool,
    secret: StaticSecret,
    public: [u8; 32],
}
impl Attempt {
    fn send(sock: &UdpSocket, psk: &[u8; 32], pq: bool) -> R<Self> {
        sock.peer_addr()?;
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&secret).to_bytes();
        let key = expand(psk, b"tsubasa-handshake-v1|", &public)?;
        let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| "key")?;
        let mut nonce = [0; 12];
        OsRng.fill_bytes(&mut nonce);
        let mut plain = [0; 64];
        plain[..8].copy_from_slice(&now()?.to_be_bytes());
        plain[8..14].copy_from_slice(&[1, 2, 2, 2, 2, 8]);
        plain[14..22].copy_from_slice(&(COMMON | u64::from(pq)).to_le_bytes());
        let mut hello = vec![0; 4];
        hello.extend(public);
        hello.extend(nonce);
        hello.extend(
            cipher
                .encrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &plain,
                        aad: &public,
                    },
                )
                .map_err(|_| "hello")?,
        );
        let sent = Instant::now();
        sock.send(&hello)?;
        Ok(Self {
            secret,
            public,
            pq,
            sent,
        })
    }
    fn finish(&self, buf: &[u8], psk: &[u8; 32]) -> R<Session> {
        let trip = self.sent.elapsed();
        let n = buf.len();
        let public = self.public;
        let secret = &self.secret;
        if !(128..=280).contains(&n) {
            return Err("response size".into());
        }
        let server: [u8; 32] = buf[..32].try_into()?;
        let transcript = [public, server].concat();
        let key = expand(psk, b"tsubasa-handshake-v1|", &transcript)?;
        let cipher = Aes256Gcm::new_from_slice(&*key).map_err(|_| "key")?;
        let reply = cipher
            .decrypt(
                Nonce::from_slice(&buf[32..44]),
                Payload {
                    msg: &buf[44..n],
                    aad: &server,
                },
            )
            .map_err(|_| "response authentication")?;
        validate_timestamp(u64::from_be_bytes(reply[..8].try_into()?), now()?)
            .map_err(|_| "response time")?;
        let sid = u32::from_be_bytes(reply[8..12].try_into()?);
        if reply[12..15] != [1, 1, 2] {
            return Err("expected version 2".into());
        }
        // Convert the selected version into a singleton range for TLV validation.
        let mut fields = vec![1, 2, 2, 2];
        fields.extend_from_slice(&reply[15..]);
        let peer = parse_offer(&fields).map_err(|_| "response fields")?;
        if self.pq && peer.capabilities & 1 == 0 {
            return Err("PQ required".into());
        }
        let shared = secret.diffie_hellman(&PublicKey::from(server));
        if !shared.was_contributory() {
            return Err("invalid public key".into());
        }
        let mut s = session(
            psk,
            shared,
            transcript,
            sid,
            true,
            peer.capabilities & (COMMON | u64::from(self.pq)),
        )?;
        if self.pq {
            // The second exchange may complete sooner. Seed the estimator
            // once after both phases, with the shorter observed round trip.
            s.routes.handshake = trip;
        } else {
            s.routes.seed(trip);
        }
        Ok(s)
    }
}
#[derive(Default)]
struct Stats {
    highest: u64,
    came: u128,
    packets: u64,
    bytes: u64,
    received: u64,
    requested: bool,
    wait: Option<Instant>,
    probe: bool,
    closed: bool,
    told: Option<(Instant, u64)>,
}

mod feedback;

pub struct Session {
    initiator: bool,
    outgoing: datagrams::Outgoing,
    migration: migration::Notice,
    line: carried::Line,
    caps: u64,
    started: Instant,
    every: Option<(u16, std::time::Duration)>,
    reports: every::Request,
    round: std::time::Duration,
    seen: std::collections::BTreeMap<u8, u16>,
    brief: brief::Clock,
    highest_seq: u64,
    link: calibration::Link,
    streams: stream::Packets,
    long_received: bool,
    long_confirmed: bool,
    chain: Option<Zeroizing<[u8; 32]>>,
    upgraded: bool,
    retry_keys: Option<Box<upgrade::Retry>>,
    symbols: upgrade::Symbols,
    replies: Vec<Vec<u8>>,
    id: u32,
    tx: Sender,
    rx: Receiver,
    fragments: Reassembler,
    routes: routes::Routes,
    fec: Option<crate::generation::Codec>,
    along: Option<Box<crate::along::Along>>,
}
impl Session {
    /// Wire v2 capability bits selected by both ends.
    pub fn capabilities(&self) -> u64 {
        self.caps
    }
    pub fn smoothed_rtt(&self) -> std::time::Duration {
        self.routes.entries[self.routes.steady()].path.srtt
    }
    fn transmit(&mut self, sock: &UdpSocket, peer: SocketAddr, frame: Vec<u8>) -> R<()> {
        let id = self.routes.pick(Instant::now());
        self.refresh_mss();
        self.send_on(id, sock, peer, frame)
    }
    pub fn next_send(&self) -> Option<Instant> {
        self.outgoing
            .deadline()
            .into_iter()
            .chain(self.along.as_ref().and_then(|a| a.deadline()))
            .chain(self.reports.deadline())
            .chain(self.routes.entries.iter().filter_map(|r| r.stats.wait))
            .chain(self.migration.deadline())
            .chain(self.line.declaration.deadline())
            .chain(self.routes.declaration.deadline())
            .chain(self.link.deadline())
            .chain(self.reach_deadline())
            .chain(self.routes.next_probe(Instant::now()))
            .min()
    }
    pub fn enable_cc(&mut self) {
        self.outgoing.begin(Instant::now());
        // A Streams connection also solicits counters alongside its TALLY.
        self.reports
            .arm(true, !self.streams_available(), Instant::now());
        for r in &mut self.routes.entries {
            r.path
                .pacer
                .get_or_insert_with(Default::default)
                .seed_resume(self.routes.handshake);
        }
        self.start_line_trial();
        self.refresh_mss();
    }
    pub fn enable_fec(&mut self) {
        if self.along.is_none() {
            self.fec.get_or_insert_with(Default::default).short = self.tx.short;
        }
    }
    pub fn flush(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        self.flush_with(sock, peer, &mut None)
    }
    fn flush_with(
        &mut self,
        sock: &UdpSocket,
        peer: SocketAddr,
        fresh: &mut Option<Message<'_>>,
    ) -> R<()> {
        if self.retry_keys.as_ref().is_some_and(|keys| keys.expired()) {
            self.retry_keys = None;
        }
        for reply in self.replies.drain(..) {
            send_wire(sock, peer, &reply)?;
        }
        if self.chain.is_some() {
            return Ok(());
        }
        if self
            .routes
            .entries
            .iter()
            .any(|r| r.stats.wait.is_some_and(|at| Instant::now() >= at))
        {
            self.answer(sock, peer)?;
        }
        self.flush_link(sock, peer)?;
        self.send_request(sock, peer)?;
        self.probe_paths(sock, peer)?;
        self.flush_datagrams(sock, peer, fresh)?;
        if let Some(along) = &mut self.along {
            along.active(self.routes.active_mask());
            for frame in along.due(Instant::now())? {
                self.transmit(sock, peer, frame)?;
            }
        }
        if let Some(codec) = &mut self.fec {
            for frame in codec.due()? {
                self.transmit(sock, peer, frame)?;
            }
        }
        Ok(())
    }
    pub fn id(&self) -> u32 {
        self.id
    }
    pub fn closed(&self) -> bool {
        self.routes.entries.iter().any(|r| r.stats.closed)
    }
    pub fn probe(&mut self, sock: &UdpSocket) -> R<()> {
        self.transmit(sock, sock.peer_addr()?, vec![0x43])?;
        Ok(())
    }
    fn report_value(&mut self, id: usize) -> (u8, Vec<u8>) {
        self.delivery_report(id, true)
    }
    fn delivery_report(&mut self, id: usize, bitmap: bool) -> (u8, Vec<u8>) {
        let s = &mut self.routes.entries[id].stats;
        s.wait = None;
        s.told = Some((Instant::now(), s.bytes));
        let (tag, mut value) = brief::report(
            id,
            s,
            self.started.elapsed().as_micros() as u64,
            self.caps & BRIEF != 0,
        );
        if bitmap && (std::mem::take(&mut s.probe) || self.along.is_some()) {
            value.extend((s.came as u64).to_be_bytes());
            value.extend(((s.came >> 64) as u64).to_be_bytes());
        }
        (tag, value)
    }
    pub fn answer(&mut self, sock: &UdpSocket, peer: SocketAddr) -> R<()> {
        if !self.seen.is_empty() {
            self.send_request(sock, peer)?;
        }
        for id in 0..self.routes.entries.len() {
            let s = &mut self.routes.entries[id].stats;
            if s.wait.is_some_and(|at| Instant::now() < at) || !std::mem::take(&mut s.requested) {
                continue;
            }
            let (tag, value) = self.report_value(id);
            let bytes = encode(&Packet {
                frame: Frame::Empty,
                report_requested: false,
                fields: vec![crate::Field { tag, value: &value }],
            })?;
            self.send_on(id, sock, peer, bytes)?;
        }
        Ok(())
    }

    pub fn send(&mut self, sock: &UdpSocket, seq: u32, data: &[u8]) -> R<()> {
        self.send_to(sock, sock.peer_addr()?, seq, data)
    }
    pub fn send_to(&mut self, sock: &UdpSocket, peer: SocketAddr, seq: u32, data: &[u8]) -> R<()> {
        if self.routes.entries[0].path.pacer.is_some() {
            u16::try_from(data.len())?;
            let at = Instant::now();
            if self.outgoing.deadline().is_some() {
                self.outgoing.push(seq, data, at);
                return self.flush(sock, peer);
            }
            // Consume the caller's slice directly when credit is available.
            // A pacing hold, an upgrade or an earlier control write failure
            // must leave the datagram queued at its original timestamp.
            let mut fresh = Some((seq, Cow::Borrowed(data)));
            let result = self.flush_with(sock, peer, &mut fresh);
            if fresh.is_some() {
                self.outgoing.push(seq, data, at);
            }
            return result;
        }
        let id = if self.routes.entries.len() == 1 {
            0
        } else {
            self.routes.pick(Instant::now())
        };
        self.emit(&mut routes::Burst::single(sock, peer), seq, data, id)
    }
    // Write an unfragmented DATA directly in the buffer that will be
    // authenticated. The length covers the complete application payload,
    // including the flow prefix for a separate Streams datagram.
    fn prepare_data(
        &mut self,
        seq: u32,
        header: usize,
        len: usize,
        size: usize,
        append: impl FnOnce(&mut Vec<u8>),
    ) -> R<Vec<u8>> {
        let mut frame = self.start_packet(size)?;
        let offset = frame.len();
        if header == 4 {
            frame.push(20);
            frame.extend_from_slice(&seq.to_be_bytes()[1..]);
        } else {
            debug_assert_eq!(header, 7);
            frame.push(1);
            frame.extend(u16::try_from(len)?.to_be_bytes());
            frame.extend(seq.to_be_bytes());
        }
        append(&mut frame);
        debug_assert_eq!(frame.len(), offset + header + len);
        frame.resize(offset + size, 0);
        Ok(frame)
    }

    fn emit(&mut self, burst: &mut routes::Burst<'_>, seq: u32, data: &[u8], id: usize) -> R<()> {
        if self.fec.is_none() && self.along.is_none() {
            let shape = self.shape();
            if let Some(header) = shape.header(data.len(), self.tx.short.then_some(4)) {
                let size = shape.padded(header + data.len());
                let frame = self
                    .prepare_data(seq, header, data.len(), size, |p| p.extend_from_slice(data))?;
                return burst.write_prepared(self, id, frame, true);
            }
        }
        self.emit_parts(burst, seq, data, id)
    }

    fn emit_parts(
        &mut self,
        burst: &mut routes::Burst<'_>,
        seq: u32,
        data: &[u8],
        id: usize,
    ) -> R<()> {
        let sock = burst.sock;
        let peer = burst.peer;
        let mut shape = self.sources();
        let mut header = shape.header(data.len(), self.tx.short.then_some(4));
        let total = u16::try_from(data.len())?;
        let parts = if header.is_some() {
            1
        } else {
            data.len().div_ceil(shape.chunk()?)
        };
        let protect = self
            .fec
            .as_mut()
            .is_some_and(|c| c.begin_message(data.len(), parts));
        if protect || self.along.is_some() {
            burst.flush(self)?;
        }
        if self.fec.is_some() && !protect {
            shape = self.shape();
            header = shape.header(data.len(), self.tx.short.then_some(4));
        }
        let chunk = if header.is_some() {
            data.len().max(1)
        } else {
            shape.chunk()?
        };
        for offset in (0..data.len().max(1)).step_by(chunk) {
            let frame = if header.is_some() {
                Frame::Data { seq, payload: data }
            } else {
                Frame::Fragment {
                    message: seq as u16,
                    seq,
                    offset: offset as u16,
                    total,
                    payload: &data[offset..(offset + chunk).min(data.len())],
                }
            };
            let mut bytes = if header == Some(4) {
                let mut b = Vec::with_capacity(shape.padded(4 + data.len()));
                b.push(20);
                b.extend_from_slice(&seq.to_be_bytes()[1..]);
                b.extend_from_slice(data);
                b
            } else {
                encode(&Packet {
                    frame,
                    report_requested: false,
                    fields: vec![],
                })?
            };
            bytes.resize(shape.padded(bytes.len()), 0);
            let frames = if let Some(along) = &mut self.along {
                // Sliding repairs estimate loss from the latest 128 arrivals.
                // Request measurement cadence on the first source even when
                // pacing is off. An existing fast request keeps its serial.
                let now = Instant::now();
                self.reports.arm(true, true, now);
                along.active(self.routes.active_mask());
                along.push(bytes, now)?
            } else if protect && let Some(codec) = &mut self.fec {
                codec.push(bytes)?
            } else {
                burst.write(self, id, bytes, true)?;
                continue;
            };
            for frame in frames {
                if matches!(frame[0] & 63, 8 | 22 | 24) {
                    self.transmit(sock, peer, frame)?
                } else {
                    self.send_on(id, sock, peer, frame)?
                }
            }
        }
        if protect && let Some(codec) = &mut self.fec {
            for f in codec.end_message()? {
                self.transmit(sock, peer, f)?;
            }
        }
        Ok(())
    }
    pub fn open(&mut self, wire: &[u8]) -> R<Option<Vec<u8>>> {
        Ok(self.open_sequenced(wire)?.map(|(_, bytes)| bytes))
    }
    pub fn open_sequenced(&mut self, wire: &[u8]) -> R<Option<(u32, Vec<u8>)>> {
        if self.fec.is_some() || self.along.is_some() {
            return Err("use receive for FEC batches".into());
        }
        Ok(self.receive(wire)?.pop())
    }
    pub fn receive(&mut self, wire: &[u8]) -> R<Vec<(u32, Vec<u8>)>> {
        self.receive_packet(Input::Shared(wire), None)
    }
    pub fn receive_from(&mut self, wire: &[u8], addr: SocketAddr) -> R<Vec<(u32, Vec<u8>)>> {
        self.receive_packet(Input::Shared(wire), Some(addr))
    }
    pub(crate) fn receive_packet(
        &mut self,
        input: Input<'_>,
        addr: Option<SocketAddr>,
    ) -> R<Vec<(u32, Vec<u8>)>> {
        self.receive_view(input, addr).map(Datagrams::into_owned)
    }
    // Socket owners can send a direct payload before reusing the receive
    // slot. The public API still returns independent, owned datagrams.
    pub(crate) fn receive_view<'a>(
        &mut self,
        input: Input<'a>,
        addr: Option<SocketAddr>,
    ) -> R<Datagrams<'a>> {
        // Arrival timestamps exclude our own decoding and report processing.
        let now = Instant::now();
        let wire = input.as_ref();
        if wire.get(4).is_some_and(|v| v & 128 == 0)
            && let Some(keys) = &mut self.retry_keys
        {
            self.replies.extend(keys.answer(wire)?);
            return Ok(Datagrams::default());
        }
        let len = wire.len();
        let (bytes, ctr) = self.rx.open_counted(input).map_err(|_| "open")?;
        match bytes {
            Cow::Borrowed(raw) => self.receive_plain(raw, addr, now, len, ctr),
            Cow::Owned(raw) => {
                let data = self.receive_plain(&raw, addr, now, len, ctr)?;
                Ok(Datagrams::from(data.into_owned()))
            }
        }
    }
    fn receive_plain<'a>(
        &mut self,
        bytes: &'a [u8],
        addr: Option<SocketAddr>,
        now: Instant,
        len: usize,
        ctr: u64,
    ) -> R<Datagrams<'a>> {
        if !self.initiator && self.routes.handshake.is_zero() {
            self.routes.seed(self.started.elapsed());
        }
        self.retry_keys = None;
        if self.chain.is_some() {
            self.respond_kem(bytes)?;
            return Ok(Datagrams::default());
        }
        if self.upgraded && bytes[0] & 63 == 14 {
            return Err("late KEM frame".into());
        }
        let packet = decode(bytes)?;
        let id = ((ctr >> 56) & 127) as usize;
        let changed = self.routes.learn(id, addr, ctr)?;
        self.long_received |= len >= 600;
        self.link.incoming(id, &packet.frame, len, self.overhead());
        if changed {
            if id != 0 {
                self.reports.arm(true, false, Instant::now());
            }
            self.refresh_mss();
        }
        for field in &packet.fields {
            self.link.field(field, &mut self.seen);
            if field.tag == 17 {
                self.refresh_mss();
            }
            if field.tag == 2 {
                self.confirm(field.value, now);
            }
            self.migration.observe(field, &mut self.seen);
            self.observe_line(field);
            if !self.initiator {
                self.routes.carry_field(field, &mut self.seen);
            }
            if field.tag == 0x17 && field.value.len() == 6 {
                let v = u16::from_be_bytes(field.value[..2].try_into()?);
                if self
                    .every
                    .is_none_or(|(prev, _)| v.wrapping_sub(prev) as i16 > 0)
                {
                    let us = u32::from_be_bytes(field.value[2..].try_into()?);
                    self.every = Some((v, std::time::Duration::from_micros(us.into())));
                }
                self.seen.insert(field.tag, self.every.unwrap().0);
            }
            let full;
            let v = match field.tag {
                1 => field.value,
                5 if self.caps & BRIEF != 0 => {
                    let Some(value) = self.brief.expand(field.value, now) else {
                        continue;
                    };
                    full = value;
                    &full
                }
                _ => continue,
            };
            if matches!(v.len(), 37 | 53)
                && let Some(r) = self.routes.entries.get(v[0] as usize)
            {
                self.long_confirmed |= r.path.was_long(u64::from_be_bytes(v[1..9].try_into()?));
            }
            self.measure_report(v, now);
        }
        if let Some(codec) = &mut self.fec {
            let path = &self.routes.entries[id].path;
            codec.retry = (path.srtt + path.variance * 4).max(std::time::Duration::from_millis(60));
            codec.control(&packet)?;
            codec.arrived(ctr);
        }
        self.routes.heard(id, now, ctr);
        let s = &mut self.routes.entries[id].stats;
        if ctr >= s.highest {
            let delta = ctr - s.highest;
            s.came = if delta >= 128 {
                1
            } else {
                (s.came << delta) | 1
            };
            s.highest = ctr;
            s.received = now.saturating_duration_since(self.started).as_micros() as u64;
        } else if s.highest - ctr < 128 {
            s.came |= 1 << (s.highest - ctr);
        }
        s.packets += 1;
        s.bytes += len as u64;
        s.probe |= self.caps & calibration::PROBED != 0
            && matches!(packet.frame, Frame::Other { kind: 5, .. });
        let asks = packet.report_requested
            || !matches!(packet.frame, Frame::Empty)
                && self.every.is_some_and(|(_, period)| {
                    !period.is_zero()
                        && s.told.is_none_or(|(at, bytes)| {
                            every::Request::worth(at.elapsed(), period, s.bytes - bytes)
                        })
                });
        if asks {
            // WANT is explicit even on a KEEP. Only periodic reports for
            // idle samples can wait to share a packet with application data.
            s.request(
                now,
                !packet.report_requested && matches!(packet.frame, Frame::Other { kind: 3, .. }),
            );
        }
        s.closed |= matches!(
            packet.frame,
            Frame::Other {
                kind: 3,
                body: [2, _, ..]
            }
        );
        if self.streams_available()
            && let Frame::Other {
                kind: kind @ (15 | 19),
                body,
            } = packet.frame
        {
            let active = self.streams.receive(id, kind, body)?;
            if active {
                self.routes.received_on(id, now);
            }
            return Ok(Datagrams::default());
        }
        if matches!(
            packet.frame,
            Frame::Data { .. }
                | Frame::Fragment { .. }
                | Frame::Other {
                    kind: 7 | 8 | 13 | 20..=24,
                    ..
                }
        ) {
            self.routes.received_on(id, now);
        }
        let mut ready = Datagrams::default();
        if let Some(along) = &mut self.along
            && let Frame::Other {
                kind: kind @ (13 | 23 | 24),
                body,
            } = packet.frame
        {
            let arrivals = along.receive(kind, body, Instant::now())?;
            if let Some(frame) = arrivals.direct {
                ready.first = self.deliver(frame)?;
            }
            for inner in arrivals.recovered {
                ready.append(self.deliver(decode(&inner)?.frame)?);
            }
        } else if let Frame::Other {
            kind: kind @ (7 | 8 | 21 | 22),
            body,
        } = packet.frame
        {
            if let Some(codec) = &mut self.fec {
                for inner in codec.receive(kind, body)? {
                    ready.append(self.deliver(decode(&inner)?.frame)?);
                }
            } else if matches!(kind, 7 | 21)
                && let Some(inner) = body.get(if kind == 7 { 6.. } else { 3.. })
            {
                ready.first = self.deliver(decode(inner)?.frame)?;
            }
        } else {
            ready.first = self.deliver(packet.frame)?;
        }
        Ok(ready)
    }
    fn deliver<'a>(&mut self, frame: Frame<'a>) -> R<Option<Message<'a>>> {
        match &frame {
            Frame::Data { seq, .. } | Frame::Fragment { seq, .. } => {
                self.highest_seq = self.highest_seq.max(u64::from(*seq))
            }
            Frame::Other { kind: 20, body } if body.len() >= 3 => {
                let seq = crate::nearest(self.highest_seq, brief::u24(body), 24);
                self.highest_seq = self.highest_seq.max(seq);
                return Ok(Some((seq as u32, Cow::Borrowed(&body[3..]))));
            }
            _ => {}
        }
        match frame {
            Frame::Data { payload, seq } => Ok(Some((seq, Cow::Borrowed(payload)))),
            Frame::Fragment { seq, .. } => Ok(self
                .fragments
                .push(&frame)?
                .map(|data| (seq, Cow::Owned(data)))),
            _ => Ok(None),
        }
    }
}
