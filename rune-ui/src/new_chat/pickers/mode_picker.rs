//! 3-way context mode picker (`Epochs | Fractal | Log`).
//!
//! Direct port of `crates/desktop/ui/src/components/chat/ModePicker.tsx`.

use rune::{Color, Cursor, Cx, El, Orientation, TextStyle, Tx, el, row, text};

use crate::app::State;
use crate::new_chat::pickers::defaults::{
    MEMORY_MODES, NativeOnlyAction, memory_mode_label, memory_mode_summary, session_caps,
};
use crate::theme;
use crate::wire::types::MemoryMode;

/// Visual presentation for [`mode_picker_view`]: `'flat'` (underlined text tabs, default)
/// or `'segmented'` (bordered 3-way toggle group).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModePickerVariant {
    #[default]
    Flat,
    Segmented,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModePickerSize {
    #[default]
    Sm,
    Default,
    Lg,
}

/// Per-mode disabled reasons (matches `disabledModes?: Partial<Record<MemoryMode, boolean | string>>`).
#[derive(Clone, Debug, Default)]
pub struct DisabledModes {
    pub epochs: Option<String>,
    pub endless: Option<String>,
    pub log: Option<String>,
}

impl DisabledModes {
    pub fn reason_for(&self, mode: MemoryMode) -> Option<&str> {
        match mode {
            MemoryMode::Epochs => self.epochs.as_deref(),
            MemoryMode::Endless => self.endless.as_deref(),
            MemoryMode::Log => self.log.as_deref(),
        }
    }
}

fn default_tooltip_for(mode: MemoryMode) -> String {
    let summary = memory_mode_summary(mode).trim_end_matches('.');
    let mut chars = summary.chars();
    let lower = match chars.next() {
        Some(first) => format!("{}{}", first.to_lowercase(), chars.as_str()),
        None => String::new(),
    };
    format!("{}: {lower}", memory_mode_label(mode))
}

fn mode_slug(mode: MemoryMode) -> &'static str {
    match mode {
        MemoryMode::Epochs => "epochs",
        MemoryMode::Endless => "endless",
        MemoryMode::Log => "log",
    }
}

/// Cross-lane entry point placed by `crate::new_chat` inside the new-chat options row.
///
/// Mirrors `<ModePicker>` inside `CreateOptions` (`NewChatPane.tsx` lines 1413–1428).
/// Returns an empty zero-size element when hidden by external harness caps or missing
/// `endlessRequirements` capability.
pub fn mode_picker(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    if !caps.can(NativeOnlyAction::SessionMemory) || !s.pickers.capabilities.endless_supported {
        return el().hidden(true);
    }

    let priv_on = s.pickers.effective_private();
    let effective_mode = s.pickers.effective_mode();
    let log_supported = s.pickers.capabilities.log_supported;
    let disabled_modes = DisabledModes {
        epochs: None,
        endless: None,
        log: if priv_on {
            Some("Private sessions cannot use Log mode".to_string())
        } else if !log_supported {
            Some("This engine does not support Log mode".to_string())
        } else {
            None
        },
    };

    mode_picker_view(
        cx,
        "new-chat/mode-picker",
        effective_mode,
        s.pickers.opening,
        &disabled_modes,
        "Context mode",
        ModePickerVariant::Flat,
        ModePickerSize::Sm,
        |s: &mut State, mode: MemoryMode, _tx: &mut Tx| {
            s.pickers.set_memory(mode);
        },
    )
}

/// Full configurable `ModePicker` supporting both `Flat` and `Segmented` variants.
#[allow(clippy::too_many_arguments)]
pub fn mode_picker_view(
    cx: &mut Cx<State>,
    key_prefix: &'static str,
    value: MemoryMode,
    disabled: bool,
    disabled_modes: &DisabledModes,
    aria_label: &'static str,
    variant: ModePickerVariant,
    size: ModePickerSize,
    on_change: fn(&mut State, MemoryMode, &mut Tx),
) -> El {
    let t = theme::tok(cx);

    match variant {
        ModePickerVariant::Flat => {
            // `inline-flex w-fit items-center gap-3.5 px-1`
            let mut group = row()
                .key(key_prefix)
                .role("radiogroup")
                .label(aria_label)
                .orientation(Orientation::Horizontal)
                .focus_group()
                .w_fit()
                .items_center()
                .gap(14.0)
                .px(4.0);

            for mode in MEMORY_MODES {
                let block = disabled_modes.reason_for(mode);
                let item_disabled = disabled || block.is_some();
                let active = value == mode;
                let tip = match block {
                    Some(msg) if !msg.is_empty() => msg.to_string(),
                    _ => default_tooltip_for(mode),
                };

                // `cursor-pointer border-b-[1.5px] border-transparent bg-transparent py-1
                //  text-[13px] leading-none font-medium text-fg-tertiary hover:text-fg-secondary
                //  focus-visible:rounded-xs focus-visible:ring-2 focus-visible:ring-ring/50
                //  disabled:opacity-45 data-[state=on]:border-foreground data-[state=on]:text-foreground`
                let fg = if active { t.foreground } else { t.fg_tertiary };
                let hover_fg = if active { t.foreground } else { t.fg_secondary };
                let underline_color = if active {
                    t.foreground
                } else {
                    Color::TRANSPARENT
                };

                let mut item = el()
                    .key(format!("{key_prefix}/{}", mode_slug(mode)))
                    .role("radio")
                    .label(memory_mode_label(mode))
                    .checked(active)
                    .help(tip)
                    .py(4.0)
                    .radius(2.0)
                    .fill(Color::TRANSPARENT)
                    .border_sides([0.0, 0.0, 1.5, 0.0], underline_color)
                    .hover_group()
                    .focusable(!item_disabled)
                    .focus_ring(2.0, 1.0, t.ring.alpha(0.5))
                    .press_on_return()
                    .child(
                        text(memory_mode_label(mode))
                            .font(TextStyle::new(13.0, 500.0).lh(13.0))
                            .color(fg)
                            .group_color(hover_fg),
                    );

                if item_disabled {
                    item = item.disabled(true).dim(0.45);
                } else {
                    item = item
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            on_change(s, mode, tx);
                        });
                }

                group = group.child(item);
            }
            group
        }
        ModePickerVariant::Segmented => {
            let r_md = (t.radius - 2.0).max(4.0);
            let (h, min_w) = match size {
                ModePickerSize::Sm => (32.0, 32.0),
                ModePickerSize::Default => (36.0, 36.0),
                ModePickerSize::Lg => (40.0, 40.0),
            };
            let mut group = row()
                .key(key_prefix)
                .role("radiogroup")
                .label(aria_label)
                .orientation(Orientation::Horizontal)
                .focus_group()
                .w_fit()
                .items_center()
                .radius(r_md);

            for (idx, mode) in MEMORY_MODES.iter().copied().enumerate() {
                let block = disabled_modes.reason_for(mode);
                let item_disabled = disabled || block.is_some();
                let active = value == mode;
                let tip = match block {
                    Some(msg) if !msg.is_empty() => msg.to_string(),
                    _ => default_tooltip_for(mode),
                };
                let is_first = idx == 0;
                let is_last = idx + 1 == MEMORY_MODES.len();
                let corners = match (is_first, is_last) {
                    (true, true) => [r_md; 4],
                    (true, false) => [r_md, 0.0, 0.0, r_md],
                    (false, true) => [0.0, r_md, r_md, 0.0],
                    (false, false) => [0.0; 4],
                };
                let border_widths = if is_first {
                    [1.0, 1.0, 1.0, 1.0]
                } else {
                    [1.0, 1.0, 1.0, 0.0]
                };

                let bg = if active {
                    t.accent
                } else {
                    Color::TRANSPARENT
                };
                let fg = if active {
                    t.accent_foreground
                } else {
                    t.foreground
                };

                let mut item = row()
                    .key(format!("{key_prefix}/{}", mode_slug(mode)))
                    .role("radio")
                    .label(memory_mode_label(mode))
                    .checked(active)
                    .help(tip)
                    .h(h)
                    .min_w(min_w)
                    .px(12.0)
                    .center()
                    .corners(corners)
                    .fill(bg)
                    .border_sides(border_widths, t.input)
                    .focusable(!item_disabled)
                    .focus_ring(3.0, 0.0, t.ring.alpha(0.5))
                    .press_on_return()
                    .child(
                        text(memory_mode_label(mode))
                            .font(TextStyle::new(14.0, 500.0).lh(20.0))
                            .color(fg),
                    );

                if item_disabled {
                    item = item.disabled(true).dim(0.5);
                } else {
                    item = item
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.accent)
                        .press_fill(t.bg_layer_3)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            on_change(s, mode, tx);
                        });
                }

                group = group.child(item);
            }
            group
        }
    }
}
