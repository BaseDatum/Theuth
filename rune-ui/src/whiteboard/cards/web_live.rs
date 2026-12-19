//! Live `WKWebView` mount, single-owner slot arbitrage, offscreen preview capture,
//! and LOD/focus auto-demotion lifecycle for Whiteboard `WebCard`s.
//!
//! Ported from `crates/desktop/ui/src/components/whiteboard/canvas/cards/web-live.ts`
//! and `crates/desktop/ui/src/components/whiteboard/add.ts` (`webUrl`, `asUrl`).
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rune::{ImageLimits, Pixels};

use crate::app::State;
use crate::rpc::ConnState;
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_snapshot};
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, CardState};
use crate::wire::methods;

/// How long a web card rectangle must hold still before a native overlay attaches/shows (ms).
pub const SETTLE_MS: f64 = 120.0;
/// Minimum logical side length for showing a live web view.
pub const MIN_SIDE: f32 = 40.0;
/// Default offscreen capture width for web card snapshots (`PREVIEW_W` in `web-live.ts`).
pub const PREVIEW_WIDTH: f32 = 1024.0;

/// Logical bounding rectangle used by the `Follow` settle state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Settle-before-attach state machine (exact port of `Follow` / `step` in `web-live.ts`).
#[derive(Clone, Debug, Default)]
pub struct FollowState {
    pub last: Option<WebRect>,
    pub since_ms: f64,
    pub shown: bool,
    pub attached: bool,
}

/// Transition emitted by [`step_follow`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowAction {
    Attach,
    Show,
    Hide,
}

/// One frame of following `rect` within `clip`: hide on any movement or when outside `clip`;
/// attach/show once held still for [`SETTLE_MS`] wholly inside `clip`.
pub fn step_follow(
    s: &mut FollowState,
    rect: WebRect,
    clip: Option<WebRect>,
    now_ms: f64,
) -> Option<FollowAction> {
    let moved = match s.last {
        None => true,
        Some(l) => {
            (rect.x - l.x).abs() > f32::EPSILON
                || (rect.y - l.y).abs() > f32::EPSILON
                || (rect.width - l.width).abs() > f32::EPSILON
                || (rect.height - l.height).abs() > f32::EPSILON
        }
    };
    if moved {
        s.last = Some(rect);
        s.since_ms = now_ms;
    }
    let fits = match clip {
        None => false,
        Some(c) => {
            rect.width >= MIN_SIDE
                && rect.height >= MIN_SIDE
                && rect.x >= c.x - 0.5
                && rect.y >= c.y - 0.5
                && rect.x + rect.width <= c.x + c.width + 0.5
                && rect.y + rect.height <= c.y + c.height + 0.5
        }
    };
    if s.shown && (moved || !fits) {
        s.shown = false;
        return Some(FollowAction::Hide);
    }
    if !s.shown && fits && !moved && (now_ms - s.since_ms) >= SETTLE_MS {
        s.shown = true;
        if s.attached {
            return Some(FollowAction::Show);
        }
        s.attached = true;
        return Some(FollowAction::Attach);
    }
    None
}

/// Stable 16-hex FNV-1a 64-bit web view id for `key` (exact match of `webId` in `web-live.ts`).
pub fn web_id(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("wb:{key}").as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Stable `crate::web::WebSpec::key` for a whiteboard web card in slot `"canvas"` or `"sheet"`.
pub fn web_slot_key(slot: &str, doc_id: &str, card_id: &str) -> String {
    format!("wb-live-{}", web_id(&format!("{slot}:{doc_id}:{card_id}")))
}

/// Security-validated http(s) URL for stored `web` cards (exact port of `webUrl` in `add.ts`,
/// design 218 review B1): rejects `asset:`, `tauri:`, `theuth-page:`, `file:`, `javascript:`,
/// `data:`, credentials in authority, and bare non-dotted hosts like `localhost`.
pub fn valid_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() > 2048 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &trimmed[8..]
    } else if lower.starts_with("http://") {
        &trimmed[7..]
    } else {
        return None;
    };
    if rest.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if authority.starts_with('[') {
        // IPv6 literal — reject unless valid dotted/bracketed host; matches JS `hostname.includes('.')`
        return None;
    } else {
        authority.split(':').next()?
    };
    if !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    Some(trimmed.to_owned())
}

/// True when `url` points to a loopback dev server (`127.0.0.0/8`, `[::1]`, `*.localhost`).
pub fn is_loopback(url: &str) -> bool {
    let host = host_of(url);
    let bare = host.split(':').next().unwrap_or(&host);
    bare == "[::1]"
        || bare.ends_with(".localhost")
        || (bare.starts_with("127.") && bare.split('.').count() == 4)
}

/// Extract `host[:port]` from an HTTP(S) URL, falling back to `url` on malformed input
/// (exact port of `hostOf` in `bodies.tsx`).
pub fn host_of(url: &str) -> String {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
        .or_else(|| trimmed.strip_prefix("HTTP://"))
        .unwrap_or(trimmed);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(trimmed);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() {
        trimmed.to_owned()
    } else {
        host_port.to_owned()
    }
}

/// Extract origin (`scheme://host[:port]`) for favicon lookup.
pub fn origin_of(url: &str) -> Option<String> {
    let valid = valid_web_url(url)?;
    let scheme_end = valid.find("://")?;
    let scheme = &valid[..scheme_end];
    let rest = &valid[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next()?;
    Some(format!("{scheme}://{authority}"))
}

/// Snapshot & live-status entry for one `(doc_id, card_id)` web card.
#[derive(Clone, Debug, Default)]
pub struct WebCardRuntime {
    pub pixels: Option<Pixels>,
    pub raw_len: usize,
    pub captured_url: Option<String>,
    pub capturing: bool,
    pub blob_fetched: bool,
    pub loading: bool,
    pub page_title: Option<String>,
    pub current_url: Option<String>,
    pub load_error: Option<String>,
    pub shot_after_load: bool,
}

#[derive(Default)]
struct WebLiveStore {
    /// Ownership stack of active live web slots (`"{doc_id}:{card_id}"`); the tail owns the live slot.
    owners: Vec<String>,
    /// Cached snapshot pixels and live status per `"{doc_id}/{card_id}"`.
    cards: BTreeMap<String, WebCardRuntime>,
    /// Deduplication set of `"{doc_id}/{card_id}/{url}"` snapshot captures already requested.
    asked: BTreeSet<String>,
    /// Per-slot follow state.
    follow: BTreeMap<String, FollowState>,
}

thread_local! {
    static WEB_LIVE: RefCell<WebLiveStore> = RefCell::new(WebLiveStore::default());
}

fn owner_key(doc_id: &str, card_id: &str) -> String {
    format!("{doc_id}:{card_id}")
}

fn card_key(doc_id: &str, card_id: &str) -> String {
    format!("{doc_id}/{card_id}")
}

/// Frozen seam: toggle live `crate::web` webview mode for `(doc_id, card_id)`.
///
/// Guarantees strictly one live `WebCard` across all open boards so multiple OS webviews never
/// thrash: promoting one card demotes any previously live web card back to its static snapshot.
pub fn set_live(s: &mut State, doc_id: &str, card_id: &str, live: bool) {
    let target_owner = owner_key(doc_id, card_id);

    if live {
        // Demote every other live WebCard across all open whiteboards.
        for (board_id, open) in s.whiteboard.open.iter_mut() {
            for (cid, card) in open.board.cards.iter_mut() {
                let is_target = board_id == doc_id && cid == card_id;
                if let CardKind::Web { live: ref mut flag, .. } = card.kind {
                    if is_target {
                        *flag = true;
                    } else if *flag {
                        *flag = false;
                        if card.state == CardState::Editing {
                            card.state = CardState::Idle;
                        }
                    }
                }
            }
            if board_id == doc_id {
                open.selected_cards.clear();
                open.selected_cards.insert(card_id.to_owned());
            }
        }
        WEB_LIVE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.owners.retain(|k| k != &target_owner);
            st.owners.push(target_owner);
            let ck = card_key(doc_id, card_id);
            let rt = st.cards.entry(ck).or_default();
            rt.load_error = None;
            rt.shot_after_load = false;
        });
    } else {
        if let Some(open) = s.whiteboard.open.get_mut(doc_id)
            && let Some(card) = open.board.cards.get_mut(card_id)
        {
            if let CardKind::Web { live: ref mut flag, .. } = card.kind {
                *flag = false;
            }
            if card.state == CardState::Editing {
                card.state = CardState::Idle;
            }
        }
        WEB_LIVE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.owners.retain(|k| k != &target_owner);
        });
    }
}

/// Claim live webview ownership in the stack (`claim` in `web-live.ts`).
pub fn claim_owner(doc_id: &str, card_id: &str) {
    let k = owner_key(doc_id, card_id);
    WEB_LIVE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.owners.last().map(String::as_str) != Some(k.as_str()) {
            st.owners.retain(|x| x != &k);
            st.owners.push(k);
        }
    });
}

/// Release live webview ownership (`drop` in `web-live.ts`).
pub fn release_owner(doc_id: &str, card_id: &str) {
    let k = owner_key(doc_id, card_id);
    WEB_LIVE.with(|cell| {
        cell.borrow_mut().owners.retain(|x| x != &k);
    });
}

/// True if `(doc_id, card_id)` currently owns the single live webview slot.
pub fn owns_live_slot(doc_id: &str, card_id: &str) -> bool {
    let k = owner_key(doc_id, card_id);
    WEB_LIVE.with(|cell| cell.borrow().owners.last().map(String::as_str) == Some(k.as_str()))
}

/// Auto-demote a `WebCard` from live ownership when zoomed out below `LodLevel::Full`.
pub fn auto_demote_if_needed(doc_id: &str, card_id: &str) {
    release_owner(doc_id, card_id);
}

/// Decide whether a `WebCard` may mount a live `crate::web` surface on this frame.
///
/// Enforces:
/// 1. Must be at `LodLevel::Full` (automatically demotes to static snapshot at `Compact`/`Schematic`).
/// 2. Card must request live mode (`live == true` or `CardState::Editing`).
/// 3. If another card on the same board is exclusively selected while this card is not editing,
///    auto-demote to snapshot so unfocused cards do not hold active OS webviews.
/// 4. Strictly one live card owns the active webview slot at a time.
pub fn should_mount_live(s: &State, doc_id: &str, card: &Card, lod: LodLevel) -> bool {
    if lod != LodLevel::Full {
        auto_demote_if_needed(doc_id, &card.id);
        return false;
    }
    let wants_live = match &card.kind {
        CardKind::Web { live, .. } => *live || card.state == CardState::Editing,
        _ => false,
    };
    if !wants_live {
        release_owner(doc_id, &card.id);
        return false;
    }
    if let Some(open) = s.whiteboard.open.get(doc_id)
        && !open.selected_cards.is_empty()
        && !open.selected_cards.contains(&card.id)
        && card.state != CardState::Editing
    {
        release_owner(doc_id, &card.id);
        return false;
    }
    // If no owner is recorded yet (e.g. restored from Yjs or a scene fixture with `live: true`),
    // let this card claim the single slot.
    let k = owner_key(doc_id, &card.id);
    WEB_LIVE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.owners.is_empty() {
            st.owners.push(k.clone());
            true
        } else {
            st.owners.last().map(String::as_str) == Some(k.as_str())
        }
    })
}

/// Read the cached runtime state (snapshot pixels, loading, title, URL, error) for a web card.
pub fn runtime_snapshot(doc_id: &str, card_id: &str) -> WebCardRuntime {
    let ck = card_key(doc_id, card_id);
    WEB_LIVE.with(|cell| cell.borrow().cards.get(&ck).cloned().unwrap_or_default())
}

/// Update live status fields from a [`crate::web::WebEvent`] callback.
pub fn update_runtime(doc_id: &str, card_id: &str, f: impl FnOnce(&mut WebCardRuntime)) {
    let ck = card_key(doc_id, card_id);
    WEB_LIVE.with(|cell| {
        let mut st = cell.borrow_mut();
        let entry = st.cards.entry(ck).or_default();
        f(entry);
    });
}

/// Decode raw PNG/JPEG/WebP bytes into [`Pixels`] capped at `1600×1600`.
pub fn decode_raster_pixels(bytes: &[u8]) -> Option<Pixels> {
    if bytes.is_empty() {
        return None;
    }
    rune::raster_rgba_contain(bytes, 1600, 1600, ImageLimits::new())
        .ok()
        .map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba))
}

/// Snapshot blob key convention shared with React (`snap/<card>/1`).
pub fn snap_blob_key(card_id: &str) -> String {
    format!("snap/{card_id}/1")
}

/// Hydrate a web card's static preview snapshot from `OpenBoardState::blob_cache`, `WbBlobGet`,
/// or an offscreen `crate::web::web_snapshot` capture (skipped in headless mode unless cached).
pub fn ensure_snapshot(
    s: &State,
    doc_id: &str,
    card_id: &str,
    url: &str,
    aspect: f32,
    dark: bool,
) {
    let ck = card_key(doc_id, card_id);
    let bkey = snap_blob_key(card_id);
    let alt_key = format!("snap/{card_id}");

    // 1. Check `OpenBoardState::blob_cache` first (instant in both live and headless fixtures).
    if let Some(open) = s.whiteboard.open.get(doc_id)
        && let Some(bytes) = open.blob_cache.get(&bkey).or_else(|| open.blob_cache.get(&alt_key))
    {
        let already = WEB_LIVE.with(|cell| {
            cell.borrow()
                .cards
                .get(&ck)
                .is_some_and(|r| r.pixels.is_some() && r.raw_len == bytes.len())
        });
        if !already {
            let px = decode_raster_pixels(bytes);
            let len = bytes.len();
            update_runtime(doc_id, card_id, |rt| {
                rt.pixels = px;
                rt.raw_len = len;
                rt.captured_url = Some(url.to_owned());
                rt.capturing = false;
            });
        }
        return;
    }

    if rune::is_headless() {
        return;
    }

    // 2. Try fetching a persisted snapshot via `WbBlobGet` once when connected.
    let should_fetch_blob = s.conn == ConnState::Open
        && WEB_LIVE.with(|cell| {
            let mut st = cell.borrow_mut();
            let rt = st.cards.entry(ck.clone()).or_default();
            if rt.blob_fetched || rt.pixels.is_some() {
                false
            } else {
                rt.blob_fetched = true;
                true
            }
        });

    if should_fetch_blob {
        let doc_owned = doc_id.to_owned();
        let card_owned = card_id.to_owned();
        let url_owned = url.to_owned();
        let bkey_call = bkey.clone();
        s.rpc.call::<methods::WbBlobGet>(
            (doc_owned.clone(), bkey_call.clone()),
            move |st, res, tx| {
                if let Ok(Some(blob)) = res
                    && let Ok(raw) = B64.decode(blob.data.as_bytes())
                {
                    let len = raw.len();
                    let px = decode_raster_pixels(&raw);
                    if let Some(open) = st.whiteboard.open.get_mut(&doc_owned) {
                        open.blob_cache.insert(bkey_call.clone(), raw);
                    }
                    update_runtime(&doc_owned, &card_owned, |rt| {
                        rt.pixels = px;
                        rt.raw_len = len;
                        rt.captured_url = Some(url_owned.clone());
                        rt.capturing = false;
                    });
                    tx.instant();
                    return;
                }
                // No stored snapshot on engine yet — trigger offscreen capture if URL is valid.
                if let Some(valid) = valid_web_url(&url_owned) {
                    request_offscreen_snapshot(st, &doc_owned, &card_owned, &valid, aspect, dark, false);
                }
            },
        );
        return;
    }

    // 3. If offline / already checked blob and still no snapshot, capture once offscreen.
    if let Some(valid) = valid_web_url(url) {
        request_offscreen_snapshot(s, doc_id, card_id, &valid, aspect, dark, false);
    }
}

/// Force a fresh offscreen preview capture (`"Refresh preview"` toolbar/header action).
pub fn trigger_refresh_snapshot(
    s: &State,
    doc_id: &str,
    card_id: &str,
    url: &str,
    aspect: f32,
    dark: bool,
) {
    if rune::is_headless() {
        return;
    }
    if let Some(valid) = valid_web_url(url) {
        request_offscreen_snapshot(s, doc_id, card_id, &valid, aspect, dark, true);
    }
}

/// Capture an offscreen PNG snapshot of `valid_url` via `crate::web::web_snapshot`, decode it into
/// `Pixels`, cache in `OpenBoardState::blob_cache`, and persist via `WbBlobPut` when connected.
fn request_offscreen_snapshot(
    s: &State,
    doc_id: &str,
    card_id: &str,
    valid_url: &str,
    aspect: f32,
    _dark: bool,
    force: bool,
) {
    let ask_key = format!("{doc_id}/{card_id}/{valid_url}");
    let should_run = WEB_LIVE.with(|cell| {
        let mut st = cell.borrow_mut();
        if !force && st.asked.contains(&ask_key) {
            return false;
        }
        st.asked.insert(ask_key.clone());
        let rt = st.cards.entry(card_key(doc_id, card_id)).or_default();
        rt.capturing = true;
        rt.load_error = None;
        true
    });
    if !should_run {
        return;
    }

    let safe_aspect = if aspect.is_finite() && aspect > 0.1 { aspect } else { 4.0 / 3.0 };
    let height = (PREVIEW_WIDTH / safe_aspect).clamp(480.0, 1600.0);
    let spec = WebSpec {
        key: format!("wb-snap-{}", web_id(&format!("snap:{doc_id}:{card_id}"))),
        source: WebSource::Url(valid_url.to_owned()),
        height: WebHeight::Fixed(height),
        themed: false,
        sandbox: WebSandbox::Browser,
        transparent: false,
    };

    let doc_owned = doc_id.to_owned();
    let card_owned = card_id.to_owned();
    let url_owned = valid_url.to_owned();
    let rpc = s.rpc.clone();
    let online = s.conn == ConnState::Open;

    web_snapshot(&spec, PREVIEW_WIDTH, 1.0, move |res| {
        match res {
            Ok(png_bytes) => {
                let bkey = snap_blob_key(&card_owned);
                if online {
                    let b64 = B64.encode(&png_bytes);
                    rpc.fire::<methods::WbBlobPut>((
                        doc_owned.clone(),
                        bkey.clone(),
                        "image/png".to_owned(),
                        b64,
                    ));
                }
                let rgba_decoded =
                    rune::raster_rgba_contain(&png_bytes, 1600, 1600, ImageLimits::new()).ok();
                let len = png_bytes.len();
                if let Some(handle) = crate::bg::handle() {
                    let raw = png_bytes;
                    handle.update(move |st, tx| {
                        let decoded =
                            rgba_decoded.map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba));
                        if let Some(open) = st.whiteboard.open.get_mut(&doc_owned) {
                            open.blob_cache.insert(bkey, raw);
                        }
                        update_runtime(&doc_owned, &card_owned, |rt| {
                            rt.pixels = decoded;
                            rt.raw_len = len;
                            rt.captured_url = Some(url_owned);
                            rt.capturing = false;
                            rt.load_error = None;
                        });
                        tx.instant();
                    });
                }
            }
            Err(err) => {
                if let Some(handle) = crate::bg::handle() {
                    handle.update(move |_st, tx| {
                        update_runtime(&doc_owned, &card_owned, |rt| {
                            rt.capturing = false;
                            rt.load_error = Some(err);
                        });
                        tx.instant();
                    });
                }
            }
        }
    });
}
