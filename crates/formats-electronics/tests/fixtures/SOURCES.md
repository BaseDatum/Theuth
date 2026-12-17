# Test fixtures

All files come from the KiCad source repository's `demos/` tree (master, fetched 2026-12-17),
https://gitlab.com/kicad/code/kicad/-/tree/master/demos, licensed GPL-3.0-or-later (compatible with theuth's
AGPL-3.0-or-later). They are unmodified.

| File | Origin |
| --- | --- |
| `ecc83-pp.kicad_sch`, `ecc83-pp.kicad_pcb` | `demos/ecc83/` |
| `ecc83-pp_v2.kicad_sch`, `ecc83-pp_v2.kicad_pcb` | `demos/ecc83/` (second revision of the same design; used for diffs) |
| `complex_hierarchy.kicad_sch`, `ampli_ht.kicad_sch` | `demos/complex_hierarchy/` (root sheet + a sub-sheet instantiated twice) |
| `RoyalBlue54L-NFC-Antenna.kicad_pcb` | `demos/royalblue54L_feather/nfc_antenna/RoyalBlue54L-NFC-Antenna/` |
| `gerber_nfc/*.gbr`, `gerber_nfc/*.drl` | `demos/royalblue54L_feather/nfc_antenna/RoyalBlue54L-NFC-Antenna/jlcpcb/gerber/` (KiCad 9 Gerber X2 + Excellon export) |
| `pic_programmer_v8.kicad_sch` | `demos/flat_hierarchy/pic_programmer.kicad_sch` on the KiCad `8.0` branch (KiCad 8 format 20231120: global labels, notes, mirrored symbols) |
| `pal-ntsc_v7.kicad_sch` | `demos/video/pal-ntsc.kicad_sch` on the KiCad `7.0` branch (KiCad 7 format 20230121: hierarchical labels, buses, bus entries; a sub-sheet used standalone) |

Optional larger set (not committed, ~1.5 MB): the whole `demos/video/` hierarchy from the `7.0` branch with its
original file names in `/tmp/kisch/video/` (or point `KICAD_VIDEO_DEMO` at it); `sch_render_video_hierarchy_optional`
renders every sheet of it when present.

Optional larger set (not committed, ~5.5 MB): `demos/tiny_tapeout/pcba/gerber/v0p9p4/` (4-layer board). Put it in
`/tmp/elec-tt` or point `ELEC_LARGE_GERBERS` at it to run `gerber_large_set_optional`.
