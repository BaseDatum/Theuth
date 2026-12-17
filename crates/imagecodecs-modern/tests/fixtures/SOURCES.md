# Fixture sources

All `grad*` files were authored for theuth on 2026-12-17 from one synthetic 64×48 gradient (`grad.png`, a red→blue
and green→black blend with a white square; `grad-alpha.png` adds a left-to-right alpha ramp). No third-party content.

| file | made with |
|---|---|
| grad.png, grad-alpha.png | ImageMagick 7 `magick -size 64x48 gradient:…` |
| grad.jxl (lossless), grad-lossy-alpha.jxl | `cjxl` (libjxl 0.13) `-d 0` / `-d 1` |
| grad.jp2, grad.j2k | `opj_compress` (OpenJPEG) |
| grad.avif, grad-alpha.avif, grad-10bit.avif | ImageMagick 7 (libheif / AV1) |
| grad-dxt1.dds, grad-dxt5.dds, grad-rgba.dds | ImageMagick 7 `-define dds:compression=dxt1/dxt5/none` |
| grad.basis (ETC1S), grad-etc1s.ktx2, grad-uastc.ktx2 (UASTC + zstd, mipmapped) | `basisu` (Basis Universal) |
| grad-layers.psd, grad-layers.psb | ImageMagick 7: composite + layers "Background" and "Green Square" (+30+20) |
| grad-16.psd, grad-cmyk.psd | ImageMagick 7 `-depth 16`, `-colorspace CMYK` |

Third-party, copied unchanged:

| file | source | licence |
|---|---|---|
| rle-3-layer-8x8.psd, luni.psd | `psd` crate 0.3.5 `tests/fixtures/` (<https://github.com/chinedufn/psd>) | MIT OR Apache-2.0 |
