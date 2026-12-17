# Fixture sources

All committed fixtures were made for theuth; none contain third-party pixels.

| file | how it was made | licence |
|---|---|---|
| `gradient-64x48.heic` | `magick -size 64x48 gradient:'#ff4000-#0040ff'` → `sips -s format heic` (macOS 26) | ours (AGPL-3.0-or-later with the repo) |
| `grid-1100x700.heic` | `magick -size 1100x700 'radial-gradient:#ffd000-#2000a0'` → `sips -s format heic -s formatOptions 30`; Apple writes it as a 512 px tile grid (`grid` item) | ours |
| `rotated-48x64.heic` | the 64×48 gradient, `sips -r 90 -s format heic` | ours |
| synthetic DNGs | written at test time by `tests/common/mod.rs` (uncompressed RGGB mosaic + JPEG preview) | ours |

## Optional real-camera corpus (not committed)

`tests/decode.rs::sample_corpus_when_present` runs over a directory named by `PHOTOCODECS_SAMPLES`. The lane was
checked against these raw.pixls.us samples, each marked **CC0 1.0** (public-domain dedication) in the site's
repository listing (`https://raw.pixls.us/json/getrepository.php?set=all`, licence column checked per file on
2026-12-17):

| ext | camera | URL |
|---|---|---|
| dng | Canon EOS 5D Mark III | https://raw.pixls.us/getfile.php/2204/nice/Canon%20-%20EOS%205D%20Mark%20III%20-%2014bit%2014bit%20(2.3471882640587).dng |
| cr2 | Canon EOS 350D | https://raw.pixls.us/getfile.php/758/nice/Canon%20-%20EOS%20350D%20-%20RAW%20(3:2).CR2 |
| cr3 | Canon EOS R6 | https://raw.pixls.us/getfile.php/4659/nice/Canon%20-%20EOS%20R6%20-%203:2.CR3 |
| nef | Nikon D4S | https://raw.pixls.us/getfile.php/2227/nice/Nikon%20-%20D4S%20-%2012bit%2012bit%20compressed%20((8))%20(3:2).NEF |
| arw | Sony ILCE-7S | https://raw.pixls.us/getfile.php/1582/nice/Sony%20-%20ILCE-7S%20-%2014bit%2014bit%20compressed%20(3:2).ARW |
| orf | Olympus E-10 | https://raw.pixls.us/getfile.php/5424/nice/Olympus%20-%20E-10%20-%2016bit%20(4:3).ORF |
| rw2 | Panasonic DMC-LX7 | https://raw.pixls.us/getfile.php/7008/nice/Panasonic%20-%20DMC-LX7%20-%201:1.RW2 |
| pef | Pentax *ist D | https://raw.pixls.us/getfile.php/1843/nice/Pentax%20-%20*ist%20D%20-%2012bit%20(3:2).PEF |
| srw | Samsung EX1 | https://raw.pixls.us/getfile.php/1204/nice/Samsung%20-%20EX1%20-%2014bit%20(4:3).SRW |
| raf | Fujifilm FinePix X10 | https://raw.pixls.us/getfile.php/1344/nice/Fujifilm%20-%20FinePix%20X10%20-%2012bit%2012bit%20uncompressed%20(4:3).RAF |
