//! External secret connection settings (`AskSwitches`, D20 `ConnSettingsPanel` & `ConnSettingsCards`),
//! `ExternalSettingsPanel`, `SecretDisplaySettingsPanel`, and `SecretBatchSettingsPanel`.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/ConnSettings.tsx`.
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Cx, El, InputMode, Tx, col, el, row, text};
use serde_json::json;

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
use crate::ui::input::{InputProps, input_with};
use crate::ui::select::{SelectOption, SelectProps, SelectSize, select_with};
use crate::ui::switch::{SwitchProps, SwitchSize, switch_with};
use crate::wire::methods;
use crate::wire::types::{
    BwLogin, ConnInfo, ConnSettings, ConnStatus, SecretUxSettings, WriteScope,
};

use super::add_connection::{ActiveConnAction, ConnNumEdits};
use super::labels::{Direction, always_ask_key, backend_label, status_detail, status_label};
use super::unlock_card::{init_login_card, upsert_conn_info, view_conn_unlock, view_login_card};
use super::unseal;

struct FlagSpec {
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    bw_only: bool,
    get: fn(&ConnSettings) -> bool,
}

const ACCESS_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        key: "allow_reveal",
        label: "Allow Reveal in Secrets view",
        desc: "Let the owner reveal plaintext values from this connection in the UI.",
        bw_only: false,
        get: |s| s.allow_reveal,
    },
    FlagSpec {
        key: "mcp_config_refs",
        label: "Expand references in MCP config",
        desc: "Allow {{secret:…}} references from this connection in mcp/*.json when read is not always-ask.",
        bw_only: false,
        get: |s| s.mcp_config_refs,
    },
    FlagSpec {
        key: "allow_permanent_delete",
        label: "Allow permanent deletion",
        desc: "Allow deletes that skip the recovery window / trash.",
        bw_only: false,
        get: |s| s.allow_permanent_delete,
    },
];

const SESSION_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        key: "remember_unlock",
        label: "Remember unlock across restarts",
        desc: "Seal the Bitwarden user key in the local vault so restarts need no master password.",
        bw_only: true,
        get: |s| s.remember_unlock,
    },
    FlagSpec {
        key: "lock_on_sleep",
        label: "Lock on sleep or screen lock",
        desc: "Drop the unlocked Bitwarden key when this machine sleeps or locks.",
        bw_only: true,
        get: |s| s.lock_on_sleep,
    },
    FlagSpec {
        key: "agent_may_request_login",
        label: "Allow agents to request login",
        desc: "Raise a login prompt when an agent needs a logged-out connection instead of failing immediately.",
        bw_only: true,
        get: |s| s.agent_may_request_login,
    },
];

const FIELD_SEND_FLAGS: &[FlagSpec] = &[
    FlagSpec {
        key: "expose_totp_seed",
        label: "Expose TOTP seed (#totp-seed)",
        desc: "Allow expanding the raw TOTP secret seed in addition to the current 6-digit code.",
        bw_only: true,
        get: |s| s.expose_totp_seed,
    },
    FlagSpec {
        key: "expose_password_history",
        label: "Expose password history",
        desc: "Allow reading previous passwords via #password:-N.",
        bw_only: true,
        get: |s| s.expose_password_history,
    },
    FlagSpec {
        key: "send_owner_only",
        label: "Owner-only Send approvals",
        desc: "Require the owner in person to approve creating a Bitwarden Send.",
        bw_only: true,
        get: |s| s.send_owner_only,
    },
    FlagSpec {
        key: "send_link_to_agent",
        label: "Return Send link to agent",
        desc: "Include the generated Send URL in the tool receipt returned to the agent.",
        bw_only: true,
        get: |s| s.send_link_to_agent,
    },
    FlagSpec {
        key: "manage_all_sends",
        label: "Manage all Bitwarden Sends",
        desc: "Allow listing and revoking Sends that theuth did not create.",
        bw_only: true,
        get: |s| s.manage_all_sends,
    },
];

/// Sync `TextEdit` number buffers when `SecretUxSettings` loads or updates.
pub fn sync_ux_num_edits(s: &mut State, cfg: &SecretUxSettings) {
    let edits = &mut s.viewers.secrets.add_conn.ui.ux_num_edits;
    edits
        .reveal_timeout
        .replace_text(cfg.reveal_timeout_secs.to_string());
    edits
        .clipboard_clear
        .replace_text(cfg.clipboard_clear_secs.to_string());
    edits.card_ttl.replace_text(cfg.card_ttl_secs.to_string());
    edits
        .batch_idle
        .replace_text(cfg.batch_idle_secs.to_string());
    edits
        .batch_max
        .replace_text(cfg.batch_max_secs.to_string());
}

/// Sync per-connection number `TextEdit` buffers from `ConnInfo` list.
pub fn sync_conn_num_edits(s: &mut State, conns: &[ConnInfo]) {
    let map = &mut s.viewers.secrets.add_conn.ui.conn_num_edits;
    for c in conns {
        let entry = map.entry(c.conn.clone()).or_insert_with(ConnNumEdits::default);
        entry
            .delete_recovery_days
            .replace_text(c.settings.delete_recovery_days.to_string());
        entry
            .lock_after_idle_mins
            .replace_text((c.settings.lock_after_idle_secs / 60).to_string());
    }
}

/// Frozen seam signature: renders the full settings view for a single external connection `conn_id`.
pub fn view(s: &State, cx: &mut Cx<State>, conn_id: &str) -> El {
    let t = tok(cx);
    let Some(info) = s
        .viewers
        .secrets
        .connections
        .iter()
        .find(|c| c.conn == conn_id)
    else {
        return col()
            .key(format!("secrets/conn-settings/missing/{conn_id}"))
            .w_full()
            .padding(sp(4.0))
            .radius(t.radius_lg)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                text(format!("Connection \"{conn_id}\" not found."))
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_secondary),
            );
    };

    let is_bw = info.backend == "bw";
    let status_text = status_label(&info.status);
    let detail = status_detail(&info.status);
    let dot_color = status_dot_color(t, &info.status);
    let badge_variant = match &info.status {
        ConnStatus::Ready => BadgeVariant::Secondary,
        ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => BadgeVariant::Destructive,
        _ => BadgeVariant::Outline,
    };

    let icon = if info.backend == "aws" {
        icons::cloud(16.0, t.fg_secondary)
    } else {
        icons::key_round(16.0, t.fg_secondary)
    };

    let mut action_btns = row().items_center().gap(sp(2.0));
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
                action_btns = action_btns.child(
                    button_with(
                        cx,
                        "Log in",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                            .key(format!("secrets/conn/{}/login-btn", info.conn)),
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
                action_btns = action_btns.child(
                    button_with(
                        cx,
                        "Unlock",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                            .key(format!("secrets/conn/{}/unlock-btn", info.conn)),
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
            ConnStatus::Ready => {
                let conn = info.conn.clone();
                let lock_tag = format!("{}:lock", info.conn);
                let busy = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .conn_busy_key
                    .as_deref()
                    == Some(lock_tag.as_str());
                action_btns = action_btns.child(
                    button_with(
                        cx,
                        if busy { "Locking…" } else { "Lock" },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key(format!("secrets/conn/{}/lock-btn", info.conn))
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        lock_connection(s, conn.clone(), tx);
                    }),
                );
            }
            _ => {}
        }
    }

    let conn_rm = info.conn.clone();
    action_btns = action_btns.child(
        button_with(
            cx,
            "Remove",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("secrets/conn/{}/remove-btn", info.conn)),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.viewers.secrets.add_conn.ui.conn_confirm_remove = Some(conn_rm.clone());
        }),
    );

    let header = row()
        .w_full()
        .items_start()
        .justify_between()
        .gap(sp(3.0))
        .child(
            row()
                .items_start()
                .gap(sp(2.5))
                .grow(1.0)
                .min_w(0.0)
                .child(el().pt(2.0).child(icon))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .gap(sp(2.0))
                                .child(
                                    text(info.conn.clone())
                                        .font(text_sm(weight::SEMIBOLD))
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
                                        .child(el().size(7.0, 7.0).radius(9999.0).fill(dot_color))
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
        .child(action_btns);

    let mut root = col()
        .key(format!("secrets/conn-settings/{}", info.conn))
        .w_full()
        .gap(sp(4.0))
        .child(header);

    if let Some(d) = detail.filter(|d| !d.is_empty()) {
        root = root.child(
            row()
                .w_full()
                .items_start()
                .gap(sp(2.0))
                .padding(sp(2.5))
                .radius(t.radius_md)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(el().pt(1.0).child(icons::triangle_alert(14.0, t.warning)))
                .child(
                    text(d.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.warning)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    if let Some(err) = s.viewers.secrets.add_conn.ui.conn_error.get(&info.conn) {
        root = root.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    // Inline LoginCard or UnlockCard when triggered on this connection.
    match &s.viewers.secrets.add_conn.ui.active_conn_action {
        Some(ActiveConnAction::Login { conn, email }) if conn == &info.conn => {
            root = root.child(view_login_card(s, cx, conn, email, false));
        }
        Some(ActiveConnAction::Unlock { conn, account }) if conn == &info.conn => {
            root = root.child(view_conn_unlock(s, cx, conn, account, None, false));
        }
        _ => {}
    }

    root = root
        .child(
            col()
                .w_full()
                .gap(sp(2.0))
                .padding(sp(3.5))
                .radius(t.radius_lg)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    text("Always ask before")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_secondary),
                )
                .child(ask_switches(s, cx, info)),
        )
        .child(conn_settings_cards(s, cx, info))
        .child(view_remove_confirm_dialog(s, cx));

    root
}

/// Renders the `AskSwitches` row (`read`, `write`, `delete`, plus `send` for Bitwarden).
pub fn ask_switches(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let t = tok(cx);
    let busy_key = s.viewers.secrets.add_conn.ui.conn_busy_key.as_deref();

    let mut dirs: Vec<(Direction, &str, bool)> = vec![
        (Direction::Read, "Read", info.ask.read),
        (Direction::Write, "Write", info.ask.write),
        (Direction::Delete, "Delete", info.ask.delete),
    ];
    if info.backend == "bw" {
        dirs.push((Direction::Send, "Send", info.ask.send.unwrap_or(true)));
    }

    let mut strip = row().w_full().items_center().flex_wrap().gap(sp(4.0));
    for (dir, label, checked) in dirs {
        let ask_key = always_ask_key(&info.backend, &info.conn, dir);
        let busy_tag = format!("{}:ask:{}", info.conn, dir.as_str());
        let is_busy = busy_key == Some(busy_tag.as_str());
        let conn_name = info.conn.clone();
        let next = !checked;

        strip = strip.child(
            row()
                .items_center()
                .gap(sp(1.5))
                .child(
                    switch_with(
                        cx,
                        format!("secrets/ask/{}/{}", info.conn, dir.as_str()),
                        checked,
                        SwitchProps::default()
                            .size(SwitchSize::Sm)
                            .disabled(is_busy)
                            .a11y_label(format!("Always ask on {} for {}", dir.as_str(), info.conn)),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        set_ask_flag(
                            s,
                            conn_name.clone(),
                            dir,
                            ask_key.clone(),
                            next,
                            busy_tag.clone(),
                            tx,
                        );
                    }),
                )
                .child(
                    text(label)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    strip
}

/// Flat settings disclosure panel (`ConnSettingsPanel` in `ConnSettings.tsx`, used in `SettingsTab`).
pub fn conn_settings_panel(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let t = tok(cx);
    let is_bw = info.backend == "bw";

    let mut body = col()
        .key(format!("secrets/conn-panel/{}", info.conn))
        .w_full()
        .gap(sp(2.5))
        .pt(sp(3.0))
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    for spec in ACCESS_FLAGS
        .iter()
        .chain(SESSION_FLAGS.iter())
        .chain(FIELD_SEND_FLAGS.iter())
    {
        if spec.bw_only && !is_bw {
            continue;
        }
        body = body.child(conn_flag_row(s, cx, info, spec));
    }

    if !is_bw {
        body = body.child(aws_recovery_days_row(s, cx, info));
    } else {
        body = body
            .child(bw_idle_lock_row(s, cx, info))
            .child(bw_write_scope_row(s, cx, info));
    }

    if let Some(err) = s.viewers.secrets.add_conn.ui.conn_error.get(&info.conn) {
        body = body.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    body
}

/// Grouped 3-section cards (`ConnSettingsCards` in `ConnSettings.tsx`).
pub fn conn_settings_cards(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let is_bw = info.backend == "bw";
    let mut cards = col().w_full().gap(sp(3.5));

    // Card 1: Access & Deletion
    let mut access_rows: Vec<El> = ACCESS_FLAGS
        .iter()
        .filter(|f| !f.bw_only || is_bw)
        .map(|f| conn_flag_row(s, cx, info, f))
        .collect();
    if !is_bw {
        access_rows.push(aws_recovery_days_row(s, cx, info));
    } else {
        access_rows.push(bw_write_scope_row(s, cx, info));
    }
    cards = cards.child(settings_card(cx, "Access & Deletion", access_rows));

    // Card 2 & 3: Bitwarden only
    if is_bw {
        let mut session_rows: Vec<El> = SESSION_FLAGS
            .iter()
            .map(|f| conn_flag_row(s, cx, info, f))
            .collect();
        session_rows.push(bw_idle_lock_row(s, cx, info));
        cards = cards.child(settings_card(cx, "Session & Vault Lock", session_rows));

        let send_rows: Vec<El> = FIELD_SEND_FLAGS
            .iter()
            .map(|f| conn_flag_row(s, cx, info, f))
            .collect();
        cards = cards.child(settings_card(cx, "Fields & Bitwarden Sends", send_rows));
    }

    cards
}

/// Harness-wide `ExternalSettingsPanel` (`copy_link_needs_press`).
pub fn external_settings_panel(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let checked = ui
        .ext_settings
        .as_ref()
        .map(|e| e.copy_link_needs_press)
        .unwrap_or(true);
    let busy = ui.ext_busy || ui.ext_loading;

    let mut body = col().w_full().gap(sp(2.0)).child(setting_toggle_row(
        cx,
        "secrets/ext/copy-link-press",
        "Require button press to copy Send links",
        "When on, copying a Bitwarden Send link from a non-press caller raises an approval card.",
        checked,
        busy,
        move |s: &mut State, tx: &mut Tx| {
            set_external_bool(s, "copy_link_needs_press", !checked, tx);
        },
    ));

    if let Some(err) = &ui.ext_error {
        body = body.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    settings_card(cx, "External secrets", vec![body])
}

/// `SecretDisplaySettingsPanel` (`allow_vault_show`, `reveal_timeout_secs`, `clipboard_clear_secs`, `card_ttl_secs`).
pub fn secret_display_settings_panel(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;
    let cfg = ui.ux_settings.as_ref();
    let allow_show = cfg.map(|c| c.allow_vault_show).unwrap_or(true);
    let busy_key = ui.ux_busy.as_deref();

    let mut rows = vec![
        setting_toggle_row(
            cx,
            "secrets/ux/allow-vault-show",
            "Allow displaying local vault secrets",
            "Let secret_show render local vault values on a temporary card.",
            allow_show,
            busy_key == Some("allow_vault_show"),
            move |s: &mut State, tx: &mut Tx| {
                set_ux_setting(s, "allow_vault_show", json!(!allow_show), tx);
            },
        ),
        ux_number_row(
            cx,
            "secrets/ux/reveal-timeout",
            "Reveal timeout (seconds)",
            "Seconds a revealed secret stays visible before auto-hiding (5–120).",
            &ui.ux_num_edits.reveal_timeout,
            busy_key == Some("reveal_timeout_secs"),
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.ux_num_edits.reveal_timeout,
            |s: &mut State, tx: &mut Tx| {
                commit_ux_number(s, "reveal_timeout_secs", 5, 120, tx);
            },
        ),
        ux_number_row(
            cx,
            "secrets/ux/clipboard-clear",
            "Clipboard clear timeout (seconds)",
            "Seconds before a copied secret is cleared from the clipboard (5–300).",
            &ui.ux_num_edits.clipboard_clear,
            busy_key == Some("clipboard_clear_secs"),
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.ux_num_edits.clipboard_clear,
            |s: &mut State, tx: &mut Tx| {
                commit_ux_number(s, "clipboard_clear_secs", 5, 300, tx);
            },
        ),
        ux_number_row(
            cx,
            "secrets/ux/card-ttl",
            "Display card lifetime (seconds)",
            "Time-to-live of an in-memory secret_show card grant (30–3600).",
            &ui.ux_num_edits.card_ttl,
            busy_key == Some("card_ttl_secs"),
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.ux_num_edits.card_ttl,
            |s: &mut State, tx: &mut Tx| {
                commit_ux_number(s, "card_ttl_secs", 30, 3600, tx);
            },
        ),
    ];

    if let Some(err) = &ui.ux_error {
        rows.push(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    settings_card(cx, "Secret display cards", rows)
}

/// `SecretBatchSettingsPanel` (`batch_approvals_enabled`, `batch_idle_secs`, `batch_max_secs`, `allow_session_remember`).
pub fn secret_batch_settings_panel(s: &State, cx: &mut Cx<State>) -> El {
    let ui = &s.viewers.secrets.add_conn.ui;
    let cfg = ui.ux_settings.as_ref();
    let batch_on = cfg.map(|c| c.batch_approvals_enabled).unwrap_or(true);
    let remember_on = cfg.map(|c| c.allow_session_remember).unwrap_or(true);
    let busy_key = ui.ux_busy.as_deref();

    let rows = vec![
        setting_toggle_row(
            cx,
            "secrets/ux/batch-enabled",
            "Coalesce rapid secret-read approvals",
            "Group rapid secret reads from the same turn into a single approval card.",
            batch_on,
            busy_key == Some("batch_approvals_enabled"),
            move |s: &mut State, tx: &mut Tx| {
                set_ux_setting(s, "batch_approvals_enabled", json!(!batch_on), tx);
            },
        ),
        ux_number_row(
            cx,
            "secrets/ux/batch-idle",
            "Batch idle window (seconds)",
            "Wait after the last arrival before presenting the batch (0–30).",
            &ui.ux_num_edits.batch_idle,
            !batch_on || busy_key == Some("batch_idle_secs"),
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.ux_num_edits.batch_idle,
            |s: &mut State, tx: &mut Tx| {
                commit_ux_number(s, "batch_idle_secs", 0, 30, tx);
            },
        ),
        ux_number_row(
            cx,
            "secrets/ux/batch-max",
            "Batch max window (seconds)",
            "Maximum wait from first arrival before presenting the batch (5–120).",
            &ui.ux_num_edits.batch_max,
            !batch_on || busy_key == Some("batch_max_secs"),
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.ux_num_edits.batch_max,
            |s: &mut State, tx: &mut Tx| {
                commit_ux_number(s, "batch_max_secs", 5, 120, tx);
            },
        ),
        setting_toggle_row(
            cx,
            "secrets/ux/session-remember",
            "Allow \"Don't ask again this session\"",
            "Offer a session-scoped remember toggle inside batch approval cards.",
            remember_on,
            busy_key == Some("allow_session_remember"),
            move |s: &mut State, tx: &mut Tx| {
                set_ux_setting(s, "allow_session_remember", json!(!remember_on), tx);
            },
        ),
    ];

    settings_card(cx, "Batched secret-read approvals", rows)
}

/// Remove connection confirmation dialog (`RemoveSecretConnection`).
pub fn view_remove_confirm_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let target = s.viewers.secrets.add_conn.ui.conn_confirm_remove.clone();
    let open = target.is_some();
    let conn_name = target.clone().unwrap_or_default();
    let busy = s.viewers.secrets.add_conn.ui.conn_removing.is_some();

    let conn_do = conn_name.clone();
    let content = col()
        .w_full()
        .gap(sp(3.0))
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("secrets/conn-remove/title"),
                format!("Remove connection \"{conn_name}\"?"),
            ),
            dialog_description(
                cx,
                Some("secrets/conn-remove/desc"),
                "This removes the connection configuration and drops any cached session keys on this machine. Secrets in your external manager are not deleted.",
            ),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key("secrets/conn-remove/cancel")
                        .disabled(busy),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.add_conn.ui.conn_confirm_remove = None;
                }),
                button_with(
                    cx,
                    if busy { "Removing…" } else { "Remove" },
                    ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                        .key("secrets/conn-remove/confirm")
                        .disabled(busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    remove_connection(s, conn_do.clone(), tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "secrets/conn-remove-dialog",
        open,
        content,
        DialogProps::default()
            .max_width(420.0)
            .title_key("secrets/conn-remove/title")
            .description_key("secrets/conn-remove/desc")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_conn.ui.conn_confirm_remove = None;
            }),
    )
}

fn settings_card(cx: &Cx<State>, heading: &str, rows: Vec<El>) -> El {
    let t = tok(cx);
    col()
        .w_full()
        .gap(sp(2.5))
        .padding(sp(4.0))
        .radius(t.radius_lg)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            text(heading.to_owned())
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(col().w_full().gap(sp(2.5)).children(rows))
}

fn setting_toggle_row(
    cx: &Cx<State>,
    key: &str,
    label: &str,
    desc: &str,
    checked: bool,
    disabled: bool,
    on_toggle: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .items_start()
        .justify_between()
        .gap(sp(4.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(label.to_owned())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(desc.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            el().pt(2.0).child(
                switch_with(
                    cx,
                    key,
                    checked,
                    SwitchProps::default()
                        .size(SwitchSize::Sm)
                        .disabled(disabled)
                        .a11y_label(label),
                )
                .on_press(on_toggle),
            ),
        )
}

#[allow(clippy::too_many_arguments)]
fn ux_number_row(
    cx: &Cx<State>,
    key: &str,
    label: &str,
    desc: &str,
    edit: &rune::TextEdit,
    disabled: bool,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut rune::TextEdit + 'static,
    on_commit: impl Fn(&mut State, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(4.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(label.to_owned())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap(),
                )
                .child(
                    text(desc.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(
            el().w(84.0).child(
                input_with(
                    cx,
                    key,
                    edit,
                    InputProps::default()
                        .disabled(disabled)
                        .input_mode(InputMode::Numeric)
                        .a11y_label(label),
                )
                .on_edit(on_edit)
                .on_focus_lost(on_commit.clone())
                .on_submit(on_commit),
            ),
        )
}

fn conn_flag_row(s: &State, cx: &mut Cx<State>, info: &ConnInfo, spec: &FlagSpec) -> El {
    let checked = (spec.get)(&info.settings);
    let busy_tag = format!("{}:{}", info.conn, spec.key);
    let is_busy = s.viewers.secrets.add_conn.ui.conn_busy_key.as_deref() == Some(busy_tag.as_str());
    let conn = info.conn.clone();
    let key_name = spec.key;

    setting_toggle_row(
        cx,
        &format!("secrets/conn-flag/{}/{}", info.conn, spec.key),
        spec.label,
        spec.desc,
        checked,
        is_busy,
        move |s: &mut State, tx: &mut Tx| {
            set_conn_setting(s, conn.clone(), key_name, json!(!checked), tx);
        },
    )
}

fn aws_recovery_days_row(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let default_edit = rune::TextEdit::new(info.settings.delete_recovery_days.to_string());
    let edit = s
        .viewers
        .secrets
        .add_conn
        .ui
        .conn_num_edits
        .get(&info.conn)
        .map(|e| &e.delete_recovery_days)
        .unwrap_or(&default_edit);
    let busy_tag = format!("{}:delete_recovery_days", info.conn);
    let is_busy = s.viewers.secrets.add_conn.ui.conn_busy_key.as_deref() == Some(busy_tag.as_str());
    let conn_e = info.conn.clone();
    let conn_c = info.conn.clone();

    ux_number_row(
        cx,
        &format!("secrets/conn-num/{}/delete_recovery_days", info.conn),
        "Delete recovery window (days)",
        "AWS Secrets Manager recovery window before permanent deletion (7–30 days).",
        edit,
        is_busy,
        move |s: &mut State| {
            &mut s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .entry(conn_e.clone())
                .or_default()
                .delete_recovery_days
        },
        move |s: &mut State, tx: &mut Tx| {
            let raw = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .get(&conn_c)
                .map(|e| e.delete_recovery_days.text.trim().to_owned())
                .unwrap_or_default();
            let parsed = raw.parse::<u64>().unwrap_or(30).clamp(7, 30);
            if let Some(entry) = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .get_mut(&conn_c)
            {
                entry.delete_recovery_days.replace_text(parsed.to_string());
            }
            set_conn_setting(s, conn_c.clone(), "delete_recovery_days", json!(parsed), tx);
        },
    )
}

fn bw_idle_lock_row(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let default_edit = rune::TextEdit::new((info.settings.lock_after_idle_secs / 60).to_string());
    let edit = s
        .viewers
        .secrets
        .add_conn
        .ui
        .conn_num_edits
        .get(&info.conn)
        .map(|e| &e.lock_after_idle_mins)
        .unwrap_or(&default_edit);
    let busy_tag = format!("{}:lock_after_idle_secs", info.conn);
    let is_busy = s.viewers.secrets.add_conn.ui.conn_busy_key.as_deref() == Some(busy_tag.as_str());
    let conn_e = info.conn.clone();
    let conn_c = info.conn.clone();

    ux_number_row(
        cx,
        &format!("secrets/conn-num/{}/lock_after_idle_secs", info.conn),
        "Auto-lock after idle (minutes)",
        "Lock this Bitwarden connection after inactivity; 0 locks only on quit.",
        edit,
        is_busy,
        move |s: &mut State| {
            &mut s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .entry(conn_e.clone())
                .or_default()
                .lock_after_idle_mins
        },
        move |s: &mut State, tx: &mut Tx| {
            let raw = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .get(&conn_c)
                .map(|e| e.lock_after_idle_mins.text.trim().to_owned())
                .unwrap_or_default();
            let mins = raw.parse::<u64>().unwrap_or(15).min(1440);
            if let Some(entry) = s
                .viewers
                .secrets
                .add_conn
                .ui
                .conn_num_edits
                .get_mut(&conn_c)
            {
                entry.lock_after_idle_mins.replace_text(mins.to_string());
            }
            set_conn_setting(
                s,
                conn_c.clone(),
                "lock_after_idle_secs",
                json!(mins * 60),
                tx,
            );
        },
    )
}

fn bw_write_scope_row(s: &State, cx: &mut Cx<State>, info: &ConnInfo) -> El {
    let t = tok(cx);
    let current = match info.settings.write_scope {
        WriteScope::Personal => "personal",
        WriteScope::PersonalAndOrg => "personal_and_org",
    };
    let busy_tag = format!("{}:write_scope", info.conn);
    let is_busy = s.viewers.secrets.add_conn.ui.conn_busy_key.as_deref() == Some(busy_tag.as_str());
    let conn = info.conn.clone();

    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(4.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Write scope")
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_primary),
                )
                .child(
                    text("Whether writes may target organisation collections.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        )
        .child(select_with(
            s,
            cx,
            format!("secrets/conn-scope/{}", info.conn),
            Some(current),
            vec![
                SelectOption::new("personal", "Personal only").into(),
                SelectOption::new("personal_and_org", "Personal and orgs").into(),
            ],
            SelectProps::default()
                .size(SelectSize::Sm)
                .width(172.0)
                .disabled(is_busy),
            move |s: &mut State, val: String, tx: &mut Tx| {
                set_conn_setting(s, conn.clone(), "write_scope", json!(val), tx);
            },
        ))
}

fn status_dot_color(t: &crate::theme::Tok, status: &ConnStatus) -> rune::Color {
    match status {
        ConnStatus::Ready => t.success,
        ConnStatus::Locked | ConnStatus::LoggedOut | ConnStatus::Expired { .. } => t.warning,
        ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => t.danger,
    }
}

fn set_ask_flag(
    s: &mut State,
    conn: String,
    dir: Direction,
    ask_key: String,
    on: bool,
    busy_tag: String,
    tx: &mut Tx,
) {
    s.viewers.secrets.add_conn.ui.conn_busy_key = Some(busy_tag);
    s.viewers.secrets.add_conn.ui.conn_error.remove(&conn);

    // Optimistic update
    if let Some(c) = s.viewers.secrets.connections.iter_mut().find(|c| c.conn == conn) {
        match dir {
            Direction::Read => c.ask.read = on,
            Direction::Write => c.ask.write = on,
            Direction::Delete => c.ask.delete = on,
            Direction::Send => c.ask.send = Some(on),
        }
    }

    let conn_cb = conn.clone();
    s.rpc
        .call::<methods::SetAlwaysAsk>((None, ask_key, on), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.conn_busy_key = None;
            if let Err(err) = res {
                s.viewers
                    .secrets
                    .add_conn
                    .ui
                    .conn_error
                    .insert(conn_cb, err.message);
                unseal::refresh_connections(s);
            }
            tx.instant();
        });
    tx.instant();
}

fn set_conn_setting(
    s: &mut State,
    conn: String,
    key: &'static str,
    value: serde_json::Value,
    tx: &mut Tx,
) {
    s.viewers.secrets.add_conn.ui.conn_busy_key = Some(format!("{conn}:{key}"));
    s.viewers.secrets.add_conn.ui.conn_error.remove(&conn);

    // Apply optimistic local update
    if let Some(c) = s.viewers.secrets.connections.iter_mut().find(|c| c.conn == conn) {
        apply_conn_setting_local(&mut c.settings, key, &value);
    }

    let conn_cb = conn.clone();
    s.rpc.call::<methods::SetConnectionSetting>(
        (conn, key.to_owned(), value),
        move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.conn_busy_key = None;
            if let Err(err) = res {
                s.viewers
                    .secrets
                    .add_conn
                    .ui
                    .conn_error
                    .insert(conn_cb, err.message);
                unseal::refresh_connections(s);
            }
            tx.instant();
        },
    );
    tx.instant();
}

fn apply_conn_setting_local(st: &mut ConnSettings, key: &str, val: &serde_json::Value) {
    match key {
        "allow_reveal" => {
            if let Some(b) = val.as_bool() {
                st.allow_reveal = b;
            }
        }
        "mcp_config_refs" => {
            if let Some(b) = val.as_bool() {
                st.mcp_config_refs = b;
            }
        }
        "allow_permanent_delete" => {
            if let Some(b) = val.as_bool() {
                st.allow_permanent_delete = b;
            }
        }
        "delete_recovery_days" => {
            if let Some(n) = val.as_u64() {
                st.delete_recovery_days = n as u8;
            }
        }
        "remember_unlock" => {
            if let Some(b) = val.as_bool() {
                st.remember_unlock = b;
            }
        }
        "lock_on_sleep" => {
            if let Some(b) = val.as_bool() {
                st.lock_on_sleep = b;
            }
        }
        "lock_after_idle_secs" => {
            if let Some(n) = val.as_u64() {
                st.lock_after_idle_secs = n;
            }
        }
        "agent_may_request_login" => {
            if let Some(b) = val.as_bool() {
                st.agent_may_request_login = b;
            }
        }
        "expose_totp_seed" => {
            if let Some(b) = val.as_bool() {
                st.expose_totp_seed = b;
            }
        }
        "expose_password_history" => {
            if let Some(b) = val.as_bool() {
                st.expose_password_history = b;
            }
        }
        "send_owner_only" => {
            if let Some(b) = val.as_bool() {
                st.send_owner_only = b;
            }
        }
        "send_link_to_agent" => {
            if let Some(b) = val.as_bool() {
                st.send_link_to_agent = b;
            }
        }
        "manage_all_sends" => {
            if let Some(b) = val.as_bool() {
                st.manage_all_sends = b;
            }
        }
        "write_scope" => {
            if let Some(s) = val.as_str() {
                st.write_scope = if s == "personal_and_org" {
                    WriteScope::PersonalAndOrg
                } else {
                    WriteScope::Personal
                };
            }
        }
        _ => {}
    }
}

fn set_external_bool(s: &mut State, key: &'static str, value: bool, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.ext_busy = true;
    s.viewers.secrets.add_conn.ui.ext_error = None;
    if let Some(ext) = s.viewers.secrets.add_conn.ui.ext_settings.as_mut() {
        if key == "copy_link_needs_press" {
            ext.copy_link_needs_press = value;
        }
    }
    s.rpc
        .call::<methods::SetExternalSetting>((key.to_owned(), json!(value)), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.ext_busy = false;
            if let Err(err) = res {
                s.viewers.secrets.add_conn.ui.ext_error = Some(err.message);
                s.viewers.secrets.add_conn.ui.ext_loaded = false;
                unseal::refresh_ux_and_external_settings(s);
            }
            tx.instant();
        });
    tx.instant();
}

fn commit_ux_number(s: &mut State, key: &'static str, min: u64, max: u64, tx: &mut Tx) {
    let raw = {
        let ed = &s.viewers.secrets.add_conn.ui.ux_num_edits;
        match key {
            "reveal_timeout_secs" => ed.reveal_timeout.text.trim().to_owned(),
            "clipboard_clear_secs" => ed.clipboard_clear.text.trim().to_owned(),
            "card_ttl_secs" => ed.card_ttl.text.trim().to_owned(),
            "batch_idle_secs" => ed.batch_idle.text.trim().to_owned(),
            "batch_max_secs" => ed.batch_max.text.trim().to_owned(),
            _ => return,
        }
    };
    let parsed = raw.parse::<u64>().unwrap_or(min).clamp(min, max);
    {
        let ed = &mut s.viewers.secrets.add_conn.ui.ux_num_edits;
        match key {
            "reveal_timeout_secs" => ed.reveal_timeout.replace_text(parsed.to_string()),
            "clipboard_clear_secs" => ed.clipboard_clear.replace_text(parsed.to_string()),
            "card_ttl_secs" => ed.card_ttl.replace_text(parsed.to_string()),
            "batch_idle_secs" => ed.batch_idle.replace_text(parsed.to_string()),
            "batch_max_secs" => ed.batch_max.replace_text(parsed.to_string()),
            _ => {}
        }
    }
    set_ux_setting(s, key, json!(parsed), tx);
}

fn set_ux_setting(s: &mut State, key: &'static str, value: serde_json::Value, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.ux_busy = Some(key.to_owned());
    s.viewers.secrets.add_conn.ui.ux_error = None;
    if let Some(cfg) = s.viewers.secrets.add_conn.ui.ux_settings.as_mut() {
        match key {
            "allow_vault_show" => {
                if let Some(b) = value.as_bool() {
                    cfg.allow_vault_show = b;
                }
            }
            "reveal_timeout_secs" => {
                if let Some(n) = value.as_u64() {
                    cfg.reveal_timeout_secs = n;
                }
            }
            "clipboard_clear_secs" => {
                if let Some(n) = value.as_u64() {
                    cfg.clipboard_clear_secs = n;
                }
            }
            "card_ttl_secs" => {
                if let Some(n) = value.as_u64() {
                    cfg.card_ttl_secs = n;
                }
            }
            "batch_approvals_enabled" => {
                if let Some(b) = value.as_bool() {
                    cfg.batch_approvals_enabled = b;
                }
            }
            "batch_idle_secs" => {
                if let Some(n) = value.as_u64() {
                    cfg.batch_idle_secs = n;
                }
            }
            "batch_max_secs" => {
                if let Some(n) = value.as_u64() {
                    cfg.batch_max_secs = n;
                }
            }
            "allow_session_remember" => {
                if let Some(b) = value.as_bool() {
                    cfg.allow_session_remember = b;
                }
            }
            _ => {}
        }
    }

    s.rpc
        .call::<methods::SetSecretUxSetting>((key.to_owned(), value), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.ux_busy = None;
            if let Err(err) = res {
                s.viewers.secrets.add_conn.ui.ux_error = Some(err.message);
                s.viewers.secrets.add_conn.ui.ux_loaded = false;
                unseal::refresh_ux_and_external_settings(s);
            }
            tx.instant();
        });
    tx.instant();
}

fn lock_connection(s: &mut State, conn: String, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.conn_busy_key = Some(format!("{conn}:lock"));
    s.viewers.secrets.add_conn.ui.conn_error.remove(&conn);
    let conn_cb = conn.clone();
    s.rpc
        .call::<methods::ConnectionLock>((conn,), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.conn_busy_key = None;
            match res {
                Ok(info) => {
                    upsert_conn_info(s, info);
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Locked {conn_cb}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_error
                        .insert(conn_cb, err.message);
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn remove_connection(s: &mut State, conn: String, tx: &mut Tx) {
    s.viewers.secrets.add_conn.ui.conn_removing = Some(conn.clone());
    let conn_cb = conn.clone();
    s.rpc
        .call::<methods::RemoveSecretConnection>((conn,), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.conn_removing = None;
            s.viewers.secrets.add_conn.ui.conn_confirm_remove = None;
            match res {
                Ok(()) => {
                    s.viewers
                        .secrets
                        .connections
                        .retain(|c| c.conn != conn_cb);
                    if s.viewers.secrets.conn_settings_open.as_deref() == Some(conn_cb.as_str()) {
                        s.viewers.secrets.conn_settings_open = None;
                    }
                    if s.viewers.secrets.selected_connection.as_deref() == Some(conn_cb.as_str()) {
                        s.viewers.secrets.selected_connection = None;
                    }
                    push_notice(
                        s,
                        NoticeItem {
                            id: String::new(),
                            kind: NoticeKind::Done,
                            text: format!("Removed {conn_cb}"),
                            detail: None,
                            created_ms: 0,
                            expires_ms: None,
                            action_label: None,
                            cancel_label: None,
                        },
                    );
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .add_conn
                        .ui
                        .conn_error
                        .insert(conn_cb, err.message);
                }
            }
            tx.instant();
        });
    tx.instant();
}
