# xlsx lane fixtures

All files are copied unchanged from the calamine repository test corpus, tag v0.40.0
(https://github.com/tafia/calamine/tree/v0.40.0/tests), licence MIT (calamine's LICENSE-MIT.md).
Fetched 2026-12-17.

| File | Bytes | Used for |
|---|---|---|
| date.xls | 5632 | legacy BIFF read: dates, every registry op |
| date.xlsb | 7711 | binary workbook read: dates (same values as date.xls), every registry op |
| issues.xls | 38912 | legacy BIFF read with mixed cells; every registry op |
| issues.xlsb | 19226 | binary workbook read; truncated copy as malformed input |
| vba.xlsm | 12752 | macro workbook: inspect has_macros, edit keeps xl/vbaProject.bin byte for byte, xlsm → xlsx warning |
