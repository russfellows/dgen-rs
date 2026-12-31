// src/cache.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! When data is too large for the caches, and how it is then written.
//!
//! A CPU that writes to memory reads the old content into its cache first. For data that stays in the cache that is right. Data that
//! does not fit goes over the memory bus twice, and streaming stores, which go past the cache, take half of the traffic. In the
//! cache they are up to three times slower. So the size of the last-level caches decides.

use crate::constants::{STREAM_ABOVE_ALL_CACHES, STREAM_ABOVE_ONE_CACHE};
use std::collections::HashMap;
use std::mem::MaybeUninit;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The level 3 caches of this machine, in bytes
#[derive(Debug, Clone, Copy, PartialEq)]
struct Caches {
    one: usize,
    all: usize,
}

const NOT_READ_YET: usize = usize::MAX;
static ONE: AtomicUsize = AtomicUsize::new(0);
static ALL: AtomicUsize = AtomicUsize::new(NOT_READ_YET);

/// Read once and kept. Threads that ask at the same time all read them: were they to wait for the first, a process forked at that
/// moment would wait for ever.
fn caches() -> Option<Caches> {
    let mut all = ALL.load(Ordering::Acquire);
    if all == NOT_READ_YET {
        let read = read_caches(Path::new("/sys/devices/system/cpu"));
        all = read.map_or(0, |caches| caches.all);
        ONE.store(read.map_or(0, |caches| caches.one), Ordering::Relaxed);
        ALL.store(all, Ordering::Release);
    }
    let one = ONE.load(Ordering::Relaxed);
    (all > 0).then_some(Caches { one, all })
}

/// What the kernel says; None if it does not (another system, or a virtual machine without this).
fn read_caches(cpus: &Path) -> Option<Caches> {
    const LAST_LEVEL: &str = "3";
    // Each cache is listed with every CPU that shares it.
    let mut sizes = HashMap::new();
    for cpu in std::fs::read_dir(cpus).ok()?.flatten() {
        let Ok(caches) = std::fs::read_dir(cpu.path().join("cache")) else {
            continue;
        };
        for cache in caches.flatten() {
            let read = |name: &str| {
                let text = std::fs::read_to_string(cache.path().join(name)).ok()?;
                Some(text.trim().to_string())
            };
            if read("level").as_deref() != Some(LAST_LEVEL) {
                continue;
            }
            let kib = read("size").and_then(|s| s.strip_suffix('K')?.parse::<usize>().ok());
            if let (Some(shared_by), Some(kib)) = (read("shared_cpu_list"), kib) {
                sizes.insert(shared_by, kib * 1024);
            }
        }
    }
    Some(Caches {
        one: *sizes.values().max()?,
        all: sizes.values().sum(),
    })
}

/// Whether to write past the caches, if each of `processes` processes writes `bytes` again and again.
pub(crate) fn too_large(bytes: usize, processes: usize) -> bool {
    // Only there is `copy_past_cache` what it says.
    cfg!(target_arch = "x86_64") && caches().is_some_and(|caches| exceeds(caches, bytes, processes))
}

fn exceeds(caches: Caches, bytes: usize, processes: usize) -> bool {
    bytes > caches.one.saturating_mul(STREAM_ABOVE_ONE_CACHE)
        || bytes.saturating_mul(processes) > caches.all.saturating_mul(STREAM_ABOVE_ALL_CACHES)
}

/// Copy `from` to `to`, past the cache except for parts of cache lines at the ends. Call [`finish`] before another thread may read it.
pub(crate) fn copy_past_cache(to: &mut [MaybeUninit<u8>], from: &[MaybeUninit<u8>]) {
    assert_eq!(to.len(), from.len());
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_stream_si128};
        const LINE: usize = 64;
        const PART: usize = size_of::<__m128i>();
        let head = to.as_ptr().align_offset(LINE).min(to.len());
        let (first, rest) = to.split_at_mut(head);
        let (from_first, from_rest) = from.split_at(head);
        first.copy_from_slice(from_first);
        let lines = rest.len() / LINE * LINE;
        let (whole, last) = rest.split_at_mut(lines);
        let (from_whole, from_last) = from_rest.split_at(lines);
        for at in (0..lines).step_by(PART) {
            // SAFETY: both have `lines` bytes, a multiple of PART, and `whole` begins on a cache line. Every x86-64 CPU can do this.
            unsafe {
                let part = _mm_loadu_si128(from_whole.as_ptr().add(at).cast());
                _mm_stream_si128(whole.as_mut_ptr().add(at).cast(), part);
            }
        }
        last.copy_from_slice(from_last);
    }
    #[cfg(not(target_arch = "x86_64"))]
    to.copy_from_slice(from);
}

/// All that was written past the cache can be seen by others after this.
pub(crate) fn finish() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: every x86-64 CPU can do this.
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fill::as_uninit;

    const MIB: usize = 1 << 20;

    /// What was measured to be faster: machines with 24 caches of 32 MiB, and with 2 of 45.
    #[test]
    fn it_streams_where_that_was_measured_to_be_faster() {
        let large = Caches {
            one: 32 * MIB,
            all: 768 * MIB,
        };
        let small = Caches {
            one: 45 * MIB,
            all: 90 * MIB,
        };
        for (caches, mib, processes, streams) in [
            (large, 64, 1, false),
            (large, 128, 1, true),
            (large, 32, 32, false),
            (large, 64, 16, false),
            (large, 64, 32, true),
            (large, 128, 8, true),
            (large, 32, 64, true),
            (small, 64, 1, false),
            (small, 128, 1, false),
            (small, 256, 1, true),
            (small, 64, 2, false),
            (small, 64, 8, true),
        ] {
            assert_eq!(
                exceeds(caches, mib * MIB, processes),
                streams,
                "{caches:?} {mib} MiB, {processes}"
            );
        }
        assert!(exceeds(large, usize::MAX, usize::MAX));
    }

    #[test]
    fn a_shared_cache_counts_once() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(read_caches(root.path()), None);
        for (cpu, level, size, shared) in [
            (0, "3", "32768K", "0-1"),
            (1, "3", "32768K", "0-1"),
            (2, "3", "32768K", "2-3"),
            (2, "2", "1024K", "2"),
        ] {
            let dir = root.path().join(format!("cpu{cpu}/cache/index{level}"));
            std::fs::create_dir_all(&dir).unwrap();
            for (name, text) in [
                ("level", level),
                ("size", size),
                ("shared_cpu_list", shared),
            ] {
                std::fs::write(dir.join(name), format!("{text}\n")).unwrap();
            }
        }
        std::fs::create_dir(root.path().join("cpufreq")).unwrap();
        let expected = Caches {
            one: 32 * MIB,
            all: 64 * MIB,
        };
        assert_eq!(read_caches(root.path()), Some(expected));
    }

    #[test]
    fn a_copy_past_the_cache_is_a_copy_wherever_it_lies() {
        let from: Vec<u8> = (0..1000).map(|n| (n % 251) as u8).collect();
        for start in 0..70 {
            for len in [0, 1, 15, 16, 63, 64, 65, 200, 900] {
                let mut to = vec![0xFFu8; 1000];
                let mut source = from[7..7 + len].to_vec();
                copy_past_cache(
                    as_uninit(&mut to[start..start + len]),
                    as_uninit(&mut source),
                );
                finish();
                assert_eq!(to[start..start + len], from[7..7 + len]);
                assert!(to[..start]
                    .iter()
                    .chain(&to[start + len..])
                    .all(|b| *b == 0xFF));
            }
        }
    }
}
