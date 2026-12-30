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
