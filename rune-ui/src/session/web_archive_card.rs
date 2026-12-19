//! Port of `crates/desktop/ui/src/components/chat/WebArchiveCard.tsx` (`WebArchiveCard` & `WebArchiveBatchCard`).
//!
//! Renders captured web archives inside the session transcript:
//! - Single archive card: site monogram badge (`chart_1..chart_6` deterministic hash), editorial serif title,
//!   host/timestamp/bytes subtitle, `StatusPill` (`Capturing`, `Needs sign-in`/`Failed`, `Partial`,
//!   `On <engine>`, `Offline`), signed-in & `Later` chips, snapshot timestamp selector (when multiple
//!   snapshots exist or are fetched via `WebArchiveGet`), inline `Reader` / `Page` / `Shot` preview tabs
//!   with on-demand `WebArchiveReadFormat`, failure banner, footer with segmented tabs, `Open live`,
//!   `Open archive` -> `crate::panes::open_tile(..., TileKind::Archive, ...)`, and `⋯` menu
//!   (`Save for later`/`Remove from Later` via `WebArchiveUpdate`, `Copy link`, `Delete archive` via
//!   `WebArchiveDelete`).
//! - Batch archive card (`items` array): collapsible header (`Archived N of M`) and per-item rows.
//!
//! Decoupling invariant: never imports `trellis` directly; opens panes via `crate::panes::open_tile`.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use rune::{
    Align, Color, Cursor, Cx, El, ImageLimits, Pixels, ScrollSpec, Side, SurfaceFit, TextStyle, Tx,
    col, el, row, text,
};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownItemVariant,
    DropdownMenuItemProps, DropdownMenuProps, button_with, dropdown_menu_item,
    dropdown_menu_separator, dropdown_menu_with, text_sm_medium, text_xs, text_xs_medium,
};
use crate::wire::methods;

#[derive(Clone, Default)]
struct ShotState {
    loading: bool,
    pixels: Option<Pixels>,
    dims: Option<(u32, u32)>,
    error: Option<String>,
}

fn shot_cache() -> &'static Mutex<BTreeMap<String, ShotState>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, ShotState>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn get_shot_state(key: &str) -> ShotState {
    shot_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(key).cloned())
        .unwrap_or_default()
}

fn decode_b64_bytes(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => continue,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    out
}

fn fetch_archive_shot(s: &mut State, key: String, archive_id: String, snap: Option<String>) {
    if archive_id.is_empty() || s.conn != crate::rpc::ConnState::Open {
        return;
    }
    let already = shot_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(&key).map(|st| st.loading || st.pixels.is_some()))
        .unwrap_or(false);
    if already {
        return;
    }
    if let Ok(mut g) = shot_cache().lock() {
        let st = g.entry(key.clone()).or_default();
        st.loading = true;
        st.error = None;
    }
    let k_cb = key.clone();
    s.rpc.call::<methods::WebArchiveReadFormat>(
        (archive_id, "shot".to_owned(), snap),
        move |_s, res, tx| {
            if let Ok(mut g) = shot_cache().lock() {
                let st = g.entry(k_cb).or_default();
                st.loading = false;
                match res {
                    Ok(payload) => {
                        let raw = decode_b64_bytes(&payload.data);
                        match rune::raster_rgba_contain(&raw, 1600, 1200, ImageLimits::new()) {
                            Ok((w, h, rgba)) => {
                                st.dims = Some((w, h));
                                st.pixels = Some(Pixels::from_rgba(w, h, rgba));
                                st.error = None;
                            }
                            Err(err) => {
                                st.error = Some(format!("Failed to decode screenshot: {err}"));
                            }
                        }
                    }
                    Err(err) => {
                        st.error = Some(err.message);
                    }
                }
            }
            tx.instant();
        },
    );
}

// ---------------------------------------------------------------------------
// Data model parsed from tool input/output
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SnapshotOption {
    id: String,
    captured_at: Option<i64>,
    label: String,
    status: String,
    bytes: Option<u64>,
}

#[derive(Clone, Debug)]
struct ArchiveSummary {
    archive_id: String,
    snapshot_id: Option<String>,
    url: String,
    site: String,
    title: String,
    status: String, // "ok" | "partial" | "failed" | "needs_signin" | "capturing"
    excerpt: Option<String>,
    error_reason: Option<String>,
    bytes: Option<u64>,
    captured_at: Option<i64>,
    engine: Option<String>,
    local_present: bool,
    credentialed: bool,
    later: bool,
    word_count: Option<u64>,
    formats: Vec<String>,
    snapshots: Vec<SnapshotOption>,
}

enum ParsedArchive {
    Single(ArchiveSummary),
    Batch {
        items: Vec<ArchiveSummary>,
        total: usize,
        succeeded: usize,
    },
}

// ---------------------------------------------------------------------------
// Typography & formatting helpers
// ---------------------------------------------------------------------------

fn text_11(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::SANS)
}

fn text_11_mono(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::MONO)
}

fn text_serif_title() -> TextStyle {
    TextStyle::new(15.0, 500.0).lh(20.0).family(font::SERIF)
}

fn text_serif_body() -> TextStyle {
    TextStyle::new(13.5, 400.0).lh(20.0).family(font::SERIF)
}

fn host_of(url: &str) -> String {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host = rest.split('/').next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn site_badge_color(t: &Tok, site: &str) -> Color {
    let palette = [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.chart_6,
    ];
    let mut hash: u32 = 2166136261;
    for b in site.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16777619);
    }
    palette[(hash as usize) % palette.len()]
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "just now".to_owned();
    }
    // Convert Unix seconds into compact UTC date-time YYYY-MM-DD HH:MM without extra crate deps.
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    // Howard Hinnant civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}")
}

fn extract_output_text(output: &Option<Value>) -> Option<String> {
    let val = output.as_ref()?;
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(s) = map.get("output").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            serde_json::to_string(val).ok()
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn parse_snapshot_list(val: Option<&Value>) -> Vec<SnapshotOption> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let id = obj
                .get("snapshot_id")
                .or_else(|| obj.get("id"))
                .or_else(|| obj.get("call_id"))
                .and_then(Value::as_str)?
                .to_owned();
            let captured_at = obj.get("captured_at").and_then(Value::as_i64);
            let status = obj
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("ok")
                .to_owned();
            let bytes = obj.get("bytes").and_then(Value::as_u64);
            let label = captured_at
                .map(format_timestamp)
                .unwrap_or_else(|| id.clone());
            Some(SnapshotOption {
                id,
                captured_at,
                label,
                status,
                bytes,
            })
        })
        .collect()
}

fn summary_from_object(
    obj: &serde_json::Map<String, Value>,
    fallback_url: &str,
    fallback_running: bool,
) -> ArchiveSummary {
    let url = obj
        .get("url")
        .or_else(|| obj.get("canonical_url"))
        .and_then(Value::as_str)
        .unwrap_or(fallback_url)
        .trim()
        .to_owned();
    let site = obj
        .get("site")
        .or_else(|| obj.get("host"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| host_of(&url));
    let archive_id = obj
        .get("archive_id")
        .or_else(|| obj.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let snapshot_id = obj
        .get("snapshot_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if !site.is_empty() {
                site.clone()
            } else {
                "Archived page".to_owned()
            }
        });
    let status = obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if fallback_running {
                "capturing".to_owned()
            } else {
                "ok".to_owned()
            }
        });
    let excerpt = obj
        .get("excerpt")
        .or_else(|| obj.get("reader_excerpt"))
        .or_else(|| obj.get("summary"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let error_reason = obj
        .get("error")
        .or_else(|| obj.get("reason"))
        .or_else(|| obj.get("failure_reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let bytes = obj.get("bytes").and_then(Value::as_u64);
    let captured_at = obj.get("captured_at").and_then(Value::as_i64);
    let engine = obj
        .get("engine")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);
    let local_present = obj
        .get("local_present")
        .or_else(|| obj.get("offline"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let credentialed = obj
        .get("credentialed")
        .or_else(|| obj.get("signed_in"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let later = obj
        .get("later")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let word_count = obj.get("word_count").and_then(Value::as_u64);
    let formats = obj
        .get("formats")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let snapshots = parse_snapshot_list(obj.get("snapshots"));

    ArchiveSummary {
        archive_id,
        snapshot_id,
        url,
        site,
        title,
        status,
        excerpt,
        error_reason,
        bytes,
        captured_at,
        engine,
        local_present,
        credentialed,
        later,
        word_count,
        formats,
        snapshots,
    }
}

fn parse_summary_from_tool(
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> ParsedArchive {
    let running = status == ToolStatus::Running;
    let fallback_url = input
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| {
            input
                .get("urls")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        })
        .unwrap_or("");

    // Try structured JSON directly from output object or parsed JSON string.
    let parsed_json: Option<Value> = match output {
        Some(Value::Object(map)) => {
            if map.contains_key("archive_id") || map.contains_key("items") || map.contains_key("url")
            {
                Some(Value::Object(map.clone()))
            } else if let Some(s) = map.get("output").and_then(Value::as_str) {
                serde_json::from_str::<Value>(s.trim()).ok()
            } else {
                None
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                serde_json::from_str::<Value>(trimmed).ok()
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(Value::Object(map)) = parsed_json {
        if let Some(Value::Array(items_arr)) = map.get("items") {
            let items: Vec<ArchiveSummary> = items_arr
                .iter()
                .filter_map(Value::as_object)
                .map(|m| summary_from_object(m, "", false))
                .collect();
            if !items.is_empty() {
                let total = map
                    .get("total")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(items.len());
                let succeeded = items
                    .iter()
                    .filter(|it| it.status == "ok" || it.status == "partial")
                    .count();
                return ParsedArchive::Batch {
                    items,
                    total,
                    succeeded,
                };
            }
        }
        return ParsedArchive::Single(summary_from_object(&map, fallback_url, running));
    }

    // Fallback when running or plain-text output.
    let out_text = extract_output_text(output);
    let failed = status == ToolStatus::Error;
    let site = host_of(fallback_url);
    let title = input
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if !site.is_empty() {
                site.clone()
            } else {
                "Web archive".to_owned()
            }
        });
    let archive_id = out_text
        .as_deref()
        .and_then(|txt| {
            txt.split_whitespace()
                .find(|tok| tok.starts_with("arc_"))
                .map(|tok| tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '_'))
        })
        .unwrap_or("")
        .to_owned();

    ParsedArchive::Single(ArchiveSummary {
        archive_id,
        snapshot_id: None,
        url: fallback_url.to_owned(),
        site,
        title,
        status: if running {
            "capturing".to_owned()
        } else if failed {
            "failed".to_owned()
        } else {
            "ok".to_owned()
        },
        excerpt: if failed { None } else { out_text.clone() },
        error_reason: if failed { out_text } else { None },
        bytes: None,
        captured_at: None,
        engine: None,
        local_present: true,
        credentialed: false,
        later: input
            .get("later")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        word_count: None,
        formats: Vec::new(),
        snapshots: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// Visual sub-components
// ---------------------------------------------------------------------------

fn status_pill(t: &Tok, item: &ArchiveSummary, running: bool) -> El {
    let (label, fg, bg, border, icon) = if running || item.status == "capturing" {
        (
            "Capturing".to_owned(),
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
            Some(icons::loader_2(11.0, t.status_info_fg)),
        )
    } else if item.status == "needs_signin"
        || item
            .error_reason
            .as_deref()
            .is_some_and(|r| r.to_ascii_lowercase().contains("sign-in") || r.to_ascii_lowercase().contains("login"))
    {
        (
            "Needs sign-in".to_owned(),
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            Some(icons::lock(11.0, t.status_danger_fg)),
        )
    } else if item.status == "failed" {
        (
            "Failed".to_owned(),
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
            Some(icons::circle_alert(11.0, t.status_danger_fg)),
        )
    } else if item.status == "partial" {
        (
            "Partial".to_owned(),
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
            Some(icons::triangle_alert(11.0, t.status_warning_fg)),
        )
    } else if !item.local_present {
        let eng = item.engine.as_deref().unwrap_or("peer");
        (
            format!("◌ On {eng}"),
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
            None,
        )
    } else {
        (
            "● Offline".to_owned(),
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            None,
        )
    };

    let mut pill = row()
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .shrink();
    if let Some(ic) = icon {
        pill = pill.child(ic);
    }
    pill.child(text(label).font(text_11(500.0)).color(fg))
}

fn open_archive_tile(
    s: &mut State,
    session_id: String,
    archive_id: String,
    snapshot_id: Option<String>,
    title: String,
    url: String,
    tab: &str,
    tx: &mut Tx,
) {
    let key = if archive_id.is_empty() {
        format!("archive:{url}")
    } else {
        format!("archive:{archive_id}")
    };
    let props = json!({
        "archiveId": archive_id,
        "snapshotId": snapshot_id,
        "url": url,
        "tab": tab,
    });
    let _ = crate::panes::open_tile(
        s,
        TileKind::Archive,
        session_id,
        Some(key),
        title,
        props,
        Some(DropEdge::Right),
        tx,
    );
}

fn render_single_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    item: &ArchiveSummary,
    running: bool,
) -> El {
    let t = tok(cx);

    let tab_key = format!("web-archive/tab/{call_id}");
    let snap_key = format!("web-archive/snap/{call_id}");
    let later_key = format!("web-archive/later/{call_id}");
    let deleted_key = format!("web-archive/deleted/{call_id}");
    let copied_key = format!("web-archive/copied/{call_id}");
    let menu_key = format!("web-archive/menu/{call_id}");
    let reader_key = format!("web-archive/reader/{call_id}");
    let detail_key = format!("web-archive/detail/{call_id}");
    let rpc_err_key = format!("web-archive/err/{call_id}");

    if s.ui.is_open(&deleted_key) {
        return row()
            .key(format!("web-archive/deleted-row/{call_id}"))
            .w_full()
            .my(8.0)
            .px(14.0)
            .py(10.0)
            .items_center()
            .justify_between()
            .radius(12.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .child(icons::archive(14.0, t.fg_tertiary))
                    .child(
                        text(format!("Archive deleted · {}", item.title))
                            .font(text_xs())
                            .color(t.fg_tertiary),
                    ),
            );
    }

    let active_tab = s.ui.highlighted(&tab_key).unwrap_or("reader");
    let copied = s.ui.is_open(&copied_key);
    let menu_open = s.ui.is_open(&menu_key);
    let later_active = if s.ui.is_open(&later_key) {
        !item.later
    } else {
        item.later
    };

    // Merge fetched snapshots (from `WebArchiveGet`) if present
    let mut snapshots = item.snapshots.clone();
    if let Some(raw_detail) = s.ui.highlighted(&detail_key) {
        if let Ok(detail) = serde_json::from_str::<crate::wire::types::WebArchiveDetail>(raw_detail)
        {
            snapshots = detail
                .snapshots
                .into_iter()
                .map(|row| SnapshotOption {
                    id: row.id.clone(),
                    captured_at: Some(row.captured_at),
                    label: format_timestamp(row.captured_at),
                    status: row.status,
                    bytes: Some(row.bytes),
                })
                .collect();
        }
    }

    let selected_snap = s
        .ui
        .highlighted(&snap_key)
        .map(str::to_owned)
        .or_else(|| item.snapshot_id.clone())
        .or_else(|| snapshots.first().map(|sn| sn.id.clone()));

    let active_snap_meta = selected_snap
        .as_deref()
        .and_then(|sid| snapshots.iter().find(|sn| sn.id == sid));

    // Monogram site badge
    let initial = item
        .site
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "W".to_owned());
    let badge_bg = site_badge_color(&t, &item.site);
    let site_monogram = el()
        .w(28.0)
        .h(28.0)
        .radius(8.0)
        .fill(badge_bg.alpha(0.16))
        .border(1.0, badge_bg.alpha(0.4))
        .center()
        .shrink()
        .child(text(initial).font(text_xs_medium()).color(badge_bg));

    // Subtitle metadata: host · captured_at · size
    let mut sub_parts = Vec::new();
    if !item.site.is_empty() {
        sub_parts.push(item.site.clone());
    }
    if let Some(ts) = active_snap_meta.and_then(|sn| sn.captured_at).or(item.captured_at) {
        sub_parts.push(format_timestamp(ts));
    }
    if let Some(b) = active_snap_meta.and_then(|sn| sn.bytes).or(item.bytes) {
        sub_parts.push(format_bytes(b));
    }

    let mut header_chips = row().items_center().flex_wrap().gap(6.0).shrink();
    if item.credentialed {
        header_chips = header_chips.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(icons::lock(10.0, t.fg_secondary))
                .child(text("Signed in").font(text_11(500.0)).color(t.fg_secondary)),
        );
    }
    if later_active {
        header_chips = header_chips.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(999.0)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .child(icons::bookmark(10.0, t.status_info_fg))
                .child(text("Later").font(text_11(500.0)).color(t.status_info_fg)),
        );
    }
    header_chips = header_chips.child(status_pill(&t, item, running));

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(10.0)
        .px(14.0)
        .py(12.0)
        .child(
            row()
                .items_center()
                .gap(10.0)
                .min_w(0.0)
                .grow(1.0)
                .child(site_monogram)
                .child(
                    col()
                        .gap(2.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text(item.title.clone())
                                .font(text_serif_title())
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(
                            text(if sub_parts.is_empty() {
                                item.url.clone()
                            } else {
                                sub_parts.join(" · ")
                            })
                            .font(text_11_mono(400.0))
                            .color(t.fg_secondary)
                            .truncate()
                            .min_w(0.0),
                        ),
                ),
        )
        .child(header_chips);

    let mut card = col()
        .key(format!("web-archive/card/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .radius(12.0)
        .clip_soft(0.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(header);

    // Snapshot timestamp selector bar (shown when multiple snapshots exist, or button to load history)
    if snapshots.len() > 1 {
        let mut snap_row = row()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap(6.0)
            .px(14.0)
            .py(6.0)
            .fill(t.bg_layer_2.alpha(0.35))
            .child(
                row()
                    .items_center()
                    .gap(4.0)
                    .child(icons::clock(11.0, t.fg_tertiary))
                    .child(text("Snapshots:").font(text_11(500.0)).color(t.fg_secondary)),
            );
        for snap in &snapshots {
            let active = selected_snap.as_deref() == Some(snap.id.as_str());
            let sk = snap_key.clone();
            let sid = snap.id.clone();
            snap_row = snap_row.child(
                el().key(format!("web-archive/snap-pill/{call_id}/{}", snap.id))
                    .px(7.0)
                    .py(2.0)
                    .radius(6.0)
                    .fill(if active { t.background } else { t.bg_layer_2.alpha(0.5) })
                    .border(
                        1.0,
                        if active {
                            t.border_strong
                        } else {
                            t.border_subtle
                        },
                    )
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.background)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_highlighted(sk.clone(), sid.clone());
                        tx.instant();
                    })
                    .child(
                        text(snap.label.clone())
                            .font(text_11_mono(if active { 500.0 } else { 400.0 }))
                            .color(if active { t.fg_primary } else { t.fg_secondary }),
                    ),
            );
        }
        card = card
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(snap_row);
    } else if !item.archive_id.is_empty() && !running {
        let aid = item.archive_id.clone();
        let dk = detail_key.clone();
        let snap_label = active_snap_meta
            .map(|sn| sn.label.clone())
            .or_else(|| item.captured_at.map(format_timestamp))
            .unwrap_or_else(|| "Latest snapshot".to_owned());
        card = card
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(14.0)
                    .py(5.0)
                    .fill(t.bg_layer_2.alpha(0.25))
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(icons::clock(11.0, t.fg_tertiary))
                            .child(
                                text(format!("Snapshot · {snap_label}"))
                                    .font(text_11_mono(400.0))
                                    .color(t.fg_secondary),
                            ),
                    )
                    .child(
                        el().key(format!("web-archive/check-snaps/{call_id}"))
                            .px(6.0)
                            .py(2.0)
                            .radius(6.0)
                            .cursor(Cursor::Pointer)
                            .hover_fill(t.bg_layer_2)
                            .press_on_return()
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                let dk2 = dk.clone();
                                s.rpc.call::<methods::WebArchiveGet>(
                                    (aid.clone(), None),
                                    move |s, res, tx| {
                                        if let Ok(detail) = res {
                                            if let Ok(json_str) = serde_json::to_string(&detail) {
                                                s.ui.set_highlighted(dk2, json_str);
                                            }
                                        }
                                        tx.instant();
                                    },
                                );
                                tx.instant();
                            })
                            .child(
                                text("History")
                                    .font(text_11(500.0))
                                    .color(t.fg_secondary),
                            ),
                    ),
            );
    }

    // Failure or partial warning banner
    if let Some(reason) = &item.error_reason {
        let is_partial = item.status == "partial";
        card = card
            .child(el().w_full().h(1.0).fill(t.border_subtle))
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .px(14.0)
                    .py(8.0)
                    .fill(if is_partial {
                        t.status_warning_bg
                    } else {
                        t.status_danger_bg
                    })
                    .child(if is_partial {
                        icons::triangle_alert(13.0, t.status_warning_fg)
                    } else {
                        icons::circle_alert(13.0, t.status_danger_fg)
                    })
                    .child(
                        text(reason.clone())
                            .font(text_xs())
                            .color(if is_partial {
                                t.status_warning_fg
                            } else {
                                t.status_danger_fg
                            })
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
    }

    // Inline RPC error banner if an update/delete failed
    if let Some(rpc_err) = s.ui.highlighted(&rpc_err_key) {
        card = card.child(
            row()
                .w_full()
                .px(14.0)
                .py(6.0)
                .fill(t.status_danger_bg)
                .child(
                    text(rpc_err.to_owned())
                        .font(text_11(400.0))
                        .color(t.status_danger_fg)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    // Preview body according to active tab (`reader` | `page` | `shot`)
    card = card.child(el().w_full().h(1.0).fill(t.border_subtle));
    let fetched_reader = s.ui.highlighted(&reader_key);
    let preview_body = match active_tab {
        "page" => {
            let has_page = item.formats.is_empty()
                || item.formats.iter().any(|f| f == "page_html" || f == "html");
            col()
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(6.0)
                .fill(t.background)
                .child(
                    row()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(icons::file_text(13.0, t.fg_secondary))
                                .child(
                                    text(if has_page {
                                        "Single-file HTML snapshot captured"
                                    } else {
                                        "Single-file HTML snapshot unavailable"
                                    })
                                    .font(text_xs_medium())
                                    .color(t.fg_primary),
                                ),
                        )
                        .child(
                            text(
                                item.bytes
                                    .map(format_bytes)
                                    .unwrap_or_else(|| "Strict offline CSP".to_owned()),
                            )
                            .font(text_11_mono(400.0))
                            .color(t.fg_tertiary),
                        ),
                )
                .child(
                    text("Open the archive pane to browse the full sandboxed single-file HTML snapshot offline.")
                        .font(text_xs())
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                )
        }
        "shot" => {
            let has_shot = item.formats.is_empty()
                || item.formats.iter().any(|f| f == "shot" || f == "thumb" || f == "image");
            let shot_key = format!(
                "{}:{}",
                item.archive_id,
                selected_snap.as_deref().unwrap_or("latest")
            );
            let shot_st = get_shot_state(&shot_key);
            let mut shot_col = col()
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(8.0)
                .fill(t.background);

            if let Some(px) = shot_st.pixels {
                let aspect_h = shot_st
                    .dims
                    .map(|(w, h)| {
                        let ratio = (h as f32 / w.max(1) as f32).clamp(0.4, 1.2);
                        (360.0 * ratio).clamp(160.0, 320.0)
                    })
                    .unwrap_or(220.0);
                shot_col = shot_col.child(
                    el().key(format!("web-archive/shot-img/{call_id}"))
                        .w_full()
                        .h(aspect_h)
                        .radius(6.0)
                        .clip_rounded(6.0)
                        .border(1.0, t.border_subtle)
                        .pixels_fit(&px, SurfaceFit::Fit),
                );
            } else if shot_st.loading {
                shot_col = shot_col.child(
                    text("Loading screenshot…")
                        .font(text_xs())
                        .color(t.fg_tertiary),
                );
            } else {
                shot_col = shot_col.child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(icons::eye(13.0, t.fg_secondary))
                                .child(
                                    text(if let Some(err) = shot_st.error {
                                        err
                                    } else if has_shot {
                                        "Captured page screenshot ready".to_owned()
                                    } else {
                                        "No screenshot captured for this snapshot".to_owned()
                                    })
                                    .font(text_xs_medium())
                                    .color(t.fg_primary),
                                ),
                        )
                        .child(if has_shot && !item.archive_id.is_empty() && !running {
                            let sk = shot_key.clone();
                            let aid = item.archive_id.clone();
                            let snap = selected_snap.clone();
                            el().key(format!("web-archive/load-shot/{call_id}"))
                                .px(6.0)
                                .py(2.0)
                                .radius(6.0)
                                .cursor(Cursor::Pointer)
                                .hover_fill(t.bg_layer_2)
                                .press_on_return()
                                .on_press(move |s: &mut State, tx: &mut Tx| {
                                    fetch_archive_shot(s, sk.clone(), aid.clone(), snap.clone());
                                    tx.instant();
                                })
                                .child(
                                    text("Load screenshot")
                                        .font(text_11(500.0))
                                        .color(t.fg_accent),
                                )
                        } else {
                            el()
                        }),
                );
            }
            shot_col
        }
        _ => {
            let excerpt_text = fetched_reader
                .map(str::to_owned)
                .or_else(|| item.excerpt.clone());
            let read_mins = item
                .word_count
                .map(|w| (w / 220).max(1))
                .or_else(|| {
                    excerpt_text
                        .as_deref()
                        .map(|txt| (txt.split_whitespace().count() as u64 / 220).max(1))
                });
            let mut reader_col = col()
                .w_full()
                .px(14.0)
                .py(12.0)
                .gap(6.0)
                .fill(t.background);

            if let Some(excerpt) = excerpt_text {
                reader_col = reader_col.child(
                    col()
                        .w_full()
                        .max_h(168.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            text(excerpt)
                                .font(text_serif_body())
                                .color(t.fg_primary)
                                .w_full()
                                .wrap()
                                .selectable(true),
                        ),
                );
            } else {
                reader_col = reader_col.child(
                    text(if running {
                        "Extracting readable article text…"
                    } else {
                        "No reader excerpt in tool receipt."
                    })
                    .font(text_xs())
                    .color(t.fg_tertiary),
                );
            }

            let mut meta_bar = row().w_full().items_center().justify_between().gap(8.0);
            if let Some(mins) = read_mins {
                meta_bar = meta_bar.child(
                    text(format!("{mins} min read"))
                        .font(text_11(400.0))
                        .color(t.fg_tertiary),
                );
            }
            if fetched_reader.is_none() && !item.archive_id.is_empty() && !running {
                let aid = item.archive_id.clone();
                let snap = selected_snap.clone();
                let rk = reader_key.clone();
                meta_bar = meta_bar.child(
                    el().key(format!("web-archive/load-reader/{call_id}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(6.0)
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.bg_layer_2)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            let rk2 = rk.clone();
                            s.rpc.call::<methods::WebArchiveReadFormat>(
                                (aid.clone(), "reader_md".to_owned(), snap.clone()),
                                move |s, res, tx| {
                                    if let Ok(payload) = res {
                                        let trimmed: String =
                                            payload.data.chars().take(1200).collect();
                                        s.ui.set_highlighted(rk2, trimmed);
                                    }
                                    tx.instant();
                                },
                            );
                            tx.instant();
                        })
                        .child(
                            text("Load excerpt")
                                .font(text_11(500.0))
                                .color(t.fg_accent),
                        ),
                );
            }
            reader_col.child(meta_bar)
        }
    };
    card = card.child(preview_body);

    // Footer bar: segmented tabs (Reader | Page | Shot) + Open live + Open archive + `⋯` menu
    let mut seg = row()
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(8.0)
        .fill(t.bg_layer_2.alpha(0.65));
    for (tab_id, label) in [("reader", "Reader"), ("page", "Page"), ("shot", "Shot")] {
        let active = active_tab == tab_id;
        let tk = tab_key.clone();
        let aid_tab = item.archive_id.clone();
        let snap_tab = selected_snap.clone();
        seg = seg.child(
            el().key(format!("web-archive/tab-btn/{call_id}/{tab_id}"))
                .px(8.0)
                .py(3.0)
                .radius(6.0)
                .fill(if active { t.background } else { Color::TRANSPARENT })
                .cursor(Cursor::Pointer)
                .hover_fill(if active { t.background } else { t.bg_layer_2 })
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.set_highlighted(tk.clone(), tab_id);
                    if tab_id == "shot" && !aid_tab.is_empty() {
                        let sk = format!(
                            "{}:{}",
                            aid_tab,
                            snap_tab.as_deref().unwrap_or("latest")
                        );
                        fetch_archive_shot(s, sk, aid_tab.clone(), snap_tab.clone());
                    }
                    tx.instant();
                })
                .child(
                    text(label)
                        .font(text_11(if active { 500.0 } else { 400.0 }))
                        .color(if active { t.fg_primary } else { t.fg_secondary }),
                ),
        );
    }

    let mut right_actions = row().items_center().gap(6.0).shrink();
    if !item.url.is_empty() {
        let live_url = item.url.clone();
        right_actions = right_actions.child(
            button_with(
                cx,
                vec![
                    icons::external_link(11.0, t.foreground),
                    text("Open live").font(text_xs_medium()).color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("web-archive/live/{call_id}"))
                    .has_svg(true),
            )
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&live_url);
            }),
        );
    }

    // Open archive button -> TileKind::Archive
    {
        let sid = ctx.session_id.to_owned();
        let aid = item.archive_id.clone();
        let snap = selected_snap.clone();
        let title = item.title.clone();
        let url = item.url.clone();
        let tab = active_tab.to_owned();
        right_actions = right_actions.child(
            button_with(
                cx,
                vec![
                    icons::panel_right(11.0, t.foreground),
                    text("Open archive").font(text_xs_medium()).color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("web-archive/open/{call_id}"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                open_archive_tile(
                    s,
                    sid.clone(),
                    aid.clone(),
                    snap.clone(),
                    title.clone(),
                    url.clone(),
                    &tab,
                    tx,
                );
            }),
        );
    }

    // `⋯` overflow menu
    let mut menu_entries: Vec<DropdownEntry> = Vec::new();
    if !item.archive_id.is_empty() && !ctx.read_only {
        let aid = item.archive_id.clone();
        let lk = later_key.clone();
        let ek = rpc_err_key.clone();
        let next_later = !later_active;
        menu_entries.push(DropdownEntry::from(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/later"),
            if later_active {
                "Remove from Later"
            } else {
                "Save for later"
            },
            DropdownMenuItemProps::default().icon(icons::bookmark(13.0, t.fg_secondary)),
            move |s, tx| {
                s.ui.toggle(lk.clone());
                let ek2 = ek.clone();
                s.rpc.call::<methods::WebArchiveUpdate>(
                    (aid.clone(), Some(next_later), None, None, None, None, None),
                    move |s, res, tx| {
                        if let Err(e) = res {
                            s.ui.set_highlighted(ek2, e.to_string());
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            },
        )));
    }
    if !item.url.is_empty() {
        let copy_url = item.url.clone();
        let ck = copied_key.clone();
        menu_entries.push(DropdownEntry::from(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/copy"),
            if copied { "Copied link" } else { "Copy link" },
            DropdownMenuItemProps::default().icon(if copied {
                icons::check(13.0, t.status_success_fg)
            } else {
                icons::copy(13.0, t.fg_secondary)
            }),
            move |s, tx| {
                tx.copy(copy_url.clone());
                s.ui.set_open(ck.clone(), true);
                crate::session::schedule_copy_reset(s, ck.clone());
                tx.instant();
            },
        )));
    }
    if !item.archive_id.is_empty() && !ctx.read_only {
        let aid = item.archive_id.clone();
        let dk = deleted_key.clone();
        let ek = rpc_err_key.clone();
        menu_entries.push(DropdownEntry::Separator);
        menu_entries.push(DropdownEntry::from(dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/delete"),
            "Delete archive",
            DropdownMenuItemProps::default()
                .variant(DropdownItemVariant::Destructive)
                .icon(icons::trash_2(13.0, t.destructive)),
            move |s, tx| {
                let dk2 = dk.clone();
                let ek2 = ek.clone();
                s.rpc.call::<methods::WebArchiveDelete>(
                    (aid.clone(), None),
                    move |s, res, tx| {
                        match res {
                            Ok(_) => s.ui.set_open(dk2, true),
                            Err(e) => s.ui.set_highlighted(ek2, e.to_string()),
                        }
                        tx.instant();
                    },
                );
                tx.instant();
            },
        )));
    }
    let _ = dropdown_menu_separator;

    if !menu_entries.is_empty() {
        let trigger = button_with(
            cx,
            vec![icons::more_horizontal(14.0, t.fg_secondary)],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("{menu_key}/trigger"))
                .a11y_label("Archive actions"),
        );
        right_actions = right_actions.child(dropdown_menu_with(
            cx,
            &menu_key,
            menu_open,
            trigger,
            menu_entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End)
                .min_width(170.0),
        ));
    }

    let footer = row()
        .w_full()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(8.0)
        .px(14.0)
        .py(8.0)
        .fill(t.bg_layer_1)
        .child(seg)
        .child(right_actions);

    card.child(el().w_full().h(1.0).fill(t.border_subtle))
        .child(footer)
}

fn render_batch_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    items: &[ArchiveSummary],
    total: usize,
    succeeded: usize,
    running: bool,
) -> El {
    let t = tok(cx);
    let expand_key = format!("web-archive/batch/{call_id}");
    let expanded = !s.ui.is_open(&expand_key); // expanded by default

    let ek = expand_key.clone();
    let header = row()
        .key(format!("web-archive/batch-hdr/{call_id}"))
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(14.0)
        .py(10.0)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2.alpha(0.5))
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(ek.clone());
            tx.instant();
        })
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(if expanded {
                    icons::chevron_down(14.0, t.fg_secondary)
                } else {
                    icons::chevron_right(14.0, t.fg_secondary)
                })
                .child(icons::archive(14.0, t.fg_secondary))
                .child(
                    text(if running {
                        format!("Archiving {total} pages…")
                    } else {
                        format!("Archived {succeeded} of {total}")
                    })
                    .font(text_sm_medium())
                    .color(t.fg_primary),
                ),
        )
        .child(
            text(format!("{} items", items.len()))
                .font(text_11_mono(400.0))
                .color(t.fg_tertiary),
        );

    let mut card = col()
        .key(format!("web-archive/batch-card/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .radius(12.0)
        .clip_soft(0.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(header);

    if expanded {
        for (idx, it) in items.iter().enumerate() {
            let sid = ctx.session_id.to_owned();
            let aid = it.archive_id.clone();
            let snap = it.snapshot_id.clone();
            let title = it.title.clone();
            let url = it.url.clone();

            let item_row = row()
                .key(format!("web-archive/batch-item/{call_id}/{idx}"))
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .px(14.0)
                .py(8.0)
                .fill(t.background)
                .child(
                    col()
                        .gap(2.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text(it.title.clone())
                                .font(text_xs_medium())
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(
                            text(it.site.clone())
                                .font(text_11_mono(400.0))
                                .color(t.fg_secondary)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .shrink()
                        .child(status_pill(&t, it, running))
                        .child(
                            button_with(
                                cx,
                                "Open",
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                    .key(format!("web-archive/batch-open/{call_id}/{idx}")),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                open_archive_tile(
                                    s,
                                    sid.clone(),
                                    aid.clone(),
                                    snap.clone(),
                                    title.clone(),
                                    url.clone(),
                                    "reader",
                                    tx,
                                );
                            }),
                        ),
                );
            card = card
                .child(el().w_full().h(1.0).fill(t.border_subtle))
                .child(item_row);
        }
    }

    card
}

/// Renders a `WebArchiveCard` or `WebArchiveBatchCard` for an `archive_page` tool call.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return el().key(format!("web-archive/empty/{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    match parse_summary_from_tool(input, output, *status) {
        ParsedArchive::Single(summary) => {
            render_single_card(s, cx, ctx, call_id, &summary, running)
        }
        ParsedArchive::Batch {
            items,
            total,
            succeeded,
        } => render_batch_card(s, cx, ctx, call_id, &items, total, succeeded, running),
    }
}
