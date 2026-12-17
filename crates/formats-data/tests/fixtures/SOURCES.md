# Test fixtures

| File | Origin | Licence |
|---|---|---|
| alltypes_plain.parquet, alltypes_tiny_pages_plain.parquet, datapage_v2.snappy.parquet, nested_lists.snappy.parquet | https://github.com/apache/parquet-testing/tree/master/data | Apache-2.0 |
| generated_primitive.arrow_file, generated_primitive.arrows (renamed from `generated_primitive.stream`) | https://github.com/apache/arrow-testing/tree/master/data/arrow-ipc-stream/integration/1.0.0-littleendian | Apache-2.0 |
| multi_var.nc (CDF-1), nc4_basic.nc (NetCDF-4), shuf.h5, nested.h5, oldv1.h5, btv2.h5 | test corpus of https://github.com/roteiro-gis/netcdf-rust (netcdf-reader / hdf5-reader), collected by the engineering-formats research probe | MIT OR Apache-2.0 |
| matlab_v7.mat, matlab_v73.mat, matlab_table_v7.mat, matlab_sparse_v6.mat | MATLAB-written files from https://github.com/rconan/matio-rs/tree/main/tests/data (crate matio-rs 2.0.0) | MIT |
| teststruct_7.4_GLNX86.mat, testcell_7.4_GLNX86.mat, testmatrix_7.4_GLNX86.mat | https://github.com/scipy/scipy/tree/main/scipy/io/matlab/tests/data | BSD-3-Clause |
| tcmpdints.h5, tcompound_complex2.h5 (compound datatypes) | h5dump test files, https://github.com/HDFGroup/hdf5/tree/develop/tools/test/testfiles | BSD-3-Clause (HDF5 licence) |
| blosc_v2.zarr, raw_v2.zarr (Zarr v2, Blosc blosclz/lz4/lz4hc/zlib/zstd × no/byte/bit shuffle, multi-block, F order, big-endian, memcpy'd chunk) and blosc_v3.zarr, raw_v3.zarr (Zarr v3 `blosc` codec) | Generated for this repo by `gen_blosc_zarr.py` with zarr-python 2.18.7 + numcodecs 0.15.2 (C-Blosc 1.21.6) and zarr-python 3.4.2; deterministic synthetic values | AGPL-3.0-or-later (this repo) |
