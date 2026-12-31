//! Length-checked stream packets inside Wire v2 STREAM frames.
use super::*;
pub(super) fn put(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
pub(super) fn numbers(out: &mut Vec<u8>, ns: &[u64]) {
    for &n in ns {
        put(out, n);
    }
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let (v, rest) = self
            .0
            .split_at_checked(n)
            .ok_or("truncated stream packet")?;
        self.0 = rest;
        Ok(v)
    }
    fn byte(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    fn number(&mut self) -> R<u64> {
        let mut n = 0;
        for shift in (0..63).step_by(7) {
            let byte = self.byte()?;
            n |= u64::from(byte & 127) << shift;
            if byte < 128 {
                return Ok(n);
            }
        }
        Err("oversized stream varint".into())
    }
    fn sized(&mut self) -> R<&'a [u8]> {
        let n = usize::try_from(self.number()?)?;
        self.take(n)
    }
}

// Only reports and a standalone numbered PING leave an idle link at rest.
pub(crate) fn idle(packet: &[u8]) -> bool {
    let Ok((_, own)) = parts(packet) else {
        return true;
    };
    let mut r = Reader(own);
    r.number().is_err() || r.number().is_err() || r.0 == [6]
}

// An unnumbered report or a numbered ping/credit update does not test
// the path's capacity. Avoid rebuilding reports and payloads to classify
// ordinary sends. This is a scheduling hint, not packet validation.
pub(crate) fn carries(packet: &[u8]) -> bool {
    let Ok((_, own)) = parts(packet) else {
        return false;
    };
    let mut r = Reader(own);
    if r.number().is_err() || r.number().is_err() {
        return false;
    }
    match r.0.first() {
        Some(1 | 7 | 10 | 17 | 20 | 24..=31) => true,
        Some(_) => parse(packet).is_ok_and(|p| {
            p.items
                .iter()
                .any(|i| matches!(i, Item::Data(..) | Item::Datagram(..) | Item::Repair(_)))
        }),
        None => false,
    }
}

pub(super) fn uv_len(n: u64) -> usize {
    ((u64::BITS - n.leading_zeros()).max(1) as usize).div_ceil(7)
}

pub(super) fn stream_header(
    out: &mut Vec<u8>,
    id: u64,
    offset: u64,
    n: usize,
    fin: bool,
    last: bool,
) {
    if last {
        out.push(24 | u8::from(fin));
        numbers(out, &[id, offset]);
    } else {
        out.extend([1, u8::from(fin)]);
        numbers(out, &[id, offset, n as u64]);
    }
}

pub(super) fn membership(
    out: &mut Vec<u8>,
    index: usize,
    back: u64,
    last: bool,
    short_lived: bool,
) {
    debug_assert!(index < 256 && back < 1024);
    if last {
        out.push(index as u8);
        out.extend((back as u16).to_be_bytes());
    } else {
        numbers(
            out,
            &[if short_lived { 16 } else { 11 }, index as u64, back],
        );
    }
}

pub(super) struct SymbolHeader {
    pub brief: bool,
    pub first: u64,
    pub span: u64,
    pub k: usize,
    pub index: u32,
    pub whole: bool,
}
impl SymbolHeader {
    pub fn encode(&self, pn: u64, compact: bool, width: usize) -> Vec<u8> {
        let back = pn - self.first;
        let mut out = Vec::with_capacity(width + 22);
        debug_assert!((1..=256).contains(&self.k) && self.span < 1024);
        if compact && back < 1 << 24 && self.index < 1 << 16 {
            out.push(28 | u8::from(self.whole) | (u8::from(self.brief) << 1));
            out.extend(&back.to_be_bytes()[5..]);
            out.extend((self.span as u16).to_be_bytes());
            out.push((self.k - 1) as u8);
            out.extend((self.index as u16).to_be_bytes());
        } else {
            let k = self.k as u64;
            out.push(if self.brief {
                17
            } else if self.whole {
                20
            } else {
                7
            });
            numbers(
                &mut out,
                &[
                    self.first,
                    self.span,
                    if self.brief {
                        k * 2 + u64::from(self.whole)
                    } else {
                        k
                    },
                ],
            );
            out.extend(crate::fec::seed(0, self.index).to_be_bytes());
            put(&mut out, width as u64);
        }
        out
    }
}

#[test]
fn compact_trace() {
    let data = [0x80, 0, 0xff, 0x1a, 0x08, 0x34, 0x00];
    let show = |name: &str, out: &[u8]| {
        print!("{name} ");
        for n in out {
            print!("{n:02x}")
        }
        println!();
    };
    for id in [1, 127, 128, 65536] {
        for off in [0, 127, 128, 16383, 16384, 1 << 32, 1 << 58] {
            for fin in [false, true] {
                for i in [0, 1, 127, 128, 255] {
                    for short in [false, true] {
                        let mut out = vec![];
                        let back = (i * 4 + 3) as u64;
                        stream_header(&mut out, id, off, data.len(), fin, short);
                        out.extend(data);
                        membership(&mut out, i, back, short, false);
                        show("member", &out);
                        let mut p = vec![];
                        numbers(&mut p, &[1024, back]);
                        p.extend(&out);
                        let decoded = parse(&p).unwrap();
                        assert_eq!(decoded.member, Some((1024 - back, i)));
                        assert!(
                            matches!(decoded.items.as_slice(),[Item::Data(a,b,d,f)] if (*a,*b,*d,*f)==(id,off,data.as_slice(),fin))
                        );
                    }
                }
            }
        }
    }
    for k in [1, 64, 128, 256] {
        for back in [1024, 65536, (1 << 24) - 1, 1 << 24] {
            for index in [0, 1, 255, 256, 65535, 65536] {
                for whole in [false, true] {
                    for short in [false, true] {
                        let first = 1 << 33;
                        let pn = first + back;
                        let mut out = SymbolHeader {
                            brief: false,
                            first,
                            span: 1023,
                            k,
                            index,
                            whole,
                        }
                        .encode(pn, short, data.len());
                        out.extend(data);
                        show("symbol", &out);
                        let mut p = vec![];
                        numbers(&mut p, &[pn, back]);
                        p.extend(&out);
                        let Item::Repair(r) = parse(&p).unwrap().items.remove(0) else {
                            panic!()
                        };
                        assert_eq!(
                            (r.first, r.span, r.k, r.whole, r.seed, r.data),
                            (
                                first,
                                1023,
                                k as u64,
                                whole,
                                crate::fec::seed(0, index),
                                data.as_slice()
                            )
                        );
                    }
                }
            }
        }
    }
}

pub(super) enum Item<'a> {
    Frequency(u64, u64, u64),
    Datagram(u64, &'a [u8]),
    Open(u64, &'a str),
    Data(u64, u64, &'a [u8], bool),
    Reset(u64, u8),
    Max(u64, u64),
    Windows(u64, u64),
    Repair(Repair<'a>),
}
pub(super) struct Repair<'a> {
    pub brief: bool,
    pub first: u64,
    pub span: u64,
    pub k: u64,
    pub whole: bool,
    pub seed: u32,
    pub data: &'a [u8],
}
#[derive(Default)]
pub(super) struct Tally {
    pub high: u64,
    pub again: Option<u64>,
    pub settled: u64,
    pub next: u64,
    pub more: bool,
    pub stripes: BTreeMap<u64, Held>,
    pub ways: [u64; crate::auth::PATHS],
}

pub(super) enum Held {
    Whole,
    Partial { packets: usize, repairs: usize },
}

pub(super) struct Packet<'a> {
    pub ack: Option<Tally>,
    pub gone: bool,
    pub copy: bool,
    pub pn: u64,
    pub watermark: u64,
    pub member: Option<(u64, usize)>,
    pub items: Vec<Item<'a>>,
    pub own: &'a [u8],
}

pub(super) fn parts(p: &[u8]) -> R<(&[u8], &[u8])> {
    let mut r = Reader(p);
    if p.first() != Some(&0) {
        return Ok((&[], p));
    }
    r.byte()?;
    Ok((r.sized()?, r.0))
}

pub(super) fn parse(p: &[u8]) -> R<Packet<'_>> {
    if p.is_empty() || p.len() > 2048 {
        return Err("invalid stream packet length".into());
    }
    let mut r = Reader(p);
    let mut ack = None;
    let mut gone = false;
    let mut copy = false;
    if p[0] == 0 {
        r.byte()?;
        let mut a = Reader(r.sized()?);
        while !a.0.is_empty() {
            match a.byte()? {
                13 => {
                    let top = a.number()? + 1;
                    let settled = top.checked_sub(a.number()?).ok_or("bad settled value")?;
                    let next = top.checked_sub(a.number()?).ok_or("invalid tally")?;
                    let n = a.number()?;
                    if n >> 1 > 400 {
                        return Err("too many reported stripes".into());
                    }
                    let mut stripes = BTreeMap::new();
                    let mut first = top - 1;
                    for i in 0..n >> 1 {
                        let gap = a.number()?;
                        first = if i == 0 {
                            first.checked_sub(gap)
                        } else {
                            first.checked_add(gap).filter(|&v| gap > 0 && v < top)
                        }
                        .ok_or("invalid reported stripe")?;
                        let count = a.number()?;
                        let held = if count == 0 {
                            Held::Whole
                        } else {
                            let repairs = a.number()?;
                            if count > 257 || repairs > 1024 {
                                return Err("invalid reported stripe counts".into());
                            }
                            Held::Partial {
                                packets: count as usize - 1,
                                repairs: repairs as usize,
                            }
                        };
                        stripes.insert(first, held);
                    }
                    ack = Some(Tally {
                        high: top - 1,
                        again: None,
                        settled,
                        next,
                        stripes,
                        ways: Default::default(),
                        more: n & 1 != 0,
                    });
                }
                15 => gone = true,
                18 => {
                    let again = a.number()?;
                    if let Some(t) = &mut ack {
                        t.again = Some(again.min(1000));
                    }
                }
                19 => {
                    let count = a.number()?;
                    if count > crate::auth::PATHS as u64 {
                        return Err("excessive stream paths".into());
                    }
                    for _ in 0..count {
                        let id = usize::from(a.byte()?);
                        let offset = a.number()?;
                        let t = ack.as_mut().ok_or("path report without tally")?;
                        let below = (t.high + 1).checked_sub(offset).ok_or("bad path report")?;
                        let slot = t.ways.get_mut(id).ok_or("invalid stream path")?;
                        *slot = (*slot).max(below);
                    }
                }
                21 => copy = true,
                _ => return Err("unknown stream report".into()),
            }
        }
    }
    let mut parsed = Packet {
        ack,
        gone,
        copy,
        pn: 0,
        watermark: 0,
        member: None,
        items: vec![],
        own: r.0,
    };
    if r.0.is_empty() {
        return Ok(parsed);
    }
    let pn = r.number()?;
    if pn == 0 {
        return Err("zero packet number".into());
    }
    parsed.pn = pn;
    parsed.watermark = pn.checked_sub(r.number()?).ok_or("invalid watermark")?;
    while !r.0.is_empty() {
        let typ = r.byte()?;
        let item = match typ {
            1 => {
                let flags = r.byte()?;
                Item::Data(r.number()?, r.number()?, r.sized()?, flags & 1 != 0)
            }
            3 => Item::Max(r.number()?, r.number()?),
            4 => Item::Reset(r.number()?, r.byte()?),
            5 => {
                let id = r.number()?;
                let n = r.byte()?;
                Item::Open(id, std::str::from_utf8(r.take(n as usize)?)?)
            }
            6 => continue,
            7 | 17 | 20 => {
                let first = r.number()?;
                let span = r.number()?;
                let n = r.number()?;
                let (whole, k) = if typ == 17 {
                    (n & 1 != 0, n >> 1)
                } else {
                    (typ == 20, n)
                };
                let seed = u32::from_be_bytes(r.take(4)?.try_into()?);
                Item::Repair(Repair {
                    first,
                    span,
                    k,
                    brief: typ == 17,
                    whole,
                    seed,
                    data: r.sized()?,
                })
            }
            9 => Item::Frequency(r.number()?, r.number()?, r.number()?),
            10 => Item::Datagram(r.number()?, r.sized()?),
            11 | 16 => {
                let i = r.number()?;
                let back = r.number()?;
                if i >= 256 || back >= pn || back >= 1024 {
                    return Err("stripe index".into());
                }
                parsed.member = Some((pn - back, i as usize));
                continue;
            }
            14 => Item::Windows(r.number()?, r.number()?),
            24..=27 => {
                let id = r.number()?;
                let off = r.number()?;
                let data = r.take(r.0.len().checked_sub(3).ok_or("short LAST")?)?;
                let i = r.byte()? as usize;
                let back = u64::from(u16::from_be_bytes(r.take(2)?.try_into()?));
                if back >= pn || back >= 1024 {
                    return Err("LAST offset".into());
                }
                parsed.member = Some((pn - back, i));
                Item::Data(id, off, data, typ & 1 != 0)
            }
            28..=31 => {
                let h = r.take(8)?;
                let back = u64::from(u32::from_be_bytes([0, h[0], h[1], h[2]]));
                let first = pn.checked_sub(back).ok_or("stripe offset")?;
                let span = u64::from(u16::from_be_bytes([h[3], h[4]]));
                let seed = crate::fec::seed(0, u16::from_be_bytes([h[6], h[7]]).into());
                Item::Repair(Repair {
                    first,
                    span,
                    k: u64::from(h[5]) + 1,
                    brief: typ & 2 != 0,
                    whole: typ & 1 != 0,
                    seed,
                    data: r.take(r.0.len())?,
                })
            }
            _ => return Err(format!("unsupported stream frame {typ}").into()),
        };
        parsed.items.push(item);
    }
    Ok(parsed)
}

pub(super) fn parse_datagram(packet: &[u8]) -> R<(u32, u64, &[u8])> {
    let mut r = Reader(packet);
    if r.byte()? != 1 {
        return Err("stream packet marker".into());
    }
    let token = u32::from_be_bytes(r.take(4)?.try_into()?);
    let id = r.number()?;
    Ok((token, id, r.0))
}

#[test]
fn classify_payloads_after_tally_and_credit() {
    for control in [
        &[0, 1, 15][..],
        &[1, 0, 6],
        &[2, 1, 3, 1, 50],
        &[3, 0, 14, 1, 1],
        &[0, 0, 4, 0, 6],
    ] {
        assert!(!carries(control));
    }
    for data in [
        &[1, 0, 10, 1, 1, 3][..],
        &[0, 0, 2, 0, 3, 1, 2, 1, 0, 1, 0, 1, 9],
        &[3, 0, 24, 1, 0, 4, 0, 0, 0],
        &[1, 0, 9, 1, 3, 2, 11, 0, 0, 1, 0, 1, 0, 1, 1],
        &[4, 0, 7, 1, 2, 1, 0, 0, 0, 4, 2, 7, 8],
    ] {
        parse(data).unwrap();
        assert!(carries(data));
    }
}

#[test]
fn idle_classification_keeps_reports_and_single_pings_at_rest() {
    for p in [&[0, 1, 15][..], &[1, 1, 6], &[0, 1, 21, 3, 2, 6]] {
        assert!(idle(p));
    }
    assert!(!idle(&[1, 1, 6, 6]));
    assert!(!idle(&[1, 1, 3, 1, 99])); // Credit advances the connection.
    assert!(!carries(&[1, 1, 3, 1, 99]));
}
