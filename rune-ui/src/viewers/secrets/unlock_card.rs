//! Vault unlock card, Bitwarden connection unlock/login cards, and password unlock modal sheet.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/library/secrets/UnlockCard.tsx` (`UnlockCard`, `UnlockRequestCard`, `LoginCard`)
//! - `crates/desktop/ui/src/components/vault/PasswordUnlockSheet.tsx`
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::rpc::RpcError;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::input::{InputProps, input_with};
use crate::ui::select::{SelectOption, select};
use crate::wire::methods;
use crate::wire::types::{BwLogin, LoginForm, LoginStep, UnlockRequestView};

use super::add_connection::{AddStage, SsoPhase};
use super::password_form::password_input;
use super::unseal;

/// Shared SSO disclaimer matching `SSO_HINT` in `UnlockCard.tsx` and `AddConnection.tsx`.
pub const SSO_HINT: &str =
    "SSO signs in to Bitwarden; the master password still unlocks the vault on the next card.";

/// Segmented toggle button helper matching `ToggleGroup` in `UnlockCard.tsx` / `AddConnection.tsx`.
pub fn segmented_toggle(
    cx: &Cx<State>,
    key_prefix: &str,
    options: &[(&str, &str)],
    active: &str,
    disabled: bool,
    on_select: impl Fn(&mut State, &str, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    let mut strip = row()
        .w_fit()
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(t.radius_md)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle);

    for (val, lbl) in options {
        let is_active = *val == active;
        let val_owned = (*val).to_owned();
        let cb = on_select.clone();
        let variant = if is_active {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        };
        let mut btn = button_with(
            cx,
            *lbl,
            ButtonProps::new(variant, ButtonSize::Sm)
                .key(format!("{key_prefix}/{val}"))
                .disabled(disabled),
        );
        if is_active {
            btn = btn.fill(t.bg_layer_1).border(1.0, t.border_default);
        }
        btn = btn.on_press(move |s: &mut State, tx: &mut Tx| {
            cb(s, &val_owned, tx);
        });
        strip = strip.child(btn);
    }

    strip
}

/// Frozen seam signature: renders the local vault master-password / device unlock card
/// (used when the vault is sealed).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let status = s.viewers.secrets.vault_status.as_ref();
    let machine_name = status
        .and_then(|v| v.name.as_deref())
        .unwrap_or("Secrets vault");
    let asking = status.map(|v| v.asking.as_slice()).unwrap_or(&[]);
    let password_set = status.map(|v| v.password_set).unwrap_or(true);
    let vault_err = status.and_then(|v| v.error.as_deref());
    let has_device_method = status.is_some_and(|v| {
        v.methods
            .iter()
            .any(|m| m.kind == crate::wire::types::SecretsKind::Device)
    });

    let busy = s.viewers.secrets.password_busy;
    let pw_err = s.viewers.secrets.password_error.as_deref();
    let edit = &s.viewers.secrets.add_conn.ui.vault_unlock_edit;
    let can_submit = !busy && !edit.text.is_empty();

    let subtitle = if !asking.is_empty() {
        format!(
            "Waiting for approval from {} — or enter the master password.",
            asking.join(", ")
        )
    } else if has_device_method {
        "Waiting for a paired device to unlock, or enter the master password.".to_owned()
    } else {
        "The vault is sealed. Enter the master password to unlock it.".to_owned()
    };

    let header = row()
        .w_full()
        .items_start()
        .gap(sp(2.5))
        .child(el().pt(2.0).child(icons::lock(18.0, t.fg_secondary)))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(
                    text(format!("Unlock {machine_name}"))
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(subtitle)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );

    let mut card = col()
        .key("secrets/vault-unlock-card")
        .w_full()
        .max_w(420.0)
        .gap(sp(3.0))
        .padding(sp(5.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(header);

    if let Some(reason) = vault_err {
        card = card.child(
            row()
                .w_full()
                .items_start()
                .gap(sp(2.0))
                .padding(sp(2.5))
                .radius(t.radius_md)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .child(el().pt(1.0).child(icons::triangle_alert(14.0, t.danger)))
                .child(
                    text(reason.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if !asking.is_empty() {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(sp(2.0))
                .px(sp(3.0))
                .py(sp(2.0))
                .radius(t.radius_md)
                .fill(t.info_bg)
                .border(1.0, t.info_border)
                .child(
                    row()
                        .items_center()
                        .gap(sp(2.0))
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::lock_keyhole_open(14.0, t.info))
                        .child(
                            text(format!("Asking {}", asking.join(", ")))
                                .font(text_xs(weight::MEDIUM))
                                .color(t.info)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Check now",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key("secrets/vault-unlock-card/check-device"),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        unseal::refresh_vault_status(s, None);
                        tx.instant();
                    }),
                ),
        );
    }

    if password_set {
        let do_unlock = |s: &mut State, tx: &mut Tx| {
            submit_local_vault_unseal(s, None, tx);
        };
        card = card
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text("Master password")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(password_input(
                        cx,
                        "secrets/vault-unlock-card/password",
                        edit,
                        "Enter master password",
                        busy,
                        pw_err.is_some(),
                        true,
                        |s: &mut State| &mut s.viewers.secrets.add_conn.ui.vault_unlock_edit,
                        Some(do_unlock),
                        Some(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.password_error = None;
                            s.viewers.secrets.password_draft =
                                s.viewers.secrets.add_conn.ui.vault_unlock_edit.text.clone();
                        }),
                    )),
            )
            .child(
                text("The master password is never stored.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            );

        if let Some(err) = pw_err {
            card = card.child(
                text(err.to_owned())
                    .font(text_xs(weight::NORMAL))
                    .color(t.danger)
                    .w_full()
                    .wrap(),
            );
        }

        let btn_label = if busy { "Unlocking…" } else { "Unlock" };
        card = card.child(
            row().w_full().items_center().gap(sp(2.0)).child(
                button_with(
                    cx,
                    btn_label,
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key("secrets/vault-unlock-card/submit")
                        .disabled(!can_submit),
                )
                .on_press(do_unlock),
            ),
        );
    } else if has_device_method {
        card = card.child(
            row().w_full().items_center().gap(sp(2.0)).child(
                button_with(
                    cx,
                    "Refresh status",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("secrets/vault-unlock-card/refresh"),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    unseal::refresh_vault_status(s, None);
                    tx.instant();
                }),
            ),
        );
    }

    card
}

/// Renders the `PasswordUnlockSheet` modal dialog (`components/vault/PasswordUnlockSheet.tsx`),
/// controlled by `s.viewers.secrets.password_unlock_open`.
pub fn view_password_unlock_sheet(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let open = s.viewers.secrets.password_unlock_open;
    let engine = s.viewers.secrets.add_conn.ui.vault_unlock_engine.clone();
    let machine_name = if s.viewers.secrets.add_conn.ui.vault_unlock_name.is_empty() {
        s.viewers
            .secrets
            .vault_status
            .as_ref()
            .and_then(|v| v.name.clone())
            .unwrap_or_else(|| "this machine".to_owned())
    } else {
        s.viewers.secrets.add_conn.ui.vault_unlock_name.clone()
    };

    let busy = s.viewers.secrets.password_busy;
    let err = s.viewers.secrets.password_error.as_deref();
    let edit = &s.viewers.secrets.add_conn.ui.vault_unlock_edit;
    let can_submit = !busy && !edit.text.is_empty();

    let engine_submit = engine.clone();
    let do_submit = move |s: &mut State, tx: &mut Tx| {
        submit_local_vault_unseal(s, engine_submit.clone(), tx);
    };

    let mut body = col()
        .w_full()
        .gap(sp(3.0))
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("secrets/pw-unlock-sheet/title"),
                format!("Unlock {machine_name}"),
            ),
            dialog_description(
                cx,
                Some("secrets/pw-unlock-sheet/desc"),
                format!("Enter the master password for {machine_name}'s vault."),
            ),
        ]))
        .child(password_input(
            cx,
            "secrets/pw-unlock-sheet/input",
            edit,
            "Master password",
            busy,
            err.is_some(),
            true,
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.vault_unlock_edit,
            Some(do_submit.clone()),
            Some(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.password_error = None;
            }),
        ));

    if let Some(err_msg) = err {
        body = body.child(
            text(err_msg.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let footer = dialog_footer(
        cx,
        vec![
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key("secrets/pw-unlock-sheet/cancel")
                    .disabled(busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                close_password_unlock_sheet(s);
            }),
            button_with(
                cx,
                if busy { "Unlocking…" } else { "Unlock" },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key("secrets/pw-unlock-sheet/submit")
                    .disabled(!can_submit),
            )
            .on_press(do_submit),
        ],
        DialogFooterProps::default(),
    );
    body = body.child(footer);

    dialog_with(
        cx,
        "secrets/pw-unlock-sheet",
        open,
        body,
        DialogProps::default()
            .max_width(400.0)
            .title_key("secrets/pw-unlock-sheet/title")
            .description_key("secrets/pw-unlock-sheet/desc")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                close_password_unlock_sheet(s);
            }),
    )
}

/// Open the `PasswordUnlockSheet` modal targeting either the local engine (`None`) or a peer.
pub fn open_password_unlock_sheet(s: &mut State, engine: Option<String>, name: String) {
    s.viewers.secrets.add_conn.ui.vault_unlock_engine = engine;
    s.viewers.secrets.add_conn.ui.vault_unlock_name = name;
    s.viewers.secrets.add_conn.ui.vault_unlock_edit.clear();
    s.viewers
        .secrets
        .add_conn
        .ui
        .vault_unlock_edit
        .set_revealed(false);
    s.viewers.secrets.password_draft.clear();
    s.viewers.secrets.password_error = None;
    s.viewers.secrets.password_busy = false;
    s.viewers.secrets.password_unlock_open = true;
}

pub fn close_password_unlock_sheet(s: &mut State) {
    s.viewers.secrets.password_unlock_open = false;
    s.viewers.secrets.password_busy = false;
    s.viewers.secrets.password_error = None;
    s.viewers.secrets.password_draft.clear();
    s.viewers.secrets.add_conn.ui.vault_unlock_edit.clear();
    s.viewers
        .secrets
        .add_conn
        .ui
        .vault_unlock_edit
        .set_revealed(false);
}

fn submit_local_vault_unseal(s: &mut State, engine: Option<String>, tx: &mut Tx) {
    if s.viewers.secrets.password_busy {
        return;
    }
    let pw = s.viewers.secrets.add_conn.ui.vault_unlock_edit.text.clone();
    if pw.is_empty() {
        return;
    }
    s.viewers.secrets.password_busy = true;
    s.viewers.secrets.password_error = None;

    let engine_cb = engine.clone();
    s.rpc
        .call::<methods::VaultUnseal>((engine, pw), move |s, res, tx| {
            s.viewers.secrets.password_busy = false;
            s.viewers.secrets.password_draft.clear();
            s.viewers.secrets.add_conn.ui.vault_unlock_edit.clear();
            s.viewers
                .secrets
                .add_conn
                .ui
                .vault_unlock_edit
                .set_revealed(false);

            match res {
                Ok(status) => {
                    s.viewers.secrets.password_error = None;
                    s.viewers.secrets.password_unlock_open = false;
                    let machine_label = status
                        .name
                        .clone()
                        .unwrap_or_else(|| "Vault".to_owned());
                    if let Some(ref eng) = engine_cb {
                        let slot = s
                            .viewers
                            .secrets
                            .add_conn
                            .ui
                            .remote_vault_statuses
                            .entry(eng.clone())
                            .or_default();
                        slot.status = Some(status);
                        slot.error = None;
                    } else {
                        let unsealed = status.state != "sealed";
                        s.viewers.secrets.vault_status = Some(status);
                        if unsealed
                            && unseal::visible_unseal_requests(s).is_empty()
                            && unseal::visible_unlock_requests(s).is_empty()
                        {
                            unseal::stop_poll(s, tx);
                        }
                        unseal::refresh_connections(s);
                        unseal::refresh_unlock_devices(s);
                    }
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("{machine_label} unlocked"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                    tx.instant();
                }
                Err(err) => {
                    s.viewers.secrets.password_error = Some(if unseal::is_wrong_password(&err) {
                        "Wrong password".to_owned()
                    } else {
                        err.message
                    });
                    tx.instant();
                }
            }
        });
    tx.instant();
}

/// Renders an external connection `UnlockCard` (`components/library/secrets/UnlockCard.tsx`).
///
/// Used both as the final stage of `AddConnection` (`in_add_modal = true`) and inline when
/// unlocking a locked Bitwarden connection from `ConnSettings`.
pub fn view_conn_unlock(
    s: &State,
    cx: &mut Cx<State>,
    conn: &str,
    account: &str,
    reason: Option<&str>,
    in_add_modal: bool,
) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let slot_key = format!("conn:{conn}");
    let default_edit = rune::TextEdit::default();
    let edit = ui.conn_unlock_edits.get(&slot_key).unwrap_or(&default_edit);
    let busy = ui.conn_unlock_busy.get(&slot_key).copied().unwrap_or(false);
    let err = ui.conn_unlock_err.get(&slot_key);
    let can_submit = !busy && !edit.text.is_empty();

    let key_base = format!("secrets/conn-unlock/{conn}");
    let slot_for_edit = slot_key.clone();
    let slot_for_change = slot_key.clone();
    let conn_submit = conn.to_owned();
    let slot_submit = slot_key.clone();
    let do_submit = move |s: &mut State, tx: &mut Tx| {
        submit_conn_unlock(s, conn_submit.clone(), slot_submit.clone(), in_add_modal, tx);
    };

    let mut card = col()
        .key(key_base.clone())
        .w_full()
        .max_w(448.0)
        .gap(sp(2.5))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(
                    text(format!("Unlock {conn}"))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(account.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );

    if let Some(r) = reason.filter(|r| !r.is_empty()) {
        card = card.child(
            text(r.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    card = card
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Master password")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(password_input(
                    cx,
                    format!("{key_base}/pw"),
                    edit,
                    "Master password",
                    busy,
                    err.is_some(),
                    true,
                    move |s: &mut State| {
                        s.viewers
                            .secrets
                            .add_conn
                            .ui
                            .conn_unlock_edits
                            .entry(slot_for_edit.clone())
                            .or_default()
                    },
                    Some(do_submit.clone()),
                    Some(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers
                            .secrets
                            .add_conn
                            .ui
                            .conn_unlock_err
                            .remove(&slot_for_change);
                    }),
                )),
        )
        .child(
            text("The master password is never stored.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );

    if let Some(err_msg) = err {
        card = card.child(
            text(err_msg.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let slot_cancel = slot_key;
    card.child(
        row()
            .w_full()
            .items_center()
            .gap(sp(2.0))
            .pt(sp(1.0))
            .child(
                button_with(
                    cx,
                    if busy { "Unlocking…" } else { "Unlock" },
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key(format!("{key_base}/submit"))
                        .disabled(!can_submit),
                )
                .on_press(do_submit),
            )
            .child(
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key(format!("{key_base}/cancel"))
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let Some(ed) = s
                        .viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_unlock_edits
                        .get_mut(&slot_cancel)
                    {
                        ed.clear();
                        ed.set_revealed(false);
                    }
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_unlock_err
                        .remove(&slot_cancel);
                    if in_add_modal {
                        super::add_connection::close_modal(s);
                    } else {
                        s.viewers.secrets.add_conn.ui.active_conn_action = None;
                    }
                }),
            ),
    )
}

fn submit_conn_unlock(
    s: &mut State,
    conn: String,
    slot_key: String,
    in_add_modal: bool,
    tx: &mut Tx,
) {
    if s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_busy
        .get(&slot_key)
        .copied()
        .unwrap_or(false)
    {
        return;
    }
    let pw = s
        .viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_edits
        .get(&slot_key)
        .map(|e| e.text.clone())
        .unwrap_or_default();
    if pw.is_empty() {
        return;
    }

    s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_busy
        .insert(slot_key.clone(), true);
    s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_err
        .remove(&slot_key);

    let conn_cb = conn.clone();
    let slot_cb = slot_key.clone();
    s.rpc
        .call::<methods::ConnectionUnlock>((conn, pw), move |s, res, tx| {
            s.viewers
                .secrets
                .add_conn
                .ui
                .conn_unlock_busy
                .remove(&slot_cb);
            if let Some(ed) = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_unlock_edits
                .get_mut(&slot_cb)
            {
                ed.clear();
                ed.set_revealed(false);
            }
            match res {
                Ok(info) => {
                    upsert_conn_info(s, info);
                    if in_add_modal {
                        super::add_connection::close_modal(s);
                    } else {
                        s.viewers.secrets.add_conn.ui.active_conn_action = None;
                    }
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Unlocked {conn_cb}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                    tx.instant();
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_unlock_err
                        .insert(slot_cb, err.message);
                    tx.instant();
                }
            }
        });
    tx.instant();
}

/// Renders one pending external `UnlockRequestView` card (`UnlockRequestCard` in `UnlockCard.tsx`).
pub fn view_unlock_request_card(s: &State, cx: &mut Cx<State>, req: &UnlockRequestView) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let slot_key = format!("req:{}", req.id);
    let default_edit = rune::TextEdit::default();
    let edit = ui.conn_unlock_edits.get(&slot_key).unwrap_or(&default_edit);
    let busy = ui.conn_unlock_busy.get(&slot_key).copied().unwrap_or(false);
    let err = ui.conn_unlock_err.get(&slot_key);
    let can_submit = !busy && !edit.text.is_empty();

    let key_base = format!("secrets/unlock-req/{}", req.id);
    let slot_edit = slot_key.clone();
    let slot_change = slot_key.clone();
    let req_id_sub = req.id.clone();
    let conn_sub = req.conn.clone();
    let slot_sub = slot_key.clone();

    let do_submit = move |s: &mut State, tx: &mut Tx| {
        submit_answer_unlock(s, req_id_sub.clone(), conn_sub.clone(), slot_sub.clone(), true, tx);
    };

    let req_id_cancel = req.id.clone();
    let conn_cancel = req.conn.clone();
    let slot_cancel = slot_key;

    let mut card = col()
        .key(key_base.clone())
        .w_full()
        .max_w(448.0)
        .gap(sp(2.5))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(
                    text(format!("Unlock {}", req.conn))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(req.account.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            text(req.reason.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Master password")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(password_input(
                    cx,
                    format!("{key_base}/pw"),
                    edit,
                    "Master password",
                    busy,
                    err.is_some(),
                    true,
                    move |s: &mut State| {
                        s.viewers
                            .secrets
                            .add_conn
                            .ui
                            .conn_unlock_edits
                            .entry(slot_edit.clone())
                            .or_default()
                    },
                    Some(do_submit.clone()),
                    Some(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers
                            .secrets
                            .add_conn
                            .ui
                            .conn_unlock_err
                            .remove(&slot_change);
                    }),
                )),
        )
        .child(
            text("The master password is never stored.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );

    if let Some(err_msg) = err {
        card = card.child(
            text(err_msg.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    card.child(
        row()
            .w_full()
            .items_center()
            .gap(sp(2.0))
            .pt(sp(1.0))
            .child(
                button_with(
                    cx,
                    if busy { "Unlocking…" } else { "Unlock" },
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key(format!("{key_base}/submit"))
                        .disabled(!can_submit),
                )
                .on_press(do_submit),
            )
            .child(
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key(format!("{key_base}/cancel"))
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    submit_answer_unlock(
                        s,
                        req_id_cancel.clone(),
                        conn_cancel.clone(),
                        slot_cancel.clone(),
                        false,
                        tx,
                    );
                }),
            ),
    )
}

fn submit_answer_unlock(
    s: &mut State,
    req_id: String,
    conn: String,
    slot_key: String,
    with_password: bool,
    tx: &mut Tx,
) {
    if s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_busy
        .get(&slot_key)
        .copied()
        .unwrap_or(false)
    {
        return;
    }
    let pw = if with_password {
        let p = s
            .viewers
            .secrets
            .add_conn
            .ui
            .conn_unlock_edits
            .get(&slot_key)
            .map(|e| e.text.clone())
            .unwrap_or_default();
        if p.is_empty() {
            return;
        }
        Some(p)
    } else {
        None
    };

    s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_busy
        .insert(slot_key.clone(), true);
    s.viewers
        .secrets
        .add_conn
        .ui
        .conn_unlock_err
        .remove(&slot_key);

    let id_cb = req_id.clone();
    let slot_cb = slot_key.clone();
    let conn_cb = conn;
    s.rpc
        .call::<methods::AnswerUnlock>((req_id, pw), move |s, res, tx| {
            s.viewers
                .secrets
                .add_conn
                .ui
                .conn_unlock_busy
                .remove(&slot_cb);
            if let Some(ed) = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_unlock_edits
                .get_mut(&slot_cb)
            {
                ed.clear();
                ed.set_revealed(false);
            }
            match res {
                Ok(_) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .unlock_req_answered
                        .insert(id_cb.clone(), true);
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .unlock_requests
                        .retain(|r| r.id != id_cb);
                    if with_password {
                        unseal::refresh_connections(s);
                        push_notice(
                            s,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: format!("Unlocked {conn_cb}"),
                                detail: None,
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                    }
                    tx.instant();
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_unlock_err
                        .insert(slot_cb, err.message);
                    tx.instant();
                }
            }
        });
    tx.instant();
}

/// Renders the multi-step Bitwarden `LoginCard` (`API key` / `Password` + 2FA + New-device OTP / `SSO`).
///
/// Ports `LoginCard` in `crates/desktop/ui/src/components/library/secrets/UnlockCard.tsx`.
pub fn view_login_card(
    s: &State,
    cx: &mut Cx<State>,
    conn: &str,
    email: &str,
    in_add_modal: bool,
) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let method = ui.login_method;
    let busy = ui.login_busy;
    let err = ui.login_error.as_deref();
    let key_base = format!("secrets/login-card/{conn}");

    let active_method_str = match method {
        BwLogin::ApiKey => "api_key",
        BwLogin::Password => "password",
        BwLogin::Sso => "sso",
    };

    let method_toggle = segmented_toggle(
        cx,
        &format!("{key_base}/method"),
        &[("api_key", "API key"), ("password", "Password"), ("sso", "SSO")],
        active_method_str,
        busy,
        |s: &mut State, v: &str, _tx: &mut Tx| {
            let ui = &mut s.viewers.secrets.add_conn.ui;
            ui.login_method = match v {
                "password" => BwLogin::Password,
                "sso" => BwLogin::Sso,
                _ => BwLogin::ApiKey,
            };
            ui.login_error = None;
            ui.login_two_factor_providers.clear();
            ui.login_need_new_device_otp = false;
            ui.login_sso_phase = SsoPhase::Idle;
        },
    );

    let mut card = col()
        .key(key_base.clone())
        .w_full()
        .max_w(448.0)
        .gap(sp(3.0))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            text(format!("Log in to {conn}"))
                .font(text_sm(weight::MEDIUM))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        )
        .child(method_toggle);

    let conn_owned = conn.to_owned();
    let email_owned = email.to_owned();

    match method {
        BwLogin::ApiKey => {
            let c1 = conn_owned.clone();
            let e1 = email_owned.clone();
            let do_submit = move |s: &mut State, tx: &mut Tx| {
                submit_login(s, c1.clone(), e1.clone(), in_add_modal, tx);
            };
            let can_submit = !busy
                && !ui.login_client_id_edit.text.trim().is_empty()
                && !ui.login_client_secret_edit.text.is_empty();

            card = card
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Client ID")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(
                            input_with(
                                cx,
                                format!("{key_base}/client-id"),
                                &ui.login_client_id_edit,
                                InputProps::default()
                                    .placeholder("user.…")
                                    .disabled(busy)
                                    .autofocus(true),
                            )
                            .on_edit(|s: &mut State| {
                                &mut s.viewers.secrets.add_conn.ui.login_client_id_edit
                            })
                            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.login_error = None;
                            }),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Client secret")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(password_input(
                            cx,
                            format!("{key_base}/client-secret"),
                            &ui.login_client_secret_edit,
                            "Client secret",
                            busy,
                            false,
                            false,
                            |s: &mut State| {
                                &mut s.viewers.secrets.add_conn.ui.login_client_secret_edit
                            },
                            Some(do_submit.clone()),
                            Some(|s: &mut State, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.login_error = None;
                            }),
                        )),
                );

            if let Some(err_msg) = err {
                card = card.child(
                    text(err_msg.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }

            card = card.child(login_action_row(
                cx,
                &key_base,
                if busy { "Logging in…" } else { "Log in" },
                can_submit,
                busy,
                in_add_modal,
                do_submit,
            ));
        }

        BwLogin::Password => {
            let c1 = conn_owned.clone();
            let e1 = email_owned.clone();
            let do_submit = move |s: &mut State, tx: &mut Tx| {
                submit_login(s, c1.clone(), e1.clone(), in_add_modal, tx);
            };
            let need_tf = !ui.login_two_factor_providers.is_empty();
            let need_otp = ui.login_need_new_device_otp;
            let can_submit = !busy
                && !ui.login_email_edit.text.trim().is_empty()
                && !ui.login_pw_edit.text.is_empty()
                && (!need_tf || !ui.login_two_factor_code_edit.text.trim().is_empty())
                && (!need_otp || !ui.login_otp_edit.text.trim().is_empty());

            card = card
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Email")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(
                            input_with(
                                cx,
                                format!("{key_base}/email"),
                                &ui.login_email_edit,
                                InputProps::default()
                                    .placeholder("me@example.com")
                                    .disabled(busy),
                            )
                            .on_edit(|s: &mut State| {
                                &mut s.viewers.secrets.add_conn.ui.login_email_edit
                            })
                            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.login_error = None;
                            }),
                        ),
                )
                .child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("Master password")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(password_input(
                            cx,
                            format!("{key_base}/pw"),
                            &ui.login_pw_edit,
                            "Master password",
                            busy,
                            false,
                            true,
                            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.login_pw_edit,
                            Some(do_submit.clone()),
                            Some(|s: &mut State, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.login_error = None;
                            }),
                        )),
                );

            if need_tf {
                let opts: Vec<SelectOption> = ui
                    .login_two_factor_providers
                    .iter()
                    .map(|p| SelectOption::new(p.clone(), two_factor_label(p)))
                    .collect();
                let current_prov = if ui.login_two_factor_provider.is_empty() {
                    ui.login_two_factor_providers.first().map(String::as_str)
                } else {
                    Some(ui.login_two_factor_provider.as_str())
                };
                card = card
                    .child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("Second factor")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(select(
                                s,
                                cx,
                                format!("{key_base}/2fa-provider"),
                                current_prov,
                                opts,
                                |s: &mut State, val: String, _tx: &mut Tx| {
                                    s.viewers.secrets.add_conn.ui.login_two_factor_provider = val;
                                },
                            )),
                    )
                    .child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("Verification code")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                input_with(
                                    cx,
                                    format!("{key_base}/2fa-code"),
                                    &ui.login_two_factor_code_edit,
                                    InputProps::default()
                                        .placeholder("6-digit code")
                                        .disabled(busy)
                                        .autofocus(true),
                                )
                                .on_edit(|s: &mut State| {
                                    &mut s.viewers.secrets.add_conn.ui.login_two_factor_code_edit
                                })
                                .on_submit(do_submit.clone()),
                            ),
                    );
            }

            if need_otp {
                card = card.child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            text("New-device verification code (check your email)")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        )
                        .child(
                            input_with(
                                cx,
                                format!("{key_base}/otp"),
                                &ui.login_otp_edit,
                                InputProps::default()
                                    .placeholder("Code from email")
                                    .disabled(busy)
                                    .autofocus(true),
                            )
                            .on_edit(|s: &mut State| {
                                &mut s.viewers.secrets.add_conn.ui.login_otp_edit
                            })
                            .on_submit(do_submit.clone()),
                        ),
                );
            }

            if let Some(err_msg) = err {
                card = card.child(
                    text(err_msg.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }

            let submit_lbl = if busy {
                "Logging in…"
            } else if need_tf || need_otp {
                "Verify"
            } else {
                "Log in"
            };
            card = card.child(login_action_row(
                cx,
                &key_base,
                submit_lbl,
                can_submit,
                busy,
                in_add_modal,
                do_submit,
            ));
        }

        BwLogin::Sso => {
            card = card.child(
                text(SSO_HINT)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            );

            match &ui.login_sso_phase {
                SsoPhase::Idle => {
                    let conn_begin = conn_owned.clone();
                    let do_begin = move |s: &mut State, tx: &mut Tx| {
                        begin_sso_login(s, conn_begin.clone(), tx);
                    };
                    card = card.child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("Organisation SSO identifier")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                input_with(
                                    cx,
                                    format!("{key_base}/sso-org"),
                                    &ui.login_org_id_edit,
                                    InputProps::default()
                                        .placeholder("acme")
                                        .disabled(busy),
                                )
                                .on_edit(|s: &mut State| {
                                    &mut s.viewers.secrets.add_conn.ui.login_org_id_edit
                                })
                                .on_submit(do_begin.clone()),
                            ),
                    );
                    if let Some(err_msg) = err {
                        card = card.child(
                            text(err_msg.to_owned())
                                .font(text_xs(weight::NORMAL))
                                .color(t.danger)
                                .w_full()
                                .wrap(),
                        );
                    }
                    card = card.child(login_action_row(
                        cx,
                        &key_base,
                        "Open browser to sign in",
                        !busy,
                        busy,
                        in_add_modal,
                        do_begin,
                    ));
                }

                SsoPhase::Opening => {
                    card = card.child(
                        text("Opening browser for SSO sign-in…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary),
                    );
                }

                SsoPhase::Waiting {
                    state: sso_state,
                    authorize_url,
                    redirect_port,
                } => {
                    let url_reopen = authorize_url.clone();
                    let conn_comp = conn_owned.clone();
                    let email_comp = email_owned.clone();
                    let state_comp = sso_state.clone();
                    let can_complete = !busy && !ui.login_sso_callback_edit.text.trim().is_empty();
                    let do_complete = move |s: &mut State, tx: &mut Tx| {
                        complete_sso_login(
                            s,
                            conn_comp.clone(),
                            email_comp.clone(),
                            state_comp.clone(),
                            None,
                            in_add_modal,
                            tx,
                        );
                    };

                    card = card
                        .child(
                            text(format!(
                                "Waiting for browser sign-in (redirect port {redirect_port}). Complete sign-in in your browser, or paste the authorization code below."
                            ))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .w_full()
                            .wrap(),
                        )
                        .child(
                            col()
                                .w_full()
                                .gap(4.0)
                                .child(
                                    text("Authorization code")
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.fg_secondary),
                                )
                                .child(
                                    input_with(
                                        cx,
                                        format!("{key_base}/sso-code"),
                                        &ui.login_sso_callback_edit,
                                        InputProps::default()
                                            .placeholder("Paste code or callback URL")
                                            .disabled(busy),
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s
                                            .viewers
                                            .secrets
                                            .add_conn
                                            .ui
                                            .login_sso_callback_edit
                                    })
                                    .on_submit(do_complete.clone()),
                                ),
                        );

                    if let Some(err_msg) = err {
                        card = card.child(
                            text(err_msg.to_owned())
                                .font(text_xs(weight::NORMAL))
                                .color(t.danger)
                                .w_full()
                                .wrap(),
                        );
                    }

                    card = card.child(
                        row()
                            .w_full()
                            .items_center()
                            .gap(sp(2.0))
                            .child(
                                button_with(
                                    cx,
                                    "Complete sign-in",
                                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                                        .key(format!("{key_base}/sso-complete"))
                                        .disabled(!can_complete),
                                )
                                .on_press(do_complete),
                            )
                            .child(
                                button_with(
                                    cx,
                                    "Open browser",
                                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                        .key(format!("{key_base}/sso-reopen"))
                                        .disabled(busy),
                                )
                                .on_press(move |_s: &mut State, tx: &mut Tx| {
                                    let _ = tx.open_url_redacted(&url_reopen);
                                }),
                            )
                            .child(
                                button_with(
                                    cx,
                                    "Cancel",
                                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                                        .key(format!("{key_base}/sso-cancel")),
                                )
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    reset_login_state(s);
                                    if in_add_modal {
                                        super::add_connection::close_modal(s);
                                    } else {
                                        s.viewers.secrets.add_conn.ui.active_conn_action = None;
                                    }
                                }),
                            ),
                    );
                }

                SsoPhase::Completing => {
                    card = card.child(
                        text("Completing SSO sign-in…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary),
                    );
                }

                SsoPhase::NeedTwoFactor {
                    state: sso_state,
                    code: sso_code,
                    providers,
                } => {
                    let opts: Vec<SelectOption> = providers
                        .iter()
                        .map(|p| SelectOption::new(p.clone(), two_factor_label(p)))
                        .collect();
                    let current_prov = if ui.login_two_factor_provider.is_empty() {
                        providers.first().map(String::as_str)
                    } else {
                        Some(ui.login_two_factor_provider.as_str())
                    };
                    let conn_c = conn_owned.clone();
                    let email_c = email_owned.clone();
                    let state_c = sso_state.clone();
                    let code_c = sso_code.clone();
                    let prov_fallback = providers.first().cloned().unwrap_or_default();
                    let can_verify = !busy && !ui.login_two_factor_code_edit.text.trim().is_empty();
                    let do_verify = move |s: &mut State, tx: &mut Tx| {
                        let prov = if s.viewers.secrets.add_conn.ui.login_two_factor_provider.is_empty() {
                            prov_fallback.clone()
                        } else {
                            s.viewers.secrets.add_conn.ui.login_two_factor_provider.clone()
                        };
                        let tf_code = s
                            .viewers
                            .secrets
                            .add_conn
                            .ui
                            .login_two_factor_code_edit
                            .text
                            .trim()
                            .to_owned();
                        complete_sso_login_with_code(
                            s,
                            conn_c.clone(),
                            email_c.clone(),
                            code_c.clone(),
                            state_c.clone(),
                            Some((prov, tf_code)),
                            in_add_modal,
                            tx,
                        );
                    };

                    card = card
                        .child(
                            col()
                                .w_full()
                                .gap(4.0)
                                .child(
                                    text("Second factor")
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.fg_secondary),
                                )
                                .child(select(
                                    s,
                                    cx,
                                    format!("{key_base}/sso-2fa-provider"),
                                    current_prov,
                                    opts,
                                    |s: &mut State, val: String, _tx: &mut Tx| {
                                        s.viewers.secrets.add_conn.ui.login_two_factor_provider = val;
                                    },
                                )),
                        )
                        .child(
                            col()
                                .w_full()
                                .gap(4.0)
                                .child(
                                    text("Verification code")
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.fg_secondary),
                                )
                                .child(
                                    input_with(
                                        cx,
                                        format!("{key_base}/sso-2fa-code"),
                                        &ui.login_two_factor_code_edit,
                                        InputProps::default()
                                            .placeholder("6-digit code")
                                            .disabled(busy)
                                            .autofocus(true),
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s
                                            .viewers
                                            .secrets
                                            .add_conn
                                            .ui
                                            .login_two_factor_code_edit
                                    })
                                    .on_submit(do_verify.clone()),
                                ),
                        );

                    if let Some(err_msg) = err {
                        card = card.child(
                            text(err_msg.to_owned())
                                .font(text_xs(weight::NORMAL))
                                .color(t.danger)
                                .w_full()
                                .wrap(),
                        );
                    }

                    card = card.child(login_action_row(
                        cx,
                        &key_base,
                        if busy { "Verifying…" } else { "Verify" },
                        can_verify,
                        busy,
                        in_add_modal,
                        do_verify,
                    ));
                }
            }
        }
    }

    card
}

fn login_action_row(
    cx: &Cx<State>,
    key_base: &str,
    submit_label: &str,
    can_submit: bool,
    busy: bool,
    in_add_modal: bool,
    on_submit: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    row()
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .pt(sp(1.0))
        .child(
            button_with(
                cx,
                submit_label,
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("{key_base}/submit"))
                    .disabled(!can_submit),
            )
            .on_press(on_submit),
        )
        .child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("{key_base}/cancel"))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                reset_login_state(s);
                if in_add_modal {
                    super::add_connection::close_modal(s);
                } else {
                    s.viewers.secrets.add_conn.ui.active_conn_action = None;
                }
            }),
        )
}

fn two_factor_label(provider: &str) -> String {
    match provider {
        "authenticator" => "Authenticator app".to_owned(),
        "email" => "Email".to_owned(),
        "yubikey" => "YubiKey".to_owned(),
        other => other.to_owned(),
    }
}

/// Seed `LoginCard` fields when entering the login step.
pub fn init_login_card(s: &mut State, email: &str, method: BwLogin, org_identifier: &str) {
    reset_login_state(s);
    let ui = &mut s.viewers.secrets.add_conn.ui;
    ui.login_method = method;
    ui.login_email_edit.replace_text(email);
    ui.login_org_id_edit.replace_text(org_identifier);
}

/// Zeroize and reset all `LoginCard` transient fields.
pub fn reset_login_state(s: &mut State) {
    let ui = &mut s.viewers.secrets.add_conn.ui;
    ui.login_client_id_edit.clear();
    ui.login_client_secret_edit.clear();
    ui.login_client_secret_edit.set_revealed(false);
    ui.login_pw_edit.clear();
    ui.login_pw_edit.set_revealed(false);
    ui.login_two_factor_providers.clear();
    ui.login_two_factor_provider.clear();
    ui.login_two_factor_code_edit.clear();
    ui.login_need_new_device_otp = false;
    ui.login_otp_edit.clear();
    ui.login_sso_phase = SsoPhase::Idle;
    ui.login_sso_callback_edit.clear();
    ui.login_busy = false;
    ui.login_error = None;
}

fn submit_login(s: &mut State, conn: String, email: String, in_add_modal: bool, tx: &mut Tx) {
    let ui = &s.viewers.secrets.add_conn.ui;
    if ui.login_busy {
        return;
    }

    let form = match ui.login_method {
        BwLogin::ApiKey => {
            let cid = ui.login_client_id_edit.text.trim().to_owned();
            let csec = ui.login_client_secret_edit.text.clone();
            if cid.is_empty() || csec.is_empty() {
                return;
            }
            LoginForm::ApiKey {
                client_id: cid,
                client_secret: csec,
            }
        }
        BwLogin::Password => {
            let em = ui.login_email_edit.text.trim().to_owned();
            let pw = ui.login_pw_edit.text.clone();
            if em.is_empty() || pw.is_empty() {
                return;
            }
            let two_factor = if !ui.login_two_factor_providers.is_empty() {
                let prov = if ui.login_two_factor_provider.is_empty() {
                    ui.login_two_factor_providers
                        .first()
                        .cloned()
                        .unwrap_or_default()
                } else {
                    ui.login_two_factor_provider.clone()
                };
                let code = ui.login_two_factor_code_edit.text.trim().to_owned();
                Some((prov, code))
            } else {
                None
            };
            let new_device_otp = if ui.login_need_new_device_otp {
                Some(ui.login_otp_edit.text.trim().to_owned())
            } else {
                None
            };
            LoginForm::Password {
                email: em,
                password: pw,
                two_factor,
                new_device_otp,
            }
        }
        BwLogin::Sso => return,
    };

    s.viewers.secrets.add_conn.ui.login_busy = true;
    s.viewers.secrets.add_conn.ui.login_error = None;

    let conn_cb = conn.clone();
    let email_cb = email;
    s.rpc
        .call::<methods::ConnectionLogin>((conn, form), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.login_busy = false;
            match res {
                Ok(LoginStep::Done) => {
                    on_login_done(s, conn_cb, email_cb, in_add_modal, tx);
                }
                Ok(LoginStep::NeedTwoFactor { providers }) => {
                    let ui = &mut s.viewers.secrets.add_conn.ui;
                    ui.login_two_factor_provider =
                        providers.first().cloned().unwrap_or_default();
                    ui.login_two_factor_providers = providers;
                    ui.login_two_factor_code_edit.clear();
                    ui.login_error = None;
                    tx.instant();
                }
                Ok(LoginStep::NeedNewDeviceOtp) => {
                    let ui = &mut s.viewers.secrets.add_conn.ui;
                    ui.login_need_new_device_otp = true;
                    ui.login_otp_edit.clear();
                    ui.login_error = None;
                    tx.instant();
                }
                Err(err) => {
                    s.viewers.secrets.add_conn.ui.login_error = Some(err.message);
                    tx.instant();
                }
            }
        });
    tx.instant();
}

fn begin_sso_login(s: &mut State, conn: String, tx: &mut Tx) {
    if s.viewers.secrets.add_conn.ui.login_busy {
        return;
    }
    let org = {
        let trimmed = s.viewers.secrets.add_conn.ui.login_org_id_edit.text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    };
    s.viewers.secrets.add_conn.ui.login_busy = true;
    s.viewers.secrets.add_conn.ui.login_error = None;
    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Opening;

    s.rpc
        .call::<methods::ConnectionSsoBegin>((conn, org, None), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.login_busy = false;
            match res {
                Ok(begin) => {
                    let _ = tx.open_url_redacted(&begin.authorize_url);
                    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Waiting {
                        state: begin.state,
                        authorize_url: begin.authorize_url,
                        redirect_port: begin.redirect_port,
                    };
                    tx.instant();
                }
                Err(err) => {
                    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Idle;
                    s.viewers.secrets.add_conn.ui.login_error = Some(err.message);
                    tx.instant();
                }
            }
        });
    tx.instant();
}

fn extract_sso_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(q_idx) = trimmed.find("code=") {
        let after = &trimmed[q_idx + 5..];
        let end = after.find('&').unwrap_or(after.len());
        return after[..end].to_owned();
    }
    trimmed.to_owned()
}

fn complete_sso_login(
    s: &mut State,
    conn: String,
    email: String,
    sso_state: String,
    two_factor: Option<(String, String)>,
    in_add_modal: bool,
    tx: &mut Tx,
) {
    let raw = s
        .viewers
        .secrets
        .add_conn
        .ui
        .login_sso_callback_edit
        .text
        .clone();
    let code = extract_sso_code(&raw);
    if code.is_empty() {
        return;
    }
    complete_sso_login_with_code(s, conn, email, code, sso_state, two_factor, in_add_modal, tx);
}

#[allow(clippy::too_many_arguments)]
fn complete_sso_login_with_code(
    s: &mut State,
    conn: String,
    email: String,
    code: String,
    sso_state: String,
    two_factor: Option<(String, String)>,
    in_add_modal: bool,
    tx: &mut Tx,
) {
    if s.viewers.secrets.add_conn.ui.login_busy {
        return;
    }
    s.viewers.secrets.add_conn.ui.login_busy = true;
    s.viewers.secrets.add_conn.ui.login_error = None;
    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Completing;

    let conn_cb = conn.clone();
    let email_cb = email;
    let code_cb = code.clone();
    let state_cb = sso_state.clone();
    s.rpc.call::<methods::ConnectionSsoComplete>(
        (conn, code, sso_state, two_factor),
        move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.login_busy = false;
            match res {
                Ok(LoginStep::Done) => {
                    on_login_done(s, conn_cb, email_cb, in_add_modal, tx);
                }
                Ok(LoginStep::NeedTwoFactor { providers }) => {
                    let ui = &mut s.viewers.secrets.add_conn.ui;
                    ui.login_two_factor_provider =
                        providers.first().cloned().unwrap_or_default();
                    ui.login_two_factor_code_edit.clear();
                    ui.login_sso_phase = SsoPhase::NeedTwoFactor {
                        state: state_cb,
                        code: code_cb,
                        providers,
                    };
                    tx.instant();
                }
                Ok(LoginStep::NeedNewDeviceOtp) => {
                    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Idle;
                    s.viewers.secrets.add_conn.ui.login_error =
                        Some("Server requested new-device verification.".to_owned());
                    tx.instant();
                }
                Err(err) => {
                    s.viewers.secrets.add_conn.ui.login_sso_phase = SsoPhase::Idle;
                    s.viewers.secrets.add_conn.ui.login_error = Some(err.message);
                    tx.instant();
                }
            }
        },
    );
    tx.instant();
}

fn on_login_done(s: &mut State, conn: String, email: String, in_add_modal: bool, tx: &mut Tx) {
    reset_login_state(s);
    unseal::refresh_connections(s);
    let account = s
        .viewers
        .secrets
        .connections
        .iter()
        .find(|c| c.conn == conn)
        .map(|c| c.summary.clone())
        .unwrap_or(email);
    if in_add_modal {
        s.viewers.secrets.add_conn.ui.stage = AddStage::Unlock { conn, account };
    } else {
        s.viewers.secrets.add_conn.ui.active_conn_action =
            Some(super::add_connection::ActiveConnAction::Unlock { conn, account });
    }
    tx.instant();
}

/// Insert or replace a `ConnInfo` entry inside `s.viewers.secrets.connections`.
pub fn upsert_conn_info(s: &mut State, info: crate::wire::types::ConnInfo) {
    if let Some(existing) = s
        .viewers
        .secrets
        .connections
        .iter_mut()
        .find(|c| c.conn == info.conn)
    {
        *existing = info;
    } else {
        s.viewers.secrets.connections.push(info);
    }
}
