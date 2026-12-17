# IGES test fixtures

| File | Origin | Licence | Covers |
|---|---|---|---|
| `cube-10x10.igs` | [kovacsv/occt-import-js](https://github.com/kovacsv/occt-import-js/blob/main/test/testfiles/cube-10x10mm/Cube%2010x10.igs) (`test/testfiles/cube-10x10mm/Cube 10x10.igs`, written by Autodesk Inventor 2019) | LGPL-2.1 (repository licence) | 186 manifold solid B-rep: 514/510/508/504/502 topology, 128 faces, 126 edges, 314 colour, 406 property |
| `sample.igs` | [pyvista/pyiges](https://github.com/pyvista/pyiges/blob/main/src/pyiges/examples/sample.igs) (written by ANSYS 2020 R2) | MIT | 116 points, 322 attribute table, long Start section |
| `example-arcs.iges` | [pyvista/pyiges](https://github.com/pyvista/pyiges/blob/main/tests/reference_data/example-arcs.iges) | MIT | 100 arc, 104 conic, 126 B-spline curve, 124 transforms, 402 group |

Larger samples (not committed; tests skip when absent, directory from `IGES_SAMPLES`, default `/tmp/efr`):

| File | Origin | Licence | Covers |
|---|---|---|---|
| `bearing.iges` (1.3 MB) | [Open-Cascade-SAS/OCCT `data/iges/bearing.iges`](https://github.com/Open-Cascade-SAS/OCCT/blob/master/data/iges/bearing.iges) | LGPL-2.1 with OCCT exception | 213 trimmed surfaces (144/142/128), 110/102/126 boundaries |
| `hammer.iges` (1.0 MB) | [Open-Cascade-SAS/OCCT `data/iges/hammer.iges`](https://github.com/Open-Cascade-SAS/OCCT/blob/master/data/iges/hammer.iges) | LGPL-2.1 with OCCT exception | 45 trimmed surfaces |
| `impeller.igs` (4 MB) | [pyvista/pyiges `src/pyiges/examples/impeller.igs`](https://github.com/pyvista/pyiges/blob/main/src/pyiges/examples/impeller.igs) (SolidWorks 2010) | MIT | 277 trimmed surfaces incl. 120 surfaces of revolution, 124 transforms |
