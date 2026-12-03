# 236 — Native 3D layer: P5 (Channels, TUI, iOS, Web) As-Built Notes

Status: P5 complete (2026-12-03), branch `feat/3d-layer`.
Contract: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) §12 row P5.
Design: [`236-3d-layer.md`](./236-3d-layer.md) §6.4, §7, §8, §13 P5, O7.

---

## 1. What P5 Built

### 1.1 Shared Channel 3D Picture Helper (`crates/chat-common`)
- Added `crates/chat-common/src/model3d.rs` (exported via `crates/chat-common/src/lib.rs`) using existing workspace crates `artifact`, `theuth-3d`, `image`, and `tokio` in `crates/chat-common/Cargo.toml`.
- `PictureTarget`:
  - `SLACK`: 720 px CSS width × scale 2 (`1440` px max width), ≤ 4 MiB (`artifact::MAX_PNG_BYTES`).
  - `TELEGRAM` / `SIGNAL`: 560 px CSS width × scale 2 (`1120` px max width), ≤ 4 MiB.
- `prepare_artifact_picture(&Artifact, PictureTarget)`:
  - Handles `artifact::Kind::Model` and `artifact::Kind::Scene`.
  - Uses the existing `<stem>.preview.png` sidecar (`Artifact.preview` or sibling `.preview.png`) when present and valid PNG.
  - Renders on demand inside `tokio::task::spawn_blocking` when missing: models via `theuth_3d::render::cpu::render_model_bytes_png`, scenes via `theuth_3d::spec::parse_artifact` + `theuth_3d::render_scene_png` (which carries its built-in wgpu → forma CPU fallback ladder).
  - Enforces target pixel width and the 4 MiB byte ceiling via `fit_png` (zero re-encode fast path when already within limits; proportional resize + best-compression PNG re-encode + iterative downscaling down to 128 px when oversized).
  - Formats a single-line caption `<name> · <N parts | N layers> · <size>` (GLB/glTF node/mesh count, STL single-solid count, `.scene3d` `layers.len()`, `platform::fmt::bytes`, embedded newlines collapsed) and normalizes the upload filename to `<stem>.preview.png` (`image/png`).

### 1.2 Channel Adapters (`crates/slack`, `crates/telegram`, `crates/signal`)
- **Slack**:
  - `crates/slack/src/channel.rs`: `Thread::artifact` intercepts `Kind::Model` and `Kind::Scene`, calls `prepare_artifact_picture(&a, PictureTarget::SLACK)`, and uploads the PNG (`image/png`, `alt`, `title`, and single-line `comment` caption) into the thread.
  - `crates/slack/src/bubble.rs`: `picture_file` handles `PictureLang::Model3d` fences with filename `"scene.png"` and default title `"3D scene"`.
  - Added unit tests for model sidecar scaling (2048×1024 → 1440×720), caption/alt/size cap, and on-demand scene rendering.
- **Telegram**:
  - `crates/telegram/src/channel.rs`: `Channel::artifact` intercepts `Kind::Model` and `Kind::Scene` before raw-blob upload, calls `prepare_artifact_picture(&a, PictureTarget::TELEGRAM)`, clips caption to `CAPTION_MAX`, and sends via `send_file` (which `api::file_kind` routes to `sendPhoto` since width ≤ 1120 and bytes ≤ 4 MiB).
  - Added unit tests covering phone scaling (2048×1024 → 1120×560), `FileKind::Photo` classification, ≤ 4 MiB cap, one-line caption, and on-demand scene rendering.
- **Signal**:
  - `crates/signal/src/channel.rs`: `Event::Artifact` intercepts `Kind::Model` and `Kind::Scene`, calls `prepare_artifact_picture(&a, PictureTarget::SIGNAL)`, and delivers via `send_attachment` with `image/png`, `.preview.png` filename, and single-line caption.
  - Added unit tests covering phone scaling (2048×1024 → 1120×560), ≤ 4 MiB cap, one-line caption, and on-demand scene rendering.

### 1.3 TUI (`crates/tui/src/components/artifacts_apps.rs`)
- Additive updates alongside P1's committed card:
  - `artifact_card_header`: matches `scene3d_build`'s actual receipt segment (`"3 layers (120 points)"` as well as `"3 layers"`) and appends `" · preview: artifact"` for `Kind::Scene` when `preview.is_some()` (matching `Kind::Model`).
  - `artifact_open_path`: `o` / `Enter` on `Kind::Model` and `Kind::Scene` opens the preview PNG sidecar when present (falls back to the artifact path).
  - `artifact_text`: singular/plural layer count and preview path note on the `▦ scene` summary line.
  - Plain-mode `Msg::Shown` includes size and preview path for `Kind::Model` / `Kind::Scene`.
  - `Lifecycle::History` refreshes artifact cards when history contains `model_eval`, `model_render`, `model_export`, or `scene3d_build`.
  - Added unit test `scene_with_preview_shows_summary_line_and_opens_preview`.

### 1.4 Desktop / iOS / Web UI (`platform.ts`, `fallback.tsx`)
- `crates/desktop/ui/src/lib/platform.ts`: added memoized `hasWebGL2Support()` (with immediate `WEBGL_lose_context` release and `resetWebGL2SupportCache()`), `viewer3dGate()` (`Viewer3DCapability`), and `supports3DViewer()`. On iOS WKWebView (`container === 'ios'`), prefers the interactive WebGL2 viewer when WebGL2 works and falls back to the preview PNG with an iOS-specific reason when disabled/unavailable; likewise tailors web vs. desktop reasons.
- `crates/desktop/ui/src/components/model3d/fallback.tsx`: unified `hasWebGL2()` / `resetWebGL2ProbeCache()` onto `lib/platform`, wired `decideFallback()` to `viewer3dGate()` with iOS-aware context-loss messaging (memory pressure / Low Power Mode), and added `data-fallback-reason` + optional `caption` on `ModelFallback`.
- Added unit tests in `crates/desktop/ui/src/lib/platform.test.ts` and `crates/desktop/ui/src/components/model3d/fallback.test.ts`.

---

## 2. Web Client Audit (Design O7: `artifact_bytes` Over Web Transport)

Audited without editing unowned server/transport files:

1. **Paired web client (`container() === 'web'`) ALREADY serves `artifact_bytes` — no new HTTP route is required.**
   - `crates/desktop/ui/src/App.tsx:893` creates `new RpcClient(new LinkTransport(h))`.
   - `crates/desktop/ui/src/components/model3d/rpc.ts:108` invokes `client.call('artifact_bytes', params)` (falling back to `api.get_attachment` on `UnsupportedCapability`).
   - `LinkTransport` (`crates/desktop/ui/src/link/transport.ts`) sends Noise-encrypted JSON-RPC 2.0 records over the relay WebSocket; `crates/link/src/conn.rs:538-622` (`run_api`) dispatches mode-0 requests into `methods.raw_json_request` (`crates/link/src/conn.rs:1128`), which executes against the composed `rpc_module` (`crates/theuth/src/main.rs:2419` includes `artifact::rpc_module` → `crates/artifact/src/rpc_artifacts.rs:553`).
   - Relay static web serving (`crates/relay/src/web.rs:17`) sets `CSP = "default-src 'self'; connect-src 'self' wss: ws:; img-src 'self' data: blob: https: http:; style-src 'self' 'unsafe-inline'"`, which permits the lazy Vite `vendor-three` chunk (`'self'`), relay WebSocket (`wss:`/`ws:`), and `blob:` preview PNG URLs.
2. **Unowned gap #1 — Local WebSocket response body cap (`crates/rpc/src/lib.rs:88-91`)**:
   - `ServerConfig::builder()` sets `.max_connections(4096)` and `.enable_ws_ping(...)` but leaves `max_response_body_size` at jsonrpsee's 10 MiB default.
   - `artifact_bytes` (`crates/artifact/src/rpc_artifacts.rs:576`) reads up to `artifact::MAX_BYTES` (32 MiB; `MAX_MODEL_BYTES` = 16 MiB → ~21.3 MiB base64 JSON).
   - `LinkTransport` bypasses jsonrpsee's WS frame cap via `raw_json_request` + 65 KiB record chunking (`crates/link/src/conn.rs:41`, `crates/desktop/ui/src/link/frames.ts:48-70`), and the Rust WS client already sets `.max_response_size(64 << 20)` (`crates/rpc/src/client.rs:198`), so **paired web works up to 16 MiB**, while **local desktop/iOS WebSockets (`LocalTransport`) will reject models larger than ~7.5 MiB raw** until `.max_response_body_size(64 << 20)` is added in `crates/rpc/src/lib.rs:88-91`.
3. **Unowned gap #2 — Guest shared-doc sessions (`crates/link/src/conn.rs:626,644`, `crates/rpc-core/src/lib.rs`)**:
   - `artifact_bytes` (like `get_attachment`) is not in `GUEST_METHODS`. Paired web sessions are unaffected, but if a publicly shared note/whiteboard/board (`GuestApp.tsx`, mode 2) ever renders a `Model3D` artifact reference, guest browsers will receive `-32601 Method not found` unless a doc-scoped equivalent (analogous to `doc_get_attachment`) is added or the model is served via `doc_get_attachment`.

---

## 3. Upstream Integration Blockers (Outside P5 Owned Files)

1. **`crates/artifact/src/export_bundle.rs:742-748` (`E0004: non-exhaustive patterns: PictureLang::Model3d not covered`)**:
   - Concurrent lane P4 added `PictureLang::Model3d` in `crates/surface/src/pictures.rs:40` and recorded this 1-line Integrator fix in `docs/design/236-as-built-P4.md` §2.2 (because `export_bundle.rs` is owned by P1).
   - Because `chat-common`, `slack`, `telegram`, `signal`, and `tui` all depend on `artifact`, running `cargo test -p chat-common` failed compiling `artifact` at `crates/artifact/src/export_bundle.rs:743`. Per contract §0 rule 1, P5 did not edit `export_bundle.rs`.
   - **Integrator action**: add `PictureLang::Model3d => "scene3d",` at `crates/artifact/src/export_bundle.rs:747`, then run the five P5 crate gates:
     - `cargo test -p chat-common -- --test-threads=4`
     - `cargo test -p slack -- --test-threads=4`
     - `cargo test -p telegram -- --test-threads=4`
     - `cargo test -p signal -- --test-threads=4`
     - `cargo test -p tui -- --test-threads=4`
2. **Engine fence renderer registration**: as documented in `docs/design/236-as-built-P4.md` §2.1, `ThreeDPlugin` should call `artifact::snapshot::register_model3d_renderer(...)` at startup so `model3d` fences render in Slack/Telegram/Signal without a connected UI client.
3. **iOS simulator live screenshot**: deferred to manual/CI verification (not available in this headless builder session); WebGL2 availability, iOS WKWebView viewer preference, and PNG fallback reasons are covered by Vitest unit tests.
