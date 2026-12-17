# Revit test fixtures

| File | Origin | Licence | sha256 |
|---|---|---|---|
| `bricks.rfa` | DynamoDS/RevitTestFramework, branch `Revit2019`, `src/Tests/Samples/bricks.rfa` — https://github.com/DynamoDS/RevitTestFramework/blob/Revit2019/src/Tests/Samples/bricks.rfa | MIT (Copyright 2014 Autodesk, `licenses.txt`) | 12dbb60ac2e2322c47958c937b23520c0dda8b0463d3a90afacb1253cbd9522b |
| `empty.rfa` | DynamoDS/RevitTestFramework, branch `Revit2019`, `src/Tests/Samples/empty.rfa` — https://github.com/DynamoDS/RevitTestFramework/blob/Revit2019/src/Tests/Samples/empty.rfa | MIT (Copyright 2014 Autodesk, `licenses.txt`) | 5f194a9a70a2ec1490bbdc61da03f63884da97e073917b6f096c1a198d8afd90 |
| `synthetic-architectural-2024.rvt` | rvt-rs `corpus/tier1/architectural-2024/architectural-2024.rvt` — https://github.com/DrunkOnJava/rvt-rs/tree/main/corpus/tier1/architectural-2024 (synthetic CFB written by rvt-rs `gen-fixture`, seed 42; not Autodesk-authored) | Apache-2.0 | 3f50ce849ff022eb1c28ebfd91fb450d4a36af72fd19105d93caffb861e9560b |
| `synthetic-structural-2023.rvt` | rvt-rs `corpus/tier1/structural-2023/structural-2023.rvt` — https://github.com/DrunkOnJava/rvt-rs/tree/main/corpus/tier1/structural-2023 (synthetic, seed 7) | Apache-2.0 | ce2e5038e02a4e81fd033d339827482cd3ce5f6bebf6cd1e03a8f8023d2dc7f5 |

## Larger samples (not committed; tests skip when absent)

Put them in `/tmp/rvt-samples` (or set `RVT_SAMPLES`):

| Name | Origin | Licence |
|---|---|---|
| `office2023.rvt` | DynamoDS/RefineryPrimer `Samples/Revit2023/02-03_OfficeLayout/02-03_OfficeLayout.rvt` (2.5 MB) | Apache-2.0 |
| `office2025.rvt` | DynamoDS/RefineryPrimer `Samples/Revit2025/02-03_OfficeLayout/02-03_OfficeLayout.rvt` (2.6 MB) | Apache-2.0 |
| `connector2020.rvt` | chuongmep/OpenMEP `OpenMEPTest/Resources/ConnectorTestR20.rvt` (9.5 MB) | MIT |
| `gentk.rvt` | DynamoDS/RefineryToolkits `samples/SpacePlanning/dt_GenerativeToolkit_TestRVT.rvt` (5 MB) | MIT |
| `tag2021.rfa` | DynamoDS/RefineryPrimer `Samples/Revit2023/…/Rhythm/extra/3dSpatialElementTag.rfa` (0.8 MB; saved by Revit 2021 despite the folder name, and byte-identical in the 2024-2026 folders) | Apache-2.0 |
| `roomtag.rfa` | DynamoDS/RefineryPrimer `04-sample-workflows/04-09_optimized-room-tagging/…/Rhythm/extra/3dRoomTag.rfa` (0.5 MB, Revit 2016) | Apache-2.0 |

```sh
mkdir -p /tmp/rvt-samples && cd /tmp/rvt-samples
gh=https://raw.githubusercontent.com
curl -sfLo office2023.rvt $gh/DynamoDS/RefineryPrimer/master/Samples/Revit2023/02-03_OfficeLayout/02-03_OfficeLayout.rvt
curl -sfLo office2025.rvt $gh/DynamoDS/RefineryPrimer/master/Samples/Revit2025/02-03_OfficeLayout/02-03_OfficeLayout.rvt
curl -sfLo connector2020.rvt $gh/chuongmep/OpenMEP/dev/OpenMEPTest/Resources/ConnectorTestR20.rvt
curl -sfLo gentk.rvt $gh/DynamoDS/RefineryToolkits/master/samples/SpacePlanning/dt_GenerativeToolkit_TestRVT.rvt
curl -sfLo tag2021.rfa "$gh/DynamoDS/RefineryPrimer/master/Samples/Revit2023/05-01_ViewPlacementOnSheets/05-01_ViewPlacementOnSheet.Dependencies/packages/Rhythm/extra/3dSpatialElementTag.rfa"
curl -sfLo roomtag.rfa "$gh/DynamoDS/RefineryPrimer/master/04-sample-workflows/04-09_optimized-room-tagging/04-09-00_Example-files/Optimized%20Room%20Tag%20Placement.Dependencies/packages/Rhythm/extra/3dRoomTag.rfa"
```
