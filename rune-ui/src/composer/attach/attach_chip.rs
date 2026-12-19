//! `AttachChip` — one attached reference as a rounded pill with kind icon, truncated title,
//! muted kind label, optional inline `×` remove button, and click-to-open detail/actions popover.
//!
//! Ported from `crates/desktop/ui/src/components/chat/AttachChip.tsx`.

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::composer::attach::{
    AttachKind, AttachRef, LightboxItem, is_image_path, is_pdf_path, style_sm, style_xs,
};
use crate::icons;
use crate::theme::tok;

/// Props for rendering one `AttachChip`.
pub struct AttachChipProps<'a> {
    /// Unique scope prefix to keep element keys collision-free across composer/transcript.
    pub key_scope: &'a str,
    pub item: &'a AttachRef,
    /// History chip mode (§7.9): shows "Attach again" and "Copy id" in the popover.
    pub again: bool,
    /// When `Some(held_key)`, renders an inline `×` remove button on the pill.
    pub remove_held_key: Option<u64>,
}

/// §7.5 icons (`KIND_ICON` in `AttachChip.tsx`): maps every `AttachKind` to its lucide glyph.
pub fn kind_icon(kind: AttachKind, size: f32, color: Color) -> El {
    match kind {
        AttachKind::Note => icons::sticky_note(size, color),
        AttachKind::Knowledge => icons::book_open(size, color),
        AttachKind::Artifact => icons::file_text(size, color),
        AttachKind::Session => icons::message_square(size, color),
        AttachKind::Meeting => icons::mic(size, color),
        AttachKind::Notebook => icons::notebook_text(size, color),
        AttachKind::Source => icons::file_search(size, color),
        AttachKind::Whiteboard => icons::presentation(size, color),
        AttachKind::File => icons::file(size, color),
        AttachKind::Terminal => icons::terminal(size, color),
        AttachKind::Frontpage => icons::newspaper(size, color),
    }
}

/// Whether `ref` is an image or PDF `'file'` attachment that opens the inline lightbox.
pub fn is_previewable_file(item: &AttachRef) -> bool {
    item.kind == AttachKind::File
        && (is_image_path(&item.title)
            || is_image_path(&item.id)
            || is_pdf_path(&item.title)
            || is_pdf_path(&item.id))
}

/// Whether this kind supports popping out into its own window (`popoutOf` in `AttachChip.tsx`).
pub fn supports_popout(item: &AttachRef) -> bool {
    match item.kind {
        AttachKind::Note | AttachKind::Artifact | AttachKind::Session | AttachKind::Meeting => true,
        AttachKind::Terminal => parse_terminal_id(&item.id).is_some(),
        AttachKind::Whiteboard
        | AttachKind::Knowledge
        | AttachKind::Notebook
        | AttachKind::Source
        | AttachKind::File
        | AttachKind::Frontpage => false,
    }
}

/// Parse `<engine>:<shell>` or bare `<shell>` (`parseTerminalId` in `AttachChip.tsx`).
pub fn parse_terminal_id(id: &str) -> Option<(&str, &str)> {
    if id.is_empty() {
        return None;
    }
    match id.find(':') {
        None => Some(("local", id)),
        Some(sep) if sep == 0 || sep + 1 == id.len() => None,
        Some(sep) => Some((&id[..sep], &id[sep + 1..])),
    }
}

/// Open a reference target (`useOpenRef` in `AttachChip.tsx`).
pub fn open_ref(s: &mut State, item: &AttachRef, tx: &mut Tx) {
    match item.kind {
        AttachKind::Session => {
            navigate(s, Route::Session(item.id.clone()), tx);
        }
        AttachKind::File => {
            if is_previewable_file(item) {
                s.attach.lightbox = Some(LightboxItem::from_ref(item));
            } else {
                let _ = tx.open_path(std::path::Path::new(&item.id));
            }
        }
        _ => {
            s.attach.status_notice = Some(format!("Open {}: {}", item.kind.label(), item.title));
        }
    }
}

/// Render an `AttachChip` pill and (when clicked) its anchored detail/actions popover.
///
/// Tailwind parity (`AttachChip.tsx`):
/// - Pill: `flex h-7 max-w-[240px] items-center gap-1 rounded-full bg-layer-2 px-2 text-xs hover:bg-layer-3`
/// - Icon: `size-3.5 shrink-0 text-fg-secondary`
/// - Title: `truncate`
/// - Kind: `shrink-0 text-fg-tertiary`
/// - Remove: `-mr-1 ml-0.5 flex size-5 shrink-0 items-center justify-center rounded-full text-fg-tertiary hover:bg-layer-3 hover:text-fg`
/// - Popover: `w-auto max-w-[min(20rem,calc(100vw-1rem))] p-2 text-sm`
pub fn attach_chip(s: &State, cx: &mut Cx<State>, props: AttachChipProps<'_>) -> El {
    let t = tok(cx);
    let item = props.item;
    let label = item.kind.label();
    let chip_key = format!("{}/chip/{}/{}", props.key_scope, item.kind.as_str(), item.id);
    let pop_key = format!("{}/popover/{}/{}", props.key_scope, item.kind.as_str(), item.id);
    let is_open = s.attach.open_chip_popover.as_deref() == Some(pop_key.as_str());

    let toggle_pop_key = pop_key.clone();
    let mut pill = row()
        .key(chip_key.clone())
        .role("button")
        .label(format!("{label}: {}", item.title))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(28.0)
        .max_w(240.0)
        .items_center()
        .gap(4.0)
        .px(8.0)
        .radius(9999.0)
        .fill(t.bg_layer_2)
        .hover_fill(t.bg_layer_3)
        .press_fill(t.bg_layer_3)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if s.attach.open_chip_popover.as_deref() == Some(toggle_pop_key.as_str()) {
                s.attach.open_chip_popover = None;
            } else {
                s.attach.open_chip_popover = Some(toggle_pop_key.clone());
            }
        })
        .child(kind_icon(item.kind, 14.0, t.fg_secondary))
        .child(
            text(item.title.clone())
                .font(style_xs(400.0))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(label)
                .font(style_xs(400.0))
                .color(t.fg_tertiary),
        );

    if let Some(held_key) = props.remove_held_key {
        let rm_key = format!("{chip_key}/remove");
        let rm_title = item.title.clone();
        let rm_btn = el()
            .key(rm_key)
            .role("button")
            .label(format!("Remove {rm_title}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .size(20.0, 20.0)
            .ml(2.0)
            .mr(-4.0)
            .center()
            .radius(9999.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.bg_layer_3)
            .press_fill(t.bg_layer_3)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                s.attach.remove_held(held_key);
            })
            .child(icons::x(12.0, t.fg_tertiary));
        pill = pill.child(rm_btn);
    }

    if !is_open {
        return pill;
    }

    let previewable = is_previewable_file(item);
    let can_popout = supports_popout(item);
    let win_w = cx.window_width();
    let max_pop_w = 320.0_f32.min((win_w - 16.0).max(200.0));

    let mut header = col().w_full().px(4.0).pb(4.0).gap(2.0).child(
        text(item.title.clone())
            .font(style_sm(500.0))
            .color(t.fg_primary)
            .w_full()
            .wrap(),
    );
    if !item.meta.is_empty() {
        header = header.child(
            text(item.meta.clone())
                .font(style_xs(400.0))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    let mut actions = row().w_full().flex_wrap().gap(4.0);

    if item.kind == AttachKind::File {
        if previewable {
            let item_clone = item.clone();
            actions = actions.child(
                popover_action_btn(
                    format!("{pop_key}/preview"),
                    icons::external_link(14.0, t.fg_primary),
                    "Preview",
                    t,
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.attach.open_chip_popover = None;
                    s.attach.lightbox = Some(LightboxItem::from_ref(&item_clone));
                }),
            );
        }
        let item_path = item.id.clone();
        let save_text = if previewable { "Save" } else { "Download" };
        actions = actions.child(
            popover_action_btn(
                format!("{pop_key}/save"),
                icons::download(14.0, t.fg_primary),
                save_text,
                t,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                let _ = tx.open_path(std::path::Path::new(&item_path));
            }),
        );
    } else {
        let item_clone = item.clone();
        actions = actions.child(
            popover_action_btn(
                format!("{pop_key}/open"),
                icons::external_link(14.0, t.fg_primary),
                "Open",
                t,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                open_ref(s, &item_clone, tx);
            }),
        );
    }

    if can_popout {
        let item_clone = item.clone();
        actions = actions.child(
            popover_action_btn(
                format!("{pop_key}/popout"),
                icons::app_window(14.0, t.fg_primary),
                "Pop out",
                t,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                s.attach.status_notice = Some(format!("Pop out {}: {}", item_clone.kind.label(), item_clone.title));
            }),
        );
    }

    if props.again {
        let item_again = item.clone();
        actions = actions.child(
            popover_action_btn(
                format!("{pop_key}/again"),
                icons::paperclip(14.0, t.fg_primary),
                "Attach again",
                t,
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                s.attach.add_ref(item_again.clone());
            }),
        );

        let copy_id = item.id.clone();
        actions = actions.child(
            popover_action_btn(
                format!("{pop_key}/copy"),
                icons::copy(14.0, t.fg_primary),
                "Copy id",
                t,
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.attach.open_chip_popover = None;
                tx.copy(copy_id.clone());
                s.attach.status_notice = Some("Copied".into());
            }),
        );
    }

    let popover = col()
        .key(pop_key)
        .role("dialog")
        .label(item.title.clone())
        .max_w(max_pop_w)
        .padding(8.0)
        .gap(4.0)
        .radius(t.radius)
        .fill(t.popover)
        .border(1.0, t.border)
        .shadow(6.0, 18.0, t.fg_primary.alpha(0.14))
        .anchored_fit(chip_key.clone(), Side::Top, Align::Start, 6.0)
        .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
            s.attach.open_chip_popover = None;
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.attach.open_chip_popover = None;
        })
        .focus_return(chip_key)
        .child(header)
        .child(actions);

    row().child(pill).child(popover)
}

fn popover_action_btn(
    key: String,
    icon_el: El,
    label: &str,
    t: &crate::theme::Tok,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(t.radius - 2.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .child(icon_el)
        .child(text(label).font(style_xs(500.0)).color(t.fg_primary))
}
