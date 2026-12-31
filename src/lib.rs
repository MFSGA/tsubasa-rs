#![forbid(unsafe_code)]
//! Wire v2 UDP sessions, relay adapters and multiplexed byte streams.
use std::fmt;

/// Maximum plaintext for the ordinary full-header IPv4 UDP envelope.
pub const MAX_PLAINTEXT: usize = 65_507 - 28;
const MAX_FIELDS: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Truncated,
    Length,
    InvalidFragment,
    InvalidPadding,
    InvalidType,
    ResourceLimit,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field<'a> {
    pub tag: u8,
    pub value: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<'a> {
    Empty,
    Data {
        seq: u32,
        payload: &'a [u8],
    },
    Fragment {
        message: u16,
        seq: u32,
        offset: u16,
        total: u16,
        payload: &'a [u8],
    },
    Other {
        kind: u8,
        body: &'a [u8],
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet<'a> {
    pub frame: Frame<'a>,
    pub report_requested: bool,
    pub fields: Vec<Field<'a>>,
}

struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < n {
            return Err(Error::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn zero_padding(&self) -> Result<(), Error> {
        if self.0.iter().any(|&b| b != 0) {
            Err(Error::InvalidPadding)
        } else {
            Ok(())
        }
    }
}
fn validate_fragment(offset: u16, total: u16, len: usize) -> Result<(), Error> {
    if len > usize::from(total) || usize::from(offset) + len > usize::from(total) {
        return Err(Error::InvalidFragment);
    }
    Ok(())
}

pub fn decode(bytes: &[u8]) -> Result<Packet<'_>, Error> {
    if bytes.len() > MAX_PLAINTEXT {
        return Err(Error::Length);
    }
    let (&header, body) = bytes.split_first().ok_or(Error::Truncated)?;
    let (frame_bytes, field_bytes) = if header & 0x80 != 0 {
        if body.len() < 2 {
            return Err(Error::Truncated);
        }
        let end = body.len() - 2;
        let n = usize::from(u16::from_be_bytes([body[end], body[end + 1]]));
        let start = end.checked_sub(n).ok_or(Error::Length)?;
        (&body[..start], &body[start..end])
    } else {
        (body, &[][..])
    };
    let mut fields = Vec::new();
    let mut fc = Cursor(field_bytes);
    while !fc.0.is_empty() {
        if fields.len() == MAX_FIELDS {
            return Err(Error::ResourceLimit);
        }
        let tag = fc.u8()?;
        let n = usize::from(fc.u8()?);
        let value = fc.take(n)?;
        fields.push(Field { tag, value });
    }
    let mut c = Cursor(frame_bytes);
    let frame = match header & 0x3f {
        0 => {
            c.zero_padding()?;
            Frame::Empty
        }
        1 => {
            let n = usize::from(c.u16()?);
            let seq = c.u32()?;
            let payload = c.take(n)?;
            c.zero_padding()?;
            Frame::Data { seq, payload }
        }
        2 => {
            let message = c.u16()?;
            let seq = c.u32()?;
            let offset = c.u16()?;
            let total = c.u16()?;
            let n = usize::from(c.u16()?);
            validate_fragment(offset, total, n)?;
            let payload = c.take(n)?;
            c.zero_padding()?;
            Frame::Fragment {
                message,
                seq,
                offset,
                total,
                payload,
            }
        }
        kind => Frame::Other {
            kind,
            body: frame_bytes,
        },
    };
    Ok(Packet {
        frame,
        report_requested: header & 0x40 != 0,
        fields,
    })
}
fn push_u16(v: &mut Vec<u8>, n: u16) {
    v.extend(n.to_be_bytes());
}
fn len16(n: usize) -> Result<u16, Error> {
    u16::try_from(n).map_err(|_| Error::Length)
}
/// Encode the explicitly supported frame forms. Unknown frames remain opaque.
pub fn encode(packet: &Packet<'_>) -> Result<Vec<u8>, Error> {
    if packet.fields.len() > MAX_FIELDS {
        return Err(Error::ResourceLimit);
    }
    let body_len = match &packet.frame {
        Frame::Empty => 1,
        Frame::Data { payload, .. } => 7usize.checked_add(payload.len()).ok_or(Error::Length)?,
        Frame::Fragment { payload, .. } => {
            13usize.checked_add(payload.len()).ok_or(Error::Length)?
        }
        Frame::Other { body, .. } => 1usize.checked_add(body.len()).ok_or(Error::Length)?,
    };
    let field_len = packet.fields.iter().try_fold(0usize, |n, f| {
        u8::try_from(f.value.len()).map_err(|_| Error::Length)?;
        n.checked_add(2 + f.value.len()).ok_or(Error::Length)
    })?;
    let total = body_len
        .checked_add(field_len)
        .and_then(|n| n.checked_add(if packet.fields.is_empty() { 0 } else { 2 }))
        .ok_or(Error::Length)?;
    if total > MAX_PLAINTEXT {
        return Err(Error::Length);
    }
    let mut out = Vec::with_capacity(total);
    out.push(0);
    let kind = match &packet.frame {
        Frame::Empty => 0,
        Frame::Data { seq, payload } => {
            push_u16(&mut out, len16(payload.len())?);
            out.extend(seq.to_be_bytes());
            out.extend_from_slice(payload);
            1
        }
        Frame::Fragment {
            message,
            seq,
            offset,
            total,
            payload,
        } => {
            validate_fragment(*offset, *total, payload.len())?;
            push_u16(&mut out, *message);
            out.extend(seq.to_be_bytes());
            push_u16(&mut out, *offset);
            push_u16(&mut out, *total);
            push_u16(&mut out, len16(payload.len())?);
            out.extend_from_slice(payload);
            2
        }
        Frame::Other { kind, body } => {
            if *kind < 3 || *kind > 0x3f {
                return Err(Error::InvalidType);
            }
            out.extend_from_slice(body);
            *kind
        }
    };
    out[0] = kind | if packet.report_requested { 0x40 } else { 0 };
    if !packet.fields.is_empty() {
        out[0] |= 0x80;
        let start = out.len();
        for f in &packet.fields {
            out.push(f.tag);
            out.push(u8::try_from(f.value.len()).map_err(|_| Error::Length)?);
            out.extend_from_slice(f.value);
        }
        let n = len16(out.len() - start)?;
        push_u16(&mut out, n);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_fixture() {
        let raw = [0x01, 0x00, 0x03, 0x01, 0x02, 0x03, 0x04, 0x61, 0x62, 0x63];
        let p = decode(&raw).unwrap();
        assert_eq!(
            p.frame,
            Frame::Data {
                seq: 0x01020304,
                payload: b"abc"
            }
        );
        assert_eq!(encode(&p).unwrap(), raw);
    }
    #[test]
    fn fields_fixture() {
        let raw = [0xc1, 0, 1, 0, 0, 0, 7, 0xaa, 0x99, 2, 0x12, 0x34, 0, 4];
        let p = decode(&raw).unwrap();
        assert!(p.report_requested);
        assert_eq!(
            p.fields,
            [Field {
                tag: 0x99,
                value: &[0x12, 0x34]
            }]
        );
        assert_eq!(encode(&p).unwrap(), raw);
    }
    #[test]
    fn fragment_fixture() {
        let raw = [2, 0, 1, 0, 0, 0, 9, 0, 2, 0, 5, 0, 3, 3, 4, 5];
        let p = decode(&raw).unwrap();
        assert_eq!(
            p.frame,
            Frame::Fragment {
                message: 1,
                seq: 9,
                offset: 2,
                total: 5,
                payload: &[3, 4, 5]
            }
        );
        assert_eq!(encode(&p).unwrap(), raw);
    }
    #[test]
    fn malformed() {
        assert_eq!(decode(&[]), Err(Error::Truncated));
        assert_eq!(decode(&[0x80, 0, 9]), Err(Error::Length));
        assert_eq!(decode(&[1, 0, 2, 0, 0, 0, 0, 1]), Err(Error::Truncated));
        assert_eq!(
            decode(&[2, 0, 1, 0, 0, 0, 9, 0, 4, 0, 5, 0, 3, 3, 4, 5]),
            Err(Error::InvalidFragment)
        );
        assert_eq!(decode(&[0, 0, 1]), Err(Error::InvalidPadding));
        assert_eq!(decode(&[0x80, 1, 5, 0, 2]), Err(Error::Truncated));
    }
    #[test]
    fn zero_padding_accepted() {
        let raw = [1, 0, 1, 0, 0, 0, 0, 42, 0, 0];
        assert_eq!(
            decode(&raw).unwrap().frame,
            Frame::Data {
                seq: 0,
                payload: &[42]
            }
        );
    }
    #[test]
    fn unknown_with_fields() {
        let raw = [0x80 | 0x3e, 2, 3, 0xff, 0, 1, 0, 2];
        // Trailing field is length 1, value 0; length footer is 2? malformed.
        assert!(decode(&raw).is_err());
        let raw = [0x80 | 0x3e, 2, 3, 0xff, 1, 0, 0, 3];
        let p = decode(&raw).unwrap();
        assert_eq!(
            p.frame,
            Frame::Other {
                kind: 0x3e,
                body: &[2, 3]
            }
        );
        assert_eq!(encode(&p).unwrap(), raw);
    }
    #[test]
    fn truncated_prefixes_never_panic() {
        let bytes = [0xc1, 0, 1, 0, 0, 0, 7, 0xaa, 0x99, 2, 0x12, 0x34, 0, 4];
        for n in 0..bytes.len() {
            let _ = decode(&bytes[..n]);
        }
    }
}

pub mod fec;

pub mod auth;

pub mod negotiation;

pub mod keys;

mod adapt;
mod along;
mod chance;
const DEFAULT_WIRE: u16 = 1452;
const INITIAL_PACKETS: usize = 32;

mod controller;
mod generation;
mod pacing;
mod path;
pub mod reassembly;
pub mod relay;
pub mod session;

/// Expand a truncated serial relative to the current receive high water mark.
pub(crate) fn nearest(reference: u64, end: u32, bits: u32) -> u64 {
    let width = 1u64 << bits;
    let base = (reference & !(width - 1)) | u64::from(end);
    if base + width / 2 < reference {
        base + width
    } else if base > reference + width / 2 && base >= width {
        base - width
    } else {
        base
    }
}
pub mod streams;

#[cfg(feature = "transport")]
pub mod transport;

#[cfg(feature = "profiles")]
pub mod profiles;
