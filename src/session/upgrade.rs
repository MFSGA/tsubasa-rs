//! Wire v2 section 6. Only KEM symbols are admissible until the phase changes.
use super::*;
use crate::fec::{coefficients, recover, repair, symbol, unpack_symbol};
use ml_kem::{
    MlKem768,
    kem::{Decapsulate, Encapsulate, Kem, KeyExport, TryKeyInit},
    ml_kem_768::{Ciphertext, EncapsulationKey},
};
use sha2::Digest;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Symbols(Vec<(Vec<u8>, Vec<u8>)>);
impl Symbols {
    fn add(&mut self, plain: &[u8], client: bool) -> R<Option<Vec<u8>>> {
        let (kind, k, size) = if client { (3, 13, 1088) } else { (1, 14, 1184) };
        if plain.len() < 9 || plain[0] != 14 || plain[2] != k as u8 {
            return Err("expected KEM frame".into());
        }
        let index = plain[3] as usize;
        let bytes = plain.get(9..9 + plain[8] as usize).ok_or("short symbol")?;
        let (row, data) = if plain[1] == kind && index < k && bytes.len() == 89 {
            let mut row = vec![0; k];
            row[index] = 1;
            (row, symbol(bytes, 91).map_err(|_| "symbol")?)
        } else if plain[1] == kind + 1 && bytes.len() == 91 {
            (
                coefficients(k, u32::from_be_bytes(plain[4..8].try_into()?))
                    .map_err(|_| "coefficients")?,
                bytes.to_vec(),
            )
        } else {
            return Err("KEM symbol".into());
        };
        if self.0.len() >= k * 3 || self.0.iter().any(|(r, _)| *r == row) {
            return Ok(None);
        }
        self.0.push((row, data));
        if self.0.len() < k {
            return Ok(None);
        }
        let Ok(values) = recover(k, &self.0) else {
            return Ok(None);
        };
        let mut result = Vec::new();
        for value in values {
            let piece = unpack_symbol(&value).map_err(|_| "KEM reconstruction")?;
            if piece.len() != 89 {
                return Err("symbol length".into());
            }
            result.extend_from_slice(piece);
        }
        result.truncate(size);
        Ok(Some(result))
    }
}
fn frame(kind: u8, k: u8, index: u8, seed: u32, bytes: &[u8]) -> Vec<u8> {
    let mut f = vec![14, kind, k, index];
    f.extend(seed.to_be_bytes());
    f.push(bytes.len() as u8);
    f.extend(bytes);
    f.resize(100 + OsRng.next_u32() as usize % 153, 0);
    f
}
fn pieces(kind: u8, data: &[u8]) -> R<Vec<Vec<u8>>> {
    let k = data.len().div_ceil(89);
    let mut frames = Vec::new();
    let mut symbols = Vec::new();
    for (i, part) in data.chunks(89).enumerate() {
        let mut padded = [0; 89];
        padded[..part.len()].copy_from_slice(part);
        frames.push(frame(kind, k as u8, i as u8, 0, &padded));
        symbols.push(symbol(&padded, 91).map_err(|_| "KEM source")?);
    }
    for _ in 0..k + OsRng.next_u32() as usize % 5 {
        let seed = OsRng.next_u32();
        frames.push(frame(
            kind + 1,
            k as u8,
            0,
            seed,
            &repair(&symbols, seed).map_err(|_| "KEM repair")?,
        ));
    }
    Ok(frames)
}

pub(super) struct Retry {
    tx: Sender,
    rx: Receiver,
    expires: Instant,
    answers: [bool; 256],
    ciphertext: Vec<u8>,
}
impl Retry {
    pub(super) fn expired(&self) -> bool {
        Instant::now() >= self.expires
    }
    pub(super) fn answer(&mut self, wire: &[u8]) -> R<Vec<Vec<u8>>> {
        if self.expired() {
            return Err("expired KEM flight".into());
        }
        let f = self.rx.open(wire).map_err(|_| "initial key")?;
        if f.len() < 9 || f[..2] != [14, 5] || f[8] != 0 || f[2] >= 13 {
            return Err("unexpected phase-zero frame".into());
        }
        if std::mem::replace(&mut self.answers[f[3] as usize], true) {
            return Ok(vec![]);
        }
        pieces(3, &self.ciphertext)?
            .into_iter()
            .skip(13)
            .take(15 - f[2] as usize)
            .map(|part| self.tx.seal(&part).map_err(|_| "seal KEM retry".into()))
            .collect()
    }
}

impl Session {
    pub(super) fn upgrade(
        &mut self,
        shared: &[u8],
        public: &[u8],
        ct: &[u8],
        client: bool,
        hybrid: bool,
    ) -> R<()> {
        let chain = self.chain.take().ok_or("phase already changed")?;
        let (prk, _) = Hkdf::<Sha256>::extract(Some(&*chain), shared);
        let mut transcript = Sha256::new();
        if hybrid {
            transcript.update(b"tsubasa-hybrid-v1|");
        }
        let hash = transcript.chain_update(public).chain_update(ct).finalize();
        let c = expand(&prk, b"tsubasa key c2s pq v1|", &hash)?;
        let s = expand(&prk, b"tsubasa key s2c pq v1|", &hash)?;
        let (tx, rx) = if client { (c, s) } else { (s, c) };
        let mut tx = Sender::second(self.id, &tx).map_err(|_| "phase sender")?;
        let mut rx = Receiver::second(self.id, &rx).map_err(|_| "phase receiver")?;
        tx.short = self.tx.short;
        rx.short = self.rx.short;
        let initial_tx = std::mem::replace(&mut self.tx, tx);
        let initial_rx = std::mem::replace(&mut self.rx, rx);
        if !client && !hybrid {
            self.retry_keys = Some(Box::new(Retry {
                tx: initial_tx,
                rx: initial_rx,
                expires: Instant::now() + Duration::from_secs(5),
                answers: [false; 256],
                ciphertext: ct.to_vec(),
            }));
        }
        self.symbols = Symbols::default();
        self.upgraded = true;
        Ok(())
    }
    pub(super) fn respond_kem(&mut self, plain: &[u8]) -> R<()> {
        let Some(public) = self.symbols.add(plain, false)? else {
            return Ok(());
        };
        let ek = EncapsulationKey::new_from_slice(&public).map_err(|_| "invalid ML-KEM key")?;
        let (ct, shared) = ek.encapsulate();
        for part in pieces(3, &ct)? {
            self.replies
                .push(self.tx.seal(&part).map_err(|_| "KEM reply")?);
        }
        self.upgrade(&shared, &public, &ct, false, false)
    }
    pub(super) fn exchange_kem(&mut self, sock: &UdpSocket) -> R<()> {
        let (dk, ek) = MlKem768::generate_keypair();
        let public = ek.to_bytes();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut buf = [0; 512];
        let mut attempt = 0;
        while Instant::now() < deadline && attempt < 32 {
            if self.symbols.0.is_empty() {
                for part in pieces(1, &public)? {
                    sock.send(&self.tx.seal(&part).map_err(|_| "KEM greeting")?)?;
                }
            }
            if attempt > 0 {
                let request = frame(5, self.symbols.0.len() as u8, attempt, 0, &[]);
                sock.send(&self.tx.seal(&request).map_err(|_| "KEM request")?)?;
            }
            attempt += 1;
            let until = deadline.min(Instant::now() + Duration::from_millis(250));
            while Instant::now() < until {
                sock.set_read_timeout(Some(
                    until
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(1)),
                ))?;
                let Ok(n) = sock.recv(&mut buf) else { break };
                let Ok(plain) = self.rx.open(&buf[..n]) else {
                    continue;
                };
                if let Some(bytes) = self.symbols.add(&plain, true)? {
                    let ct =
                        Ciphertext::try_from(bytes.as_slice()).map_err(|_| "ciphertext length")?;
                    let shared = dk.decapsulate(&ct);
                    return self.upgrade(&shared, &public, &ct, true, false);
                }
            }
        }
        Err("KEM timeout".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn phase_boundary_and_replay() {
        let mut old = Sender::new(1, &[1; 32]).unwrap();
        let mut new = Sender::second(1, &[2; 32]).unwrap();
        let mut rx = Receiver::second(1, &[2; 32]).unwrap();
        let packet = new.seal(b"test").unwrap();
        assert_eq!(&packet[4..12], &(1u64 << 63).to_be_bytes());
        assert!(rx.open(&old.seal(b"old").unwrap()).is_err());
        assert_eq!(rx.open(&packet).unwrap(), b"test");
        assert!(rx.open(&packet).is_err());
    }
    #[test]
    fn rebuild_missing_key_piece() {
        let blob = vec![17; 1184];
        let mut symbols = Symbols::default();
        for part in pieces(1, &blob).unwrap().into_iter().skip(1) {
            if let Some(result) = symbols.add(&part, false).unwrap() {
                assert_eq!(result, blob);
                return;
            }
        }
        panic!("missing key piece not repaired")
    }
}
