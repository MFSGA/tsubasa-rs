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

// Each row is one coefficient applied to all possible symbol bytes.
// Derive the even products by doubling, the odd ones by adding the row.
static PRODUCTS: [[u8; 256]; 256] = {
    let mut table = [[0u8; 256]; 256];
    let mut a = 0;
    while a < 256 {
        let mut b = 0;
        while b < 128 {
            let x = table[a][b];
            let twice = (x << 1) ^ if x & 128 == 0 { 0 } else { 0x1d };
            table[a][2 * b] = twice;
            table[a][2 * b + 1] = twice ^ a as u8;
            b += 1;
        }
        a += 1;
    }
    table
};
fn mul(a: u8, b: u8) -> u8 {
    PRODUCTS[a as usize][b as usize]
}
pub(crate) mod batch;
#[cfg(all(
    feature = "fast-fec",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod vector;

#[inline]
pub(crate) fn add_scaled(dst: &mut [u8], src: &[u8], c: u8) {
    if c == 0 {
        return;
    }
    if c == 1 {
        for (a, &b) in dst.iter_mut().zip(src) {
            *a ^= b;
        }
        return;
    }
    #[cfg(all(
        feature = "fast-fec",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if dst.len().min(src.len()) >= 32 && vector::add(dst, src, c) {
        return;
    }
    let row = &PRODUCTS[c as usize];
    for (x, &b) in dst.iter_mut().zip(src) {
        *x ^= row[b as usize];
    }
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
        add_scaled(&mut coded, s, c);
    }
    Ok(coded)
}
/// Recover all sources from independent equations. Extra rows are checked for
/// consistency. Bounded to a single generation; caller controls authentication.
pub fn recover(k: usize, equations: &[(Vec<u8>, Vec<u8>)]) -> Result<Vec<Vec<u8>>, FecError> {
    validate(k, equations, MAX_SOURCES)?;
    solve(k, equations.to_vec())
}

/// The stream layer codes up to 256 packets as two halves apiece.
pub(crate) fn recover_stripe(
    k: usize,
    equations: Vec<(Vec<u8>, Vec<u8>)>,
) -> Result<Vec<Vec<u8>>, FecError> {
    if equations.first().is_some_and(|(_, body)| body.len() > 2048) {
        return Err(FecError::SymbolLength);
    }
    validate(k, &equations, 512)?;
    if k >= batch::TILE {
        batch::recover(k, equations)
    } else {
        solve(k, equations)
    }
}
fn validate(k: usize, equations: &[(Vec<u8>, Vec<u8>)], limit: usize) -> Result<(), FecError> {
    if !(1..=limit).contains(&k) || equations.len() < k || equations.len() > 2 * limit {
        return Err(FecError::Bounds);
    }
    let w = equations[0].1.len();
    if !(2..=MAX_SYMBOL).contains(&w) || equations.iter().any(|(c, s)| c.len() != k || s.len() != w)
    {
        return Err(FecError::SymbolLength);
    }
    Ok(())
}
fn solve(k: usize, mut rows: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Vec<Vec<u8>>, FecError> {
    for col in 0..k {
        let pivot = (col..rows.len())
            .find(|&r| rows[r].0[col] != 0)
            .ok_or(FecError::Rank)?;
        rows.swap(col, pivot);
        let scale = inv(rows[col].0[col]);
        for x in &mut rows[col].0[col..] {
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
                add_scaled(&mut row.0[col..], &pivot_row.0[col..], factor);
                add_scaled(&mut row.1, &pivot_row.1, factor);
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
pub(crate) fn seed(generation: u32, index: u32) -> u32 {
    let mut seed = u64::from(generation) << 32 | u64::from(index);
    for factor in [0xff51afd7ed558ccd, 0xc4ceb9fe1a85ec53] {
        seed = (seed ^ (seed >> 33)).wrapping_mul(factor);
    }
    (seed ^ (seed >> 33)) as u32
}
pub(crate) fn mixed(generation: u32, index: u32, n: usize) -> Vec<u8> {
    mixed_seed(seed(generation, index), n)
}
pub(crate) fn mixed_seed(seed: u32, n: usize) -> Vec<u8> {
    let step = 0x9e3779b97f4a7c15u64;
    let mut x = u64::from(seed).wrapping_mul(step);
    let mut out = Vec::with_capacity(n.next_multiple_of(8));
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
    fn scaled_symbols_match_all_bytes_and_short_tails() {
        let src: Vec<_> = (0..=255).cycle().take(1500).collect();
        for c in 0..=255u8 {
            for n in (0..=97).chain([255, 256, 257, 701, 702, 1400, 1402]) {
                let mut dst = vec![0x5a; n + 2];
                add_scaled(&mut dst[1..], &src[1..=n], c);
                assert_eq!(dst[0], 0x5a);
                assert_eq!(dst[n + 1], 0x5a);
                for (i, &d) in dst.iter().enumerate().take(n + 1).skip(1) {
                    assert_eq!(d, 0x5a ^ mul(c, src[i]));
                }
                add_scaled(&mut dst[1..=n], &src[1..], c);
                assert!(dst.iter().all(|&x| x == 0x5a));
            }
        }
    }
    #[test]
    fn all_symbol_products_match_polynomial_multiplication() {
        for a in 0u16..256 {
            for b in 0u16..256 {
                let mut p = 0;
                for bit in 0..8 {
                    if (b >> bit) & 1 != 0 {
                        p ^= a << bit;
                    }
                }
                for bit in (8..=14).rev() {
                    if p >> bit != 0 {
                        p ^= 0x11d << (bit - 8);
                    }
                }
                assert_eq!(mul(a as u8, b as u8), p as u8);
            }
        }
    }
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
