//! Batched combinations of the length-prefixed symbols in a Streams stripe.
//! A full tile covers 64 input symbols. The scalar and short paths use the
//! same coefficients and keep the ordinary per-symbol implementation.
use super::{FecError, add_scaled, inv};

pub(crate) const TILE: usize = 64;
const MIN_ROWS: usize = 16;
pub(super) const MIN_SOURCES: usize = 48;

pub(crate) fn worthwhile(outputs: usize, inputs: usize, width: usize) -> bool {
    if outputs < MIN_ROWS || inputs < MIN_SOURCES || !(TILE..=2048).contains(&width) {
        return false;
    }
    #[cfg(all(feature = "fast-fec", target_arch = "x86_64"))]
    return pulp::x86::V3::try_new().is_some();
    #[cfg(not(all(feature = "fast-fec", target_arch = "x86_64")))]
    false
}

// All rows have the same zero-padded width. A partial tile is worth
// building for at least 48 inputs. Apply any smaller remainder directly.
pub(crate) fn add(
    outputs: &mut [Vec<u8>],
    sources: &[Vec<u8>],
    coefficients: &[Vec<u8>],
    start: usize,
) {
    if outputs.is_empty() || sources.is_empty() {
        return;
    }
    debug_assert_eq!(coefficients.len(), outputs.len());
    let width = outputs[0].len();
    debug_assert!(outputs.iter().chain(sources).all(|v| v.len() == width));
    debug_assert!(
        coefficients
            .iter()
            .all(|v| v.len() >= start + sources.len())
    );
    #[cfg(all(feature = "fast-fec", target_arch = "x86_64"))]
    let used = if worthwhile(outputs.len(), sources.len(), width) {
        super::vector::many::add(outputs, sources, coefficients, start)
    } else {
        0
    };
    #[cfg(not(all(feature = "fast-fec", target_arch = "x86_64")))]
    let used = 0;
    if used != sources.len() {
        for (out, row) in outputs.iter_mut().zip(coefficients) {
            for (part, &factor) in sources[used..].iter().zip(&row[start + used..]) {
                add_scaled(out, part, factor);
            }
        }
    }
}

fn scale(row: &mut [u8], factor: u8, scratch: &mut [u8]) {
    if factor != 1 {
        let tmp = &mut scratch[..row.len()];
        tmp.fill(0);
        add_scaled(tmp, row, factor);
        row.copy_from_slice(tmp);
    }
}

// Factor only the coefficient matrix. Store each scale on its diagonal,
// the elimination factors below it and the normalized coefficients above.
// This lets us update many payloads at once. The caller validates dimensions.
pub(super) fn recover(k: usize, rows: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Vec<Vec<u8>>, FecError> {
    let width = rows[0].1.len();
    let padded = width.next_multiple_of(TILE);
    let (mut coefficients, mut payloads): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
    let mut scratch = vec![0; k.max(padded)];
    for row in &mut payloads {
        row.resize(padded, 0);
    }
    for col in 0..k {
        let pivot = (col..coefficients.len())
            .find(|&i| coefficients[i][col] != 0)
            .ok_or(FecError::Rank)?;
        coefficients.swap(col, pivot);
        payloads.swap(col, pivot);
        let (p, below) = coefficients[col..].split_first_mut().unwrap();
        p[col] = inv(p[col]);
        let factor = p[col];
        scale(&mut p[col + 1..], factor, &mut scratch);
        for row in below {
            let factor = row[col];
            add_scaled(&mut row[col + 1..], &p[col + 1..], factor);
        }
    }

    // Finish each diagonal tile in order, then apply it to all later
    // payloads, including surplus repairs used for the consistency check.
    for start in (0..k).step_by(TILE) {
        let end = (start + TILE).min(k);
        for (i, c) in coefficients.iter().enumerate().take(end).skip(start) {
            let (past, row) = payloads.split_at_mut(i);
            for (prev, &factor) in past[start..].iter().zip(&c[start..i]) {
                add_scaled(&mut row[0], prev, factor);
            }
            scale(&mut row[0], c[i], &mut scratch);
        }
        let (complete, rest) = payloads.split_at_mut(end);
        add(rest, &complete[start..], &coefficients[end..], start);
    }
    if payloads[k..].iter().any(|row| row.iter().any(|&x| x != 0)) {
        return Err(FecError::Inconsistent);
    }
    payloads.truncate(k);

    // Back substitution uses the same tile boundaries in reverse order.
    for start in (0..k).step_by(TILE).rev() {
        let end = (start + TILE).min(k);
        for i in (start..end).rev() {
            let (row, future) = payloads[..end].split_at_mut(i + 1);
            for (next, &factor) in future.iter().zip(&coefficients[i][i + 1..end]) {
                add_scaled(&mut row[i], next, factor);
            }
        }
        let (rest, complete) = payloads[..end].split_at_mut(start);
        add(rest, complete, &coefficients[..start], start);
    }
    for row in &mut payloads {
        row.truncate(width);
    }
    Ok(payloads)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fec::{mixed_seed, mul, recover_stripe, solve};

    #[test]
    fn tiles_and_leftovers_match_individual_products() {
        // Start within a coefficient row as we do during back substitution.
        let start = 7;
        for n in [47, 48, 49, 63, 64, 65, 111, 112, 127, 128, 129, 511, 512] {
            let sources: Vec<_> = (0..n).map(|i| mixed_seed(i as u32 + 123, 128)).collect();
            let cs: Vec<Vec<u8>> = (0..17)
                .map(|i| (0..start + n).map(|j| (i * 37 + j * 59) as u8).collect())
                .collect();
            let mut got = vec![vec![53; 128]; cs.len()];
            let mut expected = got.clone();
            for (row, c) in expected.iter_mut().zip(&cs) {
                for (source, &factor) in sources.iter().zip(&c[start..]) {
                    for (x, &b) in row.iter_mut().zip(source) {
                        *x ^= mul(factor, b);
                    }
                }
            }
            add(&mut got, &sources, &cs, start);
            assert_eq!(got, expected, "sources={n}");
        }
    }

    #[test]
    fn recovery_handles_pivots_padding_and_inconsistent_repairs() {
        for (k, width) in [(64, 2), (65, 63), (81, 64), (128, 65), (129, 141)] {
            let sources: Vec<_> = (0..k).map(|i| mixed_seed(700 + i as u32, width)).collect();
            // An empty first row forces a row swap. The final equations
            // include surplus repairs whose consistency must be checked.
            let mut rows = vec![(vec![0; k], vec![0; width])];
            for i in 0..k + 2 {
                let c = mixed_seed(100 + i as u32, k);
                let mut out = vec![0; width];
                for (source, &factor) in sources.iter().zip(&c) {
                    add_scaled(&mut out, source, factor);
                }
                rows.push((c, out));
            }
            assert_eq!(solve(k, rows.clone()).unwrap(), sources);
            assert_eq!(recover_stripe(k, rows.clone()).unwrap(), sources);
            rows.last_mut().unwrap().1[width - 1] ^= 1;
            assert_eq!(recover_stripe(k, rows.clone()), Err(FecError::Inconsistent));
            for (c, _) in &mut rows {
                c[k - 1] = 0;
            }
            assert_eq!(recover_stripe(k, rows), Err(FecError::Rank));
        }
    }
}
