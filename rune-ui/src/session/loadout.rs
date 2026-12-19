//! Session Loadout Panel, Header Loadout Chip, and Restart-with-Profiles Dialog —
//! ports `crates/desktop/ui/src/components/chat/loadout/*`:
//! - `LoadoutHost.tsx` / `LoadoutPanel.tsx` (`view`, `view_loadout_chip`)
//! - `RestartDialog.tsx` (`view_restart_dialog`)
//! - `queries.ts` & `requirements.ts` (`fetch_loadout`, `seed_loadout`, `loadout_chip_label`)
//!
//! Lane: `session-header`. Frozen seam: [`view`].

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::{LoadStatus, format_tokens, profile_display_name};
use crate::session::banners::format_ago_ms;
use crate::session::OpenSheet;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps, badge,
    button_with, dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
};
use crate::wire::methods::{
    ProfilesList, SessionLoadout as SessionLoadoutMethod, SessionRestartWithProfiles,
};
use crate::wire::types::{
    GroupState, ProfileSummary, SessionLoadout, SessionLoadoutInfo,
};

// ---------------------------------------------------------------------------
// Local cache & dialog selection state
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct RestartDraft {
    selected: Vec<String>,
    submitting: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct LoadoutCache {
    info: BTreeMap<String, SessionLoadoutInfo>,
    loading: BTreeSet<String>,
    fetched: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    profiles: Option<Vec<ProfileSummary>>,
    profiles_loading: bool,
    restart: BTreeMap<String, RestartDraft>,
}

fn cache() -> &'static Mutex<LoadoutCache> {
    static CACHE: OnceLock<Mutex<LoadoutCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LoadoutCache::default()))
}

fn with_cache<R>(f: impl FnOnce(&mut LoadoutCache) -> R) -> R {
    let mut g = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

fn bump_ui(s: &mut State, tag: &str) {
    s.ui.toggle(format!("session-loadout/rev/{tag}"));
}

pub fn restart_dialog_key(session_id: &str) -> String {
    format!("session-loadout/{session_id}/restart-dialog")
}

// ---------------------------------------------------------------------------
// Queries & requirements helpers
// ---------------------------------------------------------------------------

pub fn fetch_loadout(s: &mut State, session_id: &str, force: bool) {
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
        .call::<SessionLoadoutMethod>((sid,), move |s, res, _tx| {
            with_cache(|c| {
                c.loading.remove(&sid_cb);
                c.fetched.insert(sid_cb.clone());
                match res {
                    Ok(info) => {
                        c.errors.remove(&sid_cb);
                        c.info.insert(sid_cb.clone(), info);
                    }
                    Err(e) => {
                        c.errors.insert(sid_cb.clone(), e.message);
                    }
                }
            });
            bump_ui(s, "loadout");
        });
}

pub fn fetch_profiles(s: &mut State, force: bool) {
    let should_run = with_cache(|c| {
        if c.profiles_loading {
            return false;
        }
        if !force && c.profiles.is_some() {
            return false;
        }
        c.profiles_loading = true;
        true
    });
    if !should_run {
        return;
    }
    s.rpc.call::<ProfilesList>((), move |s, res, _tx| {
        with_cache(|c| {
            c.profiles_loading = false;
            if let Ok(list) = res {
                c.profiles = Some(list);
            }
        });
        bump_ui(s, "profiles");
    });
}

pub fn seed_loadout(session_id: &str, info: SessionLoadoutInfo) {
    with_cache(|c| {
        c.info.insert(session_id.to_owned(), info);
        c.fetched.insert(session_id.to_owned());
        c.errors.remove(session_id);
    });
}

pub fn loadout_chip_label(loadout: &SessionLoadout) -> String {
    if loadout.is_everything || loadout.profiles.is_empty() {
        String::from("Everything")
    } else if loadout.profiles.len() == 1 {
        profile_display_name(&loadout.profiles[0])
    } else {
        format!(
            "{} +{}",
            profile_display_name(&loadout.profiles[0]),
            loadout.profiles.len() - 1
        )
    }
}

fn default_fallback_loadout(session_id: &str) -> SessionLoadoutInfo {
    let mut groups = BTreeMap::new();
    groups.insert(String::from("files"), GroupState::Included);
    groups.insert(String::from("shell"), GroupState::Included);
    groups.insert(String::from("web"), GroupState::OnRequest);
    groups.insert(String::from("browser"), GroupState::Off);

    SessionLoadoutInfo {
        events: Vec::new(),
        session: session_id.to_owned(),
        loadout: SessionLoadout {
            all_mcp: true,
            all_skills: true,
            extra_tool_mcp_servers: None,
            extra_tools: Vec::new(),
            frozen_at_ms: 0,
            groups,
            is_everything: true,
            loaded_on_request: Vec::new(),
            mcp_only_extra_tools: None,
            mcp_servers: Vec::new(),
            never_all_mcp: false,
            never_groups: Vec::new(),
            never_mcp: Vec::new(),
            never_tools: Vec::new(),
            profiles: Vec::new(),
            skills: Vec::new(),
        },
    }
}

// ---------------------------------------------------------------------------
// Header Loadout Chip
// ---------------------------------------------------------------------------

/// Lightweight cache signature for `view_loadout_chip` used by `header::view` memoization.
pub(crate) fn chip_sig(session_id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    with_cache(|c| {
        let Some(info) = c.info.get(session_id) else {
            return 0;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        info.loadout.is_everything.hash(&mut h);
        info.loadout.profiles.len().hash(&mut h);
        for p in &info.loadout.profiles {
            p.hash(&mut h);
        }
        h.finish()
    })
}

/// Compact loadout pill rendered in `Header` when a session has restricted profiles or cached info.
pub fn view_loadout_chip(_s: &State, cx: &Cx<State>, session_id: &str) -> Option<El> {
    let t = tok(cx);
    let info = with_cache(|c| c.info.get(session_id).cloned())?;
    let label = loadout_chip_label(&info.loadout);
    let is_restricted = !info.loadout.is_everything && !info.loadout.profiles.is_empty();
    if !is_restricted {
        return None;
    }

    let sid = session_id.to_owned();
    Some(
        row()
            .key(format!("session-header/{session_id}/loadout-chip"))
            .role("button")
            .label(format!("Loadout: {label}"))
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(t.status_info_bg)
            .hover(t.status_info_bg.alpha(0.85))
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                fetch_loadout(s, &sid, false);
                s.session.open_sheet = Some((sid.clone(), OpenSheet::Loadout));
            })
            .child(icons::layers(11.0, t.status_info_fg))
            .child(
                text(label)
                    .font(text_px(11.0, 15.0, weight::MEDIUM))
                    .color(t.status_info_fg)
                    .truncate(),
            ),
    )
}

// ---------------------------------------------------------------------------
// Frozen seam: `view` (`LoadoutHost` / `LoadoutPanel`)
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let t = tok(cx);
    let (cached, loading, err) = with_cache(|c| {
        (
            c.info.get(session_id).cloned(),
            c.loading.contains(session_id),
            c.errors.get(session_id).cloned(),
        )
    });

    let info = cached.unwrap_or_else(|| default_fallback_loadout(session_id));
    let loadout = &info.loadout;
    let is_harness = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|x| x.id == session_id)
        .and_then(|sm| sm.agent.as_deref())
        .is_some();

    // Header row: active profile stack + Refresh + Restart with profiles
    let sid_ref = session_id.to_owned();
    let refresh_btn = button_with(
        cx,
        icons::refresh_cw(13.0, t.muted_foreground),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
            .key(format!("loadout-panel/{session_id}/refresh"))
            .disabled(loading)
            .a11y_label("Refresh loadout"),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        fetch_loadout(s, &sid_ref, true);
    });

    let sid_restart = session_id.to_owned();
    let current_profiles = loadout.profiles.clone();
    let restart_btn = button_with(
        cx,
        "Restart with profiles…",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("loadout-panel/{session_id}/open-restart"))
            .disabled(is_harness),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            let draft = c.restart.entry(sid_restart.clone()).or_default();
            draft.selected = current_profiles.clone();
            draft.error = None;
            draft.submitting = false;
        });
        fetch_profiles(s, false);
        s.ui.open(restart_dialog_key(&sid_restart));
    });

    let top = row()
        .key(format!("loadout-panel/{session_id}/top"))
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::layers(15.0, t.chart_2))
                .child(
                    text("Session loadout")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(restart_btn)
                .child(refresh_btn),
        );

    let mut body = col()
        .key(format!("loadout-panel/{session_id}/scroll"))
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .gap(12.0)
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

    // 1. Active profiles card
    let mut profile_chips = row().flex_wrap().items_center().gap(6.0);
    if loadout.is_everything || loadout.profiles.is_empty() {
        profile_chips = profile_chips.child(badge(cx, "Everything (unrestricted)", BadgeVariant::Default));
    } else {
        for p in &loadout.profiles {
            profile_chips = profile_chips.child(badge(
                cx,
                profile_display_name(p),
                BadgeVariant::Secondary,
            ));
        }
    }

    let frozen_copy = if loadout.frozen_at_ms > 0 {
        format!(
            "Frozen {} — stays fixed for this session's lifetime.",
            format_ago_ms(s.pickers.now_ms, loadout.frozen_at_ms)
        )
    } else {
        String::from("Resolved once at session start; restart to switch profile stack.")
    };

    body = body.child(
        section_card(
            t,
            "Active profiles",
            None,
            col()
                .w_full()
                .gap(6.0)
                .child(profile_chips)
                .child(
                    text(frozen_copy)
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.muted_foreground)
                        .w_full()
                        .wrap(),
                ),
        ),
    );

    // 2. Builtin tool groups (`Included` / `On request` / `Off`)
    let mut groups_col = col().w_full().gap(4.0);
    if loadout.groups.is_empty() {
        groups_col = groups_col.child(
            text("All built-in groups follow default availability.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    } else {
        for (grp, state) in &loadout.groups {
            let (st_label, st_bg, st_fg) = match state {
                GroupState::Included => ("Included", t.status_success_bg, t.status_success_fg),
                GroupState::OnRequest => ("On request", t.status_info_bg, t.status_info_fg),
                GroupState::Off => ("Off", t.muted, t.muted_foreground),
            };
            groups_col = groups_col.child(
                row()
                    .key(format!("loadout-grp/{session_id}/{grp}"))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(8.0)
                    .py(5.0)
                    .radius(t.radius_sm)
                    .fill(t.muted.alpha(0.35))
                    .child(
                        text(grp)
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.foreground),
                    )
                    .child(
                        row()
                            .px(7.0)
                            .py(2.0)
                            .radius(radius::FULL)
                            .fill(st_bg)
                            .child(
                                text(st_label)
                                    .font(text_px(10.0, 14.0, weight::MEDIUM))
                                    .color(st_fg),
                            ),
                    ),
            );
        }
    }
    body = body.child(section_card(
        t,
        "Tool groups",
        Some(format!("{}", loadout.groups.len())),
        groups_col,
    ));

    // 3. Loaded on request (dynamic mid-session `load_group` events)
    if !info.events.is_empty() || !loadout.loaded_on_request.is_empty() {
        let mut ev_col = col().w_full().gap(4.0);
        if !info.events.is_empty() {
            for ev in &info.events {
                ev_col = ev_col.child(
                    row()
                        .key(format!("loadout-ev/{session_id}/{}", ev.id))
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .px(8.0)
                        .py(5.0)
                        .radius(t.radius_sm)
                        .fill(t.status_info_bg.alpha(0.6))
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .child(
                                    text(&ev.group_name)
                                        .font(text_xs_mono(weight::MEDIUM))
                                        .color(t.foreground),
                                )
                                .child(
                                    text(ev.detail.as_deref().unwrap_or(&ev.event_kind))
                                        .font(text_px(10.0, 14.0, weight::NORMAL))
                                        .color(t.muted_foreground)
                                        .truncate(),
                                ),
                        )
                        .child(
                            text(format_ago_ms(s.pickers.now_ms, ev.loaded_at_ms))
                                .font(text_px(10.0, 14.0, weight::NORMAL))
                                .color(t.muted_foreground),
                        ),
                );
            }
        } else {
            for ev in &loadout.loaded_on_request {
                ev_col = ev_col.child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .px(8.0)
                        .py(5.0)
                        .radius(t.radius_sm)
                        .fill(t.status_info_bg.alpha(0.6))
                        .child(
                            text(&ev.group)
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.foreground),
                        )
                        .child(
                            text(format_ago_ms(s.pickers.now_ms, ev.loaded_at_ms))
                                .font(text_px(10.0, 14.0, weight::NORMAL))
                                .color(t.muted_foreground),
                        ),
                );
            }
        }
        body = body.child(section_card(t, "Loaded on request", None, ev_col));
    }

    // 4. Extra tools & Never overrides
    if !loadout.extra_tools.is_empty() {
        body = body.child(section_card(
            t,
            "Extra tools",
            Some(format!("{}", loadout.extra_tools.len())),
            chip_wrap(&loadout.extra_tools, t.status_success_bg, t.status_success_fg),
        ));
    }

    let mut never_items: Vec<String> = Vec::new();
    for g in &loadout.never_groups {
        never_items.push(format!("group:{g}"));
    }
    for tl in &loadout.never_tools {
        never_items.push(tl.clone());
    }
    if loadout.never_all_mcp {
        never_items.push(String::from("mcp:*"));
    } else {
        for m in &loadout.never_mcp {
            never_items.push(format!("mcp:{m}"));
        }
    }
    if !never_items.is_empty() {
        body = body.child(section_card(
            t,
            "Never available",
            Some(format!("{}", never_items.len())),
            chip_wrap(&never_items, t.status_danger_bg, t.status_danger_fg),
        ));
    }

    // 5. Skills & MCP servers
    let skills_body = if loadout.all_skills {
        text("All installed skills are visible.")
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
    } else if loadout.skills.is_empty() {
        text("No skills enabled in this loadout.")
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
    } else {
        chip_wrap(&loadout.skills, t.muted, t.foreground)
    };
    body = body.child(section_card(t, "Skills", None, skills_body));

    let mcp_body = if loadout.never_all_mcp {
        text("All MCP servers are forbidden by policy.")
            .font(text_xs(weight::NORMAL))
            .color(t.status_danger_fg)
    } else if loadout.all_mcp {
        text("All connected MCP servers are visible.")
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
    } else if loadout.mcp_servers.is_empty() {
        text("No MCP servers enabled in this loadout.")
            .font(text_xs(weight::NORMAL))
            .color(t.muted_foreground)
    } else {
        chip_wrap(&loadout.mcp_servers, t.muted, t.foreground)
    };
    body = body.child(section_card(t, "MCP servers", None, mcp_body));

    if is_harness {
        body = body.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(t.radius_md)
                .fill(t.muted.alpha(0.5))
                .child(icons::info(14.0, t.muted_foreground))
                .child(
                    text("External harness sessions manage their own tool surface; profile restart is unavailable.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.muted_foreground)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    col()
        .key(format!("loadout-panel/{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top)
        .child(body)
        .child(view_restart_dialog(s, cx, session_id))
}

// ---------------------------------------------------------------------------
// RestartDialog (`components/chat/loadout/RestartDialog.tsx`)
// ---------------------------------------------------------------------------

pub fn view_restart_dialog(s: &State, cx: &Cx<State>, session_id: &str) -> El {
    let key = restart_dialog_key(session_id);
    let open = s.ui.is_open(&key);
    let t = tok(cx);

    let (profiles, loading, draft) = with_cache(|c| {
        let profiles = c.profiles.clone().or_else(|| match &s.pickers.profiles_list {
            LoadStatus::Ready(list) => Some(list.clone()),
            _ => None,
        });
        (
            profiles.unwrap_or_default(),
            c.profiles_loading,
            c.restart.get(session_id).cloned().unwrap_or_default(),
        )
    });

    // Profile selection list (empty selection = Everything)
    let mut list = col()
        .w_full()
        .min_w(0.0)
        .max_h(260.0)
        .gap(6.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    let everything_selected = draft.selected.is_empty();
    let sid_all = session_id.to_owned();
    list = list.child(profile_pick_row(
        format!("{key}/everything"),
        "Everything (unrestricted)",
        Some("All built-in tool groups, skills, and MCP servers"),
        None,
        everything_selected,
        t,
        move |s, _tx| {
            with_cache(|c| {
                c.restart.entry(sid_all.clone()).or_default().selected.clear();
            });
            bump_ui(s, "restart-pick");
        },
    ));

    if loading && profiles.is_empty() {
        list = list.child(
            text("Loading profiles…")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .padding(8.0),
        );
    } else {
        for p in &profiles {
            let selected = draft.selected.iter().any(|x| x == &p.name);
            let sid_p = session_id.to_owned();
            let pname = p.name.clone();
            let size_tag = if p.measured_bytes > 0 {
                Some(format!("~{} tok", format_tokens(p.measured_bytes / 4)))
            } else {
                None
            };
            list = list.child(profile_pick_row(
                format!("{key}/p/{}", p.name),
                &profile_display_name(&p.name),
                p.description.as_deref(),
                size_tag.as_deref(),
                selected,
                t,
                move |s, _tx| {
                    with_cache(|c| {
                        let d = c.restart.entry(sid_p.clone()).or_default();
                        if let Some(pos) = d.selected.iter().position(|x| x == &pname) {
                            d.selected.remove(pos);
                        } else {
                            d.selected.push(pname.clone());
                        }
                    });
                    bump_ui(s, "restart-pick");
                },
            ));
        }
    }

    let warning_box = col()
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(t.radius_md)
        .fill(t.status_warning_bg)
        .border(1.0, t.status_warning_border.alpha(0.6))
        .child(
            text("What happens on restart")
                .font(text_xs(weight::MEDIUM))
                .color(t.status_warning_fg),
        )
        .child(
            text("• Conversation history stays intact; only the tool loadout changes.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.status_warning_fg.alpha(0.9))
                .w_full()
                .wrap(),
        )
        .child(
            text("• Prompt cache will rebuild on the next turn.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.status_warning_fg.alpha(0.9))
                .w_full()
                .wrap(),
        );

    let confirm_label = if draft.submitting {
        String::from("Restarting…")
    } else if draft.selected.is_empty() {
        String::from("Restart with Everything")
    } else if draft.selected.len() == 1 {
        String::from("Restart this chat with 1 profile")
    } else {
        format!("Restart this chat with {} profiles", draft.selected.len())
    };

    let cancel_key = key.clone();
    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{key}/cancel"))
            .disabled(draft.submitting),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.ui.close(&cancel_key);
    });

    let sid_submit = session_id.to_owned();
    let dlg_key = key.clone();
    let selected_submit = draft.selected.clone();
    let submit_btn = button_with(
        cx,
        confirm_label,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{key}/confirm"))
            .disabled(draft.submitting),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        with_cache(|c| {
            let d = c.restart.entry(sid_submit.clone()).or_default();
            d.submitting = true;
            d.error = None;
        });
        let sid_cb = sid_submit.clone();
        let dk_cb = dlg_key.clone();
        s.rpc.call::<SessionRestartWithProfiles>(
            (sid_submit.clone(), selected_submit.clone(), None, None),
            move |s, res, _tx| {
                with_cache(|c| {
                    let d = c.restart.entry(sid_cb.clone()).or_default();
                    d.submitting = false;
                    if let Err(e) = &res {
                        d.error = Some(e.message.clone());
                    }
                });
                if res.is_ok() {
                    s.ui.close(&dk_cb);
                    fetch_loadout(s, &sid_cb, true);
                }
                bump_ui(s, "restart-done");
            },
        );
    });

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(dialog_header(vec![
            dialog_title(cx, None, "Restart with profiles"),
            dialog_description(
                cx,
                None,
                "Choose one or more profiles to stack for this chat, or pick Everything for unrestricted access.",
            ),
        ]))
        .child(list)
        .child(warning_box);

    if let Some(err) = draft.error {
        content = content.child(
            text(err)
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    content = content.child(dialog_footer(
        cx,
        vec![cancel_btn, submit_btn],
        DialogFooterProps::default(),
    ));

    dialog_with(
        cx,
        key,
        open,
        content,
        DialogProps::default()
            .max_width(480.0)
            .a11y_label("Restart with profiles"),
    )
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

fn section_card(t: &Tok, title: &str, count: Option<String>, child: El) -> El {
    let mut hdr = row().w_full().items_center().justify_between().child(
        text(title)
            .font(text_xs(weight::MEDIUM))
            .color(t.foreground),
    );
    if let Some(cnt) = count {
        hdr = hdr.child(
            text(cnt)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.muted_foreground),
        );
    }
    col()
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0)
        .radius(t.radius_md)
        .fill(t.card)
        .border(1.0, t.border)
        .child(hdr)
        .child(child)
}

fn chip_wrap(items: &[String], bg: Color, fg: Color) -> El {
    let mut r = row().w_full().flex_wrap().gap(5.0);
    for item in items {
        r = r.child(
            row()
                .px(7.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(bg)
                .child(
                    text(item)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(fg),
                ),
        );
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn profile_pick_row(
    key: String,
    title: &str,
    desc: Option<&str>,
    size_tag: Option<&str>,
    selected: bool,
    t: &Tok,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title)
            .font(text_xs(weight::MEDIUM))
            .color(t.foreground)
            .truncate(),
    );
    if let Some(d) = desc.filter(|s| !s.is_empty()) {
        text_col = text_col.child(
            text(d)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
    }

    let mut r = row()
        .key(key)
        .role("checkbox")
        .checked(selected)
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .radius(t.radius_md)
        .fill(if selected {
            t.accent.alpha(0.7)
        } else {
            t.card
        })
        .border(
            1.0,
            if selected { t.ring } else { t.border },
        )
        .hover(t.accent.alpha(0.5))
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_press)
        .child(
            row()
                .size(16.0, 16.0)
                .center()
                .radius(4.0)
                .fill(if selected {
                    t.primary
                } else {
                    Color::TRANSPARENT
                })
                .border(1.0, if selected { t.primary } else { t.border })
                .child(if selected {
                    icons::check(11.0, t.primary_foreground)
                } else {
                    el()
                }),
        )
        .child(text_col);

    if let Some(tag) = size_tag {
        r = r.child(
            text(tag)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.muted_foreground),
        );
    }
    r
}
