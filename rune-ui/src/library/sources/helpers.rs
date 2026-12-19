//! Shared helpers for library sources (`components/library/sources/helpers.ts`).
//! Owned by lane `library-sources-a`.

use rune::Tx;
use serde_json::json;

use crate::app::{State, navigate_view};
use crate::bg::local_utc_offset_ms;
use crate::composer::attach::AttachRef;
use crate::composer_meta::money::now_ms;
use crate::library::origin::set_origin;
use crate::library::sources_registry::{LibraryRow, LibrarySourceState, RowAction};
use crate::panes::lib_popout::{can_popout, open_popout};
use crate::panes::lib_tiles;
use crate::panes::tiles::open::{open_surface_tile, talk_pane_to_keep};
use crate::panes::{DropEdge, PopoutTarget, TileKind, TileRecord};
use crate::rpc::{DiscoveryPhase, METHOD_NOT_FOUND_CODE, Requirements, RpcError};
use crate::session::describe::parse_rfc3339_ms;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};

const MS_PER_MINUTE: i64 = 60_000;
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_DAY: i64 = 86_400_000;

const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// ---------------------------------------------------------------------------
// Frozen state mutation helpers (used by both `library-sources-a` and `library-sources-b`)
// ---------------------------------------------------------------------------

/// Helper to commit fetched rows for `source_id` and bump `State::library.items.revision`.
pub fn set_source_rows(s: &mut State, source_id: &'static str, rows: Vec<LibraryRow>) {
    let entry = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = false;
    entry.loaded = true;
    entry.error = None;
    entry.rows = rows;
    s.library.items.revision = s.library.items.revision.wrapping_add(1);
}

pub fn set_source_loading(s: &mut State, source_id: &'static str) {
    let entry: &mut LibrarySourceState = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = true;
}

pub fn set_source_error(s: &mut State, source_id: &'static str, msg: String) {
    let entry = s.library.items.by_source.entry(source_id).or_default();
    entry.loading = false;
    entry.error = Some(msg);
    s.library.items.revision = s.library.items.revision.wrapping_add(1);
}

/// Mark a source unavailable for the current engine capability set (clears rows & error,
/// matching React's `EMPTY_ROWS` when `available === false`).
pub fn set_source_unavailable(s: &mut State, source_id: &'static str) {
    let entry = s.library.items.by_source.entry(source_id).or_default();
    let changed = entry.loading || !entry.loaded || entry.error.is_some() || !entry.rows.is_empty();
    entry.loading = false;
    entry.loaded = true;
    entry.error = None;
    entry.rows.clear();
    if changed {
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
    }
}

/// Optimistically remove a row by `row_key` from `source_id` and bump `revision` if removed.
pub fn remove_source_row(s: &mut State, source_id: &'static str, row_key: &str) -> bool {
    let Some(entry) = s.library.items.by_source.get_mut(source_id) else {
        return false;
    };
    let before = entry.rows.len();
    entry.rows.retain(|r| r.key != row_key);
    if entry.rows.len() != before {
        s.library.items.revision = s.library.items.revision.wrapping_add(1);
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Time, date, project, and search-text helpers
// ---------------------------------------------------------------------------

/// Format a relative timestamp label shared across library sources:
/// `"just now"`, `"5m ago"`, `"2h ago"`, `"3d ago"`, or `"MMM D"` (and `"—"` when `<= 0`).
pub fn relative_time_label(updated_at_ms: i64, now_ms: i64) -> String {
    if updated_at_ms <= 0 {
        return "—".to_string();
    }
    let diff = now_ms.saturating_sub(updated_at_ms);
    if diff < MS_PER_MINUTE {
        return "just now".to_string();
    }
    if diff < MS_PER_HOUR {
        return format!("{}m ago", diff / MS_PER_MINUTE);
    }
    if diff < MS_PER_DAY {
        return format!("{}h ago", diff / MS_PER_HOUR);
    }
    let days = diff / MS_PER_DAY;
    if days < 7 {
        return format!("{days}d ago");
    }
    let (_, month, day) = local_ymd_from_ms(updated_at_ms);
    let mon = SHORT_MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    format!("{mon} {day}")
}

/// Short calendar date matching `lib/attach.ts` `date()`: `"MMM D"` in the current year,
/// `"MMM D, YYYY"` otherwise, and `""` when `ms == 0`.
pub fn format_short_date(ms: u64, current_now_ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    let (year, month, day) = local_ymd_from_ms(ms as i64);
    let (now_year, _, _) = local_ymd_from_ms(current_now_ms as i64);
    let mon = SHORT_MONTHS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    if year == now_year {
        format!("{mon} {day}")
    } else {
        format!("{mon} {day}, {year}")
    }
}

/// Normalize an epoch timestamp that may be expressed in Unix seconds or milliseconds.
/// Non-positive values clamp to `0`.
pub fn normalize_epoch_ms(raw: i64) -> u64 {
    if raw <= 0 {
        return 0;
    }
    if raw > 1_000_000_000_000 {
        raw as u64
    } else {
        (raw as u64).saturating_mul(1_000)
    }
}

/// Parse an ISO-8601 / RFC-3339 timestamp or `YYYY-MM-DD` date string into Unix ms,
/// returning `0` when missing or invalid (`parseDateMs` in `sources/helpers.ts`).
pub fn parse_date_ms(value: Option<&str>) -> u64 {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if let Some(ms) = parse_rfc3339_ms(raw) {
        return ms;
    }
    if let Some(ms) = parse_iso_date_only_ms(raw) {
        return ms;
    }
    // Fallback for space-separated ISO timestamps (`YYYY-MM-DD HH:MM:SS[Z]`).
    if raw.len() >= 19 && raw.as_bytes().get(10) == Some(&b' ') {
        let mut normalized = String::with_capacity(raw.len() + 1);
        normalized.push_str(&raw[..10]);
        normalized.push('T');
        normalized.push_str(&raw[11..]);
        if !normalized.ends_with('Z') && !normalized[11..].contains(['+', '-']) {
            normalized.push('Z');
        }
        if let Some(ms) = parse_rfc3339_ms(&normalized) {
            return ms;
        }
    }
    0
}

/// Resolve a project label or key against `s.pickers.projects`, returning the canonical
/// project name when known or the trimmed label otherwise (`None` when absent/blank).
pub fn project_name_for(s: &State, project_id: Option<&str>) -> Option<String> {
    let raw = project_id?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(found) = s.pickers.projects.iter().find(|p| p.name == raw) {
        return Some(found.name.clone());
    }
    if let Some(found) = s.pickers.projects.iter().find(|p| {
        p.name.eq_ignore_ascii_case(raw)
            || p.key
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case(raw))
    }) {
        return Some(found.name.clone());
    }
    Some(raw.to_string())
}

/// Resolve the project label associated with a session id via `s.sidebar.store.sessions`.
pub fn project_for_session(s: &State, session_id: &str) -> Option<String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let proj = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|sess| sess.id == trimmed)
        .and_then(|sess| sess.project.as_deref());
    project_name_for(s, proj)
}

/// Build a lowercased, space-joined searchable text blob from optional field slices.
pub fn build_search_text(parts: &[Option<&str>]) -> String {
    let mut out = String::new();
    for part in parts.iter().flatten() {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&trimmed.to_lowercase());
    }
    out
}

/// Format an [`RpcError`] into a concise user-facing message.
pub fn rpc_error_message(err: &RpcError) -> String {
    let msg = err.message.trim();
    if msg.is_empty() {
        err.to_string()
    } else {
        msg.to_string()
    }
}

/// Check whether a library source should issue its RPC fetch given OpenRPC capability discovery.
///
/// During cold startup (`Connecting`/`Discovering` before any discovery document is cached),
/// returns `true` so the RPC worker queues the call rather than prematurely locking the source
/// empty; if the server later replies with `METHOD_NOT_FOUND_CODE`, [`handle_fetch_error`] marks
/// the source unavailable cleanly.
pub fn source_capability_allowed(
    s: &State,
    required: Option<&Requirements<'_>>,
    query_methods: &[&str],
) -> bool {
    let disc = s.rpc.discovery();
    if matches!(
        disc.phase,
        DiscoveryPhase::Connecting | DiscoveryPhase::Discovering
    ) && disc.document.is_none()
    {
        return true;
    }
    if !query_methods.is_empty() && !s.rpc.supports_query(query_methods) {
        return false;
    }
    if let Some(req) = required
        && !s.rpc.supports(req)
    {
        return false;
    }
    true
}

/// Record a source fetch error, treating `METHOD_NOT_FOUND_CODE` on older engines as an
/// unavailable source rather than a visible error banner.
pub fn handle_fetch_error(s: &mut State, source_id: &'static str, err: &RpcError) {
    if err.code == METHOD_NOT_FOUND_CODE {
        set_source_unavailable(s, source_id);
    } else {
        set_source_error(s, source_id, rpc_error_message(err));
    }
}

/// Push a lightweight toast notice into the status bar notice queue.
pub fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: text.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

// ---------------------------------------------------------------------------
// Shared row action execution helpers (open / pane / popout / attach / copy)
// ---------------------------------------------------------------------------

/// Choose the host session id when opening a library row as a Trellis tile.
pub fn host_session_for_tile(s: &State) -> String {
    talk_pane_to_keep(s)
        .or_else(|| s.panes.focused.clone())
        .or_else(|| s.panes.first.clone())
        .unwrap_or_else(|| "library".to_string())
}

/// Open a library row in the main window route, recording `/library` as the return origin
/// so viewers show the `"← Back to Library"` band.
pub fn open_row_route(s: &mut State, row: &LibraryRow, tx: &mut Tx) {
    set_origin(s, "/library", "Library");
    navigate_view(s, row.route_path.clone(), tx);
}

/// Open a library row as a split/tab tile in the Trellis pane workspace.
pub fn open_row_in_pane(s: &mut State, row: &LibraryRow, edge: Option<DropEdge>, tx: &mut Tx) {
    let host = host_session_for_tile(s);
    match row.tile_kind {
        Some(TileKind::View) => {
            let props = if row.tile_props.is_object() && row.tile_props.get("path").is_some() {
                row.tile_props.clone()
            } else {
                json!({ "path": row.route_path })
            };
            open_surface_tile(
                s,
                TileKind::View,
                &host,
                Some(&row.route_path),
                &row.title,
                props,
                edge,
                tx,
            );
        }
        Some(kind) => {
            open_surface_tile(
                s,
                kind,
                &host,
                Some(&row.id),
                &row.title,
                row.tile_props.clone(),
                edge,
                tx,
            );
        }
        None => {
            open_surface_tile(
                s,
                TileKind::View,
                &host,
                Some(&row.route_path),
                &row.title,
                json!({ "path": row.route_path }),
                edge,
                tx,
            );
        }
    }
}

/// Pop a library row out into a dedicated secondary Rune window without altering the
/// main window's pane layout.
pub fn popout_row(s: &mut State, row: &LibraryRow, tx: &mut Tx) {
    if !can_popout() {
        return;
    }
    let (kind, key, props) = match row.tile_kind {
        Some(TileKind::View) | None => (
            TileKind::View,
            row.route_path.as_str(),
            json!({ "path": row.route_path }),
        ),
        Some(kind) => (kind, row.id.as_str(), row.tile_props.clone()),
    };
    let tid = lib_tiles::tile_id(kind, "library", Some(key));
    s.panes.tiles.insert(
        tid.clone(),
        TileRecord {
            id: tid.clone(),
            kind,
            host_session: "library".to_string(),
            key: key.to_string(),
            title: row.title.clone(),
            subtitle: row.subtitle.clone(),
            props,
            arrived_at_ms: now_ms() as f64,
        },
    );
    open_popout(s, PopoutTarget::Tile(tid), tx);
}

/// Attach a library row's canonical `[attached ...]` reference into the composer's held strip.
pub fn attach_row_to_chat(s: &mut State, row: &LibraryRow) {
    let Some(marker) = row.attach_ref.as_deref() else {
        return;
    };
    if let Some(parsed) = AttachRef::parse_line(marker) {
        s.attach.add_ref(parsed);
        push_toast(s, NoticeKind::Done, format!("Attached \"{}\"", row.title));
    }
}

/// Copy a string to the system clipboard and display a confirmation toast.
pub fn copy_text_with_toast(s: &mut State, value: &str, toast: impl Into<String>, tx: &mut Tx) {
    tx.copy(value.to_string());
    push_toast(s, NoticeKind::Info, toast);
}

/// Copy a `theuth://` deep link for `row.route_path` to the clipboard.
pub fn copy_row_link(s: &mut State, row: &LibraryRow, tx: &mut Tx) {
    let trimmed = row.route_path.trim_start_matches('/');
    let link = format!("theuth://{trimmed}");
    copy_text_with_toast(s, &link, "Copied link", tx);
}

/// Execute standard row actions (`Open`, `OpenInPane`, `Popout`, `AttachToChat`, `CopyLink`,
/// and `Custom { id: "copy_id", .. }`), returning `Some(action)` for source-specific actions
/// (such as `RowAction::Delete`).
pub fn handle_common_row_action(
    s: &mut State,
    row: &LibraryRow,
    action: RowAction,
    copy_id_toast: Option<&str>,
    tx: &mut Tx,
) -> Option<RowAction> {
    match action {
        RowAction::Open => {
            open_row_route(s, row, tx);
            None
        }
        RowAction::OpenInPane(edge) => {
            open_row_in_pane(s, row, edge, tx);
            None
        }
        RowAction::Popout => {
            if row.can_popout {
                popout_row(s, row, tx);
            }
            None
        }
        RowAction::AttachToChat => {
            attach_row_to_chat(s, row);
            None
        }
        RowAction::CopyLink => {
            copy_row_link(s, row, tx);
            None
        }
        RowAction::Custom { ref id, .. } if id == "copy_id" => {
            let toast = copy_id_toast.unwrap_or("Copied ID");
            copy_text_with_toast(s, &row.id, toast, tx);
            None
        }
        other => Some(other),
    }
}

// ---------------------------------------------------------------------------
// Calendar helpers (dependency-free Howard Hinnant civil/days conversions)
// ---------------------------------------------------------------------------

fn local_ymd_from_ms(epoch_ms: i64) -> (i64, u32, u32) {
    let local_ms = epoch_ms.saturating_add(local_utc_offset_ms(epoch_ms));
    let days = local_ms.div_euclid(MS_PER_DAY);
    civil_from_days(days)
}

fn parse_iso_date_only_ms(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let ms = days.checked_mul(MS_PER_DAY)?;
    if ms < 0 { None } else { Some(ms as u64) }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m64 = u64::from(m);
    let d64 = u64::from(d);
    let doy = (153 * (if m64 > 2 { m64 - 3 } else { m64 + 9 }) + 2) / 5 + d64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}
