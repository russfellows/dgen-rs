// tests/test_fill_chunk_pieces.rs
//
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The bytes of a stream depend on the seed and on their place in the stream, and on nothing else: not on how the stream is
//! cut into calls, nor on the number of threads (issue #11).

use dgen_data::constants::PARALLEL_MIN_BYTES;
use dgen_data::{generate_data, DataGenerator, GeneratorConfig, NumaMode, BLOCK_SIZE};
use std::collections::HashSet;

fn generator(size: usize, threads: usize, dedup: usize, compress: usize) -> DataGenerator {
    DataGenerator::new(config(size, threads, dedup, compress))
}

fn config(size: usize, threads: usize, dedup: usize, compress: usize) -> GeneratorConfig {
    GeneratorConfig {
        size,
        dedup_factor: dedup,
        compress_factor: compress,
        numa_mode: NumaMode::Disabled,
        max_threads: Some(threads),
        numa_node: None,
        block_size: None,
        seed: Some(7),
    }
}

/// The stream, asked for in calls of these sizes in turn, each into a buffer that held `before`.
fn stream(mut g: DataGenerator, size: usize, calls: &[usize], before: u8) -> Vec<u8> {
    let mut all = Vec::with_capacity(size);
    for call in calls.iter().cycle() {
        let mut piece = vec![before; *call];
        let written = g.fill_chunk(&mut piece);
        if written == 0 {
            break;
        }
        all.extend_from_slice(&piece[..written]);
    }
    assert_eq!(all.len(), size);
    all
}

#[test]
fn a_stream_has_the_same_bytes_however_it_is_cut_and_however_many_threads_make_it() {
    let half = BLOCK_SIZE / 2;
    // Above PARALLEL_MIN_BYTES, so that the calls of the whole and of 33 MiB may use several threads.
    let size = PARALLEL_MIN_BYTES + 3 * BLOCK_SIZE + 12_345;
    let cuts: [&[usize]; 5] = [
        &[size],
        &[half, 3 * BLOCK_SIZE + half],
        &[half, PARALLEL_MIN_BYTES + BLOCK_SIZE],
        &[5 * BLOCK_SIZE + 1, 100],
        &[BLOCK_SIZE + half + 7],
    ];
    for (dedup, compress) in [(1, 1), (1, 2), (3, 1), (3, 3)] {
        let expected = stream(generator(size, 1, dedup, compress), size, &[BLOCK_SIZE], 0);
        for threads in [1, 4] {
            for cut in cuts {
                for before in [0x00, 0xFF] {
                    let g = generator(size, threads, dedup, compress);
                    assert!(
                        stream(g, size, cut, before) == expected,
                        "dedup {dedup}, compress {compress}, {threads} threads, calls of {cut:?}"
                    );
                }
            }
        }
    }
}

/// Issue #11: with several threads, a call that started partway through a block left bytes unwritten.
#[test]
fn a_call_that_starts_partway_through_a_block_writes_every_byte() {
    for threads in [1, 4] {
        let mut g = generator(4 * BLOCK_SIZE, threads, 1, 1);
        g.fill_chunk(&mut vec![0u8; BLOCK_SIZE / 2]);
        let mut second = vec![0xAAu8; 3 * BLOCK_SIZE + BLOCK_SIZE / 2];
        assert_eq!(g.fill_chunk(&mut second), second.len());
        let unwritten = second
            .chunks(4096)
            .filter(|page| page.iter().all(|b| *b == 0xAA))
            .count();
        assert_eq!(unwritten, 0, "pages never written with {threads} threads");
    }
}

/// The share of zeros is what the compression ratio asks for, for an object that fits in a block and for one that does not.
#[test]
fn the_compressible_share_is_as_asked() {
    let half = BLOCK_SIZE / 2;
    for size in [
        10_000,
        BLOCK_SIZE,
        BLOCK_SIZE + half,
        4 * BLOCK_SIZE + half,
        8 * BLOCK_SIZE,
    ] {
        for compress in [1, 2, 4] {
            let data = stream(generator(size, 1, 1, compress), size, &[size], 0xFF);
            let zeros = data.iter().filter(|b| **b == 0).count() as f64 / size as f64;
            // Of the random part, one byte in 256 is zero too.
            let share = 1.0 - 1.0 / compress as f64;
            let expected = share + (1.0 - share) / 256.0;
            assert!(
                (zeros - expected).abs() < 0.01,
                "{size} at {compress}:1: {zeros:.3}"
            );
        }
    }
}

/// One call for all of it gives the same bytes as the stream.
#[test]
fn the_whole_and_the_stream_are_the_same() {
    for size in [
        700,
        10_000,
        BLOCK_SIZE + 1,
        PARALLEL_MIN_BYTES + BLOCK_SIZE / 2,
    ] {
        for (dedup, compress) in [(1, 1), (2, 3)] {
            for threads in [1, 4] {
                let whole = generate_data(config(size, threads, dedup, compress));
                let streamed = stream(generator(size, 1, dedup, compress), size, &[size], 0);
                assert!(
                    whole.as_slice() == streamed,
                    "{size} bytes, {dedup}, {compress}, {threads}"
                );
            }
        }
    }
}

fn blocks(data: &[u8]) -> HashSet<&[u8]> {
    data.chunks(BLOCK_SIZE).collect()
}

/// Programs often count their seeds up, one for each object.
#[test]
fn objects_with_neighbouring_seeds_have_no_block_in_common() {
    let size = 8 * BLOCK_SIZE;
    let make = |seed| {
        let mut c = config(size, 1, 1, 1);
        c.seed = Some(seed);
        stream(DataGenerator::new(c), size, &[size], 0)
    };
    let (a, b) = (make(1000), make(1001));
    assert!(blocks(&a).is_disjoint(&blocks(&b)));
}

#[test]
fn after_a_reset_every_block_is_a_new_one_again() {
    let size = 4 * BLOCK_SIZE;
    let mut g = generator(size, 1, 1, 1);
    let mut data = vec![0u8; size];
    g.fill_chunk(&mut data[..3 * BLOCK_SIZE]);
    g.set_seed(Some(9));
    g.reset();
    assert_eq!(g.fill_chunk(&mut data), size);
    assert_eq!(blocks(&data).len(), 4);
}

/// Storage compresses in units of its own, 4 KiB or more. Each must find the ratio that was asked, wherever it begins, and never
/// zeros alone: those it may not store at all.
#[test]
fn every_unit_of_4_kib_or_more_has_the_ratio_that_was_asked() {
    let size = 3 * BLOCK_SIZE + BLOCK_SIZE / 2;
    for compress in [2, 3, 4] {
        for data in [
            stream(generator(size, 1, 1, compress), size, &[123_457], 0xFF),
            generate_data(config(size, 1, 1, compress))
                .as_slice()
                .to_vec(),
        ] {
            for unit in [4096, 8192, 32 << 10, 128 << 10] {
                for (n, part) in data.chunks_exact(unit).enumerate() {
                    let zeros = part.iter().filter(|b| **b == 0).count() as f64 / unit as f64;
                    let share = 1.0 - 1.0 / compress as f64;
                    let expected = share + (1.0 - share) / 256.0;
                    assert!(
                        (zeros - expected).abs() < 0.02,
                        "{compress}:1, unit {n} of {unit}: {zeros:.3}"
                    );
                }
            }
        }
    }
}
