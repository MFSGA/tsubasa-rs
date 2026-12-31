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
    pub(crate) short: bool,
    second: bool,
    cipher: Aes256Gcm,
    session: u32,
    next: [Option<u64>; PATHS],
}
pub struct Receiver {
    pub(crate) short: bool,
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
            short: false,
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
        Ok(self.seal_counted(path, plain)?.0)
    }
    pub(crate) fn seal_counted(
        &mut self,
        path: usize,
        plain: &[u8],
    ) -> Result<(Vec<u8>, u64), Error> {
        if path >= PATHS
            || plain.is_empty()
            || plain.len() > 65507 - if self.short { 24 } else { 28 }
        {
            return Err(Error::Bounds);
        }
        let number = self.next[path].ok_or(Error::Exhausted)?;
        let c = number | ((path as u64) << 56) | (u64::from(self.second) << 63);
        let mut header = [0; 12];
        header[..4].copy_from_slice(&self.session.to_be_bytes());
        header[4..].copy_from_slice(&c.to_be_bytes());
        let header = if self.short {
            header.copy_within(9..12, 5);
            &header[..8]
        } else {
            &header[..]
        };
        let result = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce(c)),
                Payload {
                    msg: plain,
                    aad: header,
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
        Ok((out, c))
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
            short: false,
            second: false,
            cipher: Aes256Gcm::new_from_slice(key).map_err(|_| Error::Authentication)?,
            session,
            windows: Default::default(),
        })
    }
    pub fn open(&mut self, datagram: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(self.open_counted(datagram)?.0)
    }
    pub(crate) fn open_counted(&mut self, datagram: &[u8]) -> Result<(Vec<u8>, u64), Error> {
        let size = if self.short { 8 } else { 12 };
        if !(size + 17..=65507).contains(&datagram.len()) {
            return Err(Error::Bounds);
        }
        let header = &datagram[..size];
        let sid = u32::from_be_bytes(header[..4].try_into().map_err(|_| Error::Bounds)?);
        if sid != self.session {
            return Err(Error::InvalidSession);
        }
        let path = (datagram[4] & 127) as usize;
        if path >= PATHS || header[4] >> 7 != u8::from(self.second) {
            return Err(Error::Bounds);
        }
        let counter = if self.short {
            let expected = self.windows[path].highest.map_or(0, |n| n + 1);
            let low = u32::from_be_bytes([0, header[5], header[6], header[7]]);
            let n = crate::nearest(expected, low, 24);
            if n > MAX_NUMBER {
                return Err(Error::Bounds);
            }
            u64::from(header[4]) << 56 | n
        } else {
            u64::from_be_bytes(header[4..].try_into().map_err(|_| Error::Bounds)?)
        };
        let plain = self
            .cipher
            .decrypt(
                Nonce::from_slice(&nonce(counter)),
                Payload {
                    msg: &datagram[size..],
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
        Ok((plain, counter))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_wrap_reorder_and_replay() {
        let mut tx = Sender::second(5, &[3; 32]).unwrap();
        let mut rx = Receiver::second(5, &[3; 32]).unwrap();
        tx.short = true;
        rx.short = true;
        tx.next[9] = Some(0xff_ffff);
        rx.windows[9].highest = Some(0xff_fffe);
        let a = tx.seal_on(9, b"a").unwrap();
        let b = tx.seal_on(9, b"b").unwrap();
        assert_eq!(b.len(), 25);
        assert_eq!(&b[..8], &[0, 0, 0, 5, 137, 0, 0, 0]);
        let mut bad = b.clone();
        bad[7] ^= 1;
        assert_eq!(rx.open(&bad), Err(Error::Authentication));
        assert_eq!(rx.open_counted(&b).unwrap().1, 0x8900_0000_0100_0000);
        assert_eq!(rx.open(&a).unwrap(), b"a");
        assert_eq!(rx.open(&a), Err(Error::Replay));
    }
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
