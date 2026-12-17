# Test fixtures

| File | Origin | Licence |
|---|---|---|
| autzen.las, autzen.laz, autzen.copc.laz, extrabytes.laz | las-rs 0.11.3 `tests/data` (https://github.com/gadomski/las-rs) | MIT |
| simple.las, epsg_4326.las, test1_4.las | PDAL `test/data/las` (https://github.com/PDAL/PDAL/tree/master/test/data/las) | BSD-3-Clause |
| bunnyFloat.e57, tinyCartesianFloatRgb.e57, tiny_pc_and_images.e57, tiny_spherical.e57 | cry-inc/e57 `testdata` (https://github.com/cry-inc/e57/tree/master/testdata) | MIT |
| house_2_ok_ascii.ply, tetrahedron_little_endian.ply | ply-rs-bw `example_plys` (https://github.com/bourumir-wyngs/ply-rs/tree/master/example_plys) | MIT |
| ascii.pcd, demo_compressed.pcd | pcd-rs `pcd-rs/test_files` (https://github.com/jerry73204/pcd-rs/tree/master/pcd-rs/test_files) | MIT |

Optional larger sample (not committed; the test skips when absent): PDAL `test/data/las/autzen_trim.las` at `/tmp/pcsamples/autzen_trim.las`.

Optional COPC sample (not committed, ~81 MB; the test skips when absent): https://s3.amazonaws.com/hobu-lidar/autzen-classified.copc.laz at `/tmp/pcsamples/autzen-classified.copc.laz`.
