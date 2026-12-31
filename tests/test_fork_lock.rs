// tests/test_fork_lock.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A process that is forked in the very moment in which another thread of its parent looks after the thread pool. The test has a
//! program of its own, because it forks and because it must be the first to use the pool.
#![cfg(target_os = "linux")]

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

/// Long enough for a slow machine; a child that waits for its parent's lock waits for ever.
const PATIENCE: Duration = Duration::from_secs(20);
/// A call that uses the pool
const LARGE: usize = 64 << 20;

/// Removes the pipe in any case: a process that gets our number later would wait at it.
struct Pipe(std::path::PathBuf);

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn fill() -> bool {
    let mut data = vec![0u8; LARGE];
    dgen_data::fill_random(&mut data, 1);
    dgen_data::global_pool().current_num_threads() > 0 && data[LARGE - 8..] != [0; 8]
}

#[test]
fn a_child_does_not_wait_for_a_lock_that_its_parent_held() {
    // The file with which a process says that it is active. As a pipe that nobody reads, it holds a thread that writes to it
    // where it is: inside the library, with the pool locked.
    let uid = unsafe { libc::geteuid() };
    let dir = std::path::PathBuf::from(format!("/tmp/dgen-{uid}"));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(std::process::id().to_string());
    let _ = std::fs::remove_file(&file);
    let name = CString::new(file.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let pipe = Pipe(file.clone());
    let held = std::thread::spawn(|| dgen_data::global_pool().current_num_threads());
    std::thread::sleep(Duration::from_millis(500));
    assert!(!held.is_finished(), "the thread must be inside the library");

    // SAFETY: the child only uses the library, and ends without running anything of its parent.
    let child = unsafe { libc::fork() };
    if child == 0 {
        let good = std::panic::catch_unwind(fill).unwrap_or(false);
        unsafe { libc::_exit(if good { 0 } else { 1 }) };
    }
    let start = Instant::now();
    let mut status = 0;
    let mut ended = false;
    while !ended && start.elapsed() < PATIENCE {
        ended = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) } == child;
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ended {
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, &mut status, 0);
        }
    }

    // Let the thread go on, and see that the parent is well.
    let read = std::fs::read(&file);
    assert!(held.join().unwrap() > 0);
    drop(pipe);
    assert!(read.is_ok() && fill());
    assert!(ended, "the child hung");
    assert_eq!(status, 0, "the child failed");
}
