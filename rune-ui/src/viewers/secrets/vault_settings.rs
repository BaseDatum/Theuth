//! Vault settings: per-machine vault status, unlock methods, master password add/change,
//! peer device enrollment, seal/unlock actions, and enrolled `UnlockDevice` management.
//!
//! Ports `crates/desktop/ui/src/components/vault/VaultSettings.tsx`.
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Cx, El, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::badge::{BadgeVariant, badge};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::select::{SelectOption, SelectProps, SelectSize, select_with};
use crate::ui::switch::{SwitchProps, SwitchSize, switch_with};
use crate::wire::methods;
use crate::wire::types::{SecretsKind, UnlockDevice, VaultStatus};

use super::add_connection::PasswordFormMode;
use super::labels::unlock_kind_label;
use super::{password_form, unlock_card, unseal};

/// Frozen seam signature: renders the Vault settings section (local machine + mesh peers +
/// enrolled unlock devices + confirmation dialogs).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);

    let self_name = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_name.clone())
        .or_else(|| {
            s.viewers
                .secrets
                .vault_status
                .as_ref()
                .and_then(|v| v.name.clone())
        })
        .unwrap_or_else(|| "This machine".to_owned());

    let self_id = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| m.self_id.clone())
        .unwrap_or_default();

    let peers: Vec<(String, String, bool)> = s
        .pickers
        .mesh
        .as_ref()
        .map(|m| {
            m.peers
                .iter()
                .map(|p| (p.id.clone(), p.name.clone(), p.reachable))
                .collect()
        })
        .unwrap_or_default();

    let warning_banner = row()
        .w_full()
        .items_start()
        .gap(sp(2.5))
        .padding(sp(3.0))
        .radius(t.radius_md)
        .fill(t.warning_bg)
        .border(1.0, t.warning_border)
        .child(el().pt(1.0).child(icons::triangle_alert(15.0, t.warning)))
        .child(
            text("There is no recovery if every unlock method is lost. Keep at least two methods on a machine whose secrets you care about.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        );

    let mut root = col()
        .key("secrets/vault-settings")
        .w_full()
        .gap(sp(4.0))
        .child(warning_banner)
        .child(machine_vault_card(
            s,
            cx,
            None,
            &self_name,
            true,
            &self_id,
            &peers,
        ));

    // Remote mesh peers
    for (peer_id, peer_name, reachable) in &peers {
        root = root.child(machine_vault_card(
            s,
            cx,
            Some(peer_id.as_str()),
            peer_name,
            *reachable,
            &self_id,
            &peers,
        ));
    }

    root = root
        .child(unlock_devices_section(s, cx))
        .child(view_seal_confirm_dialog(s, cx))
        .child(view_remove_method_dialog(s, cx))
        .child(view_forget_device_dialog(s, cx))
        .child(unlock_card::view_password_unlock_sheet(s, cx));

    root
}

#[allow(clippy::too_many_arguments)]
fn machine_vault_card(
    s: &State,
    cx: &mut Cx<State>,
    engine: Option<&str>,
    machine_name: &str,
    reachable: bool,
    self_id: &str,
    peers: &[(String, String, bool)],
) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let key_id = engine.unwrap_or("local");
    let key_base = format!("secrets/vault-machine/{key_id}");

    let (status, loading, err, unsupported, pw_open, add_peer_id, adding_peer, sealing) =
        if let Some(eng) = engine {
            match ui.remote_vault_statuses.get(eng) {
                Some(slot) => (
                    slot.status.as_ref(),
                    slot.loading,
                    slot.error.as_deref(),
                    slot.unsupported,
                    slot.pw_open,
                    slot.add_peer_id.as_str(),
                    slot.adding_peer,
                    slot.sealing,
                ),
                None => (None, false, None, false, false, "", false, false),
            }
        } else {
            (
                s.viewers.secrets.vault_status.as_ref(),
                ui.unseal_inflight_status,
                s.viewers.secrets.error.as_deref(),
                ui.local_unsupported,
                ui.local_pw_open,
                ui.local_add_peer_id.as_str(),
                ui.local_adding_peer,
                ui.local_sealing,
            )
        };

    let (badge_label, badge_variant) = if !reachable {
        ("Offline", BadgeVariant::Outline)
    } else if unsupported {
        ("Unavailable", BadgeVariant::Outline)
    } else if let Some(vs) = status {
        match vs.state.as_str() {
            "unsealed" => ("Unsealed", BadgeVariant::Secondary),
            "sealed" => ("Sealed", BadgeVariant::Outline),
            _ => ("Unavailable", BadgeVariant::Destructive),
        }
    } else if loading {
        ("Checking…", BadgeVariant::Outline)
    } else {
        ("Unknown", BadgeVariant::Outline)
    };

    let title_label = if engine.is_none() {
        format!("{machine_name} (this machine)")
    } else {
        machine_name.to_owned()
    };

    let eng_refresh = engine.map(str::to_owned);
    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(2.0))
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .grow(1.0)
                .min_w(0.0)
                .child(icons::shield(15.0, t.fg_secondary))
                .child(
                    text(title_label)
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(badge(cx, badge_label, badge_variant)),
        )
        .child(
            button_with(
                cx,
                if loading { "Refreshing…" } else { "Refresh" },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key_base}/refresh"))
                    .disabled(loading || !reachable),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                unseal::refresh_vault_status(s, eng_refresh.clone());
                tx.instant();
            }),
        );

    let mut card = col()
        .key(key_base.clone())
        .w_full()
        .gap(sp(3.0))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header);

    if !reachable {
        return card.child(
            text("This machine is offline. Vault settings will be available when it reconnects.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    if unsupported {
        return card.child(
            text("This engine version does not expose vault status.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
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

    let Some(vs) = status else {
        if engine.is_some() && !loading {
            let eng_load = engine.map(str::to_owned);
            card = card.child(
                row().items_center().gap(sp(2.0)).child(
                    button_with(
                        cx,
                        "Load vault status",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key(format!("{key_base}/load")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        unseal::refresh_vault_status(s, eng_load.clone());
                        tx.instant();
                    }),
                ),
            );
        }
        return card;
    };

    // Loud unprotected-key warning
    if let Some(warn) = vs.warning.as_deref().filter(|w| !w.is_empty()) {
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
                    text(warn.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // Vault status row (Unlock with password vs Seal / Lock now)
    let is_sealed = vs.state == "sealed";
    let status_sub = if is_sealed {
        if !vs.asking.is_empty() {
            format!("Waiting for {}", vs.asking.join(" or "))
        } else if let Some(e) = vs.error.as_deref().filter(|e| !e.is_empty()) {
            e.to_owned()
        } else {
            "Locked — secrets cannot be read until unlocked.".to_owned()
        }
    } else if let Some(by) = vs.unsealed_by.as_deref().filter(|b| !b.is_empty()) {
        format!("Unlocked via {by}")
    } else {
        "Unlocked".to_owned()
    };

    let status_action = if is_sealed {
        if vs.password_set {
            let eng_u = engine.map(str::to_owned);
            let name_u = machine_name.to_owned();
            Some(
                button_with(
                    cx,
                    "Unlock with password",
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key(format!("{key_base}/unlock")),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    unlock_card::open_password_unlock_sheet(s, eng_u.clone(), name_u.clone());
                }),
            )
        } else {
            None
        }
    } else {
        let eng_s = engine.map(str::to_owned);
        Some(
            button_with(
                cx,
                if sealing { "Locking…" } else { "Lock now" },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("{key_base}/seal"))
                    .disabled(sealing),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if let Some(ref eng) = eng_s {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .remote_vault_statuses
                        .entry(eng.clone())
                        .or_default()
                        .confirm_seal = true;
                } else {
                    s.viewers.secrets.add_conn.ui.local_confirm_seal = true;
                }
            }),
        )
    };

    let mut status_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(3.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Vault status")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(
                    text(status_sub)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        );
    if let Some(btn) = status_action {
        status_row = status_row.child(btn);
    }
    card = card.child(status_row);

    // Unlock methods list
    card = card.child(unlock_methods_list(s, cx, engine, &key_base, vs));

    // Master password row (add / change)
    let pw_mode = if vs.password_set {
        PasswordFormMode::Change
    } else {
        PasswordFormMode::Add
    };
    let pw_btn_lbl = if pw_open {
        "Close"
    } else if vs.password_set {
        "Change password"
    } else {
        "Add password"
    };
    let eng_pw = engine.map(str::to_owned);
    card = card.child(
        col()
            .w_full()
            .gap(sp(2.5))
            .pt(sp(2.0))
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(sp(3.0))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("Master password")
                                    .font(text_sm(weight::MEDIUM))
                                    .color(t.fg_primary),
                            )
                            .child(
                                text(if vs.password_set {
                                    "A master password is set for this vault."
                                } else {
                                    "Add a master password as a fallback unlock method."
                                })
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary)
                                .w_full()
                                .wrap(),
                            ),
                    )
                    .child(
                        button_with(
                            cx,
                            pw_btn_lbl,
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                .key(format!("{key_base}/pw-toggle"))
                                .disabled(is_sealed),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            password_form::clear_password_form(s);
                            if let Some(ref eng) = eng_pw {
                                let slot = s
                                    .viewers
                                    .secrets
                                    .add_conn
                                    .ui
                                    .remote_vault_statuses
                                    .entry(eng.clone())
                                    .or_default();
                                slot.pw_open = !slot.pw_open;
                            } else {
                                s.viewers.secrets.add_conn.ui.local_pw_open =
                                    !s.viewers.secrets.add_conn.ui.local_pw_open;
                            }
                        }),
                    ),
            ),
    );

    if pw_open && !is_sealed {
        card = card.child(
            col()
                .w_full()
                .padding(sp(3.0))
                .radius(t.radius_md)
                .fill(t.bg_layer_2)
                .child(password_form::view_for_machine(
                    s,
                    cx,
                    engine,
                    machine_name,
                    pw_mode,
                    true,
                )),
        );
    }

    // Unlock from another machine (enroll a mesh peer)
    let enrolled_ids: std::collections::HashSet<&str> = vs
        .methods
        .iter()
        .filter(|m| m.kind == SecretsKind::Device)
        .map(|m| m.id.as_str())
        .collect();
    let target_self_id = engine.unwrap_or(self_id);
    let candidate_peers: Vec<(String, String)> = peers
        .iter()
        .filter(|(id, _, _)| id != target_self_id && !enrolled_ids.contains(id.as_str()))
        .map(|(id, name, _)| (id.clone(), name.clone()))
        .collect();

    if !candidate_peers.is_empty() && !is_sealed {
        let peer_opts: Vec<SelectOption> = candidate_peers
            .iter()
            .map(|(id, name)| SelectOption::new(id.clone(), name.clone()))
            .collect();
        let selected_peer = if !add_peer_id.is_empty()
            && candidate_peers.iter().any(|(id, _)| id == add_peer_id)
        {
            Some(add_peer_id)
        } else {
            candidate_peers.first().map(|(id, _)| id.as_str())
        };
        let peer_to_add = selected_peer.unwrap_or("").to_owned();
        let peer_label_to_add = candidate_peers
            .iter()
            .find(|(id, _)| id == &peer_to_add)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| peer_to_add.clone());

        let eng_sel = engine.map(str::to_owned);
        let eng_add = engine.map(str::to_owned);

        card = card.child(
            col()
                .w_full()
                .gap(sp(2.0))
                .pt(sp(2.0))
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text("Unlock from another machine")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(sp(2.0))
                        .child(select_with(
                            s,
                            cx,
                            format!("{key_base}/add-peer-select"),
                            selected_peer,
                            peer_opts.into_iter().map(Into::into).collect(),
                            SelectProps::default()
                                .size(SelectSize::Sm)
                                .width(220.0)
                                .disabled(adding_peer)
                                .placeholder("Choose a machine"),
                            move |s: &mut State, val: String, _tx: &mut Tx| {
                                if let Some(ref eng) = eng_sel {
                                    s.viewers
                                        .secrets
                                        .add_conn
                                        .ui
                                        .remote_vault_statuses
                                        .entry(eng.clone())
                                        .or_default()
                                        .add_peer_id = val;
                                } else {
                                    s.viewers.secrets.add_conn.ui.local_add_peer_id = val;
                                }
                            },
                        ))
                        .child(
                            button_with(
                                cx,
                                if adding_peer { "Adding…" } else { "Add" },
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                    .key(format!("{key_base}/add-peer-btn"))
                                    .disabled(adding_peer || peer_to_add.is_empty()),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                add_device_method(
                                    s,
                                    eng_add.clone(),
                                    peer_to_add.clone(),
                                    peer_label_to_add.clone(),
                                    tx,
                                );
                            }),
                        ),
                ),
        );
    }

    card
}

fn unlock_methods_list(
    _s: &State,
    cx: &mut Cx<State>,
    engine: Option<&str>,
    key_base: &str,
    vs: &VaultStatus,
) -> El {
    let t = tok(cx);
    let can_remove = vs.methods.len() > 1 && vs.state != "sealed";

    let mut list = col()
        .w_full()
        .gap(sp(2.0))
        .pt(sp(2.0))
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(
            text("Unlock methods")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary),
        );

    if vs.methods.is_empty() {
        return list.child(
            text("No unlock methods configured yet.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    for m in &vs.methods {
        let is_file = m.kind == SecretsKind::File;
        let day = unseal::format_day(m.created_ms);
        let meta = if day.is_empty() {
            unlock_kind_label(m.kind).to_owned()
        } else {
            format!("{} · added {day}", unlock_kind_label(m.kind))
        };
        let eng_rm = engine.map(str::to_owned);
        let mid = m.id.clone();

        let mut row_el = row()
            .key(format!("{key_base}/method/{}", m.id))
            .w_full()
            .items_center()
            .justify_between()
            .gap(sp(3.0))
            .px(sp(3.0))
            .py(sp(2.0))
            .radius(t.radius_md)
            .fill(if is_file { t.danger_bg } else { t.bg_layer_2 })
            .border(
                1.0,
                if is_file {
                    t.danger_border
                } else {
                    t.border_subtle
                },
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(m.label.clone())
                            .font(text_sm(weight::MEDIUM))
                            .color(if is_file { t.danger } else { t.fg_primary })
                            .truncate()
                            .w_full(),
                    )
                    .child(
                        text(meta)
                            .font(text_xs(weight::NORMAL))
                            .color(if is_file { t.danger } else { t.fg_tertiary })
                            .truncate()
                            .w_full(),
                    ),
            )
            .child(
                button_with(
                    cx,
                    "Remove",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("{key_base}/method/{}/rm", m.id))
                        .disabled(!can_remove),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let Some(ref eng) = eng_rm {
                        s.viewers
                            .secrets
                            .add_conn
                            .ui
                            .remote_vault_statuses
                            .entry(eng.clone())
                            .or_default()
                            .removing_method = Some(mid.clone());
                    } else {
                        s.viewers.secrets.add_conn.ui.local_removing_method = Some(mid.clone());
                    }
                }),
            );
        list = list.child(row_el);
    }

    if vs.methods.len() == 1 {
        list = list.child(
            text("Add another unlock method before removing the last one.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    list
}

fn unlock_devices_section(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let devices = &s.viewers.secrets.unlock_devices;

    let mut card = col()
        .key("secrets/vault-unlock-devices")
        .w_full()
        .gap(sp(2.5))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(sp(2.0))
                .child(
                    text("Machines this device unlocks")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    button_with(
                        cx,
                        if ui.devices_loading {
                            "Refreshing…"
                        } else {
                            "Refresh"
                        },
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key("secrets/vault-unlock-devices/refresh")
                            .disabled(ui.devices_loading),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        unseal::refresh_unlock_devices(s);
                        tx.instant();
                    }),
                ),
        );

    if let Some(err) = &ui.devices_error {
        card = card.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    if devices.is_empty() {
        return card.child(
            text("No other machines use this device to unlock their vault.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    for dev in devices {
        card = card.child(unlock_device_row(s, cx, dev));
    }

    card
}

fn unlock_device_row(s: &State, cx: &mut Cx<State>, dev: &UnlockDevice) -> El {
    let t = tok(cx);
    let busy = s
        .viewers
        .secrets
        .add_conn
        .ui
        .devices_busy_node
        .as_deref()
        == Some(dev.node.as_str());
    let day = unseal::format_day(dev.enrolled_ms);
    let subtitle = if day.is_empty() {
        dev.node.clone()
    } else {
        format!("Enrolled {day}")
    };

    let node_auto = dev.node.clone();
    let next_auto = !dev.auto;
    let node_forget = dev.node.clone();

    row()
        .key(format!("secrets/unlock-dev/{}", dev.node))
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(3.0))
        .px(sp(3.0))
        .py(sp(2.5))
        .radius(t.radius_md)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(dev.name.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .w_full(),
                )
                .child(
                    text(subtitle)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .w_full(),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(sp(3.0))
                .child(
                    row()
                        .items_center()
                        .gap(sp(1.5))
                        .child(
                            text("Unlock automatically")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary),
                        )
                        .child(
                            switch_with(
                                cx,
                                format!("secrets/unlock-dev/{}/auto", dev.node),
                                dev.auto,
                                SwitchProps::default()
                                    .size(SwitchSize::Sm)
                                    .disabled(busy)
                                    .a11y_label(format!("Unlock {} automatically", dev.name)),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                set_device_auto_unlock(s, node_auto.clone(), next_auto, tx);
                            }),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Forget",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("secrets/unlock-dev/{}/forget", dev.node))
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.ui.devices_confirm_forget =
                            Some(node_forget.clone());
                    }),
                ),
        )
}

fn view_seal_confirm_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.viewers.secrets.add_conn.ui;
    let target_engine: Option<Option<String>> = if ui.local_confirm_seal {
        Some(None)
    } else {
        ui.remote_vault_statuses
            .iter()
            .find(|(_, slot)| slot.confirm_seal)
            .map(|(k, _)| Some(k.clone()))
    };
    let open = target_engine.is_some();
    let eng_for_close = target_engine.clone().flatten();
    let eng_for_do = target_engine.clone().flatten();

    let content = col()
        .w_full()
        .gap(sp(3.0))
        .child(dialog_header(vec![
            dialog_title(cx, Some("secrets/vault-seal/title"), "Lock vault now?"),
            dialog_description(
                cx,
                Some("secrets/vault-seal/desc"),
                "Secrets on this machine will be inaccessible until you unlock the vault again.",
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("secrets/vault-seal/cancel"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    clear_confirm_seal(s, eng_for_close.as_deref());
                }),
                button_with(
                    cx,
                    "Lock vault",
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("secrets/vault-seal/confirm"),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    seal_vault(s, eng_for_do.clone(), tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    let eng_modal = target_engine.flatten();
    dialog_with(
        cx,
        "secrets/vault-seal-dialog",
        open,
        content,
        DialogProps::default()
            .max_width(400.0)
            .title_key("secrets/vault-seal/title")
            .description_key("secrets/vault-seal/desc")
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                clear_confirm_seal(s, eng_modal.as_deref());
            }),
    )
}

fn view_remove_method_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.viewers.secrets.add_conn.ui;
    let target: Option<(Option<String>, String)> =
        if let Some(mid) = &ui.local_removing_method {
            Some((None, mid.clone()))
        } else {
            ui.remote_vault_statuses.iter().find_map(|(k, slot)| {
                slot.removing_method
                    .as_ref()
                    .map(|mid| (Some(k.clone()), mid.clone()))
            })
        };
    let open = target.is_some();
    let (eng_opt, method_id) = target.unwrap_or((None, String::new()));

    let eng_cancel = eng_opt.clone();
    let eng_do = eng_opt.clone();
    let mid_do = method_id.clone();

    let content = col()
        .w_full()
        .gap(sp(3.0))
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("secrets/vault-rm-method/title"),
                "Remove unlock method?",
            ),
            dialog_description(
                cx,
                Some("secrets/vault-rm-method/desc"),
                "This unlock method will no longer be able to unseal this vault.",
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("secrets/vault-rm-method/cancel"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    clear_removing_method(s, eng_cancel.as_deref());
                }),
                button_with(
                    cx,
                    "Remove",
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("secrets/vault-rm-method/confirm"),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    remove_method(s, eng_do.clone(), mid_do.clone(), tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "secrets/vault-rm-method-dialog",
        open,
        content,
        DialogProps::default()
            .max_width(400.0)
            .title_key("secrets/vault-rm-method/title")
            .description_key("secrets/vault-rm-method/desc")
            .on_close(move |s: &mut State, _tx: &mut Tx| {
                clear_removing_method(s, eng_opt.as_deref());
            }),
    )
}

fn view_forget_device_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let target = s
        .viewers
        .secrets
        .add_conn
        .ui
        .devices_confirm_forget
        .clone();
    let open = target.is_some();
    let node_id = target.unwrap_or_default();
    let dev_name = s
        .viewers
        .secrets
        .unlock_devices
        .iter()
        .find(|d| d.node == node_id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| node_id.clone());

    let node_do = node_id.clone();
    let name_do = dev_name.clone();

    let content = col()
        .w_full()
        .gap(sp(3.0))
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("secrets/vault-forget-dev/title"),
                format!("Forget {dev_name}?"),
            ),
            dialog_description(
                cx,
                Some("secrets/vault-forget-dev/desc"),
                "This device will delete its key share for that machine and will no longer be able to unlock it.",
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("secrets/vault-forget-dev/cancel"),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.add_conn.ui.devices_confirm_forget = None;
                }),
                button_with(
                    cx,
                    "Forget",
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("secrets/vault-forget-dev/confirm"),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    forget_unlock_device(s, node_do.clone(), name_do.clone(), tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "secrets/vault-forget-dev-dialog",
        open,
        content,
        DialogProps::default()
            .max_width(400.0)
            .title_key("secrets/vault-forget-dev/title")
            .description_key("secrets/vault-forget-dev/desc")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_conn.ui.devices_confirm_forget = None;
            }),
    )
}

fn clear_confirm_seal(s: &mut State, eng: Option<&str>) {
    if let Some(e) = eng {
        if let Some(slot) = s
            .viewers
            .secrets
            .add_conn
            .ui
            .remote_vault_statuses
            .get_mut(e)
        {
            slot.confirm_seal = false;
        }
    } else {
        s.viewers.secrets.add_conn.ui.local_confirm_seal = false;
    }
}

fn clear_removing_method(s: &mut State, eng: Option<&str>) {
    if let Some(e) = eng {
        if let Some(slot) = s
            .viewers
            .secrets
            .add_conn
            .ui
            .remote_vault_statuses
            .get_mut(e)
        {
            slot.removing_method = None;
        }
    } else {
        s.viewers.secrets.add_conn.ui.local_removing_method = None;
    }
}

fn seal_vault(s: &mut State, engine: Option<String>, tx: &mut Tx) {
    clear_confirm_seal(s, engine.as_deref());
    if let Some(ref eng) = engine {
        s.viewers
            .secrets
            .add_conn
            .ui
            .remote_vault_statuses
            .entry(eng.clone())
            .or_default()
            .sealing = true;
    } else {
        s.viewers.secrets.add_conn.ui.local_sealing = true;
    }

    let eng_cb = engine.clone();
    s.rpc
        .call::<methods::VaultSeal>((engine,), move |s, res, tx| {
            if let Some(ref eng) = eng_cb {
                let slot = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .remote_vault_statuses
                    .entry(eng.clone())
                    .or_default();
                slot.sealing = false;
                match res {
                    Ok(status) => {
                        slot.status = Some(status);
                        slot.error = None;
                        push_notice(
                            s,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: "Vault locked".to_owned(),
                                detail: None,
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                    }
                    Err(err) => slot.error = Some(err.message),
                }
            } else {
                s.viewers.secrets.add_conn.ui.local_sealing = false;
                match res {
                    Ok(status) => {
                        s.viewers.secrets.vault_status = Some(status);
                        s.viewers.secrets.revealed.clear();
                        push_notice(
                            s,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: "Vault locked".to_owned(),
                                detail: None,
                                created_ms: 0,
                                expires_ms: None,
                                action_label: None,
                                cancel_label: None,
                            },
                        );
                    }
                    Err(err) => s.viewers.secrets.error = Some(err.message),
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn remove_method(s: &mut State, engine: Option<String>, method_id: String, tx: &mut Tx) {
    clear_removing_method(s, engine.as_deref());
    let eng_cb = engine.clone();
    s.rpc
        .call::<methods::VaultRemoveMethod>((engine, method_id), move |s, res, tx| {
            match res {
                Ok(status) => {
                    if let Some(ref eng) = eng_cb {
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
                        s.viewers.secrets.vault_status = Some(status);
                    }
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: "Unlock method removed".to_owned(),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: err.message,
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn add_device_method(
    s: &mut State,
    engine: Option<String>,
    peer_id: String,
    peer_name: String,
    tx: &mut Tx,
) {
    if let Some(ref eng) = engine {
        s.viewers
            .secrets
            .add_conn
            .ui
            .remote_vault_statuses
            .entry(eng.clone())
            .or_default()
            .adding_peer = true;
    } else {
        s.viewers.secrets.add_conn.ui.local_adding_peer = true;
    }

    let eng_cb = engine.clone();
    s.rpc
        .call::<methods::VaultAddDevice>((engine, peer_id), move |s, res, tx| {
            if let Some(ref eng) = eng_cb {
                s.viewers
                    .secrets
                    .add_conn
                    .ui
                    .remote_vault_statuses
                    .entry(eng.clone())
                    .or_default()
                    .adding_peer = false;
            } else {
                s.viewers.secrets.add_conn.ui.local_adding_peer = false;
            }
            match res {
                Ok(status) => {
                    if let Some(ref eng) = eng_cb {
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
                        s.viewers.secrets.vault_status = Some(status);
                    }
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Enrollment request sent to {peer_name}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Error,
                            text: err.message,
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn set_device_auto_unlock(s: &mut State, node: String, auto: bool, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.devices_busy_node = Some(node.clone());
    if let Some(d) = s
        .viewers
        .secrets
        .unlock_devices
        .iter_mut()
        .find(|d| d.node == node)
    {
        d.auto = auto;
    }
    s.rpc
        .call::<methods::VaultSetAutoUnlock>((node, auto), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.devices_busy_node = None;
            if let Err(err) = res {
                s.viewers.secrets.add_conn.ui.devices_error = Some(err.message);
                unseal::refresh_unlock_devices(s);
            }
            tx.instant();
        });
    tx.instant();
}

fn forget_unlock_device(s: &mut State, node: String, name: String, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.devices_confirm_forget = None;
    s.viewers.secrets.add_conn.ui.devices_busy_node = Some(node.clone());
    let node_cb = node.clone();
    s.rpc
        .call::<methods::VaultForgetNode>((node,), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.devices_busy_node = None;
            match res {
                Ok(()) => {
                    s.viewers
                        .secrets
                        .unlock_devices
                        .retain(|d| d.node != node_cb);
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Forgot {name}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    s.viewers.secrets.add_conn.ui.devices_error = Some(err.message);
                }
            }
            tx.instant();
        });
    tx.instant();
}
