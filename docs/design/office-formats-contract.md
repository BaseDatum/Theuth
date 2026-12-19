# Native Microsoft Office formats — build contract (T-464)

Status: Phase 0, written 2026-12-17 by office-orch. Base: bd/main 190f57b62. Branch `th/office-contract`.
Lanes branch from this commit as `th/office-<lane>` in worktrees `/Users/sky/Develop/skymoore/theuth-wt/office-<lane>`.
Every commit and merge uses `git -c commit.gpgsign=false`.

## 1. Goal

In-process Rust, on every node and OS (Mac, Linux, Windows; iOS where linked), no pandoc/LibreOffice/Python/.NET:
create and edit Excel, Word and PowerPoint files; read the other native Microsoft formats through the `formats`
registry; export notes and boards to .docx (and .pptx). LibreOffice / Quick Look are check-only evidence tools,
never runtime dependencies.

## 2. Libraries (primary sources: crates.io API + GitHub README/Cargo.toml, fetched 2026-12-17)

| Use | Crate | Version (released) | Licence | Downloads (all / 90 d) | Verdict |
|---|---|---|---|---|---|
| xlsx create | rust_xlsxwriter | 0.106.0 (2026-12-13) | MIT OR Apache-2.0 | 8.98M / 4.52M | **chosen**: formulas, formats, tables, charts, freeze panes, widths |
| xlsx edit | umya-spreadsheet | 3.1.1 (2026-10-12); 4.0.0-beta.1 exists | MIT | 1.84M / 0.69M | **chosen (3.1.1 stable)**: read-modify-write keeping styles |
| xlsx/xlsm/xlsb/xls/ods read | calamine | 0.40.0 (2026-12-07) | MIT | 23.9M / 10.9M | **chosen**; already in Cargo.lock |
| docx create | docx-rs | 0.4.22 (2026-07-21) | MIT | 4.25M / 0.83M | **chosen**: headings, runs, lists, tables, images, header/footer, links, page breaks; `read_docx` |
| docx all-in-one | rdocx | 0.18.0 (2026-12-16) | MIT OR Apache-2.0 | 87k / 76k | rejected for now: young, MSRV 1.93, 6 MB crate; revisit for docx→PDF/PNG render |
| pptx create/edit | ppt-rs | 0.2.39 (2026-12-09) | Apache-2.0 | 116k / 24k | **chosen**: 1300+ tests, `validate_package_bytes` zero-repair gate, import + `PresentationEditor`, charts, tables, notes. Needs `features=["pdf-native"]`: 0.2.39 does not compile with default-features=false (pdfrs used unconditionally; verified by cargo check on 333) |
| pptx alt | pptx | 0.1.0 (2026-02-25) | MIT | 30k / 21k | fallback only if ppt-rs cannot fill a .potx's layout placeholders; the pptx lane records the switch |
| OOXML typed SDK | ooxmlsdk | 0.16.0 (2026-12-10) | MIT OR Apache-2.0 | 58k / 31k | not used now (low-level); allowed for package-part work if a lane needs it |
| read-only text | office-oxide | 0.1.17 | MIT OR Apache-2.0 | 1.78M / 1.15M | not needed: extraction only, no writing |
| Outlook .msg | msg_parser | 0.3.6 (2026-04-15) | MIT | 400k / 120k | **chosen** |
| Outlook .pst/.ost | outlook-pst | 1.2.0 (2026-03-17) | MIT (Microsoft, clean-room MS-PST) | 406k / 256k | **chosen** (read) |
| Access .mdb/.accdb | jetdb | 0.4.0 (2026-10-27) | MIT OR Apache-2.0 | 56k / 50k | **chosen**: pure Rust, Jet3–ACE17, tables/schema/rows |
| Access alt | mdbsql | 0.1.8 | Apache-2.0 | 11k | rejected (smaller, mdbtools-derived) |
| EMF / WMF | emf-core 0.1.2 / wmf-core 0.1.3 (2026-11-27) | MIT | 17k / 19k | **chosen**: MS-EMF/MS-WMF → SVG (WIP upstream; unsupported records are skipped, report them) |
| OneNote .one | onenote_parser | 2.1.1 (2026-12-05) | **MPL-2.0** | 80k | **gap**: licence outside MIT/Apache/BSD/Zlib (owner may waive; formats-drawio already carries an MPL-2.0 dep) |
| Publisher .pub | — | — | — | — | **gap**: no Rust reader on crates.io |
| zip / xml | zip 9.9.0, quick-xml 0.42.0 | MIT / MIT | in lockfile | package-level edits (docx run-preserving replace) |

Template/macro variants are the same packages with other content types: .xltx/.xltm/.xlsm (xlsx lane),
.dotx/.dotm/.docm (docx lane), .potx/.potm/.pptm/.ppsx/.ppsm (pptx lane). Macros (`vbaProject.bin`) are kept
byte for byte on edit and never run. Legacy .doc/.ppt stay with `crates/tools/src/doc.rs` (read as Markdown);
.xls is read by calamine in the registry.

## 3. Crates and file ownership

| Lane | Branch | Owns (only these paths) |
|---|---|---|
| xlsx | th/office-xlsx | `crates/formats-office/src/xlsx/**`, `crates/formats-office/tests/xlsx*.rs`, `crates/formats-office/tests/fixtures/xlsx/**`, the `# --- lane xlsx ---` block of `crates/formats-office/Cargo.toml` |
| docx | th/office-docx | `crates/formats-office/src/docx/**`, `tests/docx*.rs`, `tests/fixtures/docx/**`, the `# --- lane docx ---` block |
| pptx | th/office-pptx | `crates/formats-office/src/pptx/**`, `tests/pptx*.rs`, `tests/fixtures/pptx/**`, the `# --- lane pptx ---` block |
| ms-misc | th/office-msmisc | `crates/formats-msmisc/**` |
| exports | th/office-exports | `crates/office-export/**`, `crates/artifact/src/export.rs` + `crates/artifact/src/tools.rs` (doc_export parts only) + `crates/artifact/Cargo.toml`, `crates/desktop/ui/src/components/notes/ExportMenu.tsx` (+ its test), generated wire bindings/fixtures from `just wire-schema-accept` |
| integ (phase 2) | th/office-integ | merges; `crates/formats-office/src/lib.rs`, `crates/formats-tools/src/office.rs` + `src/lib.rs` + `tests/office*.rs` (the `office_create` tool and conformance), Cargo.lock, docs |

Anything else needs the integrator. A lane that must touch a shared file writes the change into its report
instead. Cargo.lock: lanes may let cargo update it; the integrator resolves lock conflicts by re-running cargo.

Skeleton already on this branch: workspace deps for the three crates; `formats-tools` features
`formats-office`/`formats-msmisc` (in `all`) and their `register` calls; `theuth` features of the same names;
stub `register`/`create`/`spec_schema` per lane module; stub `office_export::markdown_to_docx/_pptx`.
Signatures in the skeleton are the contract: keep them (add, don't change).

## 4. Agent tools (decided)

- **Read/convert/edit existing files: the existing `file_*` tools.** Each lane registers its formats in the
  `formats` registry (`Format` trait). `file_edit` takes `args.ops` (per-format op list, §6). `file_convert` covers
  docx→md/txt/html, pptx→md/txt, xlsx/xls/xlsb/xlsm→csv/xlsx, msg→eml/md/json, access→csv, emf/wmf→svg/png.
- **Create new files: one new tool `office_create`** in `crates/formats-tools/src/office.rs` (integ lane), because
  the `Format` trait has no create op and a spec is not a file. Args:
  `{kind: "xlsx"|"docx"|"pptx", spec: object, path?: absolute path, timeout_secs?}`. Output lands in
  `<data_dir>/artifacts/formats/<session>/<stem>.<ext>` unless `path` is given (the description must say so).
  Risk: **mutating** (destructive if `path` exists and `overwrite: true`; refuse an existing path otherwise).
  It calls `formats_office::create(kind, &spec, &out)` on a blocking thread under the same deadline as file_*,
  returns `{path, summary, warnings}` and attaches nothing. `file_formats` / the prompt paragraph mention it;
  `office_create{kind}` with an empty spec returns `spec_schema(kind)` as an error hint.
- Risks: file_edit stays as today (mutating; in_place destructive).

## 5. Create specs (`formats_office::create`, JSON)

All paths are absolute. Unknown keys are ignored with a warning. Must not panic on bad specs (`FmtError::Args`).

**xlsx**
```json
{"properties": {"title": "Q4", "author": "theuth"},
 "sheets": [{
   "name": "Sales",
   "rows": [["Region", "Q1", "Q2", "Total"], ["North", 10, 12.5, "=SUM(B2:C2)"]],
   "start": "A1",
   "cells": [{"ref": "F1", "value": "=AVERAGE(D2:D9)", "format": "0.00", "style": {"bold": true}}],
   "columns": [{"col": "A", "width": 18}, {"col": "B:D", "width": 10, "format": "#,##0.00"}],
   "header_style": {"bold": true, "bg_color": "#DDEBF7", "border": "thin"},
   "freeze": {"row": 1, "col": 0},
   "merge": [{"range": "A12:D12", "value": "Note"}],
   "autofilter": "A1:D9",
   "tables": [{"range": "A1:D9", "name": "Sales", "style": "TableStyleMedium9", "total_row": false}],
   "charts": [{"type": "column", "title": "By quarter", "categories": "A2:A9",
               "series": [{"name": "Q1", "values": "B2:B9"}, {"name": "Q2", "values": "C2:C9"}],
               "anchor": "F3", "size": [480, 288], "x_title": "Region", "y_title": "Units"}]
 }]}
```
Cell values: number, bool, null, string; a string starting with `=` is a formula; `{"v": …, "format": "0%",
"style": {...}, "type": "date"}` for per-cell format (dates as ISO strings with `type: date`). Style keys: bold,
italic, underline, font, font_size, font_color, bg_color, align (left|center|right), valign, wrap, border
(thin|medium|thick), num_format. Chart types: column, bar, line, pie, doughnut, scatter, area. Chart ranges are
on the same sheet unless written `Sheet!A2:A9`.

**docx**
```json
{"properties": {"title": "Report", "author": "theuth"},
 "page": {"size": "a4"|"letter", "orientation": "portrait"|"landscape", "margins_mm": 25},
 "default_font": {"name": "Calibri", "size": 11},
 "header": "Acme — confidential", "footer": "Page {page} of {pages}",
 "blocks": [
   {"heading": "Overview", "level": 1},
   {"paragraph": "Plain text."},
   {"paragraph": [{"text": "Bold ", "bold": true}, {"text": "link", "link": "https://example.com"}, {"text": " code", "code": true}],
    "style": "Quote", "align": "justify"},
   {"list": ["one", {"text": "two", "children": ["two.a"]}], "ordered": true},
   {"table": {"rows": [["Name", "Qty"], ["Apples", "3"]], "header": true, "widths_pct": [70, 30], "style": "grid"}},
   {"image": {"path": "/abs/chart.png", "width_px": 480, "caption": "Figure 1"}},
   {"page_break": true},
   {"toc": true}
 ]}
```
Run keys: text, bold, italic, underline, strike, code, color, highlight, size, link. Headings use the built-in
`Heading1..6` styles so Word's navigation pane and theuth's reader see them.

**pptx**
```json
{"template": "/abs/brand.potx",
 "properties": {"title": "Plan", "author": "theuth"},
 "size": "16:9"|"4:3",
 "slides": [
   {"layout": "title", "title": "Plan 2027", "subtitle": "Draft"},
   {"layout": "bullets", "title": "Goals", "bullets": ["Ship", {"text": "Measure", "level": 1}]},
   {"layout": "two_column", "title": "Trade-offs", "left": ["Fast"], "right": ["Cheap"]},
   {"layout": "image", "title": "Arch", "image": "/abs/arch.png"},
   {"layout": "table", "title": "Budget", "table": [["Item", "Cost"], ["Infra", "10k"]]},
   {"layout": "chart", "title": "Growth", "chart": {"type": "column", "categories": ["Q1", "Q2"],
     "series": [{"name": "Users", "values": [10, 20]}]}},
   {"layout": "Title and Content", "placeholders": {"title": "From the template", "body": ["a", "b"]}}
 ],
 "fill": {"customer": "Acme"},
 "notes_default": null}
```
Every slide may carry `"notes": "speaker notes"`. With `template`: slides use the template's masters/layouts;
`layout` names a built-in kind above or a template layout by its name; `fill` replaces `{{key}}` text in every
slide copied from the template (template slides are kept unless `"keep_template_slides": false`). Without
`template`: ppt-rs's default theme. Chart types: column, bar, line, pie (first series), doughnut, area,
stacked_column. ppt-rs places the chart frame; `pptx/chart.rs` writes the chart part (c:plotArea with the chart
element, then c:catAx/c:valAx as siblings) and its embedded data workbook, because ppt-rs 0.2.39's chart XML
is invalid and PowerPoint and LibreOffice refuse the whole deck.

## 6. Edit ops (`file_edit` → `args.ops`, applied in order; all-or-nothing)

- **xlsx / xlsm / xltx / xltm** (umya-spreadsheet): `{"op":"set","sheet":"Sales","ref":"B2","value":12}` (a `=`
  string is a formula), `{"op":"set_range","sheet","start":"A10","rows":[[…]]}`, `{"op":"append_rows","sheet",
  "rows":[[…]]}`, `{"op":"insert_rows","sheet","at":5,"count":2}`, `{"op":"delete_rows","sheet","at","count"}`,
  `{"op":"add_sheet","name","rows"?}`, `{"op":"rename_sheet","from","to"}`, `{"op":"format","sheet","range",
  "num_format"?,"style"?}`, `{"op":"column_width","sheet","col","width"}`. Existing styles, other sheets,
  defined names and `vbaProject.bin` survive (test each).
- **docx / dotx / dotm / docm** (package-level XML via zip + quick-xml; docx-rs for appended blocks):
  `{"op":"replace","find","replace","all"?:true,"match_case"?:true}` — matches that span runs are replaced
  keeping the first run's formatting; `{"op":"fill","values":{"name":"Acme"}}` — `{{name}}` placeholders, also
  split across runs; `{"op":"append","blocks":[…create blocks…]}`; `{"op":"insert_after","find":"text",
  "blocks":[…]}`; `{"op":"delete_paragraphs","containing":"DRAFT"}`; `{"op":"set_properties","title"?,"author"?}`.
- **pptx / potx / pptm / ppsx** (ppt-rs editor): `{"op":"replace","find","replace","all"?}`,
  `{"op":"fill","values":{}}`, `{"op":"add_slide","slide":{…create slide…},"at"?:n}` (1-based),
  `{"op":"remove_slide","index":n}`, `{"op":"move_slide","from","to"}`, `{"op":"set_notes","index","text"}`.

The edit summary lists what each op changed (`{"op":"replace","count":3}`); an op that matched nothing is a
warning, not an error, unless `"strict": true`.

## 7. Registry formats (ids, extensions, ops)

| id | extensions | ops | convert_to |
|---|---|---|---|
| xlsx | xlsx, xlsm, xltx, xltm | inspect, query, render, convert, diff, edit | csv, xlsx, json, png |
| xlsb | xlsb | inspect, query, render, convert, diff | csv, xlsx, json, png |
| xls | xls | inspect, query, render, convert, diff | csv, xlsx, json, png |
| docx | docx, docm, dotx, dotm | inspect, query, convert, diff, edit | md, txt, html, json |
| pptx | pptx, pptm, potx, potm, ppsx, ppsm | inspect, query, convert, diff, edit | md, txt, json |
| msg | msg | inspect, query, convert | eml, md, txt, json (+ attachments written to out_dir) |
| pst | pst, ost | inspect, query, convert | csv, json |
| access | mdb, accdb | inspect, query, convert | csv, json |
| emf | emf | inspect, render, convert | svg, png |
| wmf | wmf | inspect, render, convert | svg, png |

Sniff: zip head `PK\x03\x04` plus a matching extension → 60; the zip's `[Content_Types].xml` main part (open the
file inside the op, not in sniff) confirms; OLE `D0 CF 11 E0` heads for msg/xls/mdb share CFB, so pair them
with the extension (Access `.mdb`/`.accdb` start `00 01 00 00 Standard Jet DB`/`Standard ACE DB` → 95).
`query` args (xlsx/xls/xlsb): `{sheet?, range?, header?: true, limit?}` → rows as JSON objects; docx:
`{heading?, contains?, tables?: true}`; pptx: `{slide?, contains?}`; msg: `{field?}`; pst:
`{folder?, contains?, limit?}`; access: `{table, columns?, where?: {col: value}, limit?}`. Render of xlsx
draws a sheet range as a PNG table with `formats::table`/`render` helpers. docx/pptx render (pages/slides to
PNG) is **out of scope** (no pure-Rust layout engine is chosen; rdocx is the candidate later).

## 8. Exports (lane exports)

- `ExportFormat` (crates/artifact/src/export.rs) gains `Docx` and `Pptx` (serde `docx`/`pptx`), additively on
  the wire (`just wire-schema-accept`; fixture diff adds only).
- `doc_export{format: "docx"|"pptx"}`: the note's/board's markdown plus the same print assets as PDF (rendered
  diagrams) → `office_export::markdown_to_docx(title, md, assets)` / `markdown_to_pptx` (one slide per `##`
  section; the title slide from the doc title; code excerpts as monospace text; diagrams/images as pictures;
  tables as tables). Headings stay Heading1..n; lists, tables, code blocks, links, images kept. Slide text is
  literal (ppt-rs reads bullet text as markdown, so `_`/`*` would turn into italics): bullets reach ppt-rs as
  markers and `office-export` writes the runs itself, with bold, italic, strike, monospace code and hyperlinks.
- UI: `ExportMenu.tsx` gains "Word (.docx)…" and "PowerPoint (.pptx)…" (`EXT` map + `pick`), passing the same
  diagram assets as PDF. Board and note menus both use this component.
- Decks (DocKind::Deck) → pptx: stretch only (its sections need the app to render); report as a gap if not done.

## 9. Tests and evidence (every lane)

- Unit/integration tests under the lane's `tests/` with small fixtures (generated in tests or committed with a
  `SOURCES.md` naming origin and licence; nothing over 200 KB).
- Every created file: (a) re-opened by the library that reads it (calamine / docx-rs read_docx / ppt-rs
  import); (b) **read back by theuth's own reader** `tools::doc::to_markdown(bytes, Format)` in a test
  (formats-office dev-dependency on `tools` is allowed for tests only) — headings/cells/slide titles appear;
  (c) structure check: every part named in `[Content_Types].xml` and every relationship target exists, all
  XML parts parse.
- Evidence on 333 (not in CI): `qlmanage -t -s 1200 -o /tmp/office-evidence/<lane> <file>` (Apple Quick Look
  renders OOXML → PNG) and `textutil -convert txt` for docx; LibreOffice (`soffice --headless --convert-to pdf`)
  only if installed (it is not on 333 as of 2026-12-17). Save created files and PNGs under
  `/tmp/office-evidence/<lane>/`.

## 10. Gates

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

Lanes run the gates for their own crates and do NOT land on bd/main; they commit on their branch, push it to bd
(`git push bd th/office-<lane>`), and stop. The integrator merges all lanes into `th/office-integ`, runs the
full gate, and lands. Linux: `cargo test` of formats-office/formats-msmisc/office-export in a Linux container
if docker exists on 333 (it does not as of 2026-12-17: report unverified). Windows: P50 over ssh (see knowledge
`hosts/p50-windows`; its remote `origin` is stale: fetch the branch from bd there), `cargo test -p formats-office
-p formats-msmisc -p office-export`.

## 11. Gaps (decided)

- OneNote .one: MPL-2.0 is outside the licence allowlist → gap unless the owner waives.
- Publisher .pub: no Rust reader → gap.
- docx/pptx → PNG/PDF render: no chosen layout engine → gap (rdocx 0.18 is the candidate for docx later).
- Deck → pptx: stretch.
- Linux proof: no docker on 333 → unverified unless the owner names a Linux node.

## 12. As built (integration, 2026-12-17)

Branch `th/office-integ` merges the five lanes (xlsx 233fb1078, docx 7473ffe63, pptx 78da613ce, msmisc 79763d3dc,
exports fe24c6342) onto this contract.

- **`office_create`** (`crates/formats-tools/src/office.rs`, feature `formats-office`): args `{kind, spec, path?,
  overwrite?, timeout_secs?}`. Default output `<data_dir>/artifacts/formats/<session>/<slug of properties.title, or
  workbook|document|presentation>.<ext>`, `-2`, `-3`, … when taken. `path` must be absolute; no extension adds the
  kind's; an extension of another kind is refused; missing parent directories are made. An existing path is refused
  unless `overwrite: true`, which makes the call **destructive** (`risk_for`); otherwise **mutating**. The file is
  written to a hidden sibling scratch name with the same extension and renamed into place, so a bad spec or a
  timeout never leaves a half-written file and never clobbers the old one. Empty/null spec → error carrying
  `spec_schema(kind)` (also as `structured.spec_schema`). Returns `{path, kind, summary, warnings, bytes}`.
  Registered in `register_on`; the prompt paragraph names it (and, with `formats-msmisc`, msg→eml attachments and
  Access `args.password`).
- **`formats_office::check_package(bytes)`**: the §9c structure check as a library function (content-type parts
  exist, internal relationship targets exist, every XML part parses); used by the integration tests.
- docx `append`/`insert_after` renumber the new `wp:docPr` ids above the document's largest, so appended pictures
  never duplicate an existing drawing id.
- `crates/artifact/src/rpc_hub.rs`: app-menu exports to docx/pptx are annotated like PDF (they use the mounted
  diagram SVG assets).
- Tests: `crates/formats-tools/tests/office_tool.rs` (args, default path, overwrite/risk, path rules, empty/bad specs,
  one create per kind incl. a .dotx) and `tests/office_conformance.rs` (the three acceptance files through
  `office_create`, then file_inspect/file_query/file_convert/file_edit and `tools::doc::to_markdown`). Both are
  `cfg(feature = "formats-office")`: run them with `cargo test -p formats-tools --features formats-office`.
- Known limits: pptx `remove_slide` leaves the removed slide's media/chart parts in the package (valid, not
  garbage-collected); Quick Look previews do not draw pptx charts; docx/pptx render stays a gap (§11).
