# Crash Symbolication for Stripped Release Builds

Full release builds of `t` ship with `strip = "symbols"` on every platform to keep downloads and
disk footprints small, while preserving standalone split debuginfo files on every GitHub Release.

## What Is Included in the Split Debuginfo

- **Workspace crates** compile with `debug = "line-tables-only"`, so frames in theuth code resolve
  to exact function names and `file.rs:line`.
- **Third-party crates** compile with `debug = false`, so dependency frames resolve to demangled
  function names and offsets (from the split symbol table) without bloating release build times or
  debuginfo archive sizes.

### Why Each Platform Splits Debuginfo Differently

| Platform | Target | GitHub Release Asset | Contents | Build Mechanism |
| --- | --- | --- | --- | --- |
| macOS Apple Silicon | `aarch64-apple-darwin` | `t-aarch64-apple-darwin-debuginfo.tar.zst` | `t.dSYM/` | Cargo `split-debuginfo = "packed"` runs `dsymutil` before `strip = "symbols"` |
| Linux x86_64 | `x86_64-unknown-linux-gnu` | `t-x86_64-unknown-linux-gnu-debuginfo.tar.zst` | `t.debug` | Linked unstripped (`split-debuginfo=off`), then `objcopy --only-keep-debug`, `--strip-all`, `--add-gnu-debuglink` |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `t-aarch64-unknown-linux-gnu-debuginfo.tar.zst` | `t.debug` | Same `objcopy` pipeline (overrides `.cargo/config.toml` `unpacked` flag for release) |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `t-x86_64-pc-windows-msvc-debuginfo.zip` | `t.pdb` | MSVC `link.exe /DEBUG /PDBALTPATH:%_PDB%` writes `t.pdb` alongside `t.exe`; `strip = "symbols"` keeps it |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `t-aarch64-pc-windows-msvc-debuginfo.zip` | `t.pdb` | Same MSVC PDB pipeline |

On Linux ELF, `rustc`'s `strip = "symbols"` passes `-Wl,--strip-all` directly to the linker, which
discards `.symtab` and `.debug_*` during linking (and also strips the skeleton units that Split
DWARF `.dwp` files require). Extracting `t.debug` with `objcopy --only-keep-debug` before running
`objcopy --strip-all` and `objcopy --add-gnu-debuglink` avoids both issues and produces a standard
standalone ELF debuginfo file linked by both `.note.gnu.build-id` and `.gnu_debuglink`.

---

## Downloading the Matching Debuginfo

Always fetch the debuginfo asset from the **exact release tag** that produced the crash (for
example `v2.50.5`). Each platform's verification command below checks that the debuginfo UUID or
Build ID matches the crashed binary.

```bash
TAG=v2.50.5
gh release download "$TAG" --repo BaseDatum/Theuth -p 't-*-debuginfo.*'
```

---

## macOS (`aarch64-apple-darwin`)

### 1. Extract the dSYM bundle

```bash
zstd -dc t-aarch64-apple-darwin-debuginfo.tar.zst | tar -xf -
```

This creates `t.dSYM/` with DWARF and symbol tables at `t.dSYM/Contents/Resources/DWARF/t`.

### 2. Verify UUID match (optional, recommended)

If you have the installed `t` binary (for example `/Applications/theuth.app/Contents/MacOS/t` or
`$(which t)`), confirm both carry the same Mach-O UUID (use Apple's `/usr/bin/dwarfdump` directly,
as Homebrew's `dwarfdump` does not accept `--uuid`):

```bash
/usr/bin/dwarfdump --uuid /Applications/theuth.app/Contents/MacOS/t t.dSYM
```

Apple `codesign` does not alter `LC_UUID` or `__TEXT` offsets, so the dSYM from the unsigned build
matches the signed and notarized binary.

### 3. Symbolicate addresses with `atos`

From an Apple `.ips` crash report (in `~/Library/Logs/DiagnosticReports/`) or a raw Rust panic
backtrace:

- Find the binary's **load address** (`base` for image `t` in the `.ips` `usedImages` array, or
  `0x100000000` for unslid virtual addresses).
- Pass the load address with `-l` and one or more crash frame addresses:

```bash
atos -o t.dSYM/Contents/Resources/DWARF/t -arch arm64 -l <load-address> <frame-addr-1> [frame-addr-2 ...]
```

Example (unslid address from `t`, load address `0x100000000`):

```bash
atos -o t.dSYM/Contents/Resources/DWARF/t -arch arm64 -l 0x100000000 0x100123450
```

Pipe through `rustfilt` (or `c++filt`) if you want Rust v0 symbols formatted as human-readable paths:

```bash
atos -o t.dSYM/Contents/Resources/DWARF/t -arch arm64 -l <load-address> <frame-addr> | rustfilt
```

### 4. Inspect a crash or address interactively with `lldb`

```bash
lldb -c /cores/core.<pid> /Applications/theuth.app/Contents/MacOS/t
(lldb) target symbols add ./t.dSYM
(lldb) bt
```

To look up a single address without a core dump:

```bash
lldb --batch \
  -o "target create --arch arm64 /Applications/theuth.app/Contents/MacOS/t" \
  -o "target symbols add ./t.dSYM" \
  -o "image lookup -va <unslid-addr>"
```

---

## Linux (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`)

### 1. Extract `t.debug`

```bash
zstd -dc t-x86_64-unknown-linux-gnu-debuginfo.tar.zst | tar -xf -
# or for ARM64:
zstd -dc t-aarch64-unknown-linux-gnu-debuginfo.tar.zst | tar -xf -
```

### 2. Verify Build ID match

```bash
readelf -n /usr/bin/t ./t.debug | grep 'Build ID'
```

Both binaries must report the exact same Build ID.

### 3. Symbolicate addresses with `addr2line`

Because `t` is compiled as a PIE (`-pie`), convert each runtime frame address to a file-relative
offset by subtracting the binary's load base address (from `/proc/<pid>/maps` or the crash log's
module map):

```text
offset = frame_address - load_base_address
```

Then resolve one or more offsets with `addr2line` (demangled, with function names and inlined
frames):

```bash
addr2line -Cfie ./t.debug <offset-1> [offset-2 ...]
```

Alternatively, `llvm-symbolizer` resolves and demangles Rust v0 symbols directly:

```bash
llvm-symbolizer -e ./t.debug --demangle <offset-1> [offset-2 ...]
```

### 4. Inspect a core dump or binary with `gdb`

Place `t.debug` in the same directory as `t` (or point `debug-file-directory` at it); `gdb` loads
`t.debug` automatically via `.gnu_debuglink` and `.note.gnu.build-id`:

```bash
gdb -ex "set debug-file-directory ." /path/to/t /path/to/core
(gdb) bt
```

Or load the debug file explicitly:

```bash
gdb /path/to/t /path/to/core
(gdb) symbol-file ./t.debug
(gdb) bt full
```

---

## Windows (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`)

### 1. Extract `t.pdb`

```powershell
Expand-Archive -Path .\t-x86_64-pc-windows-msvc-debuginfo.zip -DestinationPath .\symbols
# or for ARM64:
Expand-Archive -Path .\t-aarch64-pc-windows-msvc-debuginfo.zip -DestinationPath .\symbols
```

`t.exe` is linked with `/PDBALTPATH:%_PDB%`, so Windows debuggers and Rust's backtrace runtime look
for `t.pdb` by basename next to `t.exe` or on `_NT_SYMBOL_PATH`.

### 2. Symbolicate a minidump or crash with WinDbg / `cdb`

```powershell
cdb -y "C:\path\to\symbols;srv*C:\symcache*https://msdl.microsoft.com/download/symbols" -z C:\path\to\crash.dmp -c "!analyze -v; kP; q"
```

To resolve a single crash address or RVA (`module_base + rva`) inside `cdb` or WinDbg:

```text
ln <address>
```

### 3. Symbolicate addresses with `llvm-symbolizer`

```powershell
llvm-symbolizer -e C:\path\to\t.exe --pdb=C:\path\to\symbols\t.pdb --demangle <rva-hex>
```

### 4. Live backtraces with `RUST_BACKTRACE=1`

If you can reproduce a panic locally on Windows, drop `t.pdb` in the same directory as `t.exe` and
run with `RUST_BACKTRACE=1`; `dbghelp.dll` will automatically resolve symbols and workspace
`file.rs:line` entries from `t.pdb`.
