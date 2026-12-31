// tests/test_fork_data.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parent and children do not get the same random data from what the children inherit. The test has a program of its own, because
//! it forks.
#![cfg(target_os = "linux")]

use dgen_data::{DataGenerator, GeneratorConfig, RollingPool};
use std::collections::HashSet;
use std::io::Read;
use std::os::fd::FromRawFd;

const SAMPLE: usize = 4096;
const CHILDREN: usize = 4;

/// What `make` gives in the parent and in each of CHILDREN processes forked from it
fn samples(mut make: impl FnMut() -> Vec<u8>) -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    for _ in 0..CHILDREN {
        let mut ends = [0; 2];
        // SAFETY: the child makes a sample, writes it to the pipe, and ends without running anything of its parent.
        unsafe {
            assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
            let child = libc::fork();
            if child == 0 {
                let data = make();
                let written = libc::write(ends[1], data.as_ptr().cast(), data.len());
                libc::_exit((written != data.len() as isize) as i32);
            }
            libc::close(ends[1]);
            let mut data = Vec::new();
            std::fs::File::from_raw_fd(ends[0])
                .read_to_end(&mut data)
                .unwrap();
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            assert_eq!(status, 0);
            all.push(data);
        }
    }
    all.push(make());
    assert!(all.iter().all(|data| data.len() == SAMPLE));
    all
}

fn distinct(samples: &[Vec<u8>]) -> usize {
    samples.iter().collect::<HashSet<_>>().len()
}

fn generator(seed: Option<u64>) -> DataGenerator {
    DataGenerator::new(GeneratorConfig {
        size: 1 << 30,
        seed,
        ..Default::default()
    })
}

fn next(generator: &mut DataGenerator) -> Vec<u8> {
    let mut data = vec![0; SAMPLE];
    assert_eq!(generator.fill_chunk(&mut data), SAMPLE);
    data
}

/// All in one test, since a fork copies only the thread that calls it.
#[test]
fn every_process_has_data_of_its_own() {
    dgen_data::thread_local::next_slice(SAMPLE);
    let own = samples(|| dgen_data::thread_local::next_slice(SAMPLE).to_vec());
    assert_eq!(distinct(&own), CHILDREN + 1, "thread_local::next_slice");

    for compress in [1, 2] {
        let mut pool = RollingPool::new(1, compress);
        pool.next_slice(SAMPLE);
        let own = samples(|| pool.next_slice(SAMPLE).to_vec());
        assert_eq!(distinct(&own), CHILDREN + 1, "RollingPool, {compress}:1");
    }

    let mut unseeded = generator(None);
    next(&mut unseeded);
    let own = samples(|| next(&mut unseeded));
    assert_eq!(distinct(&own), CHILDREN + 1, "DataGenerator without a seed");
    unseeded.set_seed(Some(7));
    assert_eq!(
        distinct(&samples(|| next(&mut unseeded))),
        1,
        "after set_seed"
    );

    // Who gives a seed wants its data, in every process.
    let mut seeded = generator(Some(42));
    next(&mut seeded);
    assert_eq!(distinct(&samples(|| next(&mut seeded))), 1, "with a seed");
}
