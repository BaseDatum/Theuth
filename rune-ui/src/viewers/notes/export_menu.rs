//! Export dropdown menu for notes & boards (`components/notes/ExportMenu.tsx`).
//!
//! Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El`.
//! Supports saving as Markdown (`.md`), PDF (`.pdf`), Word (`.docx`), PowerPoint (`.pptx`),
//! and Bundle (`.zip`) via native `Tx::save_file` + `methods::DocExport`, plus copying raw
//! Markdown via `methods::DocMarkdown` + `Tx::copy`.

use rune::{Align, Cx, El, FileDialogOptions, Side, Tx};

use crate::app::State;
use crate::icons;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::tok;
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, TooltipOptions, button_with, dropdown_menu_item, dropdown_menu_with,
    tooltip_with,
};
use crate::wire::methods;
use crate::wire::types::ArtifactExportFormat;

/// Sanitize a note title into a filesystem-safe export stem (`ExportMenu.tsx:safeFilename`).
pub fn safe_filename(title: &str) -> String {
    let cleaned: String = title
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            other => other,
        })
        .collect();
    let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let truncated: String = collapsed.chars().take(80).collect();
    let trimmed = truncated.trim_matches(['.', ' ', '-']);
    if trimmed.is_empty() {
        "note".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn format_meta(fmt: ArtifactExportFormat) -> (&'static str, &'static str, &'static str) {
    match fmt {
        ArtifactExportFormat::Markdown => ("Markdown", "md", "Markdown"),
        ArtifactExportFormat::Pdf => ("PDF", "pdf", "PDF Document"),
        ArtifactExportFormat::Docx => ("Word (.docx)", "docx", "Word Document"),
        ArtifactExportFormat::Pptx => ("PowerPoint (.pptx)", "pptx", "PowerPoint Presentation"),
        ArtifactExportFormat::Bundle => ("Bundle (.zip)", "zip", "ZIP Archive"),
    }
}

fn trigger_export(s: &mut State, doc_id: &str, fmt: ArtifactExportFormat, tx: &mut Tx) {
    let title = s
        .viewers
        .notes
        .docs
        .iter()
        .find(|d| d.id == doc_id)
        .map(|d| d.title.clone())
        .or_else(|| {
            s.doc_sync
                .channels
                .get(doc_id)
                .and_then(|c| c.meta.as_ref())
                .map(|m| m.title.clone())
        })
        .unwrap_or_else(|| "note".to_owned());

    let (label, ext, filter_name) = format_meta(fmt);
    let suggested = format!("{}.{ext}", safe_filename(&title));

    let mut opts = FileDialogOptions::default();
    opts.title = format!("Export as {label}");
    opts.file_name = Some(suggested);
    opts.filters = vec![(filter_name.to_owned(), vec![ext.to_owned()])];

    let id = doc_id.to_owned();
    let label_owned = label.to_owned();

    tx.save_file::<State>(opts, move |st: &mut State, res, _tx2: &mut Tx| {
        let Ok(Some(dest)) = res else {
            return;
        };
        let dest_str = dest.to_string_lossy().into_owned();
        st.viewers.notes.ui_mut(&id).exporting = true;

        let id_done = id.clone();
        let dest_done = dest_str.clone();
        let lbl = label_owned.clone();

        st.rpc.call::<methods::DocExport>(
            (id.clone(), fmt, Some(dest_str), Vec::new()),
            move |st2: &mut State, exp_res, tx3: &mut Tx| {
                st2.viewers.notes.ui_mut(&id_done).exporting = false;
                match exp_res {
                    Ok(out) => {
                        let written = out.path.unwrap_or(dest_done);
                        let _ = tx3.reveal_path(&written);
                        let warn_note = if out.warnings.is_empty() {
                            None
                        } else {
                            Some(format!(
                                "{} warning(s): {}",
                                out.warnings.len(),
                                out.warnings[0]
                            ))
                        };
                        crate::status::store::push_notice(
                            st2,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: format!("Exported {lbl}"),
                                detail: warn_note.or(Some(written)),
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                    }
                    Err(err) => {
                        crate::status::store::push_notice(
                            st2,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Error,
                                text: format!("Export as {lbl} failed"),
                                detail: Some(err.message),
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                    }
                }
            },
        );
    });
}

fn trigger_copy_markdown(s: &mut State, doc_id: &str) {
    let id = doc_id.to_owned();
    s.viewers.notes.ui_mut(&id).exporting = true;
    s.rpc
        .call::<methods::DocMarkdown>((id.clone(),), move |st: &mut State, res, tx: &mut Tx| {
            st.viewers.notes.ui_mut(&id).exporting = false;
            match res {
                Ok(md) => {
                    tx.copy(md);
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: "Copied Markdown".to_owned(),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    crate::status::store::push_notice(
                        st,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: "Could not copy Markdown".to_owned(),
                            detail: Some(err.message),
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
            }
        });
}

/// Frozen seam (`CONTRACT.md`): Export dropdown menu button (`Markdown`, `PDF`, `Word`,
/// `PowerPoint`, `Bundle`, `Copy Markdown`).
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str) -> El {
    let t = tok(cx);
    let menu_key = format!("notes/{doc_id}/export-menu");
    let ui_open = s
        .viewers
        .notes
        .by_id
        .get(doc_id)
        .is_some_and(|u| u.export_menu_open);
    let open = ui_open || s.ui.is_open(&menu_key);
    let exporting = s
        .viewers
        .notes
        .by_id
        .get(doc_id)
        .is_some_and(|u| u.exporting);

    let trigger_icon = if exporting {
        icons::loader_2(14.0, t.fg_tertiary)
    } else {
        icons::download(14.0, t.fg_secondary)
    };

    let id_toggle = doc_id.to_owned();
    let trigger = tooltip_with(
        button_with(
            cx,
            ButtonContent::Icon(trigger_icon),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("notes/{doc_id}/export-trigger"))
                .disabled(exporting)
                .a11y_label("Export note"),
        )
        .press_on_return()
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            let next = !st.viewers.notes.ui_mut(&id_toggle).export_menu_open;
            st.viewers.notes.ui_mut(&id_toggle).export_menu_open = next;
        }),
        "Export",
        TooltipOptions::default().side(Side::Bottom),
    );

    let formats: [(ArtifactExportFormat, &str, &str); 5] = [
        (ArtifactExportFormat::Markdown, "md", "Markdown (.md)"),
        (ArtifactExportFormat::Pdf, "pdf", "PDF (.pdf)"),
        (ArtifactExportFormat::Docx, "docx", "Word (.docx)"),
        (ArtifactExportFormat::Pptx, "pptx", "PowerPoint (.pptx)"),
        (ArtifactExportFormat::Bundle, "bundle", "Bundle (.zip)"),
    ];

    let mut entries: Vec<DropdownEntry> = vec![DropdownEntry::Label("Export as…".to_owned(), false)];

    for (fmt, slug, label) in formats {
        let icon = match fmt {
            ArtifactExportFormat::Bundle => icons::file_archive(13.0, t.fg_secondary),
            ArtifactExportFormat::Markdown => icons::file_text(13.0, t.fg_secondary),
            _ => icons::file_down(13.0, t.fg_secondary),
        };
        let id_c = doc_id.to_owned();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            format!("notes/{doc_id}/export/{slug}"),
            label,
            DropdownMenuItemProps::default()
                .icon(icon)
                .disabled(exporting),
            move |st: &mut State, tx: &mut Tx| {
                st.viewers.notes.ui_mut(&id_c).export_menu_open = false;
                trigger_export(st, &id_c, fmt, tx);
            },
        )));
    }

    entries.push(DropdownEntry::Separator);

    let id_copy = doc_id.to_owned();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        &menu_key,
        format!("notes/{doc_id}/export/copy-md"),
        "Copy Markdown",
        DropdownMenuItemProps::default()
            .icon(icons::copy(13.0, t.fg_secondary))
            .disabled(exporting),
        move |st: &mut State, _tx: &mut Tx| {
            st.viewers.notes.ui_mut(&id_copy).export_menu_open = false;
            trigger_copy_markdown(st, &id_copy);
        },
    )));

    let id_close = doc_id.to_owned();
    dropdown_menu_with(
        cx,
        &menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(190.0)
            .wire_trigger_toggle(false)
            .a11y_label("Export note")
            .on_close(move |st: &mut State, _tx: &mut Tx| {
                st.viewers.notes.ui_mut(&id_close).export_menu_open = false;
            }),
    )
}
