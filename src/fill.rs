// src/fill.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Random fill on the calling thread: no thread pool, no allocation, no temporary buffer, and nothing is zeroed first.
//!
//! [`fill_random`] overwrites a buffer the caller keeps and reuses. It runs [`LANES`] independent xoshiro256++ streams
//! side by side, so that one vector instruction advances all of them. The bytes depend only on the seed, never on the
//! CPU: the same code is compiled for AVX-512, for AVX2 and for the plain target, and the best one is chosen at run time.
//!
//! # Which seeds
//!
//! Any two different seeds give unrelated data, also seeds that are counted up or spread with a constant. The seed is
//! scrambled before the streams' states are drawn from it: without that, seeds that differ by SplitMix64's own
//! increment would share streams, and buffers written one after another would repeat each other's numbers.

use crate::constants::FILL_LANES as LANES;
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

#[inline(always)]
fn fill(out: &mut [MaybeUninit<u8>], seed: u64, skip: usize) {
    let mut streams = Streams::new(seed);
    for _ in 0..skip / STEP {
        streams.step();
    }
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
    let mut steps = rest.chunks_exact_mut(STEP);
    for step in &mut steps {
        step.copy_from_slice(&bytes_of(streams.step()));
    }
    let tail = steps.into_remainder();
    if !tail.is_empty() {
        let n = tail.len();
        tail.copy_from_slice(&bytes_of(streams.step())[..n]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn fill_avx2(out: &mut [MaybeUninit<u8>], seed: u64, skip: usize) {
    fill(out, seed, skip)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512vl,avx512bw,avx512dq")]
fn fill_avx512(out: &mut [MaybeUninit<u8>], seed: u64, skip: usize) {
    fill(out, seed, skip)
}

/// Write the bytes `skip..skip + out.len()` of the stream of `seed`. Every byte of `out` is written.
pub(crate) fn fill_uninit(out: &mut [MaybeUninit<u8>], seed: u64, skip: usize) {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx512f")
            && is_x86_feature_detected!("avx512vl")
            && is_x86_feature_detected!("avx512bw")
            && is_x86_feature_detected!("avx512dq")
        {
            // SAFETY: the CPU has the features.
            return unsafe { fill_avx512(out, seed, skip) };
        }
        if is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU has the feature.
            return unsafe { fill_avx2(out, seed, skip) };
        }
    }
    fill(out, seed, skip)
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
    fill_uninit(as_uninit(buf), seed, 0);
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
        type Fill = fn(&mut [MaybeUninit<u8>], u64, usize);
        let mut versions: Vec<(&str, Fill)> = vec![("plain", |o, s, k| fill(o, s, k))];
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx2") {
                // SAFETY: checked just above.
                versions.push(("avx2", |o, s, k| unsafe { fill_avx2(o, s, k) }));
            }
            if is_x86_feature_detected!("avx512f")
                && is_x86_feature_detected!("avx512vl")
                && is_x86_feature_detected!("avx512bw")
                && is_x86_feature_detected!("avx512dq")
            {
                // SAFETY: checked just above.
                versions.push(("avx512", |o, s, k| unsafe { fill_avx512(o, s, k) }));
            }
        }
        for len in LENGTHS {
            let expected = made(len, 42);
            for (name, version) in &versions {
                // A byte that is not written keeps what was there: 0x00 in one buffer, 0xFF in the other.
                for before in [0x00, 0xFF] {
                    let mut v = vec![before; len];
                    version(as_uninit(&mut v), 42, 0);
                    assert!(v == expected, "{name}, {len} bytes over {before:#x}");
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
                fill_uninit(as_uninit(&mut v), 3, skip);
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
