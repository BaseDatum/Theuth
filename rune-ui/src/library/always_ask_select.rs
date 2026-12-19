//! Per-tool / per-MCP-server always-ask selector (`components/library/AlwaysAskSelect.tsx`)
//! and always-ask key formatting helpers (`lib/always-ask.ts`, `components/library/secrets/labels.ts`).
//!
//! Owned by lane `library-tools`.

use std::collections::BTreeMap;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, FocusGroupAxis, HasPopup, Key, KeyEvent, Orientation,
    ScrollSpec, Side, Tx, col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::library::tools::{self, method_supported};
use crate::theme::{text_sm, tok};
use crate::ui::{
    OVERLAY_POPOVERS, apply_shadow_md, control_ring_color, popover_transition, radius_md,
    radius_sm, shadow_xs,
};
use crate::wire::methods;
use crate::wire::types::AlwaysAskState;

/// Sentinel value for an entry inherited from an ancestor chat: shown in the trigger, never picked.
const INHERITED: &str = "inherited";

/// Direction ordering when summarizing secret always-ask entries (`lib/always-ask.ts`).
const DIRECTION_ORDER: &[&str] = &["read", "write", "send", "delete"];

/// A tool or server row's always-ask level: not marked, marked for this chat, or harness-wide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlwaysAskLevel {
    Off,
    Session,
    Always,
}

impl AlwaysAskLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Session => "session",
            Self::Always => "always",
        }
    }

    pub fn from_str(v: &str) -> Option<Self> {
        match v {
            "off" => Some(Self::Off),
            "session" => Some(Self::Session),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// Key naming a whole MCP server in `always_ask` (`lib/always-ask.ts#serverKey`).
pub fn server_key(server: &str) -> String {
    format!("mcp:{server}")
}

/// Effective always-ask state for `name`, merging draft entries when `session == Some("")`.
pub fn effective_always_ask(s: &State, session: Option<&str>) -> Option<AlwaysAskState> {
    let base = s.library.tools.always_ask.as_ref()?;
    if session == Some("") {
        let mut session_list: Vec<String> =
            s.library.tools.draft_always_ask.iter().cloned().collect();
        session_list.sort();
        Some(AlwaysAskState {
            global: base.global.clone(),
            session: session_list,
            inherited: base.inherited.clone(),
        })
    } else {
        Some(base.clone())
    }
}

/// Where `name` stands in `state`. `inherited == true` means an ancestor chat marked it
/// so the child chat cannot unmark it here.
pub fn always_ask_of(state: Option<&AlwaysAskState>, name: &str) -> (AlwaysAskLevel, bool) {
    let Some(st) = state else {
        return (AlwaysAskLevel::Off, false);
    };
    if st.global.iter().any(|x| x == name) {
        return (AlwaysAskLevel::Always, false);
    }
    if st.session.iter().any(|x| x == name) {
        return (AlwaysAskLevel::Session, false);
    }
    if st.inherited.iter().any(|x| x == name) {
        return (AlwaysAskLevel::Session, true);
    }
    (AlwaysAskLevel::Off, false)
}

/// Parse a `secret:<backend>/<conn>:<dir>` always-ask key (`secrets/labels.ts#parseAskKey`).
pub fn parse_ask_key(key: &str) -> Option<(&str, &str, &str)> {
    let rest = key.strip_prefix("secret:")?;
    let (backend, tail) = rest.split_once('/')?;
    if !matches!(backend, "aws" | "bw") {
        return None;
    }
    let (conn, dir) = tail.split_once(':')?;
    if conn.is_empty()
        || conn.len() > 32
        || !conn
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    if !matches!(dir, "read" | "write" | "delete" | "send") {
        return None;
    }
    Some((backend, conn, dir))
}

/// Human label for a secret backend (`AWS` / `Bitwarden`, falling back to raw id).
pub fn backend_label(backend: &str) -> &str {
    match backend {
        "aws" => "AWS",
        "bw" => "Bitwarden",
        other => other,
    }
}

/// `personal (Bitwarden) · read` for a `secret:` key; `None` for any other entry.
pub fn secret_ask_label(key: &str) -> Option<String> {
    let (backend, conn, dir) = parse_ask_key(key)?;
    Some(format!("{conn} ({}) · {dir}", backend_label(backend)))
}

/// Human-readable one-line summary of always-ask entries (`lib/always-ask.ts#alwaysAskSummary`):
/// folds `secret:` entries per connection in canonical direction order and spells out `mcp:<server>`.
pub fn always_ask_summary(entries: &[String]) -> String {
    let mut dirs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut items: Vec<String> = Vec::new();
    for e in entries {
        if let Some((backend, conn, dir)) = parse_ask_key(e) {
            let label = format!("{conn} ({})", backend_label(backend));
            if !dirs.contains_key(&label) {
                items.push(label.clone());
            }
            dirs.entry(label).or_default().push(dir.to_owned());
        } else if let Some(srv) = e.strip_prefix("mcp:") {
            items.push(format!("MCP server {srv}"));
        } else {
            items.push(e.clone());
        }
    }
    items
        .into_iter()
        .map(|item| {
            if let Some(mut d) = dirs.remove(&item) {
                d.sort_by_key(|dir| {
                    DIRECTION_ORDER
                        .iter()
                        .position(|x| x == dir)
                        .unwrap_or(usize::MAX)
                });
                format!("{item}: {}", d.join(", "))
            } else {
                item
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Apply an always-ask transition in the exact safe order of `lib/always-ask.ts#setAlwaysAskLevel`:
/// new entry goes in before any old entry comes out so a failed/denied removal never leaves a tool unmarked.
pub fn set_always_ask_level(
    s: &mut State,
    session: Option<String>,
    tool: String,
    to: AlwaysAskLevel,
) {
    let current = effective_always_ask(s, session.as_deref());
    let has_global = current
        .as_ref()
        .is_some_and(|st| st.global.iter().any(|x| x == &tool));
    let has_own = current
        .as_ref()
        .is_some_and(|st| st.session.iter().any(|x| x == &tool));

    // Build ordered list of `(scope_session: Option<String>, is_draft: bool, on: bool)` steps.
    let mut steps: Vec<(Option<String>, bool, bool)> = Vec::new();
    match to {
        AlwaysAskLevel::Always => {
            if !has_global {
                steps.push((None, false, true));
            }
        }
        AlwaysAskLevel::Session => {
            if let Some(ref sess) = session
                && !has_own
            {
                steps.push((Some(sess.clone()), sess.is_empty(), true));
            }
            if has_global {
                steps.push((None, false, false));
            }
        }
        AlwaysAskLevel::Off => {
            if has_global {
                steps.push((None, false, false));
            }
            if let Some(ref sess) = session
                && has_own
            {
                steps.push((Some(sess.clone()), sess.is_empty(), false));
            }
        }
    }

    if steps.is_empty() {
        return;
    }

    s.library.tools.always_ask_busy = true;
    run_always_ask_steps(s, session, tool, steps, 0);
}

fn run_always_ask_steps(
    s: &mut State,
    refresh_session: Option<String>,
    tool: String,
    steps: Vec<(Option<String>, bool, bool)>,
    idx: usize,
) {
    if idx >= steps.len() {
        s.library.tools.always_ask_busy = false;
        tools::refresh_always_ask(s, refresh_session);
        return;
    }

    let (scope_session, is_draft, on) = steps[idx].clone();
    if is_draft {
        if on {
            s.library.tools.draft_always_ask.insert(tool.clone());
        } else {
            s.library.tools.draft_always_ask.remove(&tool);
        }
        run_always_ask_steps(s, refresh_session, tool, steps, idx + 1);
        return;
    }

    let rpc_session = scope_session.filter(|id| !id.is_empty());
    let next_tool = tool.clone();
    let next_refresh = refresh_session.clone();
    s.rpc.call::<methods::SetAlwaysAsk>(
        (rpc_session, tool, on),
        move |s, res, _tx| match res {
            Ok(updated) => {
                s.library.tools.always_ask = Some(updated);
                run_always_ask_steps(s, next_refresh, next_tool, steps, idx + 1);
            }
            Err(err) => {
                s.library.tools.always_ask_busy = false;
                tools::set_notice(s, tools::NoticeTone::Error, err.message);
                tools::refresh_always_ask(s, next_refresh);
            }
        },
    );
}

/// Renders the `AlwaysAskSelect` control matching `AlwaysAskSelect.tsx`:
/// `SelectTrigger size="sm" className="w-auto min-w-36"` with muted `"Always ask"` prefix,
/// current level (`off` / `this chat` / `this chat (inherited)` / `always`), and portaled listbox.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    name: &str,
    session: Option<&str>,
    disabled: bool,
) -> El {
    if !method_supported(s, &["get_always_ask", "set_always_ask"]) {
        return el().size(0.0, 0.0);
    }

    let dark = cx.system_dark();
    let t = tok(cx);
    let state = effective_always_ask(s, session);
    let (level, inherited) = always_ask_of(state.as_ref(), name);
    let is_disabled =
        disabled || inherited || state.is_none() || s.library.tools.always_ask_busy;

    let current_value = if inherited {
        INHERITED
    } else {
        level.as_str()
    };
    let display_value = match current_value {
        "off" => "off",
        "session" => "this chat",
        INHERITED => "this chat (inherited)",
        "always" => "always",
        _ => "off",
    };

    let key = format!("tools/always-ask/{name}");
    let trigger_key = format!("{key}/trigger");
    let content_key = format!("{key}/content");
    let open = !is_disabled && s.ui.is_open(&key);

    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let hover_bg = if dark {
        t.input.alpha(0.5)
    } else {
        Color::TRANSPARENT
    };
    let ring_color = control_ring_color(t, dark, false);

    let mut trigger = row()
        .key(trigger_key.clone())
        .role("combobox")
        .label(format!("Always ask for {name}"))
        .has_popup(HasPopup::Listbox)
        .expanded(open)
        .controls(content_key.clone())
        .h(32.0) // size="sm" -> h-8
        .min_w(144.0) // min-w-36
        .w_fit()
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, t.input)
        .box_shadow(shadow_xs())
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, ring_color)
        .unselectable()
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(text("Always ask").font(text_sm(crate::theme::weight::NORMAL)).color(t.fg_tertiary))
                .child(text(display_value).font(text_sm(crate::theme::weight::NORMAL)).color(t.foreground)),
        )
        .child(icons::chevron_down(16.0, t.muted_foreground.alpha(0.5)));

    if is_disabled {
        return trigger.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }

    let toggle_key = key.clone();
    let key_open = key.clone();
    trigger = trigger
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(hover_bg)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(toggle_key.clone());
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if !s.ui.is_open(&key_open) && matches!(ev.key, Key::Down | Key::Up) {
                s.ui.open(key_open.clone());
                true
            } else {
                false
            }
        });

    if !open {
        return trigger;
    }

    let mut options: Vec<(&'static str, &'static str, bool)> = vec![("off", "off", false)];
    if session.is_some() {
        options.push(("session", "this chat", false));
    }
    if inherited {
        options.push((INHERITED, "this chat (inherited)", true));
    }
    options.push(("always", "always", false));

    let name_owned = name.to_owned();
    let session_owned = session.map(str::to_owned);
    let mut rows = Vec::with_capacity(options.len());
    for (idx, (val, lbl, opt_disabled)) in options.into_iter().enumerate() {
        let is_selected = current_value == val;
        let indicator = el()
            .pin(None, None, Some(8.0), None)
            .self_center()
            .size(14.0, 14.0)
            .center()
            .a11y_hidden();
        let indicator = if is_selected {
            indicator.child(icons::check(16.0, t.popover_foreground))
        } else {
            indicator
        };

        let mut item = row()
            .key(format!("{key}/opt/{idx}"))
            .role("option")
            .label(lbl)
            .focus_selected(is_selected)
            .checked(is_selected)
            .w_full()
            .items_center()
            .gap(8.0)
            .pl(8.0)
            .pr(32.0)
            .py(6.0)
            .radius(radius_sm(t))
            .no_focus_ring()
            .unselectable()
            .child(
                text(lbl)
                    .font(text_sm(crate::theme::weight::NORMAL))
                    .color(t.popover_foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(indicator);

        if opt_disabled {
            item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
        } else {
            let k = key.clone();
            let n = name_owned.clone();
            let sess = session_owned.clone();
            item = item
                .focusable(true)
                .focus_highlight(t.accent)
                .press_on_return()
                .cursor(Cursor::Default)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.ui.close(&k);
                    if let Some(target_level) = AlwaysAskLevel::from_str(val) {
                        set_always_ask_level(s, sess.clone(), n.clone(), target_level);
                    }
                });
        }
        rows.push(item);
    }

    let (win_w, win_h) = cx.window_size();
    let max_w = (win_w - 16.0).max(160.0);
    let max_h = (win_h - 32.0).max(120.0);
    let close_modal = key.clone();
    let close_esc = key.clone();

    let viewport = col()
        .key(format!("{key}/viewport"))
        .w_full()
        .padding(4.0)
        .children(rows);

    let scroll = col()
        .key(format!("{key}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(viewport);

    let surface = apply_shadow_md(
        col()
            .key(content_key)
            .role("listbox")
            .label(format!("Always ask for {name}"))
            .orientation(Orientation::Vertical)
            .focus_group()
            .focus_group_axis(FocusGroupAxis::Vertical)
            .focus_group_wrap(false)
            .no_focus_follows()
            .min_w(160.0)
            .max_w(max_w)
            .max_h(max_h)
            .min_h(0.0)
            .radius(radius_md(t))
            .fill(t.popover)
            .border(1.0, t.border)
            .no_focus_ring()
            .anchored_fit(trigger_key.clone(), Side::Bottom, Align::Start, 4.0)
            .anchored_margin(8.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER)
            .modal_tx(true, move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&close_modal);
            })
            .modal_wheel_outside(true)
            .on_escape(move |s: &mut State, _tx: &mut Tx| {
                s.ui.close(&close_esc);
            })
            .focus_return(trigger_key)
            .transition(popover_transition(Side::Bottom))
            .child(scroll),
    );

    trigger.portal(OVERLAY_POPOVERS, surface)
}
