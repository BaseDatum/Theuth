//! Port of `crates/desktop/ui/src/components/chat/WebFrame.tsx` and `lib/web-views.ts`:
//! embedded live OS web-view tile (`crate::web::web_view`, `WebSandbox::Browser`) with 52 px
//! toolbar (`SidebarToggle` when first, Back/Forward/Reload-or-Stop with sideways `Side::Left`
//! tooltips, editable `AddressField` with Enter/Escape/invalid-scheme feedback or OAuth lock +
//! Cancel bar, Open in browser, Popout, Close), 36 px `AgentBar` with `theta_glyph` + Stop
//! (`AnswerWebViewCall`), remote loopback warning ("This address is on {engine}" + Open in browser
//! + Load anyway), occluded quiet face, signed-in face, and closed state.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use rune::{Color, Cursor, Cx, El, Key, KeyEvent, Side, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};

use crate::app::{State, TITLEBAR_HEIGHT};
use crate::icons;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::pickers::harness_glyph::theta_glyph;
use crate::new_chat::sidebar_toggle::sidebar_toggle_icon;
use crate::panes::lib_panes;
use crate::panes::lib_popout;
use crate::panes::popout_button;
use crate::panes::web_native_frame;
use crate::panes::{PopoutTarget, WebViewEntry};
use crate::session::diagram_frame::b64_encode;
use crate::theme::{radius, text_base, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, TooltipOptions, button,
    button_with, input_with, tooltip_with,
};
use crate::web::{
    WebEvent, WebHeight, WebNav, WebSandbox, WebSource, WebSpec, web_eval, web_navigate,
    web_snapshot, web_view,
};
use crate::wire::Event;
use crate::wire::methods::{AnswerWebViewCall, WebViewState};
use crate::wire::types::{WebViewCallAnswer, WebViewOp};

/// Minimum interval (ms) between non-terminal `web_view_state` RPC updates (`web-views.ts`).
const STATE_FORWARD_MS: u64 = 500;

/// Per-pane transient UI & editor state for one `WebFrame` (`PanesState::web_frame`).
#[derive(Clone, Default)]
pub struct WebFramePaneUi {
    /// Editable address bar buffer.
    pub address_edit: TextEdit,
    /// True while the user is actively typing in the address bar (suppresses URL overwrite).
    pub editing: bool,
    /// True after submitting an invalid URL scheme (renders destructive ring until edited/blurred).
    pub invalid: bool,
    /// User clicked "Load anyway" on a remote-engine loopback URL.
    pub force_remote: bool,
    /// Optional load error message displayed in a dismissible banner.
    pub load_error: Option<String>,
    /// Active engine agent call id targeting this pane, if any.
    pub active_call_id: Option<String>,
    /// True while an agent Stop request is in flight.
    pub stopping: bool,
    /// Timestamp (ms) of the last `web_view_state` RPC sent for this pane.
    pub last_state_sent_ms: u64,
    /// Last `(url, title, loading)` tuple reported to the engine.
    pub last_state_sig: (String, String, bool),
}

/// Container stored on `PanesState::web_frame` (integrator edit in `panes/mod.rs`).
#[derive(Clone, Default)]
pub struct WebFrameState {
    pub panes: BTreeMap<String, WebFramePaneUi>,
}

impl WebFrameState {
    pub fn pane_mut(&mut self, web_id: &str, initial_url: &str) -> &mut WebFramePaneUi {
        self.panes.entry(web_id.to_owned()).or_insert_with(|| WebFramePaneUi {
            address_edit: TextEdit::new(initial_url),
            ..Default::default()
        })
    }

    pub fn edit_mut(&mut self, web_id: &str, initial_url: &str) -> &mut TextEdit {
        &mut self.pane_mut(web_id, initial_url).address_edit
    }

    pub fn remove(&mut self, web_id: &str) {
        self.panes.remove(web_id);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Check whether `raw` is already an `http://` or `https://` URL (back-compat helper).
pub fn http_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some(trimmed)
    } else {
        None
    }
}

/// Normalize user or tool URL input matching `web-views.ts:httpUrl`:
/// accepts `http://` and `https://`, prepends `http://` to bare hostnames (e.g. `localhost:3000`,
/// `example.com/path`), and rejects non-HTTP schemes (`javascript:`, `file:`, `data:`, `about:`, ...).
pub fn normalize_http_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    // Explicit `scheme://...`
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        let lower = scheme.to_ascii_lowercase();
        if lower != "http" && lower != "https" {
            return None;
        }
        let rest = &trimmed[idx + 3..];
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() {
            return None;
        }
        return Some(format!("{lower}://{rest}"));
    }

    // Reject explicit non-http schemes like `javascript:alert(1)`, `data:text/html,...`, `file:/...`.
    // Distinguish `host:port` (all-digit port before `/`/`?`/`#`) and IPv6 `[::1]:port` from schemes.
    if !trimmed.starts_with('[') {
        if let Some(colon) = trimmed.find(':') {
            let before = &trimmed[..colon];
            let after = &trimmed[colon + 1..];
            let port_part = after.split(['/', '?', '#']).next().unwrap_or("");
            let is_port = !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit());
            if !is_port {
                let looks_like_scheme = !before.is_empty()
                    && before.as_bytes()[0].is_ascii_alphabetic()
                    && before
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
                if looks_like_scheme {
                    return None;
                }
            }
        }
    }

    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return None;
    }
    Some(format!("http://{trimmed}"))
}

/// Extract host (without port/path/credentials) from an HTTP(S) URL for display.
pub fn host_of(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.split('@').next_back().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port
            .find(']')
            .map(|end| &host_port[..=end])
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() { None } else { Some(host) }
}

/// True when `url` targets loopback (`localhost`, `127.x.y.z`, `::1`, `0.0.0.0`, `*.localhost`),
/// matching `web-views.ts:isLoopback`.
pub fn is_loopback(url: &str) -> bool {
    let Some(host) = host_of(url) else {
        return false;
    };
    let h = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if h == "localhost" || h == "127.0.0.1" || h == "::1" || h == "0.0.0.0" {
        return true;
    }
    if h.ends_with(".localhost") {
        return true;
    }
    if let Some(rest) = h.strip_prefix("127.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() == 3 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
            return true;
        }
    }
    false
}

/// Return the remote engine display label when `session_id` lives on a remote engine rather than
/// this local desktop host (`WebFrame.tsx` remote-loopback gate).
fn remote_engine_for_session(s: &State, session_id: &str) -> Option<String> {
    if session_id.is_empty() {
        return None;
    }
    let sess = s.sidebar.store.sessions.iter().find(|r| r.id == session_id)?;
    if sess.here && sess.remote_engine.is_none() {
        return None;
    }
    if let Some(ref re) = sess.remote_engine {
        if !re.trim().is_empty() {
            return Some(re.clone());
        }
    }
    if !sess.owner.trim().is_empty() {
        return Some(sess.owner.clone());
    }
    Some("the remote engine".into())
}

/// Heuristic matching `WebFrame.tsx`: detect OAuth / sign-in flows where the URL bar collapses
/// to a compact lock + title indicator.
pub fn is_signin_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("/oauth")
        || lower.contains("accounts.google.")
        || lower.contains("login.microsoftonline.")
        || lower.contains("github.com/login")
        || lower.contains("/authorize?")
}

/// Report live web-view state (`url`, `title`, `loading`, optional `closed`) back to the engine
/// with 500 ms throttling for non-terminal updates (`web-views.ts:stateForwarder`).
fn report_web_view_state(s: &mut State, web_id: &str, closed: Option<bool>) {
    let Some(entry) = s.panes.web_views.get(web_id).cloned() else {
        return;
    };
    if entry.session.is_empty() {
        return;
    }
    let sig = (entry.url.clone(), entry.title.clone(), entry.loading);
    let now = now_ms();
    let is_closing = closed == Some(true);

    if !is_closing {
        let ui = s.panes.web_frame.pane_mut(web_id, &entry.url);
        if ui.last_state_sig == sig {
            return;
        }
        if now.saturating_sub(ui.last_state_sent_ms) < STATE_FORWARD_MS
            && ui.last_state_sig.0 == sig.0
            && ui.last_state_sig.2 == sig.2
        {
            return;
        }
        ui.last_state_sent_ms = now;
        ui.last_state_sig = sig;
    }

    s.rpc.fire::<WebViewState>((
        entry.session,
        entry.id,
        entry.url,
        entry.title,
        entry.loading,
        closed,
    ));
}

/// Answer an active agent web-view call (e.g. user clicked Stop in `AgentBar` or cancelled navigation).
pub fn cancel_agent_call(s: &mut State, call_id: String, session_id: Option<String>) {
    let answer = WebViewCallAnswer::Failed {
        reason: "Stopped by user".into(),
    };
    s.rpc
        .call::<AnswerWebViewCall>((call_id, answer, session_id), |_s, _res, _tx| {});
}

/// Handle engine web-view lifecycle events (`ArtifactWebViewOpened`, `ArtifactWebViewCallRequested`,
/// `ArtifactWebViewCallResolved`), ported from `web-arrival.ts` and `web-views.ts`.
pub fn on_event(s: &mut State, ev: &Event, _tx: &mut Tx) {
    match ev {
        Event::ArtifactWebViewOpened(opened) => {
            let web_id = opened.id.clone();
            let next_url = normalize_http_url(&opened.url).unwrap_or_else(|| opened.url.clone());
            let prev_url = s
                .panes
                .web_views
                .get(&web_id)
                .map(|w| w.url.clone())
                .unwrap_or_default();
            let url_changed = !prev_url.is_empty() && prev_url != next_url;

            let title = if !opened.title.trim().is_empty() {
                opened.title.clone()
            } else {
                host_of(&next_url)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Web view".into())
            };

            let entry = s
                .panes
                .web_views
                .entry(web_id.clone())
                .or_insert_with(|| WebViewEntry {
                    id: web_id.clone(),
                    session: opened.session.clone(),
                    url: next_url.clone(),
                    title: title.clone(),
                    loading: true,
                    can_go_back: false,
                    can_go_forward: false,
                });
            entry.session = opened.session.clone();
            entry.url = next_url.clone();
            entry.title = title;
            entry.loading = true;

            let ui = s.panes.web_frame.pane_mut(&web_id, &next_url);
            if !ui.editing {
                ui.address_edit.replace_text(&next_url);
                ui.invalid = false;
            }
            if url_changed {
                ui.force_remote = false;
                ui.load_error = None;
            }

            let leaf = web_native_frame::web_slot_key(&web_id);
            let already_open = s.panes.leaves.iter().any(|l| l == &leaf);
            let popped = s
                .panes
                .popouts
                .values()
                .any(|t| matches!(t, PopoutTarget::Web { id, .. } if id == &web_id));

            if (already_open || popped) && url_changed {
                web_navigate(&leaf, WebNav::Go(next_url));
            }
            if !popped {
                let _ = lib_panes::place_web(s, &opened.session, &web_id);
            }
        }
        Event::ArtifactWebViewCallRequested(req) => {
            let web_id = req.view.clone();
            let leaf = web_native_frame::web_slot_key(&web_id);
            let mounted = s.panes.leaves.iter().any(|l| l == &leaf);
            let popped = s
                .panes
                .popouts
                .values()
                .any(|t| matches!(t, PopoutTarget::Web { id, .. } if id == &web_id));
            if !mounted && !popped {
                return;
            }
            let Some(entry) = s.panes.web_views.get(&web_id).cloned() else {
                return;
            };
            if !req.delegated && !entry.session.is_empty() && entry.session != req.session {
                return;
            }

            let ui = s.panes.web_frame.pane_mut(&web_id, &entry.url);
            ui.active_call_id = Some(req.id.clone());
            ui.stopping = false;

            let call_id = req.id.clone();
            let session = Some(req.session.clone());
            s.rpc.fire::<AnswerWebViewCall>((
                call_id.clone(),
                WebViewCallAnswer::Claimed {
                    client: "rune".into(),
                },
                session.clone(),
            ));

            match req.op {
                WebViewOp::Navigate => {
                    let raw = req
                        .args
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(url) = normalize_http_url(raw) {
                        if let Some(w) = s.panes.web_views.get_mut(&web_id) {
                            w.url = url.clone();
                            w.loading = true;
                        }
                        let ui = s.panes.web_frame.pane_mut(&web_id, &url);
                        if !ui.editing {
                            ui.address_edit.replace_text(&url);
                        }
                        ui.load_error = None;
                        web_navigate(&leaf, WebNav::Go(url.clone()));
                        s.rpc.fire::<AnswerWebViewCall>((
                            call_id,
                            WebViewCallAnswer::Done {
                                png: None,
                                result: json!({ "url": url }),
                            },
                            session,
                        ));
                    } else {
                        s.rpc.fire::<AnswerWebViewCall>((
                            call_id,
                            WebViewCallAnswer::Failed {
                                reason: "Only http(s) URLs are allowed".into(),
                            },
                            session,
                        ));
                    }
                }
                WebViewOp::Back => {
                    web_navigate(&leaf, WebNav::Back);
                    s.rpc.fire::<AnswerWebViewCall>((
                        call_id,
                        WebViewCallAnswer::Done {
                            png: None,
                            result: json!({ "ok": true }),
                        },
                        session,
                    ));
                }
                WebViewOp::Forward => {
                    web_navigate(&leaf, WebNav::Forward);
                    s.rpc.fire::<AnswerWebViewCall>((
                        call_id,
                        WebViewCallAnswer::Done {
                            png: None,
                            result: json!({ "ok": true }),
                        },
                        session,
                    ));
                }
                WebViewOp::Reload => {
                    web_navigate(&leaf, WebNav::Reload);
                    s.rpc.fire::<AnswerWebViewCall>((
                        call_id,
                        WebViewCallAnswer::Done {
                            png: None,
                            result: json!({ "ok": true }),
                        },
                        session,
                    ));
                }
                WebViewOp::Stop => {
                    web_navigate(&leaf, WebNav::Stop);
                    s.rpc.fire::<AnswerWebViewCall>((
                        call_id,
                        WebViewCallAnswer::Done {
                            png: None,
                            result: json!({ "ok": true }),
                        },
                        session,
                    ));
                }
                WebViewOp::Script => {
                    let src = req
                        .args
                        .get("source")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if src.is_empty() {
                        s.rpc.fire::<AnswerWebViewCall>((
                            call_id,
                            WebViewCallAnswer::Failed {
                                reason: "Missing script source".into(),
                            },
                            session,
                        ));
                    } else {
                        web_eval(&leaf, src);
                        s.rpc.fire::<AnswerWebViewCall>((
                            call_id,
                            WebViewCallAnswer::Done {
                                png: None,
                                result: json!({ "ok": true }),
                            },
                            session,
                        ));
                    }
                }
                WebViewOp::Snapshot => {
                    let Some(url) = normalize_http_url(&entry.url) else {
                        s.rpc.fire::<AnswerWebViewCall>((
                            call_id,
                            WebViewCallAnswer::Failed {
                                reason: "Web view has no navigable http(s) URL".into(),
                            },
                            session,
                        ));
                        return;
                    };
                    let width = req
                        .args
                        .get("width")
                        .and_then(Value::as_f64)
                        .map(|w| (w as f32).clamp(320.0, 2400.0))
                        .unwrap_or(1024.0);
                    let spec = WebSpec {
                        key: format!("snap:{web_id}:{call_id}"),
                        source: WebSource::Url(url),
                        height: WebHeight::Fixed(768.0),
                        themed: false,
                        sandbox: WebSandbox::Browser,
                        transparent: false,
                    };
                    let rpc = s.rpc.clone();
                    web_snapshot(&spec, width, 1.0, move |res| {
                        let answer = match res {
                            Ok(png_bytes) => WebViewCallAnswer::Done {
                                png: Some(b64_encode(&png_bytes)),
                                result: json!({ "ok": true }),
                            },
                            Err(err) => WebViewCallAnswer::Failed { reason: err },
                        };
                        rpc.fire::<AnswerWebViewCall>((call_id, answer, session));
                    });
                }
            }
        }
        Event::ArtifactWebViewCallResolved(res) => {
            for ui in s.panes.web_frame.panes.values_mut() {
                if ui.active_call_id.as_deref() == Some(res.id.as_str()) {
                    ui.active_call_id = None;
                    ui.stopping = false;
                }
            }
        }
        _ => {}
    }
}

/// Render a `WebFrame` hosted inside a Trellis pane (`WebFrame.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, web_id: &str, is_first_panel: bool) -> El {
    let alone = lib_popout::is_popout_window(cx);
    match s.panes.web_views.get(web_id) {
        Some(entry) => view_entry(s, cx, entry, is_first_panel, alone),
        None => view_closed(cx, web_id),
    }
}

/// Render a popped-out `WebFrame` inside its dedicated secondary window (`alone = true`).
pub fn view_popped(
    s: &State,
    cx: &mut Cx<State>,
    web_id: &str,
    fallback_url: &str,
    fallback_title: &str,
) -> El {
    if let Some(entry) = s.panes.web_views.get(web_id) {
        return view_entry(s, cx, entry, true, true);
    }
    let synthetic = WebViewEntry {
        id: web_id.to_string(),
        session: String::new(),
        url: fallback_url.to_string(),
        title: fallback_title.to_string(),
        loading: false,
        can_go_back: false,
        can_go_forward: false,
    };
    view_entry(s, cx, &synthetic, true, true)
}

/// Render an embedded browser `WebFrame` for a `TileKind::Browser` tile carrying a `url` prop.
pub fn view_tile_url(
    s: &State,
    cx: &mut Cx<State>,
    tile_id: &str,
    session_id: &str,
    url: &str,
    title: &str,
    is_first_panel: bool,
) -> El {
    let alone = lib_popout::is_popout_window(cx);
    if let Some(entry) = s.panes.web_views.get(tile_id) {
        return view_entry(s, cx, entry, is_first_panel, alone);
    }
    let synthetic = WebViewEntry {
        id: tile_id.to_string(),
        session: session_id.to_string(),
        url: url.to_string(),
        title: title.to_string(),
        loading: false,
        can_go_back: false,
        can_go_forward: false,
    };
    view_entry(s, cx, &synthetic, is_first_panel, alone)
}

fn view_closed(cx: &mut Cx<State>, web_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("web/{web_id}/closed"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .padding(24.0)
        .fill(t.background)
        .child(
            text("This web view is closed.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        )
}

fn view_entry(
    s: &State,
    cx: &mut Cx<State>,
    entry: &WebViewEntry,
    is_first_panel: bool,
    alone: bool,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let web_id = entry.id.clone();
    let slot_key = web_native_frame::web_slot_key(&web_id);
    let pane_ui = s.panes.web_frame.panes.get(&web_id);
    let is_oauth = is_signin_url(&entry.url);
    let agent_active_key = format!("web/{web_id}/agent-active");
    let signed_in_key = format!("web/{web_id}/signed-in");
    let show_signed_in = s.ui.is_open(&signed_in_key);
    let active_call_id = pane_ui.and_then(|u| u.active_call_id.clone());
    let show_agent_bar = active_call_id.is_some() || s.ui.is_open(&agent_active_key);
    let stopping = pane_ui.is_some_and(|u| u.stopping);
    let force_remote = pane_ui.is_some_and(|u| u.force_remote);
    let load_error = pane_ui.and_then(|u| u.load_error.clone());

    let remote_engine = remote_engine_for_session(s, &entry.session);
    let remote_loopback =
        !force_remote && is_loopback(&entry.url) && remote_engine.is_some();
    let occluded = !alone && web_native_frame::is_occluded(s);
    let live_url = normalize_http_url(&entry.url);
    let frame_live = live_url.is_some() && !show_signed_in && !remote_loopback && !occluded;

    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let show_sidebar_toggle = is_first_panel
        && !alone
        && header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail);

    let pad_left = if alone {
        #[cfg(target_os = "macos")]
        {
            cx.chrome_insets().leading.max(80.0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            cx.chrome_insets().leading.max(12.0)
        }
    } else if is_first_panel {
        let base = corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            false,
            true,
        );
        cx.chrome_insets().leading.max(base)
    } else {
        8.0
    };

    let side_tip = TooltipOptions::default().side(Side::Left);

    let mut toolbar = row()
        .key(format!("web/{web_id}/toolbar"))
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .shrink_by(0.0)
        .pl(pad_left)
        .pr(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.background);

    if show_sidebar_toggle {
        let toggle = el()
            .key(format!("web/{web_id}/sidebar-toggle"))
            .role("button")
            .label("Open sidebar")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(|st: &mut State, tx: &mut Tx| {
                crate::sidebar::toggle(st, tx);
            })
            .child(sidebar_toggle_icon(true, 18.0, t.fg_secondary).group_color(t.foreground));
        toolbar = toolbar.child(tooltip_with(toggle, "Open sidebar", side_tip.clone()));
    }

    // Back / Forward / Reload-or-Stop controls (enabled whenever frame_live, matching WebFrame.tsx)
    {
        let back_id = web_id.clone();
        let back_slot = slot_key.clone();
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/back"),
            "Back",
            icons::arrow_left(16.0, t.fg_secondary).group_color(t.foreground),
            !frame_live,
            side_tip.clone(),
            move |st: &mut State, _tx: &mut Tx| {
                if let Some(w) = st.panes.web_views.get_mut(&back_id) {
                    w.loading = true;
                }
                web_navigate(&back_slot, WebNav::Back);
            },
        ));
    }

    {
        let fwd_id = web_id.clone();
        let fwd_slot = slot_key.clone();
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/forward"),
            "Forward",
            icons::arrow_right(16.0, t.fg_secondary).group_color(t.foreground),
            !frame_live,
            side_tip.clone(),
            move |st: &mut State, _tx: &mut Tx| {
                if let Some(w) = st.panes.web_views.get_mut(&fwd_id) {
                    w.loading = true;
                }
                web_navigate(&fwd_slot, WebNav::Forward);
            },
        ));
    }

    {
        let reload_id = web_id.clone();
        let reload_slot = slot_key.clone();
        let is_loading = entry.loading;
        let reload_icon = if is_loading {
            icons::x(16.0, t.fg_secondary).group_color(t.foreground)
        } else {
            icons::rotate_cw(15.0, t.fg_secondary).group_color(t.foreground)
        };
        let reload_label = if is_loading { "Stop" } else { "Reload" };
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/reload"),
            reload_label,
            reload_icon,
            !frame_live,
            side_tip.clone(),
            move |st: &mut State, _tx: &mut Tx| {
                if is_loading {
                    if let Some(w) = st.panes.web_views.get_mut(&reload_id) {
                        w.loading = false;
                    }
                    web_navigate(&reload_slot, WebNav::Stop);
                } else {
                    if let Some(w) = st.panes.web_views.get_mut(&reload_id) {
                        w.loading = true;
                    }
                    if let Some(ui) = st.panes.web_frame.panes.get_mut(&reload_id) {
                        ui.load_error = None;
                    }
                    web_navigate(&reload_slot, WebNav::Reload);
                }
            },
        ));
    }

    let display_title = if !entry.title.trim().is_empty() {
        entry.title.clone()
    } else if let Some(host) = host_of(&entry.url) {
        host.to_string()
    } else {
        "Web view".to_string()
    };

    // Center address bar: OAuth lock + title bar OR editable AddressField
    if is_oauth {
        toolbar = toolbar.child(
            row()
                .key(format!("web/{web_id}/oauth-bar"))
                .grow(1.0)
                .min_w(0.0)
                .h(32.0)
                .px(10.0)
                .gap(6.0)
                .items_center()
                .window_drag()
                .child(icons::lock(13.0, t.status_success_fg))
                .child(
                    text(display_title.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    } else {
        toolbar = toolbar.child(address_field(
            s,
            cx,
            &web_id,
            &slot_key,
            &entry.url,
            pane_ui,
        ));
    }

    // Open in external browser
    if let Some(ext_url) = normalize_http_url(&entry.url) {
        toolbar = toolbar.child(nav_icon_button(
            cx,
            format!("web/{web_id}/open-external"),
            "Open in browser",
            icons::external_link(15.0, t.fg_secondary).group_color(t.foreground),
            false,
            side_tip.clone(),
            move |_st: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&ext_url);
            },
        ));
    }

    // OAuth Cancel button OR Popout + Close
    if is_oauth {
        let cancel_id = web_id.clone();
        toolbar = toolbar.child(
            button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("web/{web_id}/oauth-cancel"))
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    close_web_pane(st, &cancel_id, alone, tx);
                }),
        );
    } else {
        if !alone && lib_popout::can_popout() {
            toolbar = toolbar.child(popout_button::view_with_close(
                s,
                cx,
                format!("web/{web_id}/popout"),
                PopoutTarget::Web {
                    id: web_id.clone(),
                    url: entry.url.clone(),
                    title: entry.title.clone(),
                },
                Some(slot_key.clone()),
            ));
        }

        if !alone {
            let close_id = web_id.clone();
            toolbar = toolbar.child(nav_icon_button(
                cx,
                format!("web/{web_id}/close"),
                "Close",
                icons::x(16.0, t.fg_secondary).group_color(t.foreground),
                false,
                side_tip,
                move |st: &mut State, tx: &mut Tx| {
                    close_web_pane(st, &close_id, false, tx);
                },
            ));
        }
    }

    let mut frame = col()
        .key(format!("web/{web_id}/frame"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.background)
        .child(toolbar);

    if show_agent_bar {
        frame = frame.child(agent_bar(
            cx,
            &web_id,
            &slot_key,
            entry.session.clone(),
            active_call_id,
            stopping,
        ));
    }

    if let Some(err_msg) = load_error {
        frame = frame.child(load_error_banner(cx, &web_id, &slot_key, &entry.url, &err_msg));
    }

    let body = if show_signed_in {
        signed_in_face(cx, &web_id, &display_title, alone)
    } else if remote_loopback {
        let engine = remote_engine.unwrap_or_else(|| "the remote engine".into());
        remote_loopback_face(cx, &web_id, &entry.url, &engine)
    } else if occluded {
        quiet_face(cx, entry, &display_title)
    } else if let Some(url) = live_url {
        live_web_body(cx, &web_id, &slot_key, url)
    } else {
        empty_url_face(cx, &web_id)
    };

    frame.child(
        col()
            .key(format!("web/{web_id}/body"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(body),
    )
}

fn close_web_pane(s: &mut State, web_id: &str, alone: bool, tx: &mut Tx) {
    report_web_view_state(s, web_id, Some(true));
    web_native_frame::clear_native_frame(web_id);
    s.panes.web_frame.remove(web_id);
    if alone {
        tx.close_window();
    } else {
        lib_panes::close_web(s, web_id);
    }
}

/// Editable URL address bar (`AddressField` in `WebFrame.tsx`).
fn address_field(
    _s: &State,
    cx: &Cx<State>,
    web_id: &str,
    slot_key: &str,
    current_url: &str,
    pane_ui: Option<&WebFramePaneUi>,
) -> El {
    let t = tok(cx);
    let invalid = pane_ui.is_some_and(|u| u.invalid);
    let is_https = current_url.starts_with("https://");

    let fallback_edit = TextEdit::new(current_url);
    let edit_ref = pane_ui
        .map(|u| &u.address_edit)
        .unwrap_or(&fallback_edit);

    let id_edit = web_id.to_owned();
    let init_edit = current_url.to_owned();
    let id_change = web_id.to_owned();
    let init_change = current_url.to_owned();
    let id_submit = web_id.to_owned();
    let init_submit = current_url.to_owned();
    let slot_submit = slot_key.to_owned();
    let id_key = web_id.to_owned();
    let cur_key = current_url.to_owned();
    let id_blur = web_id.to_owned();

    let field = input_with(
        cx,
        format!("web/{web_id}/address"),
        edit_ref,
        InputProps::default()
            .placeholder("Enter a URL…")
            .invalid(invalid)
            .a11y_label("Address"),
    )
    .grow(1.0)
    .min_w(0.0)
    .h(30.0)
    .px(8.0)
    .py(2.0)
    .font(text_xs_mono(weight::NORMAL))
    .select_all_on_focus(true)
    .on_edit(move |st: &mut State| st.panes.web_frame.edit_mut(&id_edit, &init_edit))
    .on_input_change(move |st: &mut State, _tx: &mut Tx| {
        let ui = st.panes.web_frame.pane_mut(&id_change, &init_change);
        ui.editing = true;
        ui.invalid = false;
    })
    .on_submit(move |st: &mut State, tx: &mut Tx| {
        let raw = st
            .panes
            .web_frame
            .pane_mut(&id_submit, &init_submit)
            .address_edit
            .text
            .clone();
        if let Some(next_url) = normalize_http_url(&raw) {
            let entry = st
                .panes
                .web_views
                .entry(id_submit.clone())
                .or_insert_with(|| WebViewEntry {
                    id: id_submit.clone(),
                    session: String::new(),
                    url: next_url.clone(),
                    title: host_of(&next_url)
                        .map(str::to_owned)
                        .unwrap_or_else(|| "Web view".into()),
                    loading: true,
                    can_go_back: false,
                    can_go_forward: false,
                });
            entry.url = next_url.clone();
            entry.loading = true;
            let ui = st.panes.web_frame.pane_mut(&id_submit, &next_url);
            ui.address_edit.replace_text(&next_url);
            ui.editing = false;
            ui.invalid = false;
            ui.load_error = None;
            web_navigate(&slot_submit, WebNav::Go(next_url));
            report_web_view_state(st, &id_submit, None);
            tx.blur();
        } else {
            let ui = st.panes.web_frame.pane_mut(&id_submit, &init_submit);
            ui.invalid = true;
        }
    })
    .on_input_key(move |st: &mut State, ev: &KeyEvent, tx: &mut Tx| {
        if ev.key == Key::Escape {
            let revert = st
                .panes
                .web_views
                .get(&id_key)
                .map(|w| w.url.clone())
                .unwrap_or_else(|| cur_key.clone());
            let ui = st.panes.web_frame.pane_mut(&id_key, &revert);
            ui.address_edit.replace_text(&revert);
            ui.editing = false;
            ui.invalid = false;
            tx.blur();
            true
        } else {
            false
        }
    })
    .on_focus_change(move |st: &mut State, focused: bool, _tx: &mut Tx| {
        if !focused {
            if let Some(ui) = st.panes.web_frame.panes.get_mut(&id_blur) {
                ui.editing = false;
                ui.invalid = false;
                if let Some(w) = st.panes.web_views.get(&id_blur) {
                    ui.address_edit.replace_text(&w.url);
                }
            }
        }
    });

    row()
        .key(format!("web/{web_id}/url-bar"))
        .grow(1.0)
        .min_w(0.0)
        .h(32.0)
        .gap(6.0)
        .items_center()
        .child(if is_https {
            icons::lock(12.0, t.fg_tertiary)
        } else {
            icons::globe(12.0, t.fg_tertiary)
        })
        .child(field)
}

/// Live embedded OS web view (`crate::web::web_view`, `WebSandbox::Browser`, `WebHeight::Fill`).
fn live_web_body(
    cx: &mut Cx<State>,
    web_id: &str,
    slot_key: &str,
    url: String,
) -> El {
    let initial_url = url.clone();
    let spec = WebSpec {
        key: slot_key.to_owned(),
        source: WebSource::Url(url),
        height: WebHeight::Fill,
        themed: false,
        sandbox: WebSandbox::Browser,
        transparent: false,
    };

    let wid = web_id.to_owned();
    let nav_slot = slot_key.to_owned();

    web_view(&spec, cx, move |st: &mut State, ev: WebEvent, _tx: &mut Tx| {
        match ev {
            WebEvent::TitleChanged(title) => {
                let trimmed = title.trim().to_owned();
                if !trimmed.is_empty() {
                    let entry = st
                        .panes
                        .web_views
                        .entry(wid.clone())
                        .or_insert_with(|| WebViewEntry {
                            id: wid.clone(),
                            session: String::new(),
                            url: initial_url.clone(),
                            title: trimmed.clone(),
                            loading: false,
                            can_go_back: false,
                            can_go_forward: false,
                        });
                    if entry.title != trimmed {
                        entry.title = trimmed;
                    }
                    report_web_view_state(st, &wid, None);
                }
            }
            WebEvent::UrlChanged(next_url) => {
                let trimmed = next_url.trim().to_owned();
                if !trimmed.is_empty() && trimmed != "about:blank" {
                    let entry = st
                        .panes
                        .web_views
                        .entry(wid.clone())
                        .or_insert_with(|| WebViewEntry {
                            id: wid.clone(),
                            session: String::new(),
                            url: trimmed.clone(),
                            title: host_of(&trimmed)
                                .map(str::to_owned)
                                .unwrap_or_else(|| "Web view".into()),
                            loading: false,
                            can_go_back: false,
                            can_go_forward: false,
                        });
                    entry.url = trimmed.clone();
                    let ui = st.panes.web_frame.pane_mut(&wid, &trimmed);
                    if !ui.editing {
                        ui.address_edit.replace_text(&trimmed);
                        ui.invalid = false;
                    }
                    ui.load_error = None;
                    report_web_view_state(st, &wid, None);
                }
            }
            WebEvent::Loading(loading) => {
                let entry = st
                    .panes
                    .web_views
                    .entry(wid.clone())
                    .or_insert_with(|| WebViewEntry {
                        id: wid.clone(),
                        session: String::new(),
                        url: initial_url.clone(),
                        title: host_of(&initial_url)
                            .map(str::to_owned)
                            .unwrap_or_else(|| "Web view".into()),
                        loading,
                        can_go_back: false,
                        can_go_forward: false,
                    });
                entry.loading = loading;
                report_web_view_state(st, &wid, None);
            }
            WebEvent::LinkClicked(href) => {
                if let Some(target) = normalize_http_url(&href) {
                    let entry = st
                        .panes
                        .web_views
                        .entry(wid.clone())
                        .or_insert_with(|| WebViewEntry {
                            id: wid.clone(),
                            session: String::new(),
                            url: target.clone(),
                            title: host_of(&target)
                                .map(str::to_owned)
                                .unwrap_or_else(|| "Web view".into()),
                            loading: true,
                            can_go_back: false,
                            can_go_forward: false,
                        });
                    entry.url = target.clone();
                    entry.loading = true;
                    web_navigate(&nav_slot, WebNav::Go(target));
                }
            }
            WebEvent::Console { .. } | WebEvent::ContentHeight(_) | WebEvent::Message(_) => {}
        }
    })
}

/// Dismissible load error strip above the browser body.
fn load_error_banner(
    cx: &mut Cx<State>,
    web_id: &str,
    slot_key: &str,
    url: &str,
    err: &str,
) -> El {
    let t = tok(cx);
    let wid_retry = web_id.to_owned();
    let slot_retry = slot_key.to_owned();
    let wid_dismiss = web_id.to_owned();

    let mut strip = row()
        .key(format!("web/{web_id}/error-banner"))
        .w_full()
        .shrink_by(0.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.status_danger_border)
        .fill(t.status_danger_bg)
        .child(icons::alert_triangle(14.0, t.status_danger_fg))
        .child(
            text(err)
                .font(text_xs(weight::MEDIUM))
                .color(t.status_danger_fg)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            button(cx, "Reload", ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("web/{web_id}/error-reload"))
                .press_on_return()
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(ui) = st.panes.web_frame.panes.get_mut(&wid_retry) {
                        ui.load_error = None;
                    }
                    web_navigate(&slot_retry, WebNav::Reload);
                }),
        );

    if let Some(ext) = normalize_http_url(url) {
        strip = strip.child(
            button(cx, "Open in browser", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("web/{web_id}/error-ext"))
                .press_on_return()
                .on_press(move |_st: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&ext);
                }),
        );
    }

    strip.child(
        button_with(
            cx,
            ButtonContent::Icon(icons::x(12.0, t.status_danger_fg)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("web/{web_id}/error-dismiss"))
                .a11y_label("Dismiss error"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            if let Some(ui) = st.panes.web_frame.panes.get_mut(&wid_dismiss) {
                ui.load_error = None;
            }
        }),
    )
}

/// 36 px strip rendered directly beneath the toolbar while an agent is driving the web view.
fn agent_bar(
    cx: &mut Cx<State>,
    web_id: &str,
    slot_key: &str,
    session_id: String,
    active_call_id: Option<String>,
    stopping: bool,
) -> El {
    let t = tok(cx);
    let stop_key = format!("web/{web_id}/agent-active");
    let stop_wid = web_id.to_owned();
    let stop_slot = slot_key.to_owned();
    let call_id = active_call_id.unwrap_or_else(|| web_id.to_owned());
    let sess = if session_id.is_empty() {
        None
    } else {
        Some(session_id)
    };

    row()
        .key(format!("web/{web_id}/agent-bar"))
        .w_full()
        .h(36.0)
        .shrink_by(0.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .fill(t.status_info_bg)
        .child(theta_glyph(14.0, t.status_info_fg))
        .child(
            text(if stopping {
                "Stopping…"
            } else {
                "Agent is using this page"
            })
            .font(text_xs(weight::MEDIUM))
            .color(t.status_info_fg)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::square(10.0, t.foreground),
                    text: "Stop".into(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("web/{web_id}/agent-stop"))
                    .disabled(stopping)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.ui.close(&stop_key);
                if let Some(ui) = st.panes.web_frame.panes.get_mut(&stop_wid) {
                    ui.stopping = true;
                }
                web_navigate(&stop_slot, WebNav::Stop);
                cancel_agent_call(st, call_id.clone(), sess.clone());
            }),
        )
}

/// Remote loopback blocked face (`WebFrame.tsx:266-284`):
/// shown when the session runs on a remote engine and the target URL points at `localhost`/`127.0.0.1`.
fn remote_loopback_face(
    cx: &mut Cx<State>,
    web_id: &str,
    url: &str,
    engine: &str,
) -> El {
    let t = tok(cx);
    let force_wid = web_id.to_owned();
    let force_url = url.to_owned();

    let mut actions = row().gap(8.0).items_center().mt(4.0);
    if let Some(ext_url) = normalize_http_url(url) {
        actions = actions.child(
            button(cx, "Open in browser", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("web/{web_id}/remote-open"))
                .press_on_return()
                .on_press(move |_st: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&ext_url);
                }),
        );
    }
    actions = actions.child(
        button(cx, "Load anyway", ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("web/{web_id}/remote-load"))
            .press_on_return()
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let ui = st.panes.web_frame.pane_mut(&force_wid, &force_url);
                ui.force_remote = true;
            }),
    );

    col()
        .key(format!("web/{web_id}/remote-loopback"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .child(
            col()
                .w(420.0)
                .max_w_full()
                .padding(24.0)
                .gap(12.0)
                .radius(t.radius)
                .fill(t.card)
                .border(1.0, t.border)
                .items_center()
                .child(
                    el().size(40.0, 40.0)
                        .radius(radius::FULL)
                        .fill(t.muted)
                        .center()
                        .child(icons::globe(20.0, t.fg_secondary)),
                )
                .child(
                    text(format!("This address is on {engine}."))
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.foreground),
                )
                .child(
                    text("Loopback addresses refer to this computer, not the remote engine hosting this session.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(url)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                )
                .child(actions),
        )
}

/// Signed-in confirmation face (`SignedInFace` in `WebFrame.tsx`).
fn signed_in_face(cx: &mut Cx<State>, web_id: &str, title: &str, alone: bool) -> El {
    let t = tok(cx);
    let close_id = web_id.to_string();
    col()
        .key(format!("web/{web_id}/signed-in"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(icons::check_circle_2(28.0, t.status_success_fg))
        .child(
            text(format!("Signed in to {title}"))
                .font(text_base(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(
            text("You can close this tab and return to your conversation.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .child(
            button(cx, "Done", ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("web/{web_id}/signed-in-done"))
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    close_web_pane(st, &close_id, alone, tx);
                }),
        )
}

/// Empty-URL prompt shown before any valid HTTP(S) address is loaded.
fn empty_url_face(cx: &mut Cx<State>, web_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("web/{web_id}/empty"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .gap(10.0)
        .child(icons::globe(24.0, t.fg_tertiary))
        .child(
            text("Enter a URL in the address bar above to load a page.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
}

/// Quiet / parked face shown while a modal, sheet, popover, or drag occludes the native web view
/// (`Quiet` in `WebFrame.tsx`).
fn quiet_face(cx: &mut Cx<State>, entry: &WebViewEntry, display_title: &str) -> El {
    let t = tok(cx);
    let web_id = entry.id.clone();

    let mut card = col()
        .key(format!("web/{web_id}/quiet-card"))
        .w(360.0)
        .max_w_full()
        .padding(20.0)
        .gap(8.0)
        .radius(t.radius)
        .fill(t.card)
        .border(1.0, t.border)
        .items_center()
        .child(
            el().size(36.0, 36.0)
                .radius(radius::FULL)
                .fill(t.muted)
                .center()
                .child(icons::globe(18.0, t.fg_secondary)),
        )
        .child(
            text(display_title)
                .font(text_sm(weight::SEMIBOLD))
                .color(t.foreground)
                .truncate()
                .max_w_full(),
        );

    if !entry.url.trim().is_empty() {
        card = card.child(
            text(entry.url.clone())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate()
                .max_w_full(),
        );
    }

    col()
        .key(format!("web/{web_id}/quiet"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .padding(24.0)
        .child(card)
}

fn nav_icon_button(
    cx: &mut Cx<State>,
    key: String,
    label: &'static str,
    icon: El,
    disabled: bool,
    tip_opts: TooltipOptions,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let mut btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(!disabled)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .size(32.0, 32.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .child(icon);

    if disabled {
        btn = btn.opacity(0.4);
    } else {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(on_press);
    }

    tooltip_with(btn, label, tip_opts)
}
