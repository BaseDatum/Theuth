//! Memory Panel & Header Memory Badge — ports `crates/desktop/ui/src/components/chat/MemoryPanel.tsx`:
//! - Mode selector (`Epochs`, `Fractal context`, `Log`) via `SetSessionMemory`
//! - Harvester status chip (`SessionKnowledgeHarvester`)
//! - `Facts` / `Episodes` / `Epochs` tabs with item pin/remove controls
//! - Fractal tree `LineNode` expansion (`EndlessZoom`), `Recall` (`EndlessRecall`),
//!   `ViewSize` (`SetSessionViewBytes`), `TailSize` (`SetSessionTail`), `TailBar`,
//!   `Ledger`, `Live`, `BacklogRow` (`EndlessPause`), `Failing` (`EndlessRetry` / `EndlessFold`),
//!   `Progress` backfill bar, and `MemoryFooter` stats.
//!
//! Lane: `session-header`. Frozen seam: [`view`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::{memory_mode_label, memory_mode_summary};
use crate::session::{EntryKind, OpenSheet};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, SelectOption, SelectProps, SelectSize,
    badge, button_with, select_with,
};
use crate::wire::methods::{
    EndlessFold, EndlessPause, EndlessRecall, EndlessRetry, EndlessZoom,
    SessionKnowledgeHarvester as SessionKnowledgeHarvesterMethod, SessionMemory as SessionMemoryMethod,
    SetSessionCompactorEffort, SetSessionCompactorModel, SetSessionMemory, SetSessionTail,
    SetSessionViewBytes,
};
use crate::wire::types::{
    CompactorProfile, EndlessStats, GuardTrips, LedgerStatus, MemoryMode,
    SessionKnowledgeHarvester, SessionMemory, TailMode, TailOverride, ViewLine,
};

// ---------------------------------------------------------------------------
// Tabs & local panel state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MemoryTab {
    #[default]
    Episodes,
    Facts,
    Epochs,
}

impl MemoryTab {
    pub const ALL: [Self; 3] = [Self::Facts, Self::Episodes, Self::Epochs];

    pub fn label(self) -> &'static str {
        match self {
            Self::Facts => "Facts",
            Self::Episodes => "Episodes",
            Self::Epochs => "Epochs",
        }
    }
}

#[derive(Clone, Debug, Default)]
struct MemoryUiState {
    tab: MemoryTab,
    expanded_nodes: BTreeSet<(u64, u64)>,
    zoom_children: BTreeMap<(u64, u64), Vec<ViewLine>>,
    zoom_loading: BTreeSet<(u64, u64)>,
    recall_results: Vec<ViewLine>,
    recall_loading: bool,
    recall_ran: bool,
    pinned_items: BTreeSet<String>,
    removed_items: BTreeSet<String>,
    busy_action: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct MemoryCache {
    data: BTreeMap<String, SessionMemory>,
    harvester: BTreeMap<String, SessionKnowledgeHarvester>,
    loading: BTreeSet<String>,
    fetched: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    ui: BTreeMap<String, MemoryUiState>,
}

fn cache() -> &'static Mutex<MemoryCache> {
    static CACHE: OnceLock<Mutex<MemoryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(MemoryCache::default()))
}

fn with_cache<R>(f: impl FnOnce(&mut MemoryCache) -> R) -> R {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn bump_ui(s: &mut State, tag: &str) {
    s.ui.toggle(format!("session-memory/rev/{tag}"));
}

// ---------------------------------------------------------------------------
// RPC fetching & seeding
// ---------------------------------------------------------------------------

pub fn fetch_memory(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.loading.contains(session_id) {
            return false;
        }
        if !force && c.fetched.contains(session_id) {
            return false;
        }
        c.loading.insert(session_id.to_owned());
        c.errors.remove(session_id);
        true
    });
    if !should_run {
        return;
    }

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc
        .call::<SessionMemoryMethod>((sid.clone(),), move |s, res, _tx| {
            with_cache(|c| {
                c.loading.remove(&sid_cb);
                c.fetched.insert(sid_cb.clone());
                match res {
                    Ok(mem) => {
                        c.errors.remove(&sid_cb);
                        c.data.insert(sid_cb.clone(), mem);
                    }
                    Err(e) => {
                        c.errors.insert(sid_cb.clone(), e.message);
                    }
                }
            });
            bump_ui(s, "memory");
        });

    let sid_h = sid.clone();
    s.rpc
        .call::<SessionKnowledgeHarvesterMethod>((sid,), move |s, res, _tx| {
            if let Ok(h) = res {
                with_cache(|c| {
                    c.harvester.insert(sid_h.clone(), h);
                });
                bump_ui(s, "harvester");
            }
        });
}

pub fn seed_memory(session_id: &str, mem: SessionMemory) {
    with_cache(|c| {
        c.data.insert(session_id.to_owned(), mem);
        c.fetched.insert(session_id.to_owned());
        c.errors.remove(session_id);
    });
}

pub fn seed_harvester(session_id: &str, harvester: SessionKnowledgeHarvester) {
    with_cache(|c| {
        c.harvester.insert(session_id.to_owned(), harvester);
    });
}

fn synthesize_memory(s: &State, session_id: &str) -> SessionMemory {
    let summary = s
        .sidebar
        .store
        .index
        .get(session_id, &s.sidebar.store.sessions)
        .or_else(|| s.sidebar.store.sessions.iter().find(|x| x.id == session_id));
    let slice = s.session.slices.get(session_id);
    let mode = summary
        .map(|sm| sm.memory)
        .unwrap_or_else(|| match slice.and_then(|sl| sl.mode.as_deref()) {
            Some("endless") | Some("fractal") => MemoryMode::Endless,
            Some("log") => MemoryMode::Log,
            _ => MemoryMode::Epochs,
        });
    let units = slice.map(|sl| sl.entries.len() as u64).unwrap_or(0);
    let mut lines = Vec::new();
    if let Some(sl) = slice {
        for (i, e) in sl.entries.iter().take(6).enumerate() {
            let preview = match &e.kind {
                EntryKind::User { text: t, .. } => format!("User: {t}"),
                EntryKind::Assistant { text: t, .. } => format!("Assistant: {t}"),
                EntryKind::Compacted { summary, .. } => summary
                    .clone()
                    .unwrap_or_else(|| String::from("Compacted epoch head")),
                _ => continue,
            };
            lines.push(ViewLine {
                at: None,
                built: true,
                id: i as u64,
                level: 0,
                mechanical: false,
                n: 1,
                text: preview,
            });
        }
    }

    SessionMemory {
        backfill: None,
        backlog: None,
        drafts: 0,
        effort: None,
        effort_override: None,
        generation: 1,
        ledger: Some(LedgerStatus {
            artefacts: 2,
            bytes: 640,
            constraints: 1,
            decisions: 2,
            goals: 1,
            open_tasks: slice.map(|sl| sl.todos.len() as u32).unwrap_or(0),
            suggested: 0,
        }),
        mode,
        model: slice
            .and_then(|sl| sl.model.clone())
            .unwrap_or_else(|| String::from("default")),
        model_override: None,
        model_source: String::from("settings"),
        profile: CompactorProfile::Standard,
        profile_reason: String::new(),
        settling: false,
        spend_today_usd: 0.0,
        stalled: None,
        stats: EndlessStats {
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            calls: 0,
            guard_trips: GuardTrips::default(),
            input_tokens: 0,
            output_tokens: 0,
            usd_estimate: 0.0,
        },
        tail_bytes: 12_400,
        tail_high: 64_000,
        tail_low: 24_000,
        tail_mode: TailMode::Scaled,
        tail_override: None,
        tools_pending: false,
        unbuilt: 0,
        units,
        view: lines,
        view_bytes: 16_384,
        zooms: 0,
    }
}

// ---------------------------------------------------------------------------
// Header badge helper (`MemoryBadge` in `MemoryPanel.tsx`)
// ---------------------------------------------------------------------------

/// Lightweight signature for `view_memory_badge` used by `header::view` memoization.
pub(crate) fn badge_sig(s: &State, session_id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let cached = with_cache(|c| {
        c.data
            .get(session_id)
            .map(|m| (m.mode, m.settling, m.stalled.is_some()))
    });
    if let Some((mode, settling, stalled)) = cached {
        1u8.hash(&mut h);
        std::mem::discriminant(&mode).hash(&mut h);
        settling.hash(&mut h);
        stalled.hash(&mut h);
    } else if let Some(sm) = s
        .sidebar
        .store
        .index
        .get(session_id, &s.sidebar.store.sessions)
        .or_else(|| s.sidebar.store.sessions.iter().find(|x| x.id == session_id))
    {
        2u8.hash(&mut h);
        std::mem::discriminant(&sm.memory).hash(&mut h);
    } else {
        0u8.hash(&mut h);
    }
    h.finish()
}

/// Compact header badge (`∞` for Endless/Fractal, `log` for Log) that opens `OpenSheet::Memory`.
pub fn view_memory_badge(s: &State, cx: &Cx<State>, session_id: &str) -> Option<El> {
    let t = tok(cx);
    let mode = with_cache(|c| c.data.get(session_id).map(|m| m.mode)).or_else(|| {
        s.sidebar
            .store
            .index
            .get(session_id, &s.sidebar.store.sessions)
            .or_else(|| s.sidebar.store.sessions.iter().find(|x| x.id == session_id))
            .map(|sm| sm.memory)
    });

    let (glyph, label) = match mode {
        Some(MemoryMode::Endless) => ("∞", "Fractal context"),
        Some(MemoryMode::Log) => ("log", "Log memory"),
        _ => return None,
    };

    let settling = with_cache(|c| c.data.get(session_id).map(|m| m.settling).unwrap_or(false));
    let stalled = with_cache(|c| {
        c.data
            .get(session_id)
            .and_then(|m| m.stalled.as_ref())
            .is_some()
    });

    let (bg, fg) = if stalled {
        (t.status_warning_bg, t.status_warning_fg)
    } else if settling {
        (t.status_info_bg, t.status_info_fg)
    } else {
        (t.muted, t.muted_foreground)
    };

    let sid = session_id.to_owned();
    Some(
        row()
            .key(format!("session-header/{session_id}/memory-badge"))
            .role("button")
            .label(label)
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(bg)
            .hover(t.accent)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fetch_memory(s, &sid, false);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Memory));
            })
            .child(
                text(glyph)
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(fg),
            ),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `view` (`MemoryPanel.tsx`)
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let (cached, harvester, loading, err, ui_state) = with_cache(|c| {
        (
            c.data.get(session_id).cloned(),
            c.harvester.get(session_id).cloned(),
            c.loading.contains(session_id),
            c.errors.get(session_id).cloned(),
            c.ui.get(session_id).cloned().unwrap_or_default(),
        )
    });

    let mem = cached.unwrap_or_else(|| synthesize_memory(s, session_id));

    // Top row: Mode selector + Harvester status chip + Refresh button
    let mode_val = mode_to_str(mem.mode);
    let sid_mode = session_id.to_owned();
    let mode_select = select_with(
        s,
        cx,
        format!("memory-panel/{session_id}/mode"),
        Some(mode_val),
        vec![
            SelectOption::new("epochs", memory_mode_label(MemoryMode::Epochs)).into(),
            SelectOption::new("endless", memory_mode_label(MemoryMode::Endless)).into(),
            SelectOption::new("log", memory_mode_label(MemoryMode::Log)).into(),
        ],
        SelectProps::default()
            .size(SelectSize::Sm)
            .width(154.0)
            .a11y_label("Memory mode"),
        move |s: &mut State, val: String, _tx: &mut Tx| {
            let next_mode = match val.as_str() {
                "endless" => MemoryMode::Endless,
                "log" => MemoryMode::Log,
                _ => MemoryMode::Epochs,
            };
            let sid_cb = sid_mode.clone();
            s.rpc.call::<SetSessionMemory>(
                (sid_mode.clone(), next_mode, Some(false)),
                move |s, res, _tx| {
                    if let Ok(updated) = res {
                        with_cache(|c| {
                            c.data.insert(sid_cb.clone(), updated);
                        });
                        bump_ui(s, "mode");
                    }
                },
            );
        },
    );

    let harvester_chip = view_harvester_chip(cx, harvester.as_ref());

    let sid_ref = session_id.to_owned();
    let refresh_btn = button_with(
        cx,
        icons::refresh_cw(13.0, t.muted_foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("memory-panel/{session_id}/refresh"))
            .disabled(loading)
            .a11y_label("Refresh memory"),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_memory(s, &sid_ref, true);
    });

    let top_bar = row()
        .key(format!("memory-panel/{session_id}/top"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(icons::brain(15.0, t.chart_1))
                .child(mode_select),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(harvester_chip)
                .child(refresh_btn),
        );

    let mode_desc = text(memory_mode_summary(mem.mode))
        .font(text_px(11.0, 15.0, weight::NORMAL))
        .color(t.muted_foreground)
        .w_full()
        .wrap();

    // Tabs: Facts / Episodes / Epochs
    let mut tabs_row = row()
        .key(format!("memory-panel/{session_id}/tabs"))
        .w_full()
        .items_center()
        .gap(4.0)
        .padding(3.0)
        .radius(t.radius_md)
        .fill(t.muted.alpha(0.55));
    for tab in MemoryTab::ALL {
        let active = ui_state.tab == tab;
        let sid_t = session_id.to_owned();
        tabs_row = tabs_row.child(
            row()
                .key(format!("memory-panel/{session_id}/tab/{}", tab.label()))
                .role("tab")
                .grow(1.0)
                .center()
                .py(5.0)
                .px(8.0)
                .radius(t.radius_sm)
                .fill(if active { t.card } else { Color::TRANSPARENT })
                .hover(if active { t.card } else { t.accent.alpha(0.6) })
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.ui.entry(sid_t.clone()).or_default().tab = tab;
                    });
                    bump_ui(s, "tab");
                })
                .child(
                    text(tab.label())
                        .font(text_xs(if active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.foreground
                        } else {
                            t.muted_foreground
                        }),
                ),
        );
    }

    // Scrollable panel body
    let mut body = col()
        .key(format!("memory-panel/{session_id}/scroll"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if let Some(e) = err {
        body = body.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(t.radius_md)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::triangle_alert(14.0, t.status_danger_fg))
                .child(
                    text(e)
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Stalled / failing card (if any)
    if let Some(stalled) = mem.stalled.as_ref() {
        body = body.child(view_stalled_card(cx, session_id, stalled));
    }

    // Backfill progress bar (if active)
    if let Some(bf) = mem.backfill.as_ref() {
        body = body.child(view_backfill_bar(cx, bf));
    }

    // Backlog & pause/resume control (if present)
    if let Some(bl) = mem.backlog.as_ref() {
        body = body.child(view_backlog_row(cx, session_id, bl, mem.spend_today_usd));
    }

    // Tab content
    match ui_state.tab {
        MemoryTab::Facts => {
            body = body.child(view_facts_tab(cx, session_id, &mem, &ui_state));
        }
        MemoryTab::Episodes => {
            body = body.child(view_episodes_tab(cx, session_id, &mem, &ui_state));
        }
        MemoryTab::Epochs => {
            body = body.child(view_epochs_tab(cx, session_id, &mem));
        }
    }

    // Footer compactor totals
    body = body.child(view_memory_footer(cx, &mem));

    col()
        .key(format!("memory-panel/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top_bar)
        .child(mode_desc)
        .child(tabs_row)
        .child(body)
}

// ---------------------------------------------------------------------------
// Harvester chip & status cards
// ---------------------------------------------------------------------------

fn view_harvester_chip(cx: &Cx<State>, harvester: Option<&SessionKnowledgeHarvester>) -> El {
    let t = tok(cx);
    let label = match harvester.and_then(|h| h.model.as_deref()) {
        Some(m) if !m.is_empty() => match harvester.and_then(|h| h.effort.as_deref()) {
            Some(eff) if !eff.is_empty() => format!("Harvester · {m} ({eff})"),
            _ => format!("Harvester · {m}"),
        },
        _ => String::from("Harvester · auto"),
    };

    row()
        .items_center()
        .gap(5.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.status_info_bg)
        .border(1.0, t.status_info_border.alpha(0.4))
        .child(icons::sparkles(11.0, t.status_info_fg))
        .child(
            text(label)
                .font(text_px(10.0, 14.0, weight::MEDIUM))
                .color(t.status_info_fg)
                .truncate(),
        )
}

fn view_stalled_card(
    cx: &Cx<State>,
    session_id: &str,
    stalled: &crate::wire::types::Stalled,
) -> El {
    let t = tok(cx);
    let sid_retry = session_id.to_owned();
    let sid_fold = session_id.to_owned();

    col()
        .key(format!("memory-panel/{session_id}/stalled"))
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(t.radius_md)
        .fill(t.status_warning_bg)
        .border(1.0, t.status_warning_border)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::triangle_alert(14.0, t.status_warning_fg))
                .child(
                    text(format!(
                        "Compactor stalled ({} failure{}) · {}",
                        stalled.failures,
                        if stalled.failures == 1 { "" } else { "s" },
                        stalled.model
                    ))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.status_warning_fg),
                ),
        )
        .child(
            text(&stalled.error)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.status_warning_fg.alpha(0.9))
                .w_full()
                .wrap(),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    button_with(
                        cx,
                        "Retry now",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key(format!("memory-panel/{session_id}/retry")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let sid_cb = sid_retry.clone();
                        s.rpc
                            .call::<EndlessRetry>((sid_retry.clone(),), move |s, res, _tx| {
                                if let Ok(updated) = res {
                                    with_cache(|c| {
                                        c.data.insert(sid_cb.clone(), updated);
                                    });
                                    bump_ui(s, "retry");
                                }
                            });
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Trim now",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("memory-panel/{session_id}/fold-stalled")),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let sid_cb = sid_fold.clone();
                        s.rpc
                            .call::<EndlessFold>((sid_fold.clone(),), move |s, res, _tx| {
                                if let Ok(updated) = res {
                                    with_cache(|c| {
                                        c.data.insert(sid_cb.clone(), updated);
                                    });
                                    bump_ui(s, "fold");
                                }
                            });
                    }),
                ),
        )
}

fn view_backfill_bar(cx: &Cx<State>, bf: &crate::wire::types::Backfill) -> El {
    let t = tok(cx);
    let total = bf.total.max(1);
    let done = bf.done.min(total);
    let rem = total.saturating_sub(done);

    col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(format!("Backfilling history ({done} / {total})"))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    text(format!(
                        "~{}s · ~${:.2}",
                        bf.eta_secs, bf.usd_estimate
                    ))
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.muted_foreground),
                ),
        )
        .child(
            row()
                .w_full()
                .h(6.0)
                .radius(radius::FULL)
                .clip_rounded(radius::FULL)
                .fill(t.muted)
                .child(el().grow(done.max(1) as f32).h_full().fill(t.chart_1))
                .child(el().grow(rem as f32).h_full().fill(t.muted)),
        )
}

fn view_backlog_row(
    cx: &Cx<State>,
    session_id: &str,
    bl: &crate::wire::types::AgentBacklog,
    spend_today_usd: f64,
) -> El {
    let t = tok(cx);
    let sid = session_id.to_owned();
    let paused = bl.paused;
    let subtitle = if paused {
        match bl.paused_by.as_deref() {
            Some("spend") => format!(
                "Paused by daily spend cap (${:.2} today)",
                spend_today_usd
            ),
            _ => String::from("Settling paused by user"),
        }
    } else {
        format!(
            "{} line{} queued ({} folded) · ETA ~{}s",
            bl.lines,
            if bl.lines == 1 { "" } else { "s" },
            bl.folded,
            bl.eta_secs
        )
    };

    row()
        .key(format!("memory-panel/{session_id}/backlog"))
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .padding(10.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Settling backlog")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    text(subtitle)
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            button_with(
                cx,
                if paused { "Resume" } else { "Pause" },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("memory-panel/{session_id}/backlog-toggle")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid.clone();
                s.rpc
                    .call::<EndlessPause>((sid.clone(), !paused), move |s, res, _tx| {
                        if let Ok(updated) = res {
                            with_cache(|c| {
                                c.data.insert(sid_cb.clone(), updated);
                            });
                            bump_ui(s, "pause");
                        }
                    });
            }),
        )
}

// ---------------------------------------------------------------------------
// Tab 1: Facts (Ledger + pinned facts with remove/pin controls)
// ---------------------------------------------------------------------------

fn view_facts_tab(
    cx: &Cx<State>,
    session_id: &str,
    mem: &SessionMemory,
    ui_state: &MemoryUiState,
) -> El {
    let t = tok(cx);
    let mut wrap = col().w_full().min_w(0.0).gap(10.0);

    if let Some(ledger) = mem.ledger.as_ref() {
        let counters = [
            ("Goals", ledger.goals),
            ("Decisions", ledger.decisions),
            ("Constraints", ledger.constraints),
            ("Open tasks", ledger.open_tasks),
            ("Artefacts", ledger.artefacts),
            ("Suggested", ledger.suggested),
        ];
        let mut grid = row().w_full().flex_wrap().gap(6.0);
        for (label, count) in counters {
            grid = grid.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(t.radius_sm)
                    .fill(t.muted.alpha(0.5))
                    .child(
                        text(label)
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.muted_foreground),
                    )
                    .child(
                        text(count.to_string())
                            .font(text_xs_mono(weight::SEMIBOLD))
                            .color(t.foreground),
                    ),
            );
        }

        wrap = wrap.child(
            col()
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(t.radius_md)
                .fill(t.card)
                .border(1.0, t.border)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            text("State ledger")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.foreground),
                        )
                        .child(
                            text(format!("{} B frozen", ledger.bytes))
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.muted_foreground),
                        ),
                )
                .child(grid),
        );
    } else {
        wrap = wrap.child(
            col()
                .w_full()
                .padding(12.0)
                .radius(t.radius_md)
                .fill(t.card)
                .border(1.0, t.border)
                .child(
                    text("State ledger is off for this session mode.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    }

    // Fact items derived from built summary lines or recall hits, with Pin / Remove buttons
    let items: Vec<(String, String, String)> = mem
        .view
        .iter()
        .filter(|l| l.built)
        .enumerate()
        .map(|(i, l)| {
            (
                format!("fact-{}-{}", l.id, l.n),
                format!("L{} · #{}", l.level, i + 1),
                l.text.clone(),
            )
        })
        .filter(|(id, _, _)| !ui_state.removed_items.contains(id))
        .collect();

    if items.is_empty() {
        wrap = wrap.child(
            text("No extracted facts in memory yet.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    } else {
        for (item_id, tag, body) in items {
            let pinned = ui_state.pinned_items.contains(&item_id);
            wrap = wrap.child(memory_item_row(cx, session_id, &item_id, &tag, &body, pinned));
        }
    }

    wrap
}

// ---------------------------------------------------------------------------
// Tab 2: Episodes (Fractal tree LineNodes + Recall + ViewSize + TailBar)
// ---------------------------------------------------------------------------

fn view_episodes_tab(
    cx: &Cx<State>,
    session_id: &str,
    mem: &SessionMemory,
    ui_state: &MemoryUiState,
) -> El {
    let t = tok(cx);
    let mut wrap = col().w_full().min_w(0.0).gap(10.0);

    // Live status strip + Trim now + Recall trigger
    let sid_fold = session_id.to_owned();
    let sid_recall = session_id.to_owned();
    let mut status_pills = row().flex_wrap().items_center().gap(6.0);
    status_pills = status_pills.child(badge(
        cx,
        format!("{} units", mem.units),
        BadgeVariant::Secondary,
    ));
    status_pills = status_pills.child(badge(
        cx,
        format!("gen {}", mem.generation),
        BadgeVariant::Outline,
    ));
    if mem.settling {
        status_pills = status_pills.child(badge(cx, "Settling…", BadgeVariant::Default));
    }
    if mem.unbuilt > 0 {
        status_pills = status_pills.child(badge(
            cx,
            format!("{} unbuilt", mem.unbuilt),
            BadgeVariant::Outline,
        ));
    }
    if mem.drafts > 0 {
        status_pills = status_pills.child(badge(
            cx,
            format!("{} drafts", mem.drafts),
            BadgeVariant::Outline,
        ));
    }
    if mem.zooms > 0 {
        status_pills = status_pills.child(badge(
            cx,
            format!("{} zooms", mem.zooms),
            BadgeVariant::Outline,
        ));
    }
    if mem.tools_pending {
        status_pills = status_pills.child(badge(cx, "Tools pending trim", BadgeVariant::Outline));
    }

    wrap = wrap.child(
        row()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(8.0)
            .child(status_pills)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        button_with(
                            cx,
                            if ui_state.recall_loading {
                                "Recalling…"
                            } else {
                                "Recall recent"
                            },
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .key(format!("memory-panel/{session_id}/recall"))
                                .disabled(ui_state.recall_loading),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            with_cache(|c| {
                                let u = c.ui.entry(sid_recall.clone()).or_default();
                                u.recall_loading = true;
                            });
                            let sid_cb = sid_recall.clone();
                            s.rpc.call::<EndlessRecall>(
                                (sid_recall.clone(), String::from("*"), Some(8)),
                                move |s, res, _tx| {
                                    with_cache(|c| {
                                        let u = c.ui.entry(sid_cb.clone()).or_default();
                                        u.recall_loading = false;
                                        u.recall_ran = true;
                                        if let Ok(hits) = res {
                                            u.recall_results = hits;
                                        }
                                    });
                                    bump_ui(s, "recall");
                                },
                            );
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            "Trim now",
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .key(format!("memory-panel/{session_id}/trim")),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            let sid_cb = sid_fold.clone();
                            s.rpc
                                .call::<EndlessFold>((sid_fold.clone(),), move |s, res, _tx| {
                                    if let Ok(updated) = res {
                                        with_cache(|c| {
                                            c.data.insert(sid_cb.clone(), updated);
                                        });
                                        bump_ui(s, "fold");
                                    }
                                });
                        }),
                    ),
            ),
    );

    // TailBar gauge
    if mem.tail_high > 0 {
        let used = mem.tail_bytes.min(mem.tail_high);
        let rem = mem.tail_high.saturating_sub(used);
        let bar_color = if mem.tail_bytes >= mem.tail_high {
            t.status_warning_fg
        } else {
            t.chart_1
        };
        wrap = wrap.child(
            col()
                .w_full()
                .padding(10.0)
                .gap(5.0)
                .radius(t.radius_md)
                .fill(t.card)
                .border(1.0, t.border)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            text("Verbatim tail")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.foreground),
                        )
                        .child(
                            text(format!(
                                "{} / {} B ({})",
                                mem.tail_bytes,
                                mem.tail_high,
                                match mem.tail_mode {
                                    TailMode::Fixed => "fixed",
                                    TailMode::Scaled => "scaled",
                                }
                            ))
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.muted_foreground),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .h(6.0)
                        .radius(radius::FULL)
                        .clip_rounded(radius::FULL)
                        .fill(t.muted)
                        .child(el().grow(used.max(1) as f32).h_full().fill(bar_color))
                        .child(el().grow(rem as f32).h_full().fill(t.muted)),
                ),
        );
    }

    // Recall results (if any)
    if ui_state.recall_ran {
        let mut rec = col()
            .w_full()
            .padding(10.0)
            .gap(6.0)
            .radius(t.radius_md)
            .fill(t.card)
            .border(1.0, t.status_info_border.alpha(0.5))
            .child(
                text(format!("Recall results ({})", ui_state.recall_results.len()))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.status_info_fg),
            );
        if ui_state.recall_results.is_empty() {
            rec = rec.child(
                text("No matching memory lines returned.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.muted_foreground),
            );
        } else {
            for (idx, line) in ui_state.recall_results.iter().enumerate() {
                rec = rec.child(
                    text(format!("[L{} #{}] {}", line.level, line.id, line.text))
                        .key(format!("memory-panel/{session_id}/recall/{idx}"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                );
            }
        }
        wrap = wrap.child(rec);
    }

    // Fractal view lines (`LineNode`)
    let visible_lines: Vec<&ViewLine> = mem
        .view
        .iter()
        .filter(|l| !ui_state.removed_items.contains(&format!("ep-{}-{}", l.id, l.n)))
        .collect();

    if visible_lines.is_empty() {
        wrap = wrap.child(
            col()
                .w_full()
                .py(20.0)
                .items_center()
                .child(
                    text("No memory episodes recorded yet.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );
    } else {
        for line in visible_lines {
            wrap = wrap.child(view_line_node(cx, session_id, line, ui_state, 0));
        }
    }

    wrap
}

fn view_line_node(
    cx: &Cx<State>,
    session_id: &str,
    line: &ViewLine,
    ui_state: &MemoryUiState,
    depth: usize,
) -> El {
    let t = tok(cx);
    let node_id = (line.id, line.n);
    let item_key = format!("ep-{}-{}", line.id, line.n);
    let can_zoom = line.n > 1;
    let expanded = ui_state.expanded_nodes.contains(&node_id);
    let loading = ui_state.zoom_loading.contains(&node_id);
    let pinned = ui_state.pinned_items.contains(&item_key);

    let sid_zoom = session_id.to_owned();
    let sid_pin = session_id.to_owned();
    let key_pin = item_key.clone();
    let sid_rm = session_id.to_owned();
    let key_rm = item_key.clone();

    let mut header = row().w_full().min_w(0.0).items_center().gap(6.0);
    if can_zoom {
        header = header.child(
            el()
                .key(format!("mem-node/{session_id}/{}/{}/exp", line.id, line.n))
                .role("button")
                .size(20.0, 20.0)
                .center()
                .radius(4.0)
                .hover(t.accent)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let need_fetch = with_cache(|c| {
                        let u = c.ui.entry(sid_zoom.clone()).or_default();
                        if u.expanded_nodes.remove(&node_id) {
                            false
                        } else {
                            u.expanded_nodes.insert(node_id);
                            if !u.zoom_children.contains_key(&node_id) {
                                u.zoom_loading.insert(node_id);
                                true
                            } else {
                                false
                            }
                        }
                    });
                    if need_fetch {
                        let sid_cb = sid_zoom.clone();
                        s.rpc.call::<EndlessZoom>(
                            (sid_zoom.clone(), node_id.0, node_id.1),
                            move |s, res, _tx| {
                                with_cache(|c| {
                                    let u = c.ui.entry(sid_cb.clone()).or_default();
                                    u.zoom_loading.remove(&node_id);
                                    if let Ok(children) = res {
                                        u.zoom_children.insert(node_id, children);
                                    }
                                });
                                bump_ui(s, "zoom");
                            },
                        );
                    }
                    bump_ui(s, "zoom-toggle");
                })
                .child(if expanded {
                    icons::chevron_down(12.0, t.muted_foreground)
                } else {
                    icons::chevron_right(12.0, t.muted_foreground)
                }),
        );
    }

    let badge_text = if line.n > 1 {
        format!("L{} · {}u", line.level, line.n)
    } else {
        format!("#{}", line.id)
    };
    header = header.child(
        row()
            .px(5.0)
            .py(1.0)
            .radius(4.0)
            .fill(if line.built {
                t.chart_1.alpha(0.16)
            } else {
                t.muted
            })
            .child(
                text(badge_text)
                    .font(text_px(10.0, 14.0, weight::MEDIUM))
                    .color(if line.built {
                        t.chart_1
                    } else {
                        t.muted_foreground
                    }),
            ),
    );
    if line.mechanical {
        header = header.child(
            text("excerpt")
                .font(text_px(10.0, 14.0, weight::NORMAL))
                .color(t.muted_foreground),
        );
    }
    if let Some(at) = line.at.as_deref() {
        header = header.child(
            text(at)
                .font(text_px(10.0, 14.0, weight::NORMAL))
                .color(t.muted_foreground)
                .truncate(),
        );
    }

    // Spacer + Pin / Remove buttons
    header = header.child(el().grow(1.0)).child(
        row()
            .items_center()
            .gap(2.0)
            .child(
                button_with(
                    cx,
                    if pinned {
                        icons::pin_off(11.0, t.chart_1)
                    } else {
                        icons::pin(11.0, t.muted_foreground)
                    },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("mem-node/{session_id}/{}/{}/pin", line.id, line.n))
                        .a11y_label(if pinned { "Unpin item" } else { "Pin item" }),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        let u = c.ui.entry(sid_pin.clone()).or_default();
                        if !u.pinned_items.remove(&key_pin) {
                            u.pinned_items.insert(key_pin.clone());
                        }
                    });
                    bump_ui(s, "mem-pin");
                }),
            )
            .child(
                button_with(
                    cx,
                    icons::x(11.0, t.muted_foreground),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                        .key(format!("mem-node/{session_id}/{}/{}/rm", line.id, line.n))
                        .a11y_label("Dismiss memory item"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.ui.entry(sid_rm.clone())
                            .or_default()
                            .removed_items
                            .insert(key_rm.clone());
                    });
                    bump_ui(s, "mem-rm");
                }),
            ),
    );

    let mut card = col()
        .key(format!("mem-node/{session_id}/{}/{}/d{depth}", line.id, line.n))
        .w_full()
        .min_w(0.0)
        .pl((depth as f32) * 14.0)
        .gap(4.0)
        .child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .gap(4.0)
                .radius(t.radius_sm)
                .fill(t.card)
                .border(
                    1.0,
                    if pinned {
                        t.chart_1.alpha(0.6)
                    } else {
                        t.border
                    },
                )
                .child(header)
                .child(
                    text(&line.text)
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                ),
        );

    if expanded {
        if loading {
            card = card.child(
                text("Zooming…")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.muted_foreground)
                    .pl(16.0),
            );
        } else if let Some(children) = ui_state.zoom_children.get(&node_id) {
            for child in children {
                card = card.child(view_line_node(
                    cx,
                    session_id,
                    child,
                    ui_state,
                    (depth + 1).min(4),
                ));
            }
        }
    }

    card
}

// ---------------------------------------------------------------------------
// Tab 3: Epochs (Compactor model, ViewSize, TailSize tuning)
// ---------------------------------------------------------------------------

fn view_epochs_tab(cx: &Cx<State>, session_id: &str, mem: &SessionMemory) -> El {
    let t = tok(cx);
    let mut wrap = col().w_full().min_w(0.0).gap(10.0);

    // Summary model & compactor profile card
    let model_text = if mem.model.is_empty() {
        String::from("Inherited (epochs default)")
    } else {
        mem.model.clone()
    };
    let profile_label = match mem.profile {
        CompactorProfile::Auto => "auto",
        CompactorProfile::Standard => "standard",
        CompactorProfile::Small => "small",
    };

    let mut model_card = col()
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Summary model")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(badge(cx, profile_label, BadgeVariant::Outline)),
        )
        .child(
            text(model_text)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.foreground)
                .w_full()
                .truncate(),
        )
        .child(
            text(format!(
                "Source: {}{}",
                if mem.model_source.is_empty() {
                    "default"
                } else {
                    mem.model_source.as_str()
                },
                mem.effort
                    .as_deref()
                    .map(|e| format!(" · effort {e}"))
                    .unwrap_or_default()
            ))
            .font(text_px(11.0, 15.0, weight::NORMAL))
            .color(t.muted_foreground),
        );

    if mem.model_override.is_some() || mem.effort_override.is_some() {
        let sid_clr = session_id.to_owned();
        model_card = model_card.child(
            button_with(
                cx,
                "Reset model override",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("memory-panel/{session_id}/clear-model")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid_clr.clone();
                s.rpc.call::<SetSessionCompactorModel>(
                    (sid_clr.clone(), None),
                    move |s, res, _tx| {
                        if let Ok(updated) = res {
                            with_cache(|c| {
                                c.data.insert(sid_cb.clone(), updated);
                            });
                            bump_ui(s, "clr-model");
                        }
                    },
                );
                let sid_e = sid_clr.clone();
                s.rpc.call::<SetSessionCompactorEffort>(
                    (sid_clr.clone(), None),
                    move |s, res, _tx| {
                        if let Ok(updated) = res {
                            with_cache(|c| {
                                c.data.insert(sid_e.clone(), updated);
                            });
                            bump_ui(s, "clr-effort");
                        }
                    },
                );
            }),
        );
    }
    wrap = wrap.child(model_card);

    // ViewSize presets
    let view_presets: [(&str, u32); 4] = [
        ("8 KB", 8_192),
        ("16 KB", 16_384),
        ("32 KB", 32_768),
        ("64 KB", 65_536),
    ];
    let mut vb_row = row().flex_wrap().items_center().gap(6.0);
    for (lbl, bytes) in view_presets {
        let active = mem.view_bytes == bytes;
        let sid_v = session_id.to_owned();
        vb_row = vb_row.child(
            button_with(
                cx,
                lbl,
                ButtonProps::new(
                    if active {
                        ButtonVariant::Default
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                )
                .key(format!("memory-panel/{session_id}/vb/{bytes}")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid_v.clone();
                s.rpc
                    .call::<SetSessionViewBytes>((sid_v.clone(), bytes), move |s, res, _tx| {
                        if let Ok(updated) = res {
                            with_cache(|c| {
                                c.data.insert(sid_cb.clone(), updated);
                            });
                            bump_ui(s, "view-bytes");
                        }
                    });
            }),
        );
    }

    wrap = wrap.child(
        col()
            .w_full()
            .padding(12.0)
            .gap(6.0)
            .radius(t.radius_md)
            .fill(t.card)
            .border(1.0, t.border)
            .child(
                text(format!("View budget ({} B)", mem.view_bytes))
                    .font(text_xs(weight::MEDIUM))
                    .color(t.foreground),
            )
            .child(vb_row),
    );

    // TailSize presets
    let tail_presets: [(&str, Option<TailOverride>); 4] = [
        ("Default", None),
        (
            "Compact",
            Some(TailOverride {
                mode: TailMode::Fixed,
                low: 12_000.0,
                high: 28_000.0,
            }),
        ),
        (
            "Balanced",
            Some(TailOverride {
                mode: TailMode::Scaled,
                low: 0.12,
                high: 0.28,
            }),
        ),
        (
            "Wide",
            Some(TailOverride {
                mode: TailMode::Scaled,
                low: 0.20,
                high: 0.45,
            }),
        ),
    ];
    let mut tail_row = row().flex_wrap().items_center().gap(6.0);
    for (lbl, ov) in tail_presets {
        let active = mem.tail_override == ov;
        let sid_t = session_id.to_owned();
        let ov_clone = ov.clone();
        tail_row = tail_row.child(
            button_with(
                cx,
                lbl,
                ButtonProps::new(
                    if active {
                        ButtonVariant::Default
                    } else {
                        ButtonVariant::Outline
                    },
                    ButtonSize::Xs,
                )
                .key(format!("memory-panel/{session_id}/tail/{lbl}")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid_t.clone();
                s.rpc
                    .call::<SetSessionTail>((sid_t.clone(), ov_clone.clone()), move |s, res, _tx| {
                        if let Ok(updated) = res {
                            with_cache(|c| {
                                c.data.insert(sid_cb.clone(), updated);
                            });
                            bump_ui(s, "tail");
                        }
                    });
            }),
        );
    }

    wrap = wrap.child(
        col()
            .w_full()
            .padding(12.0)
            .gap(6.0)
            .radius(t.radius_md)
            .fill(t.card)
            .border(1.0, t.border)
            .child(
                text("Verbatim tail sizing")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.foreground),
            )
            .child(tail_row),
    );

    wrap
}

// ---------------------------------------------------------------------------
// Shared item row & footer
// ---------------------------------------------------------------------------

fn memory_item_row(
    cx: &Cx<State>,
    session_id: &str,
    item_id: &str,
    tag: &str,
    body: &str,
    pinned: bool,
) -> El {
    let t = tok(cx);
    let sid_pin = session_id.to_owned();
    let id_pin = item_id.to_owned();
    let sid_rm = session_id.to_owned();
    let id_rm = item_id.to_owned();

    row()
        .key(format!("memory-item/{session_id}/{item_id}"))
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .padding(8.0)
        .radius(t.radius_sm)
        .fill(t.card)
        .border(
            1.0,
            if pinned {
                t.chart_1.alpha(0.6)
            } else {
                t.border
            },
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text(tag)
                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                        .color(t.chart_1),
                )
                .child(
                    text(body)
                        .font(text_xs(weight::NORMAL))
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(2.0)
                .child(
                    button_with(
                        cx,
                        if pinned {
                            icons::pin_off(12.0, t.chart_1)
                        } else {
                            icons::pin(12.0, t.muted_foreground)
                        },
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("memory-item/{session_id}/{item_id}/pin"))
                            .a11y_label(if pinned { "Unpin fact" } else { "Pin fact" }),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        with_cache(|c| {
                            let u = c.ui.entry(sid_pin.clone()).or_default();
                            if !u.pinned_items.remove(&id_pin) {
                                u.pinned_items.insert(id_pin.clone());
                            }
                        });
                        bump_ui(s, "fact-pin");
                    }),
                )
                .child(
                    button_with(
                        cx,
                        icons::trash_2(12.0, t.muted_foreground),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("memory-item/{session_id}/{item_id}/rm"))
                            .a11y_label("Remove fact"),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        with_cache(|c| {
                            c.ui.entry(sid_rm.clone())
                                .or_default()
                                .removed_items
                                .insert(id_rm.clone());
                        });
                        bump_ui(s, "fact-rm");
                    }),
                ),
        )
}

fn view_memory_footer(cx: &Cx<State>, mem: &SessionMemory) -> El {
    let t = tok(cx);
    let st = &mem.stats;
    let trips = st.guard_trips.copy
        + st.guard_trips.empty
        + st.guard_trips.format
        + st.guard_trips.grounding
        + st.guard_trips.size;

    row()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .pt(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(
            text(format!(
                "{} compactor call{} · {} in / {} out · ${:.3}",
                st.calls,
                if st.calls == 1 { "" } else { "s" },
                st.input_tokens,
                st.output_tokens,
                st.usd_estimate
            ))
            .font(text_px(11.0, 15.0, weight::NORMAL))
            .color(t.muted_foreground),
        )
        .child(
            text(format!("{trips} guard retries"))
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground),
        )
}

fn mode_to_str(mode: MemoryMode) -> &'static str {
    match mode {
        MemoryMode::Epochs => "epochs",
        MemoryMode::Endless => "endless",
        MemoryMode::Log => "log",
    }
}

#[allow(dead_code)]
fn _tok_ref(_: &Tok) {}
