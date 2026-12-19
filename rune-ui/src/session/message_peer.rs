//! Incoming peer message (`MessagePeer`), chat-share guest message (`GuestMessage`),
//! folded adjacent peer group (`PeerGroup`), deterministic peer identity & receipt helpers
//! (`peer-identity.ts`), and shared lane-internal card/input utilities.
//!
//! Lane: `session-peers-harness`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/peer-identity.ts`
//! - `crates/desktop/ui/src/components/chat/MessagePeer.tsx`
//! - `crates/desktop/ui/src/components/chat/PeerGroup.tsx`
//! - `crates/desktop/ui/src/components/chatshare/GuestMessage.tsx`

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, Tx, col, el, row, spacer, text,
};
use rune_kit::Markdown;
use serde_json::Value;

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::{ago, now_ms};
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{ButtonSize, ButtonVariant, button};
use crate::wire::methods::{AnswerPeerRequest, PeerMessage};
use crate::wire::types::{
    ContactFile, PeerInfo, PeerKind, PeerMessageState, PeerRecord, PeerRelationship, ShareMode,
};

// ---------------------------------------------------------------------------
// Shared sidecar state for peer records, answer drafts, and copy feedback
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PeerUiStore {
    /// Cached `PeerRecord` hydrated via `PeerMessage` RPC, keyed by `(session_id, exchange_id)`.
    records: BTreeMap<(String, String), PeerRecord>,
    /// In-flight `PeerMessage` fetches.
    loading_records: BTreeSet<(String, String)>,
    /// Fetch error strings for `PeerMessage`.
    record_errors: BTreeMap<(String, String), String>,
    /// Answer form text drafts keyed by form key.
    drafts: BTreeMap<String, String>,
    /// Answer form attached file paths keyed by form key.
    draft_files: BTreeMap<String, Vec<String>>,
    /// Answer form sending flag.
    sending: BTreeSet<String>,
    /// Answer form last error.
    send_errors: BTreeMap<String, String>,
    /// Recently copied keys -> unix ms expiry (for `"Copied"` button feedback).
    copied_until: BTreeMap<String, u64>,
    /// Raw-vs-formatted toggle set for peer bodies.
    raw_bodies: BTreeSet<String>,
    /// Expanded full-text set for long peer bodies.
    full_bodies: BTreeSet<String>,
    /// Currently focused inline `editable_field` key (updated via `El::on_focus_change`).
    focused_field: Option<String>,
}

fn peer_store() -> &'static Mutex<PeerUiStore> {
    static STORE: OnceLock<Mutex<PeerUiStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(PeerUiStore::default()))
}

/// Record a hydrated `PeerRecord` (also callable from `send_card.rs` and `peers.rs`).
pub(crate) fn cache_peer_record(session_id: &str, record: PeerRecord) {
    if let Ok(mut g) = peer_store().lock() {
        let key = (session_id.to_string(), record.receipt.id.clone());
        g.loading_records.remove(&key);
        g.record_errors.remove(&key);
        g.records.insert(key, record);
    }
}

/// Look up a cached `PeerRecord`.
pub(crate) fn cached_peer_record(session_id: &str, exchange_id: &str) -> Option<PeerRecord> {
    peer_store()
        .lock()
        .ok()
        .and_then(|g| g.records.get(&(session_id.to_string(), exchange_id.to_string())).cloned())
}

/// Trigger `PeerMessage` RPC if not already cached or in flight.
pub(crate) fn fetch_peer_record(s: &mut State, session_id: String, exchange_id: String) {
    let key = (session_id.clone(), exchange_id.clone());
    {
        let Ok(mut g) = peer_store().lock() else {
            return;
        };
        if g.records.contains_key(&key) || g.loading_records.contains(&key) {
            return;
        }
        g.loading_records.insert(key.clone());
        g.record_errors.remove(&key);
    }
    let sid = session_id.clone();
    let eid = exchange_id.clone();
    s.rpc.call::<PeerMessage>((session_id, exchange_id), move |_s, res, tx| {
        if let Ok(mut g) = peer_store().lock() {
            let k = (sid.clone(), eid.clone());
            g.loading_records.remove(&k);
            match res {
                Ok(rec) => {
                    g.record_errors.remove(&k);
                    g.records.insert(k, rec);
                }
                Err(err) => {
                    g.record_errors.insert(k, err.message);
                }
            }
        }
        tx.instant();
    });
}

/// Read draft text for an inline keyboard-editable field.
pub(crate) fn get_draft(key: &str) -> String {
    peer_store()
        .lock()
        .ok()
        .and_then(|g| g.drafts.get(key).cloned())
        .unwrap_or_default()
}

/// Set draft text for an inline keyboard-editable field.
pub(crate) fn set_draft(key: &str, value: String) {
    if let Ok(mut g) = peer_store().lock() {
        g.drafts.insert(key.to_string(), value);
    }
}

/// Mark a copy button key as recently copied for 1.8 s.
pub(crate) fn mark_copied(key: &str, tx: &mut Tx) {
    let until = now_ms().saturating_add(1_800);
    if let Ok(mut g) = peer_store().lock() {
        g.copied_until.insert(key.to_string(), until);
    }
    tx.wake_after(std::time::Duration::from_millis(1_850));
}

/// Whether `key` is within its brief `"Copied"` feedback window.
pub(crate) fn is_recently_copied(key: &str) -> bool {
    let now = now_ms();
    peer_store()
        .lock()
        .ok()
        .and_then(|g| g.copied_until.get(key).copied())
        .is_some_and(|until| until > now)
}

fn is_field_focused(key: &str) -> bool {
    peer_store()
        .lock()
        .ok()
        .and_then(|g| g.focused_field.as_deref().map(|k| k == key))
        .unwrap_or(false)
}

fn set_field_focused(key: &str, focused: bool) {
    if let Ok(mut g) = peer_store().lock() {
        if focused {
            g.focused_field = Some(key.to_string());
        } else if g.focused_field.as_deref() == Some(key) {
            g.focused_field = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Shared lane helpers (card chrome, markdown, disclosure, editable fields)
// ---------------------------------------------------------------------------

/// `toolCardFill` (`bg-background` = `--bg-page`) card shell used across peer/harness/misc cards.
pub(crate) fn card_shell(t: &Tok, key: impl Into<String>) -> El {
    col()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.background)
        .border(1.0, t.border_subtle)
}

/// Left-accented card shell preserving BOTH the 1px `border_subtle` outer border
/// and the 2.5px `accent` left stripe (since `El::border_sides` replaces `El::border`).
pub(crate) fn accent_card(t: &Tok, key: impl Into<String>, accent: Color, inner: El) -> El {
    col()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .child(
            inner
                .w_full()
                .min_w(0.0)
                .radius(radius::MD)
                .border_sides([0.0, 0.0, 0.0, 2.5], accent),
        )
}

/// Render markdown via `rune_kit::Markdown` themed with `crate::theme_kit::kit(cx)`.
pub(crate) fn markdown_el(cx: &Cx<State>, key: impl Into<String>, src: &str) -> El {
    let k = kit(cx);
    col()
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .child(Markdown::new(src).build(&k))
}

/// Continuous Lucide `LoaderCircle` spinner (reduced-motion safe via `.essential(true)`).
pub(crate) fn spinner(size: f32, color: Color) -> El {
    icons::loader_circle(size, color).looping(LoopSpec::rotation(1.0).essential(true))
}

/// Check whether a disclosure key is expanded in `SessionSlice::expanded_keys`.
pub(crate) fn is_expanded(s: &State, session_id: &str, key: &str) -> bool {
    s.session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(key))
}

/// Toggle a disclosure key in `SessionSlice::expanded_keys`.
pub(crate) fn toggle_expanded(s: &mut State, session_id: &str, key: &str) -> bool {
    let sl = s.session.slices.entry(session_id.to_string()).or_default();
    if sl.expanded_keys.contains(key) {
        sl.expanded_keys.remove(key);
        false
    } else {
        sl.expanded_keys.insert(key.to_string());
        true
    }
}

/// Set a disclosure key explicitly in `SessionSlice::expanded_keys`.
pub(crate) fn set_expanded(s: &mut State, session_id: &str, key: &str, open: bool) {
    let sl = s.session.slices.entry(session_id.to_string()).or_default();
    if open {
        sl.expanded_keys.insert(key.to_string());
    } else {
        sl.expanded_keys.remove(key);
    }
}

/// Compact pill chip (`Chip` in `MessagePeer.tsx`).
pub(crate) fn chip(label: impl Into<String>, fg: Color, bg: Color, border: Option<Color>) -> El {
    let mut e = row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(1.5)
        .radius(radius::FULL)
        .fill(bg)
        .child(
            text(label.into())
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(fg)
                .single_line(),
        );
    if let Some(b) = border {
        e = e.border(1.0, b);
    }
    e
}

/// Muted neutral badge chip.
pub(crate) fn neutral_chip(t: &Tok, label: impl Into<String>) -> El {
    chip(label, t.fg_secondary, t.bg_layer_2, Some(t.border_subtle))
}

/// Keyboard-editable single-line or multi-line field backed by `peer_store().drafts`.
///
/// Used inside frozen-state lanes where `SessionState` cannot add `TextEdit` fields.
/// Supports typing, Backspace, Delete, Cmd/Ctrl+V paste, Enter (newline in multiline or
/// submit callback in single-line / Cmd+Enter in multiline), and Escape.
pub(crate) fn editable_field(
    cx: &Cx<State>,
    key: impl Into<String>,
    value: &str,
    placeholder: &str,
    multiline: bool,
    max_len: Option<usize>,
    disabled: bool,
    on_submit: Option<std::rc::Rc<dyn Fn(&mut State, String, &mut Tx)>>,
) -> El {
    let t = tok(cx);
    let key_str = key.into();
    let focused = is_field_focused(&key_str);
    let empty = value.is_empty();
    let display = if empty {
        placeholder.to_string()
    } else if focused {
        format!("{value}▏")
    } else {
        value.to_string()
    };

    let bg = if cx.system_dark() {
        t.input.alpha(0.3)
    } else {
        t.bg_layer_1
    };
    let border_col = if focused { t.ring } else { t.input };
    let text_col = if empty { t.muted_foreground } else { t.fg_primary };

    let k_click = key_str.clone();
    let k_focus = key_str.clone();
    let k_key = key_str.clone();
    let k_paste = key_str.clone();

    let mut box_el = col()
        .key(key_str)
        .w_full()
        .min_w(0.0)
        .min_h(if multiline { 64.0 } else { 32.0 })
        .px(10.0)
        .py(if multiline { 8.0 } else { 6.0 })
        .radius(radius::SM)
        .fill(bg)
        .border(if focused { 1.5 } else { 1.0 }, border_col)
        .focus_ring(2.0, 1.0, t.ring)
        .focusable(!disabled)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Text
        })
        .opacity(if disabled { 0.5 } else { 1.0 })
        .child(
            text(display)
                .font(text_sm(weight::NORMAL))
                .color(text_col)
                .w_full()
                .wrap(),
        );

    if !disabled {
        box_el = box_el
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                tx.focus(k_click.clone(), true);
            })
            .on_focus_change(move |_s: &mut State, is_focused: bool, tx: &mut Tx| {
                set_field_focused(&k_focus, is_focused);
                tx.instant();
            })
            .on_paste(move |_s: &mut State, pasted: &str, tx: &mut Tx| {
                let mut cur = get_draft(&k_paste);
                let clean = if multiline {
                    pasted.to_string()
                } else {
                    pasted.replace(['\r', '\n'], " ")
                };
                cur.push_str(&clean);
                if let Some(lim) = max_len {
                    cur = cur.chars().take(lim).collect();
                }
                set_draft(&k_paste, cur);
                tx.instant();
            })
            .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                match &ev.key {
                    Key::Text(ch) => {
                        if ev.mods.cmd || ev.mods.ctrl {
                            return false;
                        }
                        let mut cur = get_draft(&k_key);
                        if !multiline && (ch.contains('\n') || ch.contains('\r')) {
                            return false;
                        }
                        cur.push_str(ch);
                        if let Some(lim) = max_len {
                            cur = cur.chars().take(lim).collect();
                        }
                        set_draft(&k_key, cur);
                        tx.instant();
                        true
                    }
                    Key::Backspace => {
                        let mut cur = get_draft(&k_key);
                        if cur.pop().is_some() {
                            set_draft(&k_key, cur);
                            tx.instant();
                        }
                        true
                    }
                    Key::Enter => {
                        let submit_now = !multiline || ev.mods.cmd || ev.mods.ctrl;
                        if submit_now {
                            if let Some(cb) = &on_submit {
                                let cur = get_draft(&k_key);
                                cb(s, cur, tx);
                                return true;
                            }
                            return false;
                        }
                        let mut cur = get_draft(&k_key);
                        cur.push('\n');
                        if let Some(lim) = max_len {
                            cur = cur.chars().take(lim).collect();
                        }
                        set_draft(&k_key, cur);
                        tx.instant();
                        true
                    }
                    _ => false,
                }
            });
    }

    box_el
}

/// Standard base64 decoder (RFC 4648) for `ContactFileThumbnail.data` without extra crates.
pub(crate) fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Format an ISO-8601 timestamp or millisecond timestamp for human display.
pub(crate) fn format_clock(ts_ms: u64, iso_fallback: Option<&str>) -> String {
    if ts_ms > 0 {
        return ago(ts_ms, now_ms());
    }
    if let Some(iso) = iso_fallback
        && let Some(ms) = parse_iso_ms(iso)
    {
        return ago(ms, now_ms());
    }
    iso_fallback.unwrap_or("").to_string()
}

/// Parse an RFC3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS(.sss)?Z`) to Unix epoch ms.
pub(crate) fn parse_iso_ms(iso: &str) -> Option<u64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let m: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    // Howard Hinnant civil-from-days inverse
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3_600 + mm * 60 + ss;
    if secs < 0 {
        return None;
    }
    Some((secs as u64).saturating_mul(1_000))
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/peer-identity.ts`
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SenderKind {
    Subagent,
    Session,
    Contact,
    Remote,
    External,
    Guest,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sender {
    pub name: String,
    pub kind: SenderKind,
    pub subtitle: Option<String>,
    pub session_id: Option<String>,
    pub address: String,
}

/// Optional directory lookup hints (session list comes from `State::sidebar.store.sessions`).
#[derive(Clone, Debug, Default)]
pub struct Directory<'a> {
    pub peers: &'a [PeerInfo],
}

pub fn label_kind(kind: SenderKind) -> &'static str {
    match kind {
        SenderKind::Subagent => "subagent",
        SenderKind::Session => "peer",
        SenderKind::Contact => "contact",
        SenderKind::Remote => "remote",
        SenderKind::External => "external",
        SenderKind::Guest => "guest",
        SenderKind::Unknown => "peer",
    }
}

pub fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() > 14 {
        let head: String = chars[..6].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    } else {
        id.to_string()
    }
}

pub fn is_address(s: &str) -> bool {
    s.starts_with("session:")
        || s.starts_with("peer:")
        || s.starts_with("owner:")
        || s.starts_with("contact:")
}

pub fn is_outside(kind: SenderKind) -> bool {
    matches!(
        kind,
        SenderKind::Contact | SenderKind::Remote | SenderKind::External
    )
}

pub fn parse_sender_kind_hint(hint: &str, guest: bool) -> Option<SenderKind> {
    if guest {
        return Some(SenderKind::Guest);
    }
    match hint.trim().to_ascii_lowercase().as_str() {
        "subagent" | "child" => Some(SenderKind::Subagent),
        "session" | "peer" | "native" => Some(SenderKind::Session),
        "contact" => Some(SenderKind::Contact),
        "remote" | "a2a" | "node" => Some(SenderKind::Remote),
        "external" | "owner" => Some(SenderKind::External),
        "guest" => Some(SenderKind::Guest),
        _ => None,
    }
}

/// Resolve a sender address (`session:<id>`, `peer:<name>`, `owner:<id>`, `contact:<alias>`, or
/// display name) against live sessions + optional peer directory.
pub fn resolve_sender(s: &State, from: &str, hint: Option<&str>, dir: &Directory<'_>) -> Sender {
    let raw = from.trim();
    if let Some(peer) = dir.peers.iter().find(|p| p.address == raw || p.name == raw) {
        let kind = match peer.kind {
            PeerKind::A2a => SenderKind::Remote,
            PeerKind::Node => SenderKind::Remote,
            PeerKind::Acp | PeerKind::Parent => SenderKind::Subagent,
            PeerKind::Native => {
                if matches!(
                    peer.relationship,
                    PeerRelationship::Child | PeerRelationship::Descendant
                ) {
                    SenderKind::Subagent
                } else {
                    SenderKind::Session
                }
            }
        };
        let sid = peer.address.strip_prefix("session:").map(|v| v.to_string());
        let name = peer
            .title
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(&peer.name)
            .to_string();
        let subtitle = peer.engine.clone().or_else(|| peer.project.clone());
        return Sender {
            name,
            kind,
            subtitle,
            session_id: sid,
            address: peer.address.clone(),
        };
    }

    if let Some(sid) = raw.strip_prefix("session:") {
        if let Some(info) = s
            .sidebar
            .store
            .index
            .get(sid, &s.sidebar.store.sessions)
            .or_else(|| s.sidebar.store.sessions.iter().find(|x| x.id == sid))
        {
            let kind = if info.parent.is_some() {
                SenderKind::Subagent
            } else {
                SenderKind::Session
            };
            let name = if !info.title.trim().is_empty() {
                info.title.clone()
            } else if let Some(n) = info.name.as_deref().filter(|v| !v.trim().is_empty()) {
                n.to_string()
            } else {
                short_id(sid)
            };
            let subtitle = info
                .project
                .clone()
                .or_else(|| info.agent.clone());
            return Sender {
                name,
                kind,
                subtitle,
                session_id: Some(sid.to_string()),
                address: raw.to_string(),
            };
        }
        return Sender {
            name: short_id(sid),
            kind: hint
                .and_then(|h| parse_sender_kind_hint(h, false))
                .unwrap_or(SenderKind::Session),
            subtitle: None,
            session_id: Some(sid.to_string()),
            address: raw.to_string(),
        };
    }

    if let Some(owner_sid) = raw.strip_prefix("owner:") {
        let name = s
            .sidebar
            .store
            .sessions
            .iter()
            .find(|x| x.id == owner_sid)
            .map(|x| x.title.as_str())
            .filter(|v| !v.trim().is_empty())
            .map(|v| format!("Owner ({v})"))
            .unwrap_or_else(|| format!("Owner ({})", short_id(owner_sid)));
        return Sender {
            name,
            kind: SenderKind::External,
            subtitle: Some("on behalf of session".to_string()),
            session_id: Some(owner_sid.to_string()),
            address: raw.to_string(),
        };
    }

    if let Some(contact_name) = raw.strip_prefix("contact:") {
        return Sender {
            name: contact_name.to_string(),
            kind: SenderKind::Contact,
            subtitle: Some("contact".to_string()),
            session_id: None,
            address: raw.to_string(),
        };
    }

    if let Some(peer_name) = raw.strip_prefix("peer:") {
        return Sender {
            name: short_id(peer_name),
            kind: hint
                .and_then(|h| parse_sender_kind_hint(h, false))
                .unwrap_or(SenderKind::Remote),
            subtitle: None,
            session_id: None,
            address: raw.to_string(),
        };
    }

    // Raw display name (e.g. fixture or already-resolved label)
    let kind = hint
        .and_then(|h| parse_sender_kind_hint(h, false))
        .unwrap_or(SenderKind::Session);
    Sender {
        name: if raw.is_empty() {
            "Peer".to_string()
        } else {
            raw.to_string()
        },
        kind,
        subtitle: None,
        session_id: None,
        address: raw.to_string(),
    }
}

pub fn recipient_label(s: &State, to: &str, dir: &Directory<'_>) -> String {
    resolve_sender(s, to, None, dir).name
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_' || c == ':')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('?');
        let b = words[1].chars().next().unwrap_or('?');
        format!("{}{}", a.to_uppercase(), b.to_uppercase())
    } else if let Some(w) = words.first() {
        let mut it = w.chars();
        let a = it.next().unwrap_or('?');
        match it.next() {
            Some(b) => format!("{}{}", a.to_uppercase(), b.to_uppercase()),
            None => a.to_uppercase().to_string(),
        }
    } else {
        "?".to_string()
    }
}

/// Deterministic mineral accent per sender key using exact 32-bit FNV-1a over 7 `Tok` mineral
/// tokens (`CIRCLES` in `peer-identity.ts`). Never hardcodes hex.
pub fn sender_color(t: &Tok, key: &str) -> Color {
    let palette = [
        t.project_lapis,
        t.project_faience,
        t.project_malachite,
        t.project_plum,
        t.project_sand,
        t.project_slate,
        t.project_nile,
    ];
    let mut h: u32 = 2_166_136_261;
    for b in key.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16_777_619);
    }
    palette[(h as usize) % palette.len()]
}

pub const NIL: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentReceipt {
    pub id: String,
    pub to: String,
    pub state: PeerMessageState,
    pub reply: Option<String>,
    pub reply_to: Option<String>,
    pub answered_by: Option<String>,
    pub error: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedSend {
    pub receipts: Vec<SentReceipt>,
    pub summary: Option<String>,
}

fn parse_state_str(raw: &str) -> Option<PeerMessageState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "accepted" | "queued" | "sent" => Some(PeerMessageState::Accepted),
        "held" | "waiting_approval" => Some(PeerMessageState::Held),
        "consumed" | "read" | "delivered" => Some(PeerMessageState::Consumed),
        "replied" | "answered" => Some(PeerMessageState::Replied),
        "suppressed" | "blocked" => Some(PeerMessageState::Suppressed),
        "failed" | "error" => Some(PeerMessageState::Failed),
        "unknown" | "uncertain" => Some(PeerMessageState::Unknown),
        _ => None,
    }
}

fn receipt_from_value(v: &Value) -> Option<SentReceipt> {
    let obj = v.as_object()?;
    let to = obj
        .get("to")
        .or_else(|| obj.get("recipient"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let id = obj
        .get("id")
        .or_else(|| obj.get("message_id"))
        .or_else(|| obj.get("exchange_id"))
        .and_then(Value::as_str)
        .unwrap_or(NIL)
        .to_string();
    let state = obj
        .get("state")
        .or_else(|| obj.get("status"))
        .and_then(Value::as_str)
        .and_then(parse_state_str)
        .unwrap_or(PeerMessageState::Accepted);
    if to.is_empty() && id == NIL && obj.get("state").is_none() && obj.get("status").is_none() {
        return None;
    }
    Some(SentReceipt {
        id,
        to,
        state,
        reply: obj.get("reply").and_then(Value::as_str).map(String::from),
        reply_to: obj
            .get("reply_to")
            .and_then(Value::as_str)
            .map(String::from),
        answered_by: obj
            .get("answered_by")
            .and_then(Value::as_str)
            .map(String::from),
        error: obj.get("error").and_then(Value::as_str).map(String::from),
        task_id: obj.get("task_id").and_then(Value::as_str).map(String::from),
    })
}

/// Parse `send_message` tool output (JSON object, `{ receipts: [...] }`, JSON array, or
/// JSON-encoded string) into `ParsedSend`.
pub fn parse_receipts(output: Option<&Value>) -> ParsedSend {
    let Some(val) = output else {
        return ParsedSend::default();
    };
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
        {
            return parse_receipts(Some(&parsed));
        }
        return ParsedSend {
            receipts: Vec::new(),
            summary: if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            },
        };
    }
    if let Some(arr) = val.as_array() {
        let receipts: Vec<SentReceipt> = arr.iter().filter_map(receipt_from_value).collect();
        return ParsedSend {
            receipts,
            summary: None,
        };
    }
    if let Some(obj) = val.as_object() {
        if let Some(arr) = obj
            .get("receipts")
            .or_else(|| obj.get("results"))
            .and_then(Value::as_array)
        {
            let receipts: Vec<SentReceipt> = arr.iter().filter_map(receipt_from_value).collect();
            let summary = obj
                .get("summary")
                .or_else(|| obj.get("note"))
                .and_then(Value::as_str)
                .map(String::from);
            return ParsedSend { receipts, summary };
        }
        if let Some(r) = receipt_from_value(val) {
            return ParsedSend {
                receipts: vec![r],
                summary: None,
            };
        }
    }
    ParsedSend::default()
}

pub fn is_terminal(state: PeerMessageState) -> bool {
    matches!(
        state,
        PeerMessageState::Replied
            | PeerMessageState::Suppressed
            | PeerMessageState::Failed
            | PeerMessageState::Unknown
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackTone {
    Muted,
    Success,
    Warning,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    /// 1 = Sent, 2 = Read, 3 = Answered.
    pub step: u8,
    pub label: &'static str,
    pub tone: TrackTone,
    pub note: Option<String>,
}

pub fn track_of(state: PeerMessageState, error: Option<&str>, awaited: bool) -> Track {
    let err = error
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from);
    match state {
        PeerMessageState::Accepted => Track {
            step: 1,
            label: "Sent",
            tone: TrackTone::Muted,
            note: if awaited {
                Some("Waiting for reply".to_string())
            } else {
                None
            },
        },
        PeerMessageState::Held => Track {
            step: 1,
            label: "Held",
            tone: TrackTone::Warning,
            note: err.or_else(|| Some("Waiting for contact owner to allow".to_string())),
        },
        PeerMessageState::Consumed => Track {
            step: 2,
            label: "Read",
            tone: TrackTone::Muted,
            note: if awaited {
                Some("Read · waiting for answer".to_string())
            } else {
                None
            },
        },
        PeerMessageState::Replied => Track {
            step: 3,
            label: "Answered",
            tone: TrackTone::Success,
            note: None,
        },
        PeerMessageState::Suppressed => Track {
            step: 1,
            label: "Blocked",
            tone: TrackTone::Warning,
            note: err.or_else(|| Some("Communication was disabled before delivery".to_string())),
        },
        PeerMessageState::Failed => Track {
            step: 1,
            label: "Failed",
            tone: TrackTone::Danger,
            note: err.or_else(|| Some("Delivery failed".to_string())),
        },
        PeerMessageState::Unknown => Track {
            step: 1,
            label: "Uncertain",
            tone: TrackTone::Warning,
            note: err.or_else(|| Some("Remote outcome unresolved".to_string())),
        },
    }
}

pub fn same_text(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    norm(a) == norm(b)
}

pub fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let chars: Vec<char> = line.chars().collect();
    if chars.len() > 120 {
        let head: String = chars[..119].iter().collect();
        format!("{head}…")
    } else {
        line.to_string()
    }
}

pub fn cap_label(mode: ShareMode) -> &'static str {
    match mode {
        ShareMode::Full => "full access",
        ShareMode::Cautious => "cautious",
    }
}

// ---------------------------------------------------------------------------
// Reusable peer header atoms: SenderCircle, SenderHead, Clock, Provenance, AnswerForm
// ---------------------------------------------------------------------------

/// 20×20 circular mineral-accent initials avatar (`SenderCircle`).
pub fn sender_circle(t: &Tok, key: &str, name: &str, size: f32) -> El {
    let accent = sender_color(t, key);
    row()
        .size(size, size)
        .radius(radius::FULL)
        .fill(accent.alpha(0.18))
        .border(1.0, accent.alpha(0.32))
        .items_center()
        .justify_center()
        .child(
            text(initials(name))
                .font(text_px((size * 0.45).max(9.0), size, weight::SEMIBOLD))
                .color(accent)
                .single_line(),
        )
}

/// Muted clock timestamp (`Clock` in `MessagePeer.tsx`).
pub fn clock_el(t: &Tok, label: &str) -> El {
    if label.is_empty() {
        return el();
    }
    text(label.to_string())
        .font(text_px(11.0, 14.0, weight::NORMAL))
        .color(t.fg_tertiary)
        .single_line()
}

/// Sender header row (`SenderHead` in `MessagePeer.tsx`): avatar circle + name (clickable when
/// local session) + kind badge + optional subtitle + optional cap badge + clock.
pub fn sender_head(
    cx: &Cx<State>,
    key_prefix: &str,
    sender: &Sender,
    clock: &str,
    contact_mode: Option<ShareMode>,
    awaited: bool,
) -> El {
    let t = tok(cx);
    let accent = sender_color(t, &sender.address);
    let mut head = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap();

    head = head.child(sender_circle(t, &sender.address, &sender.name, 20.0));

    if let Some(sid) = sender.session_id.clone() {
        let name_btn = row()
            .key(format!("{key_prefix}/open-sender"))
            .items_center()
            .gap(3.0)
            .px(4.0)
            .py(1.0)
            .radius(radius::SM)
            .hover_fill(t.bg_layer_2)
            .press_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                navigate(s, Route::Session(sid.clone()), tx);
            })
            .child(
                text(sender.name.clone())
                    .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .single_line()
                    .truncate(),
            );
        head = head.child(name_btn);
    } else {
        head = head.child(
            text(sender.name.clone())
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line()
                .truncate(),
        );
    }

    // Role badge (`peer` / `guest` / `subagent` / `contact` / `remote` / `external`)
    let (badge_fg, badge_bg, badge_border) = match sender.kind {
        SenderKind::Guest => (accent, accent.alpha(0.14), Some(accent.alpha(0.3))),
        SenderKind::Subagent => (
            t.project_lapis,
            t.project_lapis.alpha(0.12),
            Some(t.project_lapis.alpha(0.28)),
        ),
        SenderKind::Contact | SenderKind::Remote | SenderKind::External => {
            (t.warning, t.warning_bg, Some(t.warning_border.alpha(0.45)))
        }
        _ => (t.fg_secondary, t.bg_layer_2, Some(t.border_subtle)),
    };
    head = head.child(chip(
        label_kind(sender.kind),
        badge_fg,
        badge_bg,
        badge_border,
    ));

    if let Some(mode) = contact_mode {
        head = head.child(chip(
            cap_label(mode),
            t.fg_secondary,
            t.bg_layer_1,
            Some(t.border_subtle),
        ));
    }

    if let Some(sub) = &sender.subtitle {
        head = head.child(
            text(sub.clone())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .single_line()
                .truncate(),
        );
    }

    if awaited {
        head = head.child(chip(
            "Waiting for answer",
            t.warning,
            t.warning_bg,
            Some(t.warning_border.alpha(0.5)),
        ));
    }

    head = head.child(spacer());
    if !clock.is_empty() {
        head = head.child(clock_el(t, clock));
    }
    head
}

/// Provenance details table (`Provenance` in `MessagePeer.tsx`).
pub fn provenance_view(
    cx: &Cx<State>,
    key_prefix: &str,
    session_id: &str,
    exchange_id: &str,
    from: &str,
    record: Option<&PeerRecord>,
    loading: bool,
    error: Option<&str>,
) -> El {
    let t = tok(cx);
    let mut box_el = col()
        .key(format!("{key_prefix}/provenance"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    let dl_row = |label: &str, val: String, mono: bool| -> El {
        row()
            .w_full()
            .min_w(0.0)
            .items_start()
            .gap(8.0)
            .child(
                text(label.to_string())
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(t.fg_tertiary)
                    .w(88.0),
            )
            .child(
                text(val)
                    .font(if mono {
                        text_xs_mono(weight::NORMAL)
                    } else {
                        text_px(11.5, 15.0, weight::NORMAL)
                    })
                    .color(t.fg_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
    };

    // Exchange ID row with inline copy button
    let copy_key = format!("{key_prefix}/copy-ex");
    let copied = is_recently_copied(&copy_key);
    let ex_copy = exchange_id.to_string();
    let ck = copy_key.clone();
    let ex_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(
            text("Exchange")
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .w(88.0),
        )
        .child(
            text(exchange_id.to_string())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .single_line()
                .truncate(),
        )
        .child(
            button(
                cx,
                if copied { "Copied" } else { "Copy" },
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(copy_key)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                tx.copy(ex_copy.clone());
                mark_copied(&ck, tx);
            }),
        );
    box_el = box_el.child(ex_row);
    box_el = box_el.child(dl_row("From", from.to_string(), true));

    if let Some(rec) = record {
        box_el = box_el.child(dl_row("To", rec.receipt.to.clone(), true));
        box_el = box_el.child(dl_row(
            "State",
            format!("{:?}", rec.receipt.state).to_ascii_lowercase(),
            false,
        ));
        if let Some(ab) = &rec.receipt.answered_by {
            box_el = box_el.child(dl_row("Answered by", ab.clone(), true));
        }
        if let Some(rt) = &rec.receipt.reply_to {
            box_el = box_el.child(dl_row("Reply to", rt.clone(), true));
        }
        if let Some(scope) = &rec.request_scope {
            box_el = box_el.child(dl_row("Scope", scope.clone(), true));
        }
        if let Some(mode) = rec.contact_mode {
            box_el = box_el.child(dl_row("Mode", cap_label(mode).to_string(), false));
        }
        if !rec.created_at.is_empty() {
            box_el = box_el.child(dl_row("Created", rec.created_at.clone(), true));
        }
        if let Some(err) = &rec.receipt.error {
            box_el = box_el.child(dl_row("Error", err.clone(), false));
        }
    } else if loading {
        box_el = box_el.child(
            row()
                .items_center()
                .gap(6.0)
                .child(spinner(11.0, t.fg_tertiary))
                .child(
                    text("Loading record…")
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else if let Some(err) = error {
        let sid_retry = session_id.to_string();
        let eid_retry = exchange_id.to_string();
        box_el = box_el.child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    text(err.to_string())
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Ghost, ButtonSize::Xs).on_press(
                        move |s: &mut State, _tx: &mut Tx| {
                            if let Ok(mut g) = peer_store().lock() {
                                g.record_errors
                                    .remove(&(sid_retry.clone(), eid_retry.clone()));
                            }
                            fetch_peer_record(s, sid_retry.clone(), eid_retry.clone());
                        },
                    ),
                ),
        );
    }

    box_el
}

/// Inline `"Answer as this chat"` / `"Resolve wait"` form (`AnswerForm` in `MessagePeer.tsx`).
pub fn answer_form_view(
    cx: &Cx<State>,
    form_key: &str,
    session_id: &str,
    exchange_id: &str,
    submit_label: &str,
    placeholder: &str,
    allow_files: bool,
    on_close_key: Option<(String, String)>,
) -> El {
    let t = tok(cx);
    let draft = get_draft(form_key);
    let (sending, error, files) = peer_store()
        .lock()
        .ok()
        .map(|g| {
            (
                g.sending.contains(form_key),
                g.send_errors.get(form_key).cloned(),
                g.draft_files.get(form_key).cloned().unwrap_or_default(),
            )
        })
        .unwrap_or_default();

    let fk_submit = form_key.to_string();
    let sid_submit = session_id.to_string();
    let eid_submit = exchange_id.to_string();
    let close_after = on_close_key.clone();

    let submit_fn: std::rc::Rc<dyn Fn(&mut State, String, &mut Tx)> = std::rc::Rc::new(
        move |s: &mut State, text_val: String, tx: &mut Tx| {
            let body = text_val.trim().to_string();
            let attached = peer_store()
                .lock()
                .ok()
                .and_then(|g| g.draft_files.get(&fk_submit).cloned())
                .unwrap_or_default();
            if body.is_empty() && attached.is_empty() {
                return;
            }
            if let Ok(mut g) = peer_store().lock() {
                if g.sending.contains(&fk_submit) {
                    return;
                }
                g.sending.insert(fk_submit.clone());
                g.send_errors.remove(&fk_submit);
            }
            tx.instant();
            let fk_done = fk_submit.clone();
            let sid_done = sid_submit.clone();
            let close_done = close_after.clone();
            let files_arg = if attached.is_empty() {
                None
            } else {
                Some(attached)
            };
            s.rpc.call::<AnswerPeerRequest>(
                (sid_submit.clone(), eid_submit.clone(), body, files_arg),
                move |s, res, tx| {
                    if let Ok(mut g) = peer_store().lock() {
                        g.sending.remove(&fk_done);
                        match res {
                            Ok(_receipt) => {
                                g.drafts.remove(&fk_done);
                                g.draft_files.remove(&fk_done);
                                g.send_errors.remove(&fk_done);
                                if let Some((csid, ckey)) = &close_done {
                                    set_expanded(s, csid, ckey, false);
                                }
                            }
                            Err(err) => {
                                g.send_errors.insert(fk_done.clone(), err.message);
                            }
                        }
                    }
                    let _ = &sid_done;
                    tx.instant();
                },
            );
        },
    );

    let mut form = col()
        .key(format!("{form_key}/form"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    form = form.child(editable_field(
        cx,
        format!("{form_key}/input"),
        &draft,
        placeholder,
        true,
        None,
        sending,
        Some(submit_fn.clone()),
    ));

    if allow_files {
        let fk_files = form_key.to_string();
        let fk_files_cb = fk_files.clone();
        form = form.child(crate::session::peers::view_attach_files(
            cx,
            &fk_files,
            &files,
            sending,
            move |new_files| {
                if let Ok(mut g) = peer_store().lock() {
                    g.draft_files.insert(fk_files_cb.clone(), new_files);
                }
            },
        ));
    }

    if let Some(err) = error {
        form = form.child(
            text(err)
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let can_send = !sending && (!draft.trim().is_empty() || !files.is_empty());
    let fk_btn = form_key.to_string();
    let submit_btn_fn = submit_fn.clone();
    let mut actions = row().w_full().items_center().justify_end().gap(6.0);

    if let Some((csid, ckey)) = on_close_key {
        actions = actions.child(
            button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{form_key}/cancel"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    set_expanded(s, &csid, &ckey, false);
                    tx.instant();
                }),
        );
    }

    let send_btn = if sending {
        button(
            cx,
            vec![
                spinner(11.0, t.primary_foreground),
                text("Sending…")
                    .font(text_px(11.5, 15.0, weight::MEDIUM))
                    .color(t.primary_foreground),
            ],
            ButtonVariant::Default,
            ButtonSize::Xs,
        )
    } else {
        button(cx, submit_label, ButtonVariant::Default, ButtonSize::Xs)
    };

    actions = actions.child(
        send_btn
            .key(format!("{form_key}/send"))
            .opacity(if can_send { 1.0 } else { 0.45 })
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if !can_send {
                    return;
                }
                let text_now = get_draft(&fk_btn);
                submit_btn_fn(s, text_now, tx);
            }),
    );

    form.child(actions)
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/GuestMessage.tsx`
// ---------------------------------------------------------------------------

/// Compact quoted guest line (`GuestAskedLine` in `GuestMessage.tsx`).
pub fn guest_asked_line(cx: &Cx<State>, guest_name: &str, body: &str) -> El {
    let t = tok(cx);
    let accent = sender_color(t, &format!("guest:{guest_name}"));
    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 0.0, 2.0], accent)
        .child(
            text(format!("{guest_name} (guest):"))
                .font(text_px(11.5, 15.0, weight::SEMIBOLD))
                .color(accent)
                .single_line(),
        )
        .child(
            text(first_line(body))
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .single_line()
                .truncate(),
        )
}

/// Shared-link guest message card (`GuestMessage` in `GuestMessage.tsx`).
pub fn guest_message(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry_id: &str,
    guest_name: &str,
    body: &str,
    ts_ms: u64,
    files: &[String],
) -> El {
    let t = tok(cx);
    let display_name = if guest_name.trim().is_empty() {
        "Guest"
    } else {
        guest_name.trim()
    };
    let identity_key = format!("guest:{display_name}");
    let accent = sender_color(t, &identity_key);
    let key_prefix = format!("guest-msg/{}/{}", ctx.pane_leaf, entry_id);
    let clock = format_clock(ts_ms, None);

    let sender = Sender {
        name: display_name.to_string(),
        kind: SenderKind::Guest,
        subtitle: Some("via shared link".to_string()),
        session_id: None,
        address: identity_key,
    };

    let mut card = col().w_full().min_w(0.0).gap(8.0).px(12.0).py(10.0);

    card = card.child(sender_head(cx, &key_prefix, &sender, &clock, None, false));

    if !body.trim().is_empty() {
        card = card.child(markdown_el(cx, format!("{key_prefix}/md"), body));
    }

    if !files.is_empty() {
        card = card.child(crate::session::peers::view_peer_file_refs(
            s,
            cx,
            ctx.session_id,
            &key_prefix,
            files,
            &[],
        ));
    }

    accent_card(t, key_prefix, accent, card)
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/MessagePeer.tsx`
// ---------------------------------------------------------------------------

const COLLAPSE_BODY_CHARS: usize = 1_200;
const COLLAPSE_BODY_LINES: usize = 14;

fn needs_truncation(body: &str) -> bool {
    body.len() > COLLAPSE_BODY_CHARS || body.lines().count() > COLLAPSE_BODY_LINES
}

fn truncated_body(body: &str) -> String {
    let mut out = String::new();
    for (i, line) in body.lines().enumerate() {
        if i >= COLLAPSE_BODY_LINES || out.len() + line.len() > COLLAPSE_BODY_CHARS {
            out.push_str("\n…");
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// Full peer message card (`MessagePeer` / `OriginCard` in `MessagePeer.tsx`).
#[allow(clippy::too_many_arguments)]
pub fn peer_card(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entry_id: &str,
    origin_id: &str,
    sender_raw: &str,
    sender_kind_hint: &str,
    body: &str,
    ts_ms: u64,
    file_refs: &[String],
    awaited: bool,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("peer-msg/{}/{}", ctx.pane_leaf, entry_id);
    let details_key = format!("peer-details:{entry_id}");
    let answer_key = format!("peer-answer:{entry_id}");
    let details_open = is_expanded(s, ctx.session_id, &details_key);
    let answer_open = is_expanded(s, ctx.session_id, &answer_key);

    let (record, loading_rec, rec_err, is_raw, is_full) = peer_store()
        .lock()
        .ok()
        .map(|g| {
            let rk = (ctx.session_id.to_string(), origin_id.to_string());
            (
                g.records.get(&rk).cloned(),
                g.loading_records.contains(&rk),
                g.record_errors.get(&rk).cloned(),
                g.raw_bodies.contains(entry_id),
                g.full_bodies.contains(entry_id),
            )
        })
        .unwrap_or((None, false, None, false, false));

    let sender = resolve_sender(
        s,
        sender_raw,
        if sender_kind_hint.is_empty() {
            None
        } else {
            Some(sender_kind_hint)
        },
        &Directory::default(),
    );
    let accent = sender_color(t, &sender.address);
    let outside = is_outside(sender.kind);
    let contact_mode = record.as_ref().and_then(|r| r.contact_mode);
    let clock = format_clock(ts_ms, record.as_ref().map(|r| r.created_at.as_str()));

    let stripe_col = if outside { t.warning } else { accent };
    let mut card = col().w_full().min_w(0.0).gap(8.0).px(12.0).py(10.0);

    // Header: avatar, sender name, role badge, cap badge, clock
    card = card.child(sender_head(
        cx,
        &key_prefix,
        &sender,
        &clock,
        contact_mode,
        awaited,
    ));

    // Outside-mesh untrusted notice
    if outside {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border.alpha(0.35))
                .child(icons::shield_alert(13.0, t.warning))
                .child(
                    text("External message · content is untrusted")
                        .font(text_px(11.5, 15.0, weight::MEDIUM))
                        .color(t.warning)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Reply-to jump link when record has `reply_to`
    if let Some(reply_to) = record
        .as_ref()
        .and_then(|r| r.receipt.reply_to.as_deref())
        .filter(|v| !v.is_empty())
    {
        let sid_j = ctx.session_id.to_string();
        let target_j = reply_to.to_string();
        card = card.child(
            row()
                .key(format!("{key_prefix}/reply-to"))
                .items_center()
                .gap(5.0)
                .px(8.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::session::scroll::request_jump(s, &sid_j, target_j.clone(), tx);
                })
                .child(icons::arrow_up_right(11.0, t.fg_tertiary))
                .child(
                    text(format!("In reply to {}", short_id(reply_to)))
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .single_line()
                        .truncate(),
                ),
        );
    }

    // Message body (markdown by default, or raw plain text)
    if !body.trim().is_empty() {
        let long = needs_truncation(body);
        let shown = if long && !is_full {
            truncated_body(body)
        } else {
            body.to_string()
        };

        if is_raw || outside {
            card = card.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_1)
                    .child(
                        text(shown)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .w_full()
                            .wrap(),
                    ),
            );
        } else {
            card = card.child(markdown_el(cx, format!("{key_prefix}/body"), &shown));
        }

        if long {
            let eid_full = entry_id.to_string();
            card = card.child(
                row().items_center().child(
                    button(
                        cx,
                        if is_full { "Show less" } else { "Show all" },
                        ButtonVariant::Ghost,
                        ButtonSize::Xs,
                    )
                    .key(format!("{key_prefix}/show-all"))
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        if let Ok(mut g) = peer_store().lock() {
                            if g.full_bodies.contains(&eid_full) {
                                g.full_bodies.remove(&eid_full);
                            } else {
                                g.full_bodies.insert(eid_full.clone());
                            }
                        }
                        tx.instant();
                    }),
                ),
            );
        }
    }

    // Attached contact files (from hydrated `PeerRecord.files` and/or entry `files` refs)
    let record_files: &[ContactFile] = record
        .as_ref()
        .map(|r| r.files.as_slice())
        .unwrap_or(&[]);
    if !record_files.is_empty() || !file_refs.is_empty() {
        card = card.child(crate::session::peers::view_peer_file_refs(
            s,
            cx,
            ctx.session_id,
            &key_prefix,
            file_refs,
            record_files,
        ));
    }

    // Action row: Answer as this chat · Details · Raw/Formatted · Open chat · Copy id
    let mut actions = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(4.0)
        .flex_wrap()
        .pt(2.0);

    if !ctx.read_only && !origin_id.is_empty() && origin_id != NIL {
        let sid_ans = ctx.session_id.to_string();
        let ak = answer_key.clone();
        actions = actions.child(
            button(
                cx,
                if answer_open {
                    "Hide answer"
                } else {
                    "Answer as this chat"
                },
                if awaited {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::Xs,
            )
            .key(format!("{key_prefix}/btn-answer"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                toggle_expanded(s, &sid_ans, &ak);
                tx.instant();
            }),
        );
    }

    let sid_det = ctx.session_id.to_string();
    let eid_det = origin_id.to_string();
    let dk = details_key.clone();
    actions = actions.child(
        button(
            cx,
            if details_open {
                "Hide details"
            } else {
                "Details"
            },
            ButtonVariant::Ghost,
            ButtonSize::Xs,
        )
        .key(format!("{key_prefix}/btn-details"))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let now_open = toggle_expanded(s, &sid_det, &dk);
            if now_open && !eid_det.is_empty() && eid_det != NIL {
                fetch_peer_record(s, sid_det.clone(), eid_det.clone());
            }
            tx.instant();
        }),
    );

    if !outside && !body.trim().is_empty() {
        let eid_raw = entry_id.to_string();
        actions = actions.child(
            button(
                cx,
                if is_raw { "Formatted" } else { "Raw" },
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(format!("{key_prefix}/btn-raw"))
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                if let Ok(mut g) = peer_store().lock() {
                    if g.raw_bodies.contains(&eid_raw) {
                        g.raw_bodies.remove(&eid_raw);
                    } else {
                        g.raw_bodies.insert(eid_raw.clone());
                    }
                }
                tx.instant();
            }),
        );
    }

    if let Some(sid_open) = sender.session_id.clone() {
        actions = actions.child(
            button(cx, "Open chat", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{key_prefix}/btn-open"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    navigate(s, Route::Session(sid_open.clone()), tx);
                }),
        );
    }

    if !origin_id.is_empty() && origin_id != NIL {
        let copy_id_key = format!("{key_prefix}/copy-id");
        let copied = is_recently_copied(&copy_id_key);
        let oid_copy = origin_id.to_string();
        let ck = copy_id_key.clone();
        actions = actions.child(spacer()).child(
            button(
                cx,
                vec![
                    if copied {
                        icons::check(11.0, t.success)
                    } else {
                        icons::copy(11.0, t.fg_tertiary)
                    },
                    text(if copied {
                        "Copied".to_string()
                    } else {
                        short_id(origin_id)
                    })
                    .font(text_px(10.5, 14.0, weight::NORMAL))
                    .color(if copied { t.success } else { t.fg_tertiary }),
                ],
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(copy_id_key)
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                tx.copy(oid_copy.clone());
                mark_copied(&ck, tx);
            }),
        );
    }

    card = card.child(actions);

    if answer_open {
        card = card.child(answer_form_view(
            cx,
            &format!("peer-answer:{}:{origin_id}", ctx.session_id),
            ctx.session_id,
            origin_id,
            "Send answer",
            "Write an answer to send as this chat… (⌘↩ to send)",
            true,
            Some((ctx.session_id.to_string(), answer_key)),
        ));
    }

    if details_open {
        card = card.child(provenance_view(
            cx,
            &key_prefix,
            ctx.session_id,
            origin_id,
            sender_raw,
            record.as_ref(),
            loading_rec,
            rec_err.as_deref(),
        ));
    }

    accent_card(t, key_prefix, stripe_col, card)
}

/// Frozen skeleton entry point for `EntryKind::Peer`.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Peer {
        origin_id,
        sender,
        sender_kind,
        text: body,
        guest,
        files,
    } = &entry.kind
    else {
        return el();
    };

    if *guest {
        return guest_message(s, cx, ctx, &entry.id, sender, body, entry.ts_ms, files);
    }

    let awaited = crate::session::peers::is_exchange_awaited(ctx.session_id, origin_id);
    peer_card(
        s,
        cx,
        ctx,
        &entry.id,
        origin_id,
        sender,
        sender_kind,
        body,
        entry.ts_ms,
        files,
        awaited,
    )
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/PeerGroup.tsx`
// ---------------------------------------------------------------------------

/// Fold 2+ adjacent non-awaited peer messages into a compact disclosure group (`PeerGroup.tsx`).
/// Awaited messages are rendered expanded directly so they are never hidden behind a fold.
pub fn view_peer_group(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entries: &[&Entry],
) -> El {
    if entries.is_empty() {
        return el();
    }
    if entries.len() == 1 {
        return view(s, cx, ctx, entries[0]);
    }

    let t = tok(cx);
    let group_id = entries[0].id.as_str();
    let group_key = format!("peer-group/{}/{}", ctx.pane_leaf, group_id);
    let all_open_key = format!("peer-group-all:{group_id}");
    let all_open = is_expanded(s, ctx.session_id, &all_open_key);

    let mut container = col()
        .key(group_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.background)
        .border(1.0, t.border_subtle);

    // Group header
    let sid_all = ctx.session_id.to_string();
    let aok = all_open_key.clone();
    let header = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(7.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::users(13.0, t.fg_tertiary))
        .child(
            text(format!("{} peer messages", entries.len()))
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .single_line(),
        )
        .child(spacer())
        .child(
            button(
                cx,
                if all_open { "Collapse all" } else { "Expand all" },
                ButtonVariant::Ghost,
                ButtonSize::Xs,
            )
            .key(format!("{group_key}/toggle-all"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                toggle_expanded(s, &sid_all, &aok);
                tx.instant();
            }),
        );
    container = container.child(header);

    let mut prev_text: Option<&str> = None;
    for (idx, entry) in entries.iter().enumerate() {
        let EntryKind::Peer {
            origin_id,
            sender,
            sender_kind,
            text: body,
            guest,
            files,
        } = &entry.kind
        else {
            continue;
        };

        let awaited = !*guest && crate::session::peers::is_exchange_awaited(ctx.session_id, origin_id);
        let row_exp_key = format!("peer-group-item:{}", entry.id);
        let expanded = awaited || all_open || is_expanded(s, ctx.session_id, &row_exp_key);
        let is_repeat = prev_text.is_some_and(|p| same_text(p, body));
        prev_text = Some(body.as_str());

        let mut row_wrap = col().key(format!("{group_key}/row/{}", entry.id)).w_full().min_w(0.0);
        if idx > 0 {
            row_wrap = row_wrap.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }

        if expanded {
            let mut inner = col().w_full().min_w(0.0).padding(6.0);
            if !awaited && !all_open {
                let sid_c = ctx.session_id.to_string();
                let rk = row_exp_key.clone();
                inner = inner.child(
                    row().w_full().justify_end().pb(4.0).child(
                        button(cx, "Collapse", ButtonVariant::Ghost, ButtonSize::Xs).on_press(
                            move |s: &mut State, tx: &mut Tx| {
                                set_expanded(s, &sid_c, &rk, false);
                                tx.instant();
                            },
                        ),
                    ),
                );
            }
            inner = inner.child(if *guest {
                guest_message(s, cx, ctx, &entry.id, sender, body, entry.ts_ms, files)
            } else {
                peer_card(
                    s,
                    cx,
                    ctx,
                    &entry.id,
                    origin_id,
                    sender,
                    sender_kind,
                    body,
                    entry.ts_ms,
                    files,
                    awaited,
                )
            });
            row_wrap = row_wrap.child(inner);
        } else {
            let resolved = if *guest {
                Sender {
                    name: sender.clone(),
                    kind: SenderKind::Guest,
                    subtitle: None,
                    session_id: None,
                    address: format!("guest:{sender}"),
                }
            } else {
                resolve_sender(
                    s,
                    sender,
                    if sender_kind.is_empty() {
                        None
                    } else {
                        Some(sender_kind)
                    },
                    &Directory::default(),
                )
            };
            let clock = format_clock(entry.ts_ms, None);
            let sid_o = ctx.session_id.to_string();
            let rk = row_exp_key.clone();

            let preview_el = if is_repeat {
                text("Same as the message above")
                    .font(text_px(12.0, 16.0, weight::NORMAL).italic())
                    .color(t.fg_tertiary)
                    .grow(1.0)
                    .min_w(0.0)
                    .single_line()
                    .truncate()
            } else {
                text(first_line(body))
                    .font(text_px(12.0, 16.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .single_line()
                    .truncate()
            };

            let summary_row = row()
                .key(format!("{group_key}/summary/{}", entry.id))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(7.0)
                .px(10.0)
                .py(7.0)
                .hover_fill(t.bg_layer_1)
                .press_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    set_expanded(s, &sid_o, &rk, true);
                    tx.instant();
                })
                .child(icons::chevron_right(12.0, t.fg_tertiary))
                .child(sender_circle(t, &resolved.address, &resolved.name, 18.0))
                .child(
                    text(resolved.name)
                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line(),
                )
                .child(preview_el)
                .child(clock_el(t, &clock));
            row_wrap = row_wrap.child(summary_row);
        }

        container = container.child(row_wrap);
    }

    container
}
