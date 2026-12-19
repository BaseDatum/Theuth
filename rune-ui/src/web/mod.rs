//! Native web view host for Rune (`crate::web`, SEAM W).
//!
//! Hosts real OS web views (`wry` 0.58: `WKWebView` on macOS, WebView2 on Windows, WebKitGTK on
//! Linux) inside Rune's layout via [`rune::NativeView`] + [`rune::El::native_view`].
//!
//! Mirrors the Tauri/React iframe and child-webview behaviour (`HtmlPage.tsx`, `WebFrame.tsx`,
//! `McpAppFrame.tsx`, `page-bootstrap.ts`, `page-theme.ts`, `pages.rs`, `webview.rs`):
//! - One live `wry::WebView` per key, attached as a child of Rune's per-slot container view so
//!   it tracks layout, scroll, clipping, corner radius, opacity, modal hiding, and non-modal
//!   overlay occlusion automatically.
//! - Parked/hidden when leaving the view tree and dropped after a grace period, with a bounded
//!   LRU cap on simultaneously live web views.
//! - Live light/dark theme CSS variable injection (`--background`, `--foreground`, ... — all 40
//!   theuth/T3 page variables + base styles).
//! - Content-height measurement (`ResizeObserver` + IPC) so [`WebHeight::Content`] sizes inline.
//! - Console forwarding, sandboxed link/navigation handling, and bidirectional `postMessage`
//!   bridge (`window.parent.postMessage` <-> [`WebEvent::Message`] / [`web_post`]).
//! - Custom `theuth-page` protocol for inline HTML (with optional `base_url`) and local files.
//! - Offscreen [`web_snapshot`] returning PNG bytes without blocking the UI thread.

#![allow(dead_code)]

use std::path::PathBuf;

use rune::{Cx, El, Tx, Waker};

mod host;
mod ipc;
pub mod mcp_bridge;
mod protocol;
mod safari_ua;
mod snapshot;
pub mod theme;

/// Content source loaded by a hosted web view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WebSource {
    /// Inline HTML document with an optional `<base href="...">` URL.
    Html {
        html: String,
        base_url: Option<String>,
    },
    /// Remote HTTP(S) or custom URL.
    Url(String),
    /// Local filesystem HTML/asset file served through the custom protocol.
    File(PathBuf),
}

/// Vertical sizing policy for a hosted web view element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebHeight {
    /// Fixed height in logical points.
    Fixed(f32),
    /// Auto-sized to the document's reported content height, clamped to `[min, max]`.
    Content { min: f32, max: Option<f32> },
    /// Expand to fill the parent flex container (`grow(1.0)` + `h_full()` + `min_h(0.0)`).
    Fill,
}

/// Security and interaction policy for a hosted web view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WebSandbox {
    /// Scripts enabled, no top-level navigation, clicked `http(s)` links emit
    /// [`WebEvent::LinkClicked`]. Matches React `HtmlPage.tsx` (`show` HTML artifacts / cell HTML).
    Artifact,
    /// Normal interactive browsing with history, navigation, title/URL tracking, and Safari-parity
    /// user agent on macOS. Matches React `WebFrame.tsx`.
    Browser,
    /// Scripts enabled, no top-level navigation, links gated/reported, bidirectional JSON-RPC
    /// `postMessage` bridge (`window.parent.postMessage` -> [`WebEvent::Message`],
    /// [`web_post`] -> `window` `MessageEvent`). Matches React `McpAppFrame.tsx`.
    McpApp,
}

/// Declarative specification for one hosted web view instance.
#[derive(Clone, Debug, PartialEq)]
pub struct WebSpec {
    /// Stable unique key identifying this web view slot across frames.
    pub key: String,
    /// HTML, URL, or local file to load.
    pub source: WebSource,
    /// Height sizing mode.
    pub height: WebHeight,
    /// Inject the app theme CSS variables (`--background`, `--foreground`, ...) and keep them
    /// updated on light/dark theme switches.
    pub themed: bool,
    /// Sandbox / navigation / bridge policy.
    pub sandbox: WebSandbox,
    /// Use a transparent web view background so Rune surfaces show through.
    pub transparent: bool,
}

/// Events emitted from a hosted web view back to application state.
#[derive(Clone, Debug, PartialEq)]
pub enum WebEvent {
    /// Document reported a new content height in CSS pixels / logical points.
    ContentHeight(f32),
    /// Page logged to `console.{log,info,warn,error}` or threw an uncaught error / rejection.
    Console { level: String, text: String },
    /// Page posted a JSON message to the host via `window.parent.postMessage(...)`.
    Message(serde_json::Value),
    /// Document title changed.
    TitleChanged(String),
    /// Current navigation URL changed.
    UrlChanged(String),
    /// Top-level page load state changed (`true` = started, `false` = finished).
    Loading(bool),
    /// User clicked an external link inside an `Artifact` / `McpApp` view.
    LinkClicked(String),
}

/// Navigation commands for [`web_navigate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebNav {
    Back,
    Forward,
    Reload,
    Stop,
    Go(String),
}

/// Register the Rune event-loop [`Waker`] so WebKit callbacks wake `poll` without per-frame polling.
///
/// Called once from `app::setup`.
pub fn setup(waker: Waker) {
    host::setup(waker);
}

/// Drain pending web view events, materialize newly-mounted `wry::WebView`s once their
/// [`rune::NativeView`] slot is attached to a window, and park/evict unmounted views.
///
/// Called from `app::poll`. Returns `true` only when visible state or layout changed.
pub fn poll<S: 'static>(state: &mut S, now: f64, tx: &mut Tx) -> bool {
    host::poll(state, now, tx)
}

/// Monotonic revision counter bumped only when `poll` reports visible web view state changes.
pub fn revision() -> u64 {
    host::revision()
}

/// Render a hosted native web view element for `spec`, delivering events to `on_event`.
pub fn web_view<S: 'static>(
    spec: &WebSpec,
    cx: &mut Cx<S>,
    on_event: impl Fn(&mut S, WebEvent, &mut Tx) + 'static,
) -> El {
    host::web_view(spec, cx, on_event)
}

/// Deliver a JSON message from host to page (dispatched as a `MessageEvent` on `window` inside
/// the web view, mirroring `iframe.contentWindow.postMessage(message, '*')`).
pub fn web_post(key: &str, message: &serde_json::Value) {
    host::web_post(key, message);
}

/// Evaluate arbitrary JavaScript in the web view identified by `key`.
pub fn web_eval(key: &str, js: &str) {
    host::web_eval(key, js);
}

/// Navigate or control history/loading in the web view identified by `key`.
pub fn web_navigate(key: &str, action: WebNav) {
    host::web_navigate(key, action);
}

/// Render `spec` in an offscreen/hidden web view at `width` logical px (scaled by `scale`),
/// wait for load + fonts + layout, capture a PNG, and invoke `done` without blocking the UI thread.
pub fn web_snapshot(
    spec: &WebSpec,
    width: f32,
    scale: f32,
    done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) {
    snapshot::web_snapshot(spec, width, scale, done);
}

/// Blocking single-shot offscreen `web_snapshot` runner for CLI verification on the main thread.
pub fn web_snapshot_blocking(
    spec: &WebSpec,
    width: f32,
    scale: f32,
    timeout_secs: f64,
) -> Result<Vec<u8>, String> {
    snapshot::snapshot_blocking_on_main(spec, width, scale, timeout_secs)
}
