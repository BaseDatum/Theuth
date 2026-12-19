# Lane: `gaps-web-host`

Owner of `rune-ui/src/web/` (excluding `rune-ui/src/web/mcp_bridge.rs`) and **SEAM W** (`crate::web`).

---

## Required Integrator Edits (Outside Owned Files)

### 1. `rune-ui/Cargo.toml`

Add `wry` and `png` to `[dependencies]`, and add the macOS AppKit / WebKit / CoreGraphics bindings used by `src/web/host.rs` (`stopLoading`) and `src/web/snapshot.rs` (offscreen `NSWindow` + `WKWebView::takeSnapshotWithConfiguration_completionHandler` + off-thread `CGImage` -> PNG encoding). All crate versions are already present in the local cargo cache.

```toml
[dependencies]
# ... existing dependencies ...
wry = "0.58"
png = "0.18"

[target.'cfg(target_os = "macos")'.dependencies]
block2 = "0.6"
objc2 = "0.6"
objc2-foundation = { version = "0.3", default-features = false, features = ["std", "NSString", "NSError", "NSValue", "NSDictionary", "NSGeometry", "objc2-core-foundation"] }
objc2-app-kit = { version = "0.3", default-features = false, features = ["std", "NSWindow", "NSView", "NSResponder", "NSGraphics", "NSGraphicsContext", "NSImage", "NSImageRep", "objc2-core-graphics", "objc2-core-foundation"] }
objc2-web-kit = { version = "0.3.2", default-features = false, features = ["std", "block2", "objc2-app-kit", "WKWebView", "WKSnapshotConfiguration"] }
objc2-core-graphics = { version = "0.3.2", default-features = false, features = ["std", "objc2", "CGImage", "CGContext", "CGBitmapContext", "CGColorSpace"] }
```

### 2. `rune-ui/src/main.rs`

1. Change line 9 from `#![forbid(unsafe_code)]` to `#![deny(unsafe_code)]` so `src/web/host.rs` (`WKWebView::stopLoading`) and `src/web/snapshot.rs` (`NSWindow` + `WKSnapshotConfiguration` + `CGImage` + `CGBitmapContextCreate` + `dispatch_async_f`) can opt in locally with `#[allow(unsafe_code)]` while keeping the rest of the crate denied.
2. Register `mod web;` in the module list (around line 25, next to `mod ui;`):

```rust
#![deny(unsafe_code)]
// ...
mod ui;
mod web;
mod wire;
```

### 3. `rune-ui/src/app.rs`

1. In `fn setup(_s: &mut State, _waker: Waker)` (line 150), register the waker with `crate::web::setup(waker)` (this also kicks off off-thread Safari UA discovery on macOS):

```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::web::setup(waker);
}
```

2. In `fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (lines 154–195), call `crate::web::poll(s, now, tx)` and OR its return value into the final boolean:

```rust
    let web_changed = crate::web::poll(s, now, tx);
    meta_changed
        || composer_changed
        || sidebar_changed
        || panes_changed
        || session_changed
        || pane_req_changed
        || status_changed
        || web_changed
```

*(Note: `crate::web::poll` is O(1) when idle and returns `false` unless visible state, measured content height, or dispatched `WebEvent`s changed.)*

---

## Seam Status & Additions

All frozen **SEAM W** public types and functions are implemented verbatim in `rune-ui/src/web/mod.rs`:

- `WebSource { Html { html, base_url }, Url(String), File(PathBuf) }`
- `WebHeight { Fixed(f32), Content { min, max }, Fill }`
- `WebSandbox { Artifact, Browser, McpApp }`
- `WebSpec { key, source, height, themed, sandbox, transparent }`
- `WebEvent { ContentHeight(f32), Console { level, text }, Message(Value), TitleChanged(String), UrlChanged(String), Loading(bool), LinkClicked(String) }`
- `WebNav { Back, Forward, Reload, Stop, Go(String) }`
- `web_view<S: 'static>(spec, cx, on_event) -> El`
- `web_post(key, message)`
- `web_eval(key, js)`
- `web_navigate(key, action)`
- `web_snapshot(spec, width, scale, done)`

Additional public hooks (non-breaking additions beyond SEAM W):
- `pub fn setup(waker: Waker)` — registers event-loop waker and prewarms Safari UA off-thread.
- `pub fn poll<S: 'static>(state: &mut S, now: f64, tx: &mut Tx) -> bool` — lifecycle pump.
- `pub mod mcp_bridge;` — declared in `src/web/mod.rs` because the MCP App lane already created `src/web/mcp_bridge.rs` and `src/session/mcp_app_card.rs` imports `crate::web::mcp_bridge::*`.
- `pub mod theme;` — exposes the 40 T3/theuth page CSS variables and HTML bootstrap helpers (`theme_stylesheet`, `mcp_app_style_variables`, `host_context_params`, etc.).

---

## Design Decisions

1. **Lazy `wry::WebView` attachment (`slot.in_window()`):** `wry 0.58`'s macOS `build_as_child(&slot)` calls `ns_view.window().unwrap()`, which panics if called before Rune's first present inserts the `NativeView` into the `NSWindow`. `web_view()` creates the `NativeView`, attaches `.native_view(&slot)` + `.on_mount_any`, and `poll()` calls `build_as_child(&slot)` once `slot.in_window() == true` and marks `slot.set_occupied(true)`. Headless runs (`rune::is_headless()`) skip OS `WebView` creation cleanly while still rendering the themed placeholder container.
2. **Occlusion & overlays:** Handled natively by Rune's `El::native_view(&slot)` (`RuneNativeViewClip` + `CAShapeLayer` cutouts for popovers/menus/tooltips, hiding behind `El::modal`, disabling hit-test under `El::inert`). On macOS, `RuneNativeViewContainer` auto-resizes child subviews; on Windows/Linux, `on_layout_any` pushes updated `Rect` bounds to `wry::WebView::set_bounds`.
3. **Park / drop & LRU cap:** Unmounted views hide after 80 ms (`PARK_AFTER`) and destroy their `wry::WebView` + `theuth-page` token after 15 s (`DROP_GRACE`), using targeted `tx.wake_after` rather than polling. At most 12 OS web views stay live simultaneously (`MAX_LIVE_WEBVIEWS = 12`), evicting parked/unmounted entries first, then oldest LRU sequence.
4. **Link opening ownership:** Both `src/session/artifact_card.rs` and `src/web/mcp_bridge.rs` call `tx.open_url(&url)` upon receiving `WebEvent::LinkClicked(url)`. To prevent double-opening browser tabs, `host.rs` rate-limits `LinkClicked` at 1/s (`LINK_OPEN_INTERVAL`) and forwards `WebEvent::LinkClicked(url)` to the caller's `on_event` handler (only falling back to `tx.open_url(&url)` if no handler is registered).
5. **PostMessage parity in a top-level `WKWebView`:** Because `window.parent === window` is `[LegacyUnforgeable]` in a top-level `WKWebView`, `theme.rs` wraps `window.postMessage` (forwarding `window.parent.postMessage(msg, '*')` to `window.ipc.postMessage` without echoing back to `window`, while letting `setImmediate`/devtools internal string messages pass through) and installs `window.__theuthHostMessage(payload)` which dispatches `new MessageEvent('message', { data, origin, source: window })` so `ev.source === window.parent` holds true for SEP-1865 MCP Apps and deck HTML bridges.
6. **Non-blocking `WebSource::File` and `web_snapshot`:** Local file reads happen on a worker thread in `protocol::handle_async_request` (with `canonicalize` root confinement). Offscreen `web_snapshot` runs `CGBitmapContextCreate` + `CGContext::draw_image` + `straighten_rgba` + `png::Encoder` on a dedicated worker thread, preserving straight alpha when `spec.transparent == true`. Non-macOS `web_snapshot` returns a clean `Err(...)` asynchronously on a thread.
7. **Zero `tracing` dependency:** `rune-ui/Cargo.toml` does not depend on `tracing`; diagnostic warnings use `eprintln!` matching `src/rpc/client.rs` and `src/live_check.rs`.
