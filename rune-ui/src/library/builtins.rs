//! Built-in tools enable/disable & always-ask list (`Builtins.tsx` + `lib/builtins.ts`).
//! Owned by lane `library-tools`.

use std::collections::BTreeMap;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, Tx, col, el, row, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::always_ask_select::{self, always_ask_summary};
use crate::library::tools::{
    self, CHAT_HINT, HideOp, NoticeTone, method_supported, render_name, risk_name, toggle_group,
};
use crate::theme::{text_px, text_sm, tok, weight};
use crate::ui::{BadgeProps, BadgeVariant, badge_with};
use crate::wire::methods;
use crate::wire::types::{BuiltinCategory, BuiltinTool, PolicyAction};

/// The entry naming a whole built-in category, in either scope (`cat:<id>`).
pub fn category_key(id: &str) -> String {
    format!("cat:{id}")
}

/// One tool's switch state: on, off for this chat, or off everywhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinSwitch {
    On,
    Session,
    Always,
}

impl BuiltinSwitch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Session => "session",
            Self::Always => "always",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "on" => Some(Self::On),
            "session" => Some(Self::Session),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// A category's 3-way switch state, plus `Mixed` when tools differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CategorySwitch {
    On,
    Session,
    Always,
    Mixed,
}

impl CategorySwitch {
    fn toggle_value(self) -> Option<&'static str> {
        match self {
            Self::On => Some("on"),
            Self::Session => Some("session"),
            Self::Always => Some("always"),
            Self::Mixed => None,
        }
    }
}

/// Determine a single built-in tool's switch state (`toolSwitch` in `lib/builtins.ts`).
pub fn tool_switch(t: &BuiltinTool) -> BuiltinSwitch {
    if t.disabled {
        BuiltinSwitch::Always
    } else if t.hidden {
        BuiltinSwitch::Session
    } else {
        BuiltinSwitch::On
    }
}

/// Determine a category's 3-way switch state (`categorySwitch` in `lib/builtins.ts`).
pub fn category_switch(c: &BuiltinCategory) -> CategorySwitch {
    if c.tools.is_empty() {
        return CategorySwitch::On;
    }
    let first = tool_switch(&c.tools[0]);
    if c.tools.iter().all(|t| tool_switch(t) == first) {
        match first {
            BuiltinSwitch::On => CategorySwitch::On,
            BuiltinSwitch::Session => CategorySwitch::Session,
            BuiltinSwitch::Always => CategorySwitch::Always,
        }
    } else {
        CategorySwitch::Mixed
    }
}

/// Session ops go to `set_mcp_hidden` (or draft hides); always ops go to `set_builtins_disabled`.
#[derive(Clone, Debug, Default)]
pub struct BuiltinOps {
    pub session: Vec<HideOp>,
    pub always: Vec<HideOp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpScope {
    Always,
    Session,
}

#[derive(Clone, Debug)]
struct ScopedOp {
    scope: OpScope,
    op: HideOp,
}

fn category_off(c: &BuiltinCategory, pred: impl Fn(&BuiltinTool) -> bool) -> Vec<HideOp> {
    let tools: Vec<String> = c
        .tools
        .iter()
        .filter(|t| pred(t))
        .map(|t| t.name.clone())
        .collect();
    let mut ops = vec![HideOp {
        names: vec![category_key(&c.id)],
        hidden: true,
    }];
    if !tools.is_empty() {
        ops.push(HideOp {
            names: tools,
            hidden: false,
        });
    }
    ops
}

fn category_on(c: &BuiltinCategory, pred: impl Fn(&BuiltinTool) -> bool) -> Vec<HideOp> {
    if c.tools.iter().any(pred) {
        let mut names = Vec::with_capacity(c.tools.len() + 1);
        names.push(category_key(&c.id));
        names.extend(c.tools.iter().map(|t| t.name.clone()));
        vec![HideOp {
            names,
            hidden: false,
        }]
    } else {
        Vec::new()
    }
}

fn tool_on(c: &BuiltinCategory, tool: &str, pred: impl Fn(&BuiltinTool) -> bool) -> Vec<HideOp> {
    let Some(t) = c.tools.iter().find(|x| x.name == tool) else {
        return Vec::new();
    };
    if !pred(t) {
        return Vec::new();
    }
    if !c.tools.iter().all(&pred) {
        return vec![HideOp {
            names: vec![tool.to_string()],
            hidden: false,
        }];
    }
    let others: Vec<String> = c
        .tools
        .iter()
        .filter(|x| x.name != tool)
        .map(|x| x.name.clone())
        .collect();
    let mut ops = Vec::new();
    if !others.is_empty() {
        ops.push(HideOp {
            names: others,
            hidden: true,
        });
    }
    ops.push(HideOp {
        names: vec![category_key(&c.id), tool.to_string()],
        hidden: false,
    });
    ops
}

/// Move a whole category to `to` (`categoryOps` in `lib/builtins.ts`).
pub fn category_ops(c: &BuiltinCategory, to: BuiltinSwitch, has_session: bool) -> BuiltinOps {
    if to == BuiltinSwitch::Session && !has_session {
        return BuiltinOps::default();
    }
    let in_session = |t: &BuiltinTool| t.hidden;
    let in_always = |t: &BuiltinTool| t.disabled;
    if to == BuiltinSwitch::Always {
        return BuiltinOps {
            always: category_off(c, in_always),
            session: if has_session {
                category_on(c, in_session)
            } else {
                Vec::new()
            },
        };
    }
    BuiltinOps {
        always: category_on(c, in_always),
        session: if !has_session {
            Vec::new()
        } else if to == BuiltinSwitch::Session {
            category_off(c, in_session)
        } else {
            category_on(c, in_session)
        },
    }
}

/// Move one tool of `c` to `to` (`toolOps` in `lib/builtins.ts`).
pub fn tool_ops(
    c: &BuiltinCategory,
    tool: &str,
    to: BuiltinSwitch,
    has_session: bool,
) -> BuiltinOps {
    if to == BuiltinSwitch::Session && !has_session {
        return BuiltinOps::default();
    }
    let Some(t) = c.tools.iter().find(|x| x.name == tool) else {
        return BuiltinOps::default();
    };
    let in_session = |x: &BuiltinTool| x.hidden;
    let in_always = |x: &BuiltinTool| x.disabled;
    if to == BuiltinSwitch::Always {
        return BuiltinOps {
            always: if t.disabled {
                Vec::new()
            } else {
                vec![HideOp {
                    names: vec![tool.to_string()],
                    hidden: true,
                }]
            },
            session: if has_session {
                tool_on(c, tool, in_session)
            } else {
                Vec::new()
            },
        };
    }
    BuiltinOps {
        always: tool_on(c, tool, in_always),
        session: if !has_session {
            Vec::new()
        } else if to == BuiltinSwitch::On {
            tool_on(c, tool, in_session)
        } else if t.hidden {
            Vec::new()
        } else {
            vec![HideOp {
                names: vec![tool.to_string()],
                hidden: true,
            }]
        },
    }
}

/// Send every turning-off op of both scopes before any turning-on op (`applyOrder` in `lib/builtins.ts`).
fn apply_order(ops: BuiltinOps) -> Vec<ScopedOp> {
    let mut all = Vec::with_capacity(ops.always.len() + ops.session.len());
    for op in ops.always {
        all.push(ScopedOp {
            scope: OpScope::Always,
            op,
        });
    }
    for op in ops.session {
        all.push(ScopedOp {
            scope: OpScope::Session,
            op,
        });
    }
    let mut ordered = Vec::with_capacity(all.len());
    for item in all.iter().filter(|x| x.op.hidden) {
        ordered.push(item.clone());
    }
    for item in all.into_iter().filter(|x| !x.op.hidden) {
        ordered.push(item);
    }
    ordered
}

/// Overlay draft hides onto `list_builtins(None)` when `session == Some("")`.
pub fn with_draft_hides(
    cats: &[BuiltinCategory],
    hidden: &BTreeMap<String, bool>,
) -> Vec<BuiltinCategory> {
    if hidden.is_empty() {
        return cats.to_vec();
    }
    cats.iter()
        .map(|c| {
            let cat_off = hidden.get(&category_key(&c.id)).copied().unwrap_or(false);
            let tools = c
                .tools
                .iter()
                .map(|t| {
                    let mut copy = t.clone();
                    let per_tool = hidden.get(&t.name).copied().unwrap_or(t.hidden);
                    copy.hidden = cat_off || per_tool;
                    copy
                })
                .collect();
            BuiltinCategory {
                id: c.id.clone(),
                label: c.label.clone(),
                description: c.description.clone(),
                tools,
            }
        })
        .collect()
}

/// Effective policy line under a built-in tool name (`effectiveLine` in `Builtins.tsx`).
pub fn effective_line(t: &BuiltinTool) -> Option<String> {
    let base = match t.action? {
        PolicyAction::Allow => "Runs without asking",
        PolicyAction::Ask => "Asks before running",
        PolicyAction::Deny => "Refused (policy or cap)",
    };
    let asks = t.secret_asks.as_deref().unwrap_or(&[]);
    if asks.is_empty() {
        Some(base.to_string())
    } else {
        Some(format!(
            "{base}; asks when it uses {} (always ask)",
            always_ask_summary(asks)
        ))
    }
}

/// Search built-in categories (`search` in `Builtins.tsx`).
/// A category whose label, description or id matches shows every tool; otherwise only matching tools.
fn search_categories(
    cats: &[BuiltinCategory],
    query: &str,
) -> Vec<(BuiltinCategory, Vec<BuiltinTool>)> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return cats.iter().map(|c| (c.clone(), c.tools.clone())).collect();
    }
    let mut out = Vec::new();
    for c in cats {
        if c.label.to_lowercase().contains(&q)
            || c.description.to_lowercase().contains(&q)
            || c.id.to_lowercase().contains(&q)
        {
            out.push((c.clone(), c.tools.clone()));
        } else {
            let matching: Vec<BuiltinTool> = c
                .tools
                .iter()
                .filter(|t| {
                    t.name.to_lowercase().contains(&q)
                        || t.description.to_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            if !matching.is_empty() {
                out.push((c.clone(), matching));
            }
        }
    }
    out
}

/// Execute `BuiltinOps` in `apply_order`, then refresh builtins (whether every step succeeded or not).
fn apply_builtin_ops(s: &mut State, session: Option<String>, ops: BuiltinOps) {
    let ordered = apply_order(ops);
    if ordered.is_empty() {
        return;
    }
    s.library.tools.builtins_busy = true;
    run_builtin_steps(s, session, ordered, 0);
}

fn run_builtin_steps(
    s: &mut State,
    session: Option<String>,
    steps: Vec<ScopedOp>,
    idx: usize,
) {
    if idx >= steps.len() {
        s.library.tools.builtins_busy = false;
        tools::refresh_builtins(s, session);
        return;
    }

    let step = steps[idx].clone();
    match step.scope {
        OpScope::Always => {
            let rpc_session = session.clone().filter(|id| !id.is_empty());
            let next_session = session.clone();
            s.rpc.call::<methods::SetBuiltinsDisabled>(
                (step.op.names, step.op.hidden, rpc_session),
                move |s, res, _tx| match res {
                    Ok(()) => run_builtin_steps(s, next_session, steps, idx + 1),
                    Err(err) => {
                        s.library.tools.builtins_busy = false;
                        tools::set_notice(s, NoticeTone::Error, err.message);
                        tools::refresh_builtins(s, next_session);
                    }
                },
            );
        }
        OpScope::Session => match session.as_deref() {
            None => {
                s.library.tools.builtins_busy = false;
                tools::set_notice(s, NoticeTone::Error, "Open a chat first");
                tools::refresh_builtins(s, session);
            }
            Some("") => {
                for name in &step.op.names {
                    s.library
                        .tools
                        .draft_hidden
                        .insert(name.clone(), step.op.hidden);
                }
                run_builtin_steps(s, session, steps, idx + 1);
            }
            Some(sess_id) => {
                let sess_id = sess_id.to_string();
                let next_session = session.clone();
                s.rpc.call::<methods::SetMcpHidden>(
                    (sess_id, step.op.names, step.op.hidden),
                    move |s, res, _tx| match res {
                        Ok(()) => run_builtin_steps(s, next_session, steps, idx + 1),
                        Err(err) => {
                            s.library.tools.builtins_busy = false;
                            tools::set_notice(s, NoticeTone::Error, err.message);
                            tools::refresh_builtins(s, next_session);
                        }
                    },
                );
            }
        },
    }
}

/// Render the `Builtins` panel (`Builtins.tsx`).
///
/// `session`: a chat id, `Some("")` for a draft chat (hides live in `ToolsState::draft_hidden`),
/// or `None` for harness-wide management only.
pub fn view(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let can_query = method_supported(s, &["list_builtins"]);

    // Prefer structured `builtin_categories`, falling back to synthesizing one category if a
    // headless scene populated only the frozen `ToolsState.builtins` field directly.
    let base_cats: Vec<BuiltinCategory> = if !ts.builtin_categories.is_empty() {
        ts.builtin_categories.clone()
    } else if !ts.builtins.is_empty() {
        vec![BuiltinCategory {
            id: "builtins".to_string(),
            label: "Built-in tools".to_string(),
            description: String::new(),
            tools: ts.builtins.clone(),
        }]
    } else {
        Vec::new()
    };

    let cats = if session == Some("") {
        with_draft_hides(&base_cats, &ts.draft_hidden)
    } else {
        base_cats
    };

    let query = ts.query.as_str();
    let searching = query.trim();
    let shown = search_categories(&cats, query);
    let approvals_off = s
        .new_chat
        .approvals
        .as_ref()
        .is_some_and(|a| !a.global);

    let mut root = col()
        .key("library/tools/builtins")
        .w_full()
        .gap(4.0);

    // Section heading ("Built-in tools").
    root = root.child(
        row()
            .key("library/tools/builtins/heading")
            .w_full()
            .items_center()
            .pb(4.0)
            .child(
                text("Built-in tools")
                    .font(text_px(15.0, 22.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            ),
    );

    if session.is_none() {
        root = root.child(
            text(format!("\"Off here\" needs a chat. {CHAT_HINT}"))
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
        if approvals_off {
            root = root.child(
                text("Approvals are off: built-ins run without asking, except what always asks (each row says so).")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }
    }

    // Built-in search input (`h-9 rounded-[10px] bg-layer-2` with leading Search icon).
    let search_field = text_input(&ts.query_edit, text_sm(weight::NORMAL))
        .key("library/tools/builtins/search-input")
        .single_line()
        .align_y(Align::Center)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .color(t.fg_primary)
        .caret(t.fg_primary, t.primary.alpha(0.25))
        .placeholder("Search built-in tools", t.fg_tertiary)
        .label("Search built-in tools")
        .on_edit(|s: &mut State| &mut s.library.tools.query_edit)
        .on_input_change(|s: &mut State, _tx: &mut Tx| {
            s.library.tools.query = s.library.tools.query_edit.text().to_string();
        })
        .on_input_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Escape && !s.library.tools.query.is_empty() {
                s.library.tools.query_edit.clear();
                s.library.tools.query.clear();
                true
            } else {
                false
            }
        });

    let search_box = col()
        .key("library/tools/builtins/search-wrap")
        .w_full()
        .py(8.0)
        .child(
            row()
                .w_full()
                .h(36.0)
                .px(10.0)
                .gap(8.0)
                .items_center()
                .radius(10.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.input)
                .child(icons::search(16.0, t.fg_tertiary).shrink_by(0.0))
                .child(search_field),
        );
    root = root.child(search_box);

    if can_query && ts.builtins_loading && cats.is_empty() {
        root = root.child(
            text("Loading…")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .py(8.0),
        );
    }

    if let Some(err) = ts.builtins_error.as_deref() {
        root = root.child(
            text(err)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.destructive)
                .wrap()
                .py(8.0),
        );
    }

    if !ts.builtins_loading && ts.builtins_error.is_none() && cats.is_empty() {
        root = root.child(
            text("This engine has no built-in tools to switch.")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else if !cats.is_empty() && shown.is_empty() {
        root = root.child(
            text(format!("No built-in tool matches \"{searching}\"."))
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else {
        let total_shown = shown.len();
        for (idx, (category, tools)) in shown.into_iter().enumerate() {
            let is_last = idx + 1 == total_shown;
            root = root.child(render_category_row(
                s,
                cx,
                &category,
                &tools,
                searching,
                session,
                is_last,
            ));
        }
    }

    root
}

fn render_category_row(
    s: &State,
    cx: &mut Cx<State>,
    c: &BuiltinCategory,
    tools: &[BuiltinTool],
    searching: &str,
    session: Option<&str>,
    is_last: bool,
) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let is_open = if !searching.is_empty() {
        match ts.builtin_search_overrides.get(&c.id) {
            Some((saved_q, open)) if saved_q == searching => *open,
            _ => true,
        }
    } else {
        ts.expanded_builtin_cats.contains(&c.id)
    };

    let sw = category_switch(c);
    let on_count = c
        .tools
        .iter()
        .filter(|tool| tool_switch(tool) == BuiltinSwitch::On)
        .count();

    let mut chevron = icons::chevron_right(16.0, t.fg_tertiary)
        .mt(2.0)
        .shrink_by(0.0);
    if is_open {
        chevron = chevron.rotate(std::f32::consts::FRAC_PI_2);
    }

    let cat_id_toggle = c.id.clone();
    let search_toggle = searching.to_string();
    let next_open = !is_open;
    let header_btn = row()
        .key(format!("library/tools/builtins/cat/{}/trigger", c.id))
        .role("button")
        .label(format!("{} ({on_count} of {} on)", c.label, c.tools.len()))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .fill(Color::TRANSPARENT)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if !search_toggle.is_empty() {
                s.library
                    .tools
                    .builtin_search_overrides
                    .insert(cat_id_toggle.clone(), (search_toggle.clone(), next_open));
            } else if next_open {
                s.library
                    .tools
                    .expanded_builtin_cats
                    .insert(cat_id_toggle.clone());
            } else {
                s.library
                    .tools
                    .expanded_builtin_cats
                    .remove(&cat_id_toggle);
            }
        })
        .child(chevron)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .flex_wrap()
                        .items_baseline()
                        .gaps(2.0, 8.0)
                        .child(
                            text(c.label.clone())
                                .font(text_sm(weight::MEDIUM))
                                .color(t.fg_primary)
                                .wrap(),
                        )
                        .child(
                            text(format!("{on_count} of {} on", c.tools.len()))
                                .font(text_px(13.0, 18.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .shrink_by(0.0),
                        ),
                )
                .child(if !c.description.is_empty() {
                    text(c.description.clone())
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap()
                } else {
                    el().size(0.0, 0.0)
                }),
        );

    let cat_for_ops = c.clone();
    let sess_for_ops = session.map(str::to_string);
    let has_session = session.is_some();
    let switch_group = render_switch_group(
        cx,
        &format!("library/tools/builtins/cat/{}/switch", c.id),
        &c.label,
        sw.toggle_value(),
        session,
        ts.builtins_busy,
        false,
        move |s: &mut State, to: BuiltinSwitch, _tx: &mut Tx| {
            let ops = category_ops(&cat_for_ops, to, has_session);
            apply_builtin_ops(s, sess_for_ops.clone(), ops);
        },
    );

    let mut controls = row()
        .key(format!("library/tools/builtins/cat/{}/controls", c.id))
        .mt(8.0)
        .ml(24.0)
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .child(switch_group);

    if sw == CategorySwitch::Mixed {
        controls = controls.child(badge_with(
            cx,
            "Mixed",
            BadgeProps::new(BadgeVariant::Outline),
        ));
    }

    let mut container = col()
        .key(format!("library/tools/builtins/cat/{}", c.id))
        .w_full()
        .py(12.0)
        .child(header_btn)
        .child(controls);

    if !is_last {
        container = container.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }

    if is_open {
        let mut content = col()
            .key(format!("library/tools/builtins/cat/{}/content", c.id))
            .mt(8.0)
            .ml(24.0);
        let len = tools.len();
        for (idx, tool) in tools.iter().enumerate() {
            content = content.child(render_tool_row(
                s,
                cx,
                c,
                tool,
                session,
                idx + 1 == len,
            ));
        }
        container = container.child(content);
    }

    container
}

fn render_tool_row(
    s: &State,
    cx: &mut Cx<State>,
    category: &BuiltinCategory,
    tool: &BuiltinTool,
    session: Option<&str>,
    is_last: bool,
) -> El {
    let t = tok(cx);
    let narrow = cx.window_width() < 640.0;

    let mut name_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_baseline()
        .gaps(2.0, 8.0)
        .child(render_name(&tool.name, cx, true))
        .child(
            text(risk_name(tool.risk))
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    if tool.direct {
        name_row = name_row.child(badge_with(
            cx,
            "direct",
            BadgeProps::new(BadgeVariant::Outline),
        ));
    }

    let mut info_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(name_row)
        .child(
            text(tool.description.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    if let Some(eff) = effective_line(tool) {
        info_col = info_col.child(
            text(eff)
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    let cat_for_ops = category.clone();
    let tool_name_ops = tool.name.clone();
    let sess_for_ops = session.map(str::to_string);
    let has_session = session.is_some();
    let switch_el = render_switch_group(
        cx,
        &format!("library/tools/builtins/tool/{}/switch", tool.name),
        &tool.name,
        Some(tool_switch(tool).as_str()),
        session,
        s.library.tools.builtins_busy,
        true,
        move |s: &mut State, to: BuiltinSwitch, _tx: &mut Tx| {
            let ops = tool_ops(&cat_for_ops, &tool_name_ops, to, has_session);
            apply_builtin_ops(s, sess_for_ops.clone(), ops);
        },
    );

    let actions = row()
        .shrink_by(0.0)
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .child(always_ask_select::view(s, cx, &tool.name, session, false))
        .child(switch_el);

    let mut line = if narrow {
        col()
            .key(format!("library/tools/builtins/tool/{}", tool.name))
            .w_full()
            .gap(8.0)
            .py(8.0)
            .child(info_col)
            .child(actions)
    } else {
        row()
            .key(format!("library/tools/builtins/tool/{}", tool.name))
            .w_full()
            .items_start()
            .gap(12.0)
            .py(8.0)
            .child(info_col)
            .child(actions)
    };

    if !is_last {
        line = line.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }
    line
}

#[allow(clippy::too_many_arguments)]
fn render_switch_group(
    cx: &Cx<State>,
    key: &str,
    label: &str,
    value: Option<&str>,
    session: Option<&str>,
    disabled: bool,
    compact: bool,
    on_change: impl Fn(&mut State, BuiltinSwitch, &mut Tx) + 'static,
) -> El {
    let no_session = session.is_none();
    let session_tip = if no_session { Some(CHAT_HINT) } else { None };
    let mut group = toggle_group(
        cx,
        key,
        &format!("{label}: on or off"),
        value,
        &[
            ("on", "On", disabled, None),
            ("session", "Off here", disabled || no_session, session_tip),
            ("always", "Off always", disabled, None),
        ],
        compact,
        disabled,
        move |s: &mut State, val: &'static str, tx: &mut Tx| {
            if let Some(sw) = BuiltinSwitch::from_str(val) {
                on_change(s, sw, tx);
            }
        },
    );
    if let Some(tip) = session_tip {
        group = group.help(tip);
    }
    group
}
