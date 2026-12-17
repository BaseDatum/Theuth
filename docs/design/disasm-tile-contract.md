# Disassembly tile: engine contract

Status: engine side built (crate `formats-binary`, format id `binary`); the tile is built on it
(`crates/desktop/ui/src/components/disasm`, T-856), calling these tools through `session_call_tool`. This document fixes
the request and response shapes the tile calls so the UI can be built without reading the crate.

## Transport

The tile calls the existing file-format tools, the same ones the agent uses; there is no tile-only RPC:

| need | tool | `args` |
|---|---|---|
| header panel | `file_inspect` | `{arch?}` |
| function list / symbol search | `file_query` | `{kind: "functions", pattern?}` (or `kind: "symbols"` for data symbols too) |
| listing | `file_query` | `{kind: "disasm", format: "rows", symbol? \| address? \| offset? \| section?, count?, bytes?, syntax?, mode?, arch?}` |
| graph view | `file_query` | `{kind: "cfg", symbol? \| address?, include_insns: true}` |
| graph image (fallback / export) | `file_render` | `{view: "cfg" \| "callgraph", symbol? \| address?, depth?, width?}` |
| hex pane | `file_query` | `{kind: "hexdump", format: "rows", offset? \| address?, length?}` |
| strings pane | `file_query` | `{kind: "strings", pattern?, min_len?, encoding?, section?}` |
| imports / exports panes | `file_query` | `{kind: "imports" \| "exports", pattern?}` |
| go-to-address, hover | `file_query` | `{kind: "resolve", address? \| offset?}` |
| sections pane | `file_query` | `{kind: "sections"}` |

Every call carries `path` (absolute) and `format: "binary"` (always pass it: an ELF executable without the `.so`
extension may otherwise detect as the firmware `elf` format). The envelope is the standard
`{format, op, summary, outputs, truncated}`; the shapes below are `summary`. Numbers that are addresses or offsets are
**hex strings** (`"0x1130"`): 64-bit values do not survive JSON numbers in JavaScript. Sizes and counts are integers.

Every op is read-only and parses bytes only; nothing executes the binary. Each call honours `timeout_secs` (default
120 s) and `max_rows` (default 500): a row list longer than `max_rows` sets `truncated: true` and, for row tables, writes
the full table as a CSV in `outputs`.

## Addresses

* `address` is a virtual address in the image's own address space (PE: image base + RVA; Mach-O: VM address; ELF:
  `sh_addr`; `.COM`: 0x100 + file offset; DOS MZ: offset into the load module).
* Relocatable objects (`.o`, `.obj`): every section starts at 0, so an `address` is ambiguous; pass `section` with it.
* Universal Mach-O: pass `arch` (`arm64`, `x86_64`, ...) on every call; `file_inspect` lists `slices`. Offsets are
  file offsets in the whole universal file.
* `offset` is always a file offset; `resolve` maps between the two.

## `file_inspect` (header panel)

Common keys: `container` (`elf | pe | macho | macho-fat | wasm | dos-mz | dos-com | coff`), `arch`
(`x86-64 | x86 | x86-16 | aarch64 | arm | <other>`), `bits`, `endian`, `kind`, `entry`, `entry_symbol`, `sections`
(`{name, addr, size, kind, offset, entropy}`), `symbols {defined, functions}`, `packing_hint?`.

Per container: ELF `machine, interpreter, soname, needed, rpath, runpath, build_id, stripped, dynamic_imports,
dynamic_exports, hardening {pie, nx, relro, stack_canary, fortify}, cuda?`; PE `machine, subsystem,
dll_characteristics[], timestamp, image_base, imports [{dll, count, names}], exports, resources[], version_info,
manifest, signature {present, certificates}, pdb, tls_callbacks, dotnet, relocations`; Mach-O `kind, flags, pie,
dylibs [{name, kind}], rpaths, install_name, uuid, build_version, load_commands {name: count}, code_signature
{present, identifier, team_id, flags, hash, entitlements, cms_signature}`, fat `slices [{arch, offset, size}], slice`;
wasm `kind (module|component), version, sections, types, functions {imported, defined, named, code_bytes}, imports,
exports, memories, tables, globals, start_function, custom_sections, producers`.

## `kind: "functions"`

```json
{"kind": "functions", "total": 3,
 "rows": [{"name": "classify", "raw_name": "classify", "addr": "0x1130", "size": "57",
           "section": ".text", "offset": "0x530", "kind": "function"}]}
```

Row values are strings (they come from the shared CSV row helper). Names are demangled (Rust, Itanium C++, MSVC);
`raw_name` is the symbol as stored. Mach-O names drop nothing: the leading `_` stays in `raw_name`, the demangled
form is in `name`. Stripped binaries return `total: 0` with a `note`; the tile then starts at `entry`.

wasm rows: `{index, name, kind: "import" | "defined", offset, size}`.

## `kind: "disasm"`, `format: "rows"`

```json
{"kind": "disasm", "arch": "x86-64", "syntax": "intel", "section": ".text",
 "start": "0x1130", "end": "0x1169", "instructions": 17,
 "bounded_by": "symbol", "symbol": "classify", "symbol_size": 57,
 "more": false, "next_address": null,
 "warning": null, "note": null,
 "rows": [
   {"addr": "0x1130", "offset": "0x530", "bytes": "85ff", "text": "test edi, edi", "flow": "next"},
   {"addr": "0x1132", "offset": "0x532", "bytes": "7826", "text": "js 115Ah", "flow": "cond_jump",
    "target": "0x115a", "note": "classify+0x2a"},
   {"addr": "0x1160", "offset": "0x560", "bytes": "e8cbffffff", "text": "call classify", "flow": "call",
    "target": "0x1130", "note": "classify"}
 ]}
```

* `flow`: `next | jump | cond_jump | indirect_jump | call | indirect_call | return | interrupt | stop`. `stop` covers
  `ud2`/`brk`/`udf` and undecodable bytes (`invalid: true`, `text: "(bad)"`).
* `target`: direct branch/call target, or the effective address of a RIP/PC-relative operand (x86 `[rip+..]`, ARM
  `adr`/`adrp`). `note`: the symbol at `target`, an import (`KERNEL32.dll!ExitProcess` for PE IAT slots), or in
  relocatable objects the relocation applied to this instruction (`reloc classify`).
* `bounded_by`: `symbol` (decode stops at the symbol's end), `section` or `count` (linear sweep). When it is not
  `symbol`, `warning` says that data in code decodes as instructions; the tile should show it.
* Paging: when `more` is true, request again with `address: next_address`. `count` defaults to 2000 for a sized symbol
  and 64 otherwise; the hard cap is 20 000 per call. Rows beyond `max_rows` are dropped with `truncated: true`, so the
  tile should send `max_rows` ≥ `count`.
* `syntax` (`intel | att | masm | nasm`) applies to x86 only; ARM uses the yaxpeax-arm syntax. `mode` overrides the
  decoder (`x86-16 | x86 | x86-64 | aarch64 | arm | thumb`) for raw images or ARM/Thumb interworking. Thumb is chosen
  from the symbol's bit 0 or `$t`/`$a` mapping symbols.
* Text mode (`format` omitted) returns `listing` (objdump-style lines) instead of `rows`; the agent uses that.
* wasm: `{kind: "disasm", function: <index | name>}` returns `syntax: "wat"` and `listing` with `(;@offset;)` byte
  offsets per instruction (no rows; wasm control flow is structured).
* Unsupported architectures (CUDA SASS, RISC-V, MIPS, PowerPC, ...) return an `unsupported` error naming the
  supported set; the tile shows the hex pane instead.

## `kind: "cfg"`

```json
{"kind": "cfg", "arch": "x86-64", "start": "0x1130", "symbol": "classify",
 "blocks": [{"id": 0, "start": "0x1130", "end": "0x1134", "insns": 2, "terminator": "cond_jump",
             "rows": [ ...disasm rows... ]}],
 "edges": [{"from": 0, "to": 2, "kind": "taken"}, {"from": 0, "to": 1, "kind": "not_taken"}],
 "external_branches": [{"from": 4, "target": "0x2000", "name": "abort"}],
 "calls": [{"target": "0x1100", "name": "greet"}],
 "indirect_jumps": 0}
```

* Edge kinds: `taken`, `not_taken`, `jump`, `fallthrough`. Block 0 is the entry. Calls do not split blocks.
* Function bounds come from `symbol` (or an `address` at a sized function start) or `address` + `bytes`; otherwise
  (stripped code, entry points) the function ends at the first return/jump/trap that no earlier forward branch skips,
  and `bounded_by` is `heuristic`.
* `indirect_jumps > 0` means switch tables or tail calls through registers: successors are unknown.
* `rows` per block only with `include_insns: true` (capped at 4 × `max_rows` instructions in total).
* Layout is the tile's job; `file_render {view: "cfg"}` is a static PNG/SVG for export and for the agent.

## `kind: "hexdump"`, `format: "rows"`

`{kind, offset, length, file_size, rows: [{offset, addr, hex: "b4 09 ba 0d 01 cd 21 b8  00 4c ...", ascii}]}`;
16 bytes per row, `length` ≤ 65 536 per call. `addr` is null outside mapped sections.

## `kind: "strings"`

`{kind, total, capped_at, rows: [{offset, addr, section, encoding: "ascii" | "utf16le", text}]}`. Scans the whole
file unless `section` is given; at most 200 000 hits; each text is cut at 512 characters.

## `kind: "resolve"`

`{kind, address, section, offset, symbol, symbol_offset, symbol_addr, import, mode}`: the hover / go-to primitive.

## Errors

`unsupported` (wasm CFG, unknown architecture), `bad arguments` (unknown symbol, address outside any section; the
message lists close matches), `parse error` (malformed container), `too large` (files over 2 GiB; wasm over 64 MiB
for WAT), `timed out`.

## Not in the engine yet

Cross-references (who calls this address), switch-table recovery, PLT/stub naming for ELF and Mach-O imports
(calls through PLT show the PLT address), DWARF line info in the listing (the firmware `elf` format's `addr2line`
query has it), and architectures beyond x86 and ARM (a `capstone` feature would add them, but it is C and needs an
owner decision).
