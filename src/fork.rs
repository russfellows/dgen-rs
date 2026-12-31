// src/fork.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether this process was forked. A forked process has a copy of everything its parent had: random data made in advance, and the
//! seeds of what comes next. To use them would give parent and child, and all children, the same data.
//!
//! Nothing here waits for a lock or for a first call to end, since a child could wait for a thread that only its parent has.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Counted up in the child of every fork
static FORKS: AtomicU64 = AtomicU64::new(0);
static WATCHING: AtomicBool = AtomicBool::new(false);

/// Changes with every fork between this process and the first that asked. Costs two reads of memory.
pub(crate) fn forks() -> u64 {
    if !WATCHING.load(Ordering::Acquire) {
        watch();
    }
    FORKS.load(Ordering::Relaxed)
}

/// Two threads may both do this; then a fork counts twice, which does not matter.
fn watch() {
    #[cfg(target_os = "linux")]
    {
        extern "C" fn count() {
            FORKS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: `count` lives as long as the program and only adds to an atomic, which is allowed in a child. Should this fail, for
        // want of memory, forks are not noticed.
        unsafe { libc::pthread_atfork(None, None, Some(count)) };
    }
    WATCHING.store(true, Ordering::Release);
}
