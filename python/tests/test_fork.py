"""Worker processes forked after the library has started its threads (issue #10)"""

import multiprocessing
import sys

import dgen_py
import pytest

SIZE = 64 << 20  # large enough for the library's own threads


def fill(_):
    buf = bytearray(SIZE)
    return dgen_py.Generator(size=SIZE).fill_chunk(buf)


@pytest.mark.skipif(sys.platform != "linux", reason="fork is for Linux")
def test_forked_workers():
    assert fill(None) == SIZE
    with multiprocessing.get_context("fork").Pool(4) as pool:
        assert pool.map_async(fill, range(8)).get(timeout=30) == [SIZE] * 8


SMALL = 4096
WORKERS = 4
POOL = dgen_py.BufferPool()
UNSEEDED = dgen_py.Generator(size=1 << 30)


def small_data(_):
    """What a worker gets from things that it inherited"""
    buf = bytearray(SMALL)
    UNSEEDED.fill_chunk(buf)
    return (
        bytes(memoryview(dgen_py.generate_buffer(SMALL))),
        bytes(memoryview(POOL.next_slice(SMALL))),
        bytes(buf),
    )


@pytest.mark.skipif(sys.platform != "linux", reason="fork is for Linux")
def test_no_two_processes_have_the_same_data():
    small_data(None)
    everything = []
    for _ in range(WORKERS):  # one call for each new process
        with multiprocessing.get_context("fork").Pool(1) as pool:
            everything += pool.map_async(small_data, [0]).get(timeout=30)
    everything.append(small_data(None))
    for name, data in zip(("generate_buffer", "BufferPool", "Generator"), zip(*everything)):
        assert len(set(data)) == WORKERS + 1, name
