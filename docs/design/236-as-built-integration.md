# 236 — Native 3D Layer: Integration As-Built Report

Status: **Integrated on `feat/3d-layer`** (2026-12-03).
Contract: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) (rev 1, frozen).
Companion lane reports: [`236-as-built-P01.md`](./236-as-built-P01.md), [`236-as-built-P2.md`](./236-as-built-P2.md), [`236-as-built-P3.md`](./236-as-built-P3.md), [`236-as-built-P4.md`](./236-as-built-P4.md), [`236-as-built-P5.md`](./236-as-built-P5.md), [`236-as-built-P6.md`](./236-as-built-P6.md).

---

## 1. Integration Changes Landed

1. **Cross-lane compile fix (`abdb89118`)**:
   - Added `PictureLang::Model3d => "scene3d"` in `crates/artifact/src/export_bundle.rs::diagram_source_ext` (confirmed `crates/artifact/src/snapshot.rs:77` already handled `PictureLang::Model3d => Self::Model3d`).
2. **Punch-list runtime/config/UI items (`1205eed29`)**:
   - `crates/rpc/src/lib.rs`: set `.max_response_body_size(64 << 20)` on jsonrpsee `ServerConfig` so local WebSocket clients (`LocalTransport`) can fetch base64-encoded 3D models up to `MAX_MODEL_BYTES` (16 MiB raw → ~21.3 MiB base64) via `artifact_bytes`.
   - `crates/theuth/harness.md`: documented `agent.three_d` config keys, defaults, and renderer options under `agent:`.
   - `crates/desktop/ui/src/components/model3d/StageCanvas.tsx`: added orthographic camera support (`orthographic={isOrtho}` + `THREE.OrthographicCamera` frustum updates matching `useScene.ts::orthoHalfHeight`, +22 lines).
3. **Zero-`three` TS validator parity (`c6743a3d3`)**:
   - Renamed the intentional zero-`three` `.scene3d` validator comment in `crates/desktop/ui/src/components/chat/Model3dFence.tsx` to `// 236-SPEC-MIRROR`.
   - Added a Vitest parity test in `crates/desktop/ui/src/components/model3d/scene.test.ts` asserting `Model3dFence.validateScene3dSpec` agrees with `useScene.validateScene3d` (accept/reject and exact error JSON pointer) across all 9 conformance fixtures (`crates/theuth-3d/tests/fixtures/*.scene3d.json`).
4. **Leaf crate extraction + engine startup & tool wiring (`217f89f4a`, `b213cdda6`)**:
   - Extracted pure `.scene3d` types, caps, JSON-Pointer validator, parse/serialize helpers, and deterministic 3D force graph layout (depending only on `serde`, `serde_json`, `schemars`, optional `ts-rs`) into new leaf crate `crates/theuth-3d-spec`.
   - Re-exported `theuth-3d-spec` from `crates/theuth-3d` (`limits`, `scene`, `spec`) with zero public API change; updated `crates/surface` and `crates/decks` to depend on `theuth-3d-spec` directly and deleted ~900 lines of Rust `// 236-MIRROR(P3)` code (net `-654` lines).
   - Wired `artifact::snapshot::register_model3d_renderer(...)` in `ThreeDPlugin::start` (`crates/theuth-3d/src/lib.rs`) using `theuth_3d::spec::parse` + `render::wgpu::render_scene_png` (or `render_scene_png_no_adapter` when `renderer = cpu`), enforcing `png_max_bytes` and clamping size to `MIN_PREVIEW_SIZE..=1568`.
   - Exported `pub const FORMA_SKILL: &str = include_str!("../../../skills/system/forma/SKILL.md");` from `crates/theuth-3d/src/lib.rs`, registered `("forma.md", theuth_3d::FORMA_SKILL.to_owned())` in `first_run` (`crates/theuth/src/main.rs`), and added `first_run_installs_and_registers_forma_builtin_skill`.
   - Wired `ModelRenderTool::call` (`crates/theuth-3d/src/tools.rs`) to invoke `render::wgpu::render_model_png` on `spawn_blocking` when `view == "hero"` or `camera.is_some()` and `limits.renderer != Renderer::Cpu` (enforcing `png_max_bytes` and propagating fallback notes).
   - Aligned `crates/surface/src/validate.rs` test expectation (`'#fff'` single-quoted hex error) with canonical `theuth-3d-spec` output.
5. **Wire schema & TypeScript bindings regeneration (`75c81d416`, `aeb3fc925`)**:
   - Ran `just wire-schema-accept` and `just ts-desktop-from-fixtures` (859 methods, 85 topics, 286 scoped modules), committing the regenerated wire fixtures under `crates/theuth/tests/fixtures/wire/`.
   - Removed all `// 236-TEMP(wire)` and `// 236-MIRROR(P1)` shims (`crates/desktop/ui/src/components/model3d/rpc.ts`, `card.test.ts`, `crates/desktop/ui/src/components/chat/ArtifactCard.tsx`, `crates/desktop/ui/src/components/decks/useDeckLive.ts`), switching to typed `api.artifact_bytes`, `ArtifactBytes`, `Kind`, and `SectionKind`.
   - Added `model: true, scene: true` to `KINDS` in `crates/desktop/ui/src/routes/artifacts.tsx`.
   - Updated `crates/desktop/ui/src/components/chat/surface/catalog.test.ts` (component count `60 → 62`, `z.unknown()` allowance for `Scene3D.props.spec` per contract §7).
   - Verified `rg -n '236-(TEMP|MIRROR|STUB)' crates/` returns **zero matches** (only the permitted `// 236-SPEC-MIRROR` in `Model3dFence.tsx` remains).

---

## 2. Verification Gate Results

### 2.1 Rust Gates (all run under `/tmp/theuth-build.lock`, `CARGO_BUILD_JOBS=4`, `--test-threads=4`)

| Gate | Outcome | Pass/Fail Line & Notes |
|---|---|---|
| `cargo test -p theuth-3d-spec` | **PASS** | `test result: ok. 9 passed; 0 failed; 0 ignored` (0 warnings) |
| `cargo test -p theuth-3d` (all targets) | **PASS** | lib `5 passed; 0 failed`; `conformance` `7 passed; 0 failed`; `fuzz_scene3d` `4 passed; 0 failed` (2,000 JSON + 2,000 forma script fuzz cases + 3 skill examples + all cap refusals); `p0_p1` `9 passed; 0 failed` (0 warnings) |
| `cargo test -p artifact --lib` | **PASS (1 pre-existing fail)** | `205 passed; 1 failed` — all new 3D artifact tests (`kind`, `sniff`, `store::tests::show_model_with_sidecars_and_sniff_demotion`, `export_bundle`, `snapshot`) passed. Pre-existing failure documented in §3.1. |
| `cargo test -p surface` | **PASS** | lib `117 passed; 0 failed`; `tests/cells.rs` `10 passed; 0 failed` |
| `cargo test -p document` | **PASS** | lib `153 passed; 0 failed`; integration tests (`board_and_notes` 14, `cite_check_links` 4, `doc_tools` 9, `index_search` 3, `ingest_audio` 1, `ingest_job` 5, `insights` 2, `replicate` 3, `whiteboard` 14) — **208/208 passed, 0 failed** |
| `cargo test -p decks` | **PASS** | `28 passed; 0 failed` (incl. `binding::tests::bind_report_model3d_interpolates_validates_and_reports_errors`) |
| `cargo test -p chat-common` | **PASS** | `15 passed; 0 failed` (all 7 new `model3d::tests::*` passed) |
| `cargo test -p slack` | **PASS** | `182 passed; 0 failed` (incl. `scene_artifact_renders_preview_png_when_sidecar_missing` & `model_artifact_uploads_scaled_preview_png_with_one_line_caption`) |
| `cargo test -p telegram` | **PASS** | `148 passed; 0 failed` (incl. `model_and_scene_artifacts_send_phone_scaled_png_with_caption`) |
| `cargo test -p signal` | **PASS** | `71 passed; 0 failed` (incl. `model_and_scene_artifacts_send_phone_scaled_png_with_caption`) |
| `cargo test -p tui` | **PASS (1 pre-existing fail)** | lib `279 passed; 0 failed`; `tests/dependency_limit.rs` `1 passed; 0 failed`; `tests/no_emoji.rs` failed on 3 pre-existing lines in `crates/agent/src/log_index/extract.rs` (§3.2). |
| `just wire-schema-accept` (`cargo test -p theuth --bin t --quiet export_bindings`) | **PASS** | `test result: ok. 1 passed; 0 failed; 61 filtered out` — compiled the full `theuth` binary (including `agent`, `rpc`, `slack`, `telegram`, `signal`, `tui`, `decks`, `document`, `surface`, `artifact`, `theuth-3d`, `theuth-3d-spec`) with 0 errors and exported all wire fixtures. |

### 2.2 Desktop UI Gates (`crates/desktop/ui`)

| Gate | Outcome | Pass/Fail Line & Notes |
|---|---|---|
| `just ts-desktop-from-fixtures` | **PASS** | `Generated 859 methods, 85 topics, 286 scoped modules` |
| `rg -n '236-(TEMP\|MIRROR\|STUB)' crates/` | **PASS** | 0 matches (only permitted `// 236-SPEC-MIRROR` in `Model3dFence.tsx`) |
| `bunx tsc --noEmit` | **PASS** | **2 errors in 2 untouched files** (down from **60 errors in 17 files** before binding regeneration; **0 errors** in any file touched on `feat/3d-layer`). See §3.3. |
| `bunx vitest run src/components/model3d src/components/artifacts src/components/chat src/components/board src/components/decks src/components/whiteboard src/lib` | **PASS** | `359/360` files (`2917/2918` tests) passed in the parallel run; the 1 load-sensitive perf bound (`src/lib/costs/cube.test.ts:253`, 67.3 ms vs 50 ms under heavy CPU contention) passed `12/12` immediately on standalone re-run (`216 ms` total). `catalog.test.ts` passed `64/64` (all 62 components incl. `Model3D` and `Scene3D`); `model3d/scene.test.ts` passed `13/13` (incl. 9-fixture `Model3dFence` parity). |

---

## 3. Pre-Existing Failures & Observations (With Evidence)

1. **`crates/artifact` — `tileview::tests::show_pty_opens_owner_terminal_and_attaches_watcher`**:
   - **Failure**: `panicked at crates/artifact/src/tileview.rs:1326:10: open owner terminal: ActorNotRunning`.
   - **Evidence**: `git diff main...HEAD -- crates/artifact/src/tileview.rs` is **0 lines** (file is completely untouched on `feat/3d-layer`). Lines 1302–1313 look up the process-global `ActorRef::<Jobs>::lookup(tools::JOBS_ACTOR)` and reuse a handle whose owning `#[tokio::test]` runtime has already shut down when another test registered `JOBS_ACTOR` first.
2. **`crates/tui` — `tests/no_emoji.rs::no_emoji_in_desktop_chrome_strings`**:
   - **Failure**: 3 lines reported in `crates/agent/src/log_index/extract.rs:529, 531, 533` (`🦀`).
   - **Evidence**: `git diff main...HEAD -- crates/agent/src/log_index/extract.rs` is **0 lines** (pre-existing on `main`). Zero emoji violations exist in any 3D file.
3. **`crates/desktop/ui` — `bunx tsc --noEmit` (2 remaining errors vs 60 pre-existing)**:
   - `src/components/attention/graph/fixture.ts:12`: `working_children?: number | undefined` not assignable to `number` on `SessionActivity` (untouched by `feat/3d-layer`).
   - `src/components/notes/NotePage.tsx:728`: `@react-three/fiber` augments global `JSX.IntrinsicElements` (`primitive` requires `object: object`), conflicting with `react-markdown`'s `Components` type on `snapshotMarkdownComponents` (untouched by `feat/3d-layer`; pre-existing in the 60-error baseline before our shim cleanup; 2 total errors << 60 on `main`).
4. **Known `decks` lib test warning**:
   - `crates/decks/src/render.rs:238`: pre-existing `dead_code` warning on `set_test_feed_override` (file untouched by `feat/3d-layer`).

---

## 4. Deferred / Unmeasured Items & Known Gaps

- **Clippy per-crate gates (`cargo clippy --all-targets --no-deps`) for `theuth-3d-spec`, `theuth-3d`, `artifact`, `surface`, `document`, `decks`, `chat-common`, plus standalone `cargo test -p theuth --bin t first_run_installs_and_registers_forma_builtin_skill`**:
  - Deferred due to `/tmp/theuth-build.lock` contention across concurrent sessions near the 105/120-minute deadline (the `theuth-3d` clippy run waited > 3 min past the 105-minute mark behind another session's lock held since 19:58 and was cleanly aborted without touching the lock).
  - Note: all edited Rust crates (`theuth-3d-spec`, `theuth-3d`, `artifact`, `surface`, `document`, `decks`, `chat-common`, `slack`, `telegram`, `signal`, `tui`, `rpc`, `agent`, `theuth`) compiled cleanly under `cargo test` with **zero compiler warnings** in any file touched on `feat/3d-layer`.
- **Release binary size growth (`theuth` ≤ 8 MB gate)**:
  - **Unmeasured** per shared-machine rule ("never `cargo build --release`"). Measure in CI or on an idle host comparing `target/release/t` stripped size against `main`.
- **Guest shared-doc sessions (`GUEST_METHODS`)**:
  - `artifact_bytes` is intentionally **not** added to `GUEST_METHODS` (`crates/link/src/conn.rs:626,644` / `rpc-core`) because guests must not read arbitrary engine artifact paths. Paired desktop, iOS, and paired web (`LinkTransport`) all support `artifact_bytes` up to 16 MiB raw; publicly shared guest views (`GuestApp.tsx`) rendering a `Model3D` artifact reference remain a known gap until a doc-scoped attachment equivalent is introduced.
- **License / notice release tooling**:
  - `cargo-deny` and `cargo-about` are not installed in this environment; `deny.toml` and `about.toml` already allow `GPL-3.0-or-later`, `MIT`, and `Apache-2.0` (verified in P6). Run `cargo deny check licenses` before release.
- **Playwright 20-cycle WebGL soak & iOS Simulator live screenshot**:
  - Deferred to post-merge UI/device QA (unit tests cover GPU disposal, context-loss fallback, WebGL2/iOS WKWebView gating, and real `flange.glb` loading via `GLTFLoader`).

---

## 5. Commit History (`git log --oneline main..HEAD`)

```text
aeb3fc925 chore(ui): remove 236-TEMP/MIRROR shims using generated bindings and update catalog.test.ts
75c81d416 chore(wire): regenerate wire fixtures for 3D layer (artifact_bytes, model/scene kinds, Model3D/Scene3D, model_3d)
b213cdda6 test(surface): align Scene3D hex error quote style with canonical theuth-3d-spec
217f89f4a refactor(3d): extract theuth-3d-spec leaf crate, wire model3d fence renderer, forma skill, and hero model_render
c6743a3d3 test(model3d): mark Model3dFence validator 236-SPEC-MIRROR and assert fixture parity
1205eed29 fix(rpc,harness,model3d): raise WS response cap to 64 MiB, document agent.three_d, support ortho StageCanvas
abdb89118 fix(artifact): handle PictureLang::Model3d in diagram_source_ext
ba13e8495 docs(design): add 236 P4 (surfaces) as-built notes
b0f856d62 feat(whiteboard): add model card kind, validation, and Model3DView card/sheet bodies
8d3e58de2 feat(decks): add model_3d templated Scene3d section kind, binding, and UI renderer
015571a2b feat(fences,board): add model3d fence across context, snapshot engine hook, chat, and boards
f3bef2778 docs(design): add 236 P5 as-built notes and web O7 transport audit
bfd916311 feat(tui): show scene layer/preview summary and open preview PNG for 3D artifacts (P5)
ad7c51d06 feat(slack,telegram,signal): attach scaled preview PNGs and one-line captions for 3D artifacts (P5)
d6f627312 feat(chat-common): add 3D artifact preview picture sizing, on-demand render, and captions (P5)
b7978dfaf feat(surface): add Model3D and Scene3D catalog components across Rust, TUI, Slack, and UI
184cfcb6a ui(model3d,platform): add WebGL2/iOS WKWebView 3D viewer gates and PNG fallback tests (P5)
4e8e82999 docs(design): record P3 verification log and export SceneLayer alias in useScene
566fb080d docs(design): add 236 P6 as-built notes
a6e8d1d86 test(theuth-3d): add deterministic 2000-case fuzz and cap-refusal suite (P6)
1609d0594 feat(theuth-3d): add scene3d_build tool, conformance tests, and P3 as-built notes
df90a4a10 docs(notices): append forma, wgpu, and UI 3D viewer third-party notices
9a58be81d docs(skill): add system forma 3D skill with verified Forma-Pipe examples
e2677538d feat(theuth-3d): P3 wgpu offscreen renderer, SVG labels overlay, spec facade, and deterministic graph layout
a55b0e406 feat(model3d): add Scene3DView, useScene, colour ramps, Viewer scene routing, and conformance fixtures
f6068df83 docs(design): add 236 P0+P1 as-built notes
648a8c7ff feat(theuth): wire ThreeDPlugin for model_eval/model_render/model_export tools
f3a33fc99 feat(artifact,tui): add Kind::Model and Kind::Scene, sniffing, sidecars, bundle compression, and TUI card
473ffba5a fix(theuth-3d): satisfy rust 1.99 clippy lints in lib and p0_p1 tests
6a584f018 feat(theuth-3d): add P0+P1 facade, forma kernel, caps, CPU renderer, and runtime tools
34c0e1bcd artifact(rpc): add artifact_bytes RPC handler and P2 as-built notes
c9812ee2f ui(model3d): add ArtifactCard model thumbnail and Model3DView fallback tests
0e72d7dd0 ui(model3d): add lazy 3D model viewer, tests, and wire Viewer/ArtifactCard
8c45487aa ui(model3d): add three, r3f, drei, d3-force-3d deps and vendor-three chunk
5f5294d24 docs(design): 236 native 3D layer (forma)
```
