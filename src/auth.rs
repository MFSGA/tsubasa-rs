//! Offline authenticated ordinary packet envelope (Wire v2 section 4).
//! No session handshake, network I/O, or traffic classification.
use std::borrow::Cow;
#[cfg(all(
    feature = "fast-aead",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[path = "auth/accelerated.rs"]
mod packet;
#[cfg(not(all(
    feature = "fast-aead",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
#[path = "auth/portable.rs"]
mod packet;

pub(crate) const PATHS: usize = 16;
const MAX_NUMBER: u64 = (1u64 << 56) - 1;
const BLOCKS: usize = 128;
const WINDOW: u64 = (BLOCKS as u64 - 1) * 64;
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
    cipher: packet::Key,
    session: u32,
    next: [Option<u64>; PATHS],
}
pub struct Receiver {
    pub(crate) short: bool,
    second: bool,
    cipher: packet::Key,
    session: u32,
    windows: [Window; PATHS],
}

// Only a socket owner can surrender a receive slot. The embedding API
// accepts shared bytes and never modifies the caller's packet.
pub(crate) enum Input<'a> {
    Shared(&'a [u8]),
    Socket(&'a mut [u8]),
}
impl AsRef<[u8]> for Input<'_> {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Shared(wire) => wire,
            Self::Socket(wire) => wire,
        }
    }
}

#[derive(Default)]
struct Window {
    highest: Option<u64>,
    seen: Option<Box<[u64; BLOCKS]>>,
}
impl Window {
    // RFC 6479, with the same 8,128-counter span as Go. The spare block
    // prevents a live bit from sharing a slot with the next block to clear.
    // Call only after the packet has passed authentication.
    fn accept(&mut self, number: u64) -> Result<(), Error> {
        let high = self.highest.unwrap_or(0);
        if high.saturating_sub(number) >= WINDOW {
            return Err(Error::Replay);
        }
        let words = self.seen.get_or_insert_with(|| Box::new([0; BLOCKS]));
        let block = number / 64;
        let previous = high / 64;
        if block > previous {
            if block - previous >= BLOCKS as u64 {
                words.fill(0);
            } else {
                for i in previous + 1..=block {
                    words[i as usize % BLOCKS] = 0;
                }
            }
        }
        let word = &mut words[block as usize % BLOCKS];
        let bit = 1u64 << (number % 64);
        if *word & bit != 0 {
            return Err(Error::Replay);
        }
        *word |= bit;
        self.highest = Some(high.max(number));
        Ok(())
    }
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
            cipher: packet::Key::new(key)?,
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
        self.seal_into(path, plain, Vec::new())
    }

    pub(crate) fn header_len(&self) -> usize {
        if self.short { 8 } else { 12 }
    }

    // Leave room for the outer header and authentication tag. The caller
    // can append a Streams frame directly, including any late reports.
    pub(crate) fn start_packet(&self, mut out: Vec<u8>, size: usize) -> Result<Vec<u8>, Error> {
        let header = self.header_len();
        if size == 0 || size > 65507 - header - 16 {
            return Err(Error::Bounds);
        }
        out.clear();
        out.reserve_exact((header + size + 16).next_multiple_of(64));
        out.resize(header, 0);
        Ok(out)
    }

    pub(crate) fn seal_into(
        &mut self,
        path: usize,
        plain: &[u8],
        out: Vec<u8>,
    ) -> Result<(Vec<u8>, u64), Error> {
        let mut packet = self.start_packet(out, plain.len())?;
        packet.extend_from_slice(plain);
        self.seal_prepared(path, packet)
    }

    // Check the actual body after any declarations were appended. Only
    // allocate a number here, in final transmission order, after any probes.
    pub(crate) fn seal_prepared(
        &mut self,
        path: usize,
        mut out: Vec<u8>,
    ) -> Result<(Vec<u8>, u64), Error> {
        let prefix = self.header_len();
        if path >= PATHS || out.len() <= prefix || out.len() > 65507 - 16 {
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
        let (dest, plain) = out.split_at_mut(prefix);
        dest.copy_from_slice(header);
        let tag = self.cipher.seal(nonce(c), header, plain)?;
        out.extend_from_slice(tag.as_ref());
        self.next[path] = if number < MAX_NUMBER {
            Some(number + 1)
        } else {
            None
        };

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
            cipher: packet::Key::new(key)?,
            session,
            windows: Default::default(),
        })
    }
    pub fn open(&mut self, datagram: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(self.open_counted(Input::Shared(datagram))?.0.into_owned())
    }
    pub(crate) fn open_counted<'a>(
        &mut self,
        input: Input<'a>,
    ) -> Result<(Cow<'a, [u8]>, u64), Error> {
        let datagram = input.as_ref();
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
        let plain = match input {
            Input::Shared(wire) => {
                let mut plain = wire[size..].to_vec();
                let len = self.cipher.open(nonce(counter), header, &mut plain)?;
                plain.truncate(len);
                Cow::Owned(plain)
            }
            Input::Socket(wire) => {
                let (header, body) = wire.split_at_mut(size);
                let len = self.cipher.open(nonce(counter), header, body)?;
                Cow::Borrowed(&body[..len])
            }
        };
        self.windows[path].accept(counter & MAX_NUMBER)?;
        Ok((plain, counter))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prepared_packet_checks_the_final_size_and_numbers_only_at_seal() {
        for short in [false, true] {
            let mut tx = Sender::new(31, &[4; 32]).unwrap();
            let mut rx = Receiver::new(31, &[4; 32]).unwrap();
            tx.short = short;
            rx.short = short;
            let limit = 65507 - tx.header_len() - 16;
            assert_eq!(tx.start_packet(Vec::new(), 0), Err(Error::Bounds));
            assert_eq!(tx.start_packet(Vec::new(), limit + 1), Err(Error::Bounds));
            let empty = tx.start_packet(Vec::new(), 1).unwrap();
            assert_eq!(tx.seal_prepared(0, empty), Err(Error::Bounds));

            let mut oversized = tx.start_packet(Vec::new(), limit).unwrap();
            oversized.resize(65507 - 16 + 1, 0);
            assert_eq!(tx.seal_prepared(0, oversized), Err(Error::Bounds));
            let mut packet = tx.start_packet(vec![0xaa; 2048], 128).unwrap();
            let slot = packet.as_ptr();
            packet.extend_from_slice(&[15; 128]);
            // A delivery probe may be emitted before the current batch.
            let (probe, first) = tx.seal_counted(0, &[5; 32]).unwrap();
            let (wire, second) = tx.seal_prepared(0, packet).unwrap();
            assert_eq!((first, second), (0, 1));
            assert_eq!(wire.as_ptr(), slot);
            assert_eq!(rx.open(&probe).unwrap(), [5; 32]);
            assert_eq!(rx.open(&wire).unwrap(), [15; 128]);

            let mut full = tx.start_packet(Vec::new(), limit).unwrap();
            full.resize(65507 - 16, 1);
            let (wire, _) = tx.seal_prepared(1, full).unwrap();
            assert_eq!(wire.len(), 65507);
            assert_eq!(rx.open(&wire).unwrap(), vec![1; limit]);
        }
    }

    #[test]
    fn recycled_output_matches_fresh_packets_across_sizes_and_paths() {
        let mut tx = Sender::new(9, &[3; 32]).unwrap();
        let mut reference = Sender::new(9, &[3; 32]).unwrap();
        let mut rx = Receiver::new(9, &[3; 32]).unwrap();
        let mut scratch = vec![0xa5; 2048];
        let ptr = scratch.as_ptr();
        for (i, size) in [1420, 1, 100, 64, 1400, 511].into_iter().enumerate() {
            let path = i % 2;
            tx.short = i >= 3;
            reference.short = tx.short;
            rx.short = tx.short;
            let payload = vec![i as u8; size];
            let (packet, counter) = tx.seal_into(path, &payload, scratch).unwrap();
            assert_eq!(packet.as_ptr(), ptr);
            assert_eq!(packet, reference.seal_on(path, &payload).unwrap());
            let (clear, received) = rx.open_counted(Input::Shared(&packet)).unwrap();
            assert_eq!(received, counter);
            assert_eq!(clear.as_ref(), payload);
            scratch = packet;
        }
    }

    #[test]
    fn socket_input_borrows_plaintext_and_shares_replay_state() {
        let mut tx = Sender::new(3, &[17; 32]).unwrap();
        let mut rx = Receiver::new(3, &[17; 32]).unwrap();
        for short in [false, true] {
            tx.short = short;
            rx.short = short;
            let wire = tx.seal_on(4, b"one").unwrap();
            let mut slot = wire.clone();
            let end = slot.len() - 1;
            slot[end] ^= 1;
            assert_eq!(
                rx.open_counted(Input::Socket(&mut slot)),
                Err(Error::Authentication)
            );
            slot.copy_from_slice(&wire);
            let (plain, counter) = rx.open_counted(Input::Socket(&mut slot)).unwrap();
            assert!(matches!(&plain, Cow::Borrowed(_)));
            assert_eq!(plain.as_ref(), b"one");
            assert_eq!(counter >> 56, 4);
            assert_eq!(rx.open(&wire), Err(Error::Replay));
            let mut second = tx.seal_on(4, b"two").unwrap();
            assert_eq!(rx.open(&second).unwrap(), b"two");
            assert_eq!(
                rx.open_counted(Input::Socket(&mut second)),
                Err(Error::Replay)
            );
        }
    }

    #[test]
    fn packet_backends_preserve_the_original_wire_bytes() {
        use aes_gcm::{
            Aes256Gcm, KeyInit, Nonce,
            aead::{Aead, Payload},
        };
        for short in [false, true] {
            let key = [9 + u8::from(short); 32];
            let reference = Aes256Gcm::new_from_slice(&key).unwrap();
            let mut tx = Sender::second(13, &key).unwrap();
            let mut rx = Receiver::second(13, &key).unwrap();
            tx.short = short;
            rx.short = short;
            let prefix = if short { 8 } else { 12 };
            for (i, size) in [1, 15, 16, 17, 1200, 65507 - prefix - 16]
                .into_iter()
                .enumerate()
            {
                let data = vec![i as u8; size];
                let (wire, count) = tx.seal_counted(i % 3, &data).unwrap();
                let (header, sealed) = wire.split_at(prefix);
                let expected = reference
                    .encrypt(
                        Nonce::from_slice(&nonce(count)),
                        Payload {
                            msg: &data,
                            aad: header,
                        },
                    )
                    .unwrap();
                assert_eq!(sealed, expected);
                let mut tampered = wire.clone();
                *tampered.last_mut().unwrap() ^= 1;
                assert_eq!(rx.open(&tampered), Err(Error::Authentication));
                assert_eq!(rx.open(&wire).unwrap(), data);
                assert_eq!(rx.open(&wire), Err(Error::Replay));
            }
        }
    }

    #[test]
    fn replay_bitmap_tracks_the_set_across_wraps_and_jumps() {
        use std::collections::BTreeSet;
        let mut window = Window::default();
        let mut seen = BTreeSet::new();
        let mut high = 0u64;
        let mut compare = |number: u64| {
            let accept = high.saturating_sub(number) < 8128 && seen.insert(number);
            high = high.max(number);
            while seen.first().is_some_and(|&n| high - n >= 8128) {
                seen.pop_first();
            }
            let expected = if accept { Ok(()) } else { Err(Error::Replay) };
            assert_eq!(
                window.accept(number),
                expected,
                "high={high}, number={number}"
            );
            assert_eq!(window.highest, Some(high));
        };
        for n in [0, 63, 64, 8128, 1, 0, 8191, 8192, 65, 64, 8192] {
            compare(n);
        }
        for n in 8193..44000 {
            compare(n);
            compare(n - (n * 5137 % 8300));
        }
        for n in [
            1 << 32,
            (1 << 32) - 8127,
            MAX_NUMBER,
            MAX_NUMBER - 8128,
            MAX_NUMBER - 8127,
            MAX_NUMBER - 8127,
            MAX_NUMBER,
        ] {
            compare(n);
        }
    }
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
        assert_eq!(
            rx.open_counted(Input::Shared(&b)).unwrap().1,
            0x8900_0000_0100_0000
        );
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
        assert!(rx.windows[0].seen.is_none());
        assert_eq!(rx.windows[0].highest, None);
        assert_eq!(rx.open(&p).unwrap(), b"data");
    }
}
