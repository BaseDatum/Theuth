# Gaps swarm — common lane brief (verbatim, incl. frozen seams W/T/D/Y)

You are ONE LANE of a parallel swarm of 11 writers closing five fidelity gaps in the theuth desktop app's port from Tauri + React to the Rust UI framework Rune. Ten other writers work in the same tree at the same time on other files. Afterwards ONE integrator compiles everything and fixes it up. The owner's bar is EXACT parity with the current React app: same look, same behaviour, every state.

THE FIVE GAPS (whole swarm):
1. No web view: HTML pages (show html artifacts), cell text/html outputs, the browser/web tile and MCP app cards render a native preview or open externally instead of rendering inline.
2. Cell terminals: commands that only print work, but full-screen programs (vim, htop, less, TUIs) inside user cells don't (no VT emulation, no input, no resize).
3. Diagram snapshots: only mermaid fences can be turned into an image; json-render, openui and html snapshot requests from the engine fail fast.
4. 3D viewer: Model3D / Scene3D draw a flat 2D projection instead of a real interactive 3D view.
5. Typst: read-only preview; live editing of .typ documents (editor + live paged preview + diagnostics + export) isn't ported.

WHERE THINGS ARE
- Working tree: /Users/sky/Develop/skymoore/theuth-rune-gaps (git worktree, branch `rune-gaps`). The port is `rune-ui/` (its own cargo workspace). Read rune-ui/CONTRACT.md and rune-ui/notes/ (integrator notes, s3 parity checklist) first so you follow the port's conventions (state, Cx/Tx, theme tokens, rpc client, wire types under rune-ui/src/wire).
- The React source being mirrored: /Users/sky/Develop/skymoore/theuth-rune-gaps/crates/desktop/ui/src/ (e.g. components/model3d/, components/typst/, mcp-app/, components/chat/WebFrame*, cell terminal components; grep for what you need). Port behaviour from it faithfully.
- The engine side (Rust) lives in /Users/sky/Develop/skymoore/theuth-rune-gaps/crates/ (e.g. crates/typeset, crates/theuth-3d, crates/theuth-3d-spec, the engine's RPC methods). The wire methods the UI may call are listed in rune-ui/src/wire/methods.rs and rune-ui/src/wire/NAMES.md.
- Rune framework: /Users/sky/Develop/misc/rune (read-only). Read /Users/sky/Develop/misc/rune/REACT.md and /Users/sky/Develop/misc/rune/crates/rune/README.md first, and grep /Users/sky/Develop/misc/rune/docs/api-index.md before naming ANY Rune API: never invent one. Relevant real APIs: `El::native_view` / `El::native_view_under` (host an app-owned NSView/HWND/etc. at an element's box; crates/rune-el/src/el/rare/native_view.rs), `Tx::capture_subtree(key, ..)` and `Tx::capture_frame_rect` (pixel capture), `rune::Latest<T>` and rune_core::task (off-UI work), `Tx::wake_after`, `El::hover` styles, rune-kit's `code-editor`, `syntax`, `ansi-log`, `zoom-pan` features, rune-highlights, rune-svg, rune-image, rune-edit.
- Prefer existing crates already in the local cargo cache (no new git deps on another Rune rev): wry 0.58 (WKWebView/WebView2/WebKitGTK; can attach as a child of a raw window handle), vt100 0.18, portable-pty 0.9 (engine side only), typst 0.15 + typst-ide 0.15 + typst-syntax, typst-render/typst-svg, resvg 0.51, gltf 1.4, stl_io 0.11, tobj 4, glam, and the theuth workspace crates `theuth-3d` / `theuth-3d-spec` (forma-backed 3D layer) and `typeset` (Typst compile to SVG pages, doc sessions, export).

PERFORMANCE RULES (a performance pass is running in parallel; do not add new warnings): no blocking IO, RPC, file reads, compiles, parses of large inputs or rasterization in update, poll, view or event handlers: do it on a thread or rune::Latest and wake. poll returns true only when visible state changed. Hover/press visuals use El hover/press styles, not app state. Heavy per-frame work is cached (memo) or precomputed. Start slow setup from on_ready, not the first view.

HARD RULES
- Do NOT compile, build, check, test or run anything (no cargo, rustc, rust-analyzer, bun, npm, node, tsc, rune). The machine is shared and loaded; only the integrator compiles. Read-only commands (ls, cat, rg, grep, wc, git diff/status/log) and python3 for reading are fine.
- Edit ONLY the files your lane OWNS (listed below) and new files under the directories it owns. Everything else is read-only for you, including Cargo.toml files, any mod.rs/lib.rs you don't own, src/app.rs, src/main.rs, src/rpc/*, src/wire/*.
- Anything you need changed outside your files (a Cargo dependency, a `mod` line, a new wire method or type, a dispatch hook in app.rs, a call site in another lane's file) goes in YOUR notes file rune-ui/notes/gaps/<your-lane>.md as an exact edit for the integrator: file, where, the code to add. Keep that file current as you go.
- Shared interfaces (SEAMS) are given below with names and signatures. If you OWN a seam, write its file FIRST (within your first ~10 minutes) with the exact public signatures (bodies may be todo!() at first), then implement it. If you CONSUME a seam, code against the names given; read the owner's file once it exists and match it. If a seam truly cannot work as given, keep the given names, add what you need, and record the deviation in your notes file.
- Never edit /Users/sky/Develop/misc/rune or anything outside /Users/sky/Develop/skymoore/theuth-rune-gaps.
- Git: no commit, add, reset, checkout, stash, clean or branch. The parent commits.
- No subagents, no questions to anyone: decide, and write each decision in your notes file.
- Deadline: 60 minutes. Write real, complete code, not stubs: the integrator will compile it, not finish it.

SEAMS (frozen names; owner in brackets)
W. [gaps-web-host] module `crate::web` in rune-ui/src/web/mod.rs (+ files under src/web/ except src/web/mcp_bridge.rs):
   pub enum WebSource { Html { html: String, base_url: Option<String> }, Url(String), File(std::path::PathBuf) }
   pub enum WebHeight { Fixed(f32), Content { min: f32, max: Option<f32> }, Fill }
   pub struct WebSpec { pub key: String, pub source: WebSource, pub height: WebHeight, pub themed: bool /* inject the app theme CSS variables (--background --foreground ... like the React iframe) */, pub sandbox: WebSandbox, pub transparent: bool }
   pub enum WebSandbox { Artifact /* scripts on, no top navigation, links open externally */, Browser /* normal browsing */, McpApp /* scripts on, message bridge on */ }
   pub enum WebEvent { ContentHeight(f32), Console { level: String, text: String }, Message(serde_json::Value) /* page -> host */, TitleChanged(String), UrlChanged(String), Loading(bool), LinkClicked(String) }
   pub fn web_view<S: 'static>(spec: &WebSpec, cx: &mut Cx<S>, on_event: impl Fn(&mut S, WebEvent, &mut Tx) + 'static) -> El
   pub fn web_post(key: &str, message: &serde_json::Value)   // host -> page message
   pub fn web_eval(key: &str, js: &str)
   pub fn web_navigate(key: &str, action: WebNav)   // pub enum WebNav { Back, Forward, Reload, Stop, Go(String) }
   pub fn web_snapshot(spec: &WebSpec, width: f32, scale: f32, done: impl FnOnce(Result<Vec<u8> /* PNG */, String>) + Send + 'static)  // offscreen, works with no visible view
T. [gaps-term-core] module `crate::term` in rune-ui/src/term/:
   pub struct Term  — VT state (vt100 or equivalent) with scrollback
   impl Term { pub fn new(rows: u16, cols: u16) -> Self; pub fn feed(&mut self, bytes: &[u8]); pub fn resize(&mut self, rows: u16, cols: u16); pub fn size(&self) -> (u16, u16); pub fn generation(&self) -> u64; pub fn title(&self) -> Option<&str>; pub fn alt_screen(&self) -> bool; pub fn app_cursor(&self) -> bool; pub fn mouse_mode(&self) -> MouseMode; pub fn bracketed_paste(&self) -> bool; pub fn plain_text(&self) -> String }
   pub struct TermViewOpts { pub key: String, pub focused: bool, pub min_rows: u16, pub max_rows: Option<u16>, pub fill: bool, pub font_size: f32 }
   pub enum TermInput { Bytes(Vec<u8>), Resize { rows: u16, cols: u16 }, Focus(bool) }
   pub fn term_view<S: 'static>(term: &Term, opts: &TermViewOpts, cx: &mut Cx<S>, on_input: impl Fn(&mut S, TermInput, &mut Tx) + 'static) -> El   // renders the grid, handles keys/paste/mouse/selection/copy, reports resize from its laid-out box
D. [gaps-3d-render] module `crate::three_d` in rune-ui/src/three_d/:
   pub enum ModelSource { Bytes { data: std::sync::Arc<[u8]>, format: ModelFormat }, Path(std::path::PathBuf), Url(String) }   // pub enum ModelFormat { Glb, Gltf, Stl, Obj, Ply, Forma }
   pub struct ViewerSpec { pub key: String, pub model: Option<ModelSource>, pub scene: Option<serde_json::Value> /* Scene3D spec, same JSON the React Scene3DView takes */, pub view: Option<String>, pub wireframe: bool, pub measure: bool, pub height: f32, pub dark: bool }
   pub enum ViewerEvent { Loaded { triangles: u64, bounds: [f32; 6] }, Error(String), Picked(Option<String>), CameraChanged }
   pub fn viewer<S: 'static>(spec: &ViewerSpec, cx: &mut Cx<S>, on_event: impl Fn(&mut S, ViewerEvent, &mut Tx) + 'static) -> El   // real perspective 3D, lit, orbit/pan/zoom, view presets, wireframe, measure, matching Model3DStage/Scene3DView
   pub fn viewer_command(key: &str, cmd: ViewerCmd)   // pub enum ViewerCmd { ResetView, SetView(String), Wireframe(bool), Measure(bool), Screenshot }
   pub fn render_png(spec: &ViewerSpec, width: u32, height: u32, done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static)   // offscreen
Y. [gaps-typst-session] module `crate::typst_doc` in rune-ui/src/typst_doc/ (session.rs, mod.rs):
   pub struct TypstDoc  — one open .typ document: source text, version, pages, diagnostics, compile status, dirty/saved state, export state
   pub struct TypstPage { pub index: usize, pub width_pt: f32, pub height_pt: f32, pub svg: std::sync::Arc<str> }
   pub struct TypstDiag { pub severity: DiagSeverity, pub message: String, pub file: String, pub range: std::ops::Range<usize>, pub hints: Vec<String> }
   impl TypstDoc { pub fn open(target: DocTarget) -> Self /* pub enum DocTarget { Path(PathBuf), Artifact(String), Session { id: String } } */; pub fn source(&self) -> &str; pub fn version(&self) -> u64; pub fn apply_edit(&mut self, range: std::ops::Range<usize>, text: &str); pub fn set_source(&mut self, text: String); pub fn pages(&self) -> &[TypstPage]; pub fn diagnostics(&self) -> &[TypstDiag]; pub fn status(&self) -> CompileStatus; pub fn poll(&mut self, tx: &mut Tx) -> bool /* takes background results; true only when visible state changed */; pub fn save(&mut self); pub fn export(&mut self, format: ExportFormat /* Pdf, Png, Svg */, dest: Option<PathBuf>); pub fn completions(&self, cursor: usize) -> Vec<Completion>; pub fn jump_from_click(&self, page: usize, x_pt: f32, y_pt: f32) -> Option<usize>; pub fn jump_from_cursor(&self, cursor: usize) -> Option<(usize, f32, f32)> }
   Compiles debounced and off the main thread (through the engine's typst/doc-session RPCs if the React app uses them, else in-process via the `typeset` crate/typst; decide from components/typst/rpc.ts and doc.ts and src/wire/types/typst.rs, and keep it identical to what React does).
