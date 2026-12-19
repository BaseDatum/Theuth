//! Session Sheets — ports:
//! - `ToolsSheet.tsx` + `tools-sheet.ts` (`view_tools_sheet`)
//! - `MessagingSheet.tsx` + `messaging-sheet.ts` (`view_messaging_sheet`)
//! - `JobsSheet.tsx` (`view_jobs_sheet`)
//!
//! Lane: `session-header`. Frozen seams: [`view_tools_sheet`], [`view_messaging_sheet`],
//! [`view_jobs_sheet`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::new_chat::pickers::format_tokens;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, SelectOption, SelectProps, SelectSize,
    SwitchProps, SwitchSize, badge, button_with, select_with, switch_with,
};
use crate::wire::methods::{
    CancelJob, GetCommunication, JobHistory, ListBuiltins, ListJobs, ListMcp, ListToolCategories,
    ResetSessionToolOverrides, SessionEffectiveTools as SessionEffectiveToolsMethod,
    SetCommunication, SetPeerScope, SetSessionToolOverride,
};
use crate::wire::types::{
    BuiltinCategory, CommunicationState, EffectiveCategorySection, EffectiveGroupRow,
    EffectiveMcpRow, GroupState, JobCursor, JobView, McpServer, McpState, PeerScope,
    SessionEffectiveTools, ToolCategoryInfo, ToolEffectiveReason, ToolOverrideKind,
};

// ---------------------------------------------------------------------------
// Tabs & filters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToolsTab {
    #[default]
    Categories,
    Builtins,
    Mcp,
}

impl ToolsTab {
    pub const ALL: [Self; 3] = [Self::Categories, Self::Builtins, Self::Mcp];

    pub fn label(self) -> &'static str {
        match self {
            Self::Categories => "Categories",
            Self::Builtins => "Builtins",
            Self::Mcp => "MCP servers",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JobsFilter {
    #[default]
    All,
    Running,
    Failed,
    Finished,
}

impl JobsFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Running, Self::Failed, Self::Finished];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Running => "Running",
            Self::Failed => "Failed",
            Self::Finished => "Finished",
        }
    }

    pub fn matches(self, job: &JobView) -> bool {
        let running = is_job_running(job);
        let failed = is_job_failed(job);
        match self {
            Self::All => true,
            Self::Running => running,
            Self::Failed => failed,
            Self::Finished => !running && !failed,
        }
    }
}

pub fn is_job_running(job: &JobView) -> bool {
    job.state.eq_ignore_ascii_case("running")
}

pub fn is_job_failed(job: &JobView) -> bool {
    if is_job_running(job) {
        return false;
    }
    if matches!(job.exit_code, Some(c) if c != 0) {
        return true;
    }
    let st = job.state.to_ascii_lowercase();
    st.contains("timeout")
        || st.contains("killed")
        || st.contains("lost")
        || (st.starts_with("exited ") && st != "exited 0")
}

pub fn format_duration_secs(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Pure helper (`tools-sheet.ts`): human label for a `ToolEffectiveReason`.
pub fn tool_reason_label(reason: ToolEffectiveReason) -> &'static str {
    match reason {
        ToolEffectiveReason::Profile => "Profile",
        ToolEffectiveReason::NotInProfile => "Not in profile",
        ToolEffectiveReason::YouOn => "Override: on",
        ToolEffectiveReason::YouOff => "Override: off",
        ToolEffectiveReason::YouAsk => "Override: ask",
        ToolEffectiveReason::AlwaysOn => "Always on",
        ToolEffectiveReason::OffEverywhere => "Off in settings",
    }
}

/// Pure helper (`messaging-sheet.ts`): concise status explanation of `CommunicationState`.
pub fn messaging_status_reason(comm: &CommunicationState) -> String {
    if !comm.global {
        return format!("Off globally (source: {}).", comm.source);
    }
    if comm.opted_out {
        return String::from("Opted out for this session.");
    }
    if let Some(anc) = comm.inherited_from.as_deref() {
        return format!("Inherited opt-out from ancestor {anc}.");
    }
    if comm.listening {
        String::from("Active locally and listening on A2A network.")
    } else if comm.effective {
        String::from("Active for in-scope peers on this engine.")
    } else {
        String::from("Inactive.")
    }
}

// ---------------------------------------------------------------------------
// Local cache for all 3 sheets
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct SheetsCache {
    // ToolsSheet
    effective_tools: BTreeMap<String, SessionEffectiveTools>,
    categories: BTreeMap<String, Vec<ToolCategoryInfo>>,
    builtins: BTreeMap<String, Vec<BuiltinCategory>>,
    mcp_servers: BTreeMap<String, Vec<McpServer>>,
    tools_loading: BTreeSet<String>,
    tools_fetched: BTreeSet<String>,
    tools_tab: BTreeMap<String, ToolsTab>,
    tools_error: BTreeMap<String, String>,

    // MessagingSheet
    comm: BTreeMap<String, CommunicationState>,
    comm_loading: BTreeSet<String>,
    comm_fetched: BTreeSet<String>,
    comm_error: BTreeMap<String, String>,

    // JobsSheet
    jobs: BTreeMap<String, Vec<JobView>>,
    jobs_loading: BTreeSet<String>,
    jobs_fetched: BTreeSet<String>,
    jobs_more_loading: BTreeSet<String>,
    jobs_exhausted: BTreeSet<String>,
    jobs_filter: BTreeMap<String, JobsFilter>,
    jobs_expanded: BTreeSet<String>,
    jobs_canceling: BTreeSet<String>,
    jobs_error: BTreeMap<String, String>,
}

fn cache() -> &'static Mutex<SheetsCache> {
    static CACHE: OnceLock<Mutex<SheetsCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(SheetsCache::default()))
}

fn with_cache<R>(f: impl FnOnce(&mut SheetsCache) -> R) -> R {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn bump_ui(s: &mut State, tag: &str) {
    s.ui.toggle(format!("session-sheets/rev/{tag}"));
}

// ---------------------------------------------------------------------------
// RPC fetchers & seeders
// ---------------------------------------------------------------------------

pub fn fetch_tools(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.tools_loading.contains(session_id) {
            return false;
        }
        if !force && c.tools_fetched.contains(session_id) {
            return false;
        }
        c.tools_loading.insert(session_id.to_owned());
        c.tools_error.remove(session_id);
        true
    });
    if !should_run {
        return;
    }

    let sid = session_id.to_owned();
    let sid_e = sid.clone();
    s.rpc
        .call::<SessionEffectiveToolsMethod>((Some(sid.clone()), None), move |s, res, _tx| {
            with_cache(|c| {
                c.tools_loading.remove(&sid_e);
                c.tools_fetched.insert(sid_e.clone());
                match res {
                    Ok(eff) => {
                        c.tools_error.remove(&sid_e);
                        c.effective_tools.insert(sid_e.clone(), eff);
                    }
                    Err(e) => {
                        c.tools_error.insert(sid_e.clone(), e.message);
                    }
                }
            });
            bump_ui(s, "tools-eff");
        });

    let sid_c = sid.clone();
    s.rpc
        .call::<ListToolCategories>((Some(sid.clone()),), move |s, res, _tx| {
            if let Ok(cats) = res {
                with_cache(|c| {
                    c.categories.insert(sid_c.clone(), cats);
                });
                bump_ui(s, "tools-cats");
            }
        });

    let sid_b = sid.clone();
    s.rpc
        .call::<ListBuiltins>((Some(sid.clone()),), move |s, res, _tx| {
            if let Ok(list) = res {
                with_cache(|c| {
                    c.builtins.insert(sid_b.clone(), list);
                });
                bump_ui(s, "tools-builtins");
            }
        });

    let sid_m = sid.clone();
    s.rpc
        .call::<ListMcp>((Some(sid),), move |s, res, _tx| {
            if let Ok(list) = res {
                with_cache(|c| {
                    c.mcp_servers.insert(sid_m.clone(), list);
                });
                bump_ui(s, "tools-mcp");
            }
        });
}

pub fn fetch_messaging(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.comm_loading.contains(session_id) {
            return false;
        }
        if !force && c.comm_fetched.contains(session_id) {
            return false;
        }
        c.comm_loading.insert(session_id.to_owned());
        c.comm_error.remove(session_id);
        true
    });
    if !should_run {
        return;
    }

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc
        .call::<GetCommunication>((Some(sid),), move |s, res, _tx| {
            with_cache(|c| {
                c.comm_loading.remove(&sid_cb);
                c.comm_fetched.insert(sid_cb.clone());
                match res {
                    Ok(state) => {
                        c.comm_error.remove(&sid_cb);
                        c.comm.insert(sid_cb.clone(), state);
                    }
                    Err(e) => {
                        c.comm_error.insert(sid_cb.clone(), e.message);
                    }
                }
            });
            bump_ui(s, "messaging");
        });
}

pub fn fetch_jobs(s: &mut State, session_id: &str, force: bool) {
    let should_run = with_cache(|c| {
        if c.jobs_loading.contains(session_id) {
            return false;
        }
        if !force && c.jobs_fetched.contains(session_id) {
            return false;
        }
        c.jobs_loading.insert(session_id.to_owned());
        c.jobs_error.remove(session_id);
        true
    });
    if !should_run {
        return;
    }

    let sid = session_id.to_owned();
    let sid_cb = sid.clone();
    s.rpc.call::<ListJobs>((sid,), move |s, res, _tx| {
        with_cache(|c| {
            c.jobs_loading.remove(&sid_cb);
            c.jobs_fetched.insert(sid_cb.clone());
            match res {
                Ok(list) => {
                    c.jobs_error.remove(&sid_cb);
                    c.jobs.insert(sid_cb.clone(), list);
                }
                Err(e) => {
                    c.jobs_error.insert(sid_cb.clone(), e.message);
                }
            }
        });
        bump_ui(s, "jobs");
    });
}

pub fn seed_jobs(session_id: &str, jobs: Vec<JobView>) {
    with_cache(|c| {
        c.jobs.insert(session_id.to_owned(), jobs);
        c.jobs_fetched.insert(session_id.to_owned());
    });
}

pub fn seed_communication(session_id: &str, comm: CommunicationState) {
    with_cache(|c| {
        c.comm.insert(session_id.to_owned(), comm);
        c.comm_fetched.insert(session_id.to_owned());
    });
}

// ---------------------------------------------------------------------------
// Frozen seam 1: `view_tools_sheet` (`ToolsSheet.tsx`)
// ---------------------------------------------------------------------------

pub fn view_tools_sheet(_s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let (eff, categories, builtins, mcp_servers, loading, tab, err) = with_cache(|c| {
        (
            c.effective_tools.get(session_id).cloned(),
            c.categories.get(session_id).cloned().unwrap_or_default(),
            c.builtins.get(session_id).cloned().unwrap_or_default(),
            c.mcp_servers.get(session_id).cloned().unwrap_or_default(),
            c.tools_loading.contains(session_id),
            c.tools_tab.get(session_id).copied().unwrap_or_default(),
            c.tools_error.get(session_id).cloned(),
        )
    });

    // Header summary
    let summary_text = match &eff {
        Some(e) => format!(
            "{} tools on · ~{} tok",
            e.tools_on,
            format_tokens(e.token_size)
        ),
        None => String::from("Session tools & overrides"),
    };
    let changes_count = eff.as_ref().map(|e| e.changes_count).unwrap_or(0);

    let sid_reset = session_id.to_owned();
    let reset_btn = button_with(
        cx,
        "Reset overrides",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("tools-sheet/{session_id}/reset"))
            .disabled(changes_count == 0),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        let sid_cb = sid_reset.clone();
        s.rpc
            .call::<ResetSessionToolOverrides>((sid_reset.clone(),), move |s, res, _tx| {
                if res.is_ok() {
                    fetch_tools(s, &sid_cb, true);
                }
            });
    });

    let sid_ref = session_id.to_owned();
    let refresh_btn = button_with(
        cx,
        icons::refresh_cw(13.0, t.muted_foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("tools-sheet/{session_id}/refresh"))
            .disabled(loading)
            .a11y_label("Refresh tools"),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_tools(s, &sid_ref, true);
    });

    let top = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::wrench(15.0, t.chart_2))
                .child(
                    text(summary_text)
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(if changes_count > 0 {
                    badge(
                        cx,
                        format!("{changes_count} override{}", if changes_count == 1 { "" } else { "s" }),
                        BadgeVariant::Secondary,
                    )
                } else {
                    el()
                }),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(reset_btn)
                .child(refresh_btn),
        );

    // Tabs bar: Categories / Builtins / MCP servers
    let mut tabs_row = row()
        .w_full()
        .items_center()
        .gap(4.0)
        .padding(3.0)
        .radius(t.radius_md)
        .fill(t.muted.alpha(0.55));
    for tb in ToolsTab::ALL {
        let active = tab == tb;
        let sid_tb = session_id.to_owned();
        tabs_row = tabs_row.child(
            row()
                .key(format!("tools-sheet/{session_id}/tab/{}", tb.label()))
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
                        c.tools_tab.insert(sid_tb.clone(), tb);
                    });
                    bump_ui(s, "tools-tab");
                })
                .child(
                    text(tb.label())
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

    let mut body = col()
        .key(format!("tools-sheet/{session_id}/scroll"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if let Some(e) = err {
        body = body.child(error_banner(t, &e));
    }

    if let Some(e) = &eff {
        if e.has_messages && e.changes_count > 0 {
            body = body.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .padding(8.0)
                    .radius(t.radius_md)
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border.alpha(0.6))
                    .child(icons::info(13.0, t.status_warning_fg))
                    .child(
                        text("Per-session tool changes invalidate prompt cache on the next turn.")
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.status_warning_fg)
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
        }
    }

    match tab {
        ToolsTab::Categories => {
            if let Some(e) = &eff {
                if e.categories.is_empty() {
                    body = body.child(empty_copy(t, "No tool categories reported."));
                } else {
                    for cat in &e.categories {
                        body = body.child(view_effective_category_section(cx, session_id, cat));
                    }
                }
            } else if !categories.is_empty() {
                for cat in &categories {
                    body = body.child(view_raw_category_row(cx, session_id, cat));
                }
            } else {
                body = body.child(empty_copy(
                    t,
                    if loading {
                        "Loading effective tool categories…"
                    } else {
                        "Click Refresh to load tool categories for this session."
                    },
                ));
            }
        }
        ToolsTab::Builtins => {
            if let Some(e) = &eff {
                let mut count = 0usize;
                for cat in &e.categories {
                    for grp in &cat.groups {
                        count += 1;
                        body = body.child(view_effective_group_row(cx, session_id, grp));
                    }
                }
                if count == 0 {
                    body = body.child(empty_copy(t, "No built-in tool groups."));
                }
            } else if !builtins.is_empty() {
                for cat in &builtins {
                    body = body.child(
                        col()
                            .key(format!("tools-sheet/{session_id}/bi/{}", cat.id))
                            .w_full()
                            .padding(10.0)
                            .gap(4.0)
                            .radius(t.radius_md)
                            .fill(t.card)
                            .border(1.0, t.border)
                            .child(
                                row()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        text(&cat.label)
                                            .font(text_xs(weight::MEDIUM))
                                            .color(t.foreground),
                                    )
                                    .child(
                                        text(format!("{} tools", cat.tools.len()))
                                            .font(text_xs_mono(weight::NORMAL))
                                            .color(t.muted_foreground),
                                    ),
                            )
                            .child(
                                text(&cat.description)
                                    .font(text_px(11.0, 15.0, weight::NORMAL))
                                    .color(t.muted_foreground)
                                    .w_full()
                                    .wrap(),
                            ),
                    );
                }
            } else {
                body = body.child(empty_copy(
                    t,
                    if loading {
                        "Loading built-in tools…"
                    } else {
                        "No built-in groups loaded yet."
                    },
                ));
            }
        }
        ToolsTab::Mcp => {
            if let Some(e) = &eff {
                if e.mcp_servers.is_empty() {
                    body = body.child(empty_copy(t, "No MCP servers configured."));
                } else {
                    for srv in &e.mcp_servers {
                        body = body.child(view_effective_mcp_row(cx, session_id, srv));
                    }
                }
            } else if !mcp_servers.is_empty() {
                for srv in &mcp_servers {
                    body = body.child(view_raw_mcp_row(cx, session_id, srv));
                }
            } else {
                body = body.child(empty_copy(
                    t,
                    if loading {
                        "Loading MCP servers…"
                    } else {
                        "No MCP servers connected."
                    },
                ));
            }
        }
    }

    col()
        .key(format!("tools-sheet/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top)
        .child(tabs_row)
        .child(body)
}

fn view_effective_category_section(
    cx: &Cx<State>,
    session_id: &str,
    cat: &EffectiveCategorySection,
) -> El {
    let t = tok(cx);
    let any_on = cat.on_count > 0;
    let sid = session_id.to_owned();
    let cat_id = cat.id.clone();
    let next_state = if any_on {
        GroupState::Off
    } else {
        GroupState::Included
    };

    let mut card = col()
        .key(format!("tools-cat/{session_id}/{}", cat.id))
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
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
                                    text(&cat.label)
                                        .font(text_xs(weight::SEMIBOLD))
                                        .color(t.foreground),
                                )
                                .child(
                                    text(format!("{}/{}", cat.on_count, cat.total_count))
                                        .font(text_xs_mono(weight::NORMAL))
                                        .color(t.muted_foreground),
                                ),
                        )
                        .child(
                            text(&cat.description)
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.muted_foreground)
                                .w_full()
                                .wrap(),
                        ),
                )
                .child(
                    switch_with(
                        cx,
                        format!("tools-cat/{session_id}/{}/sw", cat.id),
                        any_on,
                        SwitchProps::default()
                            .size(SwitchSize::Sm)
                            .a11y_label(format!("Toggle {} category", cat.label)),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let sid_cb = sid.clone();
                        s.rpc.call::<SetSessionToolOverride>(
                            (
                                sid.clone(),
                                ToolOverrideKind::Category,
                                cat_id.clone(),
                                next_state,
                            ),
                            move |s, res, _tx| {
                                if res.is_ok() {
                                    fetch_tools(s, &sid_cb, true);
                                }
                            },
                        );
                    }),
                ),
        );

    for grp in &cat.groups {
        card = card.child(view_effective_group_row(cx, session_id, grp));
    }
    card
}

fn view_effective_group_row(
    cx: &Cx<State>,
    session_id: &str,
    grp: &EffectiveGroupRow,
) -> El {
    let t = tok(cx);
    let is_on = grp.effective_state == GroupState::Included;
    let next_state = match grp.effective_state {
        GroupState::Included => GroupState::Off,
        GroupState::OnRequest | GroupState::Off => GroupState::Included,
    };
    let sid = session_id.to_owned();
    let gid = grp.id.clone();

    row()
        .key(format!("tools-grp/{session_id}/{}", grp.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(t.radius_sm)
        .fill(t.muted.alpha(0.35))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .flex_wrap()
                        .items_center()
                        .gap(6.0)
                        .child(
                            text(&grp.label)
                                .font(text_xs(weight::MEDIUM))
                                .color(t.foreground),
                        )
                        .child(
                            text(format!("{} tools", grp.tool_count))
                                .font(text_px(10.0, 14.0, weight::NORMAL))
                                .color(t.muted_foreground),
                        )
                        .child(
                            text(tool_reason_label(grp.reason))
                                .font(text_px(10.0, 14.0, weight::MEDIUM))
                                .color(if grp.changed {
                                    t.status_info_fg
                                } else {
                                    t.muted_foreground
                                }),
                        ),
                )
                .child(
                    text(&grp.description)
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground)
                        .truncate(),
                ),
        )
        .child(
            switch_with(
                cx,
                format!("tools-grp/{session_id}/{}/sw", grp.id),
                is_on,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .disabled(grp.locked)
                    .a11y_label(format!("Toggle {}", grp.label)),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid.clone();
                s.rpc.call::<SetSessionToolOverride>(
                    (sid.clone(), ToolOverrideKind::Group, gid.clone(), next_state),
                    move |s, res, _tx| {
                        if res.is_ok() {
                            fetch_tools(s, &sid_cb, true);
                        }
                    },
                );
            }),
        )
}

fn view_raw_category_row(cx: &Cx<State>, session_id: &str, cat: &ToolCategoryInfo) -> El {
    let t = tok(cx);
    let sid = session_id.to_owned();
    let cid = cat.id.clone();
    let is_on = !cat.hidden;
    let next_state = if is_on {
        GroupState::Off
    } else {
        GroupState::Included
    };

    row()
        .key(format!("tools-rawcat/{session_id}/{}", cat.id))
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
                    text(format!("{} ({} tools)", cat.label, cat.builtin_count))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    text(&cat.description)
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            switch_with(
                cx,
                format!("tools-rawcat/{session_id}/{}/sw", cat.id),
                is_on,
                SwitchProps::default().size(SwitchSize::Sm),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid.clone();
                s.rpc.call::<SetSessionToolOverride>(
                    (
                        sid.clone(),
                        ToolOverrideKind::Category,
                        cid.clone(),
                        next_state,
                    ),
                    move |s, res, _tx| {
                        if res.is_ok() {
                            fetch_tools(s, &sid_cb, true);
                        }
                    },
                );
            }),
        )
}

fn view_effective_mcp_row(cx: &Cx<State>, session_id: &str, srv: &EffectiveMcpRow) -> El {
    let t = tok(cx);
    let is_on = srv.effective_state == GroupState::Included;
    let next_state = if is_on {
        GroupState::Off
    } else {
        GroupState::Included
    };
    let dot_color = mcp_state_color(t, srv.server_state);
    let sid = session_id.to_owned();
    let name = srv.name.clone();

    row()
        .key(format!("tools-mcp/{session_id}/{}", srv.name))
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .padding(10.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(el().size(8.0, 8.0).radius(999.0).fill(dot_color))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(&srv.name)
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.foreground)
                                .truncate(),
                        )
                        .child(
                            text(format!(
                                "{} tools · {}",
                                srv.tool_count,
                                tool_reason_label(srv.reason)
                            ))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.muted_foreground),
                        ),
                ),
        )
        .child(
            switch_with(
                cx,
                format!("tools-mcp/{session_id}/{}/sw", srv.name),
                is_on,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .disabled(srv.locked)
                    .a11y_label(format!("Toggle MCP server {}", srv.name)),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let sid_cb = sid.clone();
                s.rpc.call::<SetSessionToolOverride>(
                    (sid.clone(), ToolOverrideKind::Mcp, name.clone(), next_state),
                    move |s, res, _tx| {
                        if res.is_ok() {
                            fetch_tools(s, &sid_cb, true);
                        }
                    },
                );
            }),
        )
}

fn view_raw_mcp_row(cx: &Cx<State>, session_id: &str, srv: &McpServer) -> El {
    let t = tok(cx);
    let dot_color = mcp_state_color(t, srv.state);
    row()
        .key(format!("tools-rawmcp/{session_id}/{}", srv.name))
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .padding(10.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(el().size(8.0, 8.0).radius(999.0).fill(dot_color))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            text(&srv.name)
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.foreground)
                                .truncate(),
                        )
                        .child(
                            text(format!(
                                "{} tools{}",
                                srv.tools.len(),
                                srv.reason
                                    .as_deref()
                                    .map(|r| format!(" · {r}"))
                                    .unwrap_or_default()
                            ))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.muted_foreground)
                            .truncate(),
                        ),
                ),
        )
}

fn mcp_state_color(t: &Tok, st: McpState) -> Color {
    match st {
        McpState::Running => t.status_success_fg,
        McpState::Connecting => t.status_info_fg,
        McpState::Elsewhere => t.chart_3,
        McpState::Error | McpState::UnavailableHere => t.status_danger_fg,
        McpState::Off | McpState::OffHere => t.muted_foreground,
    }
}

// ---------------------------------------------------------------------------
// Frozen seam 2: `view_messaging_sheet` (`MessagingSheet.tsx`)
// ---------------------------------------------------------------------------

pub fn view_messaging_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let (cached_comm, loading, err) = with_cache(|c| {
        (
            c.comm.get(session_id).cloned(),
            c.comm_loading.contains(session_id),
            c.comm_error.get(session_id).cloned(),
        )
    });

    let comm = cached_comm
        .or_else(|| s.new_chat.communication.clone())
        .unwrap_or(CommunicationState {
            alias: None,
            effective: false,
            global: true,
            inherited_from: None,
            listening: false,
            network_enabled: false,
            opted_out: false,
            revision: 0,
            scope: PeerScope::Isolated,
            session: Some(session_id.to_owned()),
            source: String::from("default"),
        });

    let sid_ref = session_id.to_owned();
    let top = row()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::network(15.0, t.chart_1))
                .child(
                    text("Agent messaging")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                ),
        )
        .child(
            button_with(
                cx,
                icons::refresh_cw(13.0, t.muted_foreground),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("msg-sheet/{session_id}/refresh"))
                    .disabled(loading)
                    .a11y_label("Refresh messaging state"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fetch_messaging(s, &sid_ref, true);
            }),
        );

    let mut body = col()
        .key(format!("msg-sheet/{session_id}/scroll"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if let Some(e) = err {
        body = body.child(error_banner(t, &e));
    }

    // 1. Status section
    let dot_color = if comm.effective {
        t.status_success_fg
    } else {
        t.muted_foreground
    };
    let sid_toggle = session_id.to_owned();
    let enabled_now = !comm.opted_out && comm.global;
    let status_card = col()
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
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .child(el().size(8.0, 8.0).radius(999.0).fill(dot_color))
                        .child(
                            text(if comm.effective {
                                "Effective: on"
                            } else {
                                "Effective: off"
                            })
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.foreground),
                        ),
                )
                .child(
                    switch_with(
                        cx,
                        format!("msg-sheet/{session_id}/toggle"),
                        enabled_now,
                        SwitchProps::default()
                            .size(SwitchSize::Sm)
                            .disabled(!comm.global)
                            .a11y_label("Toggle session agent messaging"),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        let sid_cb = sid_toggle.clone();
                        s.rpc.call::<SetCommunication>(
                            (Some(sid_toggle.clone()), !enabled_now),
                            move |s, res, _tx| {
                                if let Ok(updated) = res {
                                    with_cache(|c| {
                                        c.comm.insert(sid_cb.clone(), updated);
                                    });
                                    bump_ui(s, "msg-toggle");
                                }
                            },
                        );
                    }),
                ),
        )
        .child(
            text(messaging_status_reason(&comm))
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
    body = body.child(status_card);

    // 2. Root scope & alias section
    let scope_val = match comm.scope {
        PeerScope::Owner => "owner",
        PeerScope::Isolated => "isolated",
    };
    let sid_scope = session_id.to_owned();
    let alias_cur = comm.alias.clone();
    let scope_select = select_with(
        s,
        cx,
        format!("msg-sheet/{session_id}/scope"),
        Some(scope_val),
        vec![
            SelectOption::new("isolated", "Isolated (tree only)").into(),
            SelectOption::new("owner", "Owner (cross-chat)").into(),
        ],
        SelectProps::default()
            .size(SelectSize::Sm)
            .width(196.0)
            .a11y_label("Peer scope"),
        move |s: &mut State, val: String, _tx: &mut Tx| {
            let next_scope = if val == "owner" {
                PeerScope::Owner
            } else {
                PeerScope::Isolated
            };
            let sid_cb = sid_scope.clone();
            s.rpc.call::<SetPeerScope>(
                (sid_scope.clone(), next_scope, alias_cur.clone()),
                move |s, res, _tx| {
                    if let Ok(updated) = res {
                        with_cache(|c| {
                            c.comm.insert(sid_cb.clone(), updated);
                        });
                        bump_ui(s, "msg-scope");
                    }
                },
            );
        },
    );

    let alias_display = comm
        .alias
        .as_deref()
        .filter(|a| !a.is_empty())
        .unwrap_or("(no alias)");

    let scope_card = col()
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            text("Root peer scope")
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(scope_select)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Root alias")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground),
                )
                .child(
                    text(alias_display)
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.foreground),
                ),
        )
        .child(
            text("Isolated sessions only exchange messages with their own subagents. Owner scope lets root chats message each other by alias.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
    body = body.child(scope_card);

    // 3. Peers / subagents in tree
    let peers: Vec<_> = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|item| item.parent.as_deref() == Some(session_id))
        .collect();

    let mut peers_card = col()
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
                    text("Peers in this tree")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(
                    text(format!("{}", peers.len()))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.muted_foreground),
                ),
        );

    if peers.is_empty() {
        peers_card = peers_card.child(
            text("No child peers spawned under this chat.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground),
        );
    } else {
        for peer in peers {
            let pid = peer.id.clone();
            let title = peer
                .name
                .as_deref()
                .filter(|n| !n.is_empty())
                .unwrap_or(&peer.title)
                .to_owned();
            peers_card = peers_card.child(
                row()
                    .key(format!("msg-peer/{session_id}/{}", peer.id))
                    .role("button")
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(t.radius_sm)
                    .fill(t.muted.alpha(0.35))
                    .hover(t.accent.alpha(0.6))
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        navigate(s, Route::Session(pid.clone()), tx);
                    })
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .min_w(0.0)
                            .grow(1.0)
                            .child(
                                el().size(7.0, 7.0)
                                    .radius(999.0)
                                    .fill(if peer.running {
                                        t.status_success_fg
                                    } else {
                                        t.muted_foreground
                                    }),
                            )
                            .child(
                                text(title)
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.foreground)
                                    .truncate(),
                            ),
                    )
                    .child(
                        text(if peer.running { "running" } else { "idle" })
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            );
        }
    }
    body = body.child(peers_card);

    col()
        .key(format!("msg-sheet/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top)
        .child(body)
}

// ---------------------------------------------------------------------------
// Frozen seam 3: `view_jobs_sheet` (`JobsSheet.tsx`)
// ---------------------------------------------------------------------------

pub fn view_jobs_sheet(_s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let (jobs, loading, more_loading, exhausted, filter, expanded, canceling, err) =
        with_cache(|c| {
            (
                c.jobs.get(session_id).cloned().unwrap_or_default(),
                c.jobs_loading.contains(session_id),
                c.jobs_more_loading.contains(session_id),
                c.jobs_exhausted.contains(session_id),
                c.jobs_filter.get(session_id).copied().unwrap_or_default(),
                c.jobs_expanded.clone(),
                c.jobs_canceling.clone(),
                c.jobs_error.get(session_id).cloned(),
            )
        });

    let running_count = jobs.iter().filter(|j| is_job_running(j)).count();
    let filtered: Vec<&JobView> = jobs.iter().filter(|j| filter.matches(j)).collect();

    let sid_ref = session_id.to_owned();
    let top = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::terminal(15.0, t.chart_4))
                .child(
                    text("Background jobs")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                )
                .child(badge(
                    cx,
                    format!("{running_count} running"),
                    if running_count > 0 {
                        BadgeVariant::Default
                    } else {
                        BadgeVariant::Secondary
                    },
                )),
        )
        .child(
            button_with(
                cx,
                icons::refresh_cw(13.0, t.muted_foreground),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("jobs-sheet/{session_id}/refresh"))
                    .disabled(loading)
                    .a11y_label("Refresh jobs"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fetch_jobs(s, &sid_ref, true);
            }),
        );

    // Filter pills
    let mut filter_bar = row().w_full().flex_wrap().items_center().gap(4.0);
    for f in JobsFilter::ALL {
        let active = filter == f;
        let cnt = jobs.iter().filter(|j| f.matches(j)).count();
        let sid_f = session_id.to_owned();
        filter_bar = filter_bar.child(
            row()
                .key(format!("jobs-sheet/{session_id}/f/{}", f.label()))
                .role("button")
                .px(8.0)
                .py(4.0)
                .radius(radius::FULL)
                .fill(if active { t.primary } else { t.muted.alpha(0.6) })
                .hover(if active {
                    t.primary.alpha(0.9)
                } else {
                    t.accent
                })
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.jobs_filter.insert(sid_f.clone(), f);
                    });
                    bump_ui(s, "jobs-filter");
                })
                .child(
                    text(format!("{} ({cnt})", f.label()))
                        .font(text_px(11.0, 15.0, weight::MEDIUM))
                        .color(if active {
                            t.primary_foreground
                        } else {
                            t.foreground
                        }),
                ),
        );
    }

    let mut body = col()
        .key(format!("jobs-sheet/{session_id}/scroll"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if let Some(e) = err {
        body = body.child(error_banner(t, &e));
    }

    if filtered.is_empty() {
        body = body.child(empty_copy(
            t,
            if loading {
                "Loading background jobs…"
            } else {
                "No jobs match this filter."
            },
        ));
    } else {
        for job in &filtered {
            let jkey = format!("{session_id}:{}", job.id);
            let is_exp = expanded.contains(&jkey);
            let is_canceling = canceling.contains(&jkey);
            body = body.child(view_job_card(cx, session_id, job, is_exp, is_canceling));
        }
    }

    // Load older jobs pagination button (`JobHistory`)
    if !exhausted && !jobs.is_empty() {
        let cursor = jobs.last().and_then(|j| {
            j.started_ms.map(|ms| JobCursor {
                id: j.id.clone(),
                started_ms: ms,
            })
        });
        let sid_more = session_id.to_owned();
        body = body.child(
            row().w_full().center().pt(4.0).child(
                button_with(
                    cx,
                    if more_loading {
                        "Loading older…"
                    } else {
                        "Load older jobs"
                    },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("jobs-sheet/{session_id}/load-more"))
                        .disabled(more_loading),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    with_cache(|c| {
                        c.jobs_more_loading.insert(sid_more.clone());
                    });
                    let sid_cb = sid_more.clone();
                    s.rpc.call::<JobHistory>(
                        (sid_more.clone(), cursor.clone(), Some(20)),
                        move |s, res, _tx| {
                            with_cache(|c| {
                                c.jobs_more_loading.remove(&sid_cb);
                                if let Ok(older) = res {
                                    if older.is_empty() {
                                        c.jobs_exhausted.insert(sid_cb.clone());
                                    } else {
                                        let entry = c.jobs.entry(sid_cb.clone()).or_default();
                                        for item in older {
                                            if !entry.iter().any(|x| x.id == item.id) {
                                                entry.push(item);
                                            }
                                        }
                                    }
                                }
                            });
                            bump_ui(s, "jobs-more");
                        },
                    );
                }),
            ),
        );
    }

    col()
        .key(format!("jobs-sheet/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top)
        .child(filter_bar)
        .child(body)
}

fn view_job_card(
    cx: &Cx<State>,
    session_id: &str,
    job: &JobView,
    expanded: bool,
    canceling: bool,
) -> El {
    let t = tok(cx);
    let running = is_job_running(job);
    let failed = is_job_failed(job);
    let (dot_color, badge_bg, badge_fg) = if running {
        (t.status_info_fg, t.status_info_bg, t.status_info_fg)
    } else if failed {
        (t.status_danger_fg, t.status_danger_bg, t.status_danger_fg)
    } else {
        (t.status_success_fg, t.status_success_bg, t.status_success_fg)
    };

    let jkey = format!("{session_id}:{}", job.id);
    let jkey_toggle = jkey.clone();
    let cmd_copy = job.command.clone();

    let mut actions = row().items_center().gap(4.0).child(
        button_with(
            cx,
            icons::copy(12.0, t.muted_foreground),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("job-card/{session_id}/{}/copy", job.id))
                .a11y_label("Copy command"),
        )
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            tx.copy(cmd_copy.clone());
        }),
    );

    if running {
        let sid_k = session_id.to_owned();
        let jid_k = job.id.clone();
        let jkey_k = jkey.clone();
        actions = actions.child(
            button_with(
                cx,
                if canceling { "Stopping…" } else { "Kill" },
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                    .key(format!("job-card/{session_id}/{}/kill", job.id))
                    .disabled(canceling),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                with_cache(|c| {
                    c.jobs_canceling.insert(jkey_k.clone());
                });
                let sid_cb = sid_k.clone();
                let jkey_cb = jkey_k.clone();
                s.rpc
                    .call::<CancelJob>((sid_k.clone(), jid_k.clone()), move |s, _res, _tx| {
                        with_cache(|c| {
                            c.jobs_canceling.remove(&jkey_cb);
                        });
                        fetch_jobs(s, &sid_cb, true);
                    });
            }),
        );
    }

    let mut card = col()
        .key(format!("job-card/{session_id}/{}", job.id))
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(6.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(6.0)
                        .role("button")
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            with_cache(|c| {
                                if !c.jobs_expanded.remove(&jkey_toggle) {
                                    c.jobs_expanded.insert(jkey_toggle.clone());
                                }
                            });
                            bump_ui(s, "job-exp");
                        })
                        .child(el().size(8.0, 8.0).radius(999.0).fill(dot_color))
                        .child(
                            text(&job.id)
                                .font(text_xs_mono(weight::SEMIBOLD))
                                .color(t.foreground),
                        )
                        .child(
                            row()
                                .px(6.0)
                                .py(1.0)
                                .radius(radius::FULL)
                                .fill(badge_bg)
                                .child(
                                    text(&job.state)
                                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                                        .color(badge_fg),
                                ),
                        )
                        .child(if job.pty {
                            badge(
                                cx,
                                job.name.as_deref().unwrap_or("PTY"),
                                BadgeVariant::Outline,
                            )
                        } else {
                            el()
                        })
                        .child(
                            text(format_duration_secs(job.secs))
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.muted_foreground),
                        ),
                )
                .child(actions),
        )
        .child(
            text(&job.command)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.foreground)
                .w_full()
                .truncate(),
        );

    if expanded && !job.tail.trim().is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(8.0)
                .radius(t.radius_sm)
                .fill(t.muted.alpha(0.4))
                .child(
                    text(job.tail.trim())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.foreground)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// Shared sheet helpers
// ---------------------------------------------------------------------------

fn error_banner(t: &Tok, msg: &str) -> El {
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
            text(msg)
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

fn empty_copy(t: &Tok, msg: &str) -> El {
    col().w_full().py(20.0).items_center().child(
        text(msg)
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground),
    )
}

// ---------------------------------------------------------------------------
// Approvals sheet (`ApprovalsSheet.tsx`)
// ---------------------------------------------------------------------------

pub fn view_approvals_sheet(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let approvals: Vec<&crate::session::PendingApproval> = s
        .session
        .approvals
        .values()
        .filter(|a| a.session_id == session_id)
        .collect();
    let asks: Vec<&crate::session::PendingAsk> = s
        .session
        .asks
        .values()
        .filter(|a| a.session_id == session_id)
        .collect();
    let secrets: Vec<&crate::session::PendingSecret> = s
        .session
        .secrets
        .values()
        .filter(|a| a.session_id == session_id)
        .collect();
    let forms: Vec<&crate::session::PendingElementForm> = s
        .session
        .forms
        .values()
        .filter(|f| f.session_id == session_id)
        .collect();

    let total = approvals.len() + asks.len() + secrets.len() + forms.len();
    let top = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(icons::shield_alert(15.0, t.status_warning_fg))
        .child(
            text("Pending approvals")
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground),
        )
        .child(badge(
            cx,
            total.to_string(),
            if total > 0 {
                BadgeVariant::Default
            } else {
                BadgeVariant::Secondary
            },
        ));

    let ctx = crate::session::CardCtx {
        session_id,
        pane_leaf: "approvals-sheet",
        read_only: false,
        compact: true,
        wide: false,
        pane_width: 412.0,
    };

    let mut body = col()
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .gap(10.0)
        .scroll(ScrollSpec::default());

    if total == 0 {
        body = body.child(empty_copy(&t, "No pending approvals for this session."));
    } else {
        for appr in approvals {
            body = body.child(crate::session::approval_card::view(s, cx, &ctx, appr, None));
        }
        for ask in asks {
            body = body.child(crate::session::ask_card::view_pending(s, cx, &ctx, ask, None));
        }
        for sec in secrets {
            body = body.child(crate::session::secret_cards::view_request(s, cx, &ctx, sec, None));
        }
        for form in forms {
            body = body.child(crate::session::element_form_card::view(s, cx, &ctx, &form.id, None));
        }
    }

    col()
        .key(format!("approvals-sheet/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top)
        .child(body)
}

