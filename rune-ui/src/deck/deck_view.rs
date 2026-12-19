//! `/decks/$id`, `/decks/$id/$`, `TileKind::Deck`, and `/frontpage` views
//! (`components/decks/DeckView.tsx`, `routes/decks_.$id.tsx`, `routes/decks_.$id.$.tsx`).
//!
//! Owned by lane `deck-view`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rune::{
    Align, Color, Cursor, Cx, El, GridTrack, Key, KeyEvent, ScrollSpec, Side, TextEdit, Tx, col,
    el, row, spacer, text,
};
use rune_kit::CodeEditor;

use crate::app::State;
use crate::deck::frontpage_settings::{self, FrontPageConfig};
use crate::deck::{bind_badge, card_body, frontpage_ask, frontpage_rpc, interval_picker, pin_dialog, store};
use crate::icons;
use crate::library::origin::origin_back_band;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::pickers::project_style::resolve_color_key;
use crate::panes::{PopoutTarget, TileKind, lib_popout};
use crate::sidebar::pinned_decks::DEFAULT_DECK_PIN_ICON;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{
    Tok, radius, text_base, text_lg, text_px, text_sm, text_xs, text_xs_mono, tok, weight,
};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownItemVariant,
    DropdownMenuItemProps, DropdownMenuProps, InputProps, PopoverProps, TextareaProps,
    button_with as ui_button_with, dropdown_menu_item, dropdown_menu_with, input_with,
    popover_with, textarea_with, tooltip,
};
use crate::wire::methods;
use crate::wire::types::{
    ArticleStatus, ArticleStatusBadge, DeckDetail, DeckMeshStatus, DeckSection, DeckSnapshot,
    DeckSourceStatus, DecksRuntimeState, FrontpageGetResult, FrontpageSearchResult,
    RecordStoryInput, RuntimeControlOp, RuntimeSummaryState, ScriptCheckResult, ScriptMode,
    ScriptStatus, SectionBindReport, SectionKind, SectionRevision, SourceHealthState,
    TasksDecision,
};

fn button_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    content: impl Into<ButtonContent>,
    props: ButtonProps,
) -> El {
    ui_button_with(cx, content, props.key(key))
}

fn btn_icon_label(icon: El, label: impl Into<String>) -> ButtonContent {
    ButtonContent::IconText {
        icon,
        text: label.into(),
    }
}

static REQ_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Generate a unique client request ID for `DeckInteract`.
pub fn new_request_id() -> String {
    let n = REQ_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("deck-req-{}-{n}", now_unix_ms())
}

/// Current wall-clock time in Unix milliseconds.
pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Push an informational toast into the app status notice queue.
pub fn push_toast_info(s: &mut State, message: impl Into<String>) {
    let now = now_unix_ms().max(0) as u64;
    let id = format!("deck-toast-{now}-{}", REQ_COUNTER.fetch_add(1, Ordering::Relaxed));
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id,
            kind: NoticeKind::Info,
            text: message.into(),
            detail: None,
            created_ms: now,
            expires_ms: Some(now + 2600),
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Format a cadence interval/cron pair into a short human label (`Every 5 min`, `Manual`, etc.).
pub fn format_cadence(interval_secs: Option<u64>, cron: Option<&str>) -> String {
    if let Some(c) = cron {
        let trimmed = c.trim();
        if !trimmed.is_empty() {
            return format!("Cron ({trimmed})");
        }
    }
    match interval_secs {
        None | Some(0) => "Manual".to_string(),
        Some(s) if s < 60 => format!("Every {s} s"),
        Some(s) if s % 86400 == 0 => {
            let d = s / 86400;
            if d == 1 {
                "Daily".to_string()
            } else {
                format!("Every {d} d")
            }
        }
        Some(s) if s % 3600 == 0 => format!("Every {} h", s / 3600),
        Some(s) if s % 60 == 0 => format!("Every {} min", s / 60),
        Some(s) => format!("Every {s} s"),
    }
}

/// Format a past Unix millisecond timestamp as relative age (`just now`, `4m ago`, `2h ago`, `3d ago`).
pub fn format_relative_ms(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return "—".to_string();
    }
    let delta_secs = ((now_unix_ms() - ts_ms) / 1000).max(0);
    if delta_secs < 10 {
        "just now".to_string()
    } else if delta_secs < 60 {
        format!("{delta_secs}s ago")
    } else if delta_secs < 3600 {
        format!("{}m ago", delta_secs / 60)
    } else if delta_secs < 86_400 {
        format!("{}h ago", delta_secs / 3600)
    } else {
        format!("{}d ago", delta_secs / 86_400)
    }
}

/// Parse an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS...Z`) into Unix seconds (best-effort UTC).
fn parse_iso_unix_secs(iso: &str) -> Option<i64> {
    let s = iso.trim();
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: i64 = s[5..7].parse().ok()?;
    let day: i64 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    // Howard Hinnant civil-from-days inverse
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Format an ISO 8601 timestamp as relative past age.
pub fn format_relative_iso(iso: &str) -> String {
    match parse_iso_unix_secs(iso) {
        Some(secs) => format_relative_ms(secs * 1000),
        None => iso.to_string(),
    }
}

/// Format an ISO 8601 future timestamp as a compact countdown (`in 45s`, `in 5m`, `due now`).
pub fn format_countdown_iso(iso: &str) -> Option<String> {
    let target = parse_iso_unix_secs(iso)?;
    let now = now_unix_ms() / 1000;
    let rem = target - now;
    if rem <= 0 {
        Some("due now".to_string())
    } else if rem < 60 {
        Some(format!("in {rem}s"))
    } else if rem < 3600 {
        Some(format!("in {}m", (rem + 30) / 60))
    } else {
        Some(format!("in {}h", (rem + 1800) / 3600))
    }
}

/// Per-deck view-layer UI state (editors, drawers, drafts, conflict state, history cache).
#[derive(Default)]
pub struct DeckPageUiState {
    pub editing_title: bool,
    pub title_draft: TextEdit,
    pub inspect_mode: bool,
    pub busy: bool,
    pub action_error: Option<String>,

    // Trust confirmation
    pub trust_confirm: bool,
    pub trust_busy: bool,
    pub trust_error: Option<String>,

    // Pending script approval
    pub pending_review_expanded: bool,
    pub pending_review_busy: Option<String>,
    pub pending_review_error: Option<String>,

    // Pending live tool approval
    pub approval_busy: Option<String>,
    pub approval_error: Option<String>,

    // Add section panel
    pub add_kind: Option<SectionKind>,
    pub add_title: TextEdit,
    pub add_col_span: u32,
    pub add_data_key: TextEdit,
    pub add_content: TextEdit,
    pub add_busy: bool,

    // Script editor drawer
    pub script_edit: TextEdit,
    pub script_synced_rev: Option<u64>,
    pub script_busy: bool,
    pub script_check_result: Option<ScriptCheckResult>,
    pub script_error: Option<String>,

    // Inline section editing + optimistic CAS conflict detection
    pub editing_section_id: Option<String>,
    pub section_title_draft: TextEdit,
    pub section_content_draft: TextEdit,
    pub section_col_span_draft: u32,
    pub section_data_key_draft: TextEdit,
    pub section_base_rev: u64,
    pub section_conflict: Option<String>,
    pub section_saving: bool,

    // Section revision history cache
    pub section_history: BTreeMap<String, Vec<SectionRevision>>,
    pub section_history_loading: Option<String>,

    // Archive purge confirmation
    pub confirm_purge_archived: bool,
    pub purging_archived: bool,

    // Deep-link aged-out banner dismissal
    pub aged_out_dismissed: Option<String>,

    // Optional snapshot pin cache
    pub pinned_snapshot: Option<DeckSnapshot>,
}

/// Complete view-layer state for all `deck-view` surfaces, stored on `DeckState::view`.
#[derive(Default)]
pub struct DeckViewUiState {
    // DecksList state
    pub list_search: TextEdit,
    pub list_creating: bool,
    pub list_error: Option<String>,
    pub list_renaming_id: Option<String>,
    pub list_rename_draft: TextEdit,
    pub list_pin_dialog_deck_id: Option<String>,
    pub list_deleting_id: Option<String>,

    // PinDialog state
    pub pin_loaded_deck_id: Option<String>,
    pub pin_icon: String,
    pub pin_color: Option<String>,
    pub pin_label: TextEdit,
    pub pin_search: TextEdit,
    pub pin_busy: bool,
    pub pin_error: Option<String>,

    // IntervalPicker state
    pub interval_custom: TextEdit,
    pub interval_busy: bool,
    pub interval_error: Option<String>,
    pub interval_loaded_key: Option<String>,

    // FrontPageSettingsPanel state
    pub fp_loaded_deck_id: Option<String>,
    pub fp_new_feed_url: TextEdit,
    pub fp_brief_draft: TextEdit,
    pub fp_brief_dirty: bool,
    pub fp_min_gap_draft: TextEdit,
    pub fp_max_per_edition_draft: TextEdit,
    pub fp_max_per_day_draft: TextEdit,
    pub fp_max_editions_per_day_draft: TextEdit,
    pub fp_limits_dirty: bool,
    pub fp_show_all_feeds: bool,
    pub fp_busy_feed_id: Option<String>,
    pub fp_adding_feed: bool,
    pub fp_saving_brief: bool,
    pub fp_saving_model: bool,
    pub fp_saving_limits: bool,
    pub fp_saving_cadence: bool,
    pub fp_writing_now: bool,
    pub fp_importing_opml: bool,
    pub fp_last_import_summary: Option<String>,
    pub fp_error: Option<String>,

    // Per-deck DeckView state
    pub per_deck: BTreeMap<String, DeckPageUiState>,

    // Standalone /frontpage state
    pub frontpage_search_edit: TextEdit,
    pub frontpage_ask_edit: TextEdit,
    pub frontpage_filter: Option<String>, // None = All, Some("unread"), Some("cited"), or feed name
    pub frontpage_search_results: Option<FrontpageSearchResult>,
    pub frontpage_search_loading: bool,
    pub frontpage_read_refs: BTreeSet<String>,
    pub frontpage_error: Option<String>,
}

/// Frozen seam: keyboard shortcuts for Deck views (Escape closes dialogs/drawers/inline edits).
pub fn on_key(s: &mut State, k: &KeyEvent, _tx: &mut Tx) -> bool {
    if k.key != Key::Escape {
        return false;
    }

    if s.deck.frontpage_settings_open {
        s.deck.frontpage_settings_open = false;
        s.ui.close("deck/frontpage-settings-modal");
        return true;
    }
    if let Some(pin_id) = s.deck.view.list_pin_dialog_deck_id.clone() {
        pin_dialog::close_for_deck(s, &pin_id);
        return true;
    }
    if s.deck.view.list_renaming_id.is_some() {
        s.deck.view.list_renaming_id = None;
        return true;
    }

    for (did, page) in s.deck.view.per_deck.iter_mut() {
        if page.editing_title {
            page.editing_title = false;
            return true;
        }
        if page.editing_section_id.is_some() {
            page.editing_section_id = None;
            page.section_conflict = None;
            return true;
        }
        if page.trust_confirm {
            page.trust_confirm = false;
            return true;
        }
        if let Some(entry) = s.deck.open.get_mut(did) {
            if entry.pin_dialog_open {
                entry.pin_dialog_open = false;
                return true;
            }
            if entry.add_section_open {
                entry.add_section_open = false;
                return true;
            }
            if entry.history_section_id.is_some() {
                entry.history_section_id = None;
                return true;
            }
            if entry.settings_open {
                entry.settings_open = false;
                return true;
            }
            if entry.script_drawer_open {
                entry.script_drawer_open = false;
                return true;
            }
            if entry.archive_drawer_open {
                entry.archive_drawer_open = false;
                return true;
            }
        }
    }
    false
}

fn reload_deck_detail(s: &mut State, deck_id: String) {
    let did_cb = deck_id.clone();
    s.rpc
        .call::<methods::DeckGet>((deck_id,), move |st, res, _tx| match res {
            Ok(detail) => {
                let entry = st.deck.open.entry(did_cb.clone()).or_default();
                entry.deck_id = did_cb.clone();
                entry.loading = false;
                entry.error = None;
                if let Some(ref frame) = detail.live_frame {
                    entry.live_data = Some(frame.data.clone());
                }
                entry.detail = Some(detail);
            }
            Err(err) => {
                if let Some(entry) = st.deck.open.get_mut(&did_cb) {
                    entry.loading = false;
                    entry.error = Some(err.to_string());
                }
            }
        });
}

fn runtime_summary_badge(t: &Tok, state: RuntimeSummaryState) -> (&'static str, Color, Color) {
    match state {
        RuntimeSummaryState::Live => ("Live", t.status_success_fg, t.status_success_fg.alpha(0.12)),
        RuntimeSummaryState::Paused => ("Paused", t.share_amber, t.share_amber.alpha(0.12)),
        RuntimeSummaryState::Error => ("Error", t.status_danger_fg, t.status_danger_fg.alpha(0.12)),
        RuntimeSummaryState::PendingReview => ("Pending review", t.share_amber, t.share_amber.alpha(0.12)),
        RuntimeSummaryState::Idle => ("Scheduled", t.fg_accent, t.fg_accent.alpha(0.12)),
        RuntimeSummaryState::Stopped => ("Stopped", t.fg_tertiary, t.bg_layer_2),
    }
}

fn source_health_meta(t: &Tok, health: SourceHealthState) -> (&'static str, Color) {
    match health {
        SourceHealthState::Live => ("Live", t.status_success_fg),
        SourceHealthState::Stale => ("Stale", t.share_amber),
        SourceHealthState::Replaying => ("Replaying", t.fg_accent),
        SourceHealthState::Offline => ("Offline", t.status_danger_fg),
    }
}

fn trigger_op_symbol(op: crate::wire::types::TriggerOp) -> &'static str {
    use crate::wire::types::TriggerOp;
    match op {
        TriggerOp::Gt => ">",
        TriggerOp::Gte => ">=",
        TriggerOp::Lt => "<",
        TriggerOp::Lte => "<=",
        TriggerOp::Eq => "==",
        TriggerOp::Ne => "!=",
    }
}

fn section_kind_label(kind: SectionKind) -> &'static str {
    match kind {
        SectionKind::JsonRender => "Live Card (JSON)",
        SectionKind::Note => "Markdown Note",
        SectionKind::Html => "Sandboxed HTML",
        SectionKind::Openui => "Interactive (OpenUI)",
        SectionKind::Model3d => "3D Visualization",
    }
}

fn short_id(id: &str) -> String {
    if id.len() > 14 {
        format!("{}…", &id[..12])
    } else {
        id.to_string()
    }
}

fn view_mesh_bar(s: &State, cx: &mut Cx<State>, deck_id: &str, mesh: &DeckMeshStatus) -> El {
    let t = tok(cx);
    let pop_key = format!("deck/mesh-home-pop/{deck_id}");
    let pop_open = s.ui.is_open(&pop_key);

    let home_trigger = row()
        .key(format!("{pop_key}/trigger"))
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_3)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(icons::server(11.0, t.fg_secondary))
        .child(
            text(format!("Home: {}", short_id(&mesh.home_engine_id)))
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(
            text(format!("e{}", mesh.home_epoch))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let hid_copy = mesh.home_engine_id.clone();
    let home_pop_content = col()
        .w_full()
        .gap(8.0)
        .child(
            text("Mesh Home Engine")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            col()
                .gap(4.0)
                .child(
                    text(format!("Home engine: {}", mesh.home_engine_id))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                )
                .child(
                    text(format!("Local engine: {}", mesh.local_engine_id))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                )
                .child(
                    text(format!("Home epoch: {}", mesh.home_epoch))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            button_with(
                cx,
                format!("{pop_key}/copy"),
                btn_icon_label(icons::copy(11.0, t.fg_secondary), "Copy engine ID"),
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                tx.copy(hid_copy.clone());
                push_toast_info(st, "Copied home engine ID");
            }),
        );

    let home_popover = popover_with(
        cx,
        &pop_key,
        pop_open,
        home_trigger,
        home_pop_content,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .width(Some(280.0))
            .padding(12.0),
    );

    let mut bar = row()
        .key(format!("deck/mesh-bar/{deck_id}"))
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(16.0)
        .py(7.0)
        .fill(t.bg_layer_1.alpha(0.75))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(home_popover);

    if !mesh.is_home {
        bar = bar.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.fg_accent.alpha(0.12))
                .child(icons::eye(11.0, t.fg_accent))
                .child(
                    text("Viewer (read-only)")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_accent),
                ),
        );
    }

    if !mesh.home_online {
        bar = bar.child(
            row()
                .items_center()
                .gap(4.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.status_danger_fg.alpha(0.12))
                .border(1.0, t.status_danger_fg.alpha(0.30))
                .child(icons::wifi_off(11.0, t.status_danger_fg))
                .child(
                    text("Home engine offline")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                ),
        );
    }

    if let Some(ref reason) = mesh.execution_paused_reason {
        if !reason.is_empty() {
            bar = bar.child(
                text(format!("Paused: {reason}"))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.share_amber),
            );
        }
    }

    for src in &mesh.sources {
        bar = bar.child(mesh_source_chip(cx, deck_id, src));
    }

    bar
}

fn mesh_source_chip(cx: &Cx<State>, deck_id: &str, src: &DeckSourceStatus) -> El {
    let t = tok(cx);
    let (hlabel, hcolor) = source_health_meta(t, src.health);
    let mut detail = format!("{} — {}", src.label, hlabel);
    if let Some(lag) = src.lag_ms {
        detail.push_str(&format!(" · lag {} ms", lag));
    }
    if src.spool_depth > 0 {
        detail.push_str(&format!(" · spool {}", src.spool_depth));
    }
    if src.dropped_count > 0 {
        detail.push_str(&format!(" · dropped {}", src.dropped_count));
    }
    if let Some(ref err) = src.last_error {
        detail.push_str(&format!(" · {err}"));
    }

    let chip = row()
        .key(format!("deck/mesh-src/{deck_id}/{}", src.source_id))
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(hcolor.alpha(0.10))
        .border(1.0, hcolor.alpha(0.28))
        .child(el().w(5.5).h(5.5).radius(radius::FULL).fill(hcolor))
        .child(
            text(src.label.clone())
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.fg_primary),
        )
        .child(
            text(hlabel)
                .font(text_px(10.0, 13.0, weight::NORMAL))
                .color(hcolor),
        );

    tooltip(chip, detail)
}

fn view_pending_script_banner(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    detail: &DeckDetail,
    page: &DeckPageUiState,
    is_viewer: bool,
) -> Option<El> {
    let pending = detail.pending_script.as_ref()?;
    if pending.status != ScriptStatus::PendingReview {
        return None;
    }

    let t = tok(cx);
    let busy = page.pending_review_busy.is_some();
    let superseded = detail
        .active_script
        .as_ref()
        .is_some_and(|a| a.rev > pending.rev);

    let mut card = col()
        .key(format!("deck/pending-script/{deck_id}/{}", pending.rev))
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.share_amber.alpha(0.08))
        .border(1.0, t.share_amber.alpha(0.35));

    let mode_str = match pending.mode {
        ScriptMode::Oneshot => "oneshot",
        ScriptMode::Streaming => "streaming",
        ScriptMode::Hybrid => "hybrid",
    };

    let mut top = row()
        .w_full()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .child(icons::shield_alert(16.0, t.share_amber))
        .child(
            text(format!("Script revision {} awaits your review", pending.rev))
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            text(format!("mode: {mode_str}"))
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.bg_layer_2),
        )
        .child(
            text(format_cadence(
                pending.interval_secs,
                pending.schedule_cron.as_deref(),
            ))
            .font(text_px(10.5, 13.0, weight::MEDIUM))
            .color(t.fg_secondary)
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(t.bg_layer_2),
        )
        .child(
            text(format!("sha256:{}", &pending.revision_sha256[..pending.revision_sha256.len().min(10)]))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let did_tog = deck_id.to_string();
    top = top.child(spacer()).child(
        button_with(
            cx,
            format!("deck/pending-expand/{deck_id}"),
            btn_icon_label(
                if page.pending_review_expanded {
                    icons::chevron_up(12.0, t.fg_secondary)
                } else {
                    icons::chevron_down(12.0, t.fg_secondary)
                },
                if page.pending_review_expanded {
                    "Hide diff & code"
                } else {
                    "Inspect code & actions"
                },
            ),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_tog.clone()).or_default();
            p.pending_review_expanded = !p.pending_review_expanded;
        }),
    );

    card = card.child(top);

    if !pending.change_summary.trim().is_empty() {
        card = card.child(
            text(format!(
                "Proposed by {}: {}",
                pending.proposed_by, pending.change_summary
            ))
            .font(text_xs(weight::NORMAL))
            .color(t.fg_secondary)
            .wrap(),
        );
    }

    if superseded {
        card = card.child(
            text("Warning: a newer script revision is already active on this Deck.")
                .font(text_xs(weight::MEDIUM))
                .color(t.share_amber)
                .wrap(),
        );
    }

    if page.pending_review_expanded {
        let mut details = col()
            .w_full()
            .gap(8.0)
            .padding(10.0)
            .radius(radius::MD)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle);

        if !pending.declared_actions.is_empty() {
            let mut acts = row().w_full().flex_wrap().gap(5.0);
            for a in &pending.declared_actions {
                acts = acts.child(
                    text(format!("action: {}", a.name))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_primary)
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2),
                );
            }
            details = details.child(acts);
        }

        if !pending.triggers.is_empty() {
            let mut trigs = col().w_full().gap(4.0);
            for tr in &pending.triggers {
                trigs = trigs.child(
                    text(format!(
                        "trigger {}: {} {} {:?} -> routine {}",
                        tr.id,
                        tr.metric,
                        trigger_op_symbol(tr.op),
                        tr.threshold,
                        tr.routine
                    ))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
                );
            }
            details = details.child(trigs);
        }

        details = details.child(
            col()
                .w_full()
                .max_h(220.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .scroll(ScrollSpec::default())
                .child(
                    text(pending.code.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                ),
        );

        card = card.child(details);
    }

    if let Some(ref err) = page.pending_review_error {
        card = card.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    if !is_viewer {
        let rev = pending.rev;
        let digest = pending.revision_sha256.clone();

        let did_as = deck_id.to_string();
        let dig_as = digest.clone();
        let approve_start_btn = button_with(
            cx,
            format!("deck/pending-approve-start/{deck_id}"),
            btn_icon_label(
                icons::play(12.0, t.primary_foreground),
                if page.pending_review_busy.as_deref() == Some("approve_start") {
                    "Approving…"
                } else {
                    "Approve & start collecting"
                },
            ),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_as.clone()).or_default();
            p.pending_review_busy = Some("approve_start".to_string());
            p.pending_review_error = None;
            let did_cb = did_as.clone();
            st.rpc.call::<methods::DeckScriptApprove>(
                (did_as.clone(), rev, dig_as.clone()),
                move |st2, res, _tx2| match res {
                    Ok(_) => {
                        let did_st = did_cb.clone();
                        st2.rpc.call::<methods::DeckRuntimeControl>(
                            (did_cb.clone(), RuntimeControlOp::Start),
                            move |st3, res2, _tx3| {
                                let p3 = st3.deck.view.per_deck.entry(did_st.clone()).or_default();
                                p3.pending_review_busy = None;
                                if let Err(e) = res2 {
                                    p3.pending_review_error = Some(e.to_string());
                                }
                                reload_deck_detail(st3, did_st);
                            },
                        );
                    }
                    Err(e) => {
                        let p2 = st2.deck.view.per_deck.entry(did_cb).or_default();
                        p2.pending_review_busy = None;
                        p2.pending_review_error = Some(e.to_string());
                    }
                },
            );
        });

        let did_a = deck_id.to_string();
        let dig_a = digest.clone();
        let approve_btn = button_with(
            cx,
            format!("deck/pending-approve/{deck_id}"),
            ButtonContent::from("Approve without starting"),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_a.clone()).or_default();
            p.pending_review_busy = Some("approve".to_string());
            p.pending_review_error = None;
            let did_cb = did_a.clone();
            st.rpc.call::<methods::DeckScriptApprove>(
                (did_a.clone(), rev, dig_a.clone()),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.pending_review_busy = None;
                    match res {
                        Ok(_) => reload_deck_detail(st2, did_cb),
                        Err(e) => p2.pending_review_error = Some(e.to_string()),
                    }
                },
            );
        });

        let did_r = deck_id.to_string();
        let reject_btn = button_with(
            cx,
            format!("deck/pending-reject/{deck_id}"),
            ButtonContent::from("Reject revision"),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs).disabled(busy),
        )
        .color(t.status_danger_fg)
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_r.clone()).or_default();
            p.pending_review_busy = Some("reject".to_string());
            p.pending_review_error = None;
            let did_cb = did_r.clone();
            st.rpc.call::<methods::DeckScriptReject>(
                (did_r.clone(), rev, Some("Rejected in Deck review".to_string())),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.pending_review_busy = None;
                    match res {
                        Ok(_) => reload_deck_detail(st2, did_cb),
                        Err(e) => p2.pending_review_error = Some(e.to_string()),
                    }
                },
            );
        });

        card = card.child(
            row()
                .w_full()
                .items_center()
                .flex_wrap()
                .gap(8.0)
                .child(approve_start_btn)
                .child(approve_btn)
                .child(reject_btn),
        );
    }

    let _ = s;
    Some(card)
}

fn view_pending_approval_banner(
    cx: &mut Cx<State>,
    deck_id: &str,
    detail: &DeckDetail,
    page: &DeckPageUiState,
    is_viewer: bool,
) -> Option<El> {
    let ap = detail.runtime.pending_approval.as_ref()?;
    let t = tok(cx);
    let busy = page.approval_busy.is_some();
    let args_pretty = serde_json::to_string_pretty(&ap.args).unwrap_or_else(|_| "{}".to_string());

    let mut card = col()
        .key(format!("deck/tool-approval/{deck_id}/{}", ap.approval_id))
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.share_amber.alpha(0.10))
        .border(1.0, t.share_amber.alpha(0.35))
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::alert_triangle(15.0, t.share_amber))
                .child(
                    text(format!("Runtime paused for tool approval: {}", ap.tool))
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(format!("{:?}", ap.risk))
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber)
                        .px(6.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.share_amber.alpha(0.15)),
                ),
        )
        .child(
            col()
                .w_full()
                .max_h(120.0)
                .min_h(0.0)
                .padding(8.0)
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec::default())
                .child(
                    text(args_pretty)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        );

    if let Some(ref err) = page.approval_error {
        card = card.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    if !is_viewer {
        let did_allow = deck_id.to_string();
        let aid_allow = ap.approval_id.clone();
        let allow_btn = button_with(
            cx,
            format!("deck/approval-allow/{deck_id}"),
            btn_icon_label(icons::check(12.0, t.primary_foreground), "Allow"),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_allow.clone()).or_default();
            p.approval_busy = Some("allow".to_string());
            p.approval_error = None;
            let did_cb = did_allow.clone();
            st.rpc.call::<methods::ResolveApproval>(
                (aid_allow.clone(), TasksDecision::Allow),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.approval_busy = None;
                    match res {
                        Ok(_) => reload_deck_detail(st2, did_cb),
                        Err(e) => p2.approval_error = Some(e.to_string()),
                    }
                },
            );
        });

        let did_deny = deck_id.to_string();
        let aid_deny = ap.approval_id.clone();
        let deny_btn = button_with(
            cx,
            format!("deck/approval-deny/{deck_id}"),
            btn_icon_label(icons::x(12.0, t.status_danger_fg), "Deny"),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
        )
        .color(t.status_danger_fg)
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_deny.clone()).or_default();
            p.approval_busy = Some("deny".to_string());
            p.approval_error = None;
            let did_cb = did_deny.clone();
            st.rpc.call::<methods::ResolveApproval>(
                (aid_deny.clone(), TasksDecision::Deny),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.approval_busy = None;
                    match res {
                        Ok(_) => reload_deck_detail(st2, did_cb),
                        Err(e) => p2.approval_error = Some(e.to_string()),
                    }
                },
            );
        });

        card = card.child(row().items_center().gap(8.0).child(allow_btn).child(deny_btn));
    }

    Some(card)
}

fn view_script_drawer(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    detail: &DeckDetail,
    page: &DeckPageUiState,
    is_viewer: bool,
) -> El {
    let t = tok(cx);
    let busy = page.script_busy;
    let active_rev = detail.active_script.as_ref().map(|sc| sc.rev);
    let mode_label = detail
        .active_script
        .as_ref()
        .or(detail.pending_script.as_ref())
        .map(|sc| match sc.mode {
            ScriptMode::Oneshot => "Oneshot",
            ScriptMode::Streaming => "Streaming",
            ScriptMode::Hybrid => "Hybrid",
        })
        .unwrap_or("None");

    let mut drawer = col()
        .key(format!("deck/script-drawer/{deck_id}"))
        .w_full()
        .gap(12.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    // Header
    let did_close = deck_id.to_string();
    drawer = drawer.child(
        row()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap(8.0)
            .child(icons::code_2(15.0, t.fg_primary))
            .child(
                text("Script & Runtime Inspector")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text(format!(
                    "rev {} · {} · epoch {} · failures {}",
                    active_rev
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "—".to_string()),
                    mode_label,
                    detail.runtime.run_epoch,
                    detail.runtime.consecutive_failures,
                ))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary),
            )
            .child(spacer())
            .child(
                button_with(
                    cx,
                    format!("deck/script-close/{deck_id}"),
                    ButtonContent::Icon(icons::x(13.0, t.fg_secondary)),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(entry) = st.deck.open.get_mut(&did_close) {
                        entry.script_drawer_open = false;
                    }
                }),
            ),
    );

    // CodeEditor bound to page.script_edit
    let did_edit = deck_id.to_string();
    let kit = crate::theme_kit::kit(cx);
    let editor_el = CodeEditor::new(&page.script_edit)
        .key(format!("deck/script-editor/{deck_id}"))
        .language("python")
        .read_only(is_viewer)
        .highlight_active_line(true)
        .highlight_matching_brackets(true)
        .indent_with_tab(true)
        .auto_indent(true)
        .placeholder("# Python deck script: define on_step() / on_action(action, args)")
        .on_edit_opt(move |st: &mut State| {
            Some(&mut st.deck.view.per_deck.entry(did_edit.clone()).or_default().script_edit)
        })
        .build(&kit);

    drawer = drawer.child(
        col()
            .w_full()
            .h(260.0)
            .min_h(0.0)
            .radius(radius::MD)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle)
            .scroll(ScrollSpec::default())
            .child(editor_el),
    );

    // Action toolbar: Check, Propose, Run now
    if !is_viewer {
        let did_chk = deck_id.to_string();
        let check_btn = button_with(
            cx,
            format!("deck/script-check/{deck_id}"),
            btn_icon_label(
                icons::check_circle_2(12.0, t.fg_secondary),
                if busy { "Checking…" } else { "Check" },
            ),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let code = st
                .deck
                .view
                .per_deck
                .entry(did_chk.clone())
                .or_default()
                .script_edit
                .text
                .clone();
            let p = st.deck.view.per_deck.entry(did_chk.clone()).or_default();
            p.script_busy = true;
            p.script_error = None;
            let did_cb = did_chk.clone();
            st.rpc.call::<methods::DeckScriptCheck>(
                (did_chk.clone(), code),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.script_busy = false;
                    match res {
                        Ok(check) => {
                            let summary = if check.ok {
                                format!(
                                    "Check passed ({} sections bound)",
                                    check.bind_report.len()
                                )
                            } else {
                                check
                                    .exception
                                    .clone()
                                    .unwrap_or_else(|| format!("{} type errors", check.type_errors.len()))
                            };
                            if let Some(entry) = st2.deck.open.get_mut(&did_cb) {
                                entry.script_check_output = Some(summary);
                            }
                            p2.script_check_result = Some(check);
                        }
                        Err(e) => p2.script_error = Some(e.to_string()),
                    }
                },
            );
        });

        let did_prop = deck_id.to_string();
        let cur_mode = detail
            .active_script
            .as_ref()
            .or(detail.pending_script.as_ref())
            .map(|sc| sc.mode)
            .unwrap_or(ScriptMode::Oneshot);
        let cur_interval = detail.runtime_summary.interval_secs;
        let cur_cron = detail.runtime_summary.cron.clone();

        let propose_btn = button_with(
            cx,
            format!("deck/script-propose/{deck_id}"),
            btn_icon_label(icons::sparkles(12.0, t.primary_foreground), "Propose"),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(busy),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let code = st
                .deck
                .view
                .per_deck
                .entry(did_prop.clone())
                .or_default()
                .script_edit
                .text
                .clone();
            let p = st.deck.view.per_deck.entry(did_prop.clone()).or_default();
            p.script_busy = true;
            p.script_error = None;
            let did_cb = did_prop.clone();
            st.rpc.call::<methods::DeckScriptPropose>(
                (
                    did_prop.clone(),
                    code,
                    Vec::new(),
                    cur_mode,
                    cur_interval,
                    cur_cron.clone(),
                    Some("Edited in Deck script inspector".to_string()),
                    None,
                ),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.script_busy = false;
                    match res {
                        Ok(_) => {
                            push_toast_info(st2, "Proposed new script revision");
                            reload_deck_detail(st2, did_cb);
                        }
                        Err(e) => p2.script_error = Some(e.to_string()),
                    }
                },
            );
        });

        let did_run = deck_id.to_string();
        let has_active = detail.active_script.is_some();
        let run_btn = button_with(
            cx,
            format!("deck/script-run/{deck_id}"),
            btn_icon_label(icons::play(12.0, t.fg_secondary), "Run"),
            ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                .disabled(busy || !has_active),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_run.clone()).or_default();
            p.script_busy = true;
            p.script_error = None;
            let did_cb = did_run.clone();
            st.rpc.call::<methods::DeckRuntimeControl>(
                (did_run.clone(), RuntimeControlOp::RunOnce),
                move |st2, res, _tx2| {
                    let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                    p2.script_busy = false;
                    match res {
                        Ok(_) => reload_deck_detail(st2, did_cb),
                        Err(e) => p2.script_error = Some(e.to_string()),
                    }
                },
            );
        });

        drawer = drawer.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(check_btn)
                .child(propose_btn)
                .child(run_btn),
        );
    }

    if let Some(ref err) = page.script_error {
        drawer = drawer.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    if let Some(ref check) = page.script_check_result {
        let mut res_box = col()
            .w_full()
            .gap(6.0)
            .padding(10.0)
            .radius(radius::MD)
            .fill(if check.ok {
                t.status_success_fg.alpha(0.08)
            } else {
                t.status_danger_fg.alpha(0.08)
            })
            .border(
                1.0,
                if check.ok {
                    t.status_success_fg.alpha(0.30)
                } else {
                    t.status_danger_fg.alpha(0.30)
                },
            )
            .child(
                text(if check.ok {
                    format!(
                        "Dry-run check passed · {} sections checked",
                        check.bind_report.len()
                    )
                } else {
                    "Dry-run check found issues".to_string()
                })
                .font(text_xs(weight::SEMIBOLD))
                .color(if check.ok { t.status_success_fg } else { t.status_danger_fg }),
            );

        if let Some(ref ex) = check.exception {
            res_box = res_box.child(
                text(ex.clone())
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            );
        }
        for (i, te) in check.type_errors.iter().enumerate() {
            let loc = match (te.line, te.column) {
                (Some(l), Some(c)) => format!("L{l}:{c} "),
                (Some(l), None) => format!("L{l} "),
                _ => String::new(),
            };
            res_box = res_box.child(
                text(format!("{loc}{}", te.message))
                    .key(format!("deck/script-te/{deck_id}/{i}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            );
        }
        drawer = drawer.child(res_box);
    }

    // Machine-local trust audit trail
    if !detail.trust_audit.is_empty() {
        let mut audit = col()
            .w_full()
            .gap(4.0)
            .pt(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                text("Trust audit trail (local machine)")
                    .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                    .color(t.fg_secondary),
            );
        for ev in detail.trust_audit.iter().take(6) {
            audit = audit.child(
                row()
                    .key(format!("deck/trust-audit/{deck_id}/{}", ev.id))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(format!(
                            "{} by {}{}",
                            ev.event,
                            ev.actor,
                            ev.rev
                                .map(|r| format!(" (rev {r})"))
                                .unwrap_or_default()
                        ))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                    )
                    .child(
                        text(format_relative_iso(&ev.created_at))
                            .font(text_px(10.5, 13.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        }
        drawer = drawer.child(audit);
    }

    let _ = s;
    drawer
}

fn view_archive_drawer(
    cx: &mut Cx<State>,
    deck_id: &str,
    archived: &[DeckSection],
    page: &DeckPageUiState,
    is_viewer: bool,
) -> El {
    let t = tok(cx);
    let did_close = deck_id.to_string();
    let mut header = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icons::archive(14.0, t.fg_secondary))
        .child(
            text(format!("Archived sections ({})", archived.len()))
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(spacer());

    if !is_viewer && !archived.is_empty() {
        if page.confirm_purge_archived {
            let did_purge = deck_id.to_string();
            let did_cancel = deck_id.to_string();
            header = header
                .child(
                    text("Permanently delete all?")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.status_danger_fg),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/archive-purge-confirm/{deck_id}"),
                        ButtonContent::from(if page.purging_archived {
                            "Purging…"
                        } else {
                            "Confirm purge"
                        }),
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                            .disabled(page.purging_archived),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let p = st.deck.view.per_deck.entry(did_purge.clone()).or_default();
                        p.purging_archived = true;
                        let did_cb = did_purge.clone();
                        st.rpc.call::<methods::DeckArchivedPurge>(
                            (did_purge.clone(),),
                            move |st2, res, _tx2| {
                                let p2 =
                                    st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                                p2.purging_archived = false;
                                p2.confirm_purge_archived = false;
                                if res.is_ok() {
                                    reload_deck_detail(st2, did_cb);
                                }
                            },
                        );
                    }),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/archive-purge-cancel/{deck_id}"),
                        ButtonContent::from("Cancel"),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let p = st.deck.view.per_deck.entry(did_cancel.clone()).or_default();
                        p.confirm_purge_archived = false;
                    }),
                );
        } else {
            let did_ask = deck_id.to_string();
            header = header.child(
                button_with(
                    cx,
                    format!("deck/archive-purge/{deck_id}"),
                    btn_icon_label(icons::trash_2(12.0, t.status_danger_fg), "Purge all"),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                )
                .color(t.status_danger_fg)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    let p = st.deck.view.per_deck.entry(did_ask.clone()).or_default();
                    p.confirm_purge_archived = true;
                }),
            );
        }
    }

    header = header.child(
        button_with(
            cx,
            format!("deck/archive-close/{deck_id}"),
            ButtonContent::Icon(icons::x(12.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            if let Some(entry) = st.deck.open.get_mut(&did_close) {
                entry.archive_drawer_open = false;
            }
        }),
    );

    let mut list = col().w_full().gap(6.0);
    for sec in archived {
        let did_res = deck_id.to_string();
        let sid_res = sec.id.clone();
        let rev_res = sec.rev;

        let did_del = deck_id.to_string();
        let sid_del = sec.id.clone();

        let mut item = row()
            .key(format!("deck/archived-item/{deck_id}/{}", sec.id))
            .w_full()
            .items_center()
            .gap(8.0)
            .px(10.0)
            .py(7.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle)
            .child(
                text(if sec.title.trim().is_empty() {
                    sec.alias.clone()
                } else {
                    sec.title.clone()
                })
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
            )
            .child(
                text(format!("{} · rev {}", section_kind_label(sec.kind), sec.rev))
                    .font(text_px(10.5, 13.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );

        if !is_viewer {
            item = item
                .child(
                    button_with(
                        cx,
                        format!("deck/archived-restore/{deck_id}/{}", sec.id),
                        btn_icon_label(
                            icons::archive_restore(12.0, t.fg_secondary),
                            "Restore",
                        ),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let did_cb = did_res.clone();
                        st.rpc.call::<methods::DeckSectionArchive>(
                            (did_res.clone(), sid_res.clone(), false, Some(rev_res)),
                            move |st2, res, _tx2| {
                                if res.is_ok() {
                                    reload_deck_detail(st2, did_cb);
                                }
                            },
                        );
                    }),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/archived-del/{deck_id}/{}", sec.id),
                        ButtonContent::Icon(icons::trash_2(12.0, t.status_danger_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let did_cb = did_del.clone();
                        st.rpc.call::<methods::DeckSectionDelete>(
                            (did_del.clone(), sid_del.clone()),
                            move |st2, res, _tx2| {
                                if res.is_ok() {
                                    reload_deck_detail(st2, did_cb);
                                }
                            },
                        );
                    }),
                );
        }

        list = list.child(item);
    }

    col()
        .key(format!("deck/archive-drawer/{deck_id}"))
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header)
        .child(list)
}

fn view_history_drawer(
    cx: &mut Cx<State>,
    deck_id: &str,
    section_id: &str,
    page: &DeckPageUiState,
    is_viewer: bool,
) -> El {
    let t = tok(cx);
    let loading = page.section_history_loading.as_deref() == Some(section_id);
    let revs = page.section_history.get(section_id);
    let did_close = deck_id.to_string();

    let mut box_el = col()
        .key(format!("deck/history-drawer/{deck_id}/{section_id}"))
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(icons::history(14.0, t.fg_primary))
                        .child(
                            text(format!("Revision history ({section_id})"))
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/history-close/{deck_id}"),
                        ButtonContent::Icon(icons::x(12.0, t.fg_secondary)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if let Some(entry) = st.deck.open.get_mut(&did_close) {
                            entry.history_section_id = None;
                        }
                    }),
                ),
        );

    if loading {
        box_el = box_el.child(
            text("Loading revision history…")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else if let Some(list) = revs {
        if list.is_empty() {
            box_el = box_el.child(
                text("No recorded revisions yet.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        } else {
            let mut rev_col = col().w_full().gap(6.0);
            for rev in list.iter().rev().take(12) {
                let did_rest = deck_id.to_string();
                let sid_rest = section_id.to_string();
                let title_rest = rev.title.clone();
                let content_rest = rev.content.clone();
                let rev_num = rev.rev;

                let mut row_el = row()
                    .key(format!("deck/hist-rev/{deck_id}/{section_id}/{}", rev.rev))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(10.0)
                    .py(7.0)
                    .radius(radius::SM)
                    .fill(t.bg_page)
                    .border(1.0, t.border_subtle)
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(format!(
                                    "rev {} · {} · {}",
                                    rev.rev,
                                    rev.by,
                                    format_relative_ms(rev.at)
                                ))
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                            )
                            .child(
                                text(if rev.summary.trim().is_empty() {
                                    rev.title.clone()
                                } else {
                                    rev.summary.clone()
                                })
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .truncate()
                                .min_w(0.0),
                            ),
                    );

                if !is_viewer {
                    row_el = row_el.child(
                        button_with(
                            cx,
                            format!("deck/hist-restore/{deck_id}/{section_id}/{}", rev.rev),
                            btn_icon_label(
                                icons::rotate_ccw(11.0, t.fg_secondary),
                                "Restore",
                            ),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let did_cb = did_rest.clone();
                            st.rpc.call::<methods::DeckSectionPatch>(
                                (
                                    did_rest.clone(),
                                    sid_rest.clone(),
                                    None,
                                    Some(title_rest.clone()),
                                    Some(content_rest.clone()),
                                    None,
                                    None,
                                    Some(format!("Restored from rev {rev_num}")),
                                    None,
                                    None,
                                    None,
                                ),
                                move |st2, res, _tx2| {
                                    if res.is_ok() {
                                        push_toast_info(
                                            st2,
                                            format!("Restored section from rev {rev_num}"),
                                        );
                                        reload_deck_detail(st2, did_cb);
                                    }
                                },
                            );
                        }),
                    );
                }

                rev_col = rev_col.child(row_el);
            }
            box_el = box_el.child(rev_col);
        }
    }

    box_el
}

fn view_add_section_panel(
    cx: &mut Cx<State>,
    deck_id: &str,
    page: &DeckPageUiState,
) -> El {
    let t = tok(cx);
    let active_kind = page.add_kind.unwrap_or(SectionKind::Note);
    let col_span = if page.add_col_span == 0 {
        6
    } else {
        page.add_col_span.clamp(1, 12)
    };

    let mut kind_row = row().items_center().flex_wrap().gap(6.0);
    for kind in [SectionKind::Note, SectionKind::JsonRender, SectionKind::Html] {
        let selected = active_kind == kind;
        let did_k = deck_id.to_string();
        kind_row = kind_row.child(
            row()
                .key(format!("deck/add-kind/{deck_id}/{:?}", kind))
                .items_center()
                .px(9.0)
                .py(4.0)
                .radius(radius::SM)
                .fill(if selected {
                    t.fg_accent.alpha(0.14)
                } else {
                    t.bg_layer_2
                })
                .border(
                    1.0,
                    if selected {
                        t.fg_accent.alpha(0.55)
                    } else {
                        t.border_subtle
                    },
                )
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(
                    text(section_kind_label(kind))
                        .font(text_px(11.5, 14.0, weight::MEDIUM))
                        .color(if selected { t.fg_accent } else { t.fg_primary }),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.deck.view.per_deck.entry(did_k.clone()).or_default().add_kind = Some(kind);
                }),
        );
    }

    let mut span_row = row().items_center().gap(4.0);
    for sp in [3u32, 4, 6, 8, 12] {
        let selected = col_span == sp;
        let did_sp = deck_id.to_string();
        span_row = span_row.child(
            row()
                .key(format!("deck/add-span/{deck_id}/{sp}"))
                .items_center()
                .justify_center()
                .w(32.0)
                .h(24.0)
                .radius(4.0)
                .fill(if selected {
                    t.fg_accent.alpha(0.14)
                } else {
                    t.bg_layer_2
                })
                .border(
                    1.0,
                    if selected {
                        t.fg_accent.alpha(0.5)
                    } else {
                        t.border_subtle
                    },
                )
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(
                    text(format!("{sp}"))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(if selected { t.fg_accent } else { t.fg_secondary }),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.deck.view.per_deck.entry(did_sp.clone()).or_default().add_col_span = sp;
                }),
        );
    }

    let did_t = deck_id.to_string();
    let title_in = input_with(
        cx,
        format!("deck/add-title/{deck_id}"),
        &page.add_title,
        InputProps::default().placeholder("Section title"),
    )
    .h(30.0)
    .grow(1.0)
    .on_edit_opt(move |st: &mut State| {
        Some(&mut st.deck.view.per_deck.entry(did_t.clone()).or_default().add_title)
    });

    let did_dk = deck_id.to_string();
    let dk_in = input_with(
        cx,
        format!("deck/add-dk/{deck_id}"),
        &page.add_data_key,
        InputProps::default().placeholder("Optional data_key (e.g. metrics.cpu)"),
    )
    .h(30.0)
    .w(240.0)
    .on_edit_opt(move |st: &mut State| {
        Some(&mut st.deck.view.per_deck.entry(did_dk.clone()).or_default().add_data_key)
    });

    let did_c = deck_id.to_string();
    let content_in = textarea_with(
        cx,
        format!("deck/add-content/{deck_id}"),
        &page.add_content,
        TextareaProps::default()
            .placeholder(match active_kind {
                SectionKind::Note => "Markdown content…",
                SectionKind::JsonRender => "{ \"root\": \"card\", \"elements\": { ... } }",
                SectionKind::Html => "<div>Sandboxed HTML…</div>",
                SectionKind::Openui => "OpenUI Lang markup…",
                SectionKind::Model3d => "{ \"layers\": [ ... ] }",
            })
            .min_height(96.0)
            .max_height(200.0),
    )
    .on_edit_opt(move |st: &mut State| {
        Some(&mut st.deck.view.per_deck.entry(did_c.clone()).or_default().add_content)
    });

    let did_cancel = deck_id.to_string();
    let did_sub = deck_id.to_string();
    let busy = page.add_busy;

    col()
        .key(format!("deck/add-section-panel/{deck_id}"))
        .w_full()
        .gap(10.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Add section")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(
                            text("Columns:")
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary),
                        )
                        .child(span_row),
                ),
        )
        .child(kind_row)
        .child(row().w_full().items_center().gap(8.0).child(title_in).child(dk_in))
        .child(content_in)
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(8.0)
                .child(
                    button_with(
                        cx,
                        format!("deck/add-cancel/{deck_id}"),
                        ButtonContent::from("Cancel"),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(busy),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        if let Some(entry) = st.deck.open.get_mut(&did_cancel) {
                            entry.add_section_open = false;
                        }
                    }),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/add-submit/{deck_id}"),
                        btn_icon_label(
                            icons::plus(12.0, t.primary_foreground),
                            if busy { "Adding…" } else { "Add section" },
                        ),
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs).disabled(busy),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let p = st.deck.view.per_deck.entry(did_sub.clone()).or_default();
                        let kind = p.add_kind.unwrap_or(SectionKind::Note);
                        let title = {
                            let s = p.add_title.text.trim();
                            if s.is_empty() {
                                "Untitled section".to_string()
                            } else {
                                s.to_string()
                            }
                        };
                        let content = p.add_content.text.clone();
                        let col_span = if p.add_col_span == 0 {
                            6
                        } else {
                            p.add_col_span.clamp(1, 12)
                        };
                        let dk = {
                            let s = p.add_data_key.text.trim();
                            if s.is_empty() {
                                None
                            } else {
                                Some(s.to_string())
                            }
                        };
                        p.add_busy = true;
                        let did_cb = did_sub.clone();
                        st.rpc.call::<methods::DeckSectionAdd>(
                            (did_sub.clone(), kind, title, content, Some(col_span), dk, None, None),
                            move |st2, res, _tx2| {
                                let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                                p2.add_busy = false;
                                match res {
                                    Ok(_) => {
                                        p2.add_title = TextEdit::new("");
                                        p2.add_content = TextEdit::new("");
                                        p2.add_data_key = TextEdit::new("");
                                        if let Some(entry) = st2.deck.open.get_mut(&did_cb) {
                                            entry.add_section_open = false;
                                        }
                                        reload_deck_detail(st2, did_cb);
                                    }
                                    Err(e) => {
                                        p2.action_error = Some(e.to_string());
                                    }
                                }
                            },
                        );
                    }),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn view_section_card(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    sec: &DeckSection,
    index: usize,
    total: usize,
    report: Option<&SectionBindReport>,
    is_focused: bool,
    page: &DeckPageUiState,
    is_viewer: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let is_editing = page.editing_section_id.as_deref() == Some(sec.id.as_str());
    let menu_key = format!("deck/sec-menu/{deck_id}/{}", sec.id);
    let menu_open = s.ui.is_open(&menu_key);

    // Overflow dropdown for section
    let mut entries: Vec<DropdownEntry> = Vec::new();
    {
        let did_h = deck_id.to_string();
        let sid_h = sec.id.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "history",
                "Revision history",
                DropdownMenuItemProps::default().icon(icons::history(12.0, t.fg_secondary)),
                move |st, _tx| {
                    if let Some(entry) = st.deck.open.get_mut(&did_h) {
                        entry.history_section_id = Some(sid_h.clone());
                    }
                    let p = st.deck.view.per_deck.entry(did_h.clone()).or_default();
                    p.section_history_loading = Some(sid_h.clone());
                    let did_cb = did_h.clone();
                    let sid_cb = sid_h.clone();
                    st.rpc.call::<methods::DeckSectionHistory>(
                        (did_h.clone(), sid_h.clone()),
                        move |st2, res, _tx2| {
                            let p2 = st2.deck.view.per_deck.entry(did_cb).or_default();
                            p2.section_history_loading = None;
                            if let Ok(revs) = res {
                                p2.section_history.insert(sid_cb, revs);
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }
    if !is_viewer && index > 0 {
        let did_m = deck_id.to_string();
        let sid_m = sec.id.clone();
        let to_idx = (index - 1) as u64;
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "move-earlier",
                "Move earlier",
                DropdownMenuItemProps::default().icon(icons::arrow_left(12.0, t.fg_secondary)),
                move |st, _tx| {
                    let did_cb = did_m.clone();
                    st.rpc.call::<methods::DeckSectionMove>(
                        (did_m.clone(), sid_m.clone(), to_idx),
                        move |st2, res, _tx2| {
                            if res.is_ok() {
                                reload_deck_detail(st2, did_cb);
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }
    if !is_viewer && index + 1 < total {
        let did_m = deck_id.to_string();
        let sid_m = sec.id.clone();
        let to_idx = (index + 1) as u64;
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "move-later",
                "Move later",
                DropdownMenuItemProps::default().icon(icons::arrow_right(12.0, t.fg_secondary)),
                move |st, _tx| {
                    let did_cb = did_m.clone();
                    st.rpc.call::<methods::DeckSectionMove>(
                        (did_m.clone(), sid_m.clone(), to_idx),
                        move |st2, res, _tx2| {
                            if res.is_ok() {
                                reload_deck_detail(st2, did_cb);
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }
    entries.push(DropdownEntry::Separator);
    {
        let link = format!("/decks/{deck_id}#{}", sec.id);
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "copy-link",
                "Copy link",
                DropdownMenuItemProps::default().icon(icons::link_2(12.0, t.fg_secondary)),
                move |st, tx| {
                    tx.copy(link.clone());
                    push_toast_info(st, "Copied section link");
                },
            )
            .into(),
        );
    }
    {
        let sid_cp = sec.id.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "copy-id",
                "Copy section ID",
                DropdownMenuItemProps::default().icon(icons::copy(12.0, t.fg_secondary)),
                move |st, tx| {
                    tx.copy(sid_cp.clone());
                    push_toast_info(st, "Copied section ID");
                },
            )
            .into(),
        );
    }
    if !is_viewer {
        entries.push(DropdownEntry::Separator);
        let did_arch = deck_id.to_string();
        let sid_arch = sec.id.clone();
        let rev_arch = sec.rev;
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "archive",
                "Archive section",
                DropdownMenuItemProps::default()
                    .variant(DropdownItemVariant::Destructive)
                    .icon(icons::archive(12.0, t.status_danger_fg)),
                move |st, _tx| {
                    let did_cb = did_arch.clone();
                    st.rpc.call::<methods::DeckSectionArchive>(
                        (did_arch.clone(), sid_arch.clone(), true, Some(rev_arch)),
                        move |st2, res, _tx2| {
                            if res.is_ok() {
                                reload_deck_detail(st2, did_cb);
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }

    // Header actions
    let did_focus = deck_id.to_string();
    let sid_focus = if is_focused {
        None
    } else {
        Some(sec.id.clone())
    };
    let focus_btn = tooltip(
        button_with(
            cx,
            format!("deck/sec-focus/{deck_id}/{}", sec.id),
            ButtonContent::Icon(if is_focused {
                icons::minimize_2(12.0, t.fg_accent)
            } else {
                icons::maximize_2(12.0, t.fg_secondary)
            }),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let did_cb = did_focus.clone();
            st.rpc.call::<methods::DeckFocus>(
                (did_focus.clone(), sid_focus.clone()),
                move |st2, res, _tx2| {
                    if res.is_ok() {
                        reload_deck_detail(st2, did_cb);
                    }
                },
            );
        }),
        if is_focused {
            "Exit focus mode"
        } else {
            "Focus section"
        },
    );

    let mut action_strip = row().items_center().gap(2.0).child(focus_btn);

    if !is_viewer {
        let did_ed = deck_id.to_string();
        let sec_clone = sec.clone();
        let edit_btn = tooltip(
            button_with(
                cx,
                format!("deck/sec-edit/{deck_id}/{}", sec.id),
                ButtonContent::Icon(icons::pencil(
                    12.0,
                    if is_editing { t.fg_accent } else { t.fg_secondary },
                )),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let p = st.deck.view.per_deck.entry(did_ed.clone()).or_default();
                if p.editing_section_id.as_deref() == Some(sec_clone.id.as_str()) {
                    p.editing_section_id = None;
                    p.section_conflict = None;
                } else {
                    p.editing_section_id = Some(sec_clone.id.clone());
                    p.section_title_draft = TextEdit::new(sec_clone.title.clone());
                    p.section_content_draft = TextEdit::new(sec_clone.content.clone());
                    p.section_col_span_draft = sec_clone.col_span.clamp(1, 12);
                    p.section_data_key_draft =
                        TextEdit::new(sec_clone.data_key.clone().unwrap_or_default());
                    p.section_base_rev = sec_clone.rev;
                    p.section_conflict = None;
                }
            }),
            "Edit section",
        );
        action_strip = action_strip.child(edit_btn);
    }

    let more_trigger = button_with(
        cx,
        format!("deck/sec-more/{deck_id}/{}", sec.id),
        ButtonContent::Icon(icons::more_horizontal(13.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
    );
    action_strip = action_strip.child(dropdown_menu_with(
        cx,
        &menu_key,
        menu_open,
        more_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(164.0),
    ));

    if !menu_open && !is_editing && !is_focused {
        action_strip = action_strip.group_opacity(0.0, 1.0);
    }

    // Card header
    let mut card_header = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text(if sec.title.trim().is_empty() {
                sec.alias.clone()
            } else {
                sec.title.clone()
            })
            .font(text_xs(weight::SEMIBOLD))
            .color(t.fg_primary)
            .truncate()
            .min_w(0.0),
        );

    if let Some(rep) = report {
        if let Some(badge) = bind_badge::view_report(s, cx, rep, page.inspect_mode) {
            card_header = card_header.child(badge);
        }
    }

    card_header = card_header
        .child(spacer())
        .child(
            text(format!(
                "r{} · {}",
                sec.rev,
                format_relative_ms(sec.created_at)
            ))
            .font(text_px(10.0, 13.0, weight::NORMAL))
            .color(t.fg_tertiary)
            .group_opacity(0.0, 1.0),
        )
        .child(action_strip);

    let mut card = col()
        .key(format!("deck/section-card/{deck_id}/{}", sec.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if is_focused {
                t.fg_accent.alpha(0.55)
            } else {
                t.border_subtle
            },
        )
        .hover_group()
        .child(card_header);

    if page.inspect_mode {
        if let Some(rep) = report {
            card = card.child(bind_badge::inspect_bar(s, cx, rep));
        }
    }

    if is_editing {
        let rev_stale = sec.rev != page.section_base_rev;
        let did_et = deck_id.to_string();
        let title_in = input_with(
            cx,
            format!("deck/sec-edit-title/{deck_id}/{}", sec.id),
            &page.section_title_draft,
            InputProps::default().placeholder("Section title"),
        )
        .h(28.0)
        .grow(1.0)
        .on_edit_opt(move |st: &mut State| {
            Some(&mut st.deck.view.per_deck.entry(did_et.clone()).or_default().section_title_draft)
        });

        let did_edk = deck_id.to_string();
        let dk_in = input_with(
            cx,
            format!("deck/sec-edit-dk/{deck_id}/{}", sec.id),
            &page.section_data_key_draft,
            InputProps::default().placeholder("data_key"),
        )
        .h(28.0)
        .w(180.0)
        .on_edit_opt(move |st: &mut State| {
            Some(
                &mut st
                    .deck
                    .view
                    .per_deck
                    .entry(did_edk.clone())
                    .or_default()
                    .section_data_key_draft,
            )
        });

        let did_ec = deck_id.to_string();
        let content_in = textarea_with(
            cx,
            format!("deck/sec-edit-content/{deck_id}/{}", sec.id),
            &page.section_content_draft,
            TextareaProps::default().min_height(120.0).max_height(300.0),
        )
        .on_edit_opt(move |st: &mut State| {
            Some(
                &mut st
                    .deck
                    .view
                    .per_deck
                    .entry(did_ec.clone())
                    .or_default()
                    .section_content_draft,
            )
        });

        let mut edit_box = col().w_full().gap(8.0).padding(12.0);

        if rev_stale || page.section_conflict.is_some() {
            let did_rl = deck_id.to_string();
            let sec_rl = sec.clone();
            let did_ow = deck_id.to_string();
            let sid_ow = sec.id.clone();

            edit_box = edit_box.child(
                row()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(8.0)
                    .px(10.0)
                    .py(7.0)
                    .radius(radius::SM)
                    .fill(t.share_amber.alpha(0.12))
                    .border(1.0, t.share_amber.alpha(0.35))
                    .child(icons::alert_triangle(13.0, t.share_amber))
                    .child(
                        text(
                            page.section_conflict
                                .clone()
                                .unwrap_or_else(|| {
                                    format!(
                                        "Section changed remotely (rev {} -> rev {}).",
                                        page.section_base_rev, sec.rev
                                    )
                                }),
                        )
                        .font(text_xs(weight::NORMAL))
                        .color(t.share_amber)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                    )
                    .child(
                        button_with(
                            cx,
                            format!("deck/sec-conflict-reload/{deck_id}/{}", sec.id),
                            ButtonContent::from("Reload latest"),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let p = st.deck.view.per_deck.entry(did_rl.clone()).or_default();
                            p.section_title_draft = TextEdit::new(sec_rl.title.clone());
                            p.section_content_draft = TextEdit::new(sec_rl.content.clone());
                            p.section_col_span_draft = sec_rl.col_span.clamp(1, 12);
                            p.section_data_key_draft =
                                TextEdit::new(sec_rl.data_key.clone().unwrap_or_default());
                            p.section_base_rev = sec_rl.rev;
                            p.section_conflict = None;
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            format!("deck/sec-conflict-overwrite/{deck_id}/{}", sec.id),
                            ButtonContent::from("Overwrite"),
                            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            save_section_edit(st, did_ow.clone(), sid_ow.clone(), None);
                        }),
                    ),
            );
        }

        // Column span chips
        let mut span_chips = row().items_center().gap(4.0);
        for sp in [3u32, 4, 6, 8, 12] {
            let sel = page.section_col_span_draft == sp;
            let did_s = deck_id.to_string();
            span_chips = span_chips.child(
                row()
                    .key(format!("deck/sec-span/{deck_id}/{}/{sp}", sec.id))
                    .w(28.0)
                    .h(22.0)
                    .items_center()
                    .justify_center()
                    .radius(4.0)
                    .fill(if sel { t.fg_accent.alpha(0.14) } else { t.bg_layer_2 })
                    .border(
                        1.0,
                        if sel {
                            t.fg_accent.alpha(0.5)
                        } else {
                            t.border_subtle
                        },
                    )
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .child(
                        text(format!("{sp}"))
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(if sel { t.fg_accent } else { t.fg_secondary }),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.deck
                            .view
                            .per_deck
                            .entry(did_s.clone())
                            .or_default()
                            .section_col_span_draft = sp;
                    }),
            );
        }

        let did_can = deck_id.to_string();
        let did_sv = deck_id.to_string();
        let sid_sv = sec.id.clone();
        let base_rev = page.section_base_rev;

        edit_box = edit_box
            .child(
                row()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(8.0)
                    .child(title_in)
                    .child(dk_in)
                    .child(span_chips),
            )
            .child(content_in)
            .child(
                row()
                    .w_full()
                    .justify_end()
                    .gap(8.0)
                    .child(
                        button_with(
                            cx,
                            format!("deck/sec-edit-cancel/{deck_id}/{}", sec.id),
                            ButtonContent::from("Cancel"),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .disabled(page.section_saving),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let p = st.deck.view.per_deck.entry(did_can.clone()).or_default();
                            p.editing_section_id = None;
                            p.section_conflict = None;
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            format!("deck/sec-edit-save/{deck_id}/{}", sec.id),
                            ButtonContent::from(if page.section_saving {
                                "Saving…"
                            } else {
                                "Save"
                            }),
                            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                                .disabled(page.section_saving),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            save_section_edit(st, did_sv.clone(), sid_sv.clone(), Some(base_rev));
                        }),
                    ),
            );

        card = card.child(edit_box);
    } else {
        let mut body_wrap = col().w_full().min_w(0.0).padding(12.0);
        if let Some(h) = sec.height {
            body_wrap = body_wrap
                .max_h(h.clamp(80, 2000) as f32)
                .min_h(0.0)
                .scroll(ScrollSpec::default());
        }
        body_wrap = body_wrap.child(card_body::view_section(s, cx, deck_id, sec, host));
        card = card.child(body_wrap);
    }

    card
}

fn save_section_edit(s: &mut State, deck_id: String, section_id: String, expected_rev: Option<u64>) {
    let p = s.deck.view.per_deck.entry(deck_id.clone()).or_default();
    let title = p.section_title_draft.text.trim().to_string();
    let content = p.section_content_draft.text.clone();
    let col_span = p.section_col_span_draft.clamp(1, 12);
    let dk_trim = p.section_data_key_draft.text.trim().to_string();
    let (data_key, clear_dk) = if dk_trim.is_empty() {
        (None, Some(true))
    } else {
        (Some(dk_trim), Some(false))
    };
    p.section_saving = true;
    p.section_conflict = None;
    let did_cb = deck_id.clone();
    s.rpc.call::<methods::DeckSectionPatch>(
        (
            deck_id,
            section_id,
            expected_rev,
            Some(title),
            Some(content),
            Some(col_span),
            data_key,
            Some("Edited section in Deck view".to_string()),
            clear_dk,
            None,
            None,
        ),
        move |st2, res, _tx2| {
            let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
            p2.section_saving = false;
            match res {
                Ok(_) => {
                    p2.editing_section_id = None;
                    p2.section_conflict = None;
                    reload_deck_detail(st2, did_cb);
                }
                Err(err) => {
                    p2.section_conflict = Some(err.to_string());
                }
            }
        },
    );
}

/// Frozen seam: renders `/decks/$id`, `/decks/$id/$`, and `TileKind::Deck`.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    anchor: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let entry = s.deck.open.get(deck_id);
    let default_page = DeckPageUiState::default();
    let page = s.deck.view.per_deck.get(deck_id).unwrap_or(&default_page);

    let mut root = col()
        .key(format!("deck/view/root/{deck_id}"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_page);

    if !host.is_tiled() {
        if let Some(back) = origin_back_band(s, cx, host) {
            root = root.child(back);
        }
    }

    // Loading state
    let Some(detail) = entry.and_then(|e| e.detail.as_ref()) else {
        if let Some(err) = entry.and_then(|e| e.error.as_deref()) {
            let did_retry = deck_id.to_string();
            let host_back = host.clone();
            return root.child(
                col()
                    .w_full()
                    .grow(1.0)
                    .items_center()
                    .justify_center()
                    .gap(12.0)
                    .padding(32.0)
                    .child(icons::alert_circle(24.0, t.status_danger_fg))
                    .child(
                        text("Could not load Deck")
                            .font(text_base(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(err)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .max_w(420.0)
                            .wrap(),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(
                                button_with(
                                    cx,
                                    format!("deck/retry/{deck_id}"),
                                    btn_icon_label(
                                        icons::refresh_cw(12.0, t.primary_foreground),
                                        "Retry",
                                    ),
                                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
                                )
                                .on_press(move |st: &mut State, tx: &mut Tx| {
                                    store::ensure_loaded(st, &did_retry, tx);
                                    reload_deck_detail(st, did_retry.clone());
                                }),
                            )
                            .child(
                                button_with(
                                    cx,
                                    format!("deck/err-back/{deck_id}"),
                                    ButtonContent::from("All decks"),
                                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
                                )
                                .on_press(move |st: &mut State, tx: &mut Tx| {
                                    navigate_in_host(st, &host_back, "/decks", tx);
                                }),
                            ),
                    ),
            );
        }

        return root.child(
            col()
                .w_full()
                .grow(1.0)
                .items_center()
                .justify_center()
                .gap(10.0)
                .child(icons::layers(22.0, t.fg_tertiary))
                .child(
                    text("Loading Deck…")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    };

    let entry = entry.expect("entry present when detail is present");
    let is_viewer = detail
        .runtime
        .mesh
        .as_ref()
        .is_some_and(|m| !m.is_home);
    let summary_row = s.deck.list.iter().find(|d| d.id == deck_id);
    let is_pinned = summary_row.is_some_and(|d| d.pin.is_some());
    let pin_color = summary_row
        .and_then(|d| d.pin.as_ref())
        .and_then(|p| p.color.as_deref())
        .and_then(|c| resolve_color_key(Some(c)))
        .map(|k| k.token_color(t));

    let header_icon = if let Some(pin) = summary_row.and_then(|d| d.pin.as_ref()) {
        let key = if pin.icon.is_empty() {
            DEFAULT_DECK_PIN_ICON
        } else {
            pin.icon.as_str()
        };
        icons::deck_pin_icon(key, 16.0, pin_color.unwrap_or(t.fg_accent))
    } else {
        icons::layers(16.0, t.fg_primary)
    };

    let display_title = if detail.doc.title.trim().is_empty() {
        "Untitled Deck".to_string()
    } else {
        detail.doc.title.clone()
    };

    // Detect FrontPage config in live_data or last_snapshot
    let live_payload = entry
        .live_data
        .as_ref()
        .or_else(|| detail.live_frame.as_ref().map(|f| &f.data))
        .or_else(|| detail.last_snapshot.as_ref().map(|sn| &sn.data));
    let frontpage_cfg: Option<FrontPageConfig> =
        frontpage_settings::extract_frontpage_config(live_payload);

    // Sticky Header
    let title_el = if page.editing_title && !is_viewer {
        let did_te = deck_id.to_string();
        let did_ts = deck_id.to_string();
        let did_tk = deck_id.to_string();
        input_with(
            cx,
            format!("deck/header-title-edit/{deck_id}"),
            &page.title_draft,
            InputProps::default().autofocus(true).a11y_label("Deck title"),
        )
        .h(26.0)
        .w(220.0)
        .on_edit_opt(move |st: &mut State| {
            Some(&mut st.deck.view.per_deck.entry(did_te.clone()).or_default().title_draft)
        })
        .on_input_key(move |st: &mut State, k: &KeyEvent, _tx: &mut Tx| {
            if k.key == Key::Escape {
                st.deck
                    .view
                    .per_deck
                    .entry(did_tk.clone())
                    .or_default()
                    .editing_title = false;
                return true;
            }
            false
        })
        .on_submit(move |st: &mut State, _tx: &mut Tx| {
            let p = st.deck.view.per_deck.entry(did_ts.clone()).or_default();
            let next = p.title_draft.text.trim().to_string();
            p.editing_title = false;
            if next.is_empty() {
                return;
            }
            let did_cb = did_ts.clone();
            let title_cb = next.clone();
            st.rpc
                .call::<methods::DocRename>((did_ts.clone(), next), move |st2, res, _tx2| {
                    if res.is_ok() {
                        if let Some(e) = st2.deck.open.get_mut(&did_cb) {
                            if let Some(ref mut d) = e.detail {
                                d.doc.title = title_cb.clone();
                            }
                        }
                        if let Some(slot) = st2.deck.list.iter_mut().find(|d| d.id == did_cb) {
                            slot.title = title_cb;
                        }
                    }
                });
        })
    } else {
        let did_click = deck_id.to_string();
        let cur_t = display_title.clone();
        let mut lbl = row()
            .key(format!("deck/header-title/{deck_id}"))
            .items_center()
            .gap(5.0)
            .px(4.0)
            .py(2.0)
            .radius(4.0)
            .hover_fill(if is_viewer {
                Color::TRANSPARENT
            } else {
                t.bg_layer_2
            })
            .cursor(if is_viewer {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .child(
                text(display_title.clone())
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .truncate()
                    .max_w(260.0),
            );
        if !is_viewer {
            lbl = lbl.on_press(move |st: &mut State, _tx: &mut Tx| {
                let p = st.deck.view.per_deck.entry(did_click.clone()).or_default();
                p.editing_title = true;
                p.title_draft = TextEdit::new(cur_t.clone());
            });
        }
        lbl
    };

    // Status cluster
    let (rs_label, rs_fg, rs_bg) = runtime_summary_badge(t, detail.runtime_summary.state);
    let mut status_cluster = row()
        .items_center()
        .gap(6.0)
        .child(
            row()
                .items_center()
                .gap(5.0)
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(rs_bg)
                .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(rs_fg))
                .child(
                    text(rs_label)
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(rs_fg),
                ),
        );

    if let Some(ref last_at) = detail.runtime_summary.last_frame_at {
        status_cluster = status_cluster.child(
            text(format!("updated {}", format_relative_iso(last_at)))
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }
    if let Some(ref next_at) = detail.runtime_summary.next_run_at {
        if let Some(cd) = format_countdown_iso(next_at) {
            status_cluster = status_cluster.child(
                text(format!("next {cd}"))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
    }
    if detail.trust.trusted {
        status_cluster = status_cluster.child(
            row()
                .items_center()
                .gap(3.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.status_success_fg.alpha(0.10))
                .border(1.0, t.status_success_fg.alpha(0.30))
                .child(icons::shield_check(10.5, t.status_success_fg))
                .child(
                    text("Trusted")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.status_success_fg),
                ),
        );
    }
    if summary_row.is_some_and(|d| d.stale) {
        status_cluster = status_cluster.child(
            text("Stale")
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.share_amber)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.12)),
        );
    }
    if entry.selected_snapshot_id.is_some() {
        let did_live = deck_id.to_string();
        status_cluster = status_cluster
            .child(
                text("Pinned snapshot")
                    .font(text_px(10.5, 13.0, weight::MEDIUM))
                    .color(t.fg_accent)
                    .px(6.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(t.fg_accent.alpha(0.12)),
            )
            .child(
                button_with(
                    cx,
                    format!("deck/view-live/{deck_id}"),
                    ButtonContent::from("View live"),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(e) = st.deck.open.get_mut(&did_live) {
                        e.selected_snapshot_id = None;
                    }
                    st.deck
                        .view
                        .per_deck
                        .entry(did_live.clone())
                        .or_default()
                        .pinned_snapshot = None;
                }),
            );
    }

    // Header right-side controls
    let mut controls = row().items_center().flex_wrap().gap(5.0);
    let has_active_script = detail.active_script.is_some();

    if !is_viewer && has_active_script {
        let rt_state = detail.runtime.state;
        let run_op_btn = |id_sfx: &str,
                          label: &str,
                          icon: El,
                          op: RuntimeControlOp,
                          variant: ButtonVariant| {
            let did_op = deck_id.to_string();
            button_with(
                cx,
                format!("deck/rt-{id_sfx}/{deck_id}"),
                btn_icon_label(icon, label),
                ButtonProps::new(variant, ButtonSize::Xs).disabled(page.busy),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let p = st.deck.view.per_deck.entry(did_op.clone()).or_default();
                p.busy = true;
                p.action_error = None;
                let did_cb = did_op.clone();
                st.rpc.call::<methods::DeckRuntimeControl>(
                    (did_op.clone(), op),
                    move |st2, res, _tx2| {
                        let p2 = st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                        p2.busy = false;
                        match res {
                            Ok(_) => reload_deck_detail(st2, did_cb),
                            Err(e) => p2.action_error = Some(e.to_string()),
                        }
                    },
                );
            })
        };

        match rt_state {
            DecksRuntimeState::Stopped | DecksRuntimeState::Error => {
                controls = controls.child(run_op_btn(
                    "start",
                    "Start",
                    icons::play(11.0, t.fg_primary),
                    RuntimeControlOp::Start,
                    ButtonVariant::Outline,
                ));
            }
            DecksRuntimeState::Paused => {
                controls = controls
                    .child(run_op_btn(
                        "resume",
                        "Resume",
                        icons::play(11.0, t.fg_primary),
                        RuntimeControlOp::Resume,
                        ButtonVariant::Outline,
                    ))
                    .child(run_op_btn(
                        "stop",
                        "Stop",
                        icons::square(10.0, t.fg_secondary),
                        RuntimeControlOp::Stop,
                        ButtonVariant::Ghost,
                    ));
            }
            DecksRuntimeState::Streaming
            | DecksRuntimeState::Starting
            | DecksRuntimeState::ScheduledIdle
            | DecksRuntimeState::WaitingApproval => {
                controls = controls
                    .child(run_op_btn(
                        "pause",
                        "Pause",
                        icons::pause(11.0, t.fg_secondary),
                        RuntimeControlOp::Pause,
                        ButtonVariant::Ghost,
                    ))
                    .child(run_op_btn(
                        "stop",
                        "Stop",
                        icons::square(10.0, t.fg_secondary),
                        RuntimeControlOp::Stop,
                        ButtonVariant::Ghost,
                    ));
            }
        }

        controls = controls.child(run_op_btn(
            "run-once",
            "Run now",
            icons::refresh_cw(11.0, t.fg_secondary),
            RuntimeControlOp::RunOnce,
            ButtonVariant::Outline,
        ));

        controls = controls.child(interval_picker::view(s, cx, deck_id));
    }

    // Trust button
    if !is_viewer {
        let did_tr = deck_id.to_string();
        controls = controls.child(tooltip(
            button_with(
                cx,
                format!("deck/hdr-trust/{deck_id}"),
                ButtonContent::Icon(if detail.trust.trusted {
                    icons::shield_check(13.0, t.status_success_fg)
                } else {
                    icons::shield(13.0, t.fg_secondary)
                }),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let p = st.deck.view.per_deck.entry(did_tr.clone()).or_default();
                p.trust_confirm = !p.trust_confirm;
                p.trust_error = None;
            }),
            if detail.trust.trusted {
                "Manage Deck trust"
            } else {
                "Trust this Deck"
            },
        ));
    }

    // Frontpage Settings toggle (when this Deck is a Front Page deck)
    if let Some(ref cfg) = frontpage_cfg {
        let did_fps = deck_id.to_string();
        let cfg_seed = cfg.clone();
        controls = controls.child(
            button_with(
                cx,
                format!("deck/hdr-fp-settings/{deck_id}"),
                btn_icon_label(icons::settings_2(12.0, t.fg_secondary), "Settings"),
                ButtonProps::new(
                    if entry.settings_open {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                ),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let will_open = !st
                    .deck
                    .open
                    .get(&did_fps)
                    .is_some_and(|e| e.settings_open);
                if let Some(e) = st.deck.open.get_mut(&did_fps) {
                    e.settings_open = will_open;
                }
                if will_open {
                    frontpage_settings::seed_for_deck(st, &did_fps, &cfg_seed);
                }
            }),
        );
    }

    // Inspect toggle
    {
        let did_ins = deck_id.to_string();
        controls = controls.child(tooltip(
            button_with(
                cx,
                format!("deck/hdr-inspect/{deck_id}"),
                ButtonContent::Icon(icons::eye(
                    13.0,
                    if page.inspect_mode {
                        t.fg_accent
                    } else {
                        t.fg_secondary
                    },
                )),
                ButtonProps::new(
                    if page.inspect_mode {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::IconXs,
                ),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                let p = st.deck.view.per_deck.entry(did_ins.clone()).or_default();
                p.inspect_mode = !p.inspect_mode;
            }),
            "Inspect section data bindings",
        ));
    }

    // + Section button
    if !is_viewer {
        let did_add = deck_id.to_string();
        controls = controls.child(
            button_with(
                cx,
                format!("deck/hdr-add-sec/{deck_id}"),
                btn_icon_label(icons::plus(12.0, t.fg_primary), "Section"),
                ButtonProps::new(
                    if entry.add_section_open {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                ),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                if let Some(e) = st.deck.open.get_mut(&did_add) {
                    e.add_section_open = !e.add_section_open;
                }
            }),
        );
    }

    // Script drawer toggle
    {
        let did_sc = deck_id.to_string();
        let has_pending = detail
            .pending_script
            .as_ref()
            .is_some_and(|p| p.status == ScriptStatus::PendingReview);
        let seed_code = detail
            .pending_script
            .as_ref()
            .or(detail.active_script.as_ref())
            .map(|sc| (sc.rev, sc.code.clone()));

        let mut sc_btn = row()
            .key(format!("deck/hdr-script/{deck_id}"))
            .items_center()
            .gap(5.0)
            .h(26.0)
            .px(8.0)
            .radius(radius::SM)
            .fill(if entry.script_drawer_open {
                t.bg_layer_3
            } else {
                t.bg_layer_2
            })
            .border(1.0, t.border_subtle)
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(icons::code_2(12.0, t.fg_secondary))
            .child(
                text("Script")
                    .font(text_px(11.5, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            );
        if has_pending {
            sc_btn = sc_btn.child(el().w(6.0).h(6.0).radius(radius::FULL).fill(t.share_amber));
        }
        sc_btn = sc_btn.on_press(move |st: &mut State, _tx: &mut Tx| {
            let will_open = !st
                .deck
                .open
                .get(&did_sc)
                .is_some_and(|e| e.script_drawer_open);
            if let Some(e) = st.deck.open.get_mut(&did_sc) {
                e.script_drawer_open = will_open;
            }
            if will_open {
                if let Some((rev, code)) = &seed_code {
                    let p = st.deck.view.per_deck.entry(did_sc.clone()).or_default();
                    if p.script_synced_rev != Some(*rev) {
                        p.script_edit = TextEdit::new(code.clone());
                        p.script_synced_rev = Some(*rev);
                    }
                }
            }
        });
        controls = controls.child(sc_btn);
    }

    // Archived drawer button (when archived sections exist)
    if !detail.doc.archived_sections.is_empty() {
        let did_ar = deck_id.to_string();
        controls = controls.child(
            button_with(
                cx,
                format!("deck/hdr-archived/{deck_id}"),
                btn_icon_label(
                    icons::archive(12.0, t.fg_secondary),
                    format!("{}", detail.doc.archived_sections.len()),
                ),
                ButtonProps::new(
                    if entry.archive_drawer_open {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    },
                    ButtonSize::Xs,
                ),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                if let Some(e) = st.deck.open.get_mut(&did_ar) {
                    e.archive_drawer_open = !e.archive_drawer_open;
                }
            }),
        );
    }

    // Pin button
    {
        let did_pin = deck_id.to_string();
        controls = controls.child(tooltip(
            button_with(
                cx,
                format!("deck/hdr-pin/{deck_id}"),
                ButtonContent::Icon(icons::pin(
                    13.0,
                    if is_pinned {
                        pin_color.unwrap_or(t.fg_accent)
                    } else {
                        t.fg_secondary
                    },
                )),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                pin_dialog::open_for_deck(st, &did_pin);
            }),
            if is_pinned {
                "Customize sidebar pin"
            } else {
                "Pin to sidebar"
            },
        ));
    }

    // Popout button (if not already in popout window)
    if !lib_popout::is_popout_window(cx) {
        let did_pop = deck_id.to_string();
        let title_pop = display_title.clone();
        let host_sess = host.host_session().unwrap_or_default().to_string();
        controls = controls.child(tooltip(
            button_with(
                cx,
                format!("deck/hdr-popout/{deck_id}"),
                ButtonContent::Icon(icons::external_link(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                let tid = crate::panes::open_tile(
                    st,
                    TileKind::Deck,
                    host_sess.clone(),
                    Some(format!("deck:{did_pop}")),
                    title_pop.clone(),
                    serde_json::json!({ "deckId": did_pop, "path": format!("/decks/{did_pop}") }),
                    None,
                    tx,
                );
                lib_popout::pop_out_and_close(st, PopoutTarget::Tile(tid), None, tx);
            }),
            "Pop out window",
        ));
    }

    // Header Overflow menu
    {
        let hmenu_key = format!("deck/hdr-menu/{deck_id}");
        let hmenu_open = s.ui.is_open(&hmenu_key);
        let mut h_entries: Vec<DropdownEntry> = Vec::new();
        {
            let did_p = deck_id.to_string();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "pin",
                    if is_pinned {
                        "Customize pin…"
                    } else {
                        "Pin to sidebar…"
                    },
                    DropdownMenuItemProps::default().icon(icons::pin(12.0, t.fg_secondary)),
                    move |st, _tx| pin_dialog::open_for_deck(st, &did_p),
                )
                .into(),
            );
        }
        if is_pinned {
            let did_u = deck_id.to_string();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "unpin",
                    "Unpin from sidebar",
                    DropdownMenuItemProps::default().icon(icons::pin_off(12.0, t.fg_secondary)),
                    move |st, _tx| {
                        let id_cb = did_u.clone();
                        st.rpc.call::<methods::DeckPinSet>(
                            (did_u.clone(), false, None, None, None, None),
                            move |st2, res, _tx2| {
                                if let Ok(updated) = res {
                                    if let Some(slot) =
                                        st2.deck.list.iter_mut().find(|d| d.id == id_cb)
                                    {
                                        *slot = updated;
                                    }
                                }
                            },
                        );
                    },
                )
                .into(),
            );
        }
        if !is_viewer {
            let did_rn = deck_id.to_string();
            let cur_rn = display_title.clone();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "rename",
                    "Rename Deck",
                    DropdownMenuItemProps::default().icon(icons::pencil(12.0, t.fg_secondary)),
                    move |st, _tx| {
                        let p = st.deck.view.per_deck.entry(did_rn.clone()).or_default();
                        p.editing_title = true;
                        p.title_draft = TextEdit::new(cur_rn.clone());
                    },
                )
                .into(),
            );
        }
        {
            let did_rf = deck_id.to_string();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "refresh",
                    "Refresh",
                    DropdownMenuItemProps::default().icon(icons::refresh_cw(12.0, t.fg_secondary)),
                    move |st, _tx| reload_deck_detail(st, did_rf.clone()),
                )
                .into(),
            );
        }
        h_entries.push(DropdownEntry::Separator);
        {
            let link = format!("/decks/{deck_id}");
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "copy-link",
                    "Copy Deck link",
                    DropdownMenuItemProps::default().icon(icons::link_2(12.0, t.fg_secondary)),
                    move |st, tx| {
                        tx.copy(link.clone());
                        push_toast_info(st, "Copied Deck link");
                    },
                )
                .into(),
            );
        }
        {
            let did_cp = deck_id.to_string();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "copy-id",
                    "Copy Deck ID",
                    DropdownMenuItemProps::default().icon(icons::copy(12.0, t.fg_secondary)),
                    move |st, tx| {
                        tx.copy(did_cp.clone());
                        push_toast_info(st, "Copied Deck ID");
                    },
                )
                .into(),
            );
        }
        if !is_viewer {
            h_entries.push(DropdownEntry::Separator);
            let did_del = deck_id.to_string();
            let host_del = host.clone();
            h_entries.push(
                dropdown_menu_item(
                    cx,
                    &hmenu_key,
                    "delete",
                    "Delete Deck",
                    DropdownMenuItemProps::default()
                        .variant(DropdownItemVariant::Destructive)
                        .icon(icons::trash_2(12.0, t.status_danger_fg)),
                    move |st, tx| {
                        let id_cb = did_del.clone();
                        let h_cb = host_del.clone();
                        st.rpc
                            .call::<methods::DocDelete>((did_del.clone(),), move |st2, res, tx2| {
                                if res.is_ok() {
                                    st2.deck.list.retain(|d| d.id != id_cb);
                                    st2.deck.open.remove(&id_cb);
                                    navigate_in_host(st2, &h_cb, "/decks", tx2);
                                }
                            });
                        let _ = tx;
                    },
                )
                .into(),
            );
        }

        let hmenu_trigger = button_with(
            cx,
            format!("deck/hdr-more/{deck_id}"),
            ButtonContent::Icon(icons::more_horizontal(14.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        );
        controls = controls.child(dropdown_menu_with(
            cx,
            &hmenu_key,
            hmenu_open,
            hmenu_trigger,
            h_entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End)
                .min_width(176.0),
        ));
    }

    let sticky_header = row()
        .key(format!("deck/sticky-header/{deck_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .px(16.0)
        .py(10.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(header_icon)
        .child(title_el)
        .child(status_cluster)
        .child(spacer())
        .child(controls);

    root = root.child(sticky_header);

    // Optional Mesh bar
    if let Some(ref mesh) = detail.runtime.mesh {
        root = root.child(view_mesh_bar(s, cx, deck_id, mesh));
    }

    // Main scrollable body
    let mut body = col()
        .key(format!("deck/body/{deck_id}"))
        .w_full()
        .gap(14.0)
        .padding(16.0);

    // Aged-out anchor deep-link notice
    if let Some(anc) = anchor {
        let anc_trim = anc.trim();
        let found_in_sections = detail
            .doc
            .sections
            .iter()
            .any(|sec| sec.id == anc_trim || sec.alias == anc_trim);
        if !anc_trim.is_empty()
            && !found_in_sections
            && frontpage_cfg.is_none()
            && page.aged_out_dismissed.as_deref() != Some(anc_trim)
        {
            let did_dis = deck_id.to_string();
            let anc_owned = anc_trim.to_string();
            body = body.child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(12.0)
                    .py(8.0)
                    .radius(radius::MD)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(
                        text(format!(
                            "Linked item \"{anc_trim}\" is no longer in this Deck's active view."
                        ))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                    )
                    .child(
                        button_with(
                            cx,
                            format!("deck/anchor-dismiss/{deck_id}"),
                            ButtonContent::Icon(icons::x(12.0, t.fg_secondary)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            st.deck
                                .view
                                .per_deck
                                .entry(did_dis.clone())
                                .or_default()
                                .aged_out_dismissed = Some(anc_owned.clone());
                        }),
                    ),
            );
        }
    }

    // Action / stream error banner
    if let Some(err_msg) = page.action_error.as_deref().or(entry.error.as_deref()) {
        let did_edis = deck_id.to_string();
        body = body.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.status_danger_fg.alpha(0.10))
                .border(1.0, t.status_danger_fg.alpha(0.30))
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::alert_circle(14.0, t.status_danger_fg))
                        .child(
                            text(err_msg)
                                .font(text_xs(weight::NORMAL))
                                .color(t.status_danger_fg)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/err-dismiss/{deck_id}"),
                        ButtonContent::Icon(icons::x(12.0, t.status_danger_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.deck
                            .view
                            .per_deck
                            .entry(did_edis.clone())
                            .or_default()
                            .action_error = None;
                        if let Some(e) = st.deck.open.get_mut(&did_edis) {
                            e.error = None;
                        }
                    }),
                ),
        );
    }

    // Inline FrontPageSettingsPanel
    if entry.settings_open {
        if let Some(ref cfg) = frontpage_cfg {
            let did_cl = deck_id.to_string();
            let on_close: Rc<dyn Fn(&mut State, &mut Tx)> = Rc::new(move |st, _tx| {
                if let Some(e) = st.deck.open.get_mut(&did_cl) {
                    e.settings_open = false;
                }
            });
            body = body.child(frontpage_settings::view_inline(
                s, cx, deck_id, cfg, is_viewer, on_close,
            ));
        }
    }

    // Trust confirmation panel
    if page.trust_confirm && !is_viewer {
        let trusted = detail.trust.trusted;
        let did_tc = deck_id.to_string();
        let did_tx = deck_id.to_string();
        let mut trust_card = col()
            .key(format!("deck/trust-confirm/{deck_id}"))
            .w_full()
            .gap(8.0)
            .padding(14.0)
            .radius(radius::LG)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_strong)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .child(if trusted {
                        icons::shield_off(15.0, t.share_amber)
                    } else {
                        icons::shield_check(15.0, t.status_success_fg)
                    })
                    .child(
                        text(if trusted {
                            "Revoke local trust for this Deck?"
                        } else {
                            "Trust this Deck on this machine?"
                        })
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                    ),
            )
            .child(
                text(if trusted {
                    "Future script revisions will require explicit review before executing."
                } else {
                    "Trust is stored only in this machine's local database (never synced via CRDT). Script updates proposed for this Deck will auto-approve locally."
                })
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
            );

        if let Some(ref terr) = page.trust_error {
            trust_card = trust_card.child(
                text(terr.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            );
        }

        trust_card = trust_card.child(
            row()
                .items_center()
                .gap(8.0)
                .child(
                    button_with(
                        cx,
                        format!("deck/trust-apply/{deck_id}"),
                        ButtonContent::from(if page.trust_busy {
                            "Updating…"
                        } else if trusted {
                            "Revoke trust"
                        } else {
                            "Grant trust"
                        }),
                        ButtonProps::new(
                            if trusted {
                                ButtonVariant::Destructive
                            } else {
                                ButtonVariant::Default
                            },
                            ButtonSize::Xs,
                        )
                        .disabled(page.trust_busy),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let p = st.deck.view.per_deck.entry(did_tc.clone()).or_default();
                        p.trust_busy = true;
                        p.trust_error = None;
                        let did_cb = did_tc.clone();
                        st.rpc.call::<methods::DeckTrustSet>(
                            (did_tc.clone(), !trusted, None),
                            move |st2, res, _tx2| {
                                let p2 =
                                    st2.deck.view.per_deck.entry(did_cb.clone()).or_default();
                                p2.trust_busy = false;
                                match res {
                                    Ok(ts) => {
                                        p2.trust_confirm = false;
                                        if let Some(e) = st2.deck.open.get_mut(&did_cb) {
                                            if let Some(ref mut d) = e.detail {
                                                d.trust = ts;
                                            }
                                        }
                                        reload_deck_detail(st2, did_cb);
                                    }
                                    Err(e) => p2.trust_error = Some(e.to_string()),
                                }
                            },
                        );
                    }),
                )
                .child(
                    button_with(
                        cx,
                        format!("deck/trust-cancel/{deck_id}"),
                        ButtonContent::from("Cancel"),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                    )
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        st.deck
                            .view
                            .per_deck
                            .entry(did_tx.clone())
                            .or_default()
                            .trust_confirm = false;
                    }),
                ),
        );
        body = body.child(trust_card);
    }

    // Pending script approval gate
    if let Some(pb) = view_pending_script_banner(s, cx, deck_id, detail, page, is_viewer) {
        body = body.child(pb);
    }

    // Live tool approval pause banner
    if let Some(ab) = view_pending_approval_banner(cx, deck_id, detail, page, is_viewer) {
        body = body.child(ab);
    }

    // Readable script error banner
    if let Some(ref last_err) = detail.runtime_summary.last_error {
        let did_retry = deck_id.to_string();
        let mut err_row = row()
            .key(format!("deck/runtime-err/{deck_id}"))
            .w_full()
            .items_center()
            .flex_wrap()
            .gap(8.0)
            .px(12.0)
            .py(10.0)
            .radius(radius::MD)
            .fill(t.status_danger_fg.alpha(0.08))
            .border(1.0, t.status_danger_fg.alpha(0.32))
            .child(icons::alert_circle(14.0, t.status_danger_fg))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(
                                text("Last script run failed")
                                    .font(text_xs(weight::SEMIBOLD))
                                    .color(t.status_danger_fg),
                            )
                            .child(if let Some(line) = last_err.line {
                                text(format!("line {line}"))
                                    .font(text_xs_mono(weight::MEDIUM))
                                    .color(t.status_danger_fg)
                                    .px(5.0)
                                    .py(1.0)
                                    .radius(4.0)
                                    .fill(t.status_danger_fg.alpha(0.14))
                            } else {
                                el().w(1.0)
                            })
                            .child(
                                text(format_relative_iso(&last_err.at))
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            ),
                    )
                    .child(
                        text(last_err.message.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.status_danger_fg)
                            .wrap(),
                    ),
            );
        if !is_viewer && has_active_script {
            err_row = err_row.child(
                button_with(
                    cx,
                    format!("deck/runtime-err-retry/{deck_id}"),
                    btn_icon_label(icons::refresh_cw(11.0, t.fg_primary), "Run now"),
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs).disabled(page.busy),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    let did_cb = did_retry.clone();
                    st.rpc.call::<methods::DeckRuntimeControl>(
                        (did_retry.clone(), RuntimeControlOp::RunOnce),
                        move |st2, _res, _tx2| reload_deck_detail(st2, did_cb),
                    );
                }),
            );
        }
        body = body.child(err_row);
    }

    // Add Section panel
    if entry.add_section_open && !is_viewer {
        body = body.child(view_add_section_panel(cx, deck_id, page));
    }

    // Script & Runtime Inspector drawer
    if entry.script_drawer_open {
        body = body.child(view_script_drawer(s, cx, deck_id, detail, page, is_viewer));
    }

    // Archived sections drawer
    if entry.archive_drawer_open && !detail.doc.archived_sections.is_empty() {
        body = body.child(view_archive_drawer(
            cx,
            deck_id,
            &detail.doc.archived_sections,
            page,
            is_viewer,
        ));
    }

    // Section revision history drawer
    if let Some(ref hist_sec_id) = entry.history_section_id {
        body = body.child(view_history_drawer(cx, deck_id, hist_sec_id, page, is_viewer));
    }

    // Sections grid or Focused maximized mode or Empty Deck onboarding
    let sections = &detail.doc.sections;
    if sections.is_empty() {
        let did_first = deck_id.to_string();
        let mut empty = col()
            .key(format!("deck/empty/{deck_id}"))
            .w_full()
            .items_center()
            .justify_center()
            .gap(12.0)
            .py(64.0)
            .px(24.0)
            .radius(radius::LG)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icons::layout_dashboard(24.0, t.fg_tertiary))
            .child(
                text("This Deck has no sections yet")
                    .font(text_base(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text("Add a Markdown note, live JSON card, or sandboxed HTML section—or let an agent populate this Deck.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .max_w(420.0)
                    .wrap(),
            );
        if !is_viewer {
            empty = empty.child(
                button_with(
                    cx,
                    format!("deck/empty-add/{deck_id}"),
                    btn_icon_label(
                        icons::plus(12.0, t.primary_foreground),
                        "Add section",
                    ),
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    if let Some(e) = st.deck.open.get_mut(&did_first) {
                        e.add_section_open = true;
                    }
                }),
            );
        }
        body = body.child(empty);
    } else {
        let focused_id = detail.doc.focus.as_ref().map(|f| f.section.as_str());
        let focused_pair = focused_id.and_then(|fid| {
            sections
                .iter()
                .enumerate()
                .find(|(_, sec)| sec.id == fid)
        });

        if let Some((fidx, fsec)) = focused_pair {
            let did_unfocus = deck_id.to_string();
            let rep = detail
                .bind_report
                .iter()
                .find(|r| r.section_id == fsec.id);

            body = body.child(
                row()
                    .key(format!("deck/focus-bar/{deck_id}"))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(12.0)
                    .py(7.0)
                    .radius(radius::MD)
                    .fill(t.fg_accent.alpha(0.10))
                    .border(1.0, t.fg_accent.alpha(0.30))
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(icons::maximize_2(12.0, t.fg_accent))
                            .child(
                                text(format!(
                                    "Focused on {}",
                                    if fsec.title.trim().is_empty() {
                                        fsec.alias.as_str()
                                    } else {
                                        fsec.title.as_str()
                                    }
                                ))
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_accent),
                            ),
                    )
                    .child(
                        button_with(
                            cx,
                            format!("deck/unfocus-btn/{deck_id}"),
                            ButtonContent::from("Show all sections"),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            let did_cb = did_unfocus.clone();
                            st.rpc.call::<methods::DeckFocus>(
                                (did_unfocus.clone(), None),
                                move |st2, res, _tx2| {
                                    if res.is_ok() {
                                        reload_deck_detail(st2, did_cb);
                                    }
                                },
                            );
                        }),
                    ),
            );

            body = body.child(view_section_card(
                s,
                cx,
                deck_id,
                fsec,
                fidx,
                sections.len(),
                rep,
                true,
                page,
                is_viewer,
                host,
            ));
        } else {
            let win_w = cx.window_size().0;
            let use_grid = win_w >= 860.0 && !host.is_tiled();
            if use_grid {
                let tracks = [GridTrack::fr(1.0); 12];
                let mut grid = col()
                    .key(format!("deck/sections-grid/{deck_id}"))
                    .w_full()
                    .grid_columns(&tracks)
                    .gap(14.0);

                // Deterministic row-packing for 12-column spans
                let mut cur_col: usize = 0;
                let mut cur_row: usize = 0;
                for (i, sec) in sections.iter().enumerate() {
                    let span = (sec.col_span.clamp(1, 12)) as usize;
                    if cur_col + span > 12 {
                        cur_col = 0;
                        cur_row += 1;
                    }
                    let rep = detail
                        .bind_report
                        .iter()
                        .find(|r| r.section_id == sec.id);
                    let card = view_section_card(
                        s,
                        cx,
                        deck_id,
                        sec,
                        i,
                        sections.len(),
                        rep,
                        false,
                        page,
                        is_viewer,
                        host,
                    )
                    .grid_place(cur_col, span, cur_row, 1);
                    grid = grid.child(card);
                    cur_col += span;
                    if cur_col >= 12 {
                        cur_col = 0;
                        cur_row += 1;
                    }
                }
                body = body.child(grid);
            } else {
                let mut stack = col()
                    .key(format!("deck/sections-stack/{deck_id}"))
                    .w_full()
                    .gap(14.0);
                for (i, sec) in sections.iter().enumerate() {
                    let rep = detail
                        .bind_report
                        .iter()
                        .find(|r| r.section_id == sec.id);
                    stack = stack.child(view_section_card(
                        s,
                        cx,
                        deck_id,
                        sec,
                        i,
                        sections.len(),
                        rep,
                        false,
                        page,
                        is_viewer,
                        host,
                    ));
                }
                body = body.child(stack);
            }
        }
    }

    root = root.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(body),
    );

    if let Some(pin_modal) = pin_dialog::view(s, cx, deck_id) {
        root = root.child(pin_modal);
    }

    root
}

// ---------------------------------------------------------------------------
// `/frontpage` standalone daily edition surface
// ---------------------------------------------------------------------------

fn article_badge_el(cx: &Cx<State>, badge: &ArticleStatusBadge) -> El {
    let t = tok(cx);
    let (label, fg, bg) = match badge.status {
        ArticleStatus::Ok => ("Full text", t.status_success_fg, t.status_success_fg.alpha(0.12)),
        ArticleStatus::Partial => ("Partial", t.share_amber, t.share_amber.alpha(0.12)),
        ArticleStatus::Paywalled => ("Paywalled", t.share_amber, t.share_amber.alpha(0.12)),
        ArticleStatus::Login => ("Login wall", t.share_amber, t.share_amber.alpha(0.12)),
        ArticleStatus::Blocked => ("Blocked", t.status_danger_fg, t.status_danger_fg.alpha(0.12)),
        ArticleStatus::NotFound | ArticleStatus::Gone => ("Unavailable", t.fg_tertiary, t.bg_layer_2),
        ArticleStatus::Timeout => ("Timeout", t.share_amber, t.share_amber.alpha(0.12)),
        ArticleStatus::NotArticle => ("Summary only", t.fg_secondary, t.bg_layer_2),
        ArticleStatus::TooLarge => ("Too large", t.fg_tertiary, t.bg_layer_2),
        ArticleStatus::Error => ("Fetch error", t.status_danger_fg, t.status_danger_fg.alpha(0.12)),
    };
    row()
        .items_center()
        .px(6.0)
        .py(1.5)
        .radius(radius::FULL)
        .fill(bg)
        .child(
            text(label)
                .font(text_px(10.0, 12.5, weight::MEDIUM))
                .color(fg),
        )
}

fn trigger_frontpage_get(s: &mut State, reference: String) {
    s.deck.frontpage_loading = true;
    s.deck.view.frontpage_error = None;
    s.rpc.call::<methods::FrontpageGet>((reference,), |st, res, _tx| {
        st.deck.frontpage_loading = false;
        match res {
            Ok(fp) => {
                st.deck.frontpage = Some(fp);
            }
            Err(err) => {
                st.deck.view.frontpage_error = Some(err.to_string());
            }
        }
    });
}

fn trigger_frontpage_search(s: &mut State) {
    let q = s.deck.view.frontpage_search_edit.text.trim().to_string();
    s.deck.frontpage_query = q.clone();
    if q.is_empty() {
        s.deck.view.frontpage_search_results = None;
        s.deck.view.frontpage_search_loading = false;
        return;
    }
    s.deck.view.frontpage_search_loading = true;
    s.deck.view.frontpage_error = None;
    s.rpc.call::<methods::FrontpageSearch>(
        (Some(q), None, None, None, None, None, None, Some(25)),
        |st, res, _tx| {
            st.deck.view.frontpage_search_loading = false;
            match res {
                Ok(sr) => st.deck.view.frontpage_search_results = Some(sr),
                Err(err) => st.deck.view.frontpage_error = Some(err.to_string()),
            }
        },
    );
}

fn frontpage_story_card(
    s: &State,
    cx: &mut Cx<State>,
    story: &RecordStoryInput,
    is_lead: bool,
) -> El {
    let t = tok(cx);
    let is_read = s.deck.view.frontpage_read_refs.contains(&story.id);
    let cite_count = story.items.len();

    let mut card = col()
        .key(format!("fp/story/{}", story.id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .padding(if is_lead { 18.0 } else { 14.0 })
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if is_lead {
                t.fg_accent.alpha(0.35)
            } else {
                t.border_subtle
            },
        )
        .hover_border(t.border_strong);

    if is_read {
        card = card.dim(0.68);
    }

    // Top badges row
    let mut top = row().w_full().items_center().gap(6.0);
    if is_lead {
        top = top.child(
            text("LEAD STORY")
                .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                .color(t.fg_accent)
                .px(6.0)
                .py(1.5)
                .radius(4.0)
                .fill(t.fg_accent.alpha(0.12)),
        );
    }
    if cite_count > 0 {
        top = top.child(
            text(format!(
                "{cite_count} {}",
                if cite_count == 1 { "source" } else { "sources" }
            ))
            .font(text_px(10.5, 13.0, weight::MEDIUM))
            .color(t.fg_secondary)
            .px(6.0)
            .py(1.5)
            .radius(radius::FULL)
            .fill(t.bg_layer_2),
        );
    }
    if is_read {
        top = top.child(
            text("Read")
                .font(text_px(10.0, 12.5, weight::MEDIUM))
                .color(t.status_success_fg)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.status_success_fg.alpha(0.10)),
        );
    }
    top = top.child(spacer());

    let sid_read = story.id.clone();
    top = top.child(
        button_with(
            cx,
            format!("fp/story-read/{}", story.id),
            btn_icon_label(
                icons::check(11.0, if is_read { t.status_success_fg } else { t.fg_secondary }),
                if is_read { "Unread" } else { "Mark read" },
            ),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            if st.deck.view.frontpage_read_refs.contains(&sid_read) {
                st.deck.view.frontpage_read_refs.remove(&sid_read);
            } else {
                st.deck.view.frontpage_read_refs.insert(sid_read.clone());
            }
        }),
    );

    let headline_for_ask = story.headline.clone();
    top = top.child(
        button_with(
            cx,
            format!("fp/story-ask/{}", story.id),
            btn_icon_label(icons::message_square(11.0, t.fg_secondary), "Ask"),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            frontpage_ask::ask(
                st,
                &format!("Tell me more about: {headline_for_ask}"),
                tx,
            );
        }),
    );

    card = card.child(top);

    // Headline (clicking opens Story detail via FrontpageGet)
    let sid_open = story.id.clone();
    card = card.child(
        row()
            .w_full()
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(
                text(story.headline.clone())
                    .font(if is_lead {
                        text_lg(weight::SEMIBOLD)
                    } else {
                        text_base(weight::SEMIBOLD)
                    })
                    .color(t.fg_primary)
                    .wrap(),
            )
            .on_press(move |st: &mut State, _tx: &mut Tx| {
                st.deck.view.frontpage_read_refs.insert(sid_open.clone());
                trigger_frontpage_get(st, sid_open.clone());
            }),
    );

    if let Some(ref dek) = story.dek {
        if !dek.trim().is_empty() {
            card = card.child(
                text(dek.clone())
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }
    }

    // Cited sentences
    if !story.sentences.is_empty() {
        let mut sents = col().w_full().gap(5.0);
        for (i, sent) in story.sentences.iter().enumerate() {
            let mut srow = col().key(format!("fp/sent/{}/{i}", story.id)).w_full().gap(3.0);
            srow = srow.child(
                text(sent.text.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_primary)
                    .wrap(),
            );
            if !sent.items.is_empty() {
                let mut cites = row().items_center().flex_wrap().gap(4.0);
                for (ci, item_ref) in sent.items.iter().enumerate() {
                    let iref = item_ref.clone();
                    cites = cites.child(
                        row()
                            .key(format!("fp/cite/{}/{i}/{ci}", story.id))
                            .items_center()
                            .px(5.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.bg_layer_2)
                            .border(1.0, t.border_subtle)
                            .hover_fill(t.bg_layer_3)
                            .cursor(Cursor::Pointer)
                            .focusable(true)
                            .press_on_return()
                            .child(
                                text(format!("[{}]", ci + 1))
                                    .font(text_xs_mono(weight::MEDIUM))
                                    .color(t.fg_accent),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                trigger_frontpage_get(st, iref.clone());
                            }),
                    );
                }
                srow = srow.child(cites);
            }
            sents = sents.child(srow);
        }
        card = card.child(sents);
    }

    card
}

/// Frozen seam: renders the standalone `/frontpage` daily edition surface.
pub fn view_frontpage(
    s: &State,
    cx: &mut Cx<State>,
    _anchor: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let win_w = cx.window_size().0;
    let two_col = win_w >= 820.0;

    let mut root = col()
        .key("deck/frontpage/root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_page);

    if !host.is_tiled() {
        if let Some(back) = origin_back_band(s, cx, host) {
            root = root.child(back);
        }
    }

    // Edition metadata for header
    let edition_meta = match s.deck.frontpage.as_ref() {
        Some(FrontpageGetResult::Edition {
            n,
            at,
            model,
            cost_usd,
            ..
        }) => Some((
            format!("Edition #{n}"),
            format_relative_iso(at),
            model.clone(),
            *cost_usd,
        )),
        Some(FrontpageGetResult::Story { edition, .. }) => Some((
            format!("Edition #{}", edition.n),
            format_relative_iso(&edition.at),
            edition.model.clone(),
            None,
        )),
        _ => None,
    };

    // Header
    let mut header = row()
        .key("deck/frontpage/header")
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(10.0)
        .px(24.0)
        .py(14.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(icons::newspaper(18.0, t.fg_primary))
        .child(
            text("Front Page")
                .font(text_base(weight::SEMIBOLD))
                .color(t.fg_primary),
        );

    if let Some((ed_num, rel, model, cost)) = edition_meta {
        header = header
            .child(
                text(ed_num)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_accent)
                    .px(7.0)
                    .py(2.0)
                    .radius(radius::FULL)
                    .fill(t.fg_accent.alpha(0.12)),
            )
            .child(
                text(rel)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        if let Some(m) = model {
            header = header.child(
                text(m)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .px(6.0)
                    .py(1.5)
                    .radius(4.0)
                    .fill(t.bg_layer_2),
            );
        }
        if let Some(usd) = cost {
            header = header.child(
                text(format!("${usd:.3}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
    }

    header = header
        .child(spacer())
        .child(
            button_with(
                cx,
                "deck/frontpage/refresh",
                btn_icon_label(
                    icons::refresh_cw(12.0, t.fg_secondary),
                    if s.deck.frontpage_loading {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    },
                ),
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .disabled(s.deck.frontpage_loading),
            )
            .on_press(|st: &mut State, tx: &mut Tx| {
                frontpage_rpc::ensure_loaded(st, tx);
                trigger_frontpage_get(st, "latest".to_string());
            }),
        )
        .child(
            button_with(
                cx,
                "deck/frontpage/settings-btn",
                btn_icon_label(icons::settings_2(12.0, t.fg_secondary), "Settings"),
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
            )
            .on_press(|st: &mut State, _tx: &mut Tx| {
                st.deck.frontpage_settings_open = true;
                st.ui.open("deck/frontpage-settings-modal");
            }),
        );

    root = root.child(header);

    // Search + Filter + Inline Ask toolbar
    let search_input = input_with(
        cx,
        "deck/frontpage/search-input",
        &s.deck.view.frontpage_search_edit,
        InputProps::default()
            .placeholder("Search stories & sources…")
            .a11y_label("Search Front Page"),
    )
    .h(32.0)
    .grow(1.0)
    .on_edit(|st: &mut State| &mut st.deck.view.frontpage_search_edit)
    .on_submit(|st: &mut State, _tx: &mut Tx| {
        trigger_frontpage_search(st);
    });

    let ask_input = input_with(
        cx,
        "deck/frontpage/ask-input",
        &s.deck.view.frontpage_ask_edit,
        InputProps::default()
            .placeholder("Ask Front Page anything about today's edition…")
            .a11y_label("Ask Front Page"),
    )
    .h(32.0)
    .grow(1.0)
    .on_edit(|st: &mut State| &mut st.deck.view.frontpage_ask_edit)
    .on_submit(|st: &mut State, tx: &mut Tx| {
        let q = st.deck.view.frontpage_ask_edit.text.trim().to_string();
        if !q.is_empty() {
            st.deck.view.frontpage_ask_edit = TextEdit::new("");
            frontpage_ask::ask(st, &q, tx);
        }
    });

    let mut filter_bar = row().w_full().items_center().flex_wrap().gap(6.0);
    for (fkey, flabel) in [
        (None, "All"),
        (Some("unread"), "Unread"),
        (Some("cited"), "Multi-source"),
    ] {
        let active = s.deck.view.frontpage_filter.as_deref() == fkey;
        let fkey_owned = fkey.map(str::to_owned);
        filter_bar = filter_bar.child(
            row()
                .key(format!("fp/filter/{flabel}"))
                .items_center()
                .px(9.0)
                .py(3.5)
                .radius(radius::FULL)
                .fill(if active {
                    t.fg_accent.alpha(0.14)
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if active {
                        t.fg_accent.alpha(0.50)
                    } else {
                        t.border_subtle
                    },
                )
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .child(
                    text(flabel)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if active { t.fg_accent } else { t.fg_secondary }),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.deck.view.frontpage_filter = fkey_owned.clone();
                }),
        );
    }

    let mut content = col()
        .key("deck/frontpage/content")
        .w_full()
        .max_w(1040.0)
        .gap(16.0)
        .px(24.0)
        .py(20.0);

    // Toolbar block (Search + Ask + Filter chips)
    content = content.child(
        col()
            .w_full()
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .flex_wrap()
                    .gap(8.0)
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(220.0)
                            .items_center()
                            .gap(6.0)
                            .child(search_input)
                            .child(
                                button_with(
                                    cx,
                                    "deck/frontpage/search-btn",
                                    ButtonContent::Icon(icons::search(13.0, t.fg_secondary)),
                                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
                                )
                                .h(32.0)
                                .on_press(|st: &mut State, _tx: &mut Tx| {
                                    trigger_frontpage_search(st);
                                }),
                            ),
                    )
                    .child(
                        row()
                            .grow(1.2)
                            .min_w(260.0)
                            .items_center()
                            .gap(6.0)
                            .child(ask_input)
                            .child(
                                button_with(
                                    cx,
                                    "deck/frontpage/ask-btn",
                                    btn_icon_label(
                                        icons::send(12.0, t.primary_foreground),
                                        "Ask",
                                    ),
                                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
                                )
                                .h(32.0)
                                .on_press(|st: &mut State, tx: &mut Tx| {
                                    let q = st
                                        .deck
                                        .view
                                        .frontpage_ask_edit
                                        .text
                                        .trim()
                                        .to_string();
                                    if !q.is_empty() {
                                        st.deck.view.frontpage_ask_edit = TextEdit::new("");
                                        frontpage_ask::ask(st, &q, tx);
                                    }
                                }),
                            ),
                    ),
            )
            .child(filter_bar),
    );

    if let Some(ref err) = s.deck.view.frontpage_error {
        content = content.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.status_danger_fg.alpha(0.10))
                .border(1.0, t.status_danger_fg.alpha(0.30))
                .child(icons::alert_circle(14.0, t.status_danger_fg))
                .child(
                    text(err.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                ),
        );
    }

    // Active search results panel
    if let Some(ref sr) = s.deck.view.frontpage_search_results {
        let mut sr_box = col()
            .key("fp/search-results")
            .w_full()
            .gap(8.0)
            .padding(14.0)
            .radius(radius::LG)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        text(format!(
                            "Search results: {} matches (last {} days)",
                            sr.total, sr.kept_days
                        ))
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary),
                    )
                    .child(
                        button_with(
                            cx,
                            "fp/search-clear",
                            ButtonContent::from("Clear search"),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                        )
                        .on_press(|st: &mut State, _tx: &mut Tx| {
                            st.deck.view.frontpage_search_results = None;
                            st.deck.view.frontpage_search_edit = TextEdit::new("");
                            st.deck.frontpage_query.clear();
                        }),
                    ),
            );

        if sr.rows.is_empty() {
            sr_box = sr_box.child(
                text("No stories or feed items matched your query.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        } else {
            for r in &sr.rows {
                let r_ref = r.r#ref.clone();
                let mut r_card = col()
                    .key(format!("fp/sr/{}", r.r#ref))
                    .w_full()
                    .gap(4.0)
                    .padding(10.0)
                    .radius(radius::SM)
                    .fill(t.bg_page)
                    .border(1.0, t.border_subtle)
                    .hover_border(t.border_strong)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        trigger_frontpage_get(st, r_ref.clone());
                    });

                let mut top = row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text(r.title.clone())
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(r.kind.clone())
                            .font(text_px(10.0, 12.5, weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .px(5.0)
                            .py(1.0)
                            .radius(4.0)
                            .fill(t.bg_layer_2),
                    );
                if let Some(ref badge) = r.article {
                    top = top.child(article_badge_el(cx, badge));
                }
                r_card = r_card.child(top);
                if !r.snippet.trim().is_empty() {
                    r_card = r_card.child(
                        text(r.snippet.clone())
                            .font(text_px(11.5, 16.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    );
                }
                sr_box = sr_box.child(r_card);
            }
        }
        content = content.child(sr_box);
    }

    // Main FrontpageGetResult body
    match s.deck.frontpage.as_ref() {
        None if s.deck.frontpage_loading => {
            content = content.child(
                col()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(10.0)
                    .py(56.0)
                    .child(icons::newspaper(24.0, t.fg_tertiary))
                    .child(
                        text("Loading today's Front Page…")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        }
        None => {
            let host_decks = host.clone();
            content = content.child(
                col()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(12.0)
                    .py(64.0)
                    .px(24.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(icons::newspaper(26.0, t.fg_tertiary))
                    .child(
                        text("No Front Page edition yet")
                            .font(text_base(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text("Configure feeds in Front Page settings or create a Front Page Deck from /decks to generate your daily edition.")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .max_w(440.0)
                            .wrap(),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(
                                button_with(
                                    cx,
                                    "fp/empty-settings",
                                    btn_icon_label(
                                        icons::settings_2(12.0, t.primary_foreground),
                                        "Configure feeds",
                                    ),
                                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm),
                                )
                                .on_press(|st: &mut State, _tx: &mut Tx| {
                                    st.deck.frontpage_settings_open = true;
                                    st.ui.open("deck/frontpage-settings-modal");
                                }),
                            )
                            .child(
                                button_with(
                                    cx,
                                    "fp/empty-decks",
                                    ButtonContent::from("Browse Decks"),
                                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
                                )
                                .on_press(move |st: &mut State, tx: &mut Tx| {
                                    navigate_in_host(st, &host_decks, "/decks", tx);
                                }),
                            ),
                    ),
            );
        }
        Some(FrontpageGetResult::Edition {
            lead,
            stories,
            briefs,
            withheld,
            ..
        }) => {
            let filter_match = |st_item: &RecordStoryInput| -> bool {
                match s.deck.view.frontpage_filter.as_deref() {
                    None => true,
                    Some("unread") => !s.deck.view.frontpage_read_refs.contains(&st_item.id),
                    Some("cited") => st_item.items.len() >= 2,
                    Some(_) => true,
                }
            };

            if let Some(lead_story) = lead {
                if filter_match(lead_story) {
                    content = content.child(frontpage_story_card(s, cx, lead_story, true));
                }
            }

            let filtered_stories: Vec<&RecordStoryInput> =
                stories.iter().filter(|st_item| filter_match(st_item)).collect();
            if !filtered_stories.is_empty() {
                let tracks: &[GridTrack] = if two_col {
                    &[GridTrack::fr(1.0), GridTrack::fr(1.0)]
                } else {
                    &[GridTrack::fr(1.0)]
                };
                let mut grid = col().w_full().grid_columns(tracks).gap(12.0);
                for st_item in filtered_stories {
                    grid = grid.child(frontpage_story_card(s, cx, st_item, false));
                }
                content = content.child(grid);
            }

            if !briefs.is_empty() {
                let mut brief_list = col()
                    .w_full()
                    .gap(8.0)
                    .padding(14.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(
                        text("Briefs")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_secondary),
                    );
                for (i, br) in briefs.iter().enumerate() {
                    let mut brow = row()
                        .key(format!("fp/brief/{i}"))
                        .w_full()
                        .items_start()
                        .gap(8.0)
                        .child(
                            el().w(5.0)
                                .h(5.0)
                                .mt(6.0)
                                .radius(radius::FULL)
                                .fill(t.fg_tertiary),
                        )
                        .child(
                            text(br.text.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_primary)
                                .grow(1.0)
                                .min_w(0.0)
                                .wrap(),
                        );
                    if let Some(first_ref) = br.items.first().cloned() {
                        brow = brow.child(
                            button_with(
                                cx,
                                format!("fp/brief-cite/{i}"),
                                ButtonContent::from(format!("{} src", br.items.len())),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                trigger_frontpage_get(st, first_ref.clone());
                            }),
                        );
                    }
                    brief_list = brief_list.child(brow);
                }
                content = content.child(brief_list);
            }

            if *withheld > 0 {
                content = content.child(
                    text(format!(
                        "{withheld} lower-signal items were withheld from this edition."
                    ))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
                );
            }
        }
        Some(FrontpageGetResult::Story {
            headline,
            dek,
            sentences,
            items,
            history,
            ..
        }) => {
            let mut detail_card = col()
                .w_full()
                .gap(12.0)
                .padding(18.0)
                .radius(radius::LG)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            button_with(
                                cx,
                                "fp/story-back",
                                btn_icon_label(
                                    icons::arrow_left(12.0, t.fg_secondary),
                                    "Back to edition",
                                ),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                            )
                            .on_press(|st: &mut State, _tx: &mut Tx| {
                                trigger_frontpage_get(st, "latest".to_string());
                            }),
                        ),
                )
                .child(
                    text(headline.clone())
                        .font(text_lg(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .wrap(),
                );

            if let Some(d) = dek {
                detail_card = detail_card.child(
                    text(d.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                );
            }

            for (i, sent) in sentences.iter().enumerate() {
                detail_card = detail_card.child(
                    text(sent.text.clone())
                        .key(format!("fp/story-det-s/{i}"))
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                );
            }

            if !items.is_empty() {
                let mut src_col = col()
                    .w_full()
                    .gap(8.0)
                    .pt(10.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .child(
                        text(format!("Sources ({})", items.len()))
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_secondary),
                    );
                for it in items {
                    let link_open = it.link.clone();
                    let iref_open = it.r#ref.clone();
                    let mut irow = row()
                        .key(format!("fp/story-src/{}", it.r#ref))
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(radius::SM)
                        .fill(t.bg_page)
                        .border(1.0, t.border_subtle)
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    text(it.title.clone())
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.fg_primary)
                                        .truncate()
                                        .min_w(0.0),
                                )
                                .child(
                                    text(it.feed.clone())
                                        .font(text_px(10.5, 13.0, weight::NORMAL))
                                        .color(t.fg_tertiary),
                                ),
                        );
                    if let Some(ref b) = it.article {
                        irow = irow.child(article_badge_el(cx, b));
                    }
                    irow = irow
                        .child(
                            button_with(
                                cx,
                                format!("fp/src-inspect/{}", it.r#ref),
                                ButtonContent::from("Inspect"),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                            )
                            .on_press(move |st: &mut State, _tx: &mut Tx| {
                                trigger_frontpage_get(st, iref_open.clone());
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                format!("fp/src-open/{}", it.r#ref),
                                ButtonContent::Icon(icons::external_link(12.0, t.fg_secondary)),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                            )
                            .on_press(move |_st: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url(&link_open);
                            }),
                        );
                    src_col = src_col.child(irow);
                }
                detail_card = detail_card.child(src_col);
            }

            if !history.is_empty() {
                let mut hcol = col()
                    .w_full()
                    .gap(4.0)
                    .pt(10.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .child(
                        text("Earlier editions")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_secondary),
                    );
                for h in history {
                    hcol = hcol.child(
                        text(format!("Edition #{}: {}", h.edition, h.headline))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .wrap(),
                    );
                }
                detail_card = detail_card.child(hcol);
            }

            content = content.child(detail_card);
        }
        Some(FrontpageGetResult::Item {
            title,
            link,
            summary,
            summary_only,
            article,
            feeds,
            cited_in,
            ..
        }) => {
            let link_url = link.clone();
            let mut item_card = col()
                .w_full()
                .gap(10.0)
                .padding(18.0)
                .radius(radius::LG)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            button_with(
                                cx,
                                "fp/item-back",
                                btn_icon_label(
                                    icons::arrow_left(12.0, t.fg_secondary),
                                    "Back to edition",
                                ),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs),
                            )
                            .on_press(|st: &mut State, _tx: &mut Tx| {
                                trigger_frontpage_get(st, "latest".to_string());
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                "fp/item-open-link",
                                btn_icon_label(
                                    icons::external_link(12.0, t.fg_secondary),
                                    "Open source URL",
                                ),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs),
                            )
                            .on_press(move |_st: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url(&link_url);
                            }),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .flex_wrap()
                        .gap(8.0)
                        .child(
                            text(title.clone())
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .wrap(),
                        ),
                );

            let mut meta_row = row().items_center().flex_wrap().gap(6.0);
            if let Some(b) = article {
                meta_row = meta_row.child(article_badge_el(cx, b));
            }
            if *summary_only {
                meta_row = meta_row.child(
                    text("Summary only")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.fg_secondary)
                        .px(6.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2),
                );
            }
            for f in feeds {
                meta_row = meta_row.child(
                    text(f.name.clone())
                        .font(text_px(10.5, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .px(6.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2),
                );
            }
            item_card = item_card.child(meta_row);

            if !summary.trim().is_empty() {
                item_card = item_card.child(
                    text(summary.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                );
            }

            if !cited_in.is_empty() {
                let mut ccol = col()
                    .w_full()
                    .gap(4.0)
                    .pt(8.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .child(
                        text("Cited in")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_secondary),
                    );
                for c in cited_in {
                    let detail = if !c.sentence.trim().is_empty() {
                        c.sentence.trim()
                    } else if let Some(ref story) = c.story {
                        story.as_str()
                    } else {
                        c.section.as_str()
                    };
                    let label = if !c.section.trim().is_empty() && detail != c.section.as_str() {
                        format!("Edition #{} ({}) — {}", c.edition, c.section.trim(), detail)
                    } else {
                        format!("Edition #{} — {}", c.edition, detail)
                    };
                    ccol = ccol.child(
                        text(label)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    );
                }
                item_card = item_card.child(ccol);
            }

            content = content.child(item_card);
        }
        Some(FrontpageGetResult::NotFound { status, why, .. }) => {
            content = content.child(
                col()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .gap(10.0)
                    .py(48.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(
                        text(format!("Front Page reference ({status})"))
                            .font(text_sm(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text(why.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    )
                    .child(
                        button_with(
                            cx,
                            "fp/notfound-latest",
                            ButtonContent::from("Back to latest edition"),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
                        )
                        .on_press(|st: &mut State, _tx: &mut Tx| {
                            trigger_frontpage_get(st, "latest".to_string());
                        }),
                    ),
            );
        }
    }

    root = root.child(
        col()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .items_center()
            .scroll(ScrollSpec::default())
            .child(content),
    );

    if let Some(settings_modal) = frontpage_settings::view(s, cx) {
        root = root.child(settings_modal);
    }

    root
}
