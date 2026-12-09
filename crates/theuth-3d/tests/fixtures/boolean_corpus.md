# Boolean Robustness Corpus (theuth task `01a2575e-c513`)

16 scenarios / 33 boolean operations evaluated via `FormaKernel::eval_observed` (`strict_manifold = true`, `Dialect::Pipe`) against `forma` 0.4.6 (`BaseDatum/forma@3e52b67`).

## STEP 1 — Baseline (`forma` 0.4.6 only, `--no-default-features`)

30 / 33 passed (`WT=ok NM=0 B=0` and volume within analytic tolerance); 3 / 33 failed (`KNOWN_FORMA_FAIL`):
- `04_touching_vertex_union` (`union`): non-manifold pinched vertex (`WT=false, CW=true, NM=0, B=0, NaN=0`)
- `06_near_coincident_faces_5e6_diff` (`diff`): self-intersecting surface near `(0.167, -0.333, -0.667)`
- `10_sphere_tangent_box_union` (`union`): non-manifold tangent pole (`WT=false, CW=true, NM=0, B=0, NaN=0`)

| Case | Op | Status | Manifold | Volume | Expected | Vol OK | ms |
| --- | --- | --- | --- | ---: | ---: | --- | ---: |
| `01_coplanar_faces_union` | union | ok | yes (WT=ok NM=0 B=0) | 12.000000 | 12.000000 | yes | 3.32 |
| `01_coplanar_faces_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 4.000000 | 4.000000 | yes | 0.76 |
| `01_coplanar_faces_intersect` | intersect | ok | yes (WT=ok NM=0 B=0) | 4.000000 | 4.000000 | yes | 1.09 |
| `02_kissing_face_union` | union | ok | yes (WT=ok NM=0 B=0) | 16.000000 | 16.000000 | yes | 0.59 |
| `02_kissing_face_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 0.44 |
| `03_touching_edge_union` | union | ok | yes (WT=ok NM=0 B=0) | 16.000436 | 16.000000 | yes | 4.81 |
| `03_touching_edge_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 0.43 |
| `04_touching_vertex_union` | union | err: line 1: invariant violation on 'res': non-manifold result (WT=false, CW=true, NM=0, B=0, NaN=0) (auto-rolled back) | no (fail) | 16.000000 | 16.000000 | no | 0.60 |
| `04_touching_vertex_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 0.61 |
| `05_thin_sliver_5e4_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 0.002000 | 0.002000 | yes | 1.07 |
| `05_thin_sliver_1e4_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 0.000400 | 0.000400 | yes | 0.97 |
| `06_near_coincident_faces_5e6_union` | union | ok | yes (WT=ok NM=0 B=0) | 12.000007 | 12.000020 | yes | 3.36 |
| `06_near_coincident_faces_5e6_diff` | diff | err: line 1: invariant violation on 'res': self-intersecting surface (faces of one shell pass through each other) near (0.167, -0.333, -0.667); reduce bevel/shell/solidify thickness or widen overlap/clearance (auto-rolled back) | no (fail) | 4.000007 | 4.000020 | no | 2.85 |
| `06_near_coincident_faces_1e6_union` | union | ok | yes (WT=ok NM=0 B=0) | 11.999999 | 12.000004 | yes | 2.87 |
| `07_near_coincident_edges_union` | union | ok | yes (WT=ok NM=0 B=0) | 15.999980 | 16.000000 | yes | 2.44 |
| `07_near_coincident_edges_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 7.999980 | 8.000000 | yes | 1.69 |
| `08_nested_coplanar_pockets_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 27.500000 | 27.500000 | yes | 2.19 |
| `09_cyl_through_box_coplanar_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 27.985218 | 27.985218 | yes | 53.11 |
| `09_cyl_through_box_coplanar_intersect` | intersect | ok | yes (WT=ok NM=0 B=0) | 4.014782 | 4.014782 | yes | 22.39 |
| `10_sphere_tangent_box_union` | union | err: line 1: invariant violation on 'res': non-manifold result (WT=false, CW=true, NM=0, B=0, NaN=0) (auto-rolled back) | no (fail) | 12.121942 | 12.188790 | no | 17.26 |
| `10_sphere_tangent_box_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 3.29 |
| `11_same_tool_cut_twice` | diff | ok | yes (WT=ok NM=0 B=0) | 7.000000 | 7.000000 | yes | 1.46 |
| `11_identical_union` | union | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 0.56 |
| `11_identical_intersect` | intersect | ok | yes (WT=ok NM=0 B=0) | 8.000000 | 8.000000 | yes | 0.43 |
| `11_identical_diff` | diff | ok (empty; strict rejects empty) | yes (empty (0 faces)) | 0.000000 | 0.000000 | yes | 0.89 |
| `12_coplanar_union_chain_4` | union | ok | yes (WT=ok NM=0 B=0) | 26.000000 | 26.000000 | yes | 5.21 |
| `13_rotated_coplanar_union` | union | ok | yes (WT=ok NM=0 B=0) | 9.372583 | 9.372583 | yes | 2.52 |
| `13_rotated_coplanar_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 1.372583 | 1.372583 | yes | 1.57 |
| `13_rotated_coplanar_intersect` | intersect | ok | yes (WT=ok NM=0 B=0) | 6.627417 | 6.627417 | yes | 1.61 |
| `14_bevel_adjacent_cut` | diff | ok | yes (WT=ok NM=0 B=0) | 27.716303 | 27.800000 | yes | 3.14 |
| `15_steinmetz_cyls_union` | union | ok | yes (WT=ok NM=0 B=0) | 19.689467 | 19.638228 | yes | 41.01 |
| `15_steinmetz_cyls_intersect` | intersect | ok | yes (WT=ok NM=0 B=0) | 5.282094 | 5.333333 | yes | 16.45 |
| `16_inscribed_tangent_cyl_diff` | diff | ok | yes (WT=ok NM=0 B=0) | 1.757110 | 1.757110 | yes | 23.60 |

## STEP 2 — With Manifold fallback (`feature = "manifold"`, default on non-iOS)

33 / 33 passed (`WT=ok NM=0 B=0` and volume within analytic tolerance). Only the 3 `KNOWN_FORMA_FAIL` cases invoke Manifold; the other 30 stay on `forma` with zero fallback.

| Case | Op | Status | Manifold | Volume | Expected | Vol OK | ms |
| --- | --- | --- | --- | ---: | ---: | --- | ---: |
| `04_touching_vertex_union` | union | ok (manifold fallback) | yes (WT=ok NM=0 B=0) | 16.000000 | 16.000000 | yes | 1.76 |
| `06_near_coincident_faces_5e6_diff` | diff | ok (manifold fallback) | yes (WT=ok NM=0 B=0) | 4.000020 | 4.000020 | yes | 3.62 |
| `10_sphere_tangent_box_union` | union | ok (manifold fallback) | yes (WT=ok NM=0 B=0) | 12.121942 | 12.188790 | yes | 72.74 |
