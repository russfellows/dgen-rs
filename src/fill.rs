// src/fill.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Random fill on the calling thread: no thread pool, no allocation, no temporary buffer, and nothing is zeroed first.
//!
//! [`fill_random`] overwrites a buffer the caller keeps and reuses. It runs [`LANES`] independent xoshiro256++ streams
//! side by side, so that one vector instruction advances all of them. The bytes depend only on the seed, never on the
//! CPU: there is a version for AVX-512, one for AVX2 and a plain one, and the best is chosen at run time. The vector
//! instructions are written out. Left to the compiler, the loop was ten times slower in programs built without link-time
//! optimisation.
//!
//! # Which seeds
//!
//! Any two different seeds give unrelated data, also seeds that are counted up or spread with a constant. The seed is
//! scrambled before the streams' states are drawn from it: without that, seeds that differ by SplitMix64's own
//! increment would share streams, and buffers written one after another would repeat each other's numbers.

use crate::cache;
use crate::constants::{COMPRESSION_PIECE as PIECE, FILL_LANES as LANES};
use std::mem::MaybeUninit;

/// Bytes of one step: one 64-bit number of every stream.
const STEP: usize = LANES * size_of::<u64>();

/// SplitMix64's increment (2^64 divided by the golden ratio).
const SPLITMIX_INCREMENT: u64 = 0x9E37_79B9_7F4A_7C15;

/// Constants of the scrambling of the seed: MurmurHash3's 64-bit finalizer, so not those of SplitMix64.
const SCRAMBLE_1: u64 = 0xFF51_AFD7_ED55_8CCD;
const SCRAMBLE_2: u64 = 0xC4CE_B9FE_1A85_EC53;

/// One word per stream, aligned for the widest vector.
#[repr(align(64))]
#[derive(Clone, Copy)]
struct Words([u64; LANES]);

pub(crate) fn scramble(seed: u64) -> u64 {
    // The increment first, or seed 0 would stay 0.
    let mut z = seed.wrapping_add(SPLITMIX_INCREMENT);
    z = (z ^ (z >> 33)).wrapping_mul(SCRAMBLE_1);
    z = (z ^ (z >> 33)).wrapping_mul(SCRAMBLE_2);
    z ^ (z >> 33)
}

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(SPLITMIX_INCREMENT);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The states of all streams.
struct Streams([Words; 4]);

impl Streams {
    fn new(seed: u64) -> Self {
        let mut x = scramble(seed);
        let mut s = [Words([0; LANES]); 4];
        for lane in 0..LANES {
            for word in &mut s {
                word.0[lane] = splitmix(&mut x);
            }
        }
        Self(s)
    }

    /// The next number of every stream (xoshiro256++, Blackman and Vigna).
    #[inline(always)]
    fn step(&mut self) -> [u64; LANES] {
        let [s0, s1, s2, s3] = &mut self.0;
        let mut out = [0u64; LANES];
        for i in 0..LANES {
            out[i] = s0.0[i]
                .wrapping_add(s3.0[i])
                .rotate_left(23)
                .wrapping_add(s0.0[i]);
        }
        for i in 0..LANES {
            let t = s1.0[i] << 17;
            s2.0[i] ^= s0.0[i];
            s3.0[i] ^= s1.0[i];
            s1.0[i] ^= s2.0[i];
            s0.0[i] ^= s3.0[i];
            s2.0[i] ^= t;
            s3.0[i] = s3.0[i].rotate_left(45);
        }
        out
    }
}

#[inline(always)]
fn bytes_of(numbers: [u64; LANES]) -> [MaybeUninit<u8>; STEP] {
    // In one piece and not byte by byte, which an unoptimised build would really do.
    // SAFETY: the same size, and any initialised bytes are valid as `MaybeUninit<u8>`.
    unsafe { std::mem::transmute(numbers.map(u64::to_le)) }
}

/// Advances all streams `steps` times. With `STORE` the numbers go to `out`, which must have room for them; without it `out` is
/// not used.
type Run = unsafe fn(streams: &mut Streams, out: *mut u8, steps: usize);

unsafe fn run_plain<const STORE: bool>(streams: &mut Streams, out: *mut u8, steps: usize) {
    for n in 0..steps {
        let numbers = streams.step();
        if STORE {
            // SAFETY: the caller has room for `steps` steps.
            unsafe {
                out.add(n * STEP)
                    .cast::<[MaybeUninit<u8>; STEP]>()
                    .write_unaligned(bytes_of(numbers))
            };
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn run_avx2<const STORE: bool>(streams: &mut Streams, out: *mut u8, steps: usize) {
    use std::arch::x86_64::*;
    /// Half of the streams fit in a register.
    const HALF: usize = LANES / 2;
    macro_rules! rotate_left {
        ($x:expr, $by:literal) => {
            _mm256_or_si256(
                _mm256_slli_epi64::<$by>($x),
                _mm256_srli_epi64::<{ 64 - $by }>($x),
            )
        };
    }
    for half in 0..2 {
        let at = |word: &mut Words| word.0[half * HALF..][..HALF].as_mut_ptr().cast::<__m256i>();
        let state = streams.0.each_mut().map(at);
        // SAFETY: each points to HALF numbers of the state, and the caller has room for `steps` steps.
        unsafe {
            let [mut s0, mut s1, mut s2, mut s3] = state.map(|p| _mm256_loadu_si256(p));
            for n in 0..steps {
                let sum = _mm256_add_epi64(s0, s3);
                let number = _mm256_add_epi64(rotate_left!(sum, 23), s0);
                let t = _mm256_slli_epi64::<17>(s1);
                s2 = _mm256_xor_si256(s2, s0);
                s3 = _mm256_xor_si256(s3, s1);
                s1 = _mm256_xor_si256(s1, s2);
                s0 = _mm256_xor_si256(s0, s3);
                s2 = _mm256_xor_si256(s2, t);
                s3 = rotate_left!(s3, 45);
                if STORE {
                    _mm256_storeu_si256(out.add(n * STEP + half * STEP / 2).cast(), number);
                }
            }
            for (to, word) in state.into_iter().zip([s0, s1, s2, s3]) {
                _mm256_storeu_si256(to, word);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn run_avx512<const STORE: bool>(streams: &mut Streams, out: *mut u8, steps: usize) {
    use std::arch::x86_64::*;
    let state = streams
        .0
        .each_mut()
        .map(|word| word.0.as_mut_ptr().cast::<__m512i>());
    // SAFETY: each points to the LANES numbers of a word of the state, and the caller has room for `steps` steps.
    unsafe {
        let [mut s0, mut s1, mut s2, mut s3] = state.map(|p| _mm512_loadu_si512(p));
        for n in 0..steps {
            let number = _mm512_add_epi64(_mm512_rol_epi64::<23>(_mm512_add_epi64(s0, s3)), s0);
            let t = _mm512_slli_epi64::<17>(s1);
            s2 = _mm512_xor_si512(s2, s0);
            s3 = _mm512_xor_si512(s3, s1);
            s1 = _mm512_xor_si512(s1, s2);
            s0 = _mm512_xor_si512(s0, s3);
            s2 = _mm512_xor_si512(s2, t);
            s3 = _mm512_rol_epi64::<45>(s3);
            if STORE {
                _mm512_storeu_si512(out.add(n * STEP).cast(), number);
            }
        }
        for (to, word) in state.into_iter().zip([s0, s1, s2, s3]) {
            _mm512_storeu_si512(to, word);
        }
    }
}

/// A version of the loop: to pass over numbers, and to write them.
#[derive(Clone, Copy)]
struct Version {
    pass: Run,
    write: Run,
}

const PLAIN: Version = Version {
    pass: run_plain::<false>,
    write: run_plain::<true>,
};
#[cfg(target_arch = "x86_64")]
const AVX2: Version = Version {
    pass: run_avx2::<false>,
    write: run_avx2::<true>,
};
#[cfg(target_arch = "x86_64")]
const AVX512: Version = Version {
    pass: run_avx512::<false>,
    write: run_avx512::<true>,
};

/// The versions that this CPU can run, the best first.
fn versions() -> impl Iterator<Item = Version> {
    #[cfg(target_arch = "x86_64")]
    let vector = [
        is_x86_feature_detected!("avx512f").then_some(AVX512),
        is_x86_feature_detected!("avx2").then_some(AVX2),
    ];
    #[cfg(not(target_arch = "x86_64"))]
    let vector: [Option<Version>; 0] = [];
    vector.into_iter().flatten().chain([PLAIN])
}

/// Write the bytes `skip..skip + out.len()` of the stream of `seed`. Every byte of `out` is written, with `past_cache` as
/// [`cache`] describes.
pub(crate) fn fill_uninit(out: &mut [MaybeUninit<u8>], seed: u64, skip: usize, past_cache: bool) {
    let best = versions().next().expect("the plain one");
    // SAFETY: the CPU can run it.
    unsafe { fill_with(best, out, seed, skip, past_cache) }
}

/// # Safety
/// The CPU can run `version`.
unsafe fn fill_with(
    version: Version,
    out: &mut [MaybeUninit<u8>],
    seed: u64,
    skip: usize,
    past_cache: bool,
) {
    let mut streams = Streams::new(seed);
    // SAFETY: nothing is stored.
    unsafe { (version.pass)(&mut streams, std::ptr::null_mut(), skip / STEP) };
    // The rest of a step that `skip` ends in.
    let used = skip % STEP;
    let head = if used == 0 {
        0
    } else {
        (STEP - used).min(out.len())
    };
    let (first, rest) = out.split_at_mut(head);
    if head > 0 {
        first.copy_from_slice(&bytes_of(streams.step())[used..used + head]);
    }
    if past_cache {
        // By way of a small buffer, which stays in the fastest cache. PIECE is a whole number of steps.
        let mut buffer = [MaybeUninit::uninit(); PIECE];
        for part in rest.chunks_mut(PIECE) {
            let made = &mut buffer[..part.len()];
            // SAFETY: the CPU can run it.
            unsafe { write_next(version, &mut streams, made) };
            cache::copy_past_cache(part, made);
        }
        cache::finish();
    } else {
        // SAFETY: the CPU can run it.
        unsafe { write_next(version, &mut streams, rest) };
    }
}

/// Write the next numbers of the streams. The rest of a last step that is not used up is lost.
///
/// # Safety
/// The CPU can run `version`.
unsafe fn write_next(version: Version, streams: &mut Streams, out: &mut [MaybeUninit<u8>]) {
    let steps = out.len() / STEP;
    let (whole, tail) = out.split_at_mut(steps * STEP);
    // SAFETY: `whole` has room for `steps` steps.
    unsafe { (version.write)(streams, whole.as_mut_ptr().cast(), steps) };
    if !tail.is_empty() {
        let n = tail.len();
        tail.copy_from_slice(&bytes_of(streams.step())[..n]);
    }
}

/// Write the bytes `offset..offset + out.len()` of a block of `len` bytes that compresses by `ratio`.
///
/// Every piece of [`COMPRESSION_PIECE`](crate::constants::COMPRESSION_PIECE) bytes begins with its share of random bytes, and the
/// rest of it is zeros. So storage that compresses in units of 4 KiB or more finds the same ratio everywhere, and no unit of
/// zeros alone, which many systems do not store at all.
pub(crate) fn fill_compressible(
    out: &mut [MaybeUninit<u8>],
    seed: u64,
    offset: usize,
    len: usize,
    ratio: usize,
    past_cache: bool,
) {
    let best = versions().next().expect("the plain one");
    // SAFETY: the CPU can run it.
    unsafe { fill_compressible_with(best, out, seed, offset, len, ratio, past_cache) }
}

/// # Safety
/// The CPU can run `version`.
unsafe fn fill_compressible_with(
    version: Version,
    out: &mut [MaybeUninit<u8>],
    seed: u64,
    offset: usize,
    len: usize,
    ratio: usize,
    past_cache: bool,
) {
    let mut streams = Streams::new(seed);
    // Each piece begins with a new step.
    let passed = offset / PIECE * PIECE.div_ceil(ratio).div_ceil(STEP);
    // SAFETY: nothing is stored.
    unsafe { (version.pass)(&mut streams, std::ptr::null_mut(), passed) };
    let mut at = offset;
    let mut rest = out;
    while !rest.is_empty() {
        let within = at % PIECE;
        // The last piece of a block may be shorter.
        let piece_len = PIECE.min(len - (at - within));
        let random = piece_len.div_ceil(ratio);
        let n = (piece_len - within).min(rest.len());
        let (part, later) = rest.split_at_mut(n);
        let mut write = |piece: &mut [MaybeUninit<u8>]| {
            let (first, zeros) = piece.split_at_mut(random);
            // SAFETY: the CPU can run it.
            unsafe { write_next(version, &mut streams, first) };
            zeros.fill(MaybeUninit::new(0));
        };
        if n == piece_len && !past_cache {
            write(part);
        } else {
            let mut piece = [MaybeUninit::uninit(); PIECE];
            write(&mut piece[..piece_len]);
            let made = &piece[within..within + n];
            if past_cache {
                cache::copy_past_cache(part, made);
            } else {
                part.copy_from_slice(made);
            }
        }
        at += n;
        rest = later;
    }
    if past_cache {
        cache::finish();
    }
}

/// View initialised bytes as bytes to be written.
pub(crate) fn as_uninit(buf: &mut [u8]) -> &mut [MaybeUninit<u8>] {
    // SAFETY: the same layout, and this crate only ever writes initialised bytes through the result.
    unsafe { &mut *(buf as *mut [u8] as *mut [MaybeUninit<u8>]) }
}

/// Overwrite `buf` with random bytes, on the calling thread. See the [module documentation](self).
///
/// The same seed gives the same bytes on every machine, and a shorter buffer gets the beginning of what a longer one
/// gets. Use another seed for every buffer that must differ. Not for cryptography.
///
/// ```
/// let mut buf = vec![0u8; 4 << 20]; // made once
/// for object in 0..3 {
///     dgen_data::fill_random(&mut buf, object); // overwritten for each object
/// }
/// ```
pub fn fill_random(buf: &mut [u8], seed: u64) {
    fill_uninit(as_uninit(buf), seed, 0, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn made(len: usize, seed: u64) -> Vec<u8> {
        let mut v = vec![0u8; len];
        fill_random(&mut v, seed);
        v
    }

    /// Lengths around the step, the vector width and the block size.
    const LENGTHS: [usize; 14] = [
        0, 1, 7, 8, 9, 63, 64, 65, 127, 128, 4095, 4096, 65_537, 1_048_577,
    ];

    #[test]
    fn every_version_gives_the_same_bytes_and_writes_every_byte() {
        for len in LENGTHS {
            // Not from the start, so that numbers are passed over too, and a step is begun in the middle.
            const SKIP: usize = 3 * STEP + 5;
            let mut expected = vec![0u8; len];
            // SAFETY: any CPU can run it.
            unsafe { fill_with(PLAIN, as_uninit(&mut expected), 42, SKIP, false) };
            for (n, version) in versions().enumerate() {
                // A byte that is not written keeps what was there: 0x00 in one buffer, 0xFF in the other.
                for before in [0x00, 0xFF] {
                    for past_cache in [false, true] {
                        let mut v = vec![before; len];
                        let out = as_uninit(&mut v);
                        // SAFETY: `versions` gives only those that this CPU can run.
                        unsafe { fill_with(version, out, 42, SKIP, past_cache) };
                        assert!(
                            v == expected,
                            "version {n}, {len} bytes over {before:#x}, past the cache: {past_cache}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn compressible_blocks_are_the_same_from_every_version_and_however_they_are_cut() {
        for len in [1, 100, PIECE, PIECE + 1, 5 * PIECE + 700] {
            for ratio in [2, 3, 5, 10_000] {
                let mut whole = vec![0xFFu8; len];
                fill_compressible(as_uninit(&mut whole), 9, 0, len, ratio, false);
                for piece in whole.chunks(PIECE) {
                    let random = piece.len().div_ceil(ratio);
                    assert!(piece[random..].iter().all(|b| *b == 0), "{len}, {ratio}");
                }
                for version in versions() {
                    for offset in [0, 1, 700, PIECE - 1, PIECE, 3 * PIECE + 5] {
                        for n in [1, 64, PIECE - 1, 2 * PIECE + 3, len] {
                            if offset >= len {
                                continue;
                            }
                            let n = n.min(len - offset);
                            for (before, past_cache) in [(0x00, false), (0xFF, false), (0xFF, true)]
                            {
                                let mut v = vec![before; n];
                                let out = as_uninit(&mut v);
                                // SAFETY: `versions` gives only those that this CPU can run.
                                unsafe {
                                    fill_compressible_with(
                                        version, out, 9, offset, len, ratio, past_cache,
                                    )
                                };
                                assert!(
                                    v == whole[offset..offset + n],
                                    "{len}, {ratio}: {n} bytes from {offset}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn it_is_xoshiro256_plus_plus() {
        use rand::{RngCore, SeedableRng};
        let streams = Streams::new(7);
        let mut references: Vec<_> = (0..LANES)
            .map(|lane| {
                let mut state = [0u8; 32];
                for (word, to) in state.chunks_exact_mut(8).enumerate() {
                    to.copy_from_slice(&streams.0[word].0[lane].to_le_bytes());
                }
                rand_xoshiro::Xoshiro256PlusPlus::from_seed(state)
            })
            .collect();
        let bytes = made(STEP * 1000, 7);
        for (at, eight) in bytes.chunks_exact(8).enumerate() {
            let expected = references[at % LANES].next_u64();
            assert_eq!(u64::from_le_bytes(eight.try_into().unwrap()), expected);
        }
    }

    #[test]
    fn any_piece_of_the_stream_can_be_made_alone() {
        let whole = made(5000, 3);
        for skip in [0, 1, 8, 63, 64, 65, 1000, 4999] {
            for len in [0, 1, 5, 64, 100, 5000] {
                let len = len.min(5000 - skip);
                let mut v = vec![0u8; len];
                fill_uninit(as_uninit(&mut v), 3, skip, false);
                assert!(v == whole[skip..skip + len], "{len} bytes from {skip}");
            }
        }
    }

    /// Buffers are often given seeds that are counted up, or a counter times SplitMix64's increment. No 64-bit number
    /// may come twice then; among so few random ones a repeat has a chance of about 1 in 3 million.
    #[test]
    fn buffers_with_related_seeds_share_no_numbers() {
        for spread in [1, SPLITMIX_INCREMENT, SPLITMIX_INCREMENT.wrapping_neg(), 4] {
            let mut seen = HashSet::new();
            for n in 0..64u64 {
                for eight in made(256 << 10, n.wrapping_mul(spread)).chunks_exact(8) {
                    let number = u64::from_le_bytes(eight.try_into().unwrap());
                    assert!(seen.insert(number), "seeds {spread:#x} apart, buffer {n}");
                }
            }
        }
    }

    /// Every bit is set half of the time, to within five standard deviations.
    #[test]
    fn no_bit_is_biased() {
        let mut set = [0u32; 64];
        let numbers = made(32 << 20, 11);
        for eight in numbers.chunks_exact(8) {
            let n = u64::from_le_bytes(eight.try_into().unwrap());
            for (bit, count) in set.iter_mut().enumerate() {
                *count += (n >> bit & 1) as u32;
            }
        }
        let n = (numbers.len() / 8) as f64;
        for (bit, count) in set.iter().enumerate() {
            let off = (f64::from(*count) - n / 2.0) / (n / 4.0).sqrt();
            assert!(off.abs() < 5.0, "bit {bit}: {off:.1} standard deviations");
        }
    }
}
