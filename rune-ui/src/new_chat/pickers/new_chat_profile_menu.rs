//! Compact borderless Tool Profile icon picker for the new-chat options row.
//!
//! Direct port of `profileChipLabel`, `toggleProfileSelection`, `ProfileCheckboxItem`, and
//! `NewChatProfileMenu` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
//! (lines 412–713), plus the stacked `profile_measure` payload builder from
//! `crates/desktop/ui/src/components/profiles/stack.ts`.

use std::collections::{BTreeMap, BTreeSet};

use rune::{Color, Cursor, Cx, El, Span, TextStyle, Tx, col, el, rich, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::LoadStatus;
use crate::new_chat::pickers::defaults::{
    NativeOnlyAction, format_tokens, profile_display_name, session_caps,
};
use crate::new_chat::pickers::icon_picker_menu::{
    IconPickerMenuProps, icon_picker_menu, picker_separator, row_sep,
};
use crate::theme::{self, Tok};
use crate::wire::types::{AgentProfileInput, GroupState, ProfileSummary};

pub const PROFILE_MENU_KEY: &str = "new-chat/profile-picker";

/// Visible chip label for the picked new-chat profiles (`profileChipLabel`):
/// `'Everything'`, `'Coding'`, `'Coding + Research'`, or `'N profiles'`.
pub fn profile_chip_label(selected: &[String]) -> String {
    let clean: Vec<&str> = selected
        .iter()
        .map(String::as_str)
        .filter(|n| !n.trim().is_empty())
        .collect();
    match clean.len() {
        0 => "Everything".to_string(),
        1 => profile_display_name(clean[0]),
        2 => format!(
            "{} + {}",
            profile_display_name(clean[0]),
            profile_display_name(clean[1])
        ),
        n => format!("{n} profiles"),
    }
}

/// Checkbox stacking transition for the new-chat profile picker (`toggleProfileSelection`):
/// - Ticking `'everything'` clears all stacked profiles (`None` = Everything default).
/// - Ticking any profile unticks Everything and adds it to the stack.
/// - Unticking the last picked profile returns to Everything (`None`).
pub fn toggle_profile_selection(current: &[String], name: &str) -> Option<Vec<String>> {
    let clean = name.trim();
    if clean.is_empty() || clean == "everything" {
        return None;
    }
    let selected: Vec<String> = current
        .iter()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let next: Vec<String> = if selected.iter().any(|n| n == clean) {
        selected.into_iter().filter(|n| n != clean).collect()
    } else {
        let mut out = selected;
        out.push(clean.to_string());
        out
    };
    if next.is_empty() { None } else { Some(next) }
}

fn group_state_rank(s: GroupState) -> u8 {
    match s {
        GroupState::Off => 0,
        GroupState::OnRequest => 1,
        GroupState::Included => 2,
    }
}

fn more_permissive(a: GroupState, b: GroupState) -> GroupState {
    if group_state_rank(a) >= group_state_rank(b) {
        a
    } else {
        b
    }
}

fn is_all_mcp(entry: &str) -> bool {
    let t = entry.trim();
    t == "*" || t == "mcp:*"
}

fn bare_mcp_server(entry: &str) -> &str {
    let t = entry.trim();
    t.strip_prefix("mcp:").map(str::trim).unwrap_or(t)
}

/// Build the merged `Profile` payload sent to `profile_measure` when 2+ profiles are stacked
/// (`buildStackMeasurePlan(...).profilesOnly` in `components/profiles/stack.ts`).
pub fn build_stacked_measure_profile(selected: &[&ProfileSummary]) -> Option<AgentProfileInput> {
    if selected.len() < 2 {
        return None;
    }

    let mut group_ids = BTreeSet::new();
    for p in selected {
        for gid in p.groups.keys() {
            group_ids.insert(gid.clone());
        }
    }

    let mut groups: BTreeMap<String, GroupState> = BTreeMap::new();
    for gid in group_ids {
        let mut top = GroupState::Off;
        for p in selected {
            let st = p.groups.get(&gid).copied().unwrap_or(GroupState::Off);
            top = more_permissive(top, st);
        }
        if top != GroupState::Off {
            groups.insert(gid, top);
        }
    }

    let mut all_skills = false;
    let mut skills_set = BTreeSet::new();
    for p in selected {
        for s in &p.skills {
            if s == "*" {
                all_skills = true;
            } else if !s.trim().is_empty() {
                skills_set.insert(s.clone());
            }
        }
    }
    let skills: Vec<String> = if all_skills {
        vec!["*".to_string()]
    } else {
        skills_set.into_iter().collect()
    };

    let mut all_mcp = false;
    let mut mcp_servers = BTreeSet::new();
    for p in selected {
        for m in &p.mcp {
            if is_all_mcp(m) {
                all_mcp = true;
            } else {
                let srv = bare_mcp_server(m);
                if !srv.is_empty() {
                    mcp_servers.insert(srv.to_string());
                }
            }
        }
    }
    let mcp: Vec<String> = if all_mcp {
        vec!["*".to_string()]
    } else {
        mcp_servers.into_iter().map(|s| format!("mcp:{s}")).collect()
    };

    let mut tools_set = BTreeSet::new();
    for p in selected {
        for tool in &p.tools {
            let t = tool.trim();
            if !t.is_empty() {
                tools_set.insert(t.to_string());
            }
        }
    }
    let tools: Vec<String> = tools_set.into_iter().collect();

    if groups.is_empty() && skills.is_empty() && mcp.is_empty() && tools.is_empty() {
        return None;
    }

    Some(AgentProfileInput {
        name: Some("profiles".to_string()),
        description: None,
        groups: Some(groups),
        skills: Some(skills),
        mcp: Some(mcp),
        tools: Some(tools),
    })
}

#[allow(clippy::too_many_arguments)]
fn profile_checkbox_item(
    cx: &mut Cx<State>,
    key: impl Into<String>,
    checked: bool,
    name: String,
    description: Option<&str>,
    token_size: Option<u64>,
    token_model: Option<&str>,
    warning: Option<&str>,
    keep_open: bool,
    on_toggle: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = theme::tok(cx);

    // Checkbox square: `mt-0.5 grid size-4 shrink-0 place-items-center rounded-[4px] border`
    let mut box_el = el()
        .a11y_hidden()
        .mt(2.0)
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .fill(if checked {
            t.primary
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if checked {
                t.primary
            } else {
                t.foreground.alpha(0.35)
            },
        );
    if checked {
        box_el = box_el.child(icons::check(12.0, t.primary_foreground));
    }

    let mut text_col = col().grow(1.0).min_w(0.0).child(
        text(name)
            .font(TextStyle::new(14.0, 500.0).lh(17.5))
            .color(t.popover_foreground)
            .truncate(),
    );

    if let Some(warn) = warning {
        text_col = text_col.child(
            text(warn)
                .font(TextStyle::new(11.5, 400.0).lh(15.8))
                .color(t.status_warning_fg)
                .w_full()
                .mt(2.0)
                .wrap(),
        );
    } else if let Some(desc) = description.filter(|d| !d.is_empty()) {
        text_col = text_col.child(
            text(desc)
                .font(TextStyle::new(11.5, 400.0).lh(15.8))
                .color(t.fg_secondary)
                .w_full()
                .mt(2.0)
                .wrap()
                .max_lines(2),
        );
    }

    let mut item = row()
        .key(key.into())
        .role("menuitemcheckbox")
        .checked(checked)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .items_start()
        .gap(10.0)
        .px(8.0)
        .py(6.0)
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .focus_fill(t.accent)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if !keep_open {
                s.ui.close(PROFILE_MENU_KEY);
            }
            on_toggle(s, tx);
        })
        .child(box_el)
        .child(text_col);

    if let Some(toks) = token_size {
        let mut tok_el = text(format_tokens(toks))
            .font(TextStyle::new(11.0, 400.0).mono().lh(14.0).features("'tnum' 1"))
            .color(t.fg_tertiary)
            .pt(2.0);
        if let Some(model) = token_model.filter(|m| !m.is_empty()) {
            tok_el = tok_el.help(format!("measured for {model}"));
        }
        item = item.child(tok_el);
    }

    item
}

fn bold_summary(prefix: &str, highlight: &str, suffix: &str, t: &Tok) -> El {
    let full = format!("{prefix}{highlight}{suffix}");
    let start = prefix.len();
    let end = start + highlight.len();
    rich(
        full,
        vec![Span::new(start, end).weight(600.0).color(t.foreground)],
    )
    .font(TextStyle::new(11.5, 400.0).lh(16.0))
    .color(t.fg_secondary)
    .truncate()
    .grow(1.0)
    .min_w(0.0)
}

/// Cross-lane entry point placed by `crate::new_chat` inside the new-chat options row.
///
/// Only shown for native theuth-harness chats when `profiles_list` is supported.
pub fn new_chat_profile_menu(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    if !caps.can(NativeOnlyAction::Toolset) || !s.pickers.capabilities.profiles_supported {
        return el().hidden(true);
    }

    let t = theme::tok(cx);
    let selected: Vec<String> = s
        .pickers
        .profiles
        .iter()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let active = !selected.is_empty();
    let chip_label = profile_chip_label(&selected);
    let full_names = if active {
        selected
            .iter()
            .map(|n| profile_display_name(n))
            .collect::<Vec<_>>()
            .join(" + ")
    } else {
        "Everything".to_string()
    };
    let aria_label = format!("Profile: {full_names}");

    let profiles_slice: &[ProfileSummary] = match &s.pickers.profiles_list {
        LoadStatus::Ready(rows) => rows.as_slice(),
        _ => &[],
    };
    let by_name: BTreeMap<&str, &ProfileSummary> = profiles_slice
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let everything_summary = by_name.get("everything").copied();
    let listed: Vec<&ProfileSummary> = profiles_slice
        .iter()
        .filter(|p| p.name != "everything")
        .collect();
    let unknown_selected: Vec<&String> = selected
        .iter()
        .filter(|name| !by_name.contains_key(name.as_str()))
        .collect();
    let selected_summaries: Vec<&ProfileSummary> = selected
        .iter()
        .filter_map(|name| by_name.get(name.as_str()).copied())
        .collect();

    let everything_tokens = s
        .pickers
        .stacked_measure
        .result
        .as_ref()
        .map(|r| r.everything_size)
        .or_else(|| everything_summary.map(|p| p.token_size));
    let fallback_sum: u64 = selected_summaries.iter().map(|p| p.token_size).sum();
    let fallback_stacked = match everything_tokens {
        Some(cap) => fallback_sum.min(cap),
        None => fallback_sum,
    };

    let vs_suffix = match everything_tokens {
        Some(ev) => format!(" per request (vs {})", format_tokens(ev)),
        None => " per request".to_string(),
    };

    let footer_summary = if !active {
        match everything_tokens {
            Some(ev) => bold_summary("Everything: ", &format_tokens(ev), " per request", t),
            None => text("Everything · default")
                .font(TextStyle::new(11.5, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        }
    } else if selected_summaries.len() == 1 && unknown_selected.is_empty() {
        bold_summary(
            "Selected: ",
            &format_tokens(selected_summaries[0].token_size),
            &vs_suffix,
            t,
        )
    } else if selected_summaries.len() >= 2 {
        if let Some(res) = &s.pickers.stacked_measure.result {
            bold_summary("Stacked: ", &format_tokens(res.token_size), &vs_suffix, t)
        } else if s.pickers.capabilities.profile_measure_supported
            && s.pickers.stacked_measure.loading
            && unknown_selected.is_empty()
        {
            text("Stacked: Measuring…")
                .font(TextStyle::new(11.5, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
        } else {
            bold_summary(
                "Stacked: ",
                &format!("~{}", format_tokens(fallback_stacked)),
                &vs_suffix,
                t,
            )
        }
    } else {
        text(chip_label)
            .font(TextStyle::new(11.5, 400.0).lh(16.0))
            .color(t.fg_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
    };

    // Menu header: `flex items-baseline justify-between gap-2 px-2 pt-1.5 pb-1 text-[11px] text-fg-tertiary`
    let menu_header = row()
        .w_full()
        .items_baseline()
        .justify_between()
        .gap(8.0)
        .px(8.0)
        .pt(6.0)
        .pb(4.0)
        .child(
            text("Tool profile for this chat")
                .font(TextStyle::new(11.0, 500.0).lh(15.0))
                .color(t.fg_tertiary),
        )
        .child(
            text("fixed once the chat starts")
                .font(TextStyle::new(11.0, 400.0).lh(15.0))
                .color(t.fg_tertiary.alpha(0.8)),
        );

    // Menu footer: `flex items-center justify-between gap-3 border-t border-border px-2 pt-2 pb-1 text-[11.5px] text-fg-secondary`
    let edit_link_text = "Edit profiles…";
    let edit_link = el()
        .key("new-chat/profile-picker/edit-profiles")
        .role("link")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_group()
        .on_press(|s: &mut State, _tx: &mut Tx| {
            s.ui.close(PROFILE_MENU_KEY);
        })
        .child(
            rich(
                edit_link_text,
                vec![Span::new(0, edit_link_text.len()).underline(t.fg_secondary)],
            )
            .font(TextStyle::new(11.5, 400.0).lh(16.0))
            .color(t.fg_secondary)
            .group_color(t.foreground),
        );

    let menu_footer = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .px(8.0)
        .pt(8.0)
        .pb(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(footer_summary)
        .child(edit_link);

    // Items list
    let mut items = Vec::new();
    items.push(profile_checkbox_item(
        cx,
        "new-chat/profile-picker/everything",
        !active,
        "Everything".to_string(),
        Some("Every tool group, skill and MCP server. Default."),
        everything_summary.map(|p| p.token_size),
        everything_summary.map(|p| p.token_model.as_str()),
        None,
        false,
        |s: &mut State, _tx: &mut Tx| {
            crate::new_chat::pickers::set_profiles(s, None);
        },
    ));
    items.push(picker_separator(cx));

    match &s.pickers.profiles_list {
        LoadStatus::Loading => {
            items.push(
                el().role("status").px(8.0).py(6.0).child(
                    text("Loading profiles…")
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                ),
            );
        }
        LoadStatus::Error(err) => {
            items.push(
                el().role("alert").px(8.0).py(6.0).child(
                    text(format!("Could not load profiles: {err}"))
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.status_danger_fg)
                        .w_full()
                        .wrap(),
                ),
            );
        }
        LoadStatus::Ready(_) => {
            if listed.is_empty() && unknown_selected.is_empty() {
                items.push(
                    el().px(8.0).py(6.0).child(
                        text("No custom profiles saved yet.")
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(t.fg_tertiary),
                    ),
                );
            } else {
                for p in &listed {
                    let p_name = p.name.clone();
                    let is_checked = selected.iter().any(|n| n == &p.name);
                    items.push(profile_checkbox_item(
                        cx,
                        format!("new-chat/profile-picker/item/{}", p.name),
                        is_checked,
                        profile_display_name(&p.name),
                        p.description.as_deref(),
                        Some(p.token_size),
                        Some(p.token_model.as_str()),
                        None,
                        true,
                        move |s: &mut State, _tx: &mut Tx| {
                            let next = toggle_profile_selection(&s.pickers.profiles, &p_name);
                            crate::new_chat::pickers::set_profiles(s, next);
                        },
                    ));
                }
                for name in &unknown_selected {
                    let u_name = (*name).clone();
                    items.push(profile_checkbox_item(
                        cx,
                        format!("new-chat/profile-picker/unknown/{u_name}"),
                        true,
                        profile_display_name(&u_name),
                        None,
                        None,
                        None,
                        Some("Profile not found on this engine"),
                        true,
                        move |s: &mut State, _tx: &mut Tx| {
                            let next = toggle_profile_selection(&s.pickers.profiles, &u_name);
                            crate::new_chat::pickers::set_profiles(s, next);
                        },
                    ));
                }
            }
        }
    }

    let open = s.ui.is_open(PROFILE_MENU_KEY);
    let icon_color = if active || open {
        t.foreground
    } else {
        t.fg_secondary
    };

    let menu = icon_picker_menu(
        s,
        cx,
        IconPickerMenuProps {
            key: PROFILE_MENU_KEY,
            aria_label: aria_label.clone(),
            tooltip: aria_label,
            active,
            disabled: s.pickers.opening,
            // `w-[min(23rem,calc(100vw-1rem))] p-1.5` -> 368px, padding 6px
            content_width: 368.0,
            content_padding: 6.0,
            trigger: icons::layers(16.0, icon_color).group_color(t.foreground),
            header: Some(menu_header),
            footer: Some(menu_footer),
            items,
        },
    );

    // `leadingSeparator` is true inside `CreateOptions`
    row()
        .key("new-chat/profile-picker-wrap")
        .items_center()
        .child(row_sep(cx))
        .child(menu)
}
