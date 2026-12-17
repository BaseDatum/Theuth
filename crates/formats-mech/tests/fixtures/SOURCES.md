# Test fixtures

| File | Origin | Licence |
|-|-|-|
| `assembly_two_boxes.step`, `box.step`, `box_inch.step`, `box_with_hole.step`, `fillet_box.step`, `torus.step`, `external_reference.step` | stepmesh 0.2.0 test fixtures (AP214, generated with CadQuery/OpenCascade), <https://github.com/serdarvaran/stepmesh/tree/main/tests/fixtures> | MIT OR Apache-2.0 |
| `nist_ctc_01_asme1_ap242-e1.stp` | NIST MBE PMI Combined Test Case 1 (AP242, mm), via <https://github.com/cadmpeg/cadmpeg/tree/main/corpus/nist-pmi/step>; original <https://www.nist.gov/document/nist-pmi-step-files> | Public domain (17 U.S.C. §105, NIST) |
| `nist_ftc_09_asme1_rd.stpz` | NIST MBE PMI Fully-toleranced Test Case 9 (AP203, inch), same source; gzip-compressed here to exercise `.stpz` | Public domain (17 U.S.C. §105, NIST) |
| `IDC-Header_2x05_P1.27mm_Vertical.stp` | KiCad 3D model (AP214, 18 FACETED_BREP solids with STYLED_ITEM colours), <https://github.com/MuratovAS/KiCadLibrary/blob/master/MAS_3DModel/IDC-Header_2x05_P1.27mm_Vertical.stp> | Apache-2.0 |
| `gapped-tetrahedron.stp` | Lince laboratory data (bare FACETED_BREP, one vertex 1e-6 mm off), <https://github.com/lince-social/lince/blob/main/crates/laboratory/data/gapped-tetrahedron.stp> | MIT |
| `Box.glb` | Khronos glTF-Sample-Assets, <https://github.com/KhronosGroup/glTF-Sample-Assets/tree/main/Models/Box> | CC-BY-4.0 (© 2017 Cesium) |
| `TriangleWithoutIndices.gltf` | Khronos glTF-Sample-Assets, <https://github.com/KhronosGroup/glTF-Sample-Assets/tree/main/Models/TriangleWithoutIndices> | CC0-1.0 |
| `cornell_box.obj`, `cornell_box.mtl`, `cornell_box2.mtl` | tobj test data, <https://github.com/Twinklebear/tobj/tree/master/obj> | MIT |
| `bunny_99.stl` (binary), `bunny_99_ascii.stl` | stl_io 0.11.1 test data, <https://github.com/hmeyer/stl_io/tree/master/src/testdata> | MIT |
| `P_XPX_0702_02.3mf`, `mesh-composedpart.3mf`, `mesh_vertexcolor-material.3mf` | threemf2 0.6.0 test data (3MF Consortium sample/test-suite files), <https://github.com/vshashi01/threemf2/tree/main/threemf2/tests/data> | MIT (threemf2 repository); 3MF Consortium test suites are BSD-2-Clause |

Larger optional samples (tests skip when absent) are read from `$MECH_SAMPLES` (default `/tmp/mechdl`):
`2CylinderEngine.glb` (Khronos glTF-Sample-Models), `nist_ctc_02_asme1_ap242-e2.stp`, `nist_ctc_05_asme1_ap242-e1.stp` (NIST).

## VTK (`vtk/`)

| File | Origin | Licence |
|-|-|-|
| `hexahedron.vtu`, `hexahedron_zlib.vtu`, `polyEx0.vtp`, `structured_grid.vtk`, `volume_complex.vti`, `rectilinear_grid.vtk`, `tet.vtu`, `field.vtk` | vtkio test assets, <https://github.com/elrnv/vtkio/tree/master/assets> | MIT OR Apache-2.0 |
| `multicomb_0.vts` (CFD combustor, zlib appended base64), `blow.vtk` (FEA blow moulding, legacy), `QuadraticTetra.vtu` (raw appended, UInt64 header) | pyvista example data, <https://github.com/pyvista/data/tree/master/Data> | Apache-2.0 |

Optional larger sample (`$MECH_SAMPLES`, default `/tmp/mechdl`): none required; `can.vtu` from the same pyvista repository was used for a manual render check.

## Imported scene formats (`dae/`, `fbx/`, `usd/`)

| File | Origin | Licence |
|-|-|-|
| `dae/two_parts.dae`, `fbx/cube_hierarchy_ascii.fbx`, `usd/scene.usda`, `usd/materials.usda` | written by hand for these tests (theuth) | AGPL-3.0-or-later (this repository) |

PLY mesh, OFF, 3DS, AMF, VRML/X3D, binary FBX and USDZ fixtures are generated inside the tests (`tests/imports.rs`,
`tests/fbx.rs`, `tests/usd.rs`); nothing is downloaded.
