// src/rolling_pool.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Rolling-pointer data pool for high-frequency small-object generation.
//!
//! # Problem
//!
//! `generate_data_simple()` always allocates a minimum of [`BLOCK_SIZE`] (1 MB)
//! internally, even when the caller only needs 64 bytes.  For workloads that
//! generate millions of small objects (images, JPEG thumbnails, KV values, etc.)
//! this means:
//!
//! - 16 MB of data generated to produce 1 MB of 64 KB objects → 16× waste
//! - One heap allocation + Rayon dispatch per call → high per-call overhead
//!
//! # Solution
//!
//! [`RollingPool`] fills one buffer of [`BLOCK_SIZE`] bytes, then
//! hands out zero-copy [`bytes::Bytes`] windows via [`bytes::Bytes::slice`].
//! Each window holds its own `Arc` reference into the backing allocation so
//! in-flight buffers remain valid after the pool is refilled.
//!
//! When the buffer is used up, the same one is overwritten with new data, unless a window of it is still alive: then the
//! pool takes another buffer. It is never zeroed in between.
//!
//! The buffer lies on a page boundary, and so does every window of a page (4 KiB) or more. Direct I/O (`O_DIRECT`) takes such
//! windows as they are, without a copy. Smaller windows follow each other without a gap.
//!
//! With a compression ratio above 1 every window is made for itself, at the start of the buffer. Cut from a block, a window
//! smaller than a page could be all zeros and the next might not compress at all. The deduplication ratio has no effect within
//! a buffer, which is a single block.
//!
//! For objects larger than [`BLOCK_SIZE`], the pool is bypassed and data is
//! generated on demand (the network/storage round-trip dominates anyway).
//!
//! # Performance
//!
//! | Object size | Before (generate_data_simple) | After (RollingPool) |
//! |-------------|------------------------------|---------------------|
//! | 64 KB       | ~105 MB/s (16× alloc waste)  | ~1.7 GB/s           |
//! | 1 MB        | ~1.77 GB/s                   | ~1.77 GB/s          |
//! | > 1 MB      | ~8–15 GB/s                   | ~8–15 GB/s          |
//!
//! # Thread safety
//!
//! [`RollingPool`] is `!Send` by design — it is meant to be held in a
//! [`std::cell::RefCell`] inside a `thread_local!` so each OS thread has its
//! own independent pool with no synchronization overhead.
//!
//! # Example
//! ```rust
//! use dgen_data::RollingPool;
//!
//! // Create a pool for incompressible, non-deduplicated data
//! let mut pool = RollingPool::new(1, 1);
//!
//! // Hand out many small zero-copy slices
//! for _ in 0..16384 {
//!     let buf: bytes::Bytes = pool.next_slice(64 * 1024);
//!     assert_eq!(buf.len(), 64 * 1024);
//!     // buf keeps the backing 1 MB allocation alive via Arc until dropped
//! }
//! ```

use bytes::Bytes;

use crate::constants::{BLOCK_SIZE, WINDOW_ALIGN};
use crate::fork::forks;
use crate::generator::{fill_block_piece, generate_call_entropy, generate_data_simple};
use std::mem::MaybeUninit;
use std::sync::Arc;

/// Memory of a page, on a page boundary
#[repr(C, align(4096))]
struct Page([u8; WINDOW_ALIGN]);

const _: () = assert!(align_of::<Page>() == WINDOW_ALIGN && size_of::<Page>() == WINDOW_ALIGN);

/// The buffer of a pool. Its first `written` bytes have data.
struct Block {
    pages: Box<[MaybeUninit<Page>]>,
    written: usize,
}

impl Block {
    /// With room for `size` bytes, not zeroed.
    fn new(size: usize) -> Self {
        Self {
            pages: Box::new_uninit_slice(size.div_ceil(WINDOW_ALIGN)),
            written: 0,
        }
    }

    fn room(&self) -> usize {
        self.pages.len() * WINDOW_ALIGN
    }

    /// Overwrite the beginning with `size` bytes of `seed` that compress by `compress`.
    fn write(&mut self, size: usize, compress: usize, seed: u64) {
        assert!(size <= self.room());
        // SAFETY: the pages are arrays of bytes, one after another without gaps, and `&mut self` is exclusive.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.pages.as_mut_ptr().cast::<MaybeUninit<u8>>(), size)
        };
        fill_block_piece(bytes, size, 0, 0, compress, seed, false);
        self.written = size;
    }
}

/// What the windows hold on to
struct Window(Arc<Block>);

impl AsRef<[u8]> for Window {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: `write` has written so many bytes, and nobody writes while a window has the block.
        unsafe { std::slice::from_raw_parts(self.0.pages.as_ptr().cast(), self.0.written) }
    }
}

/// High-frequency small-object data pool with a rolling pointer.
///
/// See the [module documentation](self) for design rationale and performance notes.
pub struct RollingPool {
    // The current 1 MB buffer. The windows count on it too.
    block: Arc<Block>,
    // All of it, for the windows to be cut from.
    data: Bytes,
    // Byte cursor: next slice starts here.
    position: usize,
    // Seed of the next fill. Counted up: the generator scrambles seeds, so neighbours share nothing.
    seed: u64,
    // Generation parameters — a change triggers a refill.
    dedup: usize,
    compress: usize,
    // The value of `forks` when `data` and `seed` were made.
    forks: u64,
}

impl RollingPool {
    /// Create a new pool.
    ///
    /// The first 1 MB buffer is generated immediately so the first call to
    /// [`next_slice`](RollingPool::next_slice) is always fast.
    ///
    /// # Parameters
    /// - `dedup`: Deduplication factor passed to `generate_data_simple` on each
    ///   refill.  `1` = no deduplication.
    /// - `compress`: Compression factor.  `1` = incompressible.
    pub fn new(dedup: usize, compress: usize) -> Self {
        let mut pool = Self {
            block: Arc::new(Block::new(BLOCK_SIZE)),
            data: Bytes::new(),
            position: 0,
            seed: generate_call_entropy(),
            dedup: dedup.max(1),
            compress: compress.max(1),
            forks: forks(),
        };
        pool.refill();
        pool
    }

    /// Return a zero-copy `Bytes` window of exactly `size` bytes.
    ///
    /// - For `size <= BLOCK_SIZE`: advances the internal cursor and returns a
    ///   `Bytes::slice()` (Arc increment only, no copy, no allocation).
    ///   Refills the 1 MB backing buffer when the remaining bytes are
    ///   insufficient.
    /// - For `size > BLOCK_SIZE`: bypasses the pool entirely and generates a
    ///   fresh buffer of exactly `size` bytes.
    ///
    /// # Panics
    /// Panics if `size == 0`.
    pub fn next_slice(&mut self, size: usize) -> Bytes {
        assert!(size > 0, "next_slice: size must be > 0");

        // A forked process must not hand out what its parent does too.
        let forks = forks();
        if self.forks != forks {
            self.forks = forks;
            self.seed = generate_call_entropy();
            self.refill();
        }

        // Large object fast path — pool not used.
        if size > BLOCK_SIZE {
            let mut buf = generate_data_simple(size, self.dedup, self.compress);
            buf.truncate(size);
            return buf.into_bytes();
        }

        if self.compress > 1 {
            return self.overwrite(size);
        }

        // A window of a page or more starts on a page.
        let next = |position: usize| {
            if size >= WINDOW_ALIGN {
                position.next_multiple_of(WINDOW_ALIGN)
            } else {
                position
            }
        };

        // Refill if current pool doesn't have enough bytes left.
        if next(self.position) + size > self.data.len() {
            self.refill();
        }

        let start = next(self.position);
        let end = start + size;
        self.position = end;

        // Zero-copy: Bytes::slice() increments the Arc refcount and records
        // the byte range.  No heap allocation, no memcpy.
        self.data.slice(start..end)
    }

    /// Change the deduplication and compression parameters.
    ///
    /// If either value changes, the current buffer is discarded and a fresh
    /// one is generated with the new parameters.  If both values are unchanged
    /// this is a no-op.
    pub fn reconfigure(&mut self, dedup: usize, compress: usize) {
        let d = dedup.max(1);
        let c = compress.max(1);
        if self.dedup != d || self.compress != c {
            self.dedup = d;
            self.compress = c;
            self.refill();
        }
    }

    /// Current deduplication factor.
    pub fn dedup(&self) -> usize {
        self.dedup
    }

    /// Current compression factor.
    pub fn compress(&self) -> usize {
        self.compress
    }

    /// Bytes remaining in the current pool before the next refill.
    ///
    /// 0 with a compression ratio above 1: then every window is made when it is asked for.
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    fn refill(&mut self) {
        // With compression every window is made for itself.
        self.data = Bytes::new();
        self.position = 0;
        if self.compress == 1 {
            self.data = self.overwrite(BLOCK_SIZE);
        }
    }

    /// New data in the buffer, or in another one if a window of this one is still alive.
    fn overwrite(&mut self, size: usize) -> Bytes {
        // Ours goes first, or the buffer would still be in use.
        self.data = Bytes::new();
        // Nor one much larger than the window, which would keep all of it alive.
        let largest = 2 * size.next_multiple_of(WINDOW_ALIGN);
        let fits = |block: &mut Block| (size..=largest).contains(&block.room());
        if !Arc::get_mut(&mut self.block).is_some_and(fits) {
            self.block = Arc::new(Block::new(size));
        }
        let block = Arc::get_mut(&mut self.block).expect("nobody else has it");
        block.write(size, self.compress, self.seed);
        self.seed = self.seed.wrapping_add(1);
        Bytes::from_owner(Window(Arc::clone(&self.block)))
    }
}

// =============================================================================
// Unit tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ── Correctness ───────────────────────────────────────────────────────────

    #[test]
    fn windows_of_a_page_or_more_start_on_a_page_and_never_repeat_one() {
        let mut pool = RollingPool::new(1, 1);
        let mut seen = std::collections::HashSet::new();
        for size in [WINDOW_ALIGN, 5000, 128 << 10, 700_000, BLOCK_SIZE] {
            for _ in 0..40 {
                pool.next_slice(100); // the cursor is off the page boundary
                let window = pool.next_slice(size);
                assert_eq!(window.len(), size);
                assert_eq!(window.as_ptr() as usize % WINDOW_ALIGN, 0, "{size} bytes");
                for page in window.as_chunks::<WINDOW_ALIGN>().0 {
                    assert!(seen.insert(page[..16].to_vec()), "{size} bytes");
                }
            }
        }
    }

    /// Storage that compresses or deduplicates sees each object for itself.
    #[test]
    fn every_window_has_its_own_share_of_zeros() {
        for compress in [2, 4] {
            let mut pool = RollingPool::new(1, compress);
            let mut seen = std::collections::HashSet::new();
            let mut held = Vec::new();
            for size in [1000, WINDOW_ALIGN, 64 << 10, 600_000, BLOCK_SIZE] {
                for n in 0..20 {
                    let window = pool.next_slice(size);
                    assert_eq!(window.len(), size);
                    assert_eq!(window.as_ptr() as usize % WINDOW_ALIGN, 0);
                    let zeros = window.iter().filter(|b| **b == 0).count() as f64 / size as f64;
                    // One random byte in 256 is a zero too.
                    let expected = 1.0 - (1.0 - 1.0 / 256.0) / compress as f64;
                    assert!(
                        (zeros - expected).abs() < 0.03,
                        "{size}, {compress}:1: {zeros:.2}"
                    );
                    assert!(seen.insert(window[..16].to_vec()), "the same data twice");
                    if n % 2 == 0 {
                        held.push((window.clone(), window.to_vec()));
                    }
                }
            }
            assert!(held.iter().all(|(window, content)| window == content));
        }
        assert_eq!(RollingPool::new(1, 2).next_slice(1).len(), 1);
    }

    #[test]
    fn a_small_window_does_not_keep_a_large_buffer_alive() {
        let mut pool = RollingPool::new(1, 2);
        drop(pool.next_slice(BLOCK_SIZE));
        let _held = pool.next_slice(100);
        assert_eq!(pool.block.room(), WINDOW_ALIGN);
    }

    #[test]
    fn the_buffer_is_used_again_but_not_while_a_window_is_alive() {
        let mut pool = RollingPool::new(1, 1);
        let first = pool.next_slice(BLOCK_SIZE);
        let (address, content) = (first.as_ptr(), first.to_vec());
        let second = pool.next_slice(BLOCK_SIZE);
        assert_ne!(second.as_ptr(), address);
        assert!(first == content, "a window in use was overwritten");
        let address = second.as_ptr();
        drop(second);
        let third = pool.next_slice(BLOCK_SIZE);
        assert_eq!(third.as_ptr(), address);
        assert_ne!(first, third);
    }

    #[test]
    fn test_exact_size_returned() {
        let mut pool = RollingPool::new(1, 1);
        for size in [1, 64, 512, 4096, 65536, BLOCK_SIZE] {
            let b = pool.next_slice(size);
            assert_eq!(b.len(), size, "expected {} bytes, got {}", size, b.len());
        }
    }

    #[test]
    fn test_data_is_not_all_zeros() {
        let mut pool = RollingPool::new(1, 1);
        let b = pool.next_slice(4096);
        assert_ne!(&b[..], &vec![0u8; 4096][..]);
    }

    #[test]
    fn test_cursor_advances_zero_copy() {
        let mut pool = RollingPool::new(1, 1);
        let b1 = pool.next_slice(64);
        let b2 = pool.next_slice(64);
        // Both slices point into the same 1 MB backing allocation.
        // b2 starts exactly 64 bytes after b1.
        let ptr1 = b1.as_ptr() as usize;
        let ptr2 = b2.as_ptr() as usize;
        assert_eq!(ptr2, ptr1 + 64, "cursor did not advance by 64");
    }

    #[test]
    fn test_consecutive_slices_differ() {
        let mut pool = RollingPool::new(1, 1);
        let b1 = pool.next_slice(64);
        let b2 = pool.next_slice(64);
        assert_ne!(
            &b1[..],
            &b2[..],
            "consecutive slices must contain different bytes"
        );
    }

    #[test]
    fn test_pool_refill_on_exhaustion() {
        let mut pool = RollingPool::new(1, 1);
        // Exhaust BLOCK_SIZE / 1024 requests of 1024 bytes each, then one more.
        let chunk = 1024;
        let count = BLOCK_SIZE / chunk + 1;
        for i in 0..count {
            let b = pool.next_slice(chunk);
            assert_eq!(b.len(), chunk, "iteration {} returned wrong size", i);
        }
    }

    #[test]
    fn test_refill_boundary_alignment() {
        // A size that does NOT evenly divide BLOCK_SIZE (65537 bytes).
        let mut pool = RollingPool::new(1, 1);
        let size = 65537;
        let count = BLOCK_SIZE / size + 4;
        for i in 0..count {
            let b = pool.next_slice(size);
            assert_eq!(b.len(), size, "iteration {} returned wrong size", i);
        }
    }

    #[test]
    fn test_large_object_bypasses_pool() {
        let mut pool = RollingPool::new(1, 1);
        let size = BLOCK_SIZE + 1;
        let b = pool.next_slice(size);
        assert_eq!(b.len(), size);
    }

    #[test]
    fn test_reconfigure_triggers_refill() {
        let mut pool = RollingPool::new(1, 1);
        let pos_before = pool.position;
        pool.reconfigure(2, 1); // change dedup → refill
        assert_eq!(pool.position, 0, "position should reset to 0 after refill");
        let _ = pos_before; // accessed before reconfigure
    }

    #[test]
    fn test_reconfigure_noop_when_unchanged() {
        let mut pool = RollingPool::new(1, 1);
        pool.next_slice(64); // advance cursor
        let pos = pool.position;
        pool.reconfigure(1, 1); // no change
        assert_eq!(
            pool.position, pos,
            "no-op reconfigure must not reset cursor"
        );
    }

    #[test]
    fn test_remaining_decrements() {
        let mut pool = RollingPool::new(1, 1);
        let rem0 = pool.remaining();
        pool.next_slice(1024);
        assert_eq!(pool.remaining(), rem0 - 1024);
    }

    #[test]
    fn test_in_flight_slices_survive_refill() {
        let mut pool = RollingPool::new(1, 1);
        // Grab a slice, exhaust the pool, check the first slice is still valid.
        let b = pool.next_slice(64);
        let expected: Vec<u8> = b.to_vec();
        // Exhaust so the pool refills on the next call.
        for _ in 0..(BLOCK_SIZE / 64 + 1) {
            let _ = pool.next_slice(64);
        }
        // b still valid — its Arc ref keeps the old backing allocation alive.
        assert_eq!(&b[..], &expected[..]);
    }
}
