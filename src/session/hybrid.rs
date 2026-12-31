//! Wire v2 §3.7. Only authenticated pieces are added to a handshake.
use super::*;
use crate::fec::{combine, recover, symbol, unpack_symbol};
use ml_kem::{
    MlKem768,
    kem::{Decapsulate, Encapsulate, Kem, KeyExport, TryKeyInit},
    ml_kem_768::{Ciphertext, EncapsulationKey},
};
use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

const KEY: usize = 1184;
const CT: usize = 1088;
const STREAM_FEATURES: u64 = STREAM | carried::CAP | LAST;
const ALONG: u64 = 1 << 17;

// §5.11 generation zero, followed by the §3.7 coefficient stream.
fn row(n: usize, i: usize) -> Vec<u8> {
    if i < n {
        let mut unit = vec![0; n];
        unit[i] = 1;
        return unit;
    }
    crate::fec::mixed(0, (i - n) as u32, n)
}

struct Split(Vec<Vec<u8>>);
impl Split {
    fn new(value: &[u8], n: usize) -> R<Self> {
        let width = value.len().div_ceil(n);
        let mut padded = value.to_vec();
        padded.resize(n * width, 0);
        Ok(Self(
            padded
                .chunks_exact(width)
                .map(|p| symbol(p, width + 2).map_err(|_| "piece size".into()))
                .collect::<R<_>>()?,
        ))
    }
    fn append(&self, plain: &mut Vec<u8>, index: u8) -> R<()> {
        let n = self.0.len();
        let i = index as usize;
        let part = if i < n {
            self.0[i][2..].to_vec()
        } else {
            combine(&self.0, &row(n, i)).map_err(|_| "piece repair")?
        };
        if n == 3 {
            plain.extend([7, 2, n as u8, index, 0]);
            plain.resize(plain.len() + OsRng.next_u32() as usize % 64, 0);
            plain.extend(part);
        } else {
            plain.extend([5, (part.len() + 2) as u8, n as u8, index]);
            plain.extend(part);
            let room = 216 - plain.len();
            plain.resize(plain.len() + 1 + OsRng.next_u32() as usize % room, 0);
        }
        Ok(())
    }
}

struct Piece<'a> {
    caps: u64,
    n: usize,
    index: usize,
    body: &'a [u8],
}
fn read_fields(mut fields: &[u8], size: usize) -> R<Piece<'_>> {
    let mut found = None;
    let mut version = false;
    let mut features = 0;
    let mut caps = false;
    while !fields.is_empty() && fields[0] != 0 {
        let &[tag, len, ..] = fields else {
            return Err("short field".into());
        };
        let (v, rest) = fields[2..]
            .split_at_checked(len as usize)
            .ok_or("field length")?;
        fields = rest;
        match tag {
            1 => {
                if version
                    || !(if size == CT {
                        v == [2]
                    } else {
                        v.len() == 2 && v[0] <= 2 && v[1] >= 2
                    })
                {
                    return Err("version".into());
                }
                version = true;
            }
            2 => {
                if caps {
                    return Err("repeated capabilities".into());
                }
                caps = true;
                let mut bytes = [0; 8];
                let n = v.len().min(8);
                bytes[..n].copy_from_slice(&v[..n]);
                features = u64::from_le_bytes(bytes);
            }
            5 | 7 => {
                let &[n, i, ref bytes @ ..] = v else {
                    return Err("piece header".into());
                };
                let (n, index) = (n as usize, i as usize);
                if found.is_some() || !(tag == 7 && n == 3 || tag == 5 && (8..=10).contains(&n)) {
                    return Err("piece count".into());
                }
                let width = size.div_ceil(n) + if index < n { 0 } else { 2 };
                let body = if tag == 7 {
                    if !bytes.is_empty() || fields.len() <= width {
                        return Err("long piece length".into());
                    }
                    let (padding, data) = fields.split_at(fields.len() - width);
                    fields = padding;
                    data
                } else {
                    bytes
                };
                if body.len() != width {
                    return Err("piece length".into());
                }
                found = Some(Piece {
                    n,
                    index,
                    body,
                    caps: 0,
                });
            }
            _ => {}
        }
    }
    if !version || features & 1 == 0 || fields.iter().any(|&v| v != 0) {
        return Err("hybrid fields".into());
    }
    let mut piece = found.ok_or("hybrid piece required")?;
    piece.caps = features;
    Ok(piece)
}

struct Assembly {
    n: usize,
    seen: [bool; 256],
    rows: Vec<(Vec<u8>, Vec<u8>)>,
}
impl Assembly {
    fn new(n: usize) -> Self {
        Self {
            n,
            seen: [false; 256],
            rows: vec![],
        }
    }
    fn accept(&mut self, p: &Piece<'_>) -> R<()> {
        if self.n != p.n || std::mem::replace(&mut self.seen[p.index], true) {
            return Err("duplicate or inconsistent piece".into());
        }
        Ok(())
    }
    fn assemble(&mut self, p: Piece<'_>, size: usize) -> R<Option<Vec<u8>>> {
        let w = size.div_ceil(p.n);
        let value = if p.index < p.n {
            symbol(p.body, w + 2).map_err(|_| "source piece")?
        } else {
            p.body.to_vec()
        };
        self.rows.push((row(p.n, p.index), value));
        if self.rows.len() < self.n {
            return Ok(None);
        }
        let Ok(solution) = recover(self.n, &self.rows) else {
            return Ok(None);
        };
        let mut out = Vec::new();
        for s in &solution {
            let part = unpack_symbol(s).map_err(|_| "piece reconstruction")?;
            if part.len() != w {
                return Err("piece width".into());
            }
            out.extend(part);
        }
        if out[size..].iter().any(|&x| x != 0) {
            return Err("piece padding".into());
        }
        out.truncate(size);
        self.rows.clear();
        Ok(Some(out))
    }
}

fn cipher(psk: &[u8; 32], context: &[u8]) -> R<Aes256Gcm> {
    let key = expand(psk, b"tsubasa-handshake-v1|", context)?;
    Aes256Gcm::new_from_slice(&*key).map_err(|_| "key".into())
}

fn seal(
    key: &Aes256Gcm,
    public: &[u8; 32],
    sid: Option<u32>,
    parts: &Split,
    i: u8,
    caps: u64,
) -> R<Vec<u8>> {
    let mut plain = now()?.to_be_bytes().to_vec();
    let mut wire = Vec::new();
    if let Some(sid) = sid {
        plain.extend(sid.to_be_bytes());
        plain.extend([1, 1, 2]);
    } else {
        wire.extend([0; 4]);
        plain.extend([1, 2, 2, 2]);
    }
    plain.extend([2, 8]);
    plain.extend(caps.to_le_bytes());
    parts.append(&mut plain, i)?;
    let mut nonce = [0; 12];
    OsRng.fill_bytes(&mut nonce);
    wire.extend(public);
    wire.extend(nonce);
    wire.extend(
        key.encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: public,
            },
        )
        .map_err(|_| "seal piece")?,
    );
    Ok(wire)
}

fn open(key: &Aes256Gcm, wire: &[u8]) -> R<Vec<u8>> {
    if !(124..=600).contains(&wire.len()) {
        return Err("handshake length".into());
    }
    let plain = key
        .decrypt(
            Nonce::from_slice(&wire[32..44]),
            Payload {
                msg: &wire[44..],
                aad: &wire[..32],
            },
        )
        .map_err(|_| "piece authentication")?;
    validate_timestamp(u64::from_be_bytes(plain[..8].try_into()?), now()?)
        .map_err(|_| "stale piece")?;
    Ok(plain)
}

struct Flight {
    ip: IpAddr,
    created: Instant,
    input: Assembly,
    caps: u64,
    response: Option<Response>,
}
struct Response {
    public: [u8; 32],
    sid: u32,
    parts: Split,
    next: u16,
}

#[derive(Default)]
pub struct HybridResponder(HashMap<[u8; 32], Flight>, bool, u64);

impl HybridResponder {
    pub fn with_fec(enabled: bool) -> Self {
        Self(HashMap::new(), enabled, 0)
    }
    /// Advertise Streams only when the caller will service stream packets.
    pub fn with_streams() -> Self {
        Self(HashMap::new(), false, STREAM_FEATURES)
    }
    /// Accept UDP flows on streams. Enable packet mode only if the application
    /// also feeds DATA payloads to Connection::receive_datagram_packet.
    pub fn with_stream_datagrams(packets: bool) -> Self {
        Self(
            HashMap::new(),
            false,
            STREAM_FEATURES | DATAGRAM | if packets { PACKET } else { 0 },
        )
    }

    // The caller retains completed ephemeral keys for the full replay window.
    pub fn receive(
        &mut self,
        addr: IpAddr,
        packet: &[u8],
        psk: &[u8; 32],
        completed: bool,
    ) -> R<(Vec<Vec<u8>>, Option<Session>)> {
        if !(128..=600).contains(&packet.len()) || packet[..4] != [0; 4] {
            return Err("greeting length".into());
        }
        self.0
            .retain(|_, f| f.created.elapsed() < Duration::from_secs(30));
        let client: [u8; 32] = packet[4..36].try_into()?;
        let plain = open(&cipher(psk, &client)?, &packet[4..])?;
        let piece = read_fields(&plain[8..], KEY)?;
        if !self.0.contains_key(&client) && (completed || self.0.len() >= 256) {
            return Err("expired or full handshake cache".into());
        }
        let caps = piece.caps & (COMMON | THIRDS | self.2 | if self.1 { ALONG | 1 } else { 1 });
        let flight = self.0.entry(client).or_insert_with(|| Flight {
            ip: addr,
            created: Instant::now(),
            input: Assembly::new(piece.n),
            caps,
            response: None,
        });
        if flight.ip != addr || flight.caps != caps {
            return Err("piece address changed".into());
        }
        flight.input.accept(&piece)?;
        let mut established = None;
        if flight.response.is_none() {
            let Some(ek) = flight.input.assemble(piece, KEY)? else {
                return Ok((vec![], None));
            };
            let kem =
                EncapsulationKey::new_from_slice(&ek).map_err(|_| "invalid encapsulation key")?;
            let (ct, shared) = kem.encapsulate();
            let secret = StaticSecret::random_from_rng(OsRng);
            let public = PublicKey::from(&secret).to_bytes();
            let dh = secret.diffie_hellman(&PublicKey::from(client));
            if !dh.was_contributory() {
                return Err("invalid public key".into());
            }
            let sid = loop {
                let x = OsRng.next_u32();
                if x != 0 {
                    break x;
                }
            };
            let mut s = session(psk, dh, [client, public].concat(), sid, false, caps)?;
            s.upgrade(&shared, &ek, &ct, false, true)?;
            established = Some(s);
            flight.response = Some(Response {
                public,
                sid,
                parts: Split::new(&ct, flight.input.n)?,
                next: 0,
            });
        }
        let answer = flight.response.as_mut().unwrap();
        let key = cipher(psk, &[client, answer.public].concat())?;
        let count = if established.is_some() {
            flight.input.n
        } else {
            1
        };
        let mut replies = Vec::new();
        for _ in 0..count {
            replies.push(seal(
                &key,
                &answer.public,
                Some(answer.sid),
                &answer.parts,
                answer.next.try_into()?,
                caps,
            )?);
            answer.next += 1;
        }
        Ok((replies, established))
    }
}

pub fn dial_hybrid(sock: &UdpSocket, psk: &[u8; 32], fec: bool) -> R<Session> {
    HybridCache::default().dial(sock, psk, fec)
}

/// Keep one cache per logical client. A change of local IP or server
/// invalidates the evidence that larger handshake pieces can get through.
#[derive(Default)]
pub struct HybridCache {
    thirds: Option<(IpAddr, SocketAddr)>,
    line: Option<((IpAddr, IpAddr), Instant, LineEstimate)>,
}
impl HybridCache {
    pub fn observe(&mut self, sock: &UdpSocket, s: &Session) -> R<()> {
        if s.caps & THIRDS != 0 && s.long_received && s.long_confirmed {
            self.thirds = Some((sock.local_addr()?.ip(), sock.peer_addr()?));
        }
        if s.initiator
            && let Some(hint) = s.peer_line()
            && hint.bandwidth > 0.
            && !hint.minimum_rtt.is_zero()
        {
            let key = (sock.local_addr()?.ip(), sock.peer_addr()?.ip());
            let now = Instant::now();
            if self.line.is_none_or(|(old, at, best)| {
                old != key || now >= at || hint.bandwidth > best.bandwidth
            }) {
                self.line = Some((key, now + Duration::from_secs(86400), hint));
            }
        }
        Ok(())
    }
    pub fn dial(&mut self, sock: &UdpSocket, psk: &[u8; 32], fec: bool) -> R<Session> {
        self.connect(sock, psk, if fec { ALONG } else { 0 })
    }
    pub fn dial_streams(&mut self, sock: &UdpSocket, psk: &[u8; 32]) -> R<Session> {
        let s = self.connect(sock, psk, STREAM_FEATURES)?;
        if !s.streams_available() {
            return Err("peer did not negotiate streams".into());
        }
        Ok(s)
    }
    pub fn dial_datagrams(
        &mut self,
        sock: &UdpSocket,
        psk: &[u8; 32],
        packets: bool,
    ) -> R<Session> {
        let s = self.connect(
            sock,
            psk,
            STREAM_FEATURES | DATAGRAM | if packets { PACKET } else { 0 },
        )?;
        if s.caps & (STREAM | DATAGRAM) != STREAM | DATAGRAM {
            return Err("peer does not support stream datagrams".into());
        }
        Ok(s)
    }
    fn remembered(&self, key: (IpAddr, IpAddr), now: Instant) -> Option<LineEstimate> {
        self.line
            .filter(|&(endpoint, until, _)| key == endpoint && now < until)
            .map(|(_, _, hint)| hint)
    }
    fn connect(&mut self, sock: &UdpSocket, psk: &[u8; 32], extra: u64) -> R<Session> {
        let endpoint = (sock.local_addr()?.ip(), sock.peer_addr()?);
        let end = Instant::now() + Duration::from_secs(5);
        let prior = self.remembered((endpoint.0, endpoint.1.ip()), Instant::now());
        let remember = |mut s: Session| {
            if let Some(hint) = prior {
                s.offer_line(hint, Instant::now());
            }
            s
        };
        if self.thirds == Some(endpoint) {
            // A new ephemeral key and assembly on fallback keep the flights separate.
            if let Ok(s) = flight(
                sock,
                psk,
                extra,
                3,
                Instant::now() + Duration::from_millis(250),
            ) {
                return Ok(remember(s));
            }
            self.thirds = None;
        }
        flight(sock, psk, extra, 8 + OsRng.next_u32() as usize % 3, end).map(remember)
    }
}
fn flight(sock: &UdpSocket, psk: &[u8; 32], extra: u64, n: usize, end: Instant) -> R<Session> {
    let offered = COMMON | THIRDS | 1 | extra;
    sock.peer_addr()?;
    let secret = StaticSecret::random_from_rng(OsRng);
    let client = PublicKey::from(&secret).to_bytes();
    let key = cipher(psk, &client)?;
    let (dk, ek) = MlKem768::generate_keypair();
    let public = ek.to_bytes();
    let parts = Split::new(&public, n)?;
    let mut incoming = Assembly::new(n);
    let mut identity = None;
    let mut wire = [0; 601];
    let mut index = 0;
    let sent = Instant::now();
    while Instant::now() < end && index < 256 {
        let until = end.min(Instant::now() + Duration::from_millis(250));
        let count = if index == 0 { 2 * n + 3 } else { n };
        for _ in 0..count.min(256 - index) {
            sock.send(&seal(&key, &client, None, &parts, index as u8, offered)?)?;
            index += 1;
        }
        while Instant::now() < until {
            sock.set_read_timeout(Some(
                until
                    .saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(1)),
            ))?;
            let Ok(len) = sock.recv(&mut wire) else {
                std::thread::sleep(until.saturating_duration_since(Instant::now()));
                break;
            };
            if !(128..=600).contains(&len) {
                continue;
            }
            let server: [u8; 32] = wire[..32].try_into()?;
            let transcript = [client, server].concat();
            let Ok(plain) = open(&cipher(psk, &transcript)?, &wire[..len]) else {
                continue;
            };
            let sid = u32::from_be_bytes(plain[8..12].try_into()?);
            let Ok(p) = read_fields(&plain[12..], CT) else {
                continue;
            };
            let caps = offered & p.caps;
            if sid == 0
                || identity.is_some_and(|id| id != (server, sid, caps))
                || incoming.accept(&p).is_err()
            {
                continue;
            }
            identity = Some((server, sid, caps));
            let Some(bytes) = incoming.assemble(p, CT)? else {
                continue;
            };
            let trip = sent.elapsed();
            let ct = Ciphertext::try_from(bytes.as_slice()).map_err(|_| "ciphertext length")?;
            let shared = dk.decapsulate(&ct);
            let dh = secret.diffie_hellman(&PublicKey::from(server));
            if !dh.was_contributory() {
                return Err("invalid public key".into());
            }
            let mut s = session(psk, dh, transcript, sid, true, caps)?;
            s.upgrade(&shared, &public, &ct, true, true)?;
            s.routes.seed(trip);
            return Ok(s);
        }
    }
    Err("hybrid handshake timeout".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_evidence_expires_and_stays_on_one_ip_pair() {
        let mut cache = HybridCache::default();
        let (mut c, _) = migration::streams_pair();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect("127.0.0.1:7").unwrap();
        let ip = sock.local_addr().unwrap().ip();
        let other = "127.0.0.2".parse().unwrap();
        for (version, rate) in [(1u8, 8000u16), (2, 4000)] {
            let mut b = [0; 12];
            b[1] = version;
            b[4..6].copy_from_slice(&rate.to_be_bytes());
            b[7] = 4;
            c.observe_line(&crate::Field {
                tag: 0x1b,
                value: &b,
            });
            cache.observe(&sock, &c).unwrap();
        }
        let now = Instant::now();
        assert_eq!(cache.remembered((ip, ip), now).unwrap().bandwidth, 1e6);
        assert_eq!(cache.remembered((ip, other), now), None);
        assert_eq!(cache.remembered((other, ip), now), None);
        assert_eq!(
            cache.remembered((ip, ip), now + Duration::from_secs(86400)),
            None
        );
    }
    #[test]
    fn erased_first_piece_and_reordered_parts() {
        for n in [3, 8, 9, 10] {
            for size in [KEY, CT] {
                let mut input = vec![0; size];
                OsRng.fill_bytes(&mut input);
                let split = Split::new(&input, n).unwrap();
                let mut a = Assembly::new(n);
                for i in (1..=n).rev() {
                    let mut fields = if size == KEY {
                        vec![1, 2, 2, 2]
                    } else {
                        vec![1, 1, 2]
                    };
                    fields.extend([2, 1, 1]);
                    split.append(&mut fields, i as u8).unwrap();
                    let p = read_fields(&fields, size).unwrap();
                    a.accept(&p).unwrap();
                    assert!(a.accept(&p).is_err());
                    let got = a.assemble(p, size).unwrap();
                    assert_eq!(got.as_ref(), (i == 1).then_some(&input));
                }
            }
        }
    }
    #[test]
    fn one_session_and_no_initial_key_retry() {
        let psk = [9; 32];
        let key = PublicKey::from(&StaticSecret::random_from_rng(OsRng)).to_bytes();
        let (_, ek) = MlKem768::generate_keypair();
        let s = Split::new(&ek.to_bytes(), 8).unwrap();
        let c = cipher(&psk, &key).unwrap();
        let mut responder = HybridResponder::default();
        let ip = "127.0.0.1".parse().unwrap();
        for i in 0..9 {
            let packet = seal(&c, &key, None, &s, i, 1).unwrap();
            let (replies, established) = responder.receive(ip, &packet, &psk, i > 7).unwrap();
            assert_eq!(
                replies.len(),
                match i {
                    0..=6 => 0,
                    7 => 8,
                    _ => 1,
                }
            );
            assert_eq!(established.is_some(), i == 7);
            if let Some(session) = established {
                assert!(
                    session.upgraded && session.chain.is_none() && session.retry_keys.is_none()
                );
            }
            assert!(responder.receive(ip, &packet, &psk, true).is_err());
        }
    }
}
