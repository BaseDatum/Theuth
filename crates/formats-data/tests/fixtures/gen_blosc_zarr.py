"""Regenerate the Blosc Zarr fixtures (C-Blosc via numcodecs; only used to write the fixtures).

    uv venv -p 3.12 .v2 && uv pip install -p .v2/bin/python "zarr<3" "numcodecs<0.16" numpy
    uv venv -p 3.12 .v3 && uv pip install -p .v3/bin/python "zarr>=3" numpy
    .v2/bin/python gen_blosc_zarr.py v2 && .v3/bin/python gen_blosc_zarr.py v3

Every compressed array has an uncompressed twin at the same path in raw_v2.zarr / raw_v3.zarr, and its values
follow `expected(name, shape, dtype)` so tests can check exact values too.
"""

import os
import shutil
import sys

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))


def expected(shape, dtype):
    n = int(np.prod(shape))
    i = np.arange(n, dtype=np.int64)
    if np.dtype(dtype).kind == "f":
        v = np.sin(i / 7.0) * 100.0 + i * 0.25
    elif np.dtype(dtype) == np.uint8:
        v = (i * 31) % 251
    elif np.dtype(dtype) == np.int16:
        v = (i % 1000) - 500
    else:
        v = ((i * 7919) % 100003) - 50000
    return v.astype(dtype).reshape(shape)


def arrays():
    """(name, shape, chunks, dtype, cname, shuffle(0/1/2), blocksize, order)"""
    out = []
    for cname in ["blosclz", "lz4", "lz4hc", "zlib", "zstd"]:
        for shuf in [0, 1, 2]:
            out.append((f"{cname}_s{shuf}", (40, 24), (20, 12), "<f8", cname, shuf, 0, "C"))
    # Several blocks per chunk plus a short leftover block (256-byte blocks, 4-byte items).
    out.append(("i4_blocks", (50, 30), (25, 30), "<i4", "lz4", 1, 256, "C"))
    out.append(("i4_blocks_bit", (50, 30), (25, 30), "<i4", "blosclz", 2, 256, "C"))
    # Element count per chunk not a multiple of 8 (bitshuffle leftovers), edge chunks.
    out.append(("i2_odd_bit", (13, 7), (5, 5), "<i2", "zstd", 2, 0, "C"))
    out.append(("u1_shuffle", (64, 64), (32, 64), "|u1", "zlib", 1, 0, "C"))
    out.append(("f8_forder", (30, 20), (16, 16), "<f8", "zstd", 1, 0, "F"))
    out.append(("f4_big_endian", (30, 20), (30, 20), ">f4", "lz4", 1, 0, "C"))
    return out


def write_v2():
    import zarr
    from numcodecs import Blosc

    for kind in ["blosc", "raw"]:
        path = os.path.join(HERE, f"{kind}_v2.zarr")
        shutil.rmtree(path, ignore_errors=True)
        root = zarr.open_group(path, mode="w")
        root.attrs["title"] = "Blosc fixture (numcodecs " + __import__("numcodecs").__version__ + ")"
        for name, shape, chunks, dtype, cname, shuf, bs, order in arrays():
            comp = Blosc(cname=cname, clevel=5, shuffle=shuf, blocksize=bs) if kind == "blosc" else None
            a = root.create_dataset(name, shape=shape, chunks=chunks, dtype=dtype, compressor=comp, order=order)
            a[:] = expected(shape, dtype)
            a.attrs["_ARRAY_DIMENSIONS"] = [f"{name}_y", f"{name}_x"]
        # Incompressible data: Blosc stores it memcpy'd.
        rng = np.random.default_rng(7)
        noise = rng.random((16, 16), dtype=np.float32)
        comp = Blosc(cname="lz4", clevel=5, shuffle=0) if kind == "blosc" else None
        root.create_dataset("f4_noise", data=noise, chunks=(16, 16), compressor=comp)


def write_v3():
    import zarr
    from zarr.codecs import BloscCodec

    for kind in ["blosc", "raw"]:
        path = os.path.join(HERE, f"{kind}_v3.zarr")
        shutil.rmtree(path, ignore_errors=True)
        root = zarr.open_group(path, mode="w", zarr_format=3)
        for name, shape, chunks, dtype, cname, shuf in [
            ("zstd_bit", (40, 24), (20, 12), "float64", "zstd", "bitshuffle"),
            ("lz4_byte", (40, 24), (20, 12), "int32", "lz4", "shuffle"),
            ("blosclz_none", (40, 24), (20, 12), "uint8", "blosclz", "noshuffle"),
        ]:
            comp = [BloscCodec(cname=cname, clevel=5, shuffle=shuf)] if kind == "blosc" else None
            a = root.create_array(name, shape=shape, chunks=chunks, dtype=dtype, compressors=comp)
            a[:] = expected(shape, dtype)


if __name__ == "__main__":
    {"v2": write_v2, "v3": write_v3}[sys.argv[1]]()
