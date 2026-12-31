//! Offline, generation-based erasure recovery primitives (Wire v2 section 5.5).
//! This module does not send network packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FecError {
    Bounds,
    Rank,
    Inconsistent,
    SymbolLength,
}
const MAX_SOURCES: usize = 128;
const MAX_SYMBOL: usize = 65535;

pub(crate) fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        let high = a & 0x80 != 0;
        a <<= 1;
        if high {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    r
}
fn inv(a: u8) -> u8 {
    debug_assert_ne!(a, 0);
    let mut r = 1;
    let mut x = a;
    let mut n = 254;
    while n > 0 {
        if n & 1 != 0 {
            r = mul(r, x)
        }
        x = mul(x, x);
        n >>= 1;
    }
    r
}
/// Coefficients specified for generation-mode repair symbols.
pub fn coefficients(k: usize, seed: u32) -> Result<Vec<u8>, FecError> {
    if !(1..=MAX_SOURCES).contains(&k) {
        return Err(FecError::Bounds);
    }
    let mut s = (u64::from(seed) << 1) | 1;
    Ok((0..k)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s as u8).max(1)
        })
        .collect())
}
pub fn symbol(frame: &[u8], width: usize) -> Result<Vec<u8>, FecError> {
    if !(2..=MAX_SYMBOL).contains(&width) || frame.len() > width - 2 {
        return Err(FecError::Bounds);
    }
    let mut s = vec![0; width];
    s[..2].copy_from_slice(&(frame.len() as u16).to_be_bytes());
    s[2..2 + frame.len()].copy_from_slice(frame);
    Ok(s)
}
pub fn unpack_symbol(s: &[u8]) -> Result<&[u8], FecError> {
    if s.len() < 2 {
        return Err(FecError::SymbolLength);
    }
    let n = usize::from(u16::from_be_bytes([s[0], s[1]]));
    if n > s.len() - 2 || s[2 + n..].iter().any(|&b| b != 0) {
        return Err(FecError::SymbolLength);
    }
    Ok(&s[2..2 + n])
}
pub fn repair(sources: &[Vec<u8>], seed: u32) -> Result<Vec<u8>, FecError> {
    let cs = coefficients(sources.len(), seed)?;
    combine(sources, &cs)
}
pub(crate) fn combine(sources: &[Vec<u8>], cs: &[u8]) -> Result<Vec<u8>, FecError> {
    if sources.is_empty() || sources.len() != cs.len() {
        return Err(FecError::Bounds);
    }
    let width = sources[0].len();
    if !(2..=MAX_SYMBOL).contains(&width) || sources.iter().any(|s| s.len() != width) {
        return Err(FecError::SymbolLength);
    }
    let mut coded = vec![0; width];
    for (&c, s) in cs.iter().zip(sources) {
        for (dst, &src) in coded.iter_mut().zip(s) {
            *dst ^= mul(c, src)
        }
    }
    Ok(coded)
}
/// Recover all sources from independent equations. Extra rows are checked for
/// consistency. Bounded to a single generation; caller controls authentication.
pub fn recover(k: usize, equations: &[(Vec<u8>, Vec<u8>)]) -> Result<Vec<Vec<u8>>, FecError> {
    if !(1..=MAX_SOURCES).contains(&k) || equations.len() < k || equations.len() > 2 * MAX_SOURCES {
        return Err(FecError::Bounds);
    }
    let w = equations[0].1.len();
    if !(2..=MAX_SYMBOL).contains(&w) || equations.iter().any(|(c, s)| c.len() != k || s.len() != w)
    {
        return Err(FecError::SymbolLength);
    }
    let mut rows: Vec<_> = equations.to_vec();
    for col in 0..k {
        let pivot = (col..rows.len())
            .find(|&r| rows[r].0[col] != 0)
            .ok_or(FecError::Rank)?;
        rows.swap(col, pivot);
        let scale = inv(rows[col].0[col]);
        for x in &mut rows[col].0 {
            *x = mul(*x, scale)
        }
        for x in &mut rows[col].1 {
            *x = mul(*x, scale)
        }
        let (a, b) = rows.split_at_mut(col);
        let (pivot_row, tail) = b.split_first_mut().unwrap();
        for row in a.iter_mut().chain(tail.iter_mut()) {
            let factor = row.0[col];
            if factor != 0 {
                for (x, &p) in row.0.iter_mut().zip(&pivot_row.0) {
                    *x ^= mul(factor, p)
                }
                for (x, &p) in row.1.iter_mut().zip(&pivot_row.1) {
                    *x ^= mul(factor, p)
                }
            }
        }
    }
    if rows[k..]
        .iter()
        .any(|(c, s)| c.iter().any(|&b| b != 0) || s.iter().any(|&b| b != 0))
    {
        return Err(FecError::Inconsistent);
    }
    Ok(rows.into_iter().take(k).map(|(_, s)| s).collect())
}
// Mixed repair coefficients for §3.7 and §5.12.
pub(crate) fn mixed(generation: u32, index: u32, n: usize) -> Vec<u8> {
    let mut seed = u64::from(generation) << 32 | u64::from(index);
    for factor in [0xff51afd7ed558ccd, 0xc4ceb9fe1a85ec53] {
        seed = (seed ^ (seed >> 33)).wrapping_mul(factor);
    }
    let step = 0x9e3779b97f4a7c15u64;
    let mut x = u64::from((seed ^ (seed >> 33)) as u32).wrapping_mul(step);
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x = x.wrapping_add(step);
        let a = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        let b = (a ^ (a >> 27)).wrapping_mul(0x94d049bb133111eb);
        out.extend((b ^ (b >> 31)).to_le_bytes().map(|v| v.max(1)));
    }
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiplicative_inverses() {
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a)), 1)
        }
    }
    #[test]
    fn recover_one_missing() {
        let s = vec![
            symbol(b"abc", 8).unwrap(),
            symbol(b"two", 8).unwrap(),
            symbol(b"!", 8).unwrap(),
        ];
        let rows = vec![
            (vec![1, 0, 0], s[0].clone()),
            (vec![0, 0, 1], s[2].clone()),
            (coefficients(3, 7).unwrap(), repair(&s, 7).unwrap()),
        ];
        let result = recover(3, &rows).unwrap();
        assert_eq!(result, s);
        assert_eq!(unpack_symbol(&result[1]).unwrap(), b"two");
    }
    #[test]
    fn rejects_bad_lengths() {
        assert!(coefficients(0, 0).is_err());
        assert!(symbol(b"long", 3).is_err());
        assert!(unpack_symbol(&[0, 5]).is_err());
        assert!(unpack_symbol(&[0, 0, 1]).is_err());
    }
    #[test]
    fn rank_deficient() {
        let s = symbol(b"x", 3).unwrap();
        let rows = vec![(vec![1, 0], s.clone()), (vec![1, 0], s)];
        assert_eq!(recover(2, &rows), Err(FecError::Rank));
    }
    #[test]
    fn inconsistent() {
        let s = symbol(b"x", 3).unwrap();
        let t = symbol(b"y", 3).unwrap();
        assert_eq!(
            recover(1, &[(vec![1], s), (vec![1], t)]),
            Err(FecError::Inconsistent)
        );
    }
}
