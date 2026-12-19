//! Project icon & mineral colour palette system and pickers.
//!
//! Direct port of `crates/desktop/ui/src/lib/project-style.ts` and
//! `crates/desktop/ui/src/components/sidebar/ProjectStyle.tsx`.

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{self, Tok};
use crate::ui::{self, ButtonSize, ButtonVariant};

/// Allow-listed Lucide icon names stored by the server (`crates/agent/src/project.rs` `ICONS`).
pub const PROJECT_ICON_NAMES: [&str; 24] = [
    "Folder",
    "Briefcase",
    "Code",
    "Terminal",
    "Bug",
    "Database",
    "Server",
    "Cloud",
    "Globe",
    "Book",
    "FileText",
    "MessageSquare",
    "Mic",
    "Music",
    "Camera",
    "Heart",
    "Star",
    "Flag",
    "Zap",
    "Rocket",
    "Wrench",
    "FlaskConical",
    "Shield",
    "House",
];

/// Ordered mineral palette keys (`PROJECT_COLOR_KEYS` in `lib/project-style.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectColorKey {
    Ochre,
    Carnelian,
    Malachite,
    Faience,
    Lapis,
    Nile,
    Umber,
    Slate,
    Sand,
    Plum,
}

pub const PROJECT_COLOR_KEYS: [ProjectColorKey; 10] = [
    ProjectColorKey::Ochre,
    ProjectColorKey::Carnelian,
    ProjectColorKey::Malachite,
    ProjectColorKey::Faience,
    ProjectColorKey::Lapis,
    ProjectColorKey::Nile,
    ProjectColorKey::Umber,
    ProjectColorKey::Slate,
    ProjectColorKey::Sand,
    ProjectColorKey::Plum,
];

impl ProjectColorKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ochre => "ochre",
            Self::Carnelian => "carnelian",
            Self::Malachite => "malachite",
            Self::Faience => "faience",
            Self::Lapis => "lapis",
            Self::Nile => "nile",
            Self::Umber => "umber",
            Self::Slate => "slate",
            Self::Sand => "sand",
            Self::Plum => "plum",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ochre => "Ochre",
            Self::Carnelian => "Carnelian",
            Self::Malachite => "Malachite",
            Self::Faience => "Faience",
            Self::Lapis => "Lapis",
            Self::Nile => "Nile",
            Self::Umber => "Umber",
            Self::Slate => "Slate",
            Self::Sand => "Sand",
            Self::Plum => "Plum",
        }
    }

    pub fn token_color(self, t: &Tok) -> Color {
        match self {
            Self::Ochre => t.project_ochre,
            Self::Carnelian => t.project_carnelian,
            Self::Malachite => t.project_malachite,
            Self::Faience => t.project_faience,
            Self::Lapis => t.project_lapis,
            Self::Nile => t.project_nile,
            Self::Umber => t.project_umber,
            Self::Slate => t.project_slate,
            Self::Sand => t.project_sand,
            Self::Plum => t.project_plum,
        }
    }
}

/// Resolve a mineral or legacy colour key to its canonical [`ProjectColorKey`] (`resolveColorKey`).
pub fn resolve_color_key(key: Option<&str>) -> Option<ProjectColorKey> {
    let raw = key?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    let mapped = match raw.as_str() {
        "red" => "carnelian",
        "orange" => "ochre",
        "amber" => "sand",
        "green" => "malachite",
        "teal" => "faience",
        "blue" => "lapis",
        "indigo" => "slate",
        "violet" | "pink" => "plum",
        "gray" => "umber",
        other => other,
    };
    match mapped {
        "ochre" => Some(ProjectColorKey::Ochre),
        "carnelian" => Some(ProjectColorKey::Carnelian),
        "malachite" => Some(ProjectColorKey::Malachite),
        "faience" => Some(ProjectColorKey::Faience),
        "lapis" => Some(ProjectColorKey::Lapis),
        "nile" => Some(ProjectColorKey::Nile),
        "umber" => Some(ProjectColorKey::Umber),
        "slate" => Some(ProjectColorKey::Slate),
        "sand" => Some(ProjectColorKey::Sand),
        "plum" => Some(ProjectColorKey::Plum),
        _ => None,
    }
}

/// Theme-following project icon colour; unknown or unset falls back to `t.fg_tertiary` (`colorFor`).
pub fn color_for(key: Option<&str>, t: &Tok) -> Color {
    resolve_color_key(key)
        .map(|k| k.token_color(t))
        .unwrap_or(t.fg_tertiary)
}

/// Theme-following swatch fill colour (`bgColorFor`).
pub fn bg_color_for(key: Option<&str>, t: &Tok) -> Option<Color> {
    resolve_color_key(key).map(|k| k.token_color(t))
}

/// Render the allow-listed project icon by name (`iconFor`), defaulting to `Folder`.
pub fn render_project_glyph(name: Option<&str>, size: f32, color: Color) -> El {
    match name.unwrap_or("Folder") {
        "Briefcase" => icons::briefcase(size, color),
        "Code" => icons::code(size, color),
        "Terminal" => icons::terminal(size, color),
        "Bug" => icons::bug(size, color),
        "Database" => icons::database(size, color),
        "Server" => icons::server(size, color),
        "Cloud" => icons::cloud(size, color),
        "Globe" => icons::globe(size, color),
        "Book" => icons::book(size, color),
        "FileText" => icons::file_text(size, color),
        "MessageSquare" => icons::message_square(size, color),
        "Mic" => icons::mic(size, color),
        "Music" => icons::music(size, color),
        "Camera" => icons::camera(size, color),
        "Heart" => icons::heart(size, color),
        "Star" => icons::star(size, color),
        "Flag" => icons::flag(size, color),
        "Zap" => icons::zap(size, color),
        "Rocket" => icons::rocket(size, color),
        "Wrench" => icons::wrench(size, color),
        "FlaskConical" => icons::flask_conical(size, color),
        "Shield" => icons::shield(size, color),
        "House" => icons::house(size, color),
        _ => icons::folder(size, color),
    }
}

/// A project's glyph in its colour; neutral `Folder` in `t.fg_tertiary` while unstyled (`ProjectIcon`).
pub fn project_icon(s: &State, cx: &mut Cx<State>, project: Option<&str>, size: f32) -> El {
    let t = theme::tok(cx);
    let style = project.and_then(|p| s.pickers.project_styles.get(p));
    let icon_name = style.and_then(|st| st.icon.as_deref());
    let color = color_for(style.and_then(|st| st.color.as_deref()), t);
    render_project_glyph(icon_name, size, color)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectIconPickerSize {
    Lg,
    Md,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectColorPickerSize {
    Lg,
    Md,
    Sm,
}

/// Allow-listed Lucide icon picker grid (`ProjectIconPicker` in `ProjectStyle.tsx`).
///
/// `Md` (used in `NewProjectDialog`): 8 columns (`sm:grid-cols-8`), gap 4px, 32×32 buttons, 16px icons.
/// `Lg` (used in `ProjectStyleDialog`): 6 columns (`grid-cols-6`), gap 2px, 44×44 buttons, 20px icons.
pub fn project_icon_picker(
    cx: &mut Cx<State>,
    key_prefix: &'static str,
    value: Option<&str>,
    color: Option<&str>,
    size: ProjectIconPickerSize,
    disabled: bool,
    on_change: fn(&mut State, Option<String>, &mut Tx),
) -> El {
    let t = theme::tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);
    let icon_color = color_for(color, t);
    let (cols, gap, btn_size, icon_size) = match size {
        ProjectIconPickerSize::Lg => (6usize, 2.0, 44.0, 20.0),
        ProjectIconPickerSize::Md => (8usize, 4.0, 32.0, 16.0),
    };

    let mut grid = el()
        .key(key_prefix)
        .role("radiogroup")
        .label("Icon")
        .focus_group()
        .equal_columns(cols)
        .gap(gap)
        .w_fit();

    for name in PROJECT_ICON_NAMES {
        let selected = value == Some(name);
        let bg = if selected {
            t.accent
        } else {
            Color::TRANSPARENT
        };
        let border_col = if selected {
            t.ring
        } else {
            Color::TRANSPARENT
        };

        let mut btn = el()
            .key(format!("{key_prefix}/{name}"))
            .role("radio")
            .label(name)
            .checked(selected)
            .help(name)
            .size(btn_size, btn_size)
            .center()
            .radius(r_md)
            .fill(bg)
            .border(1.0, border_col)
            .focusable(!disabled)
            .focus_ring(2.0, 0.0, t.ring)
            .press_on_return()
            .child(render_project_glyph(Some(name), icon_size, icon_color));

        if disabled {
            btn = btn.disabled(true).dim(0.5);
        } else {
            btn = btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_change(s, Some(name.to_string()), tx);
                });
        }

        grid = grid.child(btn);
    }

    grid
}

/// Mineral palette colour swatch picker (`ProjectColorPicker` in `ProjectStyle.tsx`).
pub fn project_color_picker(
    cx: &mut Cx<State>,
    key_prefix: &'static str,
    value: Option<&str>,
    allow_none: bool,
    size: ProjectColorPickerSize,
    disabled: bool,
    on_change: fn(&mut State, Option<ProjectColorKey>, &mut Tx),
) -> El {
    let t = theme::tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);
    let selected_key = resolve_color_key(value);
    let (gap, btn_size, swatch_size, none_font_size) = match size {
        ProjectColorPickerSize::Lg => (2.0, 44.0, 20.0, 10.0),
        ProjectColorPickerSize::Md => (4.0, 32.0, 20.0, 10.0),
        ProjectColorPickerSize::Sm => (4.0, 24.0, 16.0, 9.0),
    };

    let mut group = row()
        .key(key_prefix)
        .role("radiogroup")
        .label("Colour")
        .focus_group()
        .flex_wrap()
        .gap(gap);

    if allow_none {
        let selected = selected_key.is_none();
        let mut swatch = el()
            .a11y_hidden()
            .size(swatch_size, swatch_size)
            .radius(swatch_size * 0.5)
            .center()
            .border(1.0, t.border)
            .child(
                text("×")
                    .font(TextStyle::new(none_font_size, 400.0).lh(none_font_size))
                    .color(t.fg_tertiary),
            );
        if selected {
            swatch = swatch.outline(2.0, 2.0, t.ring);
        }

        let mut btn = el()
            .key(format!("{key_prefix}/none"))
            .role("radio")
            .label("No colour")
            .checked(selected)
            .help("No colour")
            .size(btn_size, btn_size)
            .center()
            .radius(r_md)
            .fill(Color::TRANSPARENT)
            .focusable(!disabled)
            .focus_ring(2.0, 0.0, t.ring)
            .press_on_return()
            .child(swatch);

        if disabled {
            btn = btn.disabled(true).dim(0.5);
        } else {
            btn = btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_change(s, None, tx);
                });
        }
        group = group.child(btn);
    }

    for key in PROJECT_COLOR_KEYS {
        let selected = selected_key == Some(key);
        let mut swatch = el()
            .a11y_hidden()
            .size(swatch_size, swatch_size)
            .radius(swatch_size * 0.5)
            .fill(key.token_color(t));
        if selected {
            swatch = swatch.outline(2.0, 2.0, t.ring);
        }

        let mut btn = el()
            .key(format!("{key_prefix}/{}", key.as_str()))
            .role("radio")
            .label(key.label())
            .checked(selected)
            .help(key.label())
            .size(btn_size, btn_size)
            .center()
            .radius(r_md)
            .fill(Color::TRANSPARENT)
            .focusable(!disabled)
            .focus_ring(2.0, 0.0, t.ring)
            .press_on_return()
            .child(swatch);

        if disabled {
            btn = btn.disabled(true).dim(0.5);
        } else {
            btn = btn
                .cursor(Cursor::Pointer)
                .hover_fill(t.accent)
                .press_fill(t.bg_layer_3)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_change(s, Some(key), tx);
                });
        }

        group = group.child(btn);
    }

    group
}

/// Live preview chip for a project's chosen icon, colour and name (`ProjectChipPreview` in `ProjectStyle.tsx`).
///
/// Classes: `inline-flex max-w-full items-center gap-1.5 rounded-md border border-border-subtle
/// bg-layer-2 px-2.5 py-1 text-xs font-medium`.
pub fn project_chip_preview(
    cx: &mut Cx<State>,
    name: &str,
    icon: Option<&str>,
    color: Option<&str>,
    placeholder: &str,
) -> El {
    let t = theme::tok(cx);
    let r_md = (t.radius - 2.0).max(4.0);
    let trimmed = name.trim();
    let is_placeholder = trimmed.is_empty();
    let label = if is_placeholder { placeholder } else { trimmed };
    let text_color = if is_placeholder {
        t.fg_tertiary
    } else {
        t.foreground
    };

    row()
        .key("new-chat/project-chip-preview")
        .max_w_full()
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(4.0)
        .radius(r_md)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(render_project_glyph(icon, 14.0, color_for(color, t)))
        .child(
            text(label)
                .font(TextStyle::new(12.0, 500.0).lh(16.0))
                .color(text_color)
                .truncate()
                .shrink(),
        )
}

/// The project "Icon & colour…" edit dialog (`ProjectStyleDialog` in `ProjectStyle.tsx`).
///
/// Every tap applies optimistically on `s.pickers.project_styles` and calls `set_project_style`.
pub fn project_style_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let Some(project) = s.pickers.style_dialog_project.as_deref() else {
        return el().hidden(true);
    };
    let t = theme::tok(cx);
    let current = s.pickers.project_styles.get(project);
    let cur_icon = current.and_then(|st| st.icon.as_deref());
    let cur_color = current.and_then(|st| st.color.as_deref());
    let busy = s.pickers.style_dialog_busy;
    let has_current = current.is_some();

    let header = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(project_icon(s, cx, Some(project), 16.0))
        .child(
            text(project)
                .role("heading")
                .level(2)
                .font(TextStyle::new(14.0, 600.0).lh(20.0))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let icon_grid = project_icon_picker(
        cx,
        "project-style-dialog/icons",
        cur_icon,
        cur_color,
        ProjectIconPickerSize::Lg,
        busy,
        |s: &mut State, icon: Option<String>, _tx: &mut Tx| {
            let Some(proj) = s.pickers.style_dialog_project.clone() else {
                return;
            };
            let color = s
                .pickers
                .project_styles
                .get(&proj)
                .and_then(|st| st.color.clone());
            crate::new_chat::pickers::apply_project_style(s, proj, icon, color);
        },
    );

    let color_row = project_color_picker(
        cx,
        "project-style-dialog/colors",
        cur_color,
        false,
        ProjectColorPickerSize::Lg,
        busy,
        |s: &mut State, color: Option<ProjectColorKey>, _tx: &mut Tx| {
            let Some(proj) = s.pickers.style_dialog_project.clone() else {
                return;
            };
            let icon = s
                .pickers
                .project_styles
                .get(&proj)
                .and_then(|st| st.icon.clone());
            crate::new_chat::pickers::apply_project_style(
                s,
                proj,
                icon,
                color.map(|c| c.as_str().to_string()),
            );
        },
    );

    let clear_disabled = busy || !has_current;
    let mut clear_btn = ui::button(cx, text("Clear"), ButtonVariant::Ghost, ButtonSize::Sm)
        .key("project-style-dialog/clear")
        .self_start();
    if clear_disabled {
        clear_btn = clear_btn.disabled(true).dim(0.5);
    } else {
        clear_btn = clear_btn.on_press(|s: &mut State, _tx: &mut Tx| {
            let Some(proj) = s.pickers.style_dialog_project.clone() else {
                return;
            };
            crate::new_chat::pickers::apply_project_style(s, proj, None, None);
        });
    }

    let mut content = col()
        .key("project-style-dialog/content")
        .w_fit()
        .max_w(420.0)
        .gap(12.0)
        .padding(16.0)
        .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
            s.pickers.style_dialog_project = None;
            s.pickers.style_dialog_error = None;
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.pickers.style_dialog_project = None;
            s.pickers.style_dialog_error = None;
        })
        .child(header)
        .child(icon_grid)
        .child(color_row);

    if let Some(err) = &s.pickers.style_dialog_error {
        content = content.child(
            text(err.clone())
                .role("alert")
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    content = content.child(clear_btn);

    ui::dialog(cx, "project-style-dialog", true, content)
}
