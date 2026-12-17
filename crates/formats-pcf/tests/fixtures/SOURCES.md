# PCF test fixtures

| File | Origin | Licence |
|---|---|---|
| `all-records.pcf` | Written for this crate from the ISOGEN PCF reference: every component record type, MATERIALS, END-POSITION-*, END-CONNECTION-*, CONTINUATION, an unknown record (`MESSAGE-SQUARE`) | AGPL-3.0-or-later (this repository) |
| `all-records-rev1.pcf` | `all-records.pcf` with a changed valve, a moved support, the sight glass replaced by pipe and a new revision (diff fixture) | AGPL-3.0-or-later (this repository) |
| `steam-sample.pcf` | https://github.com/jgestels/isometrics-drawer/blob/main/examples/pcf/steam-sample.pcf | MIT |
| `hexmesh_line.pcf` | https://github.com/sigveka/hexmesh/blob/main/hexmesh/examples/applications/pcf_line.pcf | BSD-3-Clause |
| `swbpipe_model.pcf` | https://github.com/sgttomas/SWBPIPE/blob/main/fixtures/pcf_export/invented/model.pcf | MIT |
| `blaze_piping.pcf` | https://github.com/Blaze147/pcf-exporter/blob/main/samples/piping.pcf (CRLF line endings) | GPL-3.0 |
| `llull_s3d.pcf` | https://github.com/GauthierRobert/Llull/blob/main/docs/plant/desmet-extraction/s3d-package/piping/300-VD-104-DS150.pcf | GPL-3.0 |

Larger real exports without a stated licence (AutoCAD Plant 3D `SampleIsoPreview.pcf`, CADWorx/Plant 3D
stress-test files, a Revit R2P export, an S3D/E3D export) are used by `tests/samples.rs` from
`$PCF_SAMPLES` (default `/tmp/pcf-samples`) and skipped when absent.
