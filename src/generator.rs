// src/generator.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! High-performance data generation with controllable deduplication and compression
//!
//! Ported from s3dlio/src/data_gen_alt.rs with NUMA optimizations

use rand::RngCore;
use rayon::prelude::*;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::cache;
use crate::constants::*;
use crate::fill::{as_uninit, fill_compressible, fill_uninit, scramble};
use crate::fork::forks;
use std::mem::MaybeUninit;

#[cfg(feature = "numa")]
use crate::numa::NumaTopology;

#[cfg(feature = "numa")]
use hwlocality::{
    memory::binding::{MemoryBindingFlags, MemoryBindingPolicy},
    Topology,
};

/// ZERO-COPY buffer abstraction for UMA and NUMA allocations
///
/// CRITICAL: This type NEVER copies data - it holds the actual memory and provides
/// mutable slices for zero-copy operations. Python bindings access this memory
/// directly via raw pointers.
#[cfg(feature = "numa")]
pub enum DataBuffer {
    /// UMA allocation using `Vec<u8>` (fast path, 43-50 GB/s)
    /// Python accesses via Vec's raw pointer
    Uma(Vec<u8>),
    /// NUMA allocation using hwlocality Bytes (target: 1,200-1,400 GB/s)
    /// Python accesses via Bytes' raw pointer - ZERO COPY to Python!
    /// Stores (Topology, Bytes, actual_size) to keep Topology alive
    Numa((Topology, hwlocality::memory::binding::Bytes<'static>, usize)),
}

#[cfg(feature = "numa")]
impl DataBuffer {
    /// Get mutable slice for data generation (zero-copy)
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            DataBuffer::Uma(vec) => vec.as_mut_slice(),
            DataBuffer::Numa((_, bytes, _)) => {
                // SAFETY: We've allocated this buffer and will initialize it
                unsafe {
                    std::slice::from_raw_parts_mut(bytes.as_mut_ptr() as *mut u8, bytes.len())
                }
            }
        }
    }

    /// Get immutable slice view (zero-copy)
    pub fn as_slice(&self) -> &[u8] {
        match self {
            DataBuffer::Uma(vec) => vec.as_slice(),
            DataBuffer::Numa((_, bytes, size)) => {
                // SAFETY: Buffer has been fully initialized
                unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const u8, *size) }
            }
        }
    }

    /// Get raw pointer for zero-copy Python access
    pub fn as_ptr(&self) -> *const u8 {
        match self {
            DataBuffer::Uma(vec) => vec.as_ptr(),
            DataBuffer::Numa((_, bytes, _)) => bytes.as_ptr() as *const u8,
        }
    }

    /// Get mutable raw pointer for zero-copy Python access
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            DataBuffer::Uma(vec) => vec.as_mut_ptr(),
            DataBuffer::Numa((_, bytes, _)) => bytes.as_mut_ptr() as *mut u8,
        }
    }

    /// Get length (actual data size, not allocated size)
    pub fn len(&self) -> usize {
        match self {
            DataBuffer::Uma(vec) => vec.len(),
            DataBuffer::Numa((_, _, size)) => *size,
        }
    }

    /// Check if buffer is empty
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Truncate to requested size (modifies metadata only, NO COPY)
    pub fn truncate(&mut self, size: usize) {
        match self {
            DataBuffer::Uma(vec) => vec.truncate(size),
            DataBuffer::Numa((_, bytes, actual_size)) => {
                *actual_size = size.min(bytes.len());
            }
        }
    }

    /// Convert to bytes::Bytes for Python API (ZERO-COPY for UMA, minimal copy for NUMA)
    ///
    /// For UMA: Uses `Bytes::from(Vec<u8>)` which is cheap (just wraps the allocation)
    /// For NUMA: Must copy to bytes::Bytes since hwlocality::Bytes can't be converted directly
    ///          Alternative: Keep as DataBuffer and implement Python buffer protocol directly
    pub fn into_bytes(self) -> bytes::Bytes {
        match self {
            DataBuffer::Uma(vec) => bytes::Bytes::from(vec),
            DataBuffer::Numa((_, hwloc_bytes, size)) => {
                // Convert NUMA-allocated memory to bytes::Bytes
                // Unfortunately this requires a copy since bytes::Bytes needs owned data
                let slice =
                    unsafe { std::slice::from_raw_parts(hwloc_bytes.as_ptr() as *const u8, size) };
                bytes::Bytes::copy_from_slice(slice)
            }
        }
    }
}

#[cfg(not(feature = "numa"))]
pub enum DataBuffer {
    Uma(Vec<u8>),
}

#[cfg(not(feature = "numa"))]
impl DataBuffer {
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            DataBuffer::Uma(vec) => vec.as_mut_slice(),
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            DataBuffer::Uma(vec) => vec.as_slice(),
        }
    }

    pub fn as_ptr(&self) -> *const u8 {
        match self {
            DataBuffer::Uma(vec) => vec.as_ptr(),
        }
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            DataBuffer::Uma(vec) => vec.as_mut_ptr(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            DataBuffer::Uma(vec) => vec.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn truncate(&mut self, size: usize) {
        match self {
            DataBuffer::Uma(vec) => vec.truncate(size),
        }
    }

    /// Convert to bytes::Bytes (ZERO-COPY: wraps the Vec without copying)
    pub fn into_bytes(self) -> bytes::Bytes {
        match self {
            DataBuffer::Uma(vec) => bytes::Bytes::from(vec),
        }
    }
}

/// Allocate NUMA-aware buffer on specific node
///
/// # Returns
/// - Ok((Topology, Bytes, size)) on successful NUMA allocation
/// - Err(String) on failure (caller should fall back to UMA)
#[cfg(feature = "numa")]
fn allocate_numa_buffer(
    size: usize,
    node_id: usize,
) -> Result<(Topology, hwlocality::memory::binding::Bytes<'static>, usize), String> {
    use hwlocality::object::types::ObjectType;

    // Create topology
    let topology =
        Topology::new().map_err(|e| format!("Failed to create hwloc topology: {}", e))?;

    // Find NUMA node
    let numa_nodes: Vec<_> = topology.objects_with_type(ObjectType::NUMANode).collect();

    if numa_nodes.is_empty() {
        return Err("No NUMA nodes found in topology".to_string());
    }

    // Get the NUMA node by OS index
    let node = numa_nodes
        .iter()
        .find(|n| n.os_index() == Some(node_id))
        .ok_or_else(|| {
            format!(
                "NUMA node {} not found (available: {:?})",
                node_id,
                numa_nodes
                    .iter()
                    .filter_map(|n| n.os_index())
                    .collect::<Vec<_>>()
            )
        })?;

    // Get nodeset for this NUMA node
    let nodeset = node
        .nodeset()
        .ok_or_else(|| format!("NUMA node {} has no nodeset", node_id))?;

    tracing::debug!(
        "Allocating {} bytes on NUMA node {} with nodeset {:?}",
        size,
        node_id,
        nodeset
    );

    // Allocate memory bound to this NUMA node
    // Using ASSUME_SINGLE_THREAD flag for maximum portability
    let bytes = topology
        .binding_allocate_memory(
            size,
            nodeset,
            MemoryBindingPolicy::Bind,
            MemoryBindingFlags::ASSUME_SINGLE_THREAD,
        )
        .map_err(|e| format!("Failed to allocate NUMA memory: {}", e))?;

    // SAFETY: We need to extend the lifetime to 'static because we're storing
    // both Topology and Bytes together, and Bytes' lifetime is tied to Topology.
    // This is safe because we keep Topology alive as long as Bytes exists.
    let bytes_static = unsafe {
        std::mem::transmute::<
            hwlocality::memory::binding::Bytes<'_>,
            hwlocality::memory::binding::Bytes<'static>,
        >(bytes)
    };

    Ok((topology, bytes_static, size))
}

/// Data generation algorithm
///
/// Only `Parallel` (Rayon-based Xoshiro256++) is supported.  Kept as an enum
/// for potential future extension; use the default `Parallel` variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum GenerationMethod {
    /// Rayon-parallel Xoshiro256++ with controllable dedup and compression (default).
    #[default]
    Parallel,
}

/// NUMA optimization mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NumaMode {
    /// Auto-detect: enable NUMA optimizations only on multi-node systems
    #[default]
    Auto,
    /// Force NUMA: enable optimizations even on UMA systems (for testing)
    Force,
    /// Disable: never use NUMA optimizations (default for cloud/VM)
    Disabled,
}

/// Configuration for data generation
#[derive(Debug, Clone)]
pub struct GeneratorConfig {
    /// Total size in bytes
    pub size: usize,
    /// Deduplication factor (1 = no dedup, N = N:1 logical:physical ratio)
    pub dedup_factor: usize,
    /// Compression factor (1 = incompressible, N = N:1 logical:physical ratio)
    pub compress_factor: usize,
    /// NUMA optimization mode (Auto, Force, or Disabled)
    pub numa_mode: NumaMode,
    /// Maximum number of threads to use (None = use all available cores)
    pub max_threads: Option<usize>,
    /// Pin to specific NUMA node (None = use all nodes, Some(n) = pin to node n)
    /// When set, only uses cores from this NUMA node and limits threads accordingly
    pub numa_node: Option<usize>,
    /// Internal block size for parallelization (None = use BLOCK_SIZE constant)
    /// Larger blocks (16-32 MB) improve throughput by amortizing Rayon overhead
    /// but use more memory. Must be at least 1 MB and at most 32 MB.
    pub block_size: Option<usize>,
    /// Random seed for reproducible data generation (None = use time + urandom)
    /// When set, generates identical data for the same seed value
    pub seed: Option<u64>,
}

impl Default for GeneratorConfig {
    fn default() -> Self {
        Self {
            size: BLOCK_SIZE,
            dedup_factor: 1,
            compress_factor: 1,
            numa_mode: NumaMode::Auto,
            max_threads: None, // Use all available cores
            seed: None,        // Use time + urandom
            numa_node: None,   // Use all NUMA nodes
            block_size: None,  // Use BLOCK_SIZE constant (1 MB)
        }
    }
}

/// Simple API: Generate data with default config
///
/// # Parameters
/// - `size`: Total bytes to generate
/// - `dedup`: Deduplication factor (1 = no dedup, N = N:1 ratio)
/// - `compress`: Compression factor (1 = incompressible, N = N:1 ratio)
///
/// # Example
/// ```rust
/// use dgen_data::generate_data_simple;
///
/// // Generate 100 MiB incompressible data with no deduplication
/// let data = generate_data_simple(100 * 1024 * 1024, 1, 1);
/// assert_eq!(data.len(), 100 * 1024 * 1024);
/// ```
pub fn generate_data_simple(size: usize, dedup: usize, compress: usize) -> DataBuffer {
    let config = GeneratorConfig {
        size,
        dedup_factor: dedup.max(1),
        compress_factor: compress.max(1),
        numa_mode: NumaMode::Auto,
        max_threads: None,
        numa_node: None,
        block_size: None,
        seed: None,
    };
    generate_data(config)
}

/// Generate data with full configuration (ZERO-COPY - returns DataBuffer)
///
/// # Algorithm
/// 1. Fill blocks with Xoshiro256++ keystream (high entropy baseline)
/// 2. Add local back-references for compression
/// 3. Use round-robin deduplication across unique blocks
/// 4. Parallel generation via rayon (NUMA-aware if enabled)
///
/// # Performance
/// - 5-15 GB/s per core with incompressible data
/// - 1-4 GB/s with compression enabled (depends on compress factor)
/// - Near-linear scaling with CPU cores
///
/// # Returns
/// DataBuffer that holds the generated data without copying:
/// - UMA: `Vec<u8>` wrapper
/// - NUMA: hwlocality Bytes wrapper (when numa_node is specified)
///
/// Python accesses this memory directly via buffer protocol - ZERO COPY!
pub fn generate_data(config: GeneratorConfig) -> DataBuffer {
    // Validate and get effective block size (default 4 MB, max 32 MB)
    let block_size = config
        .block_size
        .map(|bs| bs.clamp(1024 * 1024, 32 * 1024 * 1024)) // 1 MB min, 32 MB max
        .unwrap_or(BLOCK_SIZE);

    tracing::info!(
        "Starting data generation: size={}, dedup={}, compress={}, block_size={}",
        config.size,
        config.dedup_factor,
        config.compress_factor,
        block_size
    );

    // Keep the original requested size for final truncation.
    //
    // For sub-block objects (requested_size < block_size) we must NOT expand
    // to a full block, because fill_block() places compressible zeros at the
    // END of the buffer — and we truncate from the end.  Expanding to 1 MiB
    // and then truncating to, say, 32 KiB would throw away ALL the zeros,
    // leaving the caller with incompressible data no matter what compress_factor
    // was requested.
    //
    // Minimum granularity is 512 bytes: the fraction (compress-1)/compress of
    // 512 bytes is at least 1 byte for compress>=2, giving meaningful results.
    // Objects smaller than 512 bytes are generated at 512 bytes and truncated.
    const MIN_BLOCK: usize = 512;
    let requested_size = config.size;
    let size = if requested_size < block_size {
        // Sub-block object: use actual object size (clamped to MIN_BLOCK) as
        // the internal "block", so compression ratio applies to visible bytes.
        requested_size.max(MIN_BLOCK)
    } else {
        requested_size // multi-block: no expansion needed, div_ceil handles partial last block
    };
    let nblocks = size.div_ceil(block_size);

    let dedup_factor = config.dedup_factor.max(1);
    let unique_blocks = if dedup_factor > 1 {
        ((nblocks as f64) / (dedup_factor as f64)).round().max(1.0) as usize
    } else {
        nblocks
    };

    tracing::debug!(
        "Generating: size={}, blocks={}, dedup={}, unique_blocks={}, compress={}",
        size,
        nblocks,
        dedup_factor,
        unique_blocks,
        config.compress_factor
    );

    let compress_factor = config.compress_factor.max(1);
    let effective_block_size = if size < block_size { size } else { block_size };

    // Per-call entropy for RNG seeding — honour config.seed when provided
    let call_entropy = config.seed.unwrap_or_else(generate_call_entropy);

    // Allocate buffer (NUMA-aware if numa_node is specified).
    // The last block is as short as the object needs.
    let total_size = size;
    tracing::debug!(
        "Allocating {} bytes ({} blocks of {} B each)",
        total_size,
        nblocks,
        effective_block_size
    );

    let block = |(i, chunk): (usize, &mut [MaybeUninit<u8>])| {
        let (ub, len) = (i % unique_blocks, chunk.len());
        fill_block_piece(chunk, len, 0, ub, compress_factor, call_entropy, false);
    };

    // Little data, for no node in particular: the calling thread does it, with or without NUMA support. It is done sooner
    // than a pool could be started.
    if config.numa_node.is_none()
        && (total_size < PARALLEL_MIN_BYTES || config.max_threads == Some(1))
    {
        let mut data = fresh_blocks(total_size, effective_block_size, false, block);
        data.truncate(requested_size);
        return DataBuffer::Uma(data);
    }

    // CRITICAL: UMA fast path - always use Vec<u8> when numa_node is None
    // This preserves 43-50 GB/s performance on UMA systems
    #[cfg(feature = "numa")]
    let mut data_buffer = if let Some(node_id) = config.numa_node {
        tracing::info!("Attempting NUMA allocation on node {}", node_id);
        match allocate_numa_buffer(total_size, node_id) {
            Ok(buffer) => {
                tracing::info!(
                    "Successfully allocated {} bytes on NUMA node {}",
                    total_size,
                    node_id
                );
                DataBuffer::Numa(buffer)
            }
            Err(e) => {
                tracing::warn!("NUMA allocation failed: {}, falling back to UMA", e);
                DataBuffer::Uma(vec![0u8; total_size])
            }
        }
    } else {
        DataBuffer::Uma(vec![0u8; total_size])
    };

    // NUMA optimization check
    #[cfg(feature = "numa")]
    let numa_topology = if config.numa_mode != NumaMode::Disabled {
        NumaTopology::detect().ok()
    } else {
        None
    };

    // Adjust thread count if pinning to specific NUMA node
    #[cfg(feature = "numa")]
    let num_threads = if let Some(node_id) = config.numa_node {
        if let Some(ref topology) = numa_topology {
            if let Some(node) = topology.nodes.iter().find(|n| n.node_id == node_id) {
                // Limit threads to cores available on this NUMA node
                let node_cores = node.cpus.len();
                let requested_threads = config.max_threads.unwrap_or(node_cores);
                let threads = requested_threads.min(node_cores);
                tracing::info!(
                    "Pinning to NUMA node {}: using {} threads ({} cores available)",
                    node_id,
                    threads,
                    node_cores
                );
                threads
            } else {
                tracing::warn!(
                    "NUMA node {} not found, using default thread count",
                    node_id
                );
                config.max_threads.unwrap_or_else(get_affinity_cpu_count)
            }
        } else {
            tracing::warn!("NUMA topology not available, falling back to CPU affinity mask");
            // CRITICAL: When numa_node is specified but topology unavailable,
            // respect the process's CPU affinity mask (set by Python multiprocessing)
            config.max_threads.unwrap_or_else(get_affinity_cpu_count)
        }
    } else {
        // No specific NUMA node, use all cores
        config.max_threads.unwrap_or_else(num_cpus::get)
    };

    #[cfg(not(feature = "numa"))]
    let num_threads = config.max_threads.unwrap_or_else(num_cpus::get);

    tracing::info!("Using {} threads for parallel generation", num_threads);

    #[cfg(feature = "numa")]
    let should_optimize_numa = if let Some(ref topology) = numa_topology {
        let optimize = match config.numa_mode {
            NumaMode::Auto => topology.num_nodes > 1,
            NumaMode::Force => true,
            NumaMode::Disabled => false,
        };

        if optimize {
            tracing::info!(
                "NUMA optimization enabled: {} nodes detected",
                topology.num_nodes
            );
        } else {
            tracing::debug!(
                "NUMA optimization not needed: {} nodes detected",
                topology.num_nodes
            );
        }
        optimize
    } else {
        false
    };

    tracing::debug!("Starting parallel generation with rayon");

    // Build thread pool with optional NUMA-aware thread pinning
    // Only pin threads on true NUMA systems (>1 node) - adds overhead on UMA
    #[cfg(all(feature = "numa", feature = "thread-pinning"))]
    let pool = if should_optimize_numa {
        if let Some(ref topology) = numa_topology {
            if topology.num_nodes > 1 {
                tracing::debug!(
                    "Configuring NUMA-aware thread pinning for {} nodes",
                    topology.num_nodes
                );

                // Build CPU affinity mapping (wrap in Arc for sharing across threads)
                let cpu_map = std::sync::Arc::new(build_cpu_affinity_map(
                    topology,
                    num_threads,
                    config.numa_node,
                ));

                rayon::ThreadPoolBuilder::new()
                    .num_threads(num_threads)
                    .spawn_handler(move |thread| {
                        let cpu_map = cpu_map.clone();
                        let mut b = std::thread::Builder::new();
                        if let Some(name) = thread.name() {
                            b = b.name(name.to_owned());
                        }
                        if let Some(stack_size) = thread.stack_size() {
                            b = b.stack_size(stack_size);
                        }

                        b.spawn(move || {
                            // Pin this thread to specific CPU cores
                            let thread_id = rayon::current_thread_index().unwrap_or(0);
                            if let Some(core_ids) = cpu_map.get(&thread_id) {
                                pin_thread_to_cores(core_ids);
                            }
                            thread.run()
                        })?;
                        Ok(())
                    })
                    .build()
                    .expect("Failed to create NUMA-aware thread pool")
            } else {
                tracing::debug!("Skipping thread pinning on UMA system (would add overhead)");
                rayon::ThreadPoolBuilder::new()
                    .num_threads(num_threads)
                    .build()
                    .expect("Failed to create thread pool")
            }
        } else {
            rayon::ThreadPoolBuilder::new()
                .num_threads(num_threads)
                .build()
                .expect("Failed to create thread pool")
        }
    } else {
        rayon::ThreadPoolBuilder::new()
            .num_threads(num_threads)
            .build()
            .expect("Failed to create thread pool")
    };

    // First-touch memory initialization for NUMA locality
    // Only beneficial on true NUMA systems (>1 node)
    // On UMA systems, this just adds overhead
    #[cfg(feature = "numa")]
    if should_optimize_numa {
        if let Some(ref topology) = numa_topology {
            if topology.num_nodes > 1 {
                tracing::debug!(
                    "Performing first-touch memory initialization for {} NUMA nodes",
                    topology.num_nodes
                );
                pool.install(|| {
                    let _data = data_buffer.as_mut_slice();
                    _data.par_chunks_mut(block_size).for_each(|chunk| {
                        // Touch each page to allocate it locally
                        // Linux allocates memory on the node of the thread that first writes to it
                        chunk[0] = 0;
                        if chunk.len() > 4096 {
                            chunk[chunk.len() - 1] = 0;
                        }
                    });
                });
            } else {
                tracing::trace!("Skipping first-touch on UMA system");
            }
        }
    }

    // NUMA path: use the custom thread-pinned pool built above.
    #[cfg(all(feature = "numa", feature = "thread-pinning"))]
    pool.install(|| {
        data_buffer
            .as_mut_slice()
            .par_chunks_mut(effective_block_size)
            .enumerate()
            .for_each(|(i, chunk)| {
                block((i, as_uninit(chunk)));
            });
    });

    // Without NUMA support: straight into fresh memory that is not zeroed first.
    #[cfg(not(all(feature = "numa", feature = "thread-pinning")))]
    let mut data_buffer = DataBuffer::Uma(fresh_blocks(
        total_size,
        effective_block_size,
        num_threads > 1 && total_size >= PARALLEL_MIN_BYTES,
        block,
    ));

    tracing::debug!(
        "Parallel generation complete, truncating to {} bytes (requested {})",
        requested_size,
        size
    );
    // Truncate to the *originally requested* size (metadata only, NO COPY!).
    // `size` may have been expanded to a full block; `requested_size` is what
    // the caller actually asked for.
    data_buffer.truncate(requested_size);

    // Return DataBuffer directly - Python accesses via raw pointer (ZERO COPY!)
    data_buffer
}

/// Ask the kernel to back this memory with large pages, where they fit in. New memory costs a page fault for each page, and most
/// of the time of a large buffer went there.
fn ask_for_large_pages(space: &mut [MaybeUninit<u8>]) {
    #[cfg(target_os = "linux")]
    {
        let before = space.as_ptr().align_offset(HUGE_PAGE_BYTES);
        let len = space.len().saturating_sub(before) / HUGE_PAGE_BYTES * HUGE_PAGE_BYTES;
        if len > 0 {
            let start = space[before..].as_mut_ptr();
            // SAFETY: the range lies in `space`, and the advice does not change what is in it. If the kernel refuses, small
            // pages do.
            unsafe { libc::madvise(start.cast(), len, libc::MADV_HUGEPAGE) };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = space;
}

/// `total` bytes of fresh memory, not zeroed first, that `block` writes in blocks of `block_size` (the last may be shorter): on
/// the calling thread, or on the pool of the library if `parallel`. `block` must write every byte it is given.
fn fresh_blocks(
    total: usize,
    block_size: usize,
    parallel: bool,
    block: impl Fn((usize, &mut [MaybeUninit<u8>])) + Send + Sync,
) -> Vec<u8> {
    let mut fresh = Vec::<u8>::with_capacity(total);
    let space = &mut fresh.spare_capacity_mut()[..total];
    if total >= PARALLEL_MIN_BYTES {
        ask_for_large_pages(space);
    }
    if parallel {
        global_pool().install(|| space.par_chunks_mut(block_size).enumerate().for_each(block));
    } else {
        space.chunks_mut(block_size).enumerate().for_each(block);
    }
    // SAFETY: the blocks cover all `total` bytes, and every byte of a block was written.
    unsafe { fresh.set_len(total) };
    fresh
}

/// Write one piece of a block: its bytes `offset..offset + out.len()`.
///
/// The block is `block_len` bytes long and compresses by `compress`, evenly in all its parts (see `fill_compressible`). The bytes
/// depend on the block's place, never on how the block is cut into pieces, and they are written straight into `out`: there is no
/// temporary block.
///
/// `ub` is the number of the unique block: blocks with the same number and `seed_base` are identical (deduplication). The seed
/// of the block is the scrambled `seed_base` plus `ub`, so objects with neighbouring seeds have no block in common.
///
/// `past_cache`: whether the data as a whole is too large for the caches (see `cache`).
pub(crate) fn fill_block_piece(
    out: &mut [MaybeUninit<u8>],
    block_len: usize,
    offset: usize,
    ub: usize,
    compress: usize,
    seed_base: u64,
    past_cache: bool,
) {
    debug_assert!(offset + out.len() <= block_len);
    let seed = scramble(seed_base).wrapping_add(ub as u64);
    if compress > 1 {
        fill_compressible(out, seed, offset, block_len, compress, past_cache);
    } else {
        fill_uninit(out, seed, offset, past_cache);
    }
}

/// Write a whole block that does not compress.
fn fill_block(out: &mut [u8], ub: usize, seed_base: u64) {
    let len = out.len();
    fill_block_piece(as_uninit(out), len, 0, ub, 1, seed_base, false);
}

/// Generate per-call entropy from time + urandom
pub(crate) fn generate_call_entropy() -> u64 {
    let time_entropy = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;

    let urandom_entropy: u64 = {
        let mut rng = rand::rng();
        rng.next_u64()
    };

    // Forked processes have the same `rng`, and may be here at the same time.
    let process = scramble(u64::from(std::process::id()));
    time_entropy.wrapping_add(urandom_entropy) ^ process
}

// =============================================================================
// Numeric distributions: uniform float32 generation + row normalization
//
// docs/DESIGN_NUMERIC_DISTRIBUTIONS.md — added for mlcommons/storage#625.
// These reuse the existing block-parallel Xoshiro256++ engine (fill_block)
// for the underlying random bits, with dedup/compress always off (those parameters have no meaning for a numeric distribution).
// =============================================================================

/// Run `f` in parallel over `buf`'s `chunk_size`-sized chunks (enumerated).
///
/// Honors `max_threads` by building a scoped thread pool only when the
/// caller explicitly requests a specific thread count; `None` uses the
/// library's own pool, like generate_data() without NUMA support.
fn with_parallel_chunks_mut<F>(buf: &mut [u8], chunk_size: usize, max_threads: Option<usize>, f: F)
where
    F: Fn(usize, &mut [u8]) + Sync,
{
    if let Some(n) = max_threads {
        if n > 0 {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .expect("failed to build thread pool for numeric-distribution call");
            pool.install(|| {
                buf.par_chunks_mut(chunk_size)
                    .enumerate()
                    .for_each(|(i, c)| f(i, c));
            });
            return;
        }
    }
    global_pool().install(|| {
        buf.par_chunks_mut(chunk_size)
            .enumerate()
            .for_each(|(i, c)| f(i, c));
    });
}

/// Fill `buf` (must be a multiple of 4 bytes) with uniformly-distributed
/// float32 values in `[low, high)`.
///
/// Two parallel passes over `buf`:
///   1. Raw-entropy fill using the existing block-parallel engine
///      (`fill_block` — no dedup/compress).
///   2. IEEE-754 bit-mask conversion: mask each 4-byte group to its 23
///      mantissa bits, OR in the exponent bits for `[1.0, 2.0)`, subtract
///      1.0 for `[0.0, 1.0)`, then scale/shift by `(high - low)` and `low`.
///      Uses 100% of the generated random bits — no entropy loss, no
///      rejection sampling.
///
/// # Panics
/// Panics if `buf.len()` is not a multiple of 4, or if `low >= high`.
pub fn fill_uniform_f32(buf: &mut [u8], low: f32, high: f32, config: &GeneratorConfig) {
    assert_eq!(
        buf.len() % 4,
        0,
        "fill_uniform_f32: buffer length must be a multiple of 4 (float32)"
    );
    assert!(low < high, "fill_uniform_f32: low must be < high");

    let call_entropy = config.seed.unwrap_or_else(generate_call_entropy);
    let block_size = config.block_size.unwrap_or(BLOCK_SIZE).max(4);
    let scale = high - low;

    let run = |buf: &mut [u8]| {
        // Pass 1: raw entropy, reusing the existing engine.
        buf.par_chunks_mut(block_size)
            .enumerate()
            .for_each(|(i, chunk)| fill_block(chunk, i, call_entropy));

        // Pass 2: bit-mask conversion to uniform [low, high). Byte-array
        // (from_ne_bytes/to_ne_bytes) round-trip, not raw pointer casts —
        // avoids any alignment assumptions about the caller-provided buffer.
        buf.par_chunks_mut(4).for_each(|quad| {
            let bits = u32::from_ne_bytes([quad[0], quad[1], quad[2], quad[3]]);
            let masked = (bits & 0x007F_FFFF) | 0x3F80_0000;
            let unit = f32::from_bits(masked) - 1.0; // [0.0, 1.0)
            let value = unit * scale + low;
            quad.copy_from_slice(&value.to_ne_bytes());
        });
    };

    if let Some(n) = config.max_threads {
        if n > 0 {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(n)
                .build()
                .expect("failed to build thread pool for fill_uniform_f32");
            pool.install(|| run(buf));
            return;
        }
    }
    global_pool().install(|| run(buf));
}

/// L2-normalize each `dim`-float32-wide row of `buf`, in place.
///
/// `buf.len()` must be an exact multiple of `dim * 4` (a whole number of
/// rows). Rows are processed independently and in parallel
/// (`par_chunks_mut` over `dim*4`-byte row chunks). A zero row (L2 norm of
/// exactly 0.0) is left unchanged rather than divided (which would produce
/// NaN) — matching the convention used by similar libraries (e.g.
/// scikit-learn's `normalize`).
///
/// # Panics
/// Panics if `dim == 0` or `buf.len()` is not a multiple of `dim * 4`.
pub fn normalize_rows_f32(buf: &mut [u8], dim: usize, max_threads: Option<usize>) {
    assert!(dim > 0, "normalize_rows_f32: dim must be > 0");
    let row_bytes = dim
        .checked_mul(4)
        .expect("normalize_rows_f32: dim * 4 overflow");
    assert_eq!(
        buf.len() % row_bytes,
        0,
        "normalize_rows_f32: buffer length must be a multiple of dim * 4"
    );

    let run = |row: &mut [u8]| {
        let mut sum_sq = 0f32;
        for quad in row.as_chunks::<4>().0 {
            let v = f32::from_ne_bytes([quad[0], quad[1], quad[2], quad[3]]);
            sum_sq += v * v;
        }
        if sum_sq > 0.0 {
            let norm = sum_sq.sqrt();
            for quad in row.as_chunks_mut::<4>().0 {
                let v = f32::from_ne_bytes([quad[0], quad[1], quad[2], quad[3]]);
                let normalized = v / norm;
                quad.copy_from_slice(&normalized.to_ne_bytes());
            }
        }
        // else: zero row -- left unchanged (norm=0 would divide by zero).
    };

    with_parallel_chunks_mut(buf, row_bytes, max_threads, |_i, row| run(row));
}

/// Fused generate + optional normalize — single buffer, avoids the
/// Python-visible round-trip and extra full-buffer pass that calling
/// [`fill_uniform_f32`] + [`normalize_rows_f32`] separately from Python
/// would incur.
///
/// # Panics
/// Panics if `dim == 0`, `low >= high`, or `rows * dim * 4` overflows.
pub fn generate_uniform_vectors_data(
    rows: usize,
    dim: usize,
    low: f32,
    high: f32,
    normalize: bool,
    config: &GeneratorConfig,
) -> DataBuffer {
    assert!(dim > 0, "generate_uniform_vectors_data: dim must be > 0");
    let total_elems = rows
        .checked_mul(dim)
        .expect("generate_uniform_vectors_data: rows * dim overflow");
    let total_bytes = total_elems
        .checked_mul(4)
        .expect("generate_uniform_vectors_data: rows * dim * 4 overflow");

    let mut data = DataBuffer::Uma(vec![0u8; total_bytes]);
    fill_uniform_f32(data.as_mut_slice(), low, high, config);
    if normalize {
        normalize_rows_f32(data.as_mut_slice(), dim, config.max_threads);
    }
    data
}

#[cfg(all(feature = "numa", feature = "thread-pinning"))]
use std::collections::HashMap;

/// Get CPU count from current process affinity mask
/// Falls back to num_cpus::get() if affinity cannot be determined
fn get_affinity_cpu_count() -> usize {
    #[cfg(target_os = "linux")]
    {
        // Try to read /proc/self/status to get Cpus_allowed_list
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if line.starts_with("Cpus_allowed_list:") {
                    if let Some(cpus) = line.split(':').nth(1) {
                        let cpus = cpus.trim();
                        let count = parse_cpu_list(cpus);
                        if count > 0 {
                            tracing::debug!("CPU affinity mask: {} CPUs ({})", count, cpus);
                            return count;
                        }
                    }
                }
            }
        }
    }

    // Fallback to system CPU count
    num_cpus::get()
}

/// Parse Linux CPU list (e.g., "0-23" or "0-11,24-35")
#[cfg(target_os = "linux")]
fn parse_cpu_list(cpu_list: &str) -> usize {
    let mut count = 0;
    for range in cpu_list.split(',') {
        let range = range.trim();
        if range.is_empty() {
            continue;
        }

        if let Some((start, end)) = range.split_once('-') {
            if let (Ok(s), Ok(e)) = (start.parse::<usize>(), end.parse::<usize>()) {
                count += (e - s) + 1;
            }
        } else if range.parse::<usize>().is_ok() {
            count += 1;
        }
    }
    count
}

/// Build CPU affinity map for thread pinning
#[cfg(all(feature = "numa", feature = "thread-pinning"))]
/// Build CPU affinity map for thread pinning
/// If numa_node is Some(n), only use cores from NUMA node n
/// If numa_node is None, distribute threads across all NUMA nodes
#[cfg(all(feature = "numa", feature = "thread-pinning"))]
fn build_cpu_affinity_map(
    topology: &crate::numa::NumaTopology,
    num_threads: usize,
    numa_node: Option<usize>,
) -> HashMap<usize, Vec<usize>> {
    let mut map = HashMap::new();

    if let Some(target_node_id) = numa_node {
        // Pin to specific NUMA node only
        if let Some(target_node) = topology.nodes.iter().find(|n| n.node_id == target_node_id) {
            tracing::info!(
                "Pinning {} threads to NUMA node {} ({} cores available)",
                num_threads,
                target_node_id,
                target_node.cpus.len()
            );

            // Distribute threads across cores in this NUMA node only
            for thread_id in 0..num_threads {
                let core_idx = thread_id % target_node.cpus.len();
                let core_id = target_node.cpus[core_idx];

                tracing::trace!(
                    "Thread {} -> NUMA node {} core {}",
                    thread_id,
                    target_node_id,
                    core_id
                );
                map.insert(thread_id, vec![core_id]);
            }
        } else {
            tracing::warn!(
                "NUMA node {} not found in topology (available: 0-{})",
                target_node_id,
                topology.num_nodes - 1
            );
        }
    } else {
        // Distribute threads across ALL NUMA nodes (old behavior)
        let mut thread_id = 0;
        let mut node_idx = 0;

        while thread_id < num_threads {
            if let Some(node) = topology.nodes.get(node_idx % topology.nodes.len()) {
                // Assign threads to cores within this NUMA node
                let cores_per_thread =
                    (node.cpus.len() as f64 / num_threads as f64).ceil() as usize;
                let cores_per_thread = cores_per_thread.max(1);

                let start_cpu = (thread_id * cores_per_thread) % node.cpus.len();
                let end_cpu = ((thread_id + 1) * cores_per_thread).min(node.cpus.len());

                let core_ids: Vec<usize> = node.cpus[start_cpu..end_cpu].to_vec();

                if !core_ids.is_empty() {
                    tracing::trace!(
                        "Thread {} -> NUMA node {} cores {:?}",
                        thread_id,
                        node.node_id,
                        &core_ids
                    );
                    map.insert(thread_id, core_ids);
                }
            }

            thread_id += 1;
            node_idx += 1;
        }
    }

    map
}

/// Pin current thread to specific CPU cores
#[cfg(all(feature = "numa", feature = "thread-pinning"))]
fn pin_thread_to_cores(core_ids: &[usize]) {
    if let Some(&first_core) = core_ids.first() {
        if let Some(core_ids_all) = core_affinity::get_core_ids() {
            if first_core < core_ids_all.len() {
                let core_id = core_ids_all[first_core];
                if core_affinity::set_for_current(core_id) {
                    tracing::trace!("Pinned thread to core {}", first_core);
                } else {
                    tracing::debug!("Failed to pin thread to core {}", first_core);
                }
            }
        }
    }
}

// =============================================================================
// Global Rayon pool — one per process, shared by all DataGenerators
// =============================================================================
//
// WHY ONE POOL:
//   Rayon's work-stealing scheduler distributes tasks from N concurrent callers
//   across a fixed set of OS threads.  A pool with T threads serves any number
//   of simultaneous fill_chunk_parallel() callers with T total OS threads —
//   no oversubscription regardless of how many DataGenerators exist.
//
// SIZING — automatic, no env vars required:
//   Priority (highest wins):
//     1. DGEN_THREADS env var — explicit override for any scenario
//     2. RAYON_NUM_THREADS env var — standard Rayon convention
//     3. CPU affinity mask — respects taskset / Docker --cpuset-cpus / cgroups
//        (get_affinity_cpu_count() reads /proc/self/status on Linux)
//     4. PID-file sibling count — counts active dgen processes in /tmp/dgen-<uid>/
//        and divides the affinity CPU count accordingly
//     5. Total system CPU count as final fallback
//   With 3 to 5 all processes together get POOL_THREADS_MAX threads, but each at least POOL_THREADS_MIN: more are slower, on any
//   machine, since the memory is the limit.
//
// PID-FILE DESIGN:
//   A process that makes large calls writes /tmp/dgen-<euid>/<pid> once a second (POOL_RECHECK), and counts the files of live
//   processes that are not older than POOL_ACTIVE. So one that has become idle stops counting. Files of processes that are gone
//   are removed by the others.
//   Two processes racing at startup both see n=1 briefly, and correct it a second later.
//
// EXAMPLE: 8 Python DLIO processes on a host with 64 CPUs or more, no affinity set: the first has 32 threads, and within a second
// of the start of the last all have 4.

/// The pool of this process, and what it was made for.
struct OwnPool {
    pool: Arc<rayon::ThreadPool>,
    threads: usize,
    /// Processes that use the library, this one included
    processes: usize,
    checked: Instant,
    /// So many threads could not be had, then.
    refused: Option<(usize, Instant)>,
}

/// The pool of one process, and the lock for it. A forked process has a copy of its parent's, perhaps locked by a thread that it does
/// not have. It must not even look at that lock, so it makes itself another one.
struct PoolOfProcess {
    process: u32,
    pool: Mutex<Option<OwnPool>>,
}

/// Never freed: other threads may use it, and to drop an inherited pool would talk to threads that this process does not have.
static GLOBAL_POOL: AtomicPtr<PoolOfProcess> = AtomicPtr::new(std::ptr::null_mut());

fn pool_of_this_process() -> &'static PoolOfProcess {
    let process = std::process::id();
    loop {
        let known = GLOBAL_POOL.load(Ordering::Acquire);
        // SAFETY: null, or from the `Box` below, which nobody frees or changes once it is here.
        if let Some(known) = unsafe { known.as_ref() }.filter(|known| known.process == process) {
            return known;
        }
        let ours = Box::into_raw(Box::new(PoolOfProcess {
            process,
            pool: Mutex::new(None),
        }));
        let won = GLOBAL_POOL.compare_exchange(known, ours, Ordering::AcqRel, Ordering::Acquire);
        if won.is_err() {
            // SAFETY: another thread was faster, and nobody has seen ours.
            drop(unsafe { Box::from_raw(ours) });
        }
    }
}

/// Return a reference-counted handle to the process-global Rayon thread pool.
///
/// Made when it is first needed. All `DataGenerator` instances in the same process share it. Other processes that use the library
/// come and go, so they are counted again every POOL_RECHECK, and another number of threads means another pool. Whoever still
/// has the old one can finish with it.
///
/// A process that was forked from one with a pool has none of its threads, and gets a pool of its own, whatever the other threads of
/// its parent were doing at the time. So ask for it again after a fork: a handle from before is of no use in the child, and
/// `install` on it would wait for ever.
pub fn global_pool() -> Arc<rayon::ThreadPool> {
    own_pool().0
}

/// The pool, and the number of processes that use the library.
fn own_pool() -> (Arc<rayon::ThreadPool>, usize) {
    let dir = pid_dir();
    let mut current = pool_of_this_process()
        .pool
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(own) = current.as_mut() {
        let recent = own.checked.elapsed() < POOL_RECHECK;
        if !recent {
            own.checked = Instant::now();
            show_that_we_are_active(&dir);
            own.processes = count_active_processes(&dir);
        }
        // To try costs the program the threads that it may still start, for a moment. So not again soon.
        let refused = |wanted: usize| {
            own.refused
                .is_some_and(|(threads, at)| wanted >= threads && at.elapsed() < POOL_RETRY)
        };
        let keep = |wanted: usize| wanted == own.threads || refused(wanted);
        if recent || keep(compute_pool_size(own.processes)) {
            return (Arc::clone(&own.pool), own.processes);
        }
    } else {
        show_that_we_are_active(&dir);
    }
    let processes = count_active_processes(&dir);
    let threads = compute_pool_size(processes);
    tracing::info!("dgen-data: global Rayon pool with {threads} threads");
    let pool = match rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
        Ok(pool) => Arc::new(pool),
        Err(e) => {
            // This process may have no more threads. Then the pool it has must do.
            let own = current
                .as_mut()
                .unwrap_or_else(|| panic!("failed to build dgen-data global Rayon pool: {e}"));
            tracing::warn!(
                "dgen-data: still {} threads and not {threads}: {e}",
                own.threads
            );
            own.refused = Some((threads, Instant::now()));
            return (Arc::clone(&own.pool), own.processes);
        }
    };
    *current = Some(OwnPool {
        pool: Arc::clone(&pool),
        threads,
        processes,
        checked: Instant::now(),
        refused: None,
    });
    (pool, processes)
}

/// The share of a process of the threads that are of use, when so many processes use the library. The memory is what they share, and
/// all together they use it best with POOL_THREADS_MAX threads, or one for each CPU if that is fewer. But none has less than
/// POOL_THREADS_MIN, if it may use so many CPUs.
fn threads_for(cpus: usize, processes: usize) -> usize {
    let share = POOL_THREADS_MAX.min(cpus) / processes.max(1);
    share.max(POOL_THREADS_MIN).min(cpus).max(1)
}

/// Compute how many threads the global pool should use.
fn compute_pool_size(siblings: usize) -> usize {
    // 1. Explicit override via DGEN_THREADS
    if let Ok(v) = std::env::var("DGEN_THREADS") {
        if let Ok(n) = v.trim().parse::<usize>() {
            if n > 0 {
                tracing::info!("dgen-data: pool size from DGEN_THREADS={}", n);
                return n;
            }
        }
    }

    // 2. Standard Rayon convention
    if let Ok(v) = std::env::var("RAYON_NUM_THREADS") {
        if let Ok(n) = v.trim().parse::<usize>() {
            if n > 0 {
                tracing::info!("dgen-data: pool size from RAYON_NUM_THREADS={}", n);
                return n;
            }
        }
    }

    // 3+4. CPU affinity ÷ sibling processes
    let affinity = get_affinity_cpu_count();
    let n = threads_for(affinity, siblings);
    if siblings > 1 {
        tracing::info!(
            "dgen-data: pool size={} (affinity={} / siblings={})",
            n,
            affinity,
            siblings
        );
    } else {
        tracing::info!("dgen-data: pool size={} (affinity={})", n, affinity);
    }
    n
}

// ── PID-file helpers ──────────────────────────────────────────────────────────

fn pid_dir() -> std::path::PathBuf {
    // Use effective UID from /proc/self/status (Linux) to keep directories
    // per-user without needing the libc crate.  Falls back to username or "0".
    let uid = pid_dir_uid();
    std::path::PathBuf::from(format!("/tmp/dgen-{}", uid))
}

fn pid_dir_uid() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if line.starts_with("Uid:") {
                // "Uid:\treal\teffective\tsaved\tfs"
                if let Some(euid) = line.split_whitespace().nth(2) {
                    return euid.to_string();
                }
            }
        }
    }
    // Fallback: sanitised username or "0"
    std::env::var("USER")
        .unwrap_or_else(|_| "0".to_string())
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

/// Say that this process is using the library now: its file in `dir` gets the present time.
fn show_that_we_are_active(dir: &std::path::Path) {
    // Where that is not possible every process believes it is alone.
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(std::process::id().to_string()), b"1");
}

/// Count the processes that are using the library now, this one included: those whose files in `dir` are recent. One that made a large
/// call some time ago and does something else since takes nothing from the others. (Neither does one that is inside a single call
/// for longer than POOL_ACTIVE.)
fn count_active_processes(dir: &std::path::Path) -> usize {
    let ourselves = std::process::id().to_string();
    let mut others = 0;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let pid = name.to_string_lossy();
        if pid.as_ref() == ourselves {
            continue;
        }
        // Before now or, if the clock was set back, after it
        let distance = |t: SystemTime| t.elapsed().unwrap_or_else(|e| e.duration());
        let written = entry.metadata().and_then(|m| m.modified());
        let recent = written.is_ok_and(|t| distance(t) < POOL_ACTIVE);
        // Elsewhere than on Linux there is only the time to go by.
        let alive =
            !cfg!(target_os = "linux") || std::path::Path::new("/proc").join(pid.as_ref()).exists();
        if recent && alive {
            others += 1;
        } else if !recent && !alive {
            // Nobody else would remove it.
            let _ = std::fs::remove_file(entry.path());
        }
    }
    others + 1
}

// =============================================================================
// Streaming Generator
// =============================================================================

/// Streaming data generator
///
/// # RNG design
///
/// Each 1 MiB internal block is seeded from `call_entropy.wrapping_add(ub)`,
/// where `ub = epoch_offset % unique_blocks` and
/// `epoch_offset = block_idx - seed_epoch_start_block`.
///
/// This guarantees both:
///
///   • **Correct deduplication**: blocks that are N * unique_blocks apart share
///     the same `ub` (same epoch-relative offset mod unique_blocks) and therefore
///     get identical content.
///
///   • **Stripe reproducibility**: `set_seed(S)` records the current block as the
///     new epoch start.  The first block after any `set_seed(S)` call always has
///     `epoch_offset=0, ub=0` — so the same seed produces identical data
///     regardless of absolute stream position.
///
///   • **Chunk-size independence**: `ub` depends only on `block_idx` (derived
///     from stream position), not on how many `fill_chunk` calls were made.
pub struct DataGenerator {
    total_size: usize,
    current_pos: usize,
    #[allow(dead_code)]
    dedup_factor: usize,
    #[allow(dead_code)]
    compress_factor: usize,
    unique_blocks: usize,
    call_entropy: u64,
    /// Block index at which the current seed epoch started.
    /// Resets to the current block whenever `set_seed()` is called.
    seed_epoch_start_block: usize,
    max_threads: usize,
    block_size: usize,
    /// Whether the caller gave the seed
    seeded: bool,
    /// The value of [`forks`] when `call_entropy` was made
    forks: u64,
}

impl DataGenerator {
    /// Create new streaming generator
    pub fn new(config: GeneratorConfig) -> Self {
        // ── Validate and get effective block size (default 4 MB, max 32 MB) ─────
        let block_size = config
            .block_size
            .map(|bs| bs.clamp(1024 * 1024, 32 * 1024 * 1024)) // 1 MB min, 32 MB max
            .unwrap_or(BLOCK_SIZE);

        tracing::info!(
            "Creating DataGenerator: size={}, dedup={}, compress={}, block_size={}",
            config.size,
            config.dedup_factor,
            config.compress_factor,
            block_size
        );

        // The streaming generator respects the exact requested size (including 0).
        // The batch path (generate_data) separately enforces a block-size minimum
        // for its internal allocation, but that is not our concern here.
        let total_size = config.size;
        let nblocks = total_size.div_ceil(block_size);

        let dedup_factor = config.dedup_factor.max(1);
        // At least 1, or an object of size 0 would divide by zero.
        let unique_blocks = if nblocks == 0 {
            1
        } else if dedup_factor > 1 {
            ((nblocks as f64) / (dedup_factor as f64)).round().max(1.0) as usize
        } else {
            nblocks
        };

        // ── Entropy / seed ────────────────────────────────────────────────────
        //
        // DO NOT pass a seed unless you specifically need the same byte sequence
        // to be reproducible across calls.  Omitting a seed (config.seed = None)
        // causes generate_call_entropy() to mix system time + urandom, producing
        // unique, high-entropy data every time — which is correct for benchmarks.
        //
        // Rule of thumb: seed = None (the default) for everything except unit
        // tests that verify deterministic behaviour.
        let call_entropy = config.seed.unwrap_or_else(generate_call_entropy);

        let max_threads = config.max_threads.unwrap_or_else(num_cpus::get);

        Self {
            total_size,
            current_pos: 0,
            dedup_factor,
            compress_factor: config.compress_factor,
            unique_blocks,
            call_entropy,
            seed_epoch_start_block: 0,
            max_threads,
            block_size,
            seeded: config.seed.is_some(),
            forks: forks(),
        }
    }

    /// Fill the next chunk of data
    ///
    /// In a forked process a generator without a seed goes on with other data than its parent; with a seed it is the same.
    ///
    /// Returns the number of bytes written. When this returns 0, generation is complete.
    ///
    /// **Threads**: the calling thread does it alone, straight into `buf`, unless `buf` has at least
    /// [`PARALLEL_MIN_BYTES`] and `max_threads` is above 1. A caller that has threads of its own (one for each object it
    /// writes, say) should set `max_threads: Some(1)` and reuse its buffers.
    pub fn fill_chunk(&mut self, buf: &mut [u8]) -> usize {
        tracing::trace!(
            "fill_chunk called: pos={}/{}, buf_len={}",
            self.current_pos,
            self.total_size,
            buf.len()
        );

        if self.current_pos >= self.total_size {
            tracing::trace!("fill_chunk: already complete");
            return 0;
        }

        let forks = forks();
        if self.forks != forks {
            self.forks = forks;
            if !self.seeded {
                self.call_entropy = generate_call_entropy();
            }
        }

        let remaining = self.total_size - self.current_pos;
        let to_write = buf.len().min(remaining);
        let chunk = &mut buf[..to_write];

        let parallel = self.max_threads > 1 && to_write >= PARALLEL_MIN_BYTES;

        // Cut the chunk at the block boundaries of the stream, which are not those of the chunk when it starts partway
        // through a block.
        let block_size = self.block_size;
        let start = self.current_pos;
        let first_len = (block_size - start % block_size).min(to_write);
        let (first, rest) = as_uninit(chunk).split_at_mut(first_len);
        self.fill_piece(first, start, false);
        let at = |i: usize| start + first_len + i * block_size;
        if parallel {
            let (pool, processes) = own_pool();
            let past_cache = cache::too_large(to_write, processes);
            pool.install(|| {
                rest.par_chunks_mut(block_size)
                    .enumerate()
                    .for_each(|(i, piece)| self.fill_piece(piece, at(i), past_cache))
            });
        } else {
            for (i, piece) in rest.chunks_mut(block_size).enumerate() {
                self.fill_piece(piece, at(i), false);
            }
        }

        self.current_pos += to_write;
        to_write
    }

    /// Write the bytes of the stream from `at` on. They must lie in one block.
    fn fill_piece(&self, out: &mut [MaybeUninit<u8>], at: usize, past_cache: bool) {
        // The epoch restarts at every set_seed(), so that a stripe has the same bytes wherever in the stream it is. Blocks
        // with the same `ub` within an epoch are identical (deduplication).
        let ub =
            (at / self.block_size).saturating_sub(self.seed_epoch_start_block) % self.unique_blocks;
        let offset = at % self.block_size;
        // The last block, or the only one, may be shorter.
        let block_len = self.block_size.min(self.total_size - (at - offset));
        let compress = self.compress_factor.max(1);
        fill_block_piece(
            out,
            block_len,
            offset,
            ub,
            compress,
            self.call_entropy,
            past_cache,
        );
    }

    /// Reset generator to start
    pub fn reset(&mut self) {
        self.current_pos = 0;
        // Left where set_seed() put it, it would make all blocks before it the same.
        self.seed_epoch_start_block = 0;
    }

    /// Get current position
    pub fn position(&self) -> usize {
        self.current_pos
    }

    /// Get total size
    pub fn total_size(&self) -> usize {
        self.total_size
    }

    /// Check if generation is complete
    pub fn is_complete(&self) -> bool {
        self.current_pos >= self.total_size
    }

    /// Set or reset the random seed for subsequent data generation
    ///
    /// This allows changing the data pattern mid-stream while maintaining generation position.
    /// The new seed takes effect on the next `fill_chunk()` call.
    ///
    /// # Arguments
    /// * `seed` - New seed value, or None to use time+urandom entropy (non-deterministic)
    ///
    /// # Examples
    /// ```rust,no_run
    /// use dgen_data::{DataGenerator, GeneratorConfig, NumaMode};
    ///
    /// let config = GeneratorConfig {
    ///     size: 100 * 1024 * 1024,
    ///     dedup_factor: 1,
    ///     compress_factor: 1,
    ///     numa_mode: NumaMode::Auto,
    ///     max_threads: None,
    ///     numa_node: None,
    ///     block_size: None,
    ///     seed: Some(12345),
    /// };
    ///
    /// let mut gen = DataGenerator::new(config);
    /// let mut buffer = vec![0u8; 1024 * 1024];
    ///
    /// // Generate some data with initial seed
    /// gen.fill_chunk(&mut buffer);
    ///
    /// // Change seed for different pattern
    /// gen.set_seed(Some(67890));
    /// gen.fill_chunk(&mut buffer);  // Uses new seed
    ///
    /// // Switch to non-deterministic mode
    /// gen.set_seed(None);
    /// gen.fill_chunk(&mut buffer);  // Uses time+urandom
    /// ```
    /// Set or reset the random seed for subsequent data generation.
    ///
    /// # ⚠️  WHEN TO USE THIS
    ///
    /// **Do NOT call `set_seed` unless you have a specific reason to reproduce
    /// the same byte sequence.**  For ordinary data generation (benchmarks,
    /// test data, simulated workloads) the default non-deterministic entropy is
    /// correct and you should never touch the seed.
    ///
    /// Legitimate uses:
    ///   - Unit tests comparing two generators byte-for-byte
    ///   - Striped data patterns that must be reproduced on a second pass
    ///     (e.g. write stripe A, write stripe B, verify stripe A again)
    ///
    pub fn set_seed(&mut self, seed: Option<u64>) {
        self.call_entropy = seed.unwrap_or_else(generate_call_entropy);
        self.seeded = seed.is_some();
        // Record current block as epoch start so epoch_offset resets to 0
        // from this point, making stripe data reproducible across positions.
        self.seed_epoch_start_block = self.current_pos / self.block_size;
        tracing::debug!(
            "set_seed: {} (entropy={:#018x}), epoch starts at block {}",
            if seed.is_some() {
                "deterministic"
            } else {
                "non-deterministic"
            },
            self.call_entropy,
            self.seed_epoch_start_block,
        );
    }

    /// Get recommended chunk size for optimal performance
    ///
    /// Returns 32 MB, which provides the best balance between:
    /// - Parallelism: 8 blocks × 4 MB = good distribution across cores
    /// - Cache locality: Fits well in L3 cache
    /// - Memory overhead: Reasonable buffer size
    ///
    /// Based on empirical testing showing 32 MB is ~16% faster than 64 MB
    /// and significantly better than smaller or larger sizes.
    pub fn recommended_chunk_size() -> usize {
        32 * 1024 * 1024 // 32 MB
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_processes_that_are_active_now_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(count_active_processes(&dir.path().join("none")), 1);
        show_that_we_are_active(dir.path());
        assert_eq!(count_active_processes(dir.path()), 1);
        // A process that surely lives: the one that started this one.
        let parent = dir
            .path()
            .join(std::os::unix::process::parent_id().to_string());
        std::fs::write(&parent, b"1").unwrap();
        assert_eq!(count_active_processes(dir.path()), 2);
        let set = |file: &std::path::Path, time: SystemTime| {
            let file = std::fs::File::options().write(true).open(file).unwrap();
            file.set_modified(time).unwrap();
        };
        let long_ago = SystemTime::now() - 2 * POOL_ACTIVE;
        for time in [long_ago, SystemTime::now() + 100 * POOL_ACTIVE] {
            set(&parent, time);
            assert_eq!(count_active_processes(dir.path()), 1);
        }
        assert!(parent.exists());
        // One that is gone; no process has such a number.
        let gone = dir.path().join("4194999");
        std::fs::write(&gone, b"1").unwrap();
        assert_eq!(count_active_processes(dir.path()), 1);
        set(&gone, long_ago);
        assert_eq!(count_active_processes(dir.path()), 1);
        assert!(!gone.exists());
    }

    #[test]
    fn the_pool_suits_machines_of_any_size() {
        for (cpus, processes, threads) in [
            (1, 1, 1),
            (8, 1, 8),
            (8, 4, 2),
            (4, 8, 2),
            (1, 8, 1),
            (96, 200, 2),
            (64, 8, 4),
            (576, 2, 16),
            (576, 16, 2),
            (576, 64, 2),
            (96, 1, 32),
            (576, 1, 32),
        ] {
            assert_eq!(
                threads_for(cpus, processes),
                threads,
                "{cpus} CPUs, {processes} processes"
            );
        }
    }

    fn init_tracing() {
        use tracing_subscriber::{fmt, EnvFilter};
        let _ = fmt()
            .with_env_filter(EnvFilter::from_default_env())
            .try_init();
    }

    #[test]
    fn test_generate_minimal() {
        init_tracing();
        // generate_data_simple returns exactly the requested size (no 1 MiB minimum).
        let data = generate_data_simple(100, 1, 1);
        assert_eq!(
            data.len(),
            100,
            "should return exactly the requested byte count"
        );
    }

    #[test]
    fn test_generate_exact_block() {
        init_tracing();
        let data = generate_data_simple(BLOCK_SIZE, 1, 1);
        assert_eq!(data.len(), BLOCK_SIZE);
    }

    #[test]
    fn test_generate_multiple_blocks() {
        init_tracing();
        let size = BLOCK_SIZE * 10;
        let data = generate_data_simple(size, 1, 1);
        assert_eq!(data.len(), size);
    }

    #[test]
    fn test_streaming_generator() {
        init_tracing();
        eprintln!("Starting streaming generator test...");

        let config = GeneratorConfig {
            size: BLOCK_SIZE * 5,
            dedup_factor: 1,
            compress_factor: 1,
            numa_mode: NumaMode::Auto,
            max_threads: None,
            numa_node: None,
            block_size: None,
            seed: None,
        };

        eprintln!("Config: {} blocks, {} bytes total", 5, BLOCK_SIZE * 5);

        let mut gen = DataGenerator::new(config.clone());
        let mut result = Vec::new();

        // Use a larger chunk size to avoid generating too many blocks
        // Generating 4 MiB block per 1024 bytes is 4096x overhead!
        let chunk_size = BLOCK_SIZE; // Use full block size for efficiency
        let mut chunk = vec![0u8; chunk_size];

        let mut iterations = 0;
        while !gen.is_complete() {
            let written = gen.fill_chunk(&mut chunk);
            if written == 0 {
                break;
            }
            result.extend_from_slice(&chunk[..written]);
            iterations += 1;

            if iterations % 10 == 0 {
                eprintln!(
                    "  Iteration {}: written={}, total={}",
                    iterations,
                    written,
                    result.len()
                );
            }
        }

        eprintln!(
            "Completed in {} iterations, generated {} bytes",
            iterations,
            result.len()
        );
        assert_eq!(result.len(), config.size);
        assert!(gen.is_complete());
    }

    #[test]
    fn test_set_seed_stream_reset() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn hash_buffer(buf: &[u8]) -> u64 {
            let mut hasher = DefaultHasher::new();
            buf.hash(&mut hasher);
            hasher.finish()
        }

        init_tracing();
        eprintln!("Testing set_seed() stream reset behavior...");

        let size = 30 * 1024 * 1024; // 30 MB
        let chunk_size = 10 * 1024 * 1024; // 10 MB chunks

        // Test 1: Same seed sequence produces identical data
        eprintln!("Test 1: Seed sequence reproducibility");
        let config = GeneratorConfig {
            size,
            dedup_factor: 1,
            compress_factor: 1,
            numa_mode: NumaMode::Auto,
            max_threads: None,
            numa_node: None,
            block_size: None,
            seed: Some(111),
        };

        // First run with seed sequence: 111 -> 222 -> 333
        let mut gen1 = DataGenerator::new(config.clone());
        let mut buf1 = vec![0u8; chunk_size];

        gen1.fill_chunk(&mut buf1);
        let hash1a = hash_buffer(&buf1);

        gen1.set_seed(Some(222));
        gen1.fill_chunk(&mut buf1);
        let hash1b = hash_buffer(&buf1);

        gen1.set_seed(Some(333));
        gen1.fill_chunk(&mut buf1);
        let hash1c = hash_buffer(&buf1);

        // Second run with same seed sequence
        let mut gen2 = DataGenerator::new(config.clone());
        let mut buf2 = vec![0u8; chunk_size];

        gen2.fill_chunk(&mut buf2);
        let hash2a = hash_buffer(&buf2);

        gen2.set_seed(Some(222));
        gen2.fill_chunk(&mut buf2);
        let hash2b = hash_buffer(&buf2);

        gen2.set_seed(Some(333));
        gen2.fill_chunk(&mut buf2);
        let hash2c = hash_buffer(&buf2);

        eprintln!("  Chunk 1: hash1={:016x}, hash2={:016x}", hash1a, hash2a);
        eprintln!("  Chunk 2: hash1={:016x}, hash2={:016x}", hash1b, hash2b);
        eprintln!("  Chunk 3: hash1={:016x}, hash2={:016x}", hash1c, hash2c);

        assert_eq!(hash1a, hash2a, "Chunk 1 (seed=111) should match");
        assert_eq!(hash1b, hash2b, "Chunk 2 (seed=222) should match");
        assert_eq!(hash1c, hash2c, "Chunk 3 (seed=333) should match");

        // Test 2: Striped pattern (A-B-A-B) reproduces correctly
        eprintln!("Test 2: Striped pattern creation");
        let mut gen = DataGenerator::new(GeneratorConfig {
            size: 40 * 1024 * 1024,
            dedup_factor: 1,
            compress_factor: 1,
            numa_mode: NumaMode::Auto,
            max_threads: None,
            numa_node: None,
            block_size: None,
            seed: Some(1111),
        });

        let mut buf = vec![0u8; chunk_size];

        // Stripe 1: A
        gen.set_seed(Some(1111));
        gen.fill_chunk(&mut buf);
        let stripe1_hash = hash_buffer(&buf);

        // Stripe 2: B
        gen.set_seed(Some(2222));
        gen.fill_chunk(&mut buf);
        let stripe2_hash = hash_buffer(&buf);

        // Stripe 3: A (should match Stripe 1)
        gen.set_seed(Some(1111));
        gen.fill_chunk(&mut buf);
        let stripe3_hash = hash_buffer(&buf);

        // Stripe 4: B (should match Stripe 2)
        gen.set_seed(Some(2222));
        gen.fill_chunk(&mut buf);
        let stripe4_hash = hash_buffer(&buf);

        eprintln!("  Stripe 1 (A): {:016x}", stripe1_hash);
        eprintln!("  Stripe 2 (B): {:016x}", stripe2_hash);
        eprintln!("  Stripe 3 (A): {:016x}", stripe3_hash);
        eprintln!("  Stripe 4 (B): {:016x}", stripe4_hash);

        assert_eq!(
            stripe1_hash, stripe3_hash,
            "Stripe A should be reproducible"
        );
        assert_eq!(
            stripe2_hash, stripe4_hash,
            "Stripe B should be reproducible"
        );
        assert_ne!(stripe1_hash, stripe2_hash, "Stripe A and B should differ");

        eprintln!("✅ All stream reset tests passed!");
    }
}
