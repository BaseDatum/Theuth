//! Vault unseal & external unlock polling (`WakeKey::VAULT_UNSEAL_POLL`), RPC refresh helpers,
//! and the `UnsealPrompt` approval card.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/vault/api.ts`
//! - `crates/desktop/ui/src/components/vault/UnsealPrompt.tsx`
//! - `crates/desktop/ui/src/components/vault/UnsealHost.tsx` (polling lifecycle)
//!
//! Owned by lane `secrets-vault-conn`.

use std::time::Duration;

use rune::{Cx, El, LocalTime, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::bg::wake_keys;
use crate::icons;
use crate::rpc::{METHOD_NOT_FOUND_CODE, RpcError};
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::switch::{SwitchProps, SwitchSize, switch_with};
use crate::wire::methods;
use crate::wire::types::{UnlockRequestView, UnsealRequestView};

/// JSON-RPC error code when a vault master password is wrong (`api.ts`).
pub const VAULT_WRONG_PASSWORD: i64 = -32042;
/// JSON-RPC error code when the vault is sealed (`api.ts`).
pub const VAULT_SEALED: i64 = -32052;

const UNSEAL_REQ_POLL_SECS: f64 = 3.0;
const VAULT_STATUS_POLL_SECS: f64 = 5.0;

pub fn is_wrong_password(err: &RpcError) -> bool {
    err.code == VAULT_WRONG_PASSWORD
}

pub fn is_vault_sealed(err: &RpcError) -> bool {
    err.code == VAULT_SEALED
}

pub fn is_unsupported(err: &RpcError) -> bool {
    err.code == METHOD_NOT_FOUND_CODE
}

/// True when the active route is inside the Secrets Vault surface (`/secrets` or `/vault`).
pub fn is_secrets_route(s: &State) -> bool {
    match &s.route {
        Route::View(p) => {
            p == "/secrets"
                || p.starts_with("/secrets/")
                || p == "/vault"
                || p.starts_with("/vault/")
        }
        _ => false,
    }
}

/// Format an epoch millisecond timestamp as a short local date (e.g. `Apr 17, 2026`).
pub fn format_day(ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    let lt = LocalTime::at(ms as i64);
    let month = match lt.month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "",
    };
    if month.is_empty() {
        format!("{}-{:02}-{:02}", lt.year, lt.month, lt.day)
    } else {
        format!("{month} {}, {}", lt.day, lt.year)
    }
}

/// Pending `UnsealRequestView`s not yet optimistically answered.
pub fn visible_unseal_requests(s: &State) -> Vec<&UnsealRequestView> {
    let answered = &s.viewers.secrets.add_conn.ui.unseal_answered;
    s.viewers
        .secrets
        .unseal_requests
        .iter()
        .filter(|r| !answered.contains_key(&r.id))
        .collect()
}

/// Pending external `UnlockRequestView`s not yet optimistically answered.
pub fn visible_unlock_requests(s: &State) -> Vec<&UnlockRequestView> {
    let answered = &s.viewers.secrets.add_conn.ui.unlock_req_answered;
    s.viewers
        .secrets
        .add_conn
        .ui
        .unlock_requests
        .iter()
        .filter(|r| !answered.contains_key(&r.id))
        .collect()
}

/// Immediately disarms `WakeKey::VAULT_UNSEAL_POLL`.
pub fn stop_poll(s: &mut State, tx: &mut Tx) {
    if s.viewers.secrets.add_conn.ui.unseal_poll_armed {
        tx.cancel_wake(wake_keys::VAULT_UNSEAL_POLL);
        s.viewers.secrets.add_conn.ui.unseal_poll_armed = false;
    }
}

/// Frozen seam polled from `secrets::poll`.
///
/// Polls `VaultUnsealRequests` / `ListUnlockRequests` (and sealed `VaultStatus`) ONLY while
/// inside `/secrets` or `/vault` AND either the vault is sealed or pending unseal/unlock
/// requests exist. Cancels `WakeKey::VAULT_UNSEAL_POLL` immediately once the vault unlocks
/// (with no pending requests) or the user leaves `/secrets`/`/vault`.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let on_secrets = is_secrets_route(s);
    if !on_secrets {
        stop_poll(s, tx);
        s.viewers.secrets.add_conn.ui.settings_initial_load_started = false;
        return false;
    }

    // First entry into /secrets or /vault: trigger one-shot loads for vault status, pending
    // requests, unlock devices, connections, and UX/external settings.
    if !s.viewers.secrets.add_conn.ui.settings_initial_load_started {
        s.viewers.secrets.add_conn.ui.settings_initial_load_started = true;
        s.viewers.secrets.add_conn.ui.unseal_last_req_poll_s = now;
        s.viewers.secrets.add_conn.ui.unseal_last_status_poll_s = now;
        ensure_loaded(s);
    }

    let vault_sealed = s
        .viewers
        .secrets
        .vault_status
        .as_ref()
        .is_some_and(|v| v.state == "sealed");
    let has_pending_unseal = !visible_unseal_requests(s).is_empty();
    let has_pending_unlock = !visible_unlock_requests(s).is_empty();
    let needs_poll = vault_sealed || has_pending_unseal || has_pending_unlock;

    if !needs_poll {
        stop_poll(s, tx);
        return false;
    }

    // Poll pending unseal & external unlock requests every 3 seconds.
    if now - s.viewers.secrets.add_conn.ui.unseal_last_req_poll_s >= UNSEAL_REQ_POLL_SECS {
        s.viewers.secrets.add_conn.ui.unseal_last_req_poll_s = now;
        refresh_unseal_requests(s);
        refresh_unlock_requests(s);
    }

    // While the vault is sealed, also re-check VaultStatus every 5 seconds so peer approval
    // unlocks the UI automatically and immediately stops polling.
    if vault_sealed
        && now - s.viewers.secrets.add_conn.ui.unseal_last_status_poll_s >= VAULT_STATUS_POLL_SECS
    {
        s.viewers.secrets.add_conn.ui.unseal_last_status_poll_s = now;
        refresh_vault_status(s, None);
    }

    tx.wake_after_key(
        wake_keys::VAULT_UNSEAL_POLL,
        Duration::from_millis((UNSEAL_REQ_POLL_SECS * 1000.0) as u64),
    );
    s.viewers.secrets.add_conn.ui.unseal_poll_armed = true;
    false
}

/// Kick off initial loads for vault status, unseal/unlock requests, unlock devices,
/// connections, and settings. Safe to call repeatedly; guards against duplicate in-flight RPCs.
pub fn ensure_loaded(s: &mut State) {
    if s.viewers.secrets.vault_status.is_none() {
        refresh_vault_status(s, None);
    }
    refresh_unseal_requests(s);
    refresh_unlock_requests(s);
    if !s.viewers.secrets.add_conn.ui.devices_loaded {
        refresh_unlock_devices(s);
    }
    if s.viewers.secrets.connections.is_empty() {
        refresh_connections(s);
    }
    refresh_ux_and_external_settings(s);
}

/// Refresh `VaultStatus` for the local engine (`engine == None`) or a remote mesh peer.
pub fn refresh_vault_status(s: &mut State, engine: Option<String>) {
    if engine.is_none() {
        if s.viewers.secrets.add_conn.ui.unseal_inflight_status {
            return;
        }
        s.viewers.secrets.add_conn.ui.unseal_inflight_status = true;
    } else if let Some(ref eng) = engine {
        let slot = s
            .viewers
            .secrets
            .add_conn
            .ui
            .remote_vault_statuses
            .entry(eng.clone())
            .or_default();
        if slot.loading {
            return;
        }
        slot.loading = true;
    }

    let engine_cb = engine.clone();
    s.rpc
        .call::<methods::VaultStatus>((engine,), move |s, res, tx| match engine_cb {
            None => {
                s.viewers.secrets.add_conn.ui.unseal_inflight_status = false;
                match res {
                    Ok(status) => {
                        let unsealed = status.state != "sealed";
                        s.viewers.secrets.vault_status = Some(status);
                        s.viewers.secrets.add_conn.ui.local_unsupported = false;
                        // Stop polling immediately when unsealed and no pending requests remain.
                        if unsealed
                            && visible_unseal_requests(s).is_empty()
                            && visible_unlock_requests(s).is_empty()
                        {
                            stop_poll(s, tx);
                        }
                        tx.instant();
                    }
                    Err(err) => {
                        if is_unsupported(&err) {
                            s.viewers.secrets.add_conn.ui.local_unsupported = true;
                            stop_poll(s, tx);
                        } else {
                            s.viewers.secrets.error = Some(err.message);
                        }
                        tx.instant();
                    }
                }
            }
            Some(eng) => {
                let slot = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .remote_vault_statuses
                    .entry(eng)
                    .or_default();
                slot.loading = false;
                match res {
                    Ok(status) => {
                        slot.status = Some(status);
                        slot.error = None;
                        slot.unsupported = false;
                    }
                    Err(err) => {
                        if is_unsupported(&err) {
                            slot.unsupported = true;
                            slot.error = None;
                        } else {
                            slot.error = Some(err.message);
                        }
                    }
                }
                tx.instant();
            }
        });
}

/// Refresh pending peer `UnsealRequestView`s via `VaultUnsealRequests`.
pub fn refresh_unseal_requests(s: &mut State) {
    if s.viewers.secrets.add_conn.ui.unseal_inflight_reqs {
        return;
    }
    s.viewers.secrets.add_conn.ui.unseal_inflight_reqs = true;
    s.rpc
        .call::<methods::VaultUnsealRequests>((), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.unseal_inflight_reqs = false;
            if let Ok(list) = res {
                // Prune answered IDs that the engine no longer reports.
                let live_ids: std::collections::HashSet<&str> =
                    list.iter().map(|r| r.id.as_str()).collect();
                s.viewers
                    .secrets
                    .add_conn
                    .ui
                    .unseal_answered
                    .retain(|id, _| live_ids.contains(id.as_str()));
                s.viewers.secrets.unseal_requests = list;
                let vault_sealed = s
                    .viewers
                    .secrets
                    .vault_status
                    .as_ref()
                    .is_some_and(|v| v.state == "sealed");
                if !vault_sealed
                    && visible_unseal_requests(s).is_empty()
                    && visible_unlock_requests(s).is_empty()
                {
                    stop_poll(s, tx);
                }
                tx.instant();
            }
        });
}

/// Refresh pending external connection `UnlockRequestView`s via `ListUnlockRequests`.
pub fn refresh_unlock_requests(s: &mut State) {
    if s.viewers.secrets.add_conn.ui.unlock_req_inflight {
        return;
    }
    s.viewers.secrets.add_conn.ui.unlock_req_inflight = true;
    s.rpc
        .call::<methods::ListUnlockRequests>((), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.unlock_req_inflight = false;
            if let Ok(list) = res {
                let live_ids: std::collections::HashSet<&str> =
                    list.iter().map(|r| r.id.as_str()).collect();
                s.viewers
                    .secrets
                    .add_conn
                    .ui
                    .unlock_req_answered
                    .retain(|id, _| live_ids.contains(id.as_str()));
                s.viewers.secrets.add_conn.ui.unlock_requests = list;
                tx.instant();
            }
        });
}

/// Refresh enrolled `UnlockDevice`s via `VaultUnlockDevices`.
pub fn refresh_unlock_devices(s: &mut State) {
    if s.viewers.secrets.add_conn.ui.devices_loading {
        return;
    }
    s.viewers.secrets.add_conn.ui.devices_loading = true;
    s.viewers.secrets.add_conn.ui.devices_error = None;
    s.rpc
        .call::<methods::VaultUnlockDevices>((), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.devices_loading = false;
            s.viewers.secrets.add_conn.ui.devices_loaded = true;
            match res {
                Ok(list) => {
                    s.viewers.secrets.unlock_devices = list;
                    s.viewers.secrets.add_conn.ui.devices_error = None;
                }
                Err(err) => {
                    if !is_unsupported(&err) {
                        s.viewers.secrets.add_conn.ui.devices_error = Some(err.message);
                    }
                }
            }
            tx.instant();
        });
}

/// Refresh external secret connections via `ListSecretConnections`.
pub fn refresh_connections(s: &mut State) {
    s.rpc
        .call::<methods::ListSecretConnections>((), |s, res, tx| {
            if let Ok(list) = res {
                super::conn_settings::sync_conn_num_edits(s, &list);
                s.viewers.secrets.connections = list;
                tx.instant();
            }
        });
}

/// Refresh `SecretUxSettings` and `ExternalSettings`.
pub fn refresh_ux_and_external_settings(s: &mut State) {
    if !s.viewers.secrets.add_conn.ui.ux_loading && !s.viewers.secrets.add_conn.ui.ux_loaded {
        s.viewers.secrets.add_conn.ui.ux_loading = true;
        s.rpc
            .call::<methods::GetSecretUxSettings>((), |s, res, tx| {
                s.viewers.secrets.add_conn.ui.ux_loading = false;
                s.viewers.secrets.add_conn.ui.ux_loaded = true;
                match res {
                    Ok(cfg) => {
                        super::conn_settings::sync_ux_num_edits(s, &cfg);
                        s.viewers.secrets.add_conn.ui.ux_settings = Some(cfg);
                        s.viewers.secrets.add_conn.ui.ux_error = None;
                    }
                    Err(err) => {
                        if !is_unsupported(&err) {
                            s.viewers.secrets.add_conn.ui.ux_error = Some(err.message);
                        }
                    }
                }
                tx.instant();
            });
    }

    if !s.viewers.secrets.add_conn.ui.ext_loading && !s.viewers.secrets.add_conn.ui.ext_loaded {
        s.viewers.secrets.add_conn.ui.ext_loading = true;
        s.rpc
            .call::<methods::GetExternalSettings>((), |s, res, tx| {
                s.viewers.secrets.add_conn.ui.ext_loading = false;
                s.viewers.secrets.add_conn.ui.ext_loaded = true;
                match res {
                    Ok(cfg) => {
                        s.viewers.secrets.add_conn.ui.ext_settings = Some(cfg);
                        s.viewers.secrets.add_conn.ui.ext_error = None;
                    }
                    Err(err) => {
                        if !is_unsupported(&err) {
                            s.viewers.secrets.add_conn.ui.ext_error = Some(err.message);
                        }
                    }
                }
                tx.instant();
            });
    }
}

/// Answer a pending peer `UnsealRequestView` via `VaultAnswerUnseal`.
pub fn answer_unseal(
    s: &mut State,
    id: String,
    approve: bool,
    always: bool,
    node_name: String,
    tx: &mut Tx,
) {
    if s.viewers
        .secrets
        .add_conn
        .ui
        .unseal_busy
        .get(&id)
        .copied()
        .unwrap_or(false)
    {
        return;
    }
    s.viewers
        .secrets
        .add_conn
        .ui
        .unseal_busy
        .insert(id.clone(), true);
    s.viewers.secrets.add_conn.ui.unseal_error.remove(&id);

    let id_cb = id.clone();
    s.rpc.call::<methods::VaultAnswerUnseal>(
        (id, approve, approve && always),
        move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.unseal_busy.remove(&id_cb);
            match res {
                Ok(_) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .unseal_answered
                        .insert(id_cb.clone(), true);
                    s.viewers.secrets.add_conn.ui.unseal_always.remove(&id_cb);
                    s.viewers
                        .secrets
                        .unseal_requests
                        .retain(|r| r.id != id_cb);
                    if approve {
                        push_notice(
                            s,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: format!("Unlocked {node_name}"),
                                detail: None,
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                        refresh_unlock_devices(s);
                    }
                    let vault_sealed = s
                        .viewers
                        .secrets
                        .vault_status
                        .as_ref()
                        .is_some_and(|v| v.state == "sealed");
                    if !vault_sealed
                        && visible_unseal_requests(s).is_empty()
                        && visible_unlock_requests(s).is_empty()
                    {
                        stop_poll(s, tx);
                    }
                    tx.instant();
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .unseal_error
                        .insert(id_cb, err.message);
                    tx.instant();
                }
            }
        },
    );
    tx.instant();
}

/// Renders one `UnsealPrompt` approval card (`components/vault/UnsealPrompt.tsx`).
pub fn unseal_prompt_card(s: &State, cx: &mut Cx<State>, req: &UnsealRequestView) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let is_enroll = req.purpose == "enroll";
    let always = ui.unseal_always.get(&req.id).copied().unwrap_or(false);
    let busy = ui.unseal_busy.get(&req.id).copied().unwrap_or(false);
    let err = ui.unseal_error.get(&req.id);
    let key_base = format!("secrets/unseal-prompt/{}", req.id);

    let title = if is_enroll {
        format!("Add {} to your vault?", req.node_name)
    } else {
        format!("{} wants to unlock its vault", req.node_name)
    };
    let desc = if is_enroll {
        format!(
            "This machine will be able to unlock {}'s secrets vault over your mesh.",
            req.node_name
        )
    } else {
        format!(
            "This machine holds the key share for {}'s vault.",
            req.node_name
        )
    };

    let header = row()
        .w_full()
        .items_start()
        .gap(sp(2.5))
        .child(el().pt(2.0).child(icons::lock_keyhole_open(16.0, t.fg_secondary)))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(desc)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );

    let req_id_sw = req.id.clone();
    let auto_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(3.0))
        .pt(sp(1.0))
        .child(
            text("Always unlock automatically from this device")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(
            switch_with(
                cx,
                format!("{key_base}/always"),
                always,
                SwitchProps::default()
                    .size(SwitchSize::Sm)
                    .disabled(busy)
                    .a11y_label("Always unlock automatically from this device"),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let entry = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .unseal_always
                    .entry(req_id_sw.clone())
                    .or_insert(false);
                *entry = !*entry;
            }),
        );

    let id_allow = req.id.clone();
    let name_allow = req.node_name.clone();
    let allow_label = if busy {
        "Sending…"
    } else if is_enroll {
        "Allow"
    } else {
        "Unlock"
    };

    let id_deny = req.id.clone();
    let name_deny = req.node_name.clone();

    let actions = row()
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .pt(sp(1.0))
        .child(
            button_with(
                cx,
                allow_label,
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("{key_base}/allow"))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let always_now = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .unseal_always
                    .get(&id_allow)
                    .copied()
                    .unwrap_or(false);
                answer_unseal(s, id_allow.clone(), true, always_now, name_allow.clone(), tx);
            }),
        )
        .child(
            button_with(
                cx,
                "Not now",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("{key_base}/deny"))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                answer_unseal(s, id_deny.clone(), false, false, name_deny.clone(), tx);
            }),
        );

    let mut card = col()
        .key(key_base)
        .w_full()
        .max_w(384.0)
        .gap(sp(2.5))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(header)
        .child(auto_row);

    if let Some(err_msg) = err {
        card = card.child(
            text(err_msg.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    card.child(actions)
}
