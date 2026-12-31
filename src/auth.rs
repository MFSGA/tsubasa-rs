//! Offline authenticated ordinary packet envelope (Wire v2 section 4).
//! No session handshake, network I/O, or traffic classification.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use std::collections::BTreeSet;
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
/// A one-direction, one-path sender. Construct only with a
/// fresh direction key; never reuse a key/counter pair across instances.
pub struct Sender {
    second: bool,
    cipher: Aes256Gcm,
    session: u32,
    next: Option<u64>,
}
pub struct Receiver {
    second: bool,
    cipher: Aes256Gcm,
    session: u32,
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
            next: Some(0),
        })
    }
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, Error> {
        if plain.is_empty() || plain.len() > 65507 - 28 {
            return Err(Error::Bounds);
        }
        let number = self.next.ok_or(Error::Exhausted)?;
        let c = number | (u64::from(self.second) << 63);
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
        self.next = if number < MAX_NUMBER {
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
            highest: None,
            seen: BTreeSet::new(),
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
        if counter >> 56 != (u64::from(self.second) << 7) {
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
        if self
            .highest
            .is_some_and(|h| h.saturating_sub(counter) >= WINDOW)
            || self.seen.contains(&counter)
        {
            return Err(Error::Replay);
        }
        self.highest = Some(self.highest.map_or(counter, |h| h.max(counter)));
        self.seen.insert(counter);
        let minimum = self.highest.unwrap_or(0).saturating_sub(WINDOW - 1);
        self.seen = self.seen.split_off(&minimum);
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
