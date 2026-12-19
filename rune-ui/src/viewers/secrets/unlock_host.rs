//! Vault unlock host: handles first-time vault setup, locked/sealed vault state,
//! pending peer `UnsealRequestView` approval cards, external `UnlockRequestView` cards,
//! and the `SealedEngineCard` banner.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/library/secrets/UnlockHost.tsx`
//! - `crates/desktop/ui/src/components/vault/UnsealHost.tsx`
//! - `crates/desktop/ui/src/components/vault/SealedEngineCard.tsx`
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::VaultStatus;

use super::{password_form, unlock_card, unseal};

/// Frozen seam signature: renders the full-area unlock/setup/unsealing host when the vault is
/// locked, needs initial password setup, or has pending peer unseal / external unlock requests.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let status = s.viewers.secrets.vault_status.as_ref();
    let pending_unseal = unseal::visible_unseal_requests(s);
    let pending_unlock = unseal::visible_unlock_requests(s);

    let mut stack = col()
        .key("secrets/unlock-host/stack")
        .w_full()
        .max_w(460.0)
        .items_center()
        .gap(sp(4.0));

    if let Some(vs) = status {
        if vs.state == "sealed" {
            let needs_first_setup = !vs.password_set && vs.methods.is_empty();
            if needs_first_setup {
                let machine_name = vs.name.as_deref().unwrap_or("this machine");
                let setup_card = col()
                    .key("secrets/unlock-host/first-setup")
                    .w_full()
                    .max_w(420.0)
                    .gap(sp(3.0))
                    .padding(sp(5.0))
                    .radius(t.radius_lg)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_default)
                    .child(
                        row()
                            .w_full()
                            .items_start()
                            .gap(sp(2.5))
                            .child(el().pt(2.0).child(icons::shield(18.0, t.fg_secondary)))
                            .child(
                                col()
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .gap(4.0)
                                    .child(
                                        text("Set up secrets vault")
                                            .font(text_sm(weight::SEMIBOLD))
                                            .color(t.fg_primary)
                                            .w_full()
                                            .wrap(),
                                    )
                                    .child(
                                        text(format!(
                                            "Create a master password to protect the secrets vault on {machine_name}."
                                        ))
                                        .font(text_xs(weight::NORMAL))
                                        .color(t.fg_secondary)
                                        .w_full()
                                        .wrap(),
                                    ),
                            ),
                    )
                    .child(password_form::view(s, cx, true));
                stack = stack.child(setup_card);
            } else {
                stack = stack.child(unlock_card::view(s, cx));
            }
        }
    } else if s.viewers.secrets.add_conn.ui.unseal_inflight_status {
        stack = stack.child(
            col()
                .w_full()
                .max_w(420.0)
                .items_center()
                .gap(sp(2.0))
                .padding(sp(6.0))
                .radius(t.radius_lg)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(icons::lock(18.0, t.fg_tertiary))
                .child(
                    text("Checking vault status…")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    if !pending_unseal.is_empty() {
        let mut req_col = col().w_full().items_center().gap(sp(2.5));
        for req in pending_unseal {
            req_col = req_col.child(unseal::unseal_prompt_card(s, cx, req));
        }
        stack = stack.child(req_col);
    }

    if !pending_unlock.is_empty() {
        let mut ext_col = col().w_full().items_center().gap(sp(2.5));
        for req in pending_unlock {
            ext_col = ext_col.child(unlock_card::view_unlock_request_card(s, cx, req));
        }
        stack = stack.child(ext_col);
    }

    let scroll = col()
        .key("secrets/unlock-host")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .justify_center()
        .padding(sp(6.0))
        .scroll(ScrollSpec::default())
        .child(stack)
        .child(unlock_card::view_password_unlock_sheet(s, cx));

    scroll
}

/// Renders the inline `SealedEngineCard` banner (`components/vault/SealedEngineCard.tsx`).
///
/// Shown when an engine's vault is sealed inside settings or content areas.
pub fn view_sealed_engine_card(
    s: &State,
    cx: &mut Cx<State>,
    status: &VaultStatus,
    engine_id: Option<&str>,
) -> El {
    let t = tok(cx);
    let name = status.name.as_deref().unwrap_or("This machine");
    let asking = &status.asking;
    let body_text = if !asking.is_empty() {
        format!("Waiting for {}.", asking.join(" or "))
    } else if let Some(err) = status.error.as_deref().filter(|e| !e.is_empty()) {
        err.to_owned()
    } else {
        "Secrets on this machine cannot be read until it is unlocked.".to_owned()
    };

    let key_base = format!(
        "secrets/sealed-card/{}",
        engine_id.unwrap_or("local")
    );
    let eng_for_sheet = engine_id.map(str::to_owned);
    let name_for_sheet = name.to_owned();
    let eng_for_retry = engine_id.map(str::to_owned);

    let mut actions = row().items_center().gap(sp(2.0)).pt(sp(1.0));
    if status.password_set {
        actions = actions.child(
            button_with(
                cx,
                "Unlock with password",
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("{key_base}/unlock")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                unlock_card::open_password_unlock_sheet(
                    s,
                    eng_for_sheet.clone(),
                    name_for_sheet.clone(),
                );
            }),
        );
    }
    actions = actions.child(
        button_with(
            cx,
            "Retry",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("{key_base}/retry")),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            unseal::refresh_vault_status(s, eng_for_retry.clone());
            tx.instant();
        }),
    );

    let _ = s;
    col()
        .key(key_base)
        .w_full()
        .gap(sp(2.0))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_start()
                .gap(sp(2.5))
                .child(el().pt(2.0).child(icons::lock(16.0, t.fg_secondary)))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text(format!("{name}'s vault is locked"))
                                .font(text_sm(weight::MEDIUM))
                                .color(t.fg_primary)
                                .w_full()
                                .wrap(),
                        )
                        .child(
                            text(body_text)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        )
                        .child(actions),
                ),
        )
}

/// Optional floating bottom-right overlay hosting pending peer `UnsealRequestView` and
/// external `UnlockRequestView` cards (`UnsealHost.tsx` + `UnlockHost.tsx`).
///
/// Returns `None` when there are no pending requests.
pub fn view_overlay(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let pending_unseal = unseal::visible_unseal_requests(s);
    let pending_unlock = unseal::visible_unlock_requests(s);
    if pending_unseal.is_empty() && pending_unlock.is_empty() {
        return None;
    }

    let mut stack = col()
        .key("secrets/unlock-overlay")
        .pin(None, None, Some(16.0), Some(16.0))
        .w(384.0)
        .max_w(384.0)
        .gap(sp(2.5));

    for req in pending_unseal {
        stack = stack.child(unseal::unseal_prompt_card(s, cx, req));
    }
    for req in pending_unlock {
        stack = stack.child(unlock_card::view_unlock_request_card(s, cx, req));
    }

    Some(stack)
}
