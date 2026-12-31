// tests/test_fork.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A process that is forked after the library has started its threads, as Python's multiprocessing does (issue #10). The test
//! has a program of its own, because it forks.
#![cfg(target_os = "linux")]

use dgen_data::constants::PARALLEL_MIN_BYTES;
use dgen_data::{DataGenerator, GeneratorConfig, NumaMode};

/// Large enough for the library's own threads
fn fill() -> bool {
    let size = 2 * PARALLEL_MIN_BYTES;
    let mut data = vec![0u8; size];
    let mut generator = DataGenerator::new(GeneratorConfig {
        size,
        dedup_factor: 1,
        compress_factor: 1,
        numa_mode: NumaMode::Disabled,
        max_threads: Some(8),
        numa_node: None,
        block_size: None,
        seed: Some(1),
    });
    generator.fill_chunk(&mut data) == size && data[size - 64..] != [0; 64]
}

/// Fork, and in the child fork `generations - 1` times more. Each uses the library.
fn fork(generations: u32) {
    const SECONDS: u32 = 20;
    // SAFETY: the child only fills memory and ends without running anything of this program.
    unsafe {
        let child = libc::fork();
        assert!(child >= 0);
        if child == 0 {
            libc::alarm(SECONDS); // ends the child if it hangs
            let filled = fill();
            if generations > 1 {
                fork(generations - 1);
            }
            libc::_exit(if filled { 0 } else { 1 });
        }
        let mut status = 0;
        assert_eq!(libc::waitpid(child, &mut status, 0), child);
        assert!(
            libc::WIFEXITED(status),
            "the child hung, or crashed: status {status:#x}"
        );
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }
}

#[test]
fn a_forked_process_and_its_children_can_use_the_library() {
    assert!(fill());
    fork(2);
    assert!(fill());
}
