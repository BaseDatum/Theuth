//! Secret Send dialog (create expiring Bitwarden Send share links, copy links, and revoke active Sends).
//!
//! Ported from `crates/desktop/ui/src/components/library/secrets/SendDialog.tsx`.
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code)]

use std::path::PathBuf;

use rune::{
    Cursor, Cx, El, FileDialogOptions, FileDialogResult, LoopSpec, TextEdit, Tx, col, el, row,
    spacer, text,
};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{DialogProps, dialog_description, dialog_header, dialog_title, dialog_with};
use crate::ui::input::{InputProps, input_with};
use crate::ui::select::{SelectEntry, SelectOption, SelectProps, SelectSize, select_with};
use crate::ui::switch::{SwitchProps, SwitchSize, switch_with};
use crate::viewers::secrets::reveal::{
    copy_secret_value, is_copied, push_error_notice, push_success_notice, zero_string,
    zero_text_edit,
};
use crate::wire::methods;
use crate::wire::types::{ConnInfo, SendRecord, SendStatus};

/// Source passed when opening the Send dialog (`SendDialog.tsx:SendSource`).
#[derive(Clone, Debug)]
pub enum SendSource {
    Text {
        source: String,
        label: String,
    },
    File {
        file: String,
        label: String,
        bytes: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SendMode {
    #[default]
    Text,
    File,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PasswordMode {
    #[default]
    None,
    Direct,
    Secret,
    Card,
}

/// Frozen seam struct (`send_dialog::SendDialogState`).
/// All 8 `pub` fields match the frozen contract verbatim; private fields hold Rune `TextEdit`
/// buffers and `SendDialog.tsx` options.
#[derive(Default)]
pub struct SendDialogState {
    pub open: bool,
    pub secret_key: Option<String>,
    pub expires_hours: u32,
    pub max_views: Option<u32>,
    pub password: String,
    pub created_url: Option<String>,
    pub busy: bool,
    pub error: Option<String>,

    // Internal form state & TextEdit buffers.
    pub(super) mode: SendMode,
    pub(super) source_ref: String,
    pub(super) source_label: String,
    pub(super) file_path: Option<String>,
    pub(super) file_bytes: Option<u64>,
    pub(super) conn: Option<String>,
    pub(super) send_as_file: bool,
    pub(super) pw_mode: PasswordMode,
    pub(super) show_password: bool,
    pub(super) hide_email: bool,
    pub(super) created_record: Option<SendRecord>,
    pub(super) revoking_id: Option<String>,
    pub(super) name_edit: TextEdit,
    pub(super) as_file_edit: TextEdit,
    pub(super) file_name_edit: TextEdit,
    pub(super) expires_edit: TextEdit,
    pub(super) delete_after_edit: TextEdit,
    pub(super) max_opens_edit: TextEdit,
    pub(super) pw_from_edit: TextEdit,
    pub(super) password_edit: TextEdit,
    pub(super) notes_edit: TextEdit,
}

impl SendDialogState {
    /// Reset all state and scrub sensitive fields (`password`, `created_url`).
    pub fn reset_and_zero(&mut self) {
        self.open = false;
        self.secret_key = None;
        self.expires_hours = 24;
        self.max_views = None;
        zero_string(&mut self.password);
        if let Some(mut url) = self.created_url.take() {
            zero_string(&mut url);
        }
        self.busy = false;
        self.error = None;
        self.mode = SendMode::Text;
        self.source_ref.clear();
        self.source_label.clear();
        self.file_path = None;
        self.file_bytes = None;
        self.conn = None;
        self.send_as_file = false;
        self.pw_mode = PasswordMode::None;
        self.show_password = false;
        self.hide_email = false;
        self.created_record = None;
        self.revoking_id = None;
        zero_text_edit(&mut self.name_edit);
        zero_text_edit(&mut self.as_file_edit);
        zero_text_edit(&mut self.file_name_edit);
        zero_text_edit(&mut self.expires_edit);
        zero_text_edit(&mut self.delete_after_edit);
        zero_text_edit(&mut self.max_opens_edit);
        zero_text_edit(&mut self.pw_from_edit);
        zero_text_edit(&mut self.password_edit);
        zero_text_edit(&mut self.notes_edit);
    }
}

/// Copy a Bitwarden Send link via `methods::CopySendLink` into Rune's secret clipboard (60 s).
pub fn copy_send_link(s: &mut State, id: String, feedback_key: Option<String>) {
    let fb = feedback_key.unwrap_or_else(|| format!("send-link:{id}"));
    s.rpc.call::<methods::CopySendLink>((id,), move |s, res, tx| match res {
        Ok(link) => {
            copy_secret_value(s, link, &fb, tx);
        }
        Err(err) => {
            push_error_notice(s, format!("Couldn't copy Send link: {}", err.message));
        }
    });
}

/// Open the Send dialog prefilled for a text/secret source.
pub fn open_for_text(
    s: &mut State,
    source: String,
    label: String,
    preferred_conn: Option<String>,
) {
    let default_bw = preferred_conn.or_else(|| {
        s.viewers
            .secrets
            .connections
            .iter()
            .find(|c| c.backend == "bw")
            .map(|c| c.conn.clone())
    });

    let d = &mut s.viewers.secrets.send_dialog;
    d.reset_and_zero();
    d.open = true;
    d.mode = SendMode::Text;
    d.secret_key = Some(source.clone());
    d.source_ref = source;
    d.source_label = label.clone();
    d.conn = default_bw;
    d.expires_hours = 24;
    d.name_edit.replace_text(&label);
    d.as_file_edit.replace_text(&format!("{label}.txt"));
    d.expires_edit.replace_text("24h");
    d.delete_after_edit.replace_text("7d");
}

/// Open the Send dialog prefilled for a file source.
pub fn open_for_file(
    s: &mut State,
    file: String,
    label: String,
    bytes: Option<u64>,
    preferred_conn: Option<String>,
) {
    let default_bw = preferred_conn.or_else(|| {
        s.viewers
            .secrets
            .connections
            .iter()
            .find(|c| c.backend == "bw")
            .map(|c| c.conn.clone())
    });

    let d = &mut s.viewers.secrets.send_dialog;
    d.reset_and_zero();
    d.open = true;
    d.mode = SendMode::File;
    d.secret_key = None;
    d.source_ref = file.clone();
    d.source_label = label.clone();
    d.file_path = Some(file);
    d.file_bytes = bytes;
    d.conn = default_bw;
    d.expires_hours = 24;
    d.name_edit.replace_text(&label);
    d.file_name_edit.replace_text(&label);
    d.expires_edit.replace_text("24h");
    d.delete_after_edit.replace_text("7d");
}

/// Close the Send dialog and zeroize any sensitive values.
pub fn close_and_zero(s: &mut State) {
    s.viewers.secrets.send_dialog.reset_and_zero();
}

/// Format a byte count (`SendDialog.tsx:bytesLabel`).
pub fn bytes_label(n: u64) -> String {
    if n >= 1_048_576 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else if n >= 1_024 {
        format!("{:.1} KB", n as f64 / 1_024.0)
    } else {
        format!("{n} B")
    }
}

/// Detect a Bitwarden Premium refusal for file Sends (`SendDialog.tsx:premiumRefusal`).
pub fn is_premium_refusal(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("premium") || low.contains("file send")
}

/// Pick a file from the OS file dialog via `Tx::open_file`.
pub fn pick_file_for_send(tx: &mut Tx, preferred_conn: Option<String>, open_if_closed: bool) {
    let opts = FileDialogOptions::default();
    tx.open_file(
        opts,
        move |s: &mut State, res: FileDialogResult, _tx: &mut Tx| {
            if let Ok(Some(path)) = res {
                apply_picked_file(s, path, preferred_conn, open_if_closed);
            }
        },
    );
}

fn apply_picked_file(
    s: &mut State,
    path: PathBuf,
    preferred_conn: Option<String>,
    open_if_closed: bool,
) {
    let path_str = path.to_string_lossy().to_string();
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path_str.clone());
    let bytes = std::fs::metadata(&path).ok().map(|m| m.len());

    if open_if_closed || !s.viewers.secrets.send_dialog.open {
        open_for_file(s, path_str, label, bytes, preferred_conn);
    } else {
        let d = &mut s.viewers.secrets.send_dialog;
        d.mode = SendMode::File;
        d.file_path = Some(path_str.clone());
        d.file_bytes = bytes;
        d.source_ref = path_str;
        d.source_label = label.clone();
        if d.name_edit.text.trim().is_empty() {
            d.name_edit.replace_text(&label);
        }
        d.file_name_edit.replace_text(&label);
        d.error = None;
    }
}

/// Submit `methods::CreateSend`.
fn submit_send(s: &mut State, override_text_only: bool) {
    let bw_conns: Vec<String> = s
        .viewers
        .secrets
        .connections
        .iter()
        .filter(|c| c.backend == "bw")
        .map(|c| c.conn.clone())
        .collect();

    let d = &mut s.viewers.secrets.send_dialog;
    if d.busy {
        return;
    }

    let conn = d
        .conn
        .clone()
        .filter(|c| bw_conns.contains(c))
        .or_else(|| bw_conns.first().cloned());

    let Some(conn) = conn else {
        d.error = Some("Add a Bitwarden connection first to create a Send.".to_owned());
        return;
    };

    if override_text_only {
        d.send_as_file = false;
    }

    let implied_file_path: Option<String> = if d.file_path.is_none() && d.source_ref.is_empty() {
        d.secret_key
            .as_deref()
            .filter(|k| std::path::Path::new(k).is_absolute())
            .map(str::to_owned)
    } else {
        None
    };
    let effective_file_path = d.file_path.clone().or(implied_file_path);
    let is_file = d.mode == SendMode::File || (effective_file_path.is_some() && d.source_ref.is_empty());
    let effective_source = if !d.source_ref.is_empty() {
        d.source_ref.clone()
    } else if let Some(key) = &d.secret_key {
        key.clone()
    } else {
        String::new()
    };

    if is_file && effective_file_path.as_deref().unwrap_or("").is_empty() {
        d.error = Some("Choose a file to send.".to_owned());
        return;
    }
    if !is_file && effective_source.is_empty() {
        d.error = Some("Select a secret to send.".to_owned());
        return;
    }

    let expires_str = if !d.expires_edit.text.trim().is_empty() {
        d.expires_edit.text.trim().to_owned()
    } else if d.expires_hours > 0 {
        format!("{}h", d.expires_hours)
    } else {
        "24h".to_owned()
    };

    let delete_after = d.delete_after_edit.text.trim().to_owned();
    let max_opens: Option<u32> = d
        .max_opens_edit
        .text
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
        .or(d.max_views);

    let send_name = if !d.name_edit.text.trim().is_empty() {
        d.name_edit.text.trim().to_owned()
    } else if !d.source_label.is_empty() {
        d.source_label.clone()
    } else if let Some(fp) = &effective_file_path {
        std::path::Path::new(fp)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| fp.clone())
    } else {
        effective_source.clone()
    };

    // Build `SendArgs` JSON payload matching `SendDialog.tsx`.
    let mut args = serde_json::Map::new();
    if is_file {
        if let Some(fp) = &effective_file_path {
            args.insert("file".to_owned(), serde_json::Value::String(fp.clone()));
        }
        let fn_trim = d.file_name_edit.text.trim();
        if !fn_trim.is_empty() {
            args.insert(
                "file_name".to_owned(),
                serde_json::Value::String(fn_trim.to_owned()),
            );
        }
    } else {
        args.insert(
            "source".to_owned(),
            serde_json::Value::String(effective_source),
        );
        if d.send_as_file {
            let as_f = d.as_file_edit.text.trim();
            let filename = if as_f.is_empty() {
                format!("{send_name}.txt")
            } else {
                as_f.to_owned()
            };
            args.insert("as_file".to_owned(), serde_json::Value::String(filename));
        }
    }

    args.insert("name".to_owned(), serde_json::Value::String(send_name));
    args.insert(
        "expires".to_owned(),
        serde_json::Value::String(expires_str),
    );
    if !delete_after.is_empty() {
        args.insert(
            "delete_after".to_owned(),
            serde_json::Value::String(delete_after),
        );
    }
    if let Some(m) = max_opens {
        args.insert("max_access".to_owned(), serde_json::Value::Number(m.into()));
    }

    match d.pw_mode {
        PasswordMode::None => {}
        PasswordMode::Secret => {
            let pw_from = d.pw_from_edit.text.trim();
            if pw_from.is_empty() {
                d.error = Some("Enter the vault secret name to use as the Send password.".to_owned());
                return;
            }
            args.insert(
                "password_from".to_owned(),
                serde_json::Value::String(pw_from.to_owned()),
            );
        }
        PasswordMode::Direct => {
            let pw = if !d.password_edit.text.is_empty() {
                d.password_edit.text.clone()
            } else {
                d.password.clone()
            };
            if !pw.is_empty() {
                args.insert("password".to_owned(), serde_json::Value::String(pw));
            }
        }
        PasswordMode::Card => {
            args.insert("ask_password".to_owned(), serde_json::Value::Bool(true));
        }
    }

    if d.hide_email {
        args.insert("hide_email".to_owned(), serde_json::Value::Bool(true));
    }
    let notes = d.notes_edit.text.trim();
    if !notes.is_empty() {
        args.insert(
            "notes".to_owned(),
            serde_json::Value::String(notes.to_owned()),
        );
    }

    d.busy = true;
    d.error = None;

    let conn_for_refresh = conn.clone();
    s.rpc.call::<methods::CreateSend>(
        (conn, serde_json::Value::Object(args)),
        move |s, res, _tx| match res {
            Ok(rec) => {
                // Upsert SendRecord into vault sends list.
                let sends = &mut s.viewers.secrets.sends;
                if let Some(slot) = sends.iter_mut().find(|x| x.id == rec.id) {
                    *slot = rec.clone();
                } else {
                    sends.insert(0, rec.clone());
                }

                let d = &mut s.viewers.secrets.send_dialog;
                d.busy = false;
                d.error = None;
                zero_string(&mut d.password);
                zero_text_edit(&mut d.password_edit);
                d.created_record = Some(rec.clone());
                push_success_notice(s, format!("Created Send \"{}\"", rec.name));

                // Refresh Sends list from engine for this connection.
                s.rpc.call::<methods::ListSends>((conn_for_refresh,), |s, list_res, _tx| {
                    if let Ok(list) = list_res {
                        s.viewers.secrets.sends = list;
                    }
                });
            }
            Err(err) => {
                let d = &mut s.viewers.secrets.send_dialog;
                d.busy = false;
                d.error = Some(err.message.clone());
                push_error_notice(s, format!("Send failed: {}", err.message));
            }
        },
    );
}

fn revoke_send_inline(s: &mut State, id: String) {
    s.viewers.secrets.send_dialog.revoking_id = Some(id.clone());
    let id_c = id.clone();
    s.rpc.call::<methods::RevokeSend>((id,), move |s, res, _tx| {
        s.viewers.secrets.send_dialog.revoking_id = None;
        match res {
            Ok(()) => {
                if let Some(rec) = s.viewers.secrets.sends.iter_mut().find(|r| r.id == id_c) {
                    rec.status = SendStatus::Revoked;
                }
                push_success_notice(s, "Send revoked");
            }
            Err(err) => {
                push_error_notice(s, format!("Failed to revoke Send: {}", err.message));
            }
        }
    });
}

/// Frozen seam signature (`send_dialog::view`).
/// Returns `None` when closed; otherwise returns the portaled modal `El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let d = &s.viewers.secrets.send_dialog;
    if !d.open {
        return None;
    }

    let t = tok(cx);
    let title_key = "secrets/send-dialog/title";
    let desc_key = "secrets/send-dialog/desc";

    let content = if d.created_record.is_some() || d.created_url.is_some() {
        created_view(s, cx, t, title_key, desc_key)
    } else {
        form_view(s, cx, t, title_key, desc_key)
    };

    Some(dialog_with(
        cx,
        "secrets/send-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(520.0)
            .padding(20.0)
            .gap(16.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                if !s.viewers.secrets.send_dialog.busy {
                    close_and_zero(s);
                }
            }),
    ))
}

fn created_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    title_key: &str,
    desc_key: &str,
) -> El {
    let d = &s.viewers.secrets.send_dialog;
    let rec = d.created_record.as_ref();
    let heading = rec
        .map(|r| format!("Send created · {}", r.name))
        .unwrap_or_else(|| "Send created".to_owned());

    let header = dialog_header(vec![
        dialog_title(cx, Some(title_key), heading),
        dialog_description(
            cx,
            Some(desc_key),
            "Your encrypted Bitwarden Send is live. Copy the link to share it with your recipient.",
        ),
    ]);

    let mut body = col().w_full().min_w(0.0).gap(12.0);

    // Generated URL box if `created_url` is populated (e.g. direct URL or test scene).
    if let Some(url) = &d.created_url {
        let copied = is_copied("secrets/send-dialog/created-url");
        let url_copy = url.clone();
        let url_edit = TextEdit::new(url);
        let url_box = input_with(
            cx,
            "secrets/send-dialog/url-box",
            &url_edit,
            InputProps::default()
                .read_only(true)
                .a11y_label("Generated Send URL"),
        )
        .h(34.0)
        .grow(1.0)
        .min_w(0.0);

        let copy_url_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if copied {
                    icons::check(13.0, t.success)
                } else {
                    icons::copy(13.0, t.fg_secondary)
                },
                text: if copied {
                    "Copied".to_owned()
                } else {
                    "Copy".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key("secrets/send-dialog/copy-url")
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            copy_secret_value(
                s,
                url_copy.clone(),
                "secrets/send-dialog/created-url",
                tx,
            );
        });

        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(url_box)
                .child(copy_url_btn),
        );
    }

    // Encrypted link action box (`SendDialog.tsx` post-create state).
    if let Some(r) = rec {
        let rec_id = r.id.clone();
        let fb_key = format!("send-created:{}", r.id);
        let copied = is_copied(&fb_key);
        let copy_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if copied {
                    icons::check(13.0, t.primary_foreground)
                } else {
                    icons::copy(13.0, t.primary_foreground)
                },
                text: if copied {
                    "Copied link".to_owned()
                } else {
                    "Copy link".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key("secrets/send-dialog/copy-created-link")
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            copy_send_link(s, rec_id.clone(), Some(fb_key.clone()));
        });

        body = body.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(12.0)
                .padding(12.0)
                .radius(radius::MD)
                .fill(t.bg_page)
                .border(1.0, t.border)
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("Encrypted Send link")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        )
                        .child(
                            text("Never shown here — copied directly to your clipboard with a 60s auto-clear.")
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.fg_tertiary)
                                .wrap(),
                        ),
                )
                .child(copy_btn),
        );
    }

    let done_btn = button_with(
        cx,
        "Done",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("secrets/send-dialog/done"),
    )
    .press_on_return()
    .on_press(|s: &mut State, _tx: &mut Tx| {
        close_and_zero(s);
    });

    let footer = row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(spacer())
        .child(done_btn);

    col()
        .key("secrets/send-dialog/created")
        .w_full()
        .min_w(0.0)
        .gap(16.0)
        .child(header)
        .child(body)
        .child(footer)
}

fn form_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    title_key: &str,
    desc_key: &str,
) -> El {
    let d = &s.viewers.secrets.send_dialog;
    let bw_conns: Vec<&ConnInfo> = s
        .viewers
        .secrets
        .connections
        .iter()
        .filter(|c| c.backend == "bw")
        .collect();
    let active_conn = d
        .conn
        .as_deref()
        .filter(|c| bw_conns.iter().any(|b| b.conn == *c))
        .or_else(|| bw_conns.first().map(|b| b.conn.as_str()));

    let label = if !d.source_label.is_empty() {
        d.source_label.as_str()
    } else {
        d.secret_key.as_deref().unwrap_or("secret")
    };

    let header = dialog_header(vec![
        dialog_title(cx, Some(title_key), "Create Bitwarden Send"),
        dialog_description(
            cx,
            Some(desc_key),
            "Share an expiring, end-to-end encrypted link. The link is kept in your vault and never exposed to agents.",
        ),
    ]);

    let mut body = col().w_full().min_w(0.0).gap(12.0);

    // Bitwarden connection notice or picker
    if bw_conns.is_empty() {
        body = body.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(8.0)
                .radius(radius::SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icons::alert_triangle(14.0, t.warning).shrink_by(0.0))
                .child(
                    text("No Bitwarden connection configured. Add one in the vault to create Sends.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.warning)
                        .wrap(),
                ),
        );
    } else if bw_conns.len() > 1 {
        let entries: Vec<SelectEntry> = bw_conns
            .iter()
            .map(|c| {
                SelectEntry::Option(SelectOption::new(
                    c.conn.clone(),
                    format!("{} · {}", c.conn, c.summary),
                ))
            })
            .collect();
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Bitwarden connection")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(select_with(
                    s,
                    cx,
                    "secrets/send-dialog/conn",
                    active_conn,
                    entries,
                    SelectProps::default()
                        .size(SelectSize::Sm)
                        .disabled(d.busy)
                        .min_popup_width(240.0),
                    |s: &mut State, val: String, _tx: &mut Tx| {
                        s.viewers.secrets.send_dialog.conn = Some(val);
                    },
                )),
        );
    }

    let implied_file_path: Option<&str> = if d.file_path.is_none() && d.source_ref.is_empty() {
        d.secret_key
            .as_deref()
            .filter(|k| std::path::Path::new(k).is_absolute())
    } else {
        None
    };
    let effective_file_path = d.file_path.as_deref().or(implied_file_path);
    let effective_mode = if d.mode == SendMode::File
        || (effective_file_path.is_some() && d.source_ref.is_empty())
    {
        SendMode::File
    } else {
        SendMode::Text
    };

    // Text vs File segmented mode toggle
    let mode_row = row()
        .items_center()
        .gap(6.0)
        .child(mode_pill(
            t,
            "secrets/send-dialog/mode-text",
            icons::file_text(12.0, if effective_mode == SendMode::Text { t.fg_primary } else { t.fg_tertiary }),
            "Text",
            effective_mode == SendMode::Text,
            d.busy,
            |s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.send_dialog.mode = SendMode::Text;
                s.viewers.secrets.send_dialog.file_path = None;
                s.viewers.secrets.send_dialog.error = None;
            },
        ))
        .child(mode_pill(
            t,
            "secrets/send-dialog/mode-file",
            icons::file(12.0, if effective_mode == SendMode::File { t.fg_primary } else { t.fg_tertiary }),
            "File",
            effective_mode == SendMode::File,
            d.busy,
            |s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.send_dialog.mode = SendMode::File;
                s.viewers.secrets.send_dialog.error = None;
            },
        ));
    body = body.child(mode_row);

    // Source details (Text vs File)
    if effective_mode == SendMode::Text {
        let mut text_card = col()
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        row()
                            .min_w(0.0)
                            .items_center()
                            .gap(6.0)
                            .child(icons::key_round(13.0, t.fg_tertiary).shrink_by(0.0))
                            .child(
                                text(format!("Sending {label}"))
                                    .font(text_xs_mono(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .shrink_by(0.0)
                            .child(
                                text("Send as file")
                                    .font(text_px(11.0, 14.0, weight::NORMAL))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                switch_with(
                                    cx,
                                    "secrets/send-dialog/as-file-switch",
                                    d.send_as_file,
                                    SwitchProps::default()
                                        .size(SwitchSize::Sm)
                                        .disabled(d.busy)
                                        .a11y_label("Send as a file"),
                                )
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    s.viewers.secrets.send_dialog.send_as_file =
                                        !s.viewers.secrets.send_dialog.send_as_file;
                                }),
                            ),
                    ),
            );

        if d.send_as_file {
            text_card = text_card.child(
                input_with(
                    cx,
                    "secrets/send-dialog/as-file-name",
                    &d.as_file_edit,
                    InputProps::default()
                        .placeholder("Recipient file name (e.g. secret.txt)")
                        .disabled(d.busy),
                )
                .h(30.0)
                .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.as_file_edit),
            );
        }

        body = body.child(text_card);
    } else {
        let conn_opt = active_conn.map(str::to_owned);
        let choose_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::folder_open(13.0, t.fg_secondary),
                text: if effective_file_path.is_some() {
                    "Change file…".to_owned()
                } else {
                    "Choose file…".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key("secrets/send-dialog/pick-file")
                .disabled(d.busy)
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            pick_file_for_send(tx, conn_opt.clone(), false);
        });

        let file_meta = if let Some(fp) = effective_file_path {
            let size_str = d
                .file_bytes
                .map(|b| format!(" · {}", bytes_label(b)))
                .unwrap_or_default();
            text(format!("{}{size_str}", d.source_label.if_empty_use(fp)))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_primary)
                .truncate()
        } else {
            text("Up to 500 MB (requires Bitwarden Premium)")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
        };

        let mut file_card = col()
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(8.0)
                    .child(choose_btn)
                    .child(file_meta),
            );

        if effective_file_path.is_some() {
            file_card = file_card.child(
                input_with(
                    cx,
                    "secrets/send-dialog/file-name",
                    &d.file_name_edit,
                    InputProps::default()
                        .placeholder("File name shown to recipient")
                        .disabled(d.busy),
                )
                .h(30.0)
                .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.file_name_edit),
            );
        }

        body = body.child(file_card);
    }

    // Send name
    body = body.child(
        col()
            .w_full()
            .gap(4.0)
            .child(
                text("Name")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                input_with(
                    cx,
                    "secrets/send-dialog/name",
                    &d.name_edit,
                    InputProps::default()
                        .placeholder("Shown to recipient")
                        .disabled(d.busy),
                )
                .h(32.0)
                .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.name_edit),
            ),
    );

    // Quick expiry presets (1h / 24h / 7d) + 3-column grid (Expires / Delete / Max opens)
    let preset_row = row()
        .items_center()
        .gap(6.0)
        .child(
            text("Expiry")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(expiry_preset_chip(t, "1h", 1, d.expires_hours == 1, d.busy))
        .child(expiry_preset_chip(t, "24h", 24, d.expires_hours == 24 || d.expires_hours == 0, d.busy))
        .child(expiry_preset_chip(t, "7d", 168, d.expires_hours == 168, d.busy));

    let expires_fallback = TextEdit::new(if d.expires_hours > 0 {
        format!("{}h", d.expires_hours)
    } else {
        "24h".to_owned()
    });
    let expires_ref = if d.expires_edit.text.is_empty() {
        &expires_fallback
    } else {
        &d.expires_edit
    };
    let max_fallback = TextEdit::new(
        d.max_views
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    let max_ref = if d.max_opens_edit.text.is_empty() && d.max_views.is_some() {
        &max_fallback
    } else {
        &d.max_opens_edit
    };

    let three_col = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text("Expires in")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/send-dialog/expires",
                        expires_ref,
                        InputProps::default()
                            .placeholder("24h")
                            .disabled(d.busy),
                    )
                    .h(30.0)
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.expires_edit)
                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                        let txt = s.viewers.secrets.send_dialog.expires_edit.text.trim();
                        if let Some(h) = parse_hours_hint(txt) {
                            s.viewers.secrets.send_dialog.expires_hours = h;
                        }
                    }),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text("Delete after")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/send-dialog/delete-after",
                        &d.delete_after_edit,
                        InputProps::default()
                            .placeholder("7d")
                            .disabled(d.busy),
                    )
                    .h(30.0)
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.delete_after_edit),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text("Max views")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/send-dialog/max-views",
                        max_ref,
                        InputProps::default()
                            .placeholder("Unlimited")
                            .disabled(d.busy),
                    )
                    .h(30.0)
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.max_opens_edit)
                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                        let parsed = s
                            .viewers
                            .secrets
                            .send_dialog
                            .max_opens_edit
                            .text
                            .trim()
                            .parse::<u32>()
                            .ok()
                            .filter(|&n| n > 0);
                        s.viewers.secrets.send_dialog.max_views = parsed;
                    }),
                ),
        );

    body = body.child(col().w_full().gap(6.0).child(preset_row).child(three_col));

    // Password protection mode
    let pw_modes = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(5.0)
        .child(pw_chip(t, "none", "No password", d.pw_mode == PasswordMode::None, d.busy, PasswordMode::None))
        .child(pw_chip(t, "direct", "Password", d.pw_mode == PasswordMode::Direct, d.busy, PasswordMode::Direct))
        .child(pw_chip(t, "secret", "From vault secret", d.pw_mode == PasswordMode::Secret, d.busy, PasswordMode::Secret))
        .child(pw_chip(t, "card", "Type on card", d.pw_mode == PasswordMode::Card, d.busy, PasswordMode::Card));

    let mut pw_section = col()
        .w_full()
        .gap(6.0)
        .child(
            text("Access password")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(pw_modes);

    match d.pw_mode {
        PasswordMode::Direct => {
            let pw_fallback = TextEdit::new(&d.password);
            let pw_ref = if d.password_edit.text.is_empty() && !d.password.is_empty() {
                &pw_fallback
            } else {
                &d.password_edit
            };
            pw_section = pw_section.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(
                        input_with(
                            cx,
                            "secrets/send-dialog/password-direct",
                            pw_ref,
                            InputProps::default()
                                .placeholder("Optional access password")
                                .secure(!d.show_password)
                                .disabled(d.busy),
                        )
                        .h(30.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.password_edit)
                        .on_input_change(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.send_dialog.password =
                                s.viewers.secrets.send_dialog.password_edit.text.clone();
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            if d.show_password {
                                icons::eye_off(13.0, t.fg_secondary)
                            } else {
                                icons::eye(13.0, t.fg_secondary)
                            },
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::IconSm)
                                .key("secrets/send-dialog/pw-eye")
                                .disabled(d.busy)
                                .a11y_label(if d.show_password {
                                    "Hide password"
                                } else {
                                    "Show password"
                                }),
                        )
                        .press_on_return()
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.send_dialog.show_password =
                                !s.viewers.secrets.send_dialog.show_password;
                        }),
                    ),
            );
        }
        PasswordMode::Secret => {
            pw_section = pw_section.child(
                input_with(
                    cx,
                    "secrets/send-dialog/password-from",
                    &d.pw_from_edit,
                    InputProps::default()
                        .placeholder("Vault secret name (e.g. send_passphrase)")
                        .disabled(d.busy),
                )
                .h(30.0)
                .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.pw_from_edit),
            );
        }
        PasswordMode::Card => {
            pw_section = pw_section.child(
                text("A secure prompt card will ask for the password when the Send is created.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        PasswordMode::None => {}
    }
    body = body.child(pw_section);

    // Hide email + Private notes
    body = body.child(
        row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(
                switch_with(
                    cx,
                    "secrets/send-dialog/hide-email",
                    d.hide_email,
                    SwitchProps::default()
                        .size(SwitchSize::Sm)
                        .disabled(d.busy)
                        .a11y_label("Hide my email"),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.send_dialog.hide_email =
                        !s.viewers.secrets.send_dialog.hide_email;
                }),
            )
            .child(
                text("Hide my email from recipient")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary),
            ),
    );

    body = body.child(
        input_with(
            cx,
            "secrets/send-dialog/notes",
            &d.notes_edit,
            InputProps::default()
                .placeholder("Private notes (visible only to you, optional)")
                .disabled(d.busy),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.send_dialog.notes_edit),
    );

    // Error banner (with Bitwarden Premium refusal fallback button)
    if let Some(err) = &d.error {
        let mut err_col = col()
            .w_full()
            .gap(6.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.danger_bg)
            .border(1.0, t.danger_border)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::alert_triangle(13.0, t.danger).shrink_by(0.0))
                    .child(
                        text(err.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.danger)
                            .wrap(),
                    ),
            );
        if d.mode == SendMode::Text && d.send_as_file && is_premium_refusal(err) {
            err_col = err_col.child(
                button_with(
                    cx,
                    "Send as text instead",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key("secrets/send-dialog/retry-text"),
                )
                .press_on_return()
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    submit_send(s, true);
                }),
            );
        }
        body = body.child(err_col);
    }

    // Active Sends list (with Copy link & Revoke)
    let active_sends: Vec<&SendRecord> = s
        .viewers
        .secrets
        .sends
        .iter()
        .filter(|r| {
            r.status == SendStatus::Active
                && d.secret_key
                    .as_deref()
                    .map(|k| r.source_ref == k || r.source_ref.ends_with(k) || r.name == label)
                    .unwrap_or(true)
        })
        .take(5)
        .collect();

    if !active_sends.is_empty() {
        let mut sends_box = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .pt(4.0)
            .child(
                text(format!("Active Sends ({})", active_sends.len()))
                    .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                    .color(t.fg_tertiary),
            );

        let now = now_ms() as i64;
        for rec in active_sends {
            let rid = rec.id.clone();
            let rid_rev = rec.id.clone();
            let fb_key = format!("send-row:{}", rec.id);
            let copied = is_copied(&fb_key);
            let revoking = d.revoking_id.as_deref() == Some(rec.id.as_str());
            let opens = match rec.max_access {
                Some(max) => format!("{} / {} views", rec.access_count, max),
                None => format!("{} views", rec.access_count),
            };
            let exp_txt = rec
                .expiration_ms
                .map(|ms| format!(" · {}", short_countdown(ms - now)))
                .unwrap_or_default();

            sends_box = sends_box.child(
                row()
                    .key(format!("secrets/send-dialog/active/{}", rec.id))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.bg_page)
                    .border(1.0, t.border_subtle)
                    .child(
                        col()
                            .min_w(0.0)
                            .grow(1.0)
                            .gap(1.0)
                            .child(
                                text(rec.name.clone())
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_primary)
                                    .truncate(),
                            )
                            .child(
                                text(format!("{opens}{exp_txt}"))
                                    .font(text_px(10.5, 14.0, weight::NORMAL))
                                    .color(t.fg_tertiary)
                                    .truncate(),
                            ),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(4.0)
                            .shrink_by(0.0)
                            .child(
                                button_with(
                                    cx,
                                    ButtonContent::IconText {
                                        icon: if copied {
                                            icons::check(11.0, t.success)
                                        } else {
                                            icons::copy(11.0, t.fg_secondary)
                                        },
                                        text: if copied {
                                            "Copied".to_owned()
                                        } else {
                                            "Copy".to_owned()
                                        },
                                    },
                                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                        .key(format!("secrets/send-dialog/active-copy/{}", rec.id))
                                        .has_svg(true),
                                )
                                .press_on_return()
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    copy_send_link(s, rid.clone(), Some(fb_key.clone()));
                                }),
                            )
                            .child(
                                button_with(
                                    cx,
                                    if revoking { "Revoking…" } else { "Revoke" },
                                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                                        .key(format!(
                                            "secrets/send-dialog/active-revoke/{}",
                                            rec.id
                                        ))
                                        .disabled(revoking),
                                )
                                .press_on_return()
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    revoke_send_inline(s, rid_rev.clone());
                                }),
                            ),
                    ),
            );
        }
        body = body.child(sends_box);
    }

    // Footer
    let can_submit = !d.busy
        && active_conn.is_some()
        && (if effective_mode == SendMode::File {
            effective_file_path.is_some()
        } else {
            !d.source_ref.is_empty() || d.secret_key.is_some()
        });

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("secrets/send-dialog/cancel")
            .disabled(d.busy),
    )
    .press_on_return()
    .on_press(|s: &mut State, _tx: &mut Tx| {
        if !s.viewers.secrets.send_dialog.busy {
            close_and_zero(s);
        }
    });

    let submit_content = if d.busy {
        ButtonContent::IconText {
            icon: icons::loader_2(13.0, t.primary_foreground)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            text: "Creating Send…".to_owned(),
        }
    } else {
        ButtonContent::IconText {
            icon: icons::send(12.0, t.primary_foreground),
            text: "Create Send".to_owned(),
        }
    };

    let mut submit_btn = button_with(
        cx,
        submit_content,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("secrets/send-dialog/submit")
            .disabled(!can_submit)
            .has_svg(true)
            .default_button(true),
    )
    .press_on_return();

    if can_submit {
        submit_btn = submit_btn.on_press(|s: &mut State, _tx: &mut Tx| {
            submit_send(s, false);
        });
    }

    let footer = row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .pt(4.0)
        .child(spacer())
        .child(cancel_btn)
        .child(submit_btn);

    col()
        .key("secrets/send-dialog/form")
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .child(header)
        .child(body)
        .child(footer)
}

fn mode_pill(
    t: &Tok,
    key: &str,
    icon: El,
    label: &str,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut b = row()
        .key(key.to_owned())
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(10.0)
        .radius(radius::SM)
        .fill(if active { t.layer_2 } else { t.bg_page })
        .border(1.0, if active { t.fg_accent } else { t.border })
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(icon.shrink_by(0.0))
        .child(
            text(label.to_owned())
                .font(text_xs(if active {
                    weight::SEMIBOLD
                } else {
                    weight::MEDIUM
                }))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        );
    if disabled {
        b.disabled(true).opacity(0.55)
    } else {
        b.hover(t.layer_2.alpha(0.6))
            .press_on_return()
            .on_press(on_press)
    }
}

fn expiry_preset_chip(
    t: &Tok,
    label: &'static str,
    hours: u32,
    active: bool,
    disabled: bool,
) -> El {
    let mut chip = row()
        .key(format!("secrets/send-dialog/exp/{label}"))
        .items_center()
        .justify_center()
        .h(22.0)
        .px(8.0)
        .radius(radius::FULL)
        .fill(if active { t.layer_2 } else { t.bg_page })
        .border(1.0, if active { t.fg_accent } else { t.border })
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text(label)
                .font(text_px(
                    11.0,
                    14.0,
                    if active {
                        weight::SEMIBOLD
                    } else {
                        weight::MEDIUM
                    },
                ))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        );
    if disabled {
        chip.disabled(true).opacity(0.55)
    } else {
        chip.hover(t.layer_2.alpha(0.6))
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let d = &mut s.viewers.secrets.send_dialog;
                d.expires_hours = hours;
                d.expires_edit.replace_text(label);
            })
    }
}

fn pw_chip(
    t: &Tok,
    id: &str,
    label: &str,
    active: bool,
    disabled: bool,
    target: PasswordMode,
) -> El {
    let mut chip = row()
        .key(format!("secrets/send-dialog/pw/{id}"))
        .items_center()
        .justify_center()
        .h(24.0)
        .px(8.0)
        .radius(radius::SM)
        .fill(if active { t.layer_2 } else { t.bg_page })
        .border(1.0, if active { t.fg_accent } else { t.border })
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text(label.to_owned())
                .font(text_px(
                    11.0,
                    14.0,
                    if active {
                        weight::MEDIUM
                    } else {
                        weight::NORMAL
                    },
                ))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_secondary
                }),
        );
    if disabled {
        chip.disabled(true).opacity(0.55)
    } else {
        chip.hover(t.layer_2.alpha(0.6))
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let d = &mut s.viewers.secrets.send_dialog;
                d.pw_mode = target;
                d.error = None;
            })
    }
}

fn parse_hours_hint(s: &str) -> Option<u32> {
    if let Some(num) = s.strip_suffix('h') {
        num.parse::<u32>().ok()
    } else if let Some(num) = s.strip_suffix('d') {
        num.parse::<u32>().ok().map(|d| d.saturating_mul(24))
    } else {
        None
    }
}

fn short_countdown(delta_ms: i64) -> String {
    if delta_ms <= 0 {
        return "expired".to_owned();
    }
    let mins = delta_ms / 60_000;
    let hours = mins / 60;
    let days = hours / 24;
    if days >= 1 {
        format!("{days}d left")
    } else if hours >= 1 {
        format!("{hours}h left")
    } else {
        format!("{}m left", mins.max(1))
    }
}

trait StrExt {
    fn if_empty_use<'a>(&'a self, fallback: &'a str) -> &'a str;
}

impl StrExt for str {
    fn if_empty_use<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.is_empty() { fallback } else { self }
    }
}
