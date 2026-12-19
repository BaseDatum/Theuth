//! Secrets Vault Settings tab (`Vault`, `Secret display cards`, `Batched approvals`,
//! `External secrets`, and `Connections`).
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/SettingsTab.tsx`.
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::badge::{BadgeVariant, badge};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::types::{BwLogin, ConnInfo, ConnStatus};

use super::VaultTab;
use super::add_connection::{ActiveConnAction, open_modal};
use super::conn_settings::{
    ask_switches, conn_settings_panel, external_settings_panel, secret_batch_settings_panel,
    secret_display_settings_panel, view_remove_confirm_dialog,
};
use super::labels::{backend_label, status_detail, status_label};
use super::unlock_card::{init_login_card, view_conn_unlock, view_login_card};
use super::vault_settings;

/// Frozen seam signature: renders the Settings tab inside the Secrets Vault screen.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);

    let inner = col()
        .key("secrets/settings-tab/inner")
        .w_full()
        .max_w(760.0)
        .gap(sp(5.0))
        .child(
            col()
                .w_full()
                .gap(sp(2.0))
                .child(
                    text("Vault")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(vault_settings::view(s, cx)),
        )
        .child(secret_display_settings_panel(s, cx))
        .child(secret_batch_settings_panel(s, cx))
        .child(external_settings_panel(s, cx))
        .child(connections_section(s, cx))
        .child(view_remove_confirm_dialog(s, cx));

    col()
        .key("secrets/settings-tab")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .padding(sp(6.0))
        .scroll(ScrollSpec::default())
        .child(inner)
}

fn connections_section(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let conns = &s.viewers.secrets.connections;

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(2.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Connections")
                        .font(text_sm(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text("External secret managers connected to this machine.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .child(
                    button_with(
                        cx,
                        "View secrets",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                            .key("secrets/settings-tab/back-to-secrets"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.active_tab = VaultTab::Secrets;
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::plus(14.0, t.primary_foreground),
                            text: "Add connection".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                            .key("secrets/settings-tab/add-conn")
                            .has_svg(true),
                    )
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        open_modal(s);
                        tx.instant();
                    }),
                ),
        );

    let mut section = col()
        .key("secrets/settings-tab/connections")
        .w_full()
        .gap(sp(3.0))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(header);

    if conns.is_empty() {
        return section.child(
            col()
                .w_full()
                .items_center()
                .gap(sp(2.0))
                .py(sp(5.0))
                .child(icons::key_round(20.0, t.fg_tertiary))
                .child(
                    text("No external secret managers connected yet.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    let mut list = col().w_full().gap(sp(2.5));
    for info in conns {
        list = list.child(connection_row(s, cx, info));
    }

    section.child(list)
}

fn connection_row(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let t = tok(cx);
    let is_open = s.viewers.secrets.conn_settings_open.as_deref() == Some(info.conn.as_str());
    let is_bw = info.backend == "bw";
    let status_text = status_label(&info.status);
    let detail = status_detail(&info.status);

    let dot_color = match &info.status {
        ConnStatus::Ready => t.success,
        ConnStatus::Locked | ConnStatus::LoggedOut | ConnStatus::Expired { .. } => t.warning,
        ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => t.danger,
    };
    let badge_variant = match &info.status {
        ConnStatus::Ready => BadgeVariant::Secondary,
        ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => BadgeVariant::Destructive,
        _ => BadgeVariant::Outline,
    };
    let icon = if info.backend == "aws" {
        icons::cloud(15.0, t.fg_secondary)
    } else {
        icons::key_round(15.0, t.fg_secondary)
    };

    let mut controls = row().items_center().gap(sp(1.5));
    if is_bw {
        match &info.status {
            ConnStatus::LoggedOut => {
                let conn = info.conn.clone();
                let email = info
                    .summary
                    .split(" · ")
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let login_m = info.login.unwrap_or(BwLogin::ApiKey);
                controls = controls.child(
                    button_with(
                        cx,
                        "Log in",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key(format!("secrets/settings-conn/{}/login", info.conn)),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        init_login_card(s, &email, login_m, "");
                        s.viewers.secrets.add_conn.ui.active_conn_action =
                            Some(ActiveConnAction::Login {
                                conn: conn.clone(),
                                email: email.clone(),
                            });
                    }),
                );
            }
            ConnStatus::Locked => {
                let conn = info.conn.clone();
                let account = info.summary.clone();
                controls = controls.child(
                    button_with(
                        cx,
                        "Unlock",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key(format!("secrets/settings-conn/{}/unlock", info.conn)),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.ui.active_conn_action =
                            Some(ActiveConnAction::Unlock {
                                conn: conn.clone(),
                                account: account.clone(),
                            });
                    }),
                );
            }
            _ => {}
        }
    }

    let conn_toggle = info.conn.clone();
    controls = controls
        .child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: if is_open {
                        icons::chevron_down(13.0, t.foreground)
                    } else {
                        icons::chevron_right(13.0, t.foreground)
                    },
                    text: "Settings".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("secrets/settings-conn/{}/toggle", info.conn))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.viewers.secrets.conn_settings_open.as_deref() == Some(conn_toggle.as_str()) {
                    s.viewers.secrets.conn_settings_open = None;
                } else {
                    s.viewers.secrets.conn_settings_open = Some(conn_toggle.clone());
                }
            }),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::trash_2(13.0, t.fg_secondary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("secrets/settings-conn/{}/rm", info.conn))
                    .a11y_label(format!("Remove connection {}", info.conn)),
            )
            .on_press({
                let conn_rm = info.conn.clone();
                move |s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.add_conn.ui.conn_confirm_remove = Some(conn_rm.clone());
                }
            }),
        );

    let top_row = row()
        .w_full()
        .items_start()
        .justify_between()
        .gap(sp(3.0))
        .child(
            row()
                .items_start()
                .gap(sp(2.0))
                .grow(1.0)
                .min_w(0.0)
                .child(el().pt(2.0).child(icon))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .gap(sp(2.0))
                                .child(
                                    text(info.conn.clone())
                                        .font(text_sm(weight::MEDIUM))
                                        .color(t.fg_primary)
                                        .truncate(),
                                )
                                .child(
                                    text(backend_label(&info.backend).to_owned())
                                        .font(text_xs(weight::NORMAL))
                                        .color(t.fg_tertiary),
                                )
                                .child(
                                    row()
                                        .items_center()
                                        .gap(4.0)
                                        .child(el().size(6.0, 6.0).radius(9999.0).fill(dot_color))
                                        .child(badge(cx, status_text, badge_variant)),
                                ),
                        )
                        .child(
                            text(info.summary.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        ),
                ),
        )
        .child(controls);

    let mut card = col()
        .key(format!("secrets/settings-conn/{}", info.conn))
        .w_full()
        .gap(sp(2.5))
        .padding(sp(3.0))
        .radius(t.radius_md)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(top_row);

    if let Some(d) = detail.filter(|d| !d.is_empty()) {
        card = card.child(
            text(d.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.warning)
                .w_full()
                .wrap(),
        );
    }

    match &s.viewers.secrets.add_conn.ui.active_conn_action {
        Some(ActiveConnAction::Login { conn, email }) if conn == &info.conn => {
            card = card.child(view_login_card(s, cx, conn, email, false));
        }
        Some(ActiveConnAction::Unlock { conn, account }) if conn == &info.conn => {
            card = card.child(view_conn_unlock(s, cx, conn, account, None, false));
        }
        _ => {}
    }

    card = card.child(ask_switches(s, cx, info));

    if is_open {
        card = card.child(conn_settings_panel(s, cx, info));
    }

    card
}
