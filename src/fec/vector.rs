//! Apply a coefficient to 32 (AVX2) or 16 (NEON) independent symbol
//! bytes. Each product is the XOR of two four-bit table lookups.
use pulp::bytemuck::cast;

#[cfg(target_arch = "x86_64")]
pub(super) mod many;

static NIBBLES: [[[u8; 16]; 2]; 256] = {
    let mut table = [[[0; 16]; 2]; 256];
    let mut i = 0;
    while i < 256 {
        let mut x = 0;
        while x < 16 {
            table[i][0][x] = super::PRODUCTS[i][x];
            table[i][1][x] = super::PRODUCTS[i][x << 4];
            x += 1;
        }
        i += 1;
    }
    table
};

#[inline(always)]
fn apply<const N: usize>(dst: &mut [u8], src: &[u8], code: impl Fn([u8; N], [u8; N]) -> [u8; N]) {
    let n = dst.len().min(src.len());
    let (dst, src) = (&mut dst[..n], &src[..n]);
    // Save the final overlapping vector *before* touching the body. This
    // writes the same result on the overlap without a second XOR.
    let tail = (!n.is_multiple_of(N)).then(|| {
        code(
            *dst.last_chunk::<N>().unwrap(),
            *src.last_chunk::<N>().unwrap(),
        )
    });
    for (d, &s) in dst
        .as_chunks_mut::<N>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<N>().0)
    {
        *d = code(*d, s)
    }
    if let Some(last) = tail {
        *dst.last_chunk_mut::<N>().unwrap() = last;
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn add(dst: &mut [u8], src: &[u8], c: u8) -> bool {
    let Some(simd) = pulp::x86::V3::try_new() else {
        return false;
    };
    simd.vectorize(|| {
        let [lo, hi] = NIBBLES[c as usize];
        let v = simd.avx2;
        let mask = cast([15u8; 32]);
        let low = cast([lo; 2]);
        let high = cast([hi; 2]);
        apply::<32>(dst, src, |d, s| {
            let b = cast(s);
            let l = v._mm256_shuffle_epi8(low, v._mm256_and_si256(b, mask));
            let h =
                v._mm256_shuffle_epi8(high, v._mm256_and_si256(v._mm256_srli_epi16::<4>(b), mask));
            cast(v._mm256_xor_si256(cast(d), v._mm256_xor_si256(l, h)))
        });
        true
    })
}

#[cfg(target_arch = "aarch64")]
pub(super) fn add(dst: &mut [u8], src: &[u8], c: u8) -> bool {
    let Some(simd) = pulp::aarch64::Neon::try_new() else {
        return false;
    };
    simd.vectorize(|| {
        let [lo, hi] = NIBBLES[c as usize];
        let v = simd.neon;
        apply::<16>(dst, src, |d, s| {
            let b = cast(s);
            let l = v.vqtbl1q_u8(cast(lo), v.vandq_u8(b, cast([15u8; 16])));
            let h = v.vqtbl1q_u8(cast(hi), v.vshrq_n_u8::<4>(b));
            cast(v.veorq_u8(cast(d), v.veorq_u8(l, h)))
        });
        true
    })
}
