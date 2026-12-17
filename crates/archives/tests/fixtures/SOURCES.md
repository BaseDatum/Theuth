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
