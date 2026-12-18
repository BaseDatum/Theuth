# 250 — Typst display surfaces (contract)

Status: contract for the typst swarm (typst-lead, 2026-12-17). Owner-approved scope: four surfaces —
A inline ```typst fences, B live paged `.typ` documents, C slide decks, D data-bound templates.
This file fixes names, wire shapes, file ownership and milestones. Builders may refine internals;
any change to a name or shape below is written back into this file in the same commit.

## 0. What exists (as of bd/main 510c709f3)

- Workspace deps (`Cargo.toml` ~L209): `typst-as-lib 0.17` (features `typst-kit-fonts`,
  `typst-kit-embed-fonts`), `typst 0.15`, `typst-layout 0.15`, `typst-pdf 0.15`, `typst-render 0.15`,
  `resvg 0.47` (held). The only compiler today is `crates/artifact/src/pdf.rs`: a process-wide
  `Engine` (`engine(extra_fonts)` L299) over `TypstEngine`, `compile()` (show `.pdf`, markdown via
  vendored cmarker or raw typst), `render_typst_png()` (L112), `format_diags()` (L150), `typst::comemo::evict(0)`
  after each compile. Assets: `crates/artifact/typst/{document.typ,transpile.typ,cmarker/}`.
- Surface fences: engine scanner `SURFACE_LANGS` (`crates/agent/src/context.rs` L581:
  json-render, openui, mermaid, model3d); UI port `crates/desktop/ui/src/lib/surface-fences.ts`.
  Validation + `<surface_error>`: `check_fences()` in `crates/agent/src/loop_.rs` (~L6750):
  json-render natively via `surface::check`, mermaid/openui via `tools::CheckFence` registry
  checkers; `surface::surface_error(&[FailedFence])` builds the message.
- Artifact kinds: `crates/artifact/src/kind.rs` `of(name)` → `Kind`; viewer dispatch
  `crates/desktop/ui/src/components/artifacts/Viewer.tsx`; TUI card `crates/tui/src/components/artifacts_apps.rs`.
- `render_visual`: `crates/artifact/src/render_tool.rs` (`RenderKind`; non-svg kinds rasterise through
  the connected app via `FenceSnapshotRequested`).
- Hub RPC pattern: `crates/artifact/src/rpc_hub.rs` (`#[rpc_core_macros::rpc_descriptors(owner = "artifact", …)]`
  + jsonrpsee `#[rpc(server, client)]`); TS bindings are generated and git-ignored under
  `crates/desktop/ui/src/rpc/bindings/` (`method.<owner>.input.ts` / `.output.ts`, `client.ts`, `methods.json`).
- Bundled skills are markdown next to their crate (`crates/surface/visualize.md`, `crates/document/board.md`,
  `crates/cells/cells.md`) exposed by a `skill()` fn.
- UI editor: `@uiw/react-codemirror` + `@codemirror/language-data` are already deps.

## 1. New crate `crates/typeset` (package `typeset`) — lane 1 owns

Workspace additions: `typst-svg = "0.15"`, `typst-ide = "0.15"` (click-to-source; drop it and say so
here if it drags a second typst), member `crates/typeset`. No duplicate typst versions
(`cargo tree -d -e normal | grep -i typst` must be empty of typst*). `crates/artifact` depends on
`typeset` and its `pdf.rs` may later reuse the font book; not required.

```rust
// crates/typeset/src/lib.rs (public API; serde camelCase on the wire unless stated)
pub enum Appearance { Light, Dark }                       // "light" | "dark"
pub struct Theme {                                        // injected as a preamble + @theuth/theme
    pub appearance: Appearance,
    pub fg: String, pub bg: String, pub accent: String, pub muted: String, // "#rrggbb"
    pub font: Option<String>, pub mono_font: Option<String>, // CSS-style comma list ("Helvetica, Arial"): a typst font fallback list
    pub size_pt: Option<f32>,                             // default 11
}
pub enum Layout { Inline, Paged }                         // "inline" | "paged"
pub struct VirtualFile { pub path: String, pub text: Option<String>, pub base64: Option<String> }
pub struct CompileRequest {
    pub source: String,
    pub layout: Layout,                                   // inline: page width/height auto, margin 4pt, fill none
    pub theme: Option<Theme>,                             // None = plain black on white (paged default)
    pub inputs: BTreeMap<String, String>,                 // sys.inputs
    pub files: Vec<VirtualFile>,                          // e.g. "data.json"; resolved before root
    pub root: Option<PathBuf>,                            // engine-local dir for relative paths (no escape)
}
pub struct Page { pub index: u32, pub hash: String, pub width_pt: f64, pub height_pt: f64, pub svg: String }
pub struct Diag {
    pub severity: String,                                 // "error" | "warning"
    pub message: String, pub hints: Vec<String>,
    pub file: Option<String>,                             // None = the main source
    pub line: u32, pub col: u32, pub end_line: u32, pub end_col: u32, // 1-based, in the USER's source
}
pub struct Note { pub page: u32, pub text: String }       // presenter notes, see §5; page = 0-based, same as Page.index
pub struct CompileOutput {
    pub key: String,                                      // cache key: sha256(source|layout|theme|inputs|files)
    pub ok: bool, pub pages: Vec<Page>, pub diagnostics: Vec<Diag>,
    pub notes: Vec<Note>, pub slides: bool,               // slides = imports @theuth/slides (or <theuth-slides> metadata)
    pub cached: bool, pub millis: u32,
}
pub fn compile(req: &CompileRequest) -> CompileOutput;    // blocking; callers spawn_blocking; LRU cache (256 entries / 64 MiB)
pub fn check(source: &str) -> Vec<Diag>;                  // inline-layout compile, errors only (fence validation)
pub fn export(req: &CompileRequest, fmt: ExportFormat, scale: f32) -> anyhow::Result<Vec<Vec<u8>>>; // pdf → 1 blob; png/svg → per page
pub enum ExportFormat { Pdf, Png, Svg }
pub struct DocSession { … }                               // persistent World per open document (comemo reuse)
pub fn sessions() -> &'static DocSessions;                // open/update/close/jump, idle-evict after 10 min
pub fn skill() -> String;                                 // lane 5 writes the body (crates/typeset/typst.md)
```

Theme preamble (inline and themed paged): the user's source is compiled as the virtual file
`/main.typ` included from a generated `/__theuth_root.typ` holding the `set page/text` rules, so every
diagnostic line:col is relative to the user's text. Inline layout:
`#set page(width: auto, height: auto, margin: 4pt, fill: none)`, `#set text(fill: rgb(fg), font: …, size: …)`;
math, tables (`stroke: muted`) and links (`accent`) follow the theme. A source may still override with its
own `#set page(...)`. Fonts: embedded typst-kit fonts + system fonts, built once per process.
`@theuth/theme:0.1.0` (virtual package) exports `fg bg accent muted appearance`
(dict values from the request theme; defaults when unthemed). Packages under `@theuth/*` are embedded
from `crates/typeset/packages/<name>/<version>/` (all files, via build.rs or `include_dir`).

Typst Universe (`@preview/*`): offline-first. If typst-as-lib 0.17 / typst-kit offer package download
(feature `packages`), enable it with the cache at `<data_dir>/typst/packages` and network only on a cache
miss; otherwise `@preview` imports fail with a clear diagnostic. Lane 1 records what works in §9.

As built (lane 1): `typeset` implements its own `typst::World` (`src/world.rs`, the typst-cli pattern) over
typst-kit fonts instead of typst-as-lib's world, so a session can keep one world and swap `/main.typ` in
place (`Source::replace`, incremental reparse + comemo reuse). Additions to the API above:
`Config { data_dir, font_dirs, network }` + `configure()` (the artifact plugin calls it at start with
`rt.data_dir`, `artifact.fonts`, `network: true`); `preview(req, max_edge) -> Preview { pages, png, diagnostics }`
(page-1 PNG for `show`); `picture(req, px_per_pt) -> Picture { png, svg, width, height, pages }` (page 1 on
the theme `bg`, for `render_visual`/channel pictures); `format_diags`. `Diag.line == 0` = no location;
`Diag.file` is `None` for `/main.typ`, else a project path, `@ns/name:ver/path`, or `theme preamble`.
`@theuth/theme` also exports `themed: bool`. `Page.hash` hashes the laid-out frame (incl. source spans):
equal hash ⇒ identical SVG; after a full reparse unchanged pages may get a new hash and be resent.

## 2. RPC (hub, `owner = "typst"`, audience owner; bindings `method.typst.*.ts`) — lane 1 owns

| method | params | result |
|---|---|---|
| `typst_compile` | `{ source, layout, theme?, inputs?, files? }` | `CompileOutput` |
| `typst_doc_open` | `{ artifact: string, theme? }` (record call id, artifact id or name; always the latest version of that session+name) | `{ session: string, artifact: string, version: u32, name: string, source: string, output: CompileOutput }` (`artifact` = artifact id) |
| `typst_doc_update` | `{ session, source }` (full text; client debounces 150 ms) | `CompileOutput` (pages whose `hash` the client already has may carry `svg: ""`; client keeps its copy) |
| `typst_doc_save` | `{ session }` | `{ artifact, version }` (new artifact version, same name) |
| `typst_doc_jump` | `{ session, page, xPt, yPt }` (`page` 0-based like `Page.index`; pt from the page's top-left) | `{ line, col } \| null` |
| `typst_doc_close` | `{ session }` | `null` |
| `typst_export` | `{ session? , source?, format: "pdf"\|"png"\|"svg", page?: u32, scale?: f32 }` (exactly one of session/source; png/svg store one artifact per page `<stem>-N.png`, `page` keeps one; a `source` export is recorded under the export session) | `{ artifact: string, name: string, paths: string[] }` (stored as an artifact; UI offers download/open) |
| `typst_render` | `{ template: string, data?: Json, dataFiles?: VirtualFile[], inputs?, out: "pdf"\|"png"\|"svg", name?: string }` | `{ artifact, paths: string[], pages: u32, diagnostics: Diag[] }` (`artifact` empty + diagnostics when the template does not compile) |

`theme` on the wire is `Theme` above. Params are positional in the order the table lists them (the hub's jsonrpsee
convention): the UI calls `api.typst_compile(source, layout, theme)`. Sessions are per-connection-agnostic ids; the engine keeps them
in `typeset::sessions()`. Live agent edits: when an artifact named `*.typ` gets a new version (show with
`content`/`edits`/`path`), the existing `artifact.shown` event fires; an open pane for that artifact
reloads the source (if the user has no unsaved local edit; otherwise shows "agent changed this — reload").

Wire types: any new struct crossing `crates/wire` goes through `just wire-schema-accept` (additive only).

## 3. Artifact kind `.typ` — lane 1 (engine) / lane 3 (UI)

- `kind.rs`: `Some("typ") => Kind::Typst`, mime `text/x-typst`; `Kind::Typst` serialises as `"typst"`.
- `show{content, name:"x.typ"}` / `show{path:"/abs/dir/main.typ"}`: store the source as an artifact version,
  compile it (paged, unthemed), return a page-1 PNG preview in the result like `.pdf` does, and report
  diagnostics in the result text (`x.typ:12:5: error: …`) without refusing to store. `path` sets the
  document root to the file's directory for relative `#image("fig.png")` / `#read("data.csv")`. As built:
  the root is `Artifact::origin`'s directory of the newest version of that name shown from a `path`
  (read in place at compile time, not copied; no `typstRoot` metadata, no schema change). Content-only
  `.typ` artifacts have no root (relative reads fail with a located diagnostic).
- `show{name, edits}` works for `.typ` like any text artifact (that is the agent's edit path; no separate
  typst_doc_edit tool).
- TUI: `.typ` card shows the source with a one-line "N pages · open in app" footer.

## 4. Surface A — inline ```typst fences

- Fence info string exactly `typst`. Added to `SURFACE_LANGS` (context.rs) and `surface-fences.ts`
  (`SurfaceLanguage` gains `'typst'`, placeholder `◌ typeset block omitted`).
- Validation: `check_fences` checks typst NATIVELY via `typeset::check(body)` (like json-render, not a
  registry checker), within `MAX_CHECKED_FENCES`/`MAX_CHECKED_FENCE_BYTES`; each `Diag` becomes
  `SpecError { path: "line:L:C", message }` and the offending line is quoted as mermaid's is.
  So a broken typst fence yields `<surface_error>` and the agent self-corrects.
- UI: `components/chat/TypstBlock.tsx` renders a fence via `typst_compile` (layout inline, theme from the
  CSS tokens via `lib/typst-theme.ts` → `Theme`, re-requested on theme flip), inserts each page's SVG
  (sanitised: no scripts/foreignObject/external hrefs), sized to the SVG's pt size, crisp at any zoom.
  Client cache: `Map<key, CompileOutput>`; while streaming an unclosed fence show the source dimmed.
  Errors: compact card — first diagnostic `line:col message`, hints, a toggle to show source with the
  line marked. Used by chat replies, notes code blocks, board blocks and deck markdown wherever
  mermaid renders today.
- Channel pictures / `render_visual{kind:"typst"}`: rendered ENGINE-side (`typeset::export` png/svg,
  inline layout, theme by `appearance`), no app needed. Slack/Telegram picture paths use the same.
- TUI: shows the fence source in a bordered block titled `typst`; where the terminal supports images
  (kitty/iTerm2/sixel as the TUI already detects for images), a PNG from `typeset::export`.

## 5. Surface C — slides `@theuth/slides:0.1.0` — lane 4

- Package files: `crates/typeset/packages/slides/0.1.0/{typst.toml,lib.typ,…}` (lane 1 creates a
  placeholder; lane 4 owns the content). API (stable): `#show: slides.with(title:, author:, date:, theme: auto)`,
  `#slide(title: none)[…]`, `#title-slide(...)`, `#section(...)`, `#note[…]` (presenter notes),
  `#pause` optional. Pages 16:9 (`width: 25.4cm, height: 14.29cm` or `presentation-16-9`), theme-aware
  through `@theuth/theme`. `#note[...]` emits `#metadata((text: …)) <theuth-note>`; the engine collects
  them into `CompileOutput.notes` with their page. The package emits `#metadata(true) <theuth-slides>`
  so `CompileOutput.slides` is true.
- UI: a `.typ` artifact with `slides: true` shows a Present button; present mode = full-screen page
  viewer, ←/→/space/PageUp/PageDown, swipe on touch, Esc exits, `N` toggles presenter notes panel,
  slide counter, thumbnails strip. Built on lane 3's page components (`components/typst/`).

## 6. Surface D — data-bound templates — lanes 1 + 5

- `typst_render` tool (runtime function, mutating, owner audience): `template` is either inline source
  (contains `#` or a newline), an artifact name/id of a `.typ`, or a saved template name resolved from
  `<data_dir>/typst/templates/<name>.typ` (+ sibling assets). `data` is exposed as virtual `data.json`
  AND `sys.inputs.data` (JSON string); `dataFiles` add more (`data.csv`, `data.yaml`). Output stored as
  an artifact (`name` default `<template>.<out>`), returned as `{artifact, paths, pages, diagnostics}`.
  Routines call it on a schedule to regenerate reports.
- Saving a template = writing `<data_dir>/typst/templates/<name>.typ` (write_file) — documented in the
  skill; no new tool.
- Examples (lane 5): `crates/typeset/examples/{report,invoice,status}.typ` + sample `*.json`, referenced
  from the skill; NOT product chrome. `typeset::TEMPLATES` (`[Template {name, source, sample}; 3]`, in
  `src/skill.rs`, re-exported from `lib.rs`) embeds them and `first_run` writes each
  to `<data_dir>/typst/templates/<name>.{typ,json}` when absent (never overwritten), so
  `typst_render(template: "invoice", …)` works out of the box. Templates read their data with
  `if "data" in sys.inputs { json(bytes(sys.inputs.data)) } else { json("data.json") }`.

## 7. Surface B — live document pane — lane 3

- `components/typst/` (new dir, lane 3): `TypstDocPane.tsx` (CodeMirror left with typst highlighting —
  `@codemirror/language-data` has no typst: use a small StreamLanguage/legacy mode in
  `components/typst/typst-lang.ts`; right: paged SVG preview), `PageStrip.tsx`, `TypstPage.tsx`
  (sanitised SVG page, click → `typst_doc_jump` → editor cursor), `useTypstDoc.ts` (open/update debounced
  150 ms/close/save, keeps scroll position across recompiles, keeps old pages on a failing compile with an
  error bar), export buttons PDF/PNG (`typst_export`), Save version (`typst_doc_save`).
- Viewer.tsx dispatches `kind === 'typst'` → `TypstDocPane`; chat `ArtifactCard` shows page-1 thumbnail +
  "N pages". iPhone/compact width: preview-first with an Edit toggle; slides get a Present button (lane 4).
- As built (lane 3): `TypstDocPane({ artifact, fill?, toolbarExtra? })` where
  `toolbarExtra?: (ctx: { view: DocView; doc: TypstDoc; current: number }) => ReactNode` (lane 4 renders Present when
  `view.slides`; `view.pages`/`view.notes` feed present mode; `current` is the page in view). `DocView`/`TypstDoc` live in
  `components/typst/doc.ts`; reusable page pieces: `TypstPage({ page, maxWidth?, onPoint? })`, `PageStrip({ pages, current,
  onSelect, orientation? })`. The pane calls `typst_doc_open(artifact.call_id)` (the record's `call_id`). All RPC
  positional-param knowledge is in `components/typst/rpc.ts`. Pages render as sanitised SVG in `<img>` (data URL).
  Compact = `useIsMobile()` or pane width < 640 px.

## 8. File ownership (disjoint; touch nothing else without writing it here)

- Lane 1 engine: `Cargo.toml`, `Cargo.lock`, `crates/typeset/**` except `packages/slides/**`, `typst.md`,
  `examples/**`, `src/skill.rs` body; `crates/artifact/src/{kind.rs,lib.rs,tools.rs (show .typ),render_tool.rs,
  rpc_hub.rs or new rpc_typst.rs}`, `crates/artifact/Cargo.toml`, hub RPC registration, `crates/wire/**`,
  `crates/tools/src/builtins.rs` (typst_render registration), TS binding generation. Also touched (as built):
  `crates/artifact/src/{store.rs (show .typ compile/preview, edits base), search.rs (index .typ text)}`, and a
  compile-only arm in `crates/tui/src/components/artifacts_apps.rs` (`Kind::Typst` reads/renders as text,
  lane 3 replaces it with the real card).
- Lane 2 inline: `crates/agent/src/{context.rs,loop_.rs}` (typst in SURFACE_LANGS + native check),
  `crates/agent/Cargo.toml`, `crates/surface/src/lib.rs` (only if the error formatting needs it),
  `crates/desktop/ui/src/lib/{surface-fences.ts,typst-theme.ts,typst-types.ts}`, `components/chat/TypstBlock.tsx`
  (+ tests), fence routing in `MessageAssistant.tsx`, `editor/CodeBlock.tsx` + `editor/codeLanguages.ts` (typst language entry),
  `board/blocks.ts`/`BoardReader.tsx`,
  `decks/deck-markdown.tsx`, `dev/fence-stream-fixture.tsx`, `crates/tui/**` fence fallback. As built: `agent → typeset`
  puts typst's `palette` (blanket `AsRef<PreAlpha<_>> for [T; N]`) in every agent dependent's graph, so `[u8; N].as_ref()`
  comparisons there no longer infer; lane 2 fixes those call sites (`crates/link/src/follow.rs`) by slicing instead.
- Lane 3 document: `crates/desktop/ui/src/components/typst/**` (except `Present*`), `artifacts/Viewer.tsx`,
  `chat/ArtifactCard.tsx`, `library/sources/artifacts.ts` (+ its `KINDS` list in `library/libraryFilter.test.ts`),
  `lib/typst-types.ts` (identical copy of lane 2's), `FileView.tsx` if needed, `crates/tui/src/components/artifacts_apps.rs`.
- Lane 4 slides: `crates/typeset/packages/slides/**`, `crates/desktop/ui/src/components/typst/Present*.tsx`
  (+ `present-*.ts`), one Present-button hook-up line in `TypstDocPane.tsx` (coordinate: lane 3 exports
  a `toolbarExtra` slot; lane 4 fills it).
- Lane 5 docs: `crates/typeset/{typst.md,examples/**,src/skill.rs,tests/examples.rs}`,
  `crates/surface/{visualize.md,src/prompt.rs}` (when to use ```typst; `surface_error` names typst),
  the `show` and `render_visual` tool description strings plus the `render_visual` sentence of the
  artifact `PROMPT` (text only, in `crates/artifact/src/tools.rs` / `render_tool.rs` — coordinate:
  lane 5 edits only those string literals), `crates/theuth/harness.md` mention, skill registration +
  template install lines in `crates/theuth/src/main.rs` `first_run`, `typeset` dep in `crates/theuth/Cargo.toml`,
  the `skill` re-export line in `crates/typeset/src/lib.rs` (`pub use skill::{TEMPLATES, Template, skill}`).

## 9. Milestones and findings

- M0 (lane 1, first ~30 min): `crates/typeset` compiling with the public API above (real `compile`/`check`
  for inline+paged SVG, stubs allowed for sessions/jump/export), `typst-svg` in the workspace, RPC methods
  declared and registered, generated bindings, pushed to `th/typst-engine` with commit subject starting
  `typst M0:`. Lanes 2–5 merge it when they need real calls; until then UI lanes hand-patch the git-ignored
  bindings from §2.
- Findings (lane 1, as built):
  - Packages: typst-as-lib 0.17 has `packages` + `ureq`/`reqwest` features, but its resolver is tied to its
    own world. `typeset` uses typst-kit 0.15 `universe-packages` (`UniversePackages` + `FsPackages::store`,
    atomic unpack) with its own `Downloader` over ureq 3 + rustls (no `system-downloader`: native-tls/openssl).
    Cache `<data_dir>/typst/packages/<ns>/<name>/<ver>/`; a hit never touches the network; a miss downloads
    once (serialised) when `Config::network`; other namespaces are cache-only (drop a local package there).
    Network-free path tested (`preview_package_from_cache_without_network`); live fetch verified 2026-12-17
    (`TYPESET_TEST_NETWORK=1 cargo test -p typeset -- --ignored live_universe_download`: `@preview/example:0.1.0`
    downloaded from packages.typst.org, unpacked into the cache, compiled).
  - typst-ide 0.15.1: yes, same typst 0.15.1 (`cargo tree -d -e normal` has no typst* duplicate);
    `jump_from_click` drives `typst_doc_jump`.
  - comemo: stateless compiles `evict(10)`; sessions never evict per compile (close/idle sweep evicts(10)).
    `artifact::pdf` still calls `evict(0)` after each PDF compile, which also drops session memos (next session
    update recompiles cold once) — acceptable, noted for a later pdf.rs cleanup.
  - Timings (debug build, `cargo test -p typeset -- --nocapture`, loaded shared machine): cold inline compile
    1712 ms (first compile in the process, includes building the font book), cached 0.015 ms (LRU hit),
    3-page doc session update 9.6 ms (one page re-rendered, two sent as `svg: ""`).
