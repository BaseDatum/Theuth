# Lane `gaps-web-html` — Integrator Notes

Closes the HTML artifact card (`show{html}`), `WebViewCard` (`show_web`), and browser/web tile (`WebFrame` / `web_native_frame`) side of Gap 1 by wiring all three surfaces to SEAM W (`crate::web`).

## Prerequisites

- Apply `rune-ui/notes/gaps/gaps-web-host.md` first so `pub mod web;` is declared in `rune-ui/src/lib.rs` (or `main.rs`), `crate::web::setup` is called from `app::setup`, and `crate::web::poll` is called from `app::poll`.

## Owned Files Modified

1. `rune-ui/src/session/artifact_card.rs` — Live inline `crate::web::web_view` for `show{html}` cards (both `inline_content` and async `ArtifactBytes` fetch), `HtmlCap` / `cap_from_args` / `frame_height` / `errors_after`, card header + version switcher + Preview/Source toggle + Copy + Export + Open in browser + Open in pane + Overflow menu, console error chip & collapsible monospace error drawer, loading/error/empty states, and reusable `view_html_page` / `view_html_page_uncapped` exports.
2. `rune-ui/src/panes/web_frame.rs` — Live inline `crate::web::web_view` (`WebSandbox::Browser`, `WebHeight::Fill`), `WebFrameState` / `WebFramePaneUi`, editable `AddressField` (Enter validates `normalize_http_url`, Escape cancels & blurs, invalid scheme destructive border, blur reverts), Back/Forward/Reload-or-Stop via `crate::web::web_navigate`, OAuth lock + Cancel bar, `AgentBar` with `Stop`, remote-engine loopback warning ("This address is on {engine}" + Open in browser + Load anyway), occluded quiet face, signed-in face, throttled `WebViewState` RPC reporting, and `web_frame::on_event` handling `ArtifactWebViewOpened`, `ArtifactWebViewCallRequested`, and `ArtifactWebViewCallResolved`.
3. `rune-ui/src/panes/web_native_frame.rs` — Expanded `is_occluded(s)` covering app modals/popovers/sheets/dialogs/drags (excluding tooltips) and exported `web_slot_key(web_id)`.
4. `rune-ui/src/session/view_cards.rs` — Updated `parse_web_receipt` and `web_view_card` to match `WebViewCard.tsx`: Focus/Reopen opens the real `web:<id>` `WebFrame` pane via `lib_panes::place_web` (instead of `TileKind::Browser`), adds Pop-out window button (`lib_popout::open_popout`), Open in browser button, live title/URL reflection when open, and running/error states.

---

## Required Integrator Edits Outside Owned Files

### 1. `rune-ui/src/panes/mod.rs` (REQUIRED — needed to compile `web_frame.rs`)

Add `pub web_frame: web_frame::WebFrameState` to `PanesState` (and `Default`), and dispatch wire events to `web_frame::on_event`:

**a) In `pub struct PanesState` (around line 245, right after `pub web_views: BTreeMap<String, WebViewEntry>,`):**
```rust
    pub web_views: BTreeMap<String, WebViewEntry>,
    pub web_frame: web_frame::WebFrameState,
```

**b) In `impl Default for PanesState` (around line 267, right after `web_views: BTreeMap::new(),`):**
```rust
            web_views: BTreeMap::new(),
            web_frame: web_frame::WebFrameState::default(),
```

**c) In `pub fn on_event` (around line 294):**
```rust
pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    lib_layout_agent::on_event(s, ev, tx);
    web_frame::on_event(s, ev, tx);
}
```

### 2. `rune-ui/src/session/artifact_panel.rs` (REQUIRED for HTML parity in Artifact Panel & Artifact Tile)

Replace the native Markdown fallback inside `artifact_panel::view_html_page` (or its call site at line 1066) so the Artifact side panel and Artifact pane tile also render HTML with real `crate::web::web_view`:

**Option A (minimal — 1 line at line 1066):**
```rust
                "html" => {
                    let html = String::from_utf8_lossy(bytes);
                    crate::session::artifact_card::view_html_page_uncapped(
                        s,
                        cx,
                        panel_key,
                        &art.title,
                        &html,
                        art.path.as_deref(),
                        session_id,
                    )
                }
```

**Option B (also delegate `pub fn view_html_page` at line 1478 so no other caller hits the old Markdown fallback):**
Replace the body of `pub fn view_html_page(...)` at line 1478 with:
```rust
pub fn view_html_page(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    title: &str,
    html: &str,
    session_id: &str,
    max_height: f32,
) -> El {
    crate::session::artifact_card::view_html_page(s, cx, key, title, html, session_id, max_height)
}
```
(Applying both Option A and Option B is recommended: Artifact Panel/Tile gets uncapped live HTML with `art.path` support, and any direct caller of `artifact_panel::view_html_page` gets the live `crate::web::web_view`.)

### 3. `rune-ui/src/panes/tiles/kinds/browser.rs` (RECOMMENDED — eliminates placeholder for `TileKind::Browser` tiles with URL)

In `rune-ui/src/panes/tiles/kinds/browser.rs` (lines 11–29), if a `TileKind::Browser` tile carries an HTTP(S) `url` prop, render it with `web_frame::view_tile_url` instead of `tile_frame::view_placeholder_body`:
```rust
pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    if let Some(url) = tile.props.get("url").and_then(|v| v.as_str()).filter(|v| !v.trim().is_empty()) {
        let web_id = tile
            .props
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(tile.id.as_str());
        return crate::panes::web_frame::view_tile_url(
            s,
            cx,
            web_id,
            &tile.host_session,
            url,
            &tile.title,
            ctx.is_first_panel,
        );
    }
    let target = tile
        .props
        .get("profile")
        .or_else(|| tile.props.get("targetId"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(tile.key.as_str());

    let summary = if target.is_empty() {
        "kind: browser".to_string()
    } else {
        format!("kind: browser · {target}")
    };

    let body = tile_frame::view_placeholder_body(s, cx, "Browser", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
```

---

## Seam Alignment & Design Decisions

- **SEAM W (`crate::web`)**: Zero deviations. Consumes `WebSource::{Html, Url}`, `WebHeight::{Content, Fixed, Fill}`, `WebSandbox::{Artifact, Browser}`, `WebSpec`, `WebEvent::{ContentHeight, Console, Message, TitleChanged, UrlChanged, Loading, LinkClicked}`, `WebNav::{Back, Forward, Reload, Stop, Go}`, `web_view`, `web_post`, `web_eval`, `web_navigate`, and `web_snapshot` with exact signatures matching `rune-ui/src/web/mod.rs`.
- **Back/Forward button enablement**: `WebEvent` does not expose `can_go_back`/`can_go_forward` flags; matching `WebFrame.tsx` (`disabled={!frameLive}`), Back, Forward, and Reload/Stop are enabled whenever the web view is live (`frame_live`), and disabled when occluded, remote-loopback-blocked, signed-in, or empty.
- **Address bar `TextEdit` ownership**: Rune's `El::on_edit` requires `&mut TextEdit` borrowed from `&mut State`. Storing `pub web_frame: web_frame::WebFrameState` on `PanesState` (rather than adding fields to `WebViewEntry`) avoids breaking any existing `WebViewEntry { ... }` struct literals across the codebase. Note `WebFramePaneUi` and `WebFrameState` deliberately omit `#[derive(Debug)]` because `rune::TextEdit` derives `Clone, Default, PartialEq` without `Debug`.
- **Non-blocking HTML "Open in browser"**: Uses `tx.open_path(Path::new(p))` when `art.path` is present; for inline-only HTML with no file path, writes a temp `.html` file and spawns the OS opener on a background thread (`std::thread::spawn`) so no blocking I/O runs on the UI thread.
- **No double link opening**: Verified in `rune-ui/src/web/host.rs` that when `on_event` is supplied, `host.rs` dispatches `WebEvent::LinkClicked` exclusively to our callback without also invoking fallback `tx.open_url`.
- **Remote loopback check**: Detects remote sessions via `SessionSummary::here` / `remote_engine` / `owner` in `s.sidebar.store.sessions`, matching `WebFrame.tsx`'s `"This address is on {engine}."` + `"Open in browser"` + `"Load anyway"` gate.
