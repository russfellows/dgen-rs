# Changelog

All notable changes to dgen-rs/dgen-py will be documented in this file.

## [0.4.2] - 2026-12-30

### Fixed

- **A forked process could hang in its first call of 32 MiB or more**, if another thread of its parent was making such a call at the
  moment of the fork (as with `multiprocessing` and data loaders that fork while data is made). The child inherited the lock of the
  thread pool, or of the cache sizes that are read at the first call, held by a thread that it does not have. Every process now has a
  pool lock of its own, and nothing waits for the cache sizes. Test: `tests/test_fork_lock.rs`. In a separate stress test that forks while
  other threads make large calls, 46 of 2,006 children hung before, and none of 8,506 now.
- **A forked process could get the same random data as its parent**, and so could all processes forked from one: from
  `thread_local::next_slice`, a `RollingPool` or `BufferPool`, `generate_buffer()` below 1 MiB, or a generator without a seed that were used
  before the fork. They now go on with data of their own. With a seed the data is the same in every process, as before. Test:
  `tests/test_fork_data.rs`.

## [0.4.1] - 2026-12-30

Documentation only; the code is that of 0.4.0.

### Changed

- **README with current measurements only.** Tables and claims from older versions and machines are gone, among them "up to 200x
  faster than NumPy". The comparison is now best against best, for fully random bytes: 6 to 10 times as fast as NumPy on one
  CPU, and about 3 times in one process with the best number of threads for each.
- Links in the README also work on PyPI and crates.io.

## [0.4.0] - 2026-12-30

### Changed

- **Random data is made straight in the caller's memory, 8 streams at a time.** The generator is still xoshiro256++, now with
  8 independent streams side by side, so that one AVX-512 or AVX2 instruction advances all of them (chosen at run time;
  without either the same bytes come from plain code). There is no temporary block, no second copy and no zeroing first
  (issue #12). On one core of a current server CPU, 4 MiB buffers: 44 GB/s instead of 4.
- **The same seed gives other bytes than in 0.3.0.** They are the same on every CPU, for any number of threads, and however
  a stream is cut into calls.
- **Compressible data compresses evenly.** With a compression ratio above 1 every piece of 4 KiB now has its share of random bytes
  and its share of zeros. Before, all zeros were at the end of each block of 1 MiB: at 2:1, storage that compresses in units of
  up to 512 KiB found units of zeros alone, which many systems do not store at all, and units that did not compress.
- **Threads only where they help.** A call for less than 32 MiB (`constants::PARALLEL_MIN_BYTES`) that names no NUMA node is
  done by the calling thread, also in builds with the `numa` feature (which started a new pool for every call: 25 ms each on
  a machine with 96 CPUs). Waking a pool for each buffer cost far more CPU time than the data on machines with hundreds of CPUs: a
  storage benchmark that wrote 4 MiB objects spent 87% of its CPU time on idle pool threads looking for work. The
  library's own pool is started when it is first needed, not by every generator.
- **At most 32 threads of its own**, unless `DGEN_THREADS` says otherwise, for all functions, and all processes that make large calls
  at the time share them (at least 2 each). They are counted again every second, not only at the start, and idle ones do not count.
  More are slower. (Not so for `generate_data` in builds with `numa`, which pins a thread to each CPU.)
- **`fill_chunk` writes data that is too large for the caches past them** (streaming stores), if one call is larger than three
  level 3 caches, or if the calls of all processes together are larger than twice all of them. Only calls that use the library's
  own threads do so, those of 32 MiB and more. One process with calls of 512 MiB goes from 65 to 380 GB/s on a machine with 576 CPUs.
- **1 to 64 processes at once**, total speed with default settings (averages of three runs). On a server with 576 CPUs and 768 MiB of L3
  cache, calls of 64 MiB:

  | Processes | v0.3.0 | CPUs busy | v0.4.0 | CPUs busy | Speedup |
  |:---:|:---:|:---:|:---:|:---:|:---:|
  | 1 | 50 GB/s | 550 | **177 GB/s** | **32** | 3.5× |
  | 2 | 73 GB/s | 528 | **225 GB/s** | **30** | 3.1× |
  | 4 | 166 GB/s | 530 | **438 GB/s** | **28** | 2.6× |
  | 8 | 256 GB/s | 508 | **549 GB/s** | **29** | 2.1× |
  | 16 | 494 GB/s | 511 | **762 GB/s** | **30** | 1.5× |
  | 32 | 474 GB/s | 498 | **812 GB/s** | **60** | 1.7× |
  | 64 | 443 GB/s | 496 | **791 GB/s** | **120** | 1.8× |

  Calls of 4 MiB:

  | Processes | v0.3.0 | CPUs busy | v0.4.0 | CPUs busy | Speedup |
  |:---:|:---:|:---:|:---:|:---:|:---:|
  | 1 | 12 GB/s | 194 | **44 GB/s** | **1** | 3.7× |
  | 2 | 35 GB/s | 279 | **89 GB/s** | **2** | 2.5× |
  | 4 | 88 GB/s | 327 | **178 GB/s** | **4** | 2.0× |
  | 8 | 197 GB/s | 350 | **355 GB/s** | **8** | 1.8× |
  | 16 | 409 GB/s | 389 | **710 GB/s** | **16** | 1.7× |
  | 32 | 626 GB/s | 411 | **1,417 GB/s** | **32** | 2.3× |
  | 64 | 1,121 GB/s | 426 | **2,813 GB/s** | **64** | 2.5× |

  On a server with 96 CPUs and 90 MiB of L3 cache, calls of 64 MiB:

  | Processes | v0.3.0 | CPUs busy | v0.4.0 | CPUs busy | Speedup |
  |:---:|:---:|:---:|:---:|:---:|:---:|
  | 1 | 106 GB/s | 93 | **101 GB/s** | **27** | 1.0× |
  | 2 | 98 GB/s | 87 | **88 GB/s** | **26** | 0.9× |
  | 4 | 50 GB/s | 78 | **72 GB/s** | **29** | 1.4× |
  | 8 | 46 GB/s | 84 | **84 GB/s** | **30** | 1.8× |
  | 16 | 48 GB/s | 87 | **84 GB/s** | **31** | 1.8× |
  | 32 | 55 GB/s | 91 | **83 GB/s** | **60** | 1.5× |
  | 64 | 61 GB/s | 96 | **90 GB/s** | **94** | 1.5× |

  Calls of 4 MiB. The last row is slower than before: the data of all processes together no longer fits in the caches.

  | Processes | v0.3.0 | CPUs busy | v0.4.0 | CPUs busy | Speedup |
  |:---:|:---:|:---:|:---:|:---:|:---:|
  | 1 | 8 GB/s | 8 | **25 GB/s** | **1** | 3.1× |
  | 2 | 14 GB/s | 15 | **50 GB/s** | **2** | 3.6× |
  | 4 | 26 GB/s | 25 | **99 GB/s** | **4** | 3.8× |
  | 8 | 51 GB/s | 39 | **196 GB/s** | **8** | 3.8× |
  | 16 | 238 GB/s | 78 | **394 GB/s** | **16** | 1.7× |
  | 32 | 299 GB/s | 89 | **484 GB/s** | **32** | 1.6× |
  | 64 | 165 GB/s | 89 | **113 GB/s** | **64** | 0.7× |

- Large new buffers (32 MiB and more) ask the kernel for large pages.
- A generator for a very long stream no longer makes a table of all its blocks first (8 GB of memory for a stream of 1 PB).
- Seeds are scrambled before use: buffers and objects whose seeds are counted up, or spread with a constant, share no data.
  Before, an object with seed 1001 had all blocks but one in common with the one with seed 1000.
- `RollingPool` overwrites its 1 MiB buffer when it is used up and no window of it is alive, instead of taking new memory each
  time. Windows of 4 KiB and more lie on a page boundary, so that direct I/O takes them without a copy.

### Added

- Wheels for Python 3.14.
- `rust-version`: Rust 1.89 or newer is needed (for the AVX-512 instructions).
- `fill_random(buf, seed)`: overwrite a buffer that the caller keeps and reuses, on the calling thread. No allocation.

### Fixed

- A process forked after the library had started its threads hung in its first large call (issue #10). It gets threads of its own.
- `RollingPool` with a compression ratio above 1 cut its windows from one block, whose zeros are all at the end. So at 2:1 every
  second object of up to 512 KiB was all zeros, all of them equal, and the others did not compress at all. Now each window has its
  own random bytes and its own share of zeros.
- A multi-threaded `fill_chunk` that started partway through a block left bytes unwritten and gave other data than the same
  stream in one call (issue #11).
- The compression ratio was too low for objects whose last block is a partial one: 3.0 instead of 4 for 1.5 MiB.
- `reset()` after a `set_seed()` partway through a stream made the first blocks all the same.

## [0.3.0] - 2026-07-10

### Added

#### Numeric distributions: `generate_uniform`, `normalize_rows`, `generate_uniform_vectors`

Three new functions (see `docs/DESIGN_NUMERIC_DISTRIBUTIONS.md` for the full
design writeup), driven by a real-world case: mlcommons/storage's
VectorDB benchmark generates its vectors with pure NumPy today because
dgen-py's existing API (`generate_buffer`/`Generator.get_chunk`) returns
raw random **bytes**, not floats with a defined distribution. Naively
reinterpreting those bytes as `float32` is invalid — roughly 0.38% of
individual float32 values come out NaN, and finite values span the full
float32 dynamic range instead of a bounded range. For a 128-dim vector
that NaN rate means ~38% of vectors would come out entirely NaN after
L2-normalization.

An initial pure-Python workaround (bit-mask raw bytes into valid `[0,1)`
floats, then `np.linalg.norm` + divide) proved the underlying dgen-py
generation engine is already ~80x faster than NumPy at raw generation —
but the single-threaded Python-side conversion erased nearly all of that
advantage (9.65s total vs NumPy's 21.35s at the benchmark's production
chunk size — only ~2.2x end-to-end despite an 80x raw-generation edge).

**Fix**: move the bit-mask conversion and L2-normalization into Rust,
reusing the existing `par_chunks_mut` block-parallel engine, so both
scale with thread count the same way raw generation already does.

- `generate_uniform(count, low=0.0, high=1.0, max_threads=None,
  numa_mode="auto", seed=None) -> BytesView` — general-purpose parallel
  uniform float32 generation. IEEE-754 bit-masking of the existing
  Xoshiro256++ random byte stream (mask to the 23 mantissa bits, force
  the exponent into `[1.0, 2.0)`, subtract 1.0, scale/shift by
  `high - low` and `low`) — uses 100% of the generated random bits, no
  entropy loss, no rejection sampling. `count` is a float32 *element*
  count, deliberately not named `size`, so it's never confused with
  `generate_buffer`'s byte-count `size`.
- `normalize_rows(buffer, dim, max_threads=None) -> None` —
  general-purpose in-place L2 row normalization of any writable,
  C-contiguous buffer: a raw byte buffer (`bytearray`, `memoryview`,
  dgen-py's own `BytesView`) or a NumPy `float32` array. Other typed
  buffers (e.g. `float64`) are rejected with `ValueError`, never silently
  byte-reinterpreted. A zero row is left unchanged (dividing by a zero
  norm would produce NaN) rather than raising. L2-only in v1 — no `norm`
  mode parameter.
- `generate_uniform_vectors(rows, dim, low=0.0, high=1.0,
  normalize=True, max_threads=None, numa_mode="auto", seed=None) ->
  BytesView` — fused generate+normalize in one Rust call, the VDB
  production fast-path. Byte-for-byte equivalent to calling
  `generate_uniform` + `normalize_rows` separately with the same seed
  (verified in tests), but with no Python round-trip between the two
  steps.

All three return `BytesView` (never a NumPy array) and use a flat
namespace (`dgen_py.generate_uniform`, not a `dgen_py.random`
submodule) — consistent with every existing dgen-py function rather
than adopting NumPy's API shape.

**Live scaling verification** (real calls against the actual VDB
production shapes, not synthetic microbenchmarks):

Thread-count sweep, `generate_uniform_vectors` at 1,000,000 × 1536
(6.14 GB) — smooth, continuous scaling, true per-call thread control
(unlike the existing streaming `Generator` API, which only gates
sequential-vs-parallel rather than sizing a pool per call):

| Threads | Throughput |
|:-------:|:----------:|
| 1  | 0.69 GB/s |
| 2  | 1.32 GB/s |
| 4  | 2.46 GB/s |
| 8  | 4.47 GB/s |
| 16 | 6.56 GB/s |
| 28 | 7.63 GB/s |

End-to-end speedup vs. the real NumPy `generate_vectors()` contract,
across all VDB production configs — grows *with* scale:

| Config | Speedup |
|:------:|:-------:|
| 10,000 × 512    | 14.65x |
| 10,000 × 1536   | 18.69x |
| 100,000 × 512   | 20.37x |
| 100,000 × 1536  | 21.72x |
| 1,000,000 × 512  | 25.38x |
| 1,000,000 × 1536 | 27.79x |

Tests: 10 new Rust tests (`tests/test_numeric_distributions.rs`) + 12 new
Python tests (`tests/test_numeric_distributions_py.py`), both confirmed
RED against unmodified code before implementation (Rust: compile
failure; Python: `AttributeError`), GREEN after. Full existing suite
unchanged (25 lib unit tests + 28 existing integration tests + 8
doctests). `cargo clippy --all-targets --all-features -D warnings` and
`cargo fmt --check` both clean.

### Changed

- `cargo update` — all dependencies bumped to latest semver-compatible
  versions; full test/clippy/fmt suite re-verified clean afterward.

## [0.2.4] - 2026-05-04

### Added

#### Process-global Rayon pool with auto-sizing and sibling-process detection

`DataGenerator` previously created a new `rayon::ThreadPool` on every call to
`DataGenerator::new()`.  At high concurrency (c=28, c=32) this produced N×T OS threads
simultaneously — 784 threads at c=28 on a 28-core machine — causing a throughput cliff.

**Fix**: A `static GLOBAL_POOL: OnceLock<Arc<rayon::ThreadPool>>` is initialised once on
the first `DataGenerator::new()` call and reused by all subsequent callers in the same
process.  N concurrent callers share **one** pool; OS thread count stays bounded.

**Auto-sizing** (no user configuration required) — priority order:

1. `DGEN_THREADS` env var (explicit override)
2. `RAYON_NUM_THREADS` env var
3. `cpu_affinity ÷ live_sibling_dgen_processes` — reads `/proc/<pid>/` to count other
   `dgen-data` processes on the same machine, divides affinity CPUs evenly between them
4. Total logical CPUs (fallback)

Sibling tracking uses PID files in `/tmp/dgen-<uid>/`.  Each process registers its PID
on first use; a background thread removes the file on process exit.

**Benchmark** (28-core Xeon, 8 MiB objects, 5 s runs):

| Concurrency | Before (new pool/call) | After (global pool) |
|:-----------:|:----------------------:|:-------------------:|
| c=1         | ~5 GB/s                | ~5 GB/s             |
| c=16        | ~52 GB/s               | ~52 GB/s            |
| c=28        | ~45 GB/s (cliff)       | **~58 GB/s** (+29%) |

#### `thread_local` module — canonical thread-local pool API for async servers

New public module `dgen_data::thread_local` that canonicalises the
`thread_local! { RefCell<RollingPool> }` pattern required by every async HTTP server
that needs fake GET data.

Before (boilerplate in every project):
```rust
use std::cell::RefCell;
use dgen_data::RollingPool;
thread_local! {
    static POOL: RefCell<RollingPool> = RefCell::new(RollingPool::new(1, 1));
}
fn get_bytes(size: usize) -> bytes::Bytes {
    POOL.with(|p| p.borrow_mut().next_slice(size))
}
```

After (no boilerplate):
```rust
use dgen_data::thread_local::next_slice;
fn get_bytes(size: usize) -> bytes::Bytes { next_slice(size) }
```

Public functions:
- `next_slice(size) -> Bytes` — zero-copy for `size ≤ BLOCK_SIZE`, fresh generation for larger
- `reconfigure(dedup, compress)` — change data characteristics; no-op if unchanged
- `remaining() -> usize` — bytes left in current buffer before next refill (diagnostics)

**Send-safety**: The `RefCell` borrow is acquired and released within a single
synchronous expression before any `.await` point, so futures that call `next_slice` are
`Send` and work correctly on Tokio's multi-thread runtime.

#### `BLOCK_SIZE` re-exported at crate root

`dgen_data::BLOCK_SIZE` is now re-exported directly at the crate root for convenience.
Previously it was only accessible as `dgen_data::constants::BLOCK_SIZE`.

```rust
use dgen_data::BLOCK_SIZE;  // now works
```

### Fixed

#### `get_affinity_cpu_count` — removed incorrect `#[cfg(feature = "numa")]` guard

`get_affinity_cpu_count()` and `parse_cpu_list()` read `/proc/self/status` to count
CPU-affinity bits — they require no hwlocality crate and work on any Linux build.
They were previously gated by `#[cfg(feature = "numa")]`, which caused a compile error
on default (non-NUMA) builds when `compute_pool_size()` called them unconditionally.
The cfg guard is removed; the functions are now always compiled.

### Removed

#### `xor_stream` module / `UniqueXorStream`

`UniqueXorStream` (XOR-keystream-based generator, ~15 GB/s per core) was developed
for v0.2.4 but superseded by the global Rayon pool fix, which delivers equivalent
aggregate throughput at high concurrency without a separate code path.  The module
is removed to keep the API surface minimal.

The Python `XorStream` class and `bench_xor_vs_parallel.py` example are also removed.
`generate_buffer()`, `Generator`, and `BufferPool` remain the recommended Python APIs.

---



### Added

#### `RollingPool` — Zero-Copy Rolling Buffer (Rust API)

New public type `dgen_data::RollingPool` that generates a single 1 MB block once, then
serves successive calls as zero-copy `Bytes::slice()` windows.  The pool refills
automatically when exhausted or when the dedup/compress parameters change.

```rust
use dgen_data::RollingPool;

let mut pool = RollingPool::new(1, 1);          // dedup=1, compress=1

// Zero-copy for objects ≤ 1 MB: no allocation
let slice = pool.next_slice(64 * 1024);         // 64 KB window, Arc increment only

// Objects > 1 MB: fresh buffer (large-object bypass)
let big  = pool.next_slice(4 * 1024 * 1024);   // 4 MB, generates fresh
```

- `new(dedup, compress)` — creates pool and generates the first 1 MB block
- `next_slice(size)` — zero-copy for `size ≤ 1 MB`; fresh for larger
- `reconfigure(dedup, compress)` — no-op if unchanged; forces refill if either changes
- `dedup()`, `compress()`, `remaining()` — getters
- In-flight `Bytes` slices remain valid after a pool refill (Arc-shared backing)

#### Automatic Rolling Pool Fast Path in `generate_buffer()` (Python API)

The Python `generate_buffer(size, ...)` function now automatically uses the rolling pool
for objects smaller than 1 MB without NUMA pinning.  No API change needed — existing
code gets the speedup transparently.

Before (v0.2.2): every `generate_buffer(64*1024)` call generated a fresh 1 MB block
and discarded 15/16 of it (16× allocation waste).

After (v0.2.3): the thread-local rolling pool serves 16,384 consecutive 64 KB calls
from a single 1 MB generation, refilling only when exhausted.

```python
import dgen_py

# Unchanged call — automatically benefits from rolling pool for size < 1 MB
buf = dgen_py.generate_buffer(64 * 1024)
```

#### `BufferPool` Python Class (Explicit Pool API)

New Python class for workloads that want explicit control over pool lifecycle,
or that need to share one pool across many calls in tight loops:

```python
import dgen_py

pool = dgen_py.BufferPool(dedup_ratio=1.0, compress_ratio=1.0)

# 10 000 × 64 KB slices — zero-copy from one 1 MB backing buffer + refills
images = [pool.next_slice(64 * 1024) for _ in range(10_000)]
print(f"Generated {sum(len(img) for img in images) / 1e6:.1f} MB")  # → 640.0 MB

# Change data pattern mid-stream (forces one refill, then zero-copy resumes)
pool.reconfigure(dedup_ratio=2.0, compress_ratio=4.0)

print(pool.remaining)      # bytes left before next refill
print(pool.dedup_ratio)    # 2
print(pool.compress_ratio) # 4
```

### Performance

Benchmark: 1 GB total output per scenario, release build, single thread.

```
── BASELINE: generate_data_simple() ────────────────────────────────────────

Strategy                     Obj size       Calls      Output  Throughput   Alloc×
----------------------------------------------------------------------------------
generate_data_simple            64 KB       16384        1 GB    107 MB/s     16.0x
generate_data_simple             1 MB        1024        1 GB   1.78 GB/s      1.0x
generate_data_simple             1 GB           1        1 GB   9.73 GB/s      1.0x
----------------------------------------------------------------------------------

── ROLLING POOL: RollingPool::next_slice() ──────────────────────────────────

Strategy                     Obj size       Calls      Output  Throughput   Alloc×
----------------------------------------------------------------------------------
RollingPool::next_slice         64 KB       16384        1 GB   1.73 GB/s      1.0x
RollingPool::next_slice          1 MB        1024        1 GB   1.74 GB/s      1.0x
RollingPool::next_slice          1 GB           1        1 GB   9.49 GB/s      0.0x
----------------------------------------------------------------------------------

── IMPROVEMENT SUMMARY ──────────────────────────────────────────────────────
Object size             Baseline         RollingPool     Speedup
------------------------------------------------------------------
64 KB                   107 MB/s           1.73 GB/s      16.19x
1 MB                   1.78 GB/s           1.74 GB/s       0.98x
1 GB                   9.73 GB/s           9.49 GB/s       0.98x
------------------------------------------------------------------
```

**Key design properties:**
- 64 KB objects: **16× throughput improvement** — eliminates the 1 MB minimum-allocation waste
- 1 MB objects: **unchanged** — exact BLOCK_SIZE fit, one refill per call (same as before)
- 1 GB objects: **unchanged** — large-object bypass path, generation cost dominates
- Zero regression for any object size ≥ 1 MB

## [0.2.2] - 2026-03-27

### Changed
- Default wheel builds now ship without NUMA/hwloc support to improve compatibility across Linux environments.
- NUMA support is now documented as an opt-in source build path using Cargo features.
- Python support policy updated to Python 3.11+; Python 3.10 is no longer supported.

## [0.2.1] - 2026-03-26

### Changed
- Wheel builds now explicitly target Python 3.10+. The `requires-python = ">=3.10"` constraint is enforced in `pyproject.toml`. Build separate wheels per Python version with `maturin build --release -i python3.10` and `maturin build --release -i python3.11`.

## [0.1.7] - 2026-01-25

### Added
- **Stream Reset via `set_seed()` Method**: Dynamically change the random seed during generation to create reproducible data patterns
  - Calling `set_seed(seed)` resets the data stream to the beginning of that seed's sequence
  - Functionally equivalent to creating a new generator with minimal overhead
  - Enables complex patterns: headers/payloads/footers with different seeds, striped patterns for RAID testing
  - Available in both Rust (`DataGenerator::set_seed()`) and Python (`Generator.set_seed()`)
  - Comprehensive test coverage: `test_set_seed_stream_reset()` in Rust, `test_set_seed_method.py` in Python

### Changed
- Internal RNG architecture now uses block sequence counter for deterministic stream reset
- Block-level RNG derivation ensures same seed always produces identical data stream
## [0.1.6] - 2026-01-23

### Added

#### Reproducible Data Generation
- **NEW: `seed` parameter** for `Generator()` constructor
  - Optional `u64` seed value for reproducible random data streams
  - When `seed=None` (default): Uses time + urandom entropy (non-deterministic, backward compatible)
  - When `seed=Some(value)`: Generates identical data for same configuration (reproducible testing)
  - Enables reproducible benchmarking, testing, and debugging workflows

#### Python API Enhancement
```python
# Reproducible mode - same seed produces identical data
gen1 = dgen_py.Generator(size=10*1024**3, seed=12345)
gen2 = dgen_py.Generator(size=10*1024**3, seed=12345)
# gen1 and gen2 will produce identical data

# Non-deterministic mode (default) - different data each time
gen3 = dgen_py.Generator(size=10*1024**3)  # seed=None (default)
gen4 = dgen_py.Generator(size=10*1024**3)  # seed=None (default)
# gen3 and gen4 will produce different data
```

#### Testing
- **NEW: `python/examples/test_seed_reproducibility.py`**: Comprehensive test suite
  - Validates reproducibility with same seed
  - Confirms non-determinism without seed
  - Verifies different seeds produce different data
  - SHA256 hash comparison for data integrity

### Changed

#### Core Implementation
- Modified `GeneratorConfig` struct to include optional `seed` field
- Updated `DataGenerator::new()` to use provided seed or generate entropy
- Enhanced `generate_call_entropy()` usage to be conditional on seed parameter

#### Code Quality
- Fixed all `clippy::identity_op` warnings in constants
- Added `#[allow(clippy::too_many_arguments)]` for PyO3 constructor (API requirement)
- Updated all examples and benchmarks to include new `seed` field

### Backward Compatibility
- **Fully backward compatible**: `seed` defaults to `None`
- Existing code continues to work without modification
- Default behavior unchanged (time + urandom entropy)

---

## [0.1.5] - 2026-01-19

### 🎉 Major Performance Improvements

#### Performance Gains vs v0.1.3
- **UMA systems (single NUMA node)**: ~50% improvement in per-core throughput
  - v0.1.5: 10.80 GB/s per core (C4-16, 8 cores)
  - v0.1.3: ~7 GB/s per core (12-core Ice Lake: 43.25 GB/s / 12 = 3.60 GB/s per thread)
  - Note: v0.1.3 reported per-thread, v0.1.5 reports per physical core
- **NUMA systems**: Significant improvements due to bug fixes in NUMA implementation
- **Maximum aggregate**: **324.72 GB/s** on 48-core dual-NUMA system (GCP C4-96 with compress=2.0)

### Changed

#### Core Performance Optimization
- **BLOCK_SIZE increased**: 64 KB → **4 MB** for optimal L3 cache utilization
  - 34% performance boost on modern CPUs (Emerald Rapid, Sapphire Rapids)
  - Better parallelization across cores
  - Reduced thread pool overhead

#### Multi-Process NUMA Architecture
- **Proper CPU affinity detection**: Uses `/sys/devices/system/node/nodeN/cpulist`
- **Process pinning**: `os.sched_setaffinity()` for NUMA locality
- **Synchronized start**: `multiprocessing.Barrier` for accurate timing
- **64 MB chunk size default**: Optimized for newer generation CPUs with larger L3 cache

### Added

#### Documentation
- **NEW: `docs/BENCHMARK_RESULTS_V0.1.5.md`**: Comprehensive 426-line performance analysis
  - 4 GCP instances tested (C4-8, C4-16, C4-32, C4-96)
  - Detailed scaling analysis (UMA vs NUMA)
  - Compression ratio impact study (1.3-1.5x speedup with compress=2.0)
  - Per-instance raw results and recommendations

#### Examples
- **`python/examples/benchmark_numa_multiprocess_v2.py`**: Production-grade NUMA benchmark
  - Process affinity pinning via `os.sched_setaffinity()`
  - Local memory allocation per NUMA node
  - Synchronized multi-process execution
  - Detailed per-node reporting

- **`examples/numa_test.rs`**: Native Rust NUMA testing utility
- **`examples/NUMA_BENCHMARK_README.md`**: NUMA architecture documentation

### Performance Results (v0.1.5)

**Scalability on GCP Intel Emerald Rapid (compress=1.0):**

| Instance | Physical Cores | NUMA Nodes | Aggregate Throughput | Per-Core | Scaling Efficiency |
|----------|----------------|------------|---------------------|----------|-------------------|
| C4-8 | 4 | 1 (UMA) | 36.26 GB/s | 9.07 GB/s | Baseline |
| C4-16 | 8 | 1 (UMA) | **86.41 GB/s** | **10.80 GB/s** | **119%** |
| C4-32 | 16 | 1 (UMA) | **162.78 GB/s** | **10.17 GB/s** | **112%** |
| C4-96 | 48 | 2 (NUMA) | 248.53 GB/s | 5.18 GB/s | 51%* |

\* *NUMA penalty: 49% per-core reduction on multi-socket systems*

**Compression Ratio Impact (compress=2.0 vs compress=1.0):**
- C4-8: 53.95 GB/s (1.49x speedup)
- C4-16: 125.88 GB/s (1.46x speedup)
- C4-32: 222.28 GB/s (1.37x speedup)
- C4-96: 324.72 GB/s (1.31x speedup)

**Key Findings:**
- Excellent UMA scaling: 112-119% efficiency (super-linear due to larger L3 cache)
- Deduplication ratio has ZERO performance impact (< 1% variance)
- Compression ratio provides 1.3-1.5x speedup but makes data more compressible (choose based on test requirements)

### Updated

#### README.md
- Highlighted 3.0x improvement as main feature
- Replaced v0.1.3 benchmarks with v0.1.5 data
- Streamlined examples (removed verbose output)
- Clarified compression ratio tradeoff (performance vs test accuracy)
- Reduced from 363 to 256 lines for PyPI publication

#### pyproject.toml
- Updated benchmark comments with v0.1.5 performance data
- Added performance gains section (3.0x improvement)
- Updated storage benchmarking guidance
- Reflected new compression impact analysis

### Technical Details

#### BLOCK_SIZE Optimization
- **Old** (v0.1.3): 64 KB blocks
  - High thread pool overhead on large datasets
  - Suboptimal L3 cache utilization
- **New** (v0.1.5): 4 MB blocks
  - Reduced parallel overhead (fewer blocks to process)
  - Better L3 cache hit rates on modern CPUs
  - Result: 34% throughput improvement

#### NUMA Architecture Improvements
- **Proper topology detection**: Reads `/sys/devices/system/node/nodeN/cpulist`
- **CPU affinity pinning**: `os.sched_setaffinity(0, [cpu_list])`
- **Local memory allocation**: Each process allocates on its NUMA node
- **Synchronized execution**: `multiprocessing.Barrier` ensures fair comparison

### Migration Guide

No breaking changes - existing code continues to work with 3.0x better performance.

**Optional optimization for newer CPUs:**
```python
# Override chunk size to 64 MB for Emerald Rapid, Sapphire Rapids
gen = dgen_py.Generator(
    size=100 * 1024**3,
    chunk_size=64 * 1024**2  # 64 MB (default is auto-detected)
)
```

---

## [0.1.4] - 2026-01-18

### Changed

#### Documentation Accuracy
- **README.md**: Removed projected performance numbers, added actual NUMA benchmark results
- **README.md**: Removed references to private repositories
- Fixed benchmark result reporting to match actual measured performance

### Performance Results (v0.1.4)

**Multi-NUMA Benchmarks (actual measurements):**

| System | Cores | NUMA Nodes | Throughput | Per-Core | Efficiency |
|--------|-------|------------|------------|----------|------------|
| GCP C4-16 | 16 | 1 (UMA) | 39.87 GB/s | 2.49 GB/s | 100% (baseline) |
| GCP C4-96 | 96 | 4 | 126.96 GB/s | 1.32 GB/s | 53% |
| Azure HBv5 | 368 | 16 | 188.24 GB/s | 0.51 GB/s | 20% |

**Key Findings:**
- Sub-linear scaling expected for memory-intensive workloads
- All systems exceed 80 GB/s storage testing requirements
- Documentation now reflects actual measured performance

---

## [0.1.3] - 2026-01-17

### 🚀 Major Performance Improvements

#### Zero-Copy Parallel Streaming (24x Python Performance Boost)
- **TRUE zero-copy Python API**: `fill_chunk()` now generates **directly into Python buffer** (no temporary allocation)
- **GIL release**: Uses `py.detach()` to release GIL during generation (enables true parallelism)
- **Thread pool reuse**: Created once in `DataGenerator::new()`, reused for all `fill_chunk()` calls
- **Performance results on 12-core system**:
  - Python: 43.25 GB/s (was 1.97 GB/s in v0.1.2 - **22x faster**)
  - Native Rust: 47.18 GB/s
  - Python now achieves **92% of native Rust performance**
- **Projected performance on 384-core HPC system**:
  - Python: 1,384 GB/s (**17.3x faster** than 80 GB/s storage target)
  - Native Rust: 1,511 GB/s (**18.9x faster** than storage target)

### Changed

#### Python API (`src/python_api.rs`)
- `PyGenerator::fill_chunk()`: 
  - Removed temporary buffer allocation
  - Generates directly into Python buffer via `std::slice::from_raw_parts_mut`
  - Releases GIL using `py.detach()` (replaces deprecated `py.allow_threads()`)
  - True zero-copy from Rust to Python

#### Core Generator (`src/generator.rs`)
- `DataGenerator` struct:
  - Added `max_threads: usize` field
  - Added `thread_pool: Option<rayon::ThreadPool>` field (reused across all `fill_chunk()` calls)
- `DataGenerator::new()`:
  - Creates thread pool once during initialization
  - Configures from `GeneratorConfig::max_threads`
- `fill_chunk()`:
  - Split into `fill_chunk_parallel()` (≥8 MB) and `fill_chunk_sequential()` (<8 MB)
  - Threshold: 2 blocks (8 MB) to trigger parallel path
- `fill_chunk_parallel()`:
  - Uses stored thread pool (eliminates per-call creation overhead)
  - Generates via `pool.install(|| chunk.par_chunks_mut().for_each(...))`
  - Zero-copy: generates directly into output buffer using rayon parallel iteration

### Added

#### Examples
- `examples/streaming_benchmark.rs`: Native Rust streaming benchmark (shows 47.18 GB/s)
- `python/examples/Benchmark_dgen-py_FIXED.py`: Python benchmark demonstrating zero-copy performance (43.25 GB/s)

#### Documentation
- Performance tips in README.md about optimal chunk sizes (64-256 MB)
- Technical details about thread pool reuse and zero-copy implementation

### Performance Comparison

**Development System (12 cores, UMA):**
| Method | v0.1.2 | v0.1.3 | Improvement | Per-Core |
|--------|--------|--------|-------------|----------|
| Python | 1.97 GB/s | 43.25 GB/s | **22x** | 3.60 GB/s |
| Rust | 47.18 GB/s | 47.18 GB/s | baseline | 3.93 GB/s |

**Key Insight**: Python achieves 92% efficiency vs native Rust (was only 4% in v0.1.2)

### Technical Details

#### Memory Architecture Changes
- **Old approach** (v0.1.2):
  ```rust
  let mut temp = vec![0u8; size];           // Allocate 64 MB temp buffer
  self.inner.fill_chunk(&mut temp);         // Generate into temp
  copy_nonoverlapping(temp, dst_ptr, size); // Copy 64 MB to Python buffer
  ```
  Result: 2x memory bandwidth usage, GIL held during copy

- **New approach** (v0.1.3):
  ```rust
  py.detach(|| {                            // Release GIL
      let dst = from_raw_parts_mut(buf_ptr, size);
      self.inner.fill_chunk(dst)            // Generate directly into Python buffer
  })
  ```
  Result: 1x memory bandwidth, parallel execution without GIL

#### Thread Pool Overhead Eliminated
- **Old**: Created new thread pool for every 64 MB chunk
  - On 384-core system: 384 threads × 16,000 chunks/TB = catastrophic overhead
- **New**: Thread pool created once, reused for ~16,000 chunks per TB
  - Result: Eliminated dominant bottleneck

### Breaking Changes
None - API remains fully compatible with v0.1.2

### Migration Guide
No code changes required - existing applications automatically benefit from 22x performance improvement.

**Optional optimization**: Increase chunk size to 64-256 MB for streaming workloads:
```python
# Old recommendation (still works)
gen.fill_chunk(buffer[:4*1024*1024])  # 4 MB

# New recommendation for high-performance streaming
gen.fill_chunk(buffer[:64*1024*1024])  # 64 MB - better parallelization
```

Larger chunks enable better parallelization while maintaining cache efficiency.

## [Unreleased]

### Credits
- Algorithm ported from s3dlio/src/data_gen_alt.rs
- NUMA detection from kv-cache-bench
- Built with PyO3 and Maturin

## [0.1.0] - 2026-01-08

Initial release.
