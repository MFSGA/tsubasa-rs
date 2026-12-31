//! AVX2 implementation of the upstream many-repair lookup scheme.
//! A bit plane identifies which of 64 sources contribute at one bit of
//! their coefficients. Grouping five adjacent bits gives small XOR tables.
//! The same tables serve all requested repairs, one 64-byte slice at a time.
use super::cast;
use crate::fec::batch::{MIN_SOURCES, TILE};
use pulp::x86::V3;
use std::arch::x86_64::__m256i as Lane;

type Pair = [Lane; 2];
type Tables = [[Pair; 32]; 13];

pub(in crate::fec) fn add(
    rows: &mut [Vec<u8>],
    sources: &[Vec<u8>],
    coefficients: &[Vec<u8>],
    start: usize,
) -> usize {
    let Some(simd) = V3::try_new() else { return 0 };
    simd.vectorize(Job {
        simd,
        rows,
        sources,
        coefficients,
        start,
    })
}

struct Job<'a> {
    simd: V3,
    rows: &'a mut [Vec<u8>],
    sources: &'a [Vec<u8>],
    coefficients: &'a [Vec<u8>],
    start: usize,
}

#[inline(always)]
fn xor(simd: V3, a: Pair, b: Pair) -> Pair {
    [
        simd.avx2._mm256_xor_si256(a[0], b[0]),
        simd.avx2._mm256_xor_si256(a[1], b[1]),
    ]
}

// Doubling in the wire format's field reduces a carry with 0x1d.
#[inline(always)]
fn twice(simd: V3, x: Lane) -> Lane {
    let v = simd.avx2;
    let carry = v._mm256_cmpgt_epi8(cast([0u8; 32]), x);
    v._mm256_xor_si256(
        v._mm256_add_epi8(x, x),
        v._mm256_and_si256(carry, cast([0x1du8; 32])),
    )
}

#[inline(always)]
fn transpose(simd: V3, coefficients: &[u8]) -> [u64; 8] {
    let v = simd.avx2;
    let mut padded = [0u8; TILE];
    padded[..coefficients.len()].copy_from_slice(coefficients);
    let [mut left, mut right]: Pair = cast(padded);
    let mut planes = [0; 8];
    for plane in &mut planes {
        let lo = v._mm256_movemask_epi8(left) as u32;
        let hi = v._mm256_movemask_epi8(right) as u32;
        *plane = u64::from(lo) | (u64::from(hi) << 32);
        left = v._mm256_add_epi8(left, left);
        right = v._mm256_add_epi8(right, right);
    }
    planes
}

#[inline(always)]
fn sum(simd: V3, tables: &Tables, planes: &[u64; 8]) -> Pair {
    let zero: Pair = cast([0u8; TILE]);
    let mut result = zero;
    for (i, &p) in planes.iter().enumerate() {
        if i != 0 {
            result = [twice(simd, result[0]), twice(simd, result[1])];
        }
        // Twelve full groups of five and four remaining high bits.
        let low = p as u32;
        let high = (p >> 30) as u32;
        let (mut a, mut b) = (zero, zero);
        for j in 0..6 {
            a = xor(simd, a, tables[j][((low >> (j * 5)) & 31) as usize]);
            b = xor(simd, b, tables[j + 6][((high >> (j * 5)) & 31) as usize]);
        }
        result = xor(
            simd,
            xor(simd, a, b),
            xor(simd, result, tables[12][(p >> 60) as usize]),
        );
    }
    result
}

// Keep the complete inner loop inside pulp's runtime-selected AVX2 entry.
impl pulp::NullaryFnOnce for Job<'_> {
    type Output = usize;
    #[inline(always)]
    fn call(self) -> usize {
        let Self {
            simd,
            rows,
            sources,
            coefficients,
            start,
        } = self;
        let width = rows[0].len();
        assert!(width.is_multiple_of(TILE));
        let mut plans = vec![[0u64; 8]; rows.len()];
        let mut tables: Tables = [[cast([0u8; TILE]); 32]; 13];
        let mut used = 0;
        for input in sources.chunks(TILE) {
            if input.len() < MIN_SOURCES {
                break;
            }
            let col = start + used;
            for (bits, row) in plans.iter_mut().zip(coefficients) {
                *bits = transpose(simd, &row[col..col + input.len()]);
            }
            for pos in (0..width).step_by(TILE) {
                // Each additional source doubles the number of combinations.
                // Zero bits in the padded planes select the empty sum for
                // unused entries. Entry zero is never overwritten.
                for (table, group) in tables.iter_mut().zip(input.chunks(5)) {
                    for (i, part) in group.iter().enumerate() {
                        let x: Pair = cast(*part[pos..].first_chunk::<TILE>().unwrap());
                        let half = 1usize << i;
                        for j in 0..half {
                            table[half + j] = xor(simd, table[j], x);
                        }
                    }
                }
                for (row, bits) in rows.iter_mut().zip(&plans) {
                    let dest = row[pos..].first_chunk_mut::<TILE>().unwrap();
                    *dest = cast(xor(simd, cast(*dest), sum(simd, &tables, bits)));
                }
            }
            used += input.len();
        }
        used
    }
}
