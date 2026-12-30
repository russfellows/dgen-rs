// src/constants.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

/// Default block size for data generation (1 MiB)
/// Smaller blocks provide better parallelization efficiency by distributing
/// work more evenly across cores. Optimal for throughput: 256 KB - 1 MB.
pub const BLOCK_SIZE: usize = 1024 * 1024;

/// Minimum size for data generation (one block)
pub const MIN_SIZE: usize = BLOCK_SIZE;

/// Maximum back-reference distance for compression (1 KiB)
/// Keeps compression patterns local for realistic compressor behavior
pub const MAX_BACK_REF_DISTANCE: usize = 1024;

/// Minimum run length for back-references (64 bytes)
pub const MIN_RUN_LENGTH: usize = 64;

/// Maximum run length for back-references (256 bytes)
pub const MAX_RUN_LENGTH: usize = 256;

/// From this many bytes in one call on, several threads share the work (if the caller allows more than one). Below it the
/// calling thread is done sooner than the others are awake: it makes tens of gigabytes a second. Waking a pool for
/// every object costs far more CPU time than the data, above all when many threads generate at once.
pub const PARALLEL_MIN_BYTES: usize = 32 * 1024 * 1024;

/// Independent random streams that [`fill_random`](crate::fill_random) runs side by side: the 64-bit numbers in one 512-bit
/// vector.
pub const FILL_LANES: usize = 8;

/// Windows of [`RollingPool`](crate::RollingPool) of at least this size lie on such a boundary: a page, as direct I/O wants it.
pub const WINDOW_ALIGN: usize = 4096;

/// Data with a compression ratio above 1 has that ratio in every piece of this size: some random bytes, then zeros.
pub const COMPRESSION_PIECE: usize = 4096;

/// The library's own threads are at most so many, in all processes that use it together, unless DGEN_THREADS or
/// RAYON_NUM_THREADS says otherwise. Measured with 32 MiB to
/// 1 GiB on machines with 96 and with 576 CPUs: 32 are the best on the one and close to it on the other, and a thread for each
/// CPU is two to five times slower.
pub const POOL_THREADS_MAX: usize = 32;

/// Each process has at least so many, however many there are. (16 processes with 2 threads each made 685 GB/s on the machine with
/// 576 CPUs; with 16 each, 218.)
pub const POOL_THREADS_MIN: usize = 2;

/// How often a process looks how many others there are
pub const POOL_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// A process that made no large call for so long does not count for the others
pub const POOL_ACTIVE: std::time::Duration = std::time::Duration::from_secs(3);

/// Threads that the system refused are not asked for again so soon
pub const POOL_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// The kernel's large pages. Large new buffers ask for them.
pub const HUGE_PAGE_BYTES: usize = 2 * 1024 * 1024;

/// Data goes past the caches if one call writes more than so many times one level 3 cache, ...
pub const STREAM_ABOVE_ONE_CACHE: usize = 3;

/// ... or all processes together write more than so many times all of them.
pub const STREAM_ABOVE_ALL_CACHES: usize = 2;
