//! Offline authenticated ordinary packet envelope (Wire v2 section 4).
//! No session handshake, network I/O, or traffic classification.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use std::collections::BTreeSet;
pub(crate) const PATHS: usize = 16;
const MAX_NUMBER: u64 = (1u64 << 56) - 1;
const WINDOW: u64 = 8128;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidSession,
    Bounds,
    Authentication,
    Replay,
    Exhausted,
}
/// A one-direction, multipath sender. Construct only with a
/// fresh direction key; never reuse a key/counter pair across instances.
pub struct Sender {
    second: bool,
    cipher: Aes256Gcm,
    session: u32,
    next: [Option<u64>; PATHS],
}
pub struct Receiver {
    second: bool,
    cipher: Aes256Gcm,
    session: u32,
    windows: [Window; PATHS],
}
#[derive(Default)]
struct Window {
    highest: Option<u64>,
    seen: BTreeSet<u64>,
}
fn nonce(counter: u64) -> [u8; 12] {
    let mut n = [0; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}
impl Sender {
    pub(crate) fn second(session: u32, key: &[u8; 32]) -> Result<Self, Error> {
        let mut state = Self::new(session, key)?;
        state.second = true;
        Ok(state)
    }
    pub fn new(session: u32, key: &[u8; 32]) -> Result<Self, Error> {
        if session == 0 {
            return Err(Error::InvalidSession);
        }
        Ok(Self {
            second: false,
            cipher: Aes256Gcm::new_from_slice(key).map_err(|_| Error::Authentication)?,
            session,
            next: [Some(0); PATHS],
        })
    }
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, Error> {
        self.seal_on(0, plain)
    }
    pub(crate) fn seal_on(&mut self, path: usize, plain: &[u8]) -> Result<Vec<u8>, Error> {
        if path >= PATHS || plain.is_empty() || plain.len() > 65507 - 28 {
            return Err(Error::Bounds);
        }
        let number = self.next[path].ok_or(Error::Exhausted)?;
        let c = number | ((path as u64) << 56) | (u64::from(self.second) << 63);
        let mut header = [0; 12];
        header[..4].copy_from_slice(&self.session.to_be_bytes());
        header[4..].copy_from_slice(&c.to_be_bytes());
        let result = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce(c)),
                Payload {
                    msg: plain,
                    aad: &header,
                },
            )
            .map_err(|_| Error::Authentication)?;
        self.next[path] = if number < MAX_NUMBER {
            Some(number + 1)
        } else {
            None
        };
        let mut out = header.to_vec();
        out.extend_from_slice(&result);
        Ok(out)
    }
}
impl Receiver {
    pub(crate) fn second(session: u32, key: &[u8; 32]) -> Result<Self, Error> {
        let mut state = Self::new(session, key)?;
        state.second = true;
        Ok(state)
    }
    pub fn new(session: u32, key: &[u8; 32]) -> Result<Self, Error> {
        if session == 0 {
            return Err(Error::InvalidSession);
        }
        Ok(Self {
            second: false,
            cipher: Aes256Gcm::new_from_slice(key).map_err(|_| Error::Authentication)?,
            session,
            windows: Default::default(),
        })
    }
    pub fn open(&mut self, datagram: &[u8]) -> Result<Vec<u8>, Error> {
        if !(29..=65507).contains(&datagram.len()) {
            return Err(Error::Bounds);
        }
        let header: &[u8; 12] = datagram[..12].try_into().map_err(|_| Error::Bounds)?;
        let sid = u32::from_be_bytes(header[..4].try_into().map_err(|_| Error::Bounds)?);
        if sid != self.session {
            return Err(Error::InvalidSession);
        }
        let counter = u64::from_be_bytes(header[4..].try_into().map_err(|_| Error::Bounds)?);
        let path = (datagram[4] & 127) as usize;
        if path >= PATHS || counter >> 63 != u64::from(self.second) {
            return Err(Error::Bounds);
        }
        let plain = self
            .cipher
            .decrypt(
                Nonce::from_slice(&nonce(counter)),
                Payload {
                    msg: &datagram[12..],
                    aad: header,
                },
            )
            .map_err(|_| Error::Authentication)?;
        let window = &mut self.windows[path];
        let number = counter & MAX_NUMBER;
        if window
            .highest
            .is_some_and(|h| h.saturating_sub(number) >= WINDOW)
            || !window.seen.insert(number)
        {
            return Err(Error::Replay);
        }
        let high = window.highest.unwrap_or(0).max(number);
        window.highest = Some(high);
        while window.seen.first().is_some_and(|&v| high - v >= WINDOW) {
            window.seen.pop_first();
        }
        Ok(plain)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn auth_and_replay() {
        let mut tx = Sender::new(7, &[11; 32]).unwrap();
        let mut rx = Receiver::new(7, &[11; 32]).unwrap();
        let a = tx.seal(b"one").unwrap();
        let b = tx.seal(b"two").unwrap();
        assert_eq!(&a[..12], &[0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(rx.open(&b).unwrap(), b"two");
        assert_eq!(rx.open(&a).unwrap(), b"one");
        assert_eq!(rx.open(&a), Err(Error::Replay));
    }
    #[test]
    fn paths_have_independent_counters_and_windows() {
        let mut tx = Sender::second(7, &[11; 32]).unwrap();
        let mut rx = Receiver::second(7, &[11; 32]).unwrap();
        let first = tx.seal_on(15, b"data").unwrap();
        assert_eq!(first[4], 0x8f);
        tx.next[0] = Some(MAX_NUMBER);
        let last = tx.seal(b"base").unwrap();
        assert_eq!(tx.seal(b"base"), Err(Error::Exhausted));
        assert_eq!(tx.seal_on(16, b"base"), Err(Error::Bounds));
        assert_eq!(rx.open(&last).unwrap(), b"base");
        assert_eq!(rx.open(&first).unwrap(), b"data");
        assert_eq!(rx.open(&first), Err(Error::Replay));
        assert_eq!(rx.open(&tx.seal_on(15, b"next").unwrap()).unwrap(), b"next");
    }
    #[test]
    fn wrong_auth_does_not_advance() {
        let mut tx = Sender::new(7, &[11; 32]).unwrap();
        let mut rx = Receiver::new(7, &[11; 32]).unwrap();
        let p = tx.seal(b"data").unwrap();
        let mut tampered = p.clone();
        tampered[12] ^= 1;
        assert_eq!(rx.open(&tampered), Err(Error::Authentication));
        assert_eq!(rx.open(&p).unwrap(), b"data");
    }
}
