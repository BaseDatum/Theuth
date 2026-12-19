//! Shadcn `Command` (cmdk) primitive ported from `crates/desktop/ui/src/components/ui/command.tsx`
//! for `ModelMenu`, `ModelPicker`, `ModelCombobox`, and `AttachPicker`.
//!
//! # Public API
//!
//! - `pub fn command_score(candidate: &str, query: &str) -> f32`
//! - `pub struct CommandProps` (builder with `.item_values`, `.disable_pointer_selection`,
//!   `.on_select`, `.on_key_preview`)
//! - `pub struct CommandInputProps` (builder with `.placeholder`, `.disabled`, `.autofocus`,
//!   `.a11y_label`, `.leading`, `.trailing`, `.height`)
//! - `pub struct CommandListProps` (builder with `.max_height`, `.grow`, `.busy`)
//! - `pub struct CommandGroupProps` (builder with `.heading`, `.dimmed`)
//! - `pub struct CommandItemProps` (builder with `.disabled`, `.disable_pointer_selection`,
//!   `.default_selected`, `.height`)
//! - `pub struct CommandDialogProps` (builder with `.title`, `.description`, `.show_close_button`,
//!   `.max_width`, `.trigger_key`, `.on_close`)
//! - `pub fn command(cx: &Cx<State>, key: impl Into<String>, props: CommandProps, children: Vec<El>) -> El`
//! - `pub fn command_input(cx: &Cx<State>, cmd_key: &str, edit: &TextEdit, props: CommandInputProps, on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static) -> El`
//! - `pub fn command_list(cmd_key: &str, props: CommandListProps, children: Vec<El>) -> El`
//! - `pub fn command_empty(cx: &Cx<State>, message: impl Into<String>) -> El`
//! - `pub fn command_group(cx: &Cx<State>, props: CommandGroupProps, children: Vec<El>) -> El`
//! - `pub fn command_item(s: &State, cx: &Cx<State>, cmd_key: &str, value: impl Into<String>, content: El, props: CommandItemProps, on_select: impl Fn(&mut State, &mut Tx) + 'static) -> El`
//! - `pub fn command_separator(cx: &Cx<State>) -> El`
//! - `pub fn command_shortcut(cx: &Cx<State>, keys: impl Into<String>) -> El`
//! - `pub fn command_dialog(cx: &Cx<State>, key: impl Into<String>, open: bool, command_el: El, props: CommandDialogProps) -> El`

use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text,
    text_input,
};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::dialog::{DialogProps, dialog_with};
use crate::ui::{radius_md, radius_sm, text_sm, text_xs, text_xs_medium};

/// Simple cmdk-style scorer returning `0.0..=1.0` (`0.0` hides the item).
///
/// Matches empty query (`1.0`), exact prefix (`0.95`), substring (`0.8`), or ordered character
/// subsequence (`0.3..=0.7`), case-insensitively.
pub fn command_score(candidate: &str, query: &str) -> f32 {
    let q = query.trim();
    if q.is_empty() {
        return 1.0;
    }
    let cand_lower = candidate.to_lowercase();
    let q_lower = q.to_lowercase();

    if cand_lower == q_lower {
        return 1.0;
    }
    if cand_lower.starts_with(&q_lower) {
        return 0.95;
    }
    if let Some(pos) = cand_lower.find(&q_lower) {
        let ratio = (q_lower.len() as f32 / cand_lower.len().max(1) as f32).clamp(0.0, 1.0);
        let early = if pos == 0 { 0.1 } else { 0.0 };
        return (0.7 + 0.2 * ratio + early).min(0.94);
    }

    // Subsequence match
    let mut chars = q_lower.chars().peekable();
    let mut matched = 0usize;
    for ch in cand_lower.chars() {
        if chars.peek() == Some(&ch) {
            chars.next();
            matched += 1;
        }
    }
    if chars.peek().is_none() {
        let ratio = (matched as f32 / cand_lower.len().max(1) as f32).clamp(0.0, 1.0);
        0.3 + 0.35 * ratio
    } else {
        0.0
    }
}

/// Configuration for [`command`].
#[derive(Default)]
pub struct CommandProps {
    /// Ordered list of currently visible, enabled item values so `Up`/`Down`/`Home`/`End` and
    /// `Enter` in the search input navigate and activate items (mirroring cmdk's active value).
    pub item_values: Vec<String>,
    /// Disables hover-to-highlight (`AttachPicker` mobile flag).
    pub disable_pointer_selection: bool,
    /// Invoked on unmodified `Enter` with the currently highlighted item value.
    pub on_select: Option<Rc<dyn Fn(&mut State, &str, &mut Tx)>>,
    /// Optional key-preview hook run before built-in Up/Down/Home/End/Enter handling (e.g.
    /// `Alt+Enter` to toggle favorite or `Backspace` on empty query to pop provider view).
    pub on_key_preview: Option<Rc<dyn Fn(&mut State, &KeyEvent, &mut Tx) -> bool>>,
}

impl CommandProps {
    pub fn item_values(mut self, values: Vec<String>) -> Self {
        self.item_values = values;
        self
    }

    pub fn disable_pointer_selection(mut self, disable: bool) -> Self {
        self.disable_pointer_selection = disable;
        self
    }

    pub fn on_select(mut self, f: impl Fn(&mut State, &str, &mut Tx) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    pub fn on_key_preview(
        mut self,
        f: impl Fn(&mut State, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_key_preview = Some(Rc::new(f));
        self
    }
}

/// Configuration for [`command_input`].
pub struct CommandInputProps {
    pub placeholder: String,
    pub disabled: bool,
    pub autofocus: bool,
    pub a11y_label: Option<String>,
    /// Replaces the default leading `Search` icon (e.g. a Back button in `ModelPicker`).
    pub leading: Option<El>,
    /// Optional trailing control inside the input row.
    pub trailing: Option<El>,
    /// Wrapper row height (`36.0` = `h-9` by default; `48.0` = `h-12` in `CommandDialog`).
    pub height: f32,
}

impl Default for CommandInputProps {
    fn default() -> Self {
        Self {
            placeholder: String::new(),
            disabled: false,
            autofocus: true,
            a11y_label: None,
            leading: None,
            trailing: None,
            height: 36.0, // h-9
        }
    }
}

impl CommandInputProps {
    pub fn placeholder(mut self, ph: impl Into<String>) -> Self {
        self.placeholder = ph.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn autofocus(mut self, autofocus: bool) -> Self {
        self.autofocus = autofocus;
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn leading(mut self, el: El) -> Self {
        self.leading = Some(el);
        self
    }

    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }

    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
}

/// Configuration for [`command_list`].
pub struct CommandListProps {
    /// Maximum list height (`Some(300.0)` by default, matching `max-h-[300px]`; `ModelPicker` uses
    /// `Some(384.0)` = `max-h-96`; `AttachPicker` uses `None` + `.grow(true)`).
    pub max_height: Option<f32>,
    /// When `true`, grows to fill available height (`min-h-0 flex-1`).
    pub grow: bool,
    /// Mirrors `aria-busy` while remote search results are loading.
    pub busy: bool,
}

impl Default for CommandListProps {
    fn default() -> Self {
        Self {
            max_height: Some(300.0),
            grow: false,
            busy: false,
        }
    }
}

impl CommandListProps {
    pub fn max_height(mut self, h: Option<f32>) -> Self {
        self.max_height = h;
        self
    }

    pub fn grow(mut self, grow: bool) -> Self {
        self.grow = grow;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }
}

/// Configuration for [`command_group`].
#[derive(Clone, Debug, Default)]
pub struct CommandGroupProps {
    pub heading: Option<String>,
    /// Dims the group to `0.5` opacity while refreshed results are pending (matching `AttachPicker`).
    pub dimmed: bool,
}

impl CommandGroupProps {
    pub fn heading(mut self, heading: impl Into<String>) -> Self {
        self.heading = Some(heading.into());
        self
    }

    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }
}

/// Configuration for [`command_item`].
#[derive(Clone, Debug, Default)]
pub struct CommandItemProps {
    pub disabled: bool,
    pub disable_pointer_selection: bool,
    /// Highlights this item if `s.ui.highlighted(cmd_key)` is not yet set (first item fallback).
    pub default_selected: bool,
    /// Optional vertical padding override (`6.0` = `py-1.5` by default; `12.0` = `py-3` in `CommandDialog`).
    pub py: Option<f32>,
}

impl CommandItemProps {
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn disable_pointer_selection(mut self, disable: bool) -> Self {
        self.disable_pointer_selection = disable;
        self
    }

    pub fn default_selected(mut self, selected: bool) -> Self {
        self.default_selected = selected;
        self
    }

    pub fn py(mut self, py: f32) -> Self {
        self.py = Some(py);
        self
    }
}

/// Configuration for [`command_dialog`].
pub struct CommandDialogProps {
    pub title: String,
    pub description: String,
    pub show_close_button: bool,
    pub max_width: f32,
    pub trigger_key: Option<String>,
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for CommandDialogProps {
    fn default() -> Self {
        Self {
            title: "Command Palette".to_owned(),
            description: "Search for a command to run...".to_owned(),
            show_close_button: true,
            max_width: 512.0,
            trigger_key: None,
            on_close: None,
        }
    }
}

impl CommandDialogProps {
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    pub fn show_close_button(mut self, show: bool) -> Self {
        self.show_close_button = show;
        self
    }

    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = w;
        self
    }

    pub fn trigger_key(mut self, key: impl Into<String>) -> Self {
        self.trigger_key = Some(key.into());
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Renders the root shadcn `Command` container (`flex h-full w-full flex-col overflow-hidden
/// rounded-md bg-popover text-popover-foreground`).
///
/// Intercepts `Up`/`Down`/`Home`/`End` and `Enter` via `.on_key_preview(..)` even while the inner
/// `CommandInput` text field holds focus, keeping `s.ui.highlighted(key)` in sync (mirroring
/// `useCommandState(s => s.value)` in `ModelPicker.tsx`).
pub fn command(
    cx: &Cx<State>,
    key: impl Into<String>,
    props: CommandProps,
    children: Vec<El>,
) -> El {
    let t = tok(cx);
    let key = key.into();
    let r = radius_md(t);

    let cmd_key = key.clone();
    let values = Rc::new(props.item_values);
    let on_select = props.on_select;
    let on_key_preview = props.on_key_preview;

    col()
        .key(key)
        .w_full()
        .min_h(0.0)
        .radius(r)
        .clip_rounded(r)
        .fill(t.popover)
        .on_key_preview(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if let Some(ref custom) = on_key_preview
                && custom(s, ev, tx)
            {
                return true;
            }
            if values.is_empty() {
                return false;
            }
            let cur_idx = s
                .ui
                .highlighted(&cmd_key)
                .and_then(|cur| values.iter().position(|v| v == cur))
                .unwrap_or(0);

            match ev.key {
                Key::Down if !ev.mods.cmd && !ev.mods.alt => {
                    let next = (cur_idx + 1) % values.len();
                    let val = &values[next];
                    s.ui.set_highlighted(cmd_key.clone(), val.clone());
                    s.ui.set_highlighted_index(cmd_key.clone(), next);
                    tx.scroll_into_view(format!("{cmd_key}/item/{val}"));
                    true
                }
                Key::Up if !ev.mods.cmd && !ev.mods.alt => {
                    let next = if cur_idx == 0 {
                        values.len() - 1
                    } else {
                        cur_idx - 1
                    };
                    let val = &values[next];
                    s.ui.set_highlighted(cmd_key.clone(), val.clone());
                    s.ui.set_highlighted_index(cmd_key.clone(), next);
                    tx.scroll_into_view(format!("{cmd_key}/item/{val}"));
                    true
                }
                Key::Home if !ev.mods.cmd && !ev.mods.shift && !ev.mods.alt => {
                    let val = &values[0];
                    s.ui.set_highlighted(cmd_key.clone(), val.clone());
                    s.ui.set_highlighted_index(cmd_key.clone(), 0);
                    tx.scroll_into_view(format!("{cmd_key}/item/{val}"));
                    true
                }
                Key::End if !ev.mods.cmd && !ev.mods.shift && !ev.mods.alt => {
                    let last = values.len() - 1;
                    let val = &values[last];
                    s.ui.set_highlighted(cmd_key.clone(), val.clone());
                    s.ui.set_highlighted_index(cmd_key.clone(), last);
                    tx.scroll_into_view(format!("{cmd_key}/item/{val}"));
                    true
                }
                Key::Enter if !ev.mods.cmd && !ev.mods.alt && !ev.mods.shift && !ev.mods.ctrl => {
                    if let Some(ref pick) = on_select {
                        let active_val: String = {
                            let cur = s.ui.highlighted(&cmd_key);
                            cur.and_then(|c| values.iter().find(|v| v.as_str() == c))
                                .unwrap_or(&values[0])
                                .clone()
                        };
                        pick(s, active_val.as_str(), tx);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            }
        })
        .children(children)
}

/// Renders `CommandInput` (`flex h-9 items-center gap-2 border-b px-3` + leading search icon +
/// borderless single-line `text_input`).
pub fn command_input(
    cx: &Cx<State>,
    cmd_key: &str,
    edit: &TextEdit,
    props: CommandInputProps,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    let t = tok(cx);
    let leading = props
        .leading
        .unwrap_or_else(|| icons::search(16.0, t.popover_foreground.alpha(0.5)));

    let mut field = text_input(edit, text_sm())
        .key(format!("{cmd_key}/input"))
        .single_line()
        .align_y(Align::Center)
        .grow(1.0)
        .min_w(0.0)
        .shrink()
        .h(props.height)
        .color(t.popover_foreground)
        .caret(t.popover_foreground, t.primary.alpha(0.25))
        .no_focus_ring()
        .on_edit(on_edit);

    if !props.placeholder.is_empty() {
        field = field.placeholder(props.placeholder, t.muted_foreground);
    }
    if let Some(lbl) = props.a11y_label {
        field = field.label(lbl);
    }
    if props.autofocus && !props.disabled {
        field = field.autofocus();
    }
    if props.disabled {
        field = field.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }

    let mut wrapper = row()
        .key(format!("{cmd_key}/input-wrapper"))
        .w_full()
        .h(props.height)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(leading)
        .child(field);

    if let Some(trailing) = props.trailing {
        wrapper = wrapper.child(trailing);
    }

    wrapper
}

/// Renders `CommandList` (`max-h-[300px] overflow-x-hidden overflow-y-auto`, `role="listbox"`).
pub fn command_list(cmd_key: &str, props: CommandListProps, children: Vec<El>) -> El {
    let mut list = col()
        .key(format!("{cmd_key}/list"))
        .role("listbox")
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .children(children);

    if props.grow {
        list = list.grow(1.0);
    }
    if let Some(mh) = props.max_height {
        list = list.max_h(mh);
    }
    if props.busy {
        list = list.busy(true);
    }

    list
}

/// Renders `CommandEmpty` (`py-6 text-center text-sm`).
pub fn command_empty(cx: &Cx<State>, message: impl Into<String>) -> El {
    let t = tok(cx);
    col()
        .w_full()
        .py(24.0)
        .items_center()
        .child(text(message.into()).font(text_sm()).color(t.muted_foreground))
}

/// Renders `CommandGroup` (`overflow-hidden p-1 text-foreground` + optional `text-xs font-medium
/// text-muted-foreground` heading).
pub fn command_group(cx: &Cx<State>, props: CommandGroupProps, children: Vec<El>) -> El {
    let t = tok(cx);
    let mut group = col().role("group").w_full().padding(4.0);
    if let Some(heading) = props.heading {
        group = group.child(
            row().w_full().px(8.0).py(6.0).child(
                text(heading)
                    .font(text_xs_medium())
                    .color(t.muted_foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        );
    }
    group = group.children(children);
    if props.dimmed {
        group = group.dim(0.5);
    }
    group
}

/// Renders `CommandItem` (`relative flex cursor-default items-center gap-2 rounded-sm px-2 py-1.5
/// text-sm outline-hidden select-none data-[selected=true]:bg-accent
/// data-[selected=true]:text-accent-foreground`).
pub fn command_item(
    s: &State,
    cx: &Cx<State>,
    cmd_key: &str,
    value: impl Into<String>,
    content: El,
    props: CommandItemProps,
    on_select: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let value = value.into();
    let highlighted = match s.ui.highlighted(cmd_key) {
        Some(cur) => cur == value,
        None => props.default_selected,
    };

    let mut item = row()
        .key(format!("{cmd_key}/item/{value}"))
        .role("option")
        .checked(highlighted)
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(props.py.unwrap_or(6.0))
        .radius(radius_sm(t))
        .fill(if highlighted {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .no_focus_ring()
        .unselectable()
        .child(content);

    if props.disabled {
        item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
    } else {
        let ck_press = cmd_key.to_owned();
        let val_press = value.clone();
        item = item
            .cursor(Cursor::Default)
            .preserve_focus_on_press(true)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_highlighted(ck_press.clone(), val_press.clone());
                on_select(s, tx);
            });
        if !props.disable_pointer_selection {
            let ck_hover = cmd_key.to_owned();
            let val_hover = value;
            item = item.on_hover(move |s: &mut State| {
                if s.ui.highlighted(&ck_hover) != Some(val_hover.as_str()) {
                    s.ui.set_highlighted(ck_hover.clone(), val_hover.clone());
                }
            });
        } else {
            item = item.hover_fill(t.accent);
        }
    }

    item
}

/// Renders `CommandSeparator` (`-mx-1 h-px bg-border`).
pub fn command_separator(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().w_full().my(4.0).h(1.0).fill(t.border).a11y_hidden()
}

/// Renders `CommandShortcut` (`ml-auto text-xs tracking-widest text-muted-foreground`).
pub fn command_shortcut(cx: &Cx<State>, keys: impl Into<String>) -> El {
    let t = tok(cx);
    text(keys.into())
        .font(text_xs().tracking(1.2))
        .color(t.muted_foreground)
        .ml(8.0)
        .a11y_hidden()
}

/// Renders `CommandDialog` (a zero-padded modal `Dialog` hosting a `Command` palette).
pub fn command_dialog(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    command_el: El,
    props: CommandDialogProps,
) -> El {
    let mut dprops = DialogProps::default()
        .max_width(props.max_width)
        .padding(0.0)
        .gap(0.0)
        .show_close_button(props.show_close_button)
        .a11y_label(props.title);
    if let Some(tk) = props.trigger_key {
        dprops = dprops.trigger_key(tk);
    }
    if let Some(cb) = props.on_close {
        dprops.on_close = Some(cb);
    }
    dialog_with(cx, key, open, command_el, dprops)
}
