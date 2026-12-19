//! Create / edit (rotate) secret modal and `AddConnectionModal` wrapper.
//!
//! Ported from `crates/desktop/ui/src/components/library/secrets/AddSecretModal.tsx`.
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code)]

use std::collections::BTreeSet;

use rune::{Align, Cursor, Cx, El, LoopSpec, TextEdit, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{DialogProps, dialog_description, dialog_header, dialog_title, dialog_with};
use crate::ui::input::{InputProps, input_with};
use crate::viewers::secrets::destination_picker::{self, DestinationDraft};
use crate::viewers::secrets::reveal::{
    push_error_notice, push_success_notice, zero_string, zero_text_edit,
};
use crate::wire::methods;
use crate::wire::types::SecretInfo;

/// Secret kind choices (`Login`, `API Key`, `Env`, `Secure Note`).
pub const SECRET_KINDS: [(&str, &str); 4] = [
    ("login", "Login"),
    ("api_key", "API Key"),
    ("env", "Env"),
    ("note", "Secure Note"),
];

/// Frozen seam struct (`add_secret_modal::AddSecretModalState`).
/// All 9 `pub` fields match the frozen contract verbatim; private fields hold Rune `TextEdit`
/// buffers and transient form state.
#[derive(Default)]
pub struct AddSecretModalState {
    pub open: bool,
    pub editing_key: Option<String>,
    pub name: String,
    pub kind: String,
    pub notes: String,
    pub destination: Option<String>,
    pub fields: Vec<(String, String, bool)>,
    pub saving: bool,
    pub error: Option<String>,

    // Internal Rune TextEdit buffers & transient modal UI flags (never part of wire state).
    pub(super) name_edit: TextEdit,
    pub(super) value_edit: TextEdit,
    pub(super) notes_edit: TextEdit,
    pub(super) field_key_edits: Vec<TextEdit>,
    pub(super) field_val_edits: Vec<TextEdit>,
    pub(super) show_value: bool,
    pub(super) show_field_rows: BTreeSet<usize>,
    pub(super) touched: bool,
    pub(super) rotate_current_ver: u32,
    pub(super) dest_draft: DestinationDraft,

    // Native Rune TextEdit buffers owned by `vault_detail_pane.rs` (stored here so
    // `on_edit` binds directly to `State` without touching read-only `mod.rs`).
    pub(super) detail_import_name_edit: TextEdit,
    pub(super) detail_import_note_edit: TextEdit,
    pub(super) detail_unlock_pw_edit: TextEdit,
    pub(super) detail_browse_filter_edit: TextEdit,
}

impl AddSecretModalState {
    /// Zeroize all plaintext value buffers and close the modal.
    pub fn reset_and_zero(&mut self) {
        self.open = false;
        self.editing_key = None;
        self.name.clear();
        self.kind.clear();
        self.notes.clear();
        self.destination = None;
        for (_, val, _) in &mut self.fields {
            zero_string(val);
        }
        self.fields.clear();
        self.saving = false;
        self.error = None;
        zero_text_edit(&mut self.name_edit);
        zero_text_edit(&mut self.value_edit);
        zero_text_edit(&mut self.notes_edit);
        for e in &mut self.field_key_edits {
            zero_text_edit(e);
        }
        for e in &mut self.field_val_edits {
            zero_text_edit(e);
        }
        self.field_key_edits.clear();
        self.field_val_edits.clear();
        self.show_value = false;
        self.show_field_rows.clear();
        self.touched = false;
        self.rotate_current_ver = 0;
        self.dest_draft.reset_local();
    }
}

/// Validate a local vault secret name (`[A-Za-z0-9_.-]{1,64}`), matching `vaultFilter.ts`.
pub fn validate_secret_name(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some("Name is required");
    }
    if trimmed.len() > 64 {
        return Some("Name must be 64 characters or fewer");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Some("Use only letters, numbers, _, ., and -");
    }
    None
}

/// Open the modal in Create mode.
pub fn open_create(s: &mut State, tx: &mut Tx) {
    let m = &mut s.viewers.secrets.add_secret;
    m.reset_and_zero();
    m.open = true;
    m.kind = "api_key".to_owned();
    let _ = tx;
}

/// Open the modal in Rotate / Edit mode for an existing local secret (`RotateSecretModal`).
pub fn open_rotate(s: &mut State, secret: &SecretInfo, tx: &mut Tx) {
    let m = &mut s.viewers.secrets.add_secret;
    m.reset_and_zero();
    m.open = true;
    m.editing_key = Some(secret.name.clone());
    m.name = secret.name.clone();
    m.notes = secret.note.clone();
    m.rotate_current_ver = secret.current;
    m.name_edit.replace_text(&secret.name);
    m.notes_edit.replace_text(&secret.note);
    let _ = tx;
}

/// Close the modal and scrub any in-memory secret values.
pub fn close_and_zero(s: &mut State) {
    s.viewers.secrets.add_secret.reset_and_zero();
}

/// Switch the selected secret kind and initialize matching default fields when empty.
fn select_kind(m: &mut AddSecretModalState, next_kind: &str) {
    m.kind = next_kind.to_owned();
    m.error = None;
    match next_kind {
        "login" => {
            if m.fields.is_empty() {
                m.fields = vec![
                    ("username".to_owned(), String::new(), false),
                    ("password".to_owned(), String::new(), true),
                ];
                sync_field_edits_from_fields(m);
            }
        }
        "env" => {
            if m.fields.is_empty() {
                m.fields = vec![(String::new(), String::new(), true)];
                sync_field_edits_from_fields(m);
            }
        }
        "api_key" | "note" => {
            // Single-value mode by default unless user explicitly has custom fields with values.
            let has_non_empty = m.fields.iter().any(|(_, v, _)| !v.is_empty());
            if !has_non_empty {
                for (_, v, _) in &mut m.fields {
                    zero_string(v);
                }
                m.fields.clear();
                for e in &mut m.field_key_edits {
                    zero_text_edit(e);
                }
                for e in &mut m.field_val_edits {
                    zero_text_edit(e);
                }
                m.field_key_edits.clear();
                m.field_val_edits.clear();
            }
        }
        _ => {}
    }
}

fn sync_field_edits_from_fields(m: &mut AddSecretModalState) {
    m.field_key_edits = m
        .fields
        .iter()
        .map(|(k, _, _)| TextEdit::new(k))
        .collect();
    m.field_val_edits = m
        .fields
        .iter()
        .map(|(_, v, _)| TextEdit::new(v))
        .collect();
}

fn ensure_field_edits_len(m: &mut AddSecretModalState, idx: usize) {
    while m.fields.len() <= idx {
        m.fields.push((String::new(), String::new(), true));
    }
    while m.field_key_edits.len() <= idx {
        let init = m.fields[m.field_key_edits.len()].0.clone();
        m.field_key_edits.push(TextEdit::new(&init));
    }
    while m.field_val_edits.len() <= idx {
        let init = m.fields[m.field_val_edits.len()].1.clone();
        m.field_val_edits.push(TextEdit::new(&init));
    }
}

/// Submit the create or rotate form via `methods::SetSecret`.
fn submit(s: &mut State, _tx: &mut Tx) {
    let m = &mut s.viewers.secrets.add_secret;
    if m.saving {
        return;
    }
    m.touched = true;

    let is_rotate = m.editing_key.is_some();
    let name = if let Some(editing) = &m.editing_key {
        editing.clone()
    } else if !m.name_edit.text.trim().is_empty() {
        m.name_edit.text.trim().to_owned()
    } else {
        m.name.trim().to_owned()
    };

    if !is_rotate {
        if let Some(err) = validate_secret_name(&name) {
            m.error = Some(err.to_owned());
            return;
        }
    }

    // Collect secret payload: either dynamic key/value fields or single value input.
    let value_payload = if !m.fields.is_empty() {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (idx, (pub_k, pub_v, _)) in m.fields.iter().enumerate() {
            let k = m
                .field_key_edits
                .get(idx)
                .map(|e| e.text.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pub_k.trim().to_owned());
            let v = m
                .field_val_edits
                .get(idx)
                .map(|e| e.text.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| pub_v.clone());
            if !k.is_empty() || !v.is_empty() {
                pairs.push((k, v));
            }
        }
        if pairs.is_empty() || pairs.iter().all(|(_, v)| v.is_empty()) {
            m.error = Some("Enter at least one field value".to_owned());
            return;
        }
        if m.kind == "env" {
            pairs
                .into_iter()
                .filter(|(k, _)| !k.is_empty())
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            let mut map = serde_json::Map::new();
            for (i, (k, v)) in pairs.into_iter().enumerate() {
                let key = if k.is_empty() {
                    format!("field_{}", i + 1)
                } else {
                    k
                };
                map.insert(key, serde_json::Value::String(v));
            }
            serde_json::Value::Object(map).to_string()
        }
    } else {
        let raw_val = m.value_edit.text.clone();
        if raw_val.is_empty() {
            m.error = Some("Value is required".to_owned());
            return;
        }
        raw_val
    };

    let note_text = if !m.notes_edit.text.trim().is_empty() {
        m.notes_edit.text.trim().to_owned()
    } else {
        m.notes.trim().to_owned()
    };
    let note_opt = if note_text.is_empty() {
        None
    } else {
        Some(note_text)
    };

    m.saving = true;
    m.error = None;

    let name_for_cb = name.clone();
    s.rpc.call::<methods::SetSecret>(
        (name, value_payload, note_opt),
        move |s, res, _tx| match res {
            Ok(info) => {
                // Upsert into `s.viewers.secrets.items` in sorted order.
                let items = &mut s.viewers.secrets.items;
                if let Some(slot) = items.iter_mut().find(|it| it.name == info.name) {
                    *slot = info.clone();
                } else {
                    items.push(info.clone());
                    items.sort_by(|a, b| a.name.cmp(&b.name));
                }
                s.viewers.secrets.selected_key = Some(info.name.clone());
                s.viewers.secrets.selected_connection = None;

                let notice = if is_rotate {
                    format!("Saved {} v{}", info.name, info.current)
                } else {
                    format!("Stored {}", info.name)
                };
                s.viewers.secrets.add_secret.reset_and_zero();
                push_success_notice(s, notice);

                // Refresh authoritative list from engine.
                s.rpc.call::<methods::ListSecrets>((), |s, list_res, _tx| {
                    if let Ok(list) = list_res {
                        s.viewers.secrets.items = list.secrets;
                    }
                });
            }
            Err(err) => {
                let m = &mut s.viewers.secrets.add_secret;
                m.saving = false;
                m.error = Some(err.message.clone());
                push_error_notice(s, format!("Failed to save {name_for_cb}: {}", err.message));
            }
        },
    );
}

/// Frozen seam signature (`add_secret_modal::view`).
/// Returns `None` when closed; otherwise returns the portaled modal `El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let m = &s.viewers.secrets.add_secret;
    if !m.open {
        return None;
    }

    let t = tok(cx);
    let is_rotate = m.editing_key.is_some();

    let title_key = "secrets/add-modal/title";
    let desc_key = "secrets/add-modal/desc";

    let content = if is_rotate {
        rotate_modal_body(s, cx, t, title_key, desc_key)
    } else {
        create_modal_body(s, cx, t, title_key, desc_key)
    };

    Some(dialog_with(
        cx,
        "secrets/add-secret-modal",
        true,
        content,
        DialogProps::default()
            .max_width(480.0)
            .padding(20.0)
            .gap(16.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if !s.viewers.secrets.add_secret.saving {
                    close_and_zero(s);
                }
            }),
    ))
}

/// Optional wrapper matching `AddConnectionModal` in `AddSecretModal.tsx`.
pub fn add_connection_modal_view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    super::add_connection::view(s, cx)
}

fn create_modal_body(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    title_key: &str,
    desc_key: &str,
) -> El {
    let m = &s.viewers.secrets.add_secret;
    let active_kind = if m.kind.is_empty() {
        "api_key"
    } else {
        m.kind.as_str()
    };

    // Fallback TextEdits when headless/external callers set only the public String fields.
    let name_fallback = TextEdit::new(&m.name);
    let name_ref = if m.name_edit.text.is_empty() && !m.name.is_empty() {
        &name_fallback
    } else {
        &m.name_edit
    };
    let effective_name = name_ref.text.trim();
    let name_err = if m.touched || !effective_name.is_empty() {
        validate_secret_name(effective_name)
    } else {
        None
    };
    let duplicate_exists = !effective_name.is_empty()
        && s.viewers
            .secrets
            .items
            .iter()
            .any(|it| it.name == effective_name);

    let notes_fallback = TextEdit::new(&m.notes);
    let notes_ref = if m.notes_edit.text.is_empty() && !m.notes.is_empty() {
        &notes_fallback
    } else {
        &m.notes_edit
    };

    // Header
    let header = dialog_header(vec![
        dialog_title(
            cx,
            Some(title_key),
            if m.destination.is_some() {
                "Add secret"
            } else {
                "Add secret to local vault"
            },
        ),
        dialog_description(
            cx,
            Some(desc_key),
            "Stored encrypted on this machine. The value is never shown again once saved.",
        ),
    ]);

    // Kind selector pills (`Login`, `API Key`, `Env`, `Secure Note`).
    let mut kind_row = row().w_full().flex_wrap().items_center().gap(6.0);
    for (k_id, k_label) in SECRET_KINDS {
        let selected = active_kind == k_id;
        let k_owned = k_id.to_owned();
        let mut pill = row()
            .key(format!("secrets/add-modal/kind/{k_id}"))
            .items_center()
            .justify_center()
            .h(26.0)
            .px(10.0)
            .radius(radius::FULL)
            .fill(if selected { t.layer_2 } else { t.bg_page })
            .border(1.0, if selected { t.fg_accent } else { t.border })
            .cursor(if m.saving {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .child(
                text(k_label)
                    .font(text_px(
                        11.5,
                        15.0,
                        if selected {
                            weight::SEMIBOLD
                        } else {
                            weight::MEDIUM
                        },
                    ))
                    .color(if selected {
                        t.fg_primary
                    } else {
                        t.fg_secondary
                    }),
            );
        if m.saving {
            pill = pill.disabled(true).opacity(0.55);
        } else {
            pill = pill
                .hover(t.layer_2.alpha(0.6))
                .press_on_return()
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    select_kind(&mut s.viewers.secrets.add_secret, &k_owned);
                });
        }
        kind_row = kind_row.child(pill);
    }

    let kind_section = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Kind")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(kind_row);

    // Name input
    let name_input = input_with(
        cx,
        "secrets/add-modal/name",
        name_ref,
        InputProps::default()
            .placeholder("e.g. openai_api_key or github.token")
            .disabled(m.saving)
            .invalid(name_err.is_some())
            .autofocus(true)
            .max_len(64)
            .a11y_label("Secret name"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.name_edit)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        let m = &mut s.viewers.secrets.add_secret;
        m.name = m.name_edit.text.clone();
        m.touched = true;
        m.error = None;
    })
    .on_submit(|s: &mut State, tx: &mut Tx| {
        submit(s, tx);
    });

    let mut name_section = col()
        .w_full()
        .gap(5.0)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Name")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    text("A-Z, 0-9, _ . -")
                        .font(text_px(11.0, 14.0, weight::NORMAL).mono())
                        .color(t.fg_tertiary),
                ),
        )
        .child(name_input);

    if let Some(err) = name_err {
        name_section = name_section.child(
            text(err)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.danger),
        );
    } else if duplicate_exists {
        name_section = name_section.child(
            row()
                .items_center()
                .gap(5.0)
                .child(icons::alert_triangle(12.0, t.share_amber).shrink_by(0.0))
                .child(
                    text(format!(
                        "\"{effective_name}\" already exists — saving will store a new version."
                    ))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.share_amber)
                    .wrap(),
                ),
        );
    }

    // Value / Dynamic Fields editor section
    let value_section = if !m.fields.is_empty() {
        dynamic_fields_editor(s, cx, t)
    } else {
        single_value_editor(s, cx, t, active_kind == "note")
    };

    // Destination picker (`Local Vault` vs connected External vaults)
    let dest_section = destination_picker::view(s, cx, m.destination.as_deref());

    // Note input
    let note_input = input_with(
        cx,
        "secrets/add-modal/note",
        notes_ref,
        InputProps::default()
            .placeholder("What is this secret for? (optional)")
            .disabled(m.saving)
            .a11y_label("Note"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.notes_edit)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        let m = &mut s.viewers.secrets.add_secret;
        m.notes = m.notes_edit.text.clone();
    })
    .on_submit(|s: &mut State, tx: &mut Tx| {
        submit(s, tx);
    });

    let note_section = col()
        .w_full()
        .gap(5.0)
        .child(
            text("Note")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(note_input);

    // Form body
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(kind_section)
        .child(name_section)
        .child(value_section)
        .child(dest_section)
        .child(note_section);

    if let Some(err) = &m.error {
        body = body.child(error_banner(t, err));
    }

    // Footer buttons
    let has_value = if !m.fields.is_empty() {
        m.fields.iter().enumerate().any(|(i, (_, pub_v, _))| {
            m.field_val_edits
                .get(i)
                .map(|e| !e.text.is_empty())
                .unwrap_or(false)
                || !pub_v.is_empty()
        })
    } else {
        !m.value_edit.text.is_empty()
    };
    let can_submit = !m.saving && validate_secret_name(effective_name).is_none() && has_value;

    let footer = modal_footer(
        cx,
        t,
        m.saving,
        can_submit,
        if duplicate_exists {
            "Save new version"
        } else {
            "Store"
        },
        "Storing…",
    );

    col()
        .key("secrets/add-modal/create-body")
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(header)
        .child(body)
        .child(footer)
}

fn rotate_modal_body(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    title_key: &str,
    desc_key: &str,
) -> El {
    let m = &s.viewers.secrets.add_secret;
    let secret_name = m.editing_key.as_deref().unwrap_or(m.name.as_str());
    let current_ver = if m.rotate_current_ver > 0 {
        m.rotate_current_ver
    } else {
        s.viewers
            .secrets
            .items
            .iter()
            .find(|it| it.name == secret_name)
            .map(|it| it.current)
            .unwrap_or(1)
    };
    let next_ver = current_ver + 1;

    let notes_fallback = TextEdit::new(&m.notes);
    let notes_ref = if m.notes_edit.text.is_empty() && !m.notes.is_empty() {
        &notes_fallback
    } else {
        &m.notes_edit
    };

    let header = dialog_header(vec![
        dialog_title(cx, Some(title_key), format!("Rotate {secret_name}")),
        dialog_description(
            cx,
            Some(desc_key),
            format!("Stores version v{next_ver}. Previous versions remain restorable."),
        ),
    ]);

    let value_section = single_value_editor(s, cx, t, false);

    let note_input = input_with(
        cx,
        "secrets/rotate-modal/note",
        notes_ref,
        InputProps::default()
            .placeholder("Note (optional)")
            .disabled(m.saving)
            .a11y_label("Note"),
    )
    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.notes_edit)
    .on_input_change(|s: &mut State, _tx: &mut Tx| {
        let m = &mut s.viewers.secrets.add_secret;
        m.notes = m.notes_edit.text.clone();
    })
    .on_submit(|s: &mut State, tx: &mut Tx| {
        submit(s, tx);
    });

    let note_section = col()
        .w_full()
        .gap(5.0)
        .child(
            text("Note")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(note_input);

    let mut body = col()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(value_section)
        .child(note_section);

    if let Some(err) = &m.error {
        body = body.child(error_banner(t, err));
    }

    let can_submit = !m.saving && !m.value_edit.text.is_empty();
    let save_label = format!("Save v{next_ver}");
    let footer = modal_footer(cx, t, m.saving, can_submit, &save_label, "Saving…");

    col()
        .key("secrets/add-modal/rotate-body")
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(header)
        .child(body)
        .child(footer)
}

fn single_value_editor(s: &State, cx: &mut Cx<State>, t: &Tok, plain_default: bool) -> El {
    let m = &s.viewers.secrets.add_secret;
    let is_rotate = m.editing_key.is_some();
    let masked = !plain_default && !m.show_value;

    let mut props = InputProps::default()
        .placeholder(if is_rotate {
            "New secret value"
        } else if plain_default {
            "Enter secure note content…"
        } else {
            "Paste or enter secret value"
        })
        .disabled(m.saving)
        .secure(masked)
        .a11y_label("Secret value");
    if is_rotate {
        props = props.autofocus(true);
    }

    let val_input = input_with(cx, "secrets/add-modal/value", &m.value_edit, props)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.value_edit)
        .on_input_change(|s: &mut State, _tx: &mut Tx| {
            s.viewers.secrets.add_secret.error = None;
        })
        .on_submit(|s: &mut State, tx: &mut Tx| {
            submit(s, tx);
        });

    let mut input_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .child(val_input);

    if !plain_default {
        input_row = input_row.child(
            button_with(
                cx,
                if m.show_value {
                    icons::eye_off(14.0, t.fg_secondary)
                } else {
                    icons::eye(14.0, t.fg_secondary)
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Icon)
                    .key("secrets/add-modal/value-eye")
                    .disabled(m.saving)
                    .a11y_label(if m.show_value {
                        "Hide value"
                    } else {
                        "Show value"
                    }),
            )
            .press_on_return()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_secret.show_value = !s.viewers.secrets.add_secret.show_value;
            }),
        );
    }

    let mut label_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text(if is_rotate { "New value" } else { "Value" })
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        );

    if !is_rotate {
        label_row = label_row.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plus(11.0, t.fg_secondary),
                    text: "Add fields".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key("secrets/add-modal/switch-to-fields")
                    .disabled(m.saving)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                let m = &mut s.viewers.secrets.add_secret;
                let existing = m.value_edit.text.clone();
                zero_text_edit(&mut m.value_edit);
                m.fields.push(("value".to_owned(), existing, true));
                sync_field_edits_from_fields(m);
            }),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .child(label_row)
        .child(input_row)
}

fn dynamic_fields_editor(s: &State, cx: &mut Cx<State>, t: &Tok) -> El {
    let m = &s.viewers.secrets.add_secret;

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text("Fields")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plus(11.0, t.fg_secondary),
                    text: "Add field".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key("secrets/add-modal/add-field")
                    .disabled(m.saving)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                let m = &mut s.viewers.secrets.add_secret;
                m.fields.push((String::new(), String::new(), true));
                m.field_key_edits.push(TextEdit::default());
                m.field_val_edits.push(TextEdit::default());
            }),
        );

    let mut rows = col().w_full().min_w(0.0).gap(6.0);
    for (idx, (pub_k, pub_v, masked)) in m.fields.iter().enumerate() {
        let key_fallback = TextEdit::new(pub_k);
        let key_ref = m.field_key_edits.get(idx).unwrap_or(&key_fallback);
        let val_fallback = TextEdit::new(pub_v);
        let val_ref = m.field_val_edits.get(idx).unwrap_or(&val_fallback);
        let shown = m.show_field_rows.contains(&idx);
        let is_secure = *masked && !shown;

        let key_input = input_with(
            cx,
            format!("secrets/add-modal/field-key/{idx}"),
            key_ref,
            InputProps::default()
                .placeholder("Key")
                .disabled(m.saving)
                .a11y_label("Field key"),
        )
        .h(32.0)
        .w(124.0)
        .shrink_by(0.0)
        .on_edit(move |s: &mut State| {
            let m = &mut s.viewers.secrets.add_secret;
            ensure_field_edits_len(m, idx);
            &mut m.field_key_edits[idx]
        })
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let m = &mut s.viewers.secrets.add_secret;
            ensure_field_edits_len(m, idx);
            m.fields[idx].0 = m.field_key_edits[idx].text.clone();
            m.error = None;
        });

        let val_input = input_with(
            cx,
            format!("secrets/add-modal/field-val/{idx}"),
            val_ref,
            InputProps::default()
                .placeholder("Value")
                .disabled(m.saving)
                .secure(is_secure)
                .a11y_label("Field value"),
        )
        .h(32.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(move |s: &mut State| {
            let m = &mut s.viewers.secrets.add_secret;
            ensure_field_edits_len(m, idx);
            &mut m.field_val_edits[idx]
        })
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let m = &mut s.viewers.secrets.add_secret;
            ensure_field_edits_len(m, idx);
            m.fields[idx].1 = m.field_val_edits[idx].text.clone();
            m.error = None;
        });

        let mask_btn = button_with(
            cx,
            if *masked {
                icons::lock(12.0, t.fg_accent)
            } else {
                icons::lock_open(12.0, t.fg_tertiary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("secrets/add-modal/field-mask/{idx}"))
                .disabled(m.saving)
                .a11y_label(if *masked {
                    "Mark field unmasked"
                } else {
                    "Mark field masked"
                }),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let m = &mut s.viewers.secrets.add_secret;
            if let Some(f) = m.fields.get_mut(idx) {
                f.2 = !f.2;
            }
        });

        let eye_btn = button_with(
            cx,
            if shown {
                icons::eye_off(12.0, t.fg_secondary)
            } else {
                icons::eye(12.0, t.fg_secondary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("secrets/add-modal/field-eye/{idx}"))
                .disabled(m.saving || !*masked)
                .a11y_label(if shown { "Hide" } else { "Show" }),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let set = &mut s.viewers.secrets.add_secret.show_field_rows;
            if !set.remove(&idx) {
                set.insert(idx);
            }
        });

        let remove_btn = button_with(
            cx,
            icons::trash_2(12.0, t.fg_tertiary),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("secrets/add-modal/field-del/{idx}"))
                .disabled(m.saving)
                .a11y_label("Remove field"),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let m = &mut s.viewers.secrets.add_secret;
            if idx < m.fields.len() {
                let (_, mut val, _) = m.fields.remove(idx);
                zero_string(&mut val);
            }
            if idx < m.field_key_edits.len() {
                let mut e = m.field_key_edits.remove(idx);
                zero_text_edit(&mut e);
            }
            if idx < m.field_val_edits.len() {
                let mut e = m.field_val_edits.remove(idx);
                zero_text_edit(&mut e);
            }
            m.show_field_rows.clear();
        });

        rows = rows.child(
            row()
                .key(format!("secrets/add-modal/field-row/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(4.0)
                .child(key_input)
                .child(val_input)
                .child(mask_btn)
                .child(eye_btn)
                .child(remove_btn),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(header)
        .child(rows)
}

fn error_banner(t: &Tok, msg: &str) -> El {
    row()
        .w_full()
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::SM)
        .fill(t.danger_bg)
        .border(1.0, t.danger_border)
        .child(icons::alert_triangle(14.0, t.danger).shrink_by(0.0))
        .child(
            text(msg.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .wrap(),
        )
}

fn modal_footer(
    cx: &mut Cx<State>,
    t: &Tok,
    saving: bool,
    can_submit: bool,
    label: &str,
    saving_label: &str,
) -> El {
    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("secrets/add-modal/cancel")
            .disabled(saving),
    )
    .press_on_return()
    .on_press(|s: &mut State, _tx: &mut Tx| {
        if !s.viewers.secrets.add_secret.saving {
            close_and_zero(s);
        }
    });

    let submit_content = if saving {
        ButtonContent::IconText {
            icon: icons::loader_2(13.0, t.primary_foreground)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            text: saving_label.to_owned(),
        }
    } else {
        ButtonContent::Text(label.to_owned())
    };

    let mut submit_btn = button_with(
        cx,
        submit_content,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("secrets/add-modal/submit")
            .disabled(!can_submit)
            .has_svg(saving)
            .default_button(true),
    )
    .press_on_return();

    if can_submit {
        submit_btn = submit_btn.on_press(|s: &mut State, tx: &mut Tx| {
            submit(s, tx);
        });
    }

    row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .pt(4.0)
        .child(spacer())
        .child(cancel_btn)
        .child(submit_btn)
}
