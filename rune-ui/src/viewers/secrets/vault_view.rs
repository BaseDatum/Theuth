//! Top-level Secrets Vault screen (`/secrets`, `/vault`, `/vault/environments`).
//!
//! Ports:
//! - `crates/desktop/ui/src/routes/secrets.tsx`
//! - `crates/desktop/ui/src/routes/vault.tsx`
//! - `crates/desktop/ui/src/routes/vault_.environments.tsx`
//! - `crates/desktop/ui/src/components/library/Secrets.tsx`
//! - `crates/desktop/ui/src/components/library/secrets/VaultView.tsx`
//! - `crates/desktop/ui/src/components/environments/VaultEnvironmentsView.tsx`
//!
//! INVARIANT: Strictly isolated from `/library`. Secrets never leak into library lists, chips,
//! counts, or omnibox suggestions.
//!
//! Owned by lane `secrets-vault-list`.

use rune::{Color, Cursor, Cx, El, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left};
use crate::theme::{Tok, font, radius, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    button_with, dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
};
use crate::wire::{self, methods, types};

const fn sans(size: f32, w: f32, lh_mult: f32) -> TextStyle {
    TextStyle::new(size, w).lh(size * lh_mult).family(font::SANS)
}

const fn mono(size: f32, w: f32, lh_mult: f32) -> TextStyle {
    TextStyle::new(size, w).lh(size * lh_mult).family(font::MONO)
}

use super::VaultTab;
use super::vault_filter::format_date_time_ms;
use super::vault_list_pane;

const ENV_DELETE_DIALOG_KEY: &str = "vault/envs/delete-dialog";

/// One-time initialization hook (frozen seam).
pub fn start(_s: &mut State) {}

/// Ensure vault status, local secrets, external connections, and (when on the Environments tab)
/// environments are fetched (frozen seam).
pub fn ensure_loaded(s: &mut State) {
    super::unseal::ensure_loaded(s);
    let on_env_route = matches!(&s.route, Route::View(p) if p.starts_with("/vault/environments"));
    if on_env_route {
        s.viewers.secrets.active_tab = VaultTab::Environments;
        ensure_environments_loaded(s);
    }

    if s.viewers.secrets.loaded || s.viewers.secrets.loading {
        return;
    }
    reload_all(s);
}

/// Force-reload vault status, local secrets, and external connections (+ Bitwarden Sends).
pub fn reload_all(s: &mut State) {
    s.viewers.secrets.loading = true;
    s.viewers.secrets.error = None;

    s.rpc.call::<methods::VaultStatus>(
        (None,),
        |s: &mut State, res, _tx: &mut Tx| match res {
            Ok(status) => {
                let unsealed = status.state == "unsealed";
                s.viewers.secrets.vault_status = Some(status);
                if !unsealed {
                    s.viewers.secrets.loading = false;
                    s.viewers.secrets.loaded = true;
                }
            }
            Err(err) => {
                if s.viewers.secrets.vault_status.is_none() {
                    s.viewers.secrets.error = Some(err.message);
                }
                s.viewers.secrets.loading = false;
            }
        },
    );

    refresh_secrets(s);
    refresh_connections(s);
}

/// Fetch local vault secrets via `methods::ListSecrets`.
pub fn refresh_secrets(s: &mut State) {
    s.rpc
        .call::<methods::ListSecrets>((), |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.loading = false;
            match res {
                Ok(list) => {
                    s.viewers.secrets.loaded = true;
                    s.viewers.secrets.error = None;
                    s.viewers.secrets.list.key_store = Some(list.key_store);
                    s.viewers.secrets.items = list.secrets;
                }
                Err(err) => {
                    s.viewers.secrets.loaded = true;
                    s.viewers.secrets.error = Some(err.message);
                }
            }
        });
}

/// Fetch external secret connections via `methods::ListSecretConnections` and cascade
/// `methods::ListSends` for Bitwarden connections and expanded ready external lists.
pub fn refresh_connections(s: &mut State) {
    s.rpc.call::<methods::ListSecretConnections>(
        (),
        |s: &mut State, res, _tx: &mut Tx| match res {
            Ok(conns) => {
                let bw_conns: Vec<String> = conns
                    .iter()
                    .filter(|c| c.backend == "bw")
                    .map(|c| c.conn.clone())
                    .collect();
                let ready_expanded: Vec<String> = conns
                    .iter()
                    .filter(|c| {
                        matches!(c.status, types::ConnStatus::Ready)
                            && s.viewers.secrets.list.expanded_conns.contains(&c.conn)
                    })
                    .map(|c| c.conn.clone())
                    .collect();

                s.viewers
                    .secrets
                    .sends
                    .retain(|r| bw_conns.iter().any(|c| c == &r.conn));
                s.viewers.secrets.connections = conns;

                for conn in bw_conns {
                    vault_list_pane::fetch_sends_for_conn(s, conn);
                }
                for conn in ready_expanded {
                    let deleted = s
                        .viewers
                        .secrets
                        .list
                        .external_lists
                        .get(&conn)
                        .map(|e| e.deleted)
                        .unwrap_or(false);
                    vault_list_pane::fetch_external_entries(s, conn, None, deleted);
                }
            }
            Err(_) => {
                // External connections may be unsupported on older engines; keep local vault usable.
            }
        },
    );
}

/// Seal (lock) the local vault via `methods::VaultSeal` and clear transient revealed values.
pub fn seal_vault(s: &mut State) {
    if s.viewers.secrets.list.sealing {
        return;
    }
    s.viewers.secrets.list.sealing = true;
    s.viewers.secrets.revealed.clear();

    s.rpc
        .call::<methods::VaultSeal>((None,), |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.sealing = false;
            match res {
                Ok(status) => {
                    s.viewers.secrets.vault_status = Some(status);
                    s.viewers.secrets.revealed.clear();
                    vault_list_pane::select_item(s, None);
                }
                Err(err) => {
                    s.viewers.secrets.error = Some(err.message);
                }
            }
        });
}

/// Ensure environments and machine inventory are loaded when viewing `/vault/environments`.
pub fn ensure_environments_loaded(s: &mut State) {
    if s.viewers.secrets.list.envs_loaded || s.viewers.secrets.list.envs_loading {
        return;
    }
    reload_environments(s);
}

/// Force-reload environments (`ListEnvironments`) and workstation inventory (`GetMachineInventory`).
pub fn reload_environments(s: &mut State) {
    s.viewers.secrets.list.envs_loading = true;
    s.viewers.secrets.list.envs_error = None;

    s.rpc
        .call::<methods::ListEnvironments>((), |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_loading = false;
            match res {
                Ok(items) => {
                    s.viewers.secrets.list.envs_loaded = true;
                    s.viewers.secrets.list.envs_error = None;
                    s.viewers.secrets.list.environments = items;
                }
                Err(err) => {
                    s.viewers.secrets.list.envs_loaded = true;
                    s.viewers.secrets.list.envs_error = Some(err.message);
                }
            }
        });

    s.rpc
        .call::<methods::GetMachineInventory>((), |s: &mut State, res, _tx: &mut Tx| {
            if let Ok(inv) = res {
                s.viewers.secrets.list.machine_inventory = Some(inv);
            }
        });
}

fn approve_environment(s: &mut State, name: String) {
    s.viewers.secrets.list.envs_busy = true;
    s.rpc.call::<methods::ApproveEnvironment>(
        (name,),
        |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_busy = false;
            match res {
                Ok(env) => {
                    s.viewers.secrets.list.envs_notice =
                        Some((false, format!("Approved {}", env.title)));
                    reload_environments(s);
                }
                Err(err) => {
                    s.viewers.secrets.list.envs_notice = Some((true, err.message));
                }
            }
        },
    );
}

fn archive_environment(s: &mut State, name: String) {
    s.viewers.secrets.list.envs_busy = true;
    s.rpc.call::<methods::ArchiveEnvironment>(
        (name,),
        |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_busy = false;
            match res {
                Ok(env) => {
                    s.viewers.secrets.list.envs_notice =
                        Some((false, format!("Archived {}", env.title)));
                    reload_environments(s);
                }
                Err(err) => {
                    s.viewers.secrets.list.envs_notice = Some((true, err.message));
                }
            }
        },
    );
}

fn unarchive_environment(s: &mut State, name: String) {
    s.viewers.secrets.list.envs_busy = true;
    s.rpc.call::<methods::UnarchiveEnvironment>(
        (name,),
        |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_busy = false;
            match res {
                Ok(env) => {
                    s.viewers.secrets.list.envs_notice =
                        Some((false, format!("Unarchived {}", env.title)));
                    reload_environments(s);
                }
                Err(err) => {
                    s.viewers.secrets.list.envs_notice = Some((true, err.message));
                }
            }
        },
    );
}

fn delete_environment(s: &mut State, name: String) {
    s.viewers.secrets.list.envs_busy = true;
    let deleted_name = name.clone();
    s.rpc.call::<methods::DeleteEnvironment>(
        (name,),
        move |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_busy = false;
            match res {
                Ok(outcome) => {
                    s.viewers.secrets.list.envs_deleting = None;
                    let detached = outcome.detached_sessions.len();
                    let msg = if detached > 0 {
                        format!(
                            "Deleted {deleted_name} (paused or detached in {detached} session{})",
                            if detached == 1 { "" } else { "s" }
                        )
                    } else {
                        format!("Deleted {deleted_name}")
                    };
                    s.viewers.secrets.list.envs_notice = Some((false, msg));
                    reload_environments(s);
                }
                Err(err) => {
                    s.viewers.secrets.list.envs_notice = Some((true, err.message));
                }
            }
        },
    );
}

/// React to daemon events (`Event::SecretsEvents`, `Event::EnvironmentsChanged`, stream lag)
/// (frozen seam).
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    match ev {
        wire::Event::SecretsEvents(sev) => match sev {
            types::SecretsEvent::SecretsChanged => {
                if s.viewers.secrets.loaded {
                    reload_all(s);
                }
            }
            types::SecretsEvent::SecretResolved {
                stored: Some(_), ..
            } => {
                if s.viewers.secrets.loaded {
                    reload_all(s);
                }
            }
            types::SecretsEvent::ExternalUnlockResolved { unlocked: true, .. } => {
                if s.viewers.secrets.loaded {
                    refresh_connections(s);
                }
            }
            types::SecretsEvent::SecretsRotation(_) => {
                if s.viewers.secrets.loaded {
                    s.rpc.call::<methods::VaultStatus>(
                        (None,),
                        |s: &mut State, res, _tx: &mut Tx| {
                            if let Ok(status) = res {
                                s.viewers.secrets.vault_status = Some(status);
                            }
                        },
                    );
                }
            }
            _ => {}
        },
        wire::Event::EnvironmentsChanged(_) => {
            if s.viewers.secrets.list.envs_loaded
                || s.viewers.secrets.active_tab == VaultTab::Environments
            {
                reload_environments(s);
            }
        }
        wire::Event::RpcStream(types::StreamControl::Lagged(_)) => {
            if s.viewers.secrets.loaded {
                reload_all(s);
            }
            if s.viewers.secrets.list.envs_loaded {
                reload_environments(s);
            }
        }
        _ => {}
    }
}

/// Periodic poll hook for search sync and debounced external-connection queries (frozen seam).
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    vault_list_pane::poll_list(s, now, tx) | super::vault_detail_pane::poll(s)
}

fn is_secrets_route(s: &State) -> bool {
    matches!(
        &s.route,
        Route::View(path) if path == "/secrets" || path == "/vault" || path.starts_with("/vault/")
    )
}

fn is_vault_locked(s: &State) -> bool {
    match &s.viewers.secrets.vault_status {
        Some(status) => status.state != "unsealed",
        None => false,
    }
}

/// Keyboard shortcuts scoped to the Secrets Vault screen (frozen seam).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_secrets_route(s) || is_vault_locked(s) {
        return false;
    }

    let sv = &s.viewers.secrets;
    let modal_open = sv.add_secret.open
        || sv.add_conn.open
        || sv.send_dialog.open
        || sv.conn_settings_open.is_some()
        || sv.list.envs_deleting.is_some();
    if modal_open {
        return false;
    }

    // Cmd/Ctrl+F focuses vault search on the Secrets tab.
    if k.is_command('f') && sv.active_tab == VaultTab::Secrets {
        tx.focus(vault_list_pane::SEARCH_INPUT_KEY, true);
        return true;
    }

    // Cmd/Ctrl+N opens the Add Secret modal.
    if k.is_command('n') && sv.active_tab == VaultTab::Secrets {
        s.viewers.secrets.add_secret.open = true;
        s.viewers.secrets.add_secret.editing_key = None;
        s.viewers.secrets.add_secret.error = None;
        return true;
    }

    if k.key == Key::Escape {
        if !s.viewers.secrets.query.is_empty() {
            vault_list_pane::clear_search(s, tx);
            return true;
        }
        if s.viewers.secrets.selected_key.is_some()
            || s.viewers.secrets.selected_connection.is_some()
        {
            vault_list_pane::select_item(s, None);
            return true;
        }
        return false;
    }

    // Up / Down list navigation when neither search nor SSO 2FA input is focused.
    if (k.key == Key::Down || k.key == Key::Up)
        && sv.active_tab == VaultTab::Secrets
        && !sv.list.query_edit.focused
        && !sv.sso.two_factor_code.focused
    {
        let items = vault_list_pane::selectable_items(s);
        if items.is_empty() {
            return false;
        }
        let current = vault_list_pane::effective_selection(s);
        let cur_idx = current
            .as_ref()
            .and_then(|sel| items.iter().position(|it| it == sel));
        let next_idx = match (cur_idx, k.key == Key::Down) {
            (None, true) => 0,
            (None, false) => items.len() - 1,
            (Some(i), true) => (i + 1).min(items.len() - 1),
            (Some(i), false) => i.saturating_sub(1),
        };
        vault_list_pane::select_item(s, Some(items[next_idx].clone()));
        return true;
    }

    false
}

fn effective_tab(s: &State, route_tab: &str) -> VaultTab {
    match route_tab {
        "environments" => VaultTab::Environments,
        "settings" => VaultTab::Settings,
        _ => match s.viewers.secrets.active_tab {
            VaultTab::Settings => VaultTab::Settings,
            _ => VaultTab::Secrets,
        },
    }
}

fn tab_trigger(
    key: &'static str,
    label: &'static str,
    icon: El,
    active: bool,
    t: &Tok,
    on_click: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut trigger = col()
        .key(key)
        .role("tab")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h_full()
        .px(12.0)
        .justify_between()
        .hover_fill(t.layer_2.alpha(0.4))
        .on_press(on_click)
        .child(el().h(2.0))
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icon)
                .child(
                    text(label)
                        .font(sans(
                            13.0,
                            if active { weight::MEDIUM } else { weight::NORMAL },
                            1.25,
                        ))
                        .color(if active { t.foreground } else { t.fg_tertiary }),
                ),
        )
        .child(
            el().w_full()
                .h(2.0)
                .fill(if active {
                    t.foreground
                } else {
                    Color::TRANSPARENT
                }),
        );

    if active {
        trigger = trigger.label(format!("{label} (selected)"));
    }
    trigger
}

fn env_color_dot(color: types::EnvColor, t: &Tok) -> El {
    let fill = match color {
        types::EnvColor::Neutral => t.fg_tertiary,
        types::EnvColor::Blue => t.project_lapis,
        types::EnvColor::Green => t.project_malachite,
        types::EnvColor::Orange => t.project_ochre,
        types::EnvColor::Red => t.project_carnelian,
        types::EnvColor::Purple => t.project_plum,
    };
    el().size(10.0, 10.0)
        .radius(radius::FULL)
        .fill(fill)
        .a11y_hidden()
}

fn pill_badge(label: &str, fg: Color, bg: Color, border: Color) -> El {
    el().px(6.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .child(
            text(label.to_owned())
                .font(sans(11.0, weight::MEDIUM, 1.15))
                .color(fg),
        )
}

fn parent_display_name(parent: &str) -> &str {
    if parent.is_empty() || parent == "machine" {
        "Machine"
    } else {
        parent
    }
}

fn summarize_primitive_counts(c: &types::PrimitiveCounts) -> String {
    let mut parts: Vec<String> = Vec::new();
    if c.secret > 0 {
        parts.push(format!("{} secret{}", c.secret, if c.secret == 1 { "" } else { "s" }));
    }
    if c.var > 0 {
        parts.push(format!("{} var{}", c.var, if c.var == 1 { "" } else { "s" }));
    }
    if c.file > 0 {
        parts.push(format!("{} file{}", c.file, if c.file == 1 { "" } else { "s" }));
    }
    if c.path > 0 {
        parts.push(format!("{} path{}", c.path, if c.path == 1 { "" } else { "s" }));
    }
    if c.host > 0 {
        parts.push(format!("{} host{}", c.host, if c.host == 1 { "" } else { "s" }));
    }
    if c.mcp > 0 {
        parts.push(format!("{} MCP", c.mcp));
    }
    if c.login > 0 {
        parts.push(format!("{} login{}", c.login, if c.login == 1 { "" } else { "s" }));
    }
    if c.socket > 0 {
        parts.push(format!("{} socket{}", c.socket, if c.socket == 1 { "" } else { "s" }));
    }
    if c.keychain > 0 {
        parts.push("keychain".to_owned());
    }
    if parts.is_empty() {
        "no overrides".to_owned()
    } else {
        parts.join(", ")
    }
}

fn view_env_row(
    env: &types::EnvironmentSummary,
    busy: bool,
    t: &Tok,
    cx: &mut Cx<State>,
) -> El {
    let archived = env.status == types::EnvStatus::Archived || env.archived;
    let active_count = env.active_sessions.len();

    let mut badges = row().items_center().gap(6.0).flex_wrap().child(
        text(env.title.clone())
            .font(sans(14.0, weight::MEDIUM, 1.3))
            .color(t.foreground)
            .truncate(),
    );

    if env.title != env.name {
        badges = badges.child(
            text(env.name.clone())
                .font(mono(12.0, weight::NORMAL, 1.25))
                .color(t.fg_tertiary),
        );
    }

    // Status badge
    badges = badges.child(if archived {
        pill_badge("archived", t.fg_tertiary, t.layer_2, t.border_subtle)
    } else if env.status == types::EnvStatus::Draft {
        pill_badge("draft", t.warning, t.warning_bg, t.warning_border)
    } else {
        pill_badge("approved", t.success, t.success_bg, t.success_border)
    });

    if env.guard == types::GuardMode::Sandboxed {
        badges = badges.child(pill_badge(
            "sandboxed",
            t.fg_secondary,
            t.layer_2,
            t.border_subtle,
        ));
    }

    match env.rules {
        types::PolicyRules::Normal => {}
        types::PolicyRules::AskWrites => {
            badges = badges.child(pill_badge(
                "ask writes",
                t.warning,
                t.warning_bg,
                t.warning_border,
            ));
        }
        types::PolicyRules::AskAll => {
            badges = badges.child(pill_badge(
                "ask all",
                t.warning,
                t.warning_bg,
                t.warning_border,
            ));
        }
        types::PolicyRules::ReadOnly => {
            badges = badges.child(pill_badge(
                "read-only",
                t.fg_secondary,
                t.layer_2,
                t.border_subtle,
            ));
        }
    }

    let fence_label = match env.fence {
        types::Fence::Open => "open",
        types::Fence::Standard => "standard",
        types::Fence::Strict => "strict",
    };
    badges = badges.child(pill_badge(
        fence_label,
        t.fg_secondary,
        Color::TRANSPARENT,
        t.border_subtle,
    ));

    if env.needs_login && !archived {
        badges = badges.child(pill_badge(
            "sign-in needed",
            t.danger,
            t.danger_bg,
            t.danger_border,
        ));
    }

    let checks_text = match env.checks_passed {
        Some(true) => "checks passed",
        Some(false) => "checks failed",
        None => "untested",
    };
    let mut meta_parts = vec![
        format!("from {}", parent_display_name(&env.parent)),
        summarize_primitive_counts(&env.primitive_counts),
    ];
    if let Some(auto_off) = &env.auto_off {
        meta_parts.push(format!("auto-off {auto_off}"));
    }
    meta_parts.push(checks_text.to_owned());
    if active_count > 0 {
        meta_parts.push(format!(
            "active in {active_count} session{}",
            if active_count == 1 { "" } else { "s" }
        ));
    }

    let mut actions = row().items_center().gap(6.0);
    if env.status == types::EnvStatus::Draft && !archived {
        let name_approve = env.name.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::check(13.0, t.primary_foreground),
                    text: "Approve".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("vault/env/approve/{}", env.name))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                approve_environment(s, name_approve.clone());
            }),
        );
    }

    if archived {
        let name_unarchive = env.name.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::archive_restore(13.0, t.foreground),
                    text: "Unarchive".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("vault/env/unarchive/{}", env.name))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                unarchive_environment(s, name_unarchive.clone());
            }),
        );
    } else {
        let name_archive = env.name.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::Icon(icons::archive(14.0, t.fg_tertiary)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .key(format!("vault/env/archive/{}", env.name))
                    .a11y_label(format!("Archive {}", env.name))
                    .disabled(busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                archive_environment(s, name_archive.clone());
            }),
        );
    }

    let name_del = env.name.clone();
    actions = actions.child(
        button_with(
            cx,
            ButtonContent::Icon(icons::trash_2(14.0, t.fg_tertiary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("vault/env/delete/{}", env.name))
                .a11y_label(format!("Delete {}", env.name))
                .disabled(busy),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.viewers.secrets.list.envs_deleting = Some(name_del.clone());
        }),
    );

    row()
        .key(format!("vault/env/row/{}", env.name))
        .w_full()
        .items_center()
        .gap(12.0)
        .py(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .child(env_color_dot(env.color, t))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(4.0)
                .child(badges)
                .child(
                    text(meta_parts.join(" · "))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        )
        .child(actions)
}

fn view_environments_tab(s: &State, cx: &mut Cx<State>) -> El {
    let t = *tok(cx);
    let list = &s.viewers.secrets.list;

    let is_archived = |e: &types::EnvironmentSummary| {
        e.status == types::EnvStatus::Archived || e.archived
    };
    let approved: Vec<&types::EnvironmentSummary> = list
        .environments
        .iter()
        .filter(|e| !is_archived(e) && e.status == types::EnvStatus::Approved)
        .collect();
    let drafts: Vec<&types::EnvironmentSummary> = list
        .environments
        .iter()
        .filter(|e| !is_archived(e) && e.status == types::EnvStatus::Draft)
        .collect();
    let archived: Vec<&types::EnvironmentSummary> =
        list.environments.iter().filter(|e| is_archived(e)).collect();

    let inv_subtitle = match &list.machine_inventory {
        Some(inv) => {
            let count = inv.items.len();
            let scanned = if inv.scanned_at_ms > 0 {
                format!("scanned {}", format_date_time_ms(inv.scanned_at_ms))
            } else {
                "not scanned yet".to_owned()
            };
            format!(
                "Everything on this computer · {count} discovered item{} · {scanned}",
                if count == 1 { "" } else { "s" }
            )
        }
        None => "Everything on this computer".to_owned(),
    };

    let mut content = col()
        .key("vault/envs/content")
        .w_full()
        .max_w(820.0)
        .gap(16.0)
        .px(20.0)
        .pt(16.0)
        .pb(32.0);

    // Intro callout
    content = content.child(
        el().w_full()
            .px(12.0)
            .py(10.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1.alpha(0.5))
            .child(
                text("Environments narrow what an agent can touch — starting from Machine and removing credentials, paths, hosts, or MCP servers. Agents can draft them, but only you can approve or turn one on.")
                    .font(sans(13.0, weight::NORMAL, 1.45))
                    .color(t.fg_secondary)
                    .wrap(),
            ),
    );

    // Inline feedback banner
    if let Some((is_err, msg)) = &list.envs_notice {
        content = content.child(
            row()
                .key("vault/envs/notice")
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(if *is_err { t.danger_bg } else { t.success_bg })
                .border(
                    1.0,
                    if *is_err {
                        t.danger_border
                    } else {
                        t.success_border
                    },
                )
                .child(
                    text(msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(if *is_err { t.danger } else { t.success })
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::x(
                            13.0,
                            if *is_err { t.danger } else { t.success },
                        )),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key("vault/envs/notice/dismiss")
                            .a11y_label("Dismiss message"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.list.envs_notice = None;
                    }),
                ),
        );
    }

    // Main Environments section
    let mut main_section = col()
        .w_full()
        .gap(0.0)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .pb(10.0)
                .child(
                    text("Environments")
                        .font(sans(14.0, weight::SEMIBOLD, 1.3))
                        .color(t.foreground),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::refresh_cw(12.0, t.fg_secondary),
                            text: "Refresh".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("vault/envs/refresh")
                            .disabled(list.envs_loading),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        reload_environments(s);
                    }),
                ),
        )
        // Machine root row (always shown first)
        .child(
            row()
                .key("vault/env/row/machine")
                .w_full()
                .items_center()
                .gap(12.0)
                .py(12.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(icons::laptop(16.0, t.fg_secondary))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .flex_wrap()
                                .child(
                                    text("Machine")
                                        .font(sans(14.0, weight::MEDIUM, 1.3))
                                        .color(t.foreground),
                                )
                                .child(
                                    text("machine")
                                        .font(mono(12.0, weight::NORMAL, 1.25))
                                        .color(t.fg_tertiary),
                                )
                                .child(pill_badge(
                                    "root",
                                    t.fg_secondary,
                                    Color::TRANSPARENT,
                                    t.border_subtle,
                                ))
                                .child(pill_badge(
                                    "open",
                                    t.fg_secondary,
                                    Color::TRANSPARENT,
                                    t.border_subtle,
                                )),
                        )
                        .child(
                            text(inv_subtitle)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .wrap(),
                        ),
                ),
        );

    if list.envs_loading && list.environments.is_empty() {
        main_section = main_section.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .py(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(icons::loader_2(14.0, t.fg_tertiary))
                .child(
                    text("Loading environments…")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else if let Some(err) = &list.envs_error {
        main_section = main_section.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .py(12.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(format!("Could not load environments: {err}"))
                        .font(text_sm(weight::NORMAL))
                        .color(t.danger)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        "Retry",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("vault/envs/retry"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        reload_environments(s);
                    }),
                ),
        );
    } else if approved.is_empty() && drafts.is_empty() && archived.is_empty() {
        main_section = main_section.child(
            el().w_full()
                .py(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text("No child environments yet. Ask an agent in any chat to discover your local profiles and draft one.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    } else {
        for env in &approved {
            main_section = main_section.child(view_env_row(env, list.envs_busy, &t, cx));
        }
    }

    content = content.child(main_section);

    // Drafts section
    if !drafts.is_empty() {
        let mut drafts_section = col().w_full().child(
            text(format!("Drafts ({})", drafts.len()))
                .font(sans(14.0, weight::SEMIBOLD, 1.3))
                .color(t.foreground)
                .pb(10.0),
        );
        for env in &drafts {
            drafts_section = drafts_section.child(view_env_row(env, list.envs_busy, &t, cx));
        }
        content = content.child(drafts_section);
    }

    // Collapsible Archived section
    if !archived.is_empty() {
        let open = list.envs_archived_open;
        let mut archived_card = col()
            .w_full()
            .radius(radius::LG)
            .border(1.0, t.border_subtle)
            .fill(t.layer_1.alpha(0.3))
            .child(
                row()
                    .key("vault/envs/archived-toggle")
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(14.0)
                    .py(10.0)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.list.envs_archived_open =
                            !s.viewers.secrets.list.envs_archived_open;
                    })
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .child(if open {
                                icons::chevron_down(14.0, t.fg_secondary)
                            } else {
                                icons::chevron_right(14.0, t.fg_secondary)
                            })
                            .child(icons::archive(14.0, t.fg_secondary))
                            .child(
                                text(format!("Archived ({})", archived.len()))
                                    .font(sans(12.0, weight::MEDIUM, 1.25))
                                    .color(t.fg_secondary),
                            ),
                    )
                    .child(
                        text("cannot be activated until unarchived")
                            .font(sans(11.0, weight::NORMAL, 1.2))
                            .color(t.fg_tertiary),
                    ),
            );

        if open {
            let mut inner = col().w_full().px(14.0);
            for env in &archived {
                inner = inner.child(view_env_row(env, list.envs_busy, &t, cx));
            }
            archived_card = archived_card.child(inner);
        }

        content = content.child(archived_card);
    }

    // Delete confirmation dialog
    let deleting_env = list
        .envs_deleting
        .as_deref()
        .and_then(|name| list.environments.iter().find(|e| e.name == name));
    let del_dialog = if let Some(target) = deleting_env {
        let del_name = target.name.clone();
        let active_n = target.active_sessions.len();
        let mut desc = format!("This removes {}.yaml from this machine.", target.name);
        if active_n > 0 {
            desc.push_str(&format!(
                " It is currently active in {active_n} session{} — those sessions will pause fail-closed until another environment is chosen.",
                if active_n == 1 { "" } else { "s" }
            ));
        }
        let body = col()
            .w_full()
            .gap(16.0)
            .child(dialog_header(vec![
                dialog_title(
                    cx,
                    Some("vault/envs/del/title"),
                    format!("Delete environment “{}”?", target.title),
                ),
                dialog_description(cx, Some("vault/envs/del/desc"), desc),
            ]))
            .child(dialog_footer(
                cx,
                vec![
                    button_with(
                        cx,
                        "Cancel",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
                            .key("vault/envs/del/cancel")
                            .disabled(list.envs_busy),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.list.envs_deleting = None;
                    }),
                    button_with(
                        cx,
                        if list.envs_busy { "Deleting…" } else { "Delete" },
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Default)
                            .key("vault/envs/del/confirm")
                            .disabled(list.envs_busy),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        delete_environment(s, del_name.clone());
                    }),
                ],
                DialogFooterProps::default(),
            ));

        dialog_with(
            cx,
            ENV_DELETE_DIALOG_KEY,
            true,
            body,
            DialogProps::default()
                .title_key("vault/envs/del/title")
                .description_key("vault/envs/del/desc")
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.list.envs_deleting = None;
                }),
        )
    } else {
        dialog_with(
            cx,
            ENV_DELETE_DIALOG_KEY,
            false,
            el(),
            DialogProps::default(),
        )
    };

    col()
        .key("vault/envs/scroll")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .items_center()
        .scroll(ScrollSpec::default())
        .child(content)
        .child(del_dialog)
}

/// Top-level Secrets Vault view (frozen seam).
pub fn view(s: &State, cx: &mut Cx<State>, tab: &str, host: &ViewHost) -> El {
    // Vault locked / uninitialized / unsealing -> delegate directly to `unlock_host::view`.
    if is_vault_locked(s) {
        return col()
            .key("vault/locked-root")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(super::unlock_host::view(s, cx));
    }

    let t = *tok(cx);
    let win_w = cx.window_width();
    let is_mobile = win_w < MOBILE_BREAKPOINT;
    let active_tab = effective_tab(s, tab);
    let host_for_secrets = host.clone();
    let host_for_envs = host.clone();
    let host_for_settings = host.clone();

    let pad_left = match host {
        ViewHost::FullWindow => corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            s.new_chat.is_popout,
            false,
        ),
        ViewHost::Tile { .. } => 8.0,
    };

    let tab_bar = row()
        .key("vault/top-bar")
        .w_full()
        .h(40.0)
        .pl(pad_left)
        .pr(12.0)
        .items_center()
        .gap(4.0)
        .fill(t.background)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(tab_trigger(
            "vault/tab/secrets",
            "Secrets",
            icons::key_round(
                14.0,
                if active_tab == VaultTab::Secrets {
                    t.foreground
                } else {
                    t.fg_tertiary
                },
            ),
            active_tab == VaultTab::Secrets,
            &t,
            move |s: &mut State, tx: &mut Tx| {
                s.viewers.secrets.active_tab = VaultTab::Secrets;
                navigate_in_host(s, &host_for_secrets, "/vault", tx);
            },
        ))
        .child(tab_trigger(
            "vault/tab/environments",
            "Environments",
            icons::layers(
                14.0,
                if active_tab == VaultTab::Environments {
                    t.foreground
                } else {
                    t.fg_tertiary
                },
            ),
            active_tab == VaultTab::Environments,
            &t,
            move |s: &mut State, tx: &mut Tx| {
                s.viewers.secrets.active_tab = VaultTab::Environments;
                ensure_environments_loaded(s);
                navigate_in_host(s, &host_for_envs, "/vault/environments", tx);
            },
        ))
        .child(tab_trigger(
            "vault/tab/settings",
            "Settings",
            icons::settings(
                14.0,
                if active_tab == VaultTab::Settings {
                    t.foreground
                } else {
                    t.fg_tertiary
                },
            ),
            active_tab == VaultTab::Settings,
            &t,
            move |s: &mut State, tx: &mut Tx| {
                s.viewers.secrets.active_tab = VaultTab::Settings;
                navigate_in_host(s, &host_for_settings, "/vault", tx);
            },
        ))
        // Empty drag spacer (only drag on empty regions).
        .child(el().grow(1.0).h_full().window_drag())
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::plus(13.0, t.primary_foreground),
                            text: "Add secret".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key("vault/top/add-secret")
                            .a11y_label("Add secret"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_secret.open = true;
                        s.viewers.secrets.add_secret.editing_key = None;
                        s.viewers.secrets.add_secret.error = None;
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::lock(12.0, t.foreground),
                            text: if s.viewers.secrets.list.sealing {
                                "Locking…".to_owned()
                            } else {
                                "Lock vault".to_owned()
                            },
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("vault/top/lock-vault")
                            .a11y_label("Lock vault")
                            .disabled(s.viewers.secrets.list.sealing),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        seal_vault(s);
                    }),
                ),
        );

    let body = match active_tab {
        VaultTab::Environments => view_environments_tab(s, cx),
        VaultTab::Settings => col()
            .key("vault/settings-body")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .child(super::settings_tab::view(s, cx)),
        VaultTab::Secrets => {
            let has_selection = vault_list_pane::effective_selection(s).is_some();
            if is_mobile {
                if has_selection {
                    col()
                        .key("vault/mobile-detail")
                        .grow(1.0)
                        .min_h(0.0)
                        .w_full()
                        .child(
                            row()
                                .w_full()
                                .h(36.0)
                                .px(10.0)
                                .items_center()
                                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                                .child(
                                    button_with(
                                        cx,
                                        ButtonContent::IconText {
                                            icon: icons::arrow_left(13.0, t.fg_secondary),
                                            text: "Back to vault".to_owned(),
                                        },
                                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                            .key("vault/mobile/back"),
                                    )
                                    .on_press(|s: &mut State, _tx: &mut Tx| {
                                        vault_list_pane::select_item(s, None);
                                    }),
                                ),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_h(0.0)
                                .w_full()
                                .child(super::vault_detail_pane::view(s, cx)),
                        )
                } else {
                    col()
                        .key("vault/mobile-list")
                        .grow(1.0)
                        .min_h(0.0)
                        .w_full()
                        .child(vault_list_pane::view(s, cx))
                }
            } else {
                row()
                    .key("vault/split-view")
                    .grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .child(vault_list_pane::view(s, cx))
                    .child(
                        col()
                            .key("vault/detail-host")
                            .grow(1.0)
                            .min_w(0.0)
                            .min_h(0.0)
                            .h_full()
                            .child(super::vault_detail_pane::view(s, cx)),
                    )
            }
        }
    };

    let mut root = col()
        .key("vault/root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.background)
        .child(tab_bar);

    if let Some(banner) = super::sso::view_banner(s, cx) {
        root = root.child(banner);
    }

    root = root.child(body);

    // Mount sibling modal overlays when open.
    if let Some(modal) = super::add_secret_modal::view(s, cx) {
        root = root.child(modal);
    }
    if let Some(modal) = super::add_connection::view(s, cx) {
        root = root.child(modal);
    }
    if let Some(modal) = super::send_dialog::view(s, cx) {
        root = root.child(modal);
    }

    root
}
