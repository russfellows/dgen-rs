# dgen-py

**Fast random data for Python and Rust: 6 to 10× as fast as NumPy on one CPU, and about 3× best against best. Zero-copy, with configurable deduplication and compression ratios**

[![Version](https://img.shields.io/badge/version-0.4.1-blue)](https://pypi.org/project/dgen-py/)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](https://github.com/russfellows/dgen-rs/blob/master/LICENSE)
[![PyPI](https://img.shields.io/pypi/v/dgen-py)](https://pypi.org/project/dgen-py/)
[![Python Version](https://img.shields.io/badge/python-3.11+-blue.svg)](https://www.python.org)
[![Tests](https://img.shields.io/badge/tests-108%20passing-success)](https://github.com/russfellows/dgen-rs)

## Features

- **Fast without tuning**: 25 to 44 GB/s on one CPU, 6 to 10× as fast as NumPy. See [Performance](#performance)
- **Many processes at once**: they share the threads that are of use, instead of each starting its own for every CPU
- **Controllable data**: `dedup_ratio` and `compress_ratio`; every 4 KiB of the data has the compression ratio you ask for
- **Streaming**: any amount of data from one reusable buffer, written straight into your memory
- **Zero-copy**: Python buffer protocol, no copies between Rust and Python
- **Reproducible**: `seed=` gives the same bytes on every machine; `set_seed()` changes or repeats a stream
- **Small objects**: `BufferPool` hands out slices of a 1 MiB buffer
- **Numeric distributions**: uniform `float32` values and normalized vectors for ML and vector databases
- **Bulk allocation**: `create_bytearrays()` makes large sets of buffers in milliseconds
- **Safe with `fork`**: also in `multiprocessing` workers
- **NUMA-aware**: with locally built packages

What is new in each version: [CHANGELOG.md](https://github.com/russfellows/dgen-rs/blob/master/CHANGELOG.md)

---

## Performance

All figures: v0.4.0 with default settings and data that does not compress.

### Compared with NumPy, Best against Best

Both make fully random bytes, each with its fastest method and the number of threads that suits it best:

| | NumPy, large server | dgen-py, large server | NumPy, smaller server | dgen-py, smaller server |
|---|:---:|:---:|:---:|:---:|
| One thread | 4.3 GB/s | **44 GB/s** (10×) | 4.1 GB/s | **25 GB/s** (6×) |
| One process, best number of threads | 248 GB/s (64 threads) | **696 GB/s** (32 threads) (2.8×) | 111 GB/s (32 threads) | **364 GB/s** (16 threads) (3.3×) |
| 16 processes, one thread each | 70 GB/s | **706 GB/s** (10×) | 54 GB/s | **354 GB/s** (6.5×) |

*Medians of three runs with 4 MiB for each call and thread; the servers are described below the next table. NumPy 2.6: `Generator(SFC64).integers()` with all
64-bit values. Its `bytes()` is slower, at most 7 GB/s. Its `random()` is faster with many threads, up to 440 GB/s on the large server, but makes
numbers from 0 to 1, in which only 53 of 64 bits are random. dgen-py: `fill_chunk()`, with a `Generator(max_threads=1)` in each thread.*

dgen-py can also make data with a given deduplication and compression ratio, which NumPy cannot.

### 1 to 64 Processes

Total speed of processes that each overwrite a buffer of their own with `fill_chunk()`; averages of three runs. The faster call size is in bold.

| Processes | Large server, 64 MiB calls | Large server, 4 MiB calls | Smaller server, 64 MiB calls | Smaller server, 4 MiB calls |
|:---:|:---:|:---:|:---:|:---:|
| 1 | **177 GB/s** | 44 GB/s | **101 GB/s** | 25 GB/s |
| 2 | **225 GB/s** | 89 GB/s | **88 GB/s** | 50 GB/s |
| 4 | **438 GB/s** | 178 GB/s | 72 GB/s | **99 GB/s** |
| 8 | **549 GB/s** | 355 GB/s | 84 GB/s | **196 GB/s** |
| 16 | **762 GB/s** | 710 GB/s | 84 GB/s | **394 GB/s** |
| 32 | 812 GB/s | **1,417 GB/s** | 83 GB/s | **484 GB/s** |
| 64 | 791 GB/s | **2,813 GB/s** | 90 GB/s | **113 GB/s** |

*Large server: 2 sockets, 576 CPUs, 768 MiB of level 3 cache. Smaller server: 2 sockets, 96 CPUs, 90 MiB of level 3 cache.*

- **Calls of 4 MiB** use one CPU for each process. The data stays in the caches, so the speed grows with the processes until the caches are full.
- **Calls of 64 MiB** use up to 32 threads, which all processes share (at least 2 each). The data goes to main memory, whose speed is the limit.

### Choosing the Call Size

The call size is the size of the buffer that you pass to `fill_chunk()` (in Rust, the length of the slice). There is no other setting:

```python
buf = bytearray(4 * 1024**2)     # calls of 4 MiB
buf = bytearray(64 * 1024**2)    # calls of 64 MiB
gen.fill_chunk(buf)              # fills the whole buffer
```

- **One or a few processes:** use 64 MiB or more.
- **Many processes, such as data loaders or MPI ranks:** use about 4 MiB.
- Calls below 32 MiB use only the calling thread. `gen.chunk_size` is 32 MiB unless you set it, which suits a single process.
- The call size does not change the data: the same seed gives the same bytes.

---

## Installation

### From PyPI (Recommended)

```bash
pip install dgen-py
```

Requires Python 3.11+. PyPI wheels are built without NUMA/hwloc so they run on all Linux distributions. For UMA and single-node cloud systems, performance is unaffected.

### Enable NUMA Support (Source Build)

```bash
# Ubuntu/Debian
sudo apt-get install libudev-dev libhwloc-dev

# RHEL/CentOS/Fedora
sudo yum install systemd-devel hwloc-devel

pip install --no-binary dgen-py dgen-py \
    --config-settings=build-args="--features python-bindings,numa,thread-pinning"
```

---

## Quick Start

Five patterns cover the most common use cases:

```python
import dgen_py
import numpy as np

# ── 1. Streaming ────────────────────────────────────────────────────────────
# Generates any amount of data with constant 32 MB memory, with several threads.
gen = dgen_py.Generator(size=100 * 1024**3)   # 100 GB total
buf = bytearray(gen.chunk_size)                # allocate one 32 MB reusable buffer

while not gen.is_complete():
    n = gen.fill_chunk(buf)                    # fills buf in-place, returns bytes written
    if n == 0:
        break
    output.write(memoryview(buf)[:n])          # or upload to S3, send over network, etc.

# ── 2. Small slices (< 1 MB objects) ────────────────────────────────────────
# BufferPool generates one 1 MB block and serves zero-copy slices from it.
# No re-generation until the block is exhausted; ideal for tight per-object loops.
pool = dgen_py.BufferPool(dedup_ratio=1.0, compress_ratio=1.0)

for _ in range(10_000):
    obj = pool.next_slice(64 * 1024)           # 64 KB zero-copy BytesView; pool auto-refills
    storage_client.put(obj)

# For one-off slices, generate_buffer() uses the same pool automatically:
buf = dgen_py.generate_buffer(256 * 1024)      # 256 KB, zero-copy, no setup needed

# ── 3. Bulk buffer allocation ────────────────────────────────────────────────
# create_bytearrays() reserves the memory without zeroing it first.
# Python: [bytearray(32*1024**2) for _ in range(768)] takes seconds or more.
# dgen-py: direct C API (PyByteArray_Resize) from Rust — completes in milliseconds.
n_chunks = 768
chunk_sz  = 32 * 1024**2                       # 32 MB each → 24 GB total

buffers = dgen_py.create_bytearrays(count=n_chunks, size=chunk_sz)

gen = dgen_py.Generator(size=n_chunks * chunk_sz)
for buf in buffers:
    gen.fill_chunk(buf)                        # fill all buffers at full parallel speed

# ── 4. Seed and reset ────────────────────────────────────────────────────────
# seed= makes output reproducible across runs.
# set_seed() resets or alternates streams without recreating the Generator.
gen = dgen_py.Generator(size=100 * 1024**3, seed=42)
buf = bytearray(gen.chunk_size)

gen.fill_chunk(buf)        # stream A — deterministic, same every run with seed=42
gen.set_seed(99)           # switch to a different stream
gen.fill_chunk(buf)        # stream B
gen.set_seed(42)           # rewind back to the beginning of stream A
gen.fill_chunk(buf)        # identical bytes to the very first fill_chunk above

# ── 5. Numeric distributions (ML / vector-database data) ───────────────────
# Actual float32 values with a defined distribution, not raw bytes.
# Uses several threads; see Pattern 4 below.
view = dgen_py.generate_uniform_vectors(rows=1_000_000, dim=1536)
vectors = np.frombuffer(view, dtype=np.float32).reshape(1_000_000, 1536)
```

See [API Usage](#api-usage) below for detailed options on each pattern.

---

## API Usage

Four patterns cover the main cases. Choose based on object size and concurrency.

### Pattern 1 — Streaming: one process, several threads (`Generator + fill_chunk`)

One `Generator` per process with `max_threads=None`. The global Rayon pool parallelises
each `fill_chunk()` call of 32 MiB or more across up to 32 threads using 1 MiB Xoshiro256++ blocks.
Best for large objects and single-process bulk generation.

```python
gen = dgen_py.Generator(
    size=100 * 1024**3,      # total bytes to generate
    dedup_ratio=1.0,         # 1.0 = no dedup, 2.0 = 2:1, i.e. 50% of data is duplicate, etc.
    compress_ratio=1.0,      # 1.0 = incompressible, 2.0 = 2:1 compressible
    numa_mode="auto",        # auto-detect topology
    max_threads=None,        # up to 32 threads, shared with other processes
    # chunk_size=64*1024**2  # optional: override default 32 MB
)
buf = bytearray(gen.chunk_size)
while not gen.is_complete():
    n = gen.fill_chunk(buf)
    if n == 0:
        break
    output.write(memoryview(buf)[:n])
```

### Pattern 2 — Concurrent: N processes, 1 thread each (`max_threads=1`)

Each process creates its own `Generator(max_threads=1)` — pure sequential Xoshiro256++
per process, no inter-process pool contention. Ideal for DLIO DataLoader workers and multi-threaded server benchmarks.

```python
# Each Python process (e.g. DLIO DataLoader worker):
gen = dgen_py.Generator(size=256 * 1024**3, max_threads=1)
buf = bytearray(object_size)
while generating:
    gen.fill_chunk(buf)
    output.write(buf)
```

### Pattern 3 — Small Objects < 1 MB: `BufferPool`

For high-frequency small-object workloads (JPEG/PNG images, NPZ shards, etc.),
`BufferPool` generates one 1 MB backing block and serves zero-copy slices with no
re-generation overhead until exhausted.

`generate_buffer(size)` uses a thread-local pool automatically for `size < 1 MB` —
no code change needed for existing single-threaded callers.

```python
# Automatic (single-threaded, no changes needed)
buf = dgen_py.generate_buffer(64 * 1024)   # BytesView, zero-copy, from pool

# Explicit pool for tight loops, multiple helpers, or custom config
pool = dgen_py.BufferPool(dedup_ratio=1.0, compress_ratio=1.0)

for _ in range(10_000):
    obj = pool.next_slice(64 * 1024)       # zero-copy; refills automatically
    storage_client.put(obj)

# Change characteristics mid-stream (forces one pool refill, then continues zero-copy)
pool.reconfigure(compress_ratio=4.0)

print(pool.remaining)       # bytes left before next refill (0..1_048_576)
print(pool.compress_ratio)  # current compress factor
```

**When to use `BufferPool` vs `generate_buffer()`:**

| Scenario | Best choice |
|----------|-------------|
| Existing code, objects < 1 MB | `generate_buffer()` — automatic, no code change |
| New code, tight loop, many small objects | `BufferPool` — explicit, identical performance |
| Objects ≥ 1 MB | Either — both use the same large-object bypass path |
| NUMA-pinned workloads | `generate_buffer(..., numa_node=N)` — pool bypassed per design |

### Pattern 4 — Numeric Distributions: ML / vector-database data

For workloads that need actual **floating-point values with a defined
distribution** — not raw bytes — rather than NumPy. Built for cases like
vector-database benchmarks (embeddings) and other ML data-generation
paths where the existing byte-oriented API (`generate_buffer`,
`Generator`) isn't a valid substitute: naively reinterpreting random
bytes as `float32` produces NaN/Inf and unbounded values.

```python
import dgen_py
import numpy as np

# ── Uniform float32 generation ──────────────────────────────────────────────
# count is an ELEMENT count (not bytes) — deliberately distinct from
# generate_buffer's byte-count `size`.
view = dgen_py.generate_uniform(1_000_000, low=0.0, high=1.0)
arr = np.frombuffer(view, dtype=np.float32)          # zero-copy, flat array

# ── L2-normalize an existing float32 buffer, in place ───────────────────────
buf = bytearray(dgen_py.generate_uniform(1_000 * 128))
dgen_py.normalize_rows(buf, dim=128)                  # every row -> unit L2 norm
mat = np.frombuffer(buf, dtype=np.float32).reshape(1_000, 128)

# ── Fused generate + normalize — the fast path for vector data ─────────────
# One Rust call: no Python round-trip between generation and normalization.
view = dgen_py.generate_uniform_vectors(rows=1_000_000, dim=1536)
vectors = np.frombuffer(view, dtype=np.float32).reshape(1_000_000, 1536)
```

`generate_uniform_vectors` replaces `np.random.random((n, dim)).astype(np.float32)`, `np.linalg.norm` and the division, which NumPy does on one
thread. With all its threads, dgen-py is 18 to 25× as fast: 100,000 vectors of 1,536 dimensions take 37 ms instead of 739 on the large server, 1,000,000 take 297 ms instead of 7,390. `max_threads=` sets
the number of threads of a call.

**Design notes:**
- All three functions return `BytesView` (never a NumPy array) and use a
  flat namespace — consistent with the rest of dgen-py rather than
  adopting NumPy's API shape. See
  [`docs/DESIGN_NUMERIC_DISTRIBUTIONS.md`](https://github.com/russfellows/dgen-rs/blob/master/docs/DESIGN_NUMERIC_DISTRIBUTIONS.md)
  for the full design writeup and rationale.
- `normalize_rows()` is L2-only in v1, accepts any writable, C-contiguous
  `float32` NumPy array or raw-byte buffer (`bytearray`, `memoryview`,
  dgen-py's own `BytesView`) — other typed buffers (e.g. `float64`) are
  rejected with `ValueError`, never silently byte-reinterpreted. A
  zero-norm row is left unchanged rather than turned into NaN.
- `generate_uniform_vectors(..., normalize=False)` skips normalization
  entirely when you just want raw uniform-distributed vectors.

### Bulk Pre-Allocation: `create_bytearrays`

When you need all data in RAM before writing (DLIO benchmark, batch loaders):

```python
total   = 24 * 1024**3   # 24 GB
chunk   = 32 * 1024**2   # 32 MB per chunk
n       = total // chunk  # 768 chunks

# milliseconds instead of seconds: the memory is not zeroed first, as bytearray(chunk) does
buffers = dgen_py.create_bytearrays(count=n, size=chunk)

gen = dgen_py.Generator(size=total, max_threads=None)
for buf in buffers:
    gen.fill_chunk(buf)

for buf in buffers:
    f.write(buf)
```

Uses Python C API (`PyByteArray_Resize`) directly from Rust; for 32 MB chunks glibc
uses `mmap` (≥128 KB threshold) for zero-copy page allocation.

### Reproducible Data: `seed` and `set_seed`

```python
# Same seed → identical bytes every run
gen1 = dgen_py.Generator(size=10 * 1024**3, seed=12345)
gen2 = dgen_py.Generator(size=10 * 1024**3, seed=12345)
# gen1 and gen2 produce IDENTICAL streams

# No seed → different data each run (default)
gen3 = dgen_py.Generator(size=10 * 1024**3)

# set_seed() resets or alternates streams without recreating Generator
gen = dgen_py.Generator(size=100 * 1024**3, seed=1111)
buf = bytearray(10 * 1024**2)

gen.set_seed(1111); gen.fill_chunk(buf)  # Pattern A
gen.set_seed(2222); gen.fill_chunk(buf)  # Pattern B
gen.set_seed(1111); gen.fill_chunk(buf)  # SAME as first chunk — Pattern A
```

**Use cases:** RAID stripe testing with alternating patterns, multi-phase AI/ML workloads,
reproducible CI/CD benchmarks, stream reset without Generator recreation.

### Data Characteristics: `dedup_ratio` and `compress_ratio`

Choose based on the workload you are testing — not performance:

| `compress_ratio` | Data character | Typical use |
|:---:|---|---|
| 1.0 | Incompressible (encrypted, archives) | Test compression engines accurately |
| 2.0 | 2:1 compressible (text, logs) | Realistic mixed workloads |
| 4.0+ | Highly compressible | Dedup/compress stress tests |

The ratio holds in every 4 KiB of the data, so storage finds it whatever unit it compresses in.

Use a ratio above 1 only if you want to measure with data that compresses: it inflates the results of systems that compress.

### Threads

Calls below 32 MiB are done by the calling thread. Larger ones use a pool of threads that the whole process shares. Its size, in this order:

1. `DGEN_THREADS` environment variable
2. `RAYON_NUM_THREADS` environment variable
3. Automatic: all processes that make large calls at the time share 32 threads, or one for each CPU if that is fewer; each has at least 2. They are
   counted every second (by files in `/tmp/dgen-<uid>/`), and a process that has been idle for 3 seconds does not count.

More threads are slower, also on machines with hundreds of CPUs, because the memory is the limit.

### `thread_local` Module (Rust API)

Canonical zero-copy API for async HTTP servers — eliminates `thread_local! { RefCell<RollingPool> }` boilerplate:

```rust
use dgen_data::thread_local::next_slice;

fn get_chunk(chunk_size: usize) -> bytes::Bytes {
    next_slice(chunk_size)   // zero-copy Arc slice, no re-seeding, no locking
}
```

### System Information

```python
info = dgen_py.get_system_info()
if info:
    print(f"NUMA nodes: {info['num_nodes']}")
    print(f"Physical cores: {info['physical_cores']}")
    print(f"Deployment: {info['deployment_type']}")
```

### Multi-Process NUMA

For maximum throughput on multi-socket systems, run **one Python process per NUMA node**
pinned to local cores via `os.sched_setaffinity()`.

```python
gen = dgen_py.Generator(size=..., numa_mode="auto", numa_node=0)  # bind to node 0
```

See [`python/examples/benchmark_numa_multiprocess_v2.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/benchmark_numa_multiprocess_v2.py)
for the complete multi-process implementation.

---

## Python Example Files

| File | Category | Description |
|------|----------|-------------|
| [`Benchmark_dgen-py_FIXED.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/Benchmark_dgen-py_FIXED.py) | Benchmark | Streaming throughput: 32 MB vs 64 MB chunks, 100 GB × 3 runs |
| [`bench_generation_speeds.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/bench_generation_speeds.py) | Benchmark | Comprehensive: fill_chunk, generate_buffer, create_bytearrays, file streaming |
| [`test_small_object_v023.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/test_small_object_v023.py) | Test + Bench | BufferPool correctness checks + per-object speed vs NumPy |
| [`test_set_seed_method.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/test_set_seed_method.py) | Test | `set_seed()` correctness and stream alternation |
| [`test_seed_reproducibility.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/test_seed_reproducibility.py) | Test | `seed=` determinism across runs |
| [`benchmark_numa_multiprocess_v2.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/benchmark_numa_multiprocess_v2.py) | Multi-NUMA | One-process-per-node architecture with `os.sched_setaffinity()` |
| [`storage_benchmark.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/storage_benchmark.py) | Storage | End-to-end: generation → file / S3 write |
| [`numeric_distributions_demo.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/numeric_distributions_demo.py) | Demo + Bench | `generate_uniform`, `normalize_rows`, `generate_uniform_vectors` — usage + speedup vs NumPy |
| [`test_chunk_sizes.py`](https://github.com/russfellows/dgen-rs/blob/master/python/examples/test_chunk_sizes.py) | Benchmark | `Generator` streaming throughput across chunk sizes (4-128 MB) |

---

## Architecture

### Core Design

- **1 MiB internal blocks** (`BLOCK_SIZE`): the unit of deduplication, and of work for the threads
- **Xoshiro256++**, 8 streams side by side with AVX-512 or AVX2 (the same bytes without them); each block has a seed of its own
- **One thread pool** for each process, started with the first large call
- **Data too large for the caches** is written past them, straight to memory
- **Zero-copy Python buffer protocol**: GIL released during generation (true parallelism); memoryview creation < 0.001 ms

### NUMA Architecture

One Python process per NUMA node; each process allocates memory locally and pins to local cores.
The PyPI wheel omits hwloc for broad compatibility; source builds enable full topology detection
via [hwlocality](https://crates.io/crates/hwlocality).

---

## Use Cases

- **Storage benchmarking**: generate realistic dedup/compress workloads faster than storage can take them
- **AI/ML data loading**: simulate DLIO, NPZ, and checkpoint read pipelines
- **Network testing**: high-throughput data sources with constant memory footprint
- **Compression/dedup validation**: exact control over data compressibility and dedup ratio
- **Reproducible CI/CD**: identical workloads across test runs via `seed=`

---

## License

Dual-licensed under MIT OR Apache-2.0

## Credits

- Built with [PyO3](https://pyo3.rs/) and [Maturin](https://www.maturin.rs/)
- NUMA topology via [hwlocality](https://crates.io/crates/hwlocality)
- Xoshiro256++ from the [rand](https://crates.io/crates/rand) crate

