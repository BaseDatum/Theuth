; makensis reads this file before the installer script when NSISCONFDIR points at this directory.
; scripts/package-windows.ps1 sets NSISCONFDIR here for the x86_64 build only (aarch64 builds without it).
; It replaces NSIS's stock nsisconf.nsh, which is comments only.
;
; Per-file (non-solid) LZMA instead of Tauri's `SetCompressor /SOLID lzma`. A solid installer is staged as one
; uncompressed datablock addressed by signed 32-bit offsets, so the whole payload must stay under 2 GiB.
; v2.49.2's x64 payload was 2,051,146,197 bytes (t.exe 1,809,747,456 of it). In v2.50.0 the larger t.exe pushed
; it past 2^31, and makensis died copying t.exe in:
;   Internal compiler error #12345: error mmapping file (243187243, 33554432) is out of range.
; Non-solid compresses each file as it goes in, so the datablock holds compressed bytes. What remains is a
; per-file limit: one file under 2 GiB, which t.exe also needs to stay a loadable PE image.
;
; Tauri's template cannot be changed from bundle.windows.nsis.installerHooks: by the time the hooks are
; included, its StrFunc functions have locked the compressor. With /FINAL here, the template's own
; SetCompressor line is skipped with a warning ("SetCompressor ignored due to previous call with the /FINAL
; switch").
SetCompressor /FINAL lzma
