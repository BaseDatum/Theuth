# Test fixtures

Source and licence of every fixture in this directory.

## cpio, xar, pkg, iso (generated for this crate)

Made on macOS 26.7 from a throwaway tree (`hello.txt` = `hello xar\n`, `docs/deep/note.md` =
`nested file body\n`, symlink `link -> hello.txt`); contents are original, same licence as this crate (AGPL).

- `newc.cpio`: `find . | cpio -o -H newc` (bsdcpio 3.5.3) in that tree.
- `odc.cpio`: `find . | cpio -o -H odc`.
- `bin.cpio`: `find hello.txt docs | cpio -o -H bin` (old binary, little-endian).
- `sample.xar`: `xar -cf sample.xar hello.txt docs link`.
- `sample.pkg`: `pkgbuild --root pkgroot --identifier x --version 1 sample.pkg` (pkgroot holds
  `usr/local/share/x/readme.txt` = `pkg payload\n`).
- `sample.iso.gz`: `hdiutil makehybrid -iso -joliet -o sample.iso isodir`, then `gzip -9` (the tests gunzip it);
  isodir holds `hello.txt` = `iso hello\n` and `sub/inner/Long_Name_File.data` = `Inner Long Name content\n`.

## Copied from crate test suites (pinned versions in ~/.cargo registry)

| file | source | licence |
|---|---|---|
| `rar5_stored.rar` | `rars` 0.12.4 `tests/fixtures/golden/stored_rar50.rar` (https://crates.io/crates/rars) | Apache-2.0 |
| `rar3_compressed.rar` | `rars` 0.12.4 `tests/fixtures/rar15_40/rar300/compressed_text_rar300.rar` | Apache-2.0 |
| `rar_header_encrypted.rar` | `rars` 0.12.4 `tests/fixtures/rar15_40/encrypted/header_enc_1234.rar` | Apache-2.0 |
| `non_solid.7z`, `encrypted.7z` | `sevenz-rust2` 0.20.2 `tests/resources/` (https://github.com/hasenbanck/sevenz-rust2) | Apache-2.0 |
| `method1.arj` | `unarc-rs` 0.8.1 `tests/arj/method1.arj` (https://github.com/mkrueger/unarc-rs) | MIT OR Apache-2.0 |
| `license_mszip.cab` | `unarc-rs` 0.8.1 `tests/cab/license_mszip.cab` | MIT OR Apache-2.0 |
| `LICENSE.Z` | `unarc-rs` 0.8.1 `tests/Z/LICENSE.Z` | MIT OR Apache-2.0 |

## Generated on the dev machine (macOS system tools, our own content)

| file | how |
|---|---|
| `sample.tar.xz`, `sample.tar.zst` | `tar --format ustar -cf` of `pkg/hello.txt` + `pkg/docs/README.md`, then `xz` / `zstd` |
| `note.txt.xz`, `note.txt.zst`, `note.txt.lzma` | `xz -c`, `zstd -c`, `lzma -c` of the line `plain text inside` |
