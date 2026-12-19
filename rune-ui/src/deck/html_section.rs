//! Sandboxed HTML Deck section renderer (`SectionKind::Html`).
//!
//! Ported from `crates/desktop/ui/src/components/decks/DeckHtmlSection.tsx`.
//!
//! Key guarantees:
//! - Each `HtmlSection` mounts a `crate::web::web_view` whose `WebSpec::key` is strictly keyed
//!   by `(deck_id, section_id)` (`format!("deck-html:{deck_id}:{section_id}")`), so reordering
//!   or patching unrelated sections never tears down or reloads this webview.
//! - Live data frames, runtime status transitions, and theme changes are pushed incrementally
//!   into the running webview via `crate::web::web_post` without reloading the document.
//! - Guest actions (`window.theuthDeck.action(...)` and `window.theuth.interact(...)`) are
//!   nonce-verified, depth/size-validated, rate-limited (5 calls / 2s), blocked when pinned to a
//!   historical snapshot or non-interactive, and routed to `methods::DeckInteract`, with the
//!   result posted back as `kind: "action_result"`.
//! - Guest errors surface in a dismissible inline alert banner (capped at 5 unique errors).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rune::{Align, Cursor, Cx, El, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::deck::html_bridge::{
    DECK_BRIDGE_CHANNEL, DECK_HTML_DEFAULT_HEIGHT, DECK_HTML_MAX_HEIGHT, DECK_HTML_MIN_HEIGHT,
    DeckGuestIntent, DeckHtmlStatusPayload, GuestActionRateLimiter, build_deck_html_document,
    clamp_deck_html_height, parse_deck_guest_intent, theme_vars_for_tok,
};
use crate::deck::html_snapshot;
use crate::icons;
use crate::theme::{text_xs, tok, weight};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_post, web_view};
use crate::wire::methods;
use crate::wire::types::{DeckSection, DecksRuntimeState};

const MAX_GUEST_ERRORS: usize = 5;

static NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct HtmlMountState {
    web_key: String,
    nonce: String,
    content_hash: u64,
    ready: bool,
    measured_height: f32,
    guest_errors: Vec<String>,
    last_data_hash: u64,
    last_status_hash: u64,
    last_theme_dark: bool,
    rate_limiter: GuestActionRateLimiter,
}

thread_local! {
    static HTML_MOUNTS: RefCell<BTreeMap<(String, String), HtmlMountState>> =
        RefCell::new(BTreeMap::new());
}

fn stable_web_key(deck_id: &str, section_id: &str) -> String {
    format!("deck-html:{deck_id}:{section_id}")
}

fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_json(v: Option<&Value>) -> u64 {
    let s = v.and_then(|val| serde_json::to_string(val).ok()).unwrap_or_default();
    hash_str(&s)
}

fn next_nonce(deck_id: &str, section_id: &str) -> String {
    let seq = NONCE_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = now_ms() as u64;
    format!("dn_{seq:x}_{ts:x}_{:x}", hash_str(&format!("{deck_id}:{section_id}")))
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Expose mounted webview metadata to [`crate::deck::html_snapshot`].
pub(crate) fn mounted_webview_info(deck_id: &str, section_id: &str) -> Option<(String, String, bool)> {
    HTML_MOUNTS.with(|m| {
        m.borrow()
            .get(&(deck_id.to_owned(), section_id.to_owned()))
            .map(|st| (st.web_key.clone(), st.nonce.clone(), st.ready))
    })
}

/// Look up a dot-separated `data_key` slice from a deck live/snapshot data object.
fn resolve_section_data(data: Option<&Value>, data_key: Option<&str>) -> Option<Value> {
    let root = data?;
    let Some(path) = data_key.map(str::trim).filter(|p| !p.is_empty()) else {
        return Some(root.clone());
    };
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur.clone())
}

fn runtime_state_str(st: DecksRuntimeState) -> &'static str {
    match st {
        DecksRuntimeState::Stopped => "stopped",
        DecksRuntimeState::Starting => "starting",
        DecksRuntimeState::Streaming => "streaming",
        DecksRuntimeState::Paused => "paused",
        DecksRuntimeState::ScheduledIdle => "scheduled_idle",
        DecksRuntimeState::WaitingApproval => "waiting_approval",
        DecksRuntimeState::Error => "error",
    }
}

/// Frozen seam (`CONTRACT.md`): render a `SectionKind::Html` section inside a sandboxed
/// `WebSurface` keyed strictly by `(deck_id, section_id)`.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let web_key = stable_web_key(deck_id, &section.id);
    let mount_key = (deck_id.to_owned(), section.id.clone());

    // Read UI revision counter so error dismissal / height changes trigger re-render cleanly.
    let ui_rev_key = format!("deck:html:rev:{deck_id}:{}", section.id);
    let _ui_rev = s.ui.highlighted_index(&ui_rev_key);

    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    let pinned = entry.is_some_and(|e| e.selected_snapshot_id.is_some());
    let has_approved_script = detail.and_then(|d| d.active_script.as_ref()).is_some();
    let interactive = !pinned && has_approved_script;

    let raw_data = entry.and_then(|e| {
        e.live_data
            .as_ref()
            .or_else(|| e.detail.as_ref().and_then(|d| d.live_frame.as_ref()).map(|f| &f.data))
            .or_else(|| e.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data))
    });
    let section_data = resolve_section_data(raw_data, section.data_key.as_deref());

    let status_payload = match detail {
        Some(d) => DeckHtmlStatusPayload {
            state: runtime_state_str(d.runtime.state).to_owned(),
            stale: d.runtime.stale,
            run_epoch: d.runtime.run_epoch,
            last_ok_at: d.runtime.last_ok_at.clone(),
            interactive,
            pinned,
        },
        None => DeckHtmlStatusPayload {
            state: "stopped".to_owned(),
            stale: false,
            run_epoch: 0,
            last_ok_at: None,
            interactive: false,
            pinned,
        },
    };
    let theme_payload = theme_vars_for_tok(t, dark);

    let content_hash = hash_str(&section.content);
    let data_hash = hash_json(section_data.as_ref());
    let status_hash = hash_str(&status_payload.to_json().to_string());
    let explicit_height = section
        .height
        .map(|h| clamp_deck_html_height(Some(f64::from(h)), None));

    // Synchronize per-(deck_id, section_id) mount entry and push incremental updates when already
    // mounted and ready, WITHOUT recreating the webview key.
    let (nonce, measured_height, guest_errors, is_ready) = HTML_MOUNTS.with(|mounts| {
        let mut map = mounts.borrow_mut();
        let st = map.entry(mount_key.clone()).or_insert_with(|| HtmlMountState {
            web_key: web_key.clone(),
            nonce: next_nonce(deck_id, &section.id),
            content_hash,
            ready: false,
            measured_height: explicit_height.unwrap_or(DECK_HTML_DEFAULT_HEIGHT),
            guest_errors: Vec::new(),
            last_data_hash: data_hash,
            last_status_hash: status_hash,
            last_theme_dark: dark,
            rate_limiter: GuestActionRateLimiter::new(),
        });

        // Only rotate nonce and clear ready when this section's own HTML source actually changed.
        if st.content_hash != content_hash {
            st.content_hash = content_hash;
            st.nonce = next_nonce(deck_id, &section.id);
            st.ready = false;
            st.guest_errors.clear();
            st.rate_limiter.reset();
            st.last_data_hash = data_hash;
            st.last_status_hash = status_hash;
            st.last_theme_dark = dark;
        } else if st.ready {
            if st.last_theme_dark != dark {
                st.last_theme_dark = dark;
                web_post(
                    &st.web_key,
                    &serde_json::json!({
                        "channel": DECK_BRIDGE_CHANNEL,
                        "nonce": st.nonce,
                        "kind": "theme",
                        "theme": {
                            "dark": theme_payload.dark,
                            "vars": theme_payload.vars,
                        }
                    }),
                );
            }
            if st.last_status_hash != status_hash {
                st.last_status_hash = status_hash;
                web_post(
                    &st.web_key,
                    &serde_json::json!({
                        "channel": DECK_BRIDGE_CHANNEL,
                        "nonce": st.nonce,
                        "kind": "status",
                        "status": status_payload.to_json(),
                    }),
                );
            }
            if st.last_data_hash != data_hash {
                st.last_data_hash = data_hash;
                web_post(
                    &st.web_key,
                    &serde_json::json!({
                        "channel": DECK_BRIDGE_CHANNEL,
                        "nonce": st.nonce,
                        "kind": "data",
                        "data": section_data.clone().unwrap_or(Value::Null),
                    }),
                );
            }
        }

        (
            st.nonce.clone(),
            explicit_height.unwrap_or(st.measured_height),
            st.guest_errors.clone(),
            st.ready,
        )
    });

    // Build CSP-enforced HTML document for initial load / source edits.
    let html_doc = build_deck_html_document(
        &section.content,
        &nonce,
        section_data.as_ref(),
        &status_payload,
        &theme_payload,
    );

    let height_spec = if let Some(h) = explicit_height {
        WebHeight::Fixed(h)
    } else {
        WebHeight::Content {
            min: DECK_HTML_MIN_HEIGHT.max(measured_height.min(DECK_HTML_MAX_HEIGHT)),
            max: DECK_HTML_MAX_HEIGHT,
        }
    };

    let spec = WebSpec {
        key: web_key.clone(),
        source: WebSource::Html {
            html: html_doc,
            base_url: None,
        },
        height: height_spec,
        themed: true,
        sandbox: WebSandbox::McpApp,
        transparent: true,
    };

    let dk_ev = deck_id.to_owned();
    let sk_ev = section.id.clone();
    let wk_ev = web_key.clone();
    let nonce_ev = nonce.clone();
    let rev_key_ev = ui_rev_key.clone();
    let status_ev = status_payload.clone();
    let theme_ev = theme_payload.clone();
    let data_ev = section_data.clone();
    let active_script_rev = detail.and_then(|d| d.active_script.as_ref()).map(|sc| sc.rev);

    let webview_el = web_view::<State>(&spec, cx, move |st, event, tx| {
        handle_web_event(
            st,
            event,
            tx,
            &dk_ev,
            &sk_ev,
            &wk_ev,
            &nonce_ev,
            &rev_key_ev,
            &status_ev,
            &theme_ev,
            data_ev.as_ref(),
            active_script_rev,
        );
    });

    let mut root = col()
        .key(format!("deck/html-section/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0);

    // Inline dismissible guest script error alert banner (up to 5 errors).
    if !guest_errors.is_empty() {
        let dk_dismiss = deck_id.to_owned();
        let sk_dismiss = section.id.clone();
        let rev_dismiss = ui_rev_key.clone();
        let mut err_lines = col().grow(1.0).min_w(0.0).gap(2.0);
        for (idx, msg) in guest_errors.iter().enumerate() {
            err_lines = err_lines.child(
                text(msg.clone())
                    .key(format!("deck/html-err/{deck_id}/{}/{idx}", section.id))
                    .font(text_xs(weight::NORMAL))
                    .color(t.destructive)
                    .wrap(),
            );
        }
        let dismiss_btn = el()
            .key(format!("deck/html-err-dismiss/{deck_id}/{}", section.id))
            .pad_xy(4.0, 4.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .bg_hover(t.destructive.alpha(0.12))
            .press_on_return()
            .a11y_label("Dismiss HTML section errors")
            .on_press(move |st: &mut State, _tx| {
                HTML_MOUNTS.with(|m| {
                    if let Some(entry) = m.borrow_mut().get_mut(&(dk_dismiss.clone(), sk_dismiss.clone())) {
                        entry.guest_errors.clear();
                    }
                });
                let next = st.ui.highlighted_index(&rev_dismiss).wrapping_add(1);
                st.ui.set_highlighted_index(rev_dismiss.clone(), next);
            })
            .child(icons::render(&icons::raw::X, 12.0, t.destructive));

        root = root.child(
            row()
                .key(format!("deck/html-err-banner/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Start)
                .gap(8.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.destructive.alpha(0.08))
                .border(1.0, t.destructive.alpha(0.3))
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 14.0, t.destructive))
                .child(err_lines)
                .child(dismiss_btn),
        );
    }

    // Subtle initializing indicator before guest bridge reports `ready`.
    if !is_ready {
        root = root.child(
            row()
                .key(format!("deck/html-booting/{deck_id}/{}", section.id))
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::LOADER_CIRCLE, 12.0, t.muted_foreground))
                .child(
                    text("Initializing sandboxed HTML view…")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    }

    // Sandboxed webview container (rounded border-subtle clip, strictly keyed by deck_id + section_id).
    root = root.child(
        el()
            .key(format!("deck/html-frame/{deck_id}/{}", section.id))
            .w_full()
            .min_w(0.0)
            .radius(6.0)
            .clip_rounded(6.0)
            .child(webview_el),
    );

    if pinned {
        root = root.child(
            row()
                .key(format!("deck/html-pinned-hint/{deck_id}/{}", section.id))
                .items(Align::Center)
                .gap(4.0)
                .child(icons::render(&icons::raw::LOCK, 11.0, t.muted_foreground))
                .child(
                    text("Pinned snapshot — interactive actions are read-only")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    }

    root
}

#[allow(clippy::too_many_arguments)]
fn handle_web_event(
    s: &mut State,
    event: WebEvent,
    tx: &mut Tx,
    deck_id: &str,
    section_id: &str,
    web_key: &str,
    nonce: &str,
    rev_key: &str,
    status: &DeckHtmlStatusPayload,
    theme: &crate::deck::html_bridge::DeckHtmlThemePayload,
    data: Option<&Value>,
    active_script_rev: Option<u64>,
) {
    let mount_key = (deck_id.to_owned(), section_id.to_owned());
    match event {
        WebEvent::ContentHeight(h) => {
            let clamped = clamp_deck_html_height(Some(f64::from(h)), None);
            let changed = HTML_MOUNTS.with(|m| {
                if let Some(st) = m.borrow_mut().get_mut(&mount_key)
                    && (st.measured_height - clamped).abs() >= 1.0
                {
                    st.measured_height = clamped;
                    return true;
                }
                false
            });
            if changed {
                bump_rev(s, rev_key);
            }
        }
        WebEvent::LinkClicked(href) => {
            if crate::deck::html_bridge::is_valid_guest_open_href(&href) {
                crate::session::citations::open_theuth_href(s, &href, tx);
            }
        }
        WebEvent::Console { level, text } => {
            if matches!(level.as_str(), "error" | "assert") {
                push_guest_error(s, &mount_key, rev_key, text);
            }
        }
        WebEvent::Message(raw) => {
            let Some(intent) = parse_deck_guest_intent(&raw, nonce) else {
                return;
            };
            match intent {
                DeckGuestIntent::Ready => {
                    HTML_MOUNTS.with(|m| {
                        if let Some(st) = m.borrow_mut().get_mut(&mount_key) {
                            st.ready = true;
                        }
                    });
                    // Push current theme, status, and data immediately on ready.
                    web_post(
                        web_key,
                        &serde_json::json!({
                            "channel": DECK_BRIDGE_CHANNEL,
                            "nonce": nonce,
                            "kind": "theme",
                            "theme": {
                                "dark": theme.dark,
                                "vars": theme.vars,
                            },
                        }),
                    );
                    web_post(
                        web_key,
                        &serde_json::json!({
                            "channel": DECK_BRIDGE_CHANNEL,
                            "nonce": nonce,
                            "kind": "status",
                            "status": status.to_json(),
                        }),
                    );
                    web_post(
                        web_key,
                        &serde_json::json!({
                            "channel": DECK_BRIDGE_CHANNEL,
                            "nonce": nonce,
                            "kind": "data",
                            "data": data.cloned().unwrap_or(Value::Null),
                        }),
                    );
                    html_snapshot::flush_deferred_snapshots(deck_id, section_id, web_key, nonce);
                    bump_rev(s, rev_key);
                }
                DeckGuestIntent::Height { height } => {
                    let changed = HTML_MOUNTS.with(|m| {
                        if let Some(st) = m.borrow_mut().get_mut(&mount_key)
                            && (st.measured_height - height).abs() >= 1.0
                        {
                            st.measured_height = height;
                            return true;
                        }
                        false
                    });
                    if changed {
                        bump_rev(s, rev_key);
                    }
                }
                DeckGuestIntent::Error { message } => {
                    push_guest_error(s, &mount_key, rev_key, message);
                }
                DeckGuestIntent::Open { href } => {
                    crate::session::citations::open_theuth_href(s, &href, tx);
                }
                DeckGuestIntent::Snapshot {
                    request_id,
                    png_base64,
                    svg,
                    width,
                    height,
                    error,
                } => {
                    html_snapshot::fulfill_snapshot(
                        s,
                        deck_id,
                        section_id,
                        request_id,
                        png_base64,
                        svg,
                        width,
                        height,
                        error,
                    );
                }
                DeckGuestIntent::Action {
                    request_id,
                    action,
                    args,
                } => {
                    if status.pinned {
                        post_action_error(
                            web_key,
                            nonce,
                            &request_id,
                            "Deck is pinned to a historical snapshot; actions are disabled",
                        );
                        return;
                    }
                    if !status.interactive {
                        post_action_error(
                            web_key,
                            nonce,
                            &request_id,
                            "Deck has no approved active script; actions are unavailable",
                        );
                        return;
                    }
                    let allowed = HTML_MOUNTS.with(|m| {
                        m.borrow_mut()
                            .get_mut(&mount_key)
                            .is_some_and(|st| st.rate_limiter.allow(now_ms()))
                    });
                    if !allowed {
                        post_action_error(
                            web_key,
                            nonce,
                            &request_id,
                            "Action rate limit exceeded (max 5 actions per 2s)",
                        );
                        return;
                    }

                    let wk_reply = web_key.to_owned();
                    let nonce_reply = nonce.to_owned();
                    let req_reply = request_id.clone();
                    let mount_reply = mount_key.clone();
                    let rev_reply = rev_key.to_owned();
                    s.rpc.call::<methods::DeckInteract>(
                        (
                            deck_id.to_owned(),
                            action,
                            args,
                            request_id,
                            active_script_rev,
                            None,
                        ),
                        move |st, res, _tx| match res {
                            Ok(resp) if resp.ok => {
                                web_post(
                                    &wk_reply,
                                    &serde_json::json!({
                                        "channel": DECK_BRIDGE_CHANNEL,
                                        "nonce": nonce_reply,
                                        "kind": "action_result",
                                        "requestId": req_reply,
                                        "ok": true,
                                        "result": resp.result.unwrap_or(Value::Null),
                                    }),
                                );
                            }
                            Ok(resp) => {
                                let err = resp.error.unwrap_or_else(|| "Action failed".to_owned());
                                post_action_error(&wk_reply, &nonce_reply, &req_reply, &err);
                                push_guest_error(st, &mount_reply, &rev_reply, err);
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                post_action_error(&wk_reply, &nonce_reply, &req_reply, &msg);
                                push_guest_error(st, &mount_reply, &rev_reply, msg);
                            }
                        },
                    );
                }
            }
        }
        WebEvent::TitleChanged(_) | WebEvent::UrlChanged(_) | WebEvent::Loading(_) => {}
    }
}

fn post_action_error(web_key: &str, nonce: &str, request_id: &str, error: &str) {
    web_post(
        web_key,
        &serde_json::json!({
            "channel": DECK_BRIDGE_CHANNEL,
            "nonce": nonce,
            "kind": "action_result",
            "requestId": request_id,
            "ok": false,
            "error": error,
        }),
    );
}

fn push_guest_error(s: &mut State, mount_key: &(String, String), rev_key: &str, msg: String) {
    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return;
    }
    let changed = HTML_MOUNTS.with(|m| {
        if let Some(st) = m.borrow_mut().get_mut(mount_key) {
            if st.guest_errors.last().is_some_and(|last| last == trimmed) {
                return false;
            }
            st.guest_errors.push(trimmed.to_owned());
            if st.guest_errors.len() > MAX_GUEST_ERRORS {
                let overflow = st.guest_errors.len() - MAX_GUEST_ERRORS;
                st.guest_errors.drain(0..overflow);
            }
            return true;
        }
        false
    });
    if changed {
        bump_rev(s, rev_key);
    }
}

fn bump_rev(s: &mut State, rev_key: &str) {
    let next = s.ui.highlighted_index(rev_key).wrapping_add(1);
    s.ui.set_highlighted_index(rev_key.to_owned(), next);
}
