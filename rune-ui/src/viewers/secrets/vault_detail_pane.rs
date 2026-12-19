//! Right detail pane of the Secrets Vault.
//!
//! Ported from `crates/desktop/ui/src/components/library/secrets/VaultDetailPane.tsx`.
//!
//! Handles all 5 detail states:
//! 1. `EmptyDetail` — no-selection welcome & vault status overview (`+ Add secret`, `Add connection`)
//! 2. `LocalSecretDetail` — header, kind icon, destination chip, `Send`, `Rotate`/`Edit`, `Delete`
//!    with confirm, masked `••••••••` value & revealed/TOTP display, Notes section, Metadata grid,
//!    collapsible Version history with `Restore vN`, Danger zone
//! 3. `ExternalItemDetail` — connection breadcrumb, item header, copyable placeholder, `Restore`,
//!    `Copy ref`, `Send`, Reference & Location metadata, per-field `Reveal` rows (30 s auto-remask
//!    + Copy + live TOTP 6-digit code & 30 s progress bar), collapsible Revisions list, Import
//!    snapshot to local vault form, Danger zone (recoverable + permanent delete)
//! 4. `ConnectionDetail` — connection header, status badge & detail, `Browse items` (inline
//!    searchable `ExtEntry` browser), `Lock`, `Send a file…`, inline Bitwarden Unlock card,
//!    embedded `conn_settings::view`, Danger zone (`Remove connection`)
//! 5. `SendDetail` — Bitwarden Send header, status/password/kind badges, Encrypted Send link well
//!    with `Copy link`, Details grid (expiry countdown, opens progress bar, source, vault link),
//!    Danger zone (`Revoke Send`)
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use rune::{
    Cursor, Cx, El, LoopSpec, ScrollSpec, TextEdit, Tx, col, el, row, spacer, text,
};

use crate::app::State;
use crate::bg::local_utc_offset_ms;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::describe::parse_rfc3339_ms;
use crate::theme::{Tok, radius, text_base, text_lg, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{DialogProps, dialog_description, dialog_header, dialog_title, dialog_with};
use crate::ui::input::{InputProps, input_with};
use crate::viewers::secrets::add_secret_modal::{self, validate_secret_name};
use crate::viewers::secrets::reveal::{
    self, clear_all_revealed, copy_plain_text, copy_secret_value, hide_key, is_copied,
    push_error_notice, push_success_notice, remaining_ms_for, reveal_field_view, totp_bar_view,
    zero_text_edit,
};
use crate::viewers::secrets::send_dialog::{self, bytes_label, copy_send_link, pick_file_for_send};
use crate::wire::methods;
use crate::wire::types::{
    ConnInfo, ConnStatus, DeleteMode, ExtEntry, ListQuery, SecretInfo, SendRecord, SendStatus,
    VersionInfo,
};

/// Confirmation modal action replacing browser `window.confirm(...)`.
#[derive(Clone, Debug)]
enum ConfirmAction {
    DeleteLocalSecret {
        name: String,
    },
    DeleteExternal {
        conn: String,
        ref_text: String,
        name: String,
        permanent: bool,
        recovery_days: u8,
        backend: String,
    },
    RemoveConnection {
        conn: String,
    },
    RevokeSend {
        id: String,
        name: String,
    },
}

#[derive(Default)]
struct DetailUiStore {
    /// Active confirmation dialog action (if open).
    confirm: Option<ConfirmAction>,
    /// True while a destructive confirmation RPC is in-flight.
    confirm_busy: bool,
    /// Local secret version history expanded state per secret name (defaults to expanded).
    versions_expanded: BTreeMap<String, bool>,
    /// Selected version number inspected per local secret name.
    selected_version: BTreeMap<String, u32>,
    /// In-flight version restore flag per local secret name.
    restoring_version: Option<(String, u32)>,
    /// Local secret revealed eye toggle (`shown` per secret name when present in `revealed`).
    local_shown: BTreeSet<String>,
    /// External revisions section expanded state per ref.
    ext_revisions_expanded: BTreeMap<String, bool>,
    /// Cached external entries keyed by `conn` -> `Vec<ExtEntry>`.
    ext_entries_by_conn: BTreeMap<String, Vec<ExtEntry>>,
    /// Connections currently fetching `ListExternalSecrets`.
    ext_loading_conns: BTreeSet<String>,
    /// Connections for which lazy detail metadata fetch has already been attempted.
    ext_auto_fetched_conns: BTreeSet<String>,
    /// Last browse error per connection.
    ext_errors_by_conn: BTreeMap<String, String>,
    /// Connections with inline "Browse items" expanded.
    browsing_conns: BTreeSet<String>,
    /// In-flight external restore ref.
    restoring_ext_ref: Option<String>,
    /// Selected field key for importing an external entry to local vault (per ref).
    import_field_key: BTreeMap<String, String>,
    /// Last external ref for which `detail_import_name_edit` was prefilled.
    import_prefilled_ref: Option<String>,
    /// Import RPC busy flag.
    import_busy: bool,
    /// Import inline error message.
    import_error: Option<String>,
    /// Inline Bitwarden connection unlock busy flag & error.
    conn_unlock_busy: bool,
    conn_unlock_error: Option<String>,
    conn_unlock_show_pw: bool,
    /// Connection lock busy flag.
    conn_lock_busy: Option<String>,
}

thread_local! {
    static DETAIL_UI: RefCell<DetailUiStore> = RefCell::new(DetailUiStore::default());
}

/// Cache external entries for a connection (callable by sibling lanes or our own browser).
pub fn cache_external_entries(conn: &str, entries: Vec<ExtEntry>) {
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.ext_entries_by_conn.insert(conn.to_owned(), entries);
        ui.ext_loading_conns.remove(conn);
        ui.ext_errors_by_conn.remove(conn);
    });
}

/// Select an external item into the detail pane and ensure its metadata is cached.
pub fn select_external_entry(s: &mut State, conn: String, entry: ExtEntry) {
    let ref_str = entry.r#ref.clone();
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        let list = ui.ext_entries_by_conn.entry(conn.clone()).or_default();
        if let Some(slot) = list.iter_mut().find(|e| e.r#ref == ref_str) {
            *slot = entry;
        } else {
            list.push(entry);
        }
    });
    s.viewers.secrets.selected_connection = Some(conn);
    s.viewers.secrets.selected_key = Some(ref_str);
}

enum ResolvedSelection<'a> {
    Empty,
    Local(&'a SecretInfo),
    Send(&'a SendRecord),
    Connection(&'a ConnInfo),
    External {
        conn: &'a ConnInfo,
        ref_text: String,
        entry: Option<ExtEntry>,
    },
}

fn resolve_selection(s: &State) -> ResolvedSelection<'_> {
    let sv = &s.viewers.secrets;
    let sel_key = sv.selected_key.as_deref();
    let sel_conn = sv.selected_connection.as_deref();

    if let Some(raw_key) = sel_key {
        // Explicit prefixed conventions (for scenes or external callers).
        if let Some(name) = raw_key.strip_prefix("local:") {
            if let Some(sec) = sv.items.iter().find(|it| it.name == name) {
                return ResolvedSelection::Local(sec);
            }
        }
        if let Some(id) = raw_key.strip_prefix("send:") {
            if let Some(rec) = sv.sends.iter().find(|r| r.id == id) {
                return ResolvedSelection::Send(rec);
            }
        }
        if let Some(cname) = raw_key.strip_prefix("conn:") {
            if let Some(c) = sv.connections.iter().find(|c| c.conn == cname) {
                return ResolvedSelection::Connection(c);
            }
        }
        if let Some(rest) = raw_key.strip_prefix("ext:") {
            if let Some((cname, ref_text)) = rest.split_once(':') {
                if let Some(conn) = sv.connections.iter().find(|c| c.conn == cname) {
                    let entry = lookup_cached_ext(s, cname, ref_text);
                    return ResolvedSelection::External {
                        conn,
                        ref_text: ref_text.to_owned(),
                        entry,
                    };
                }
            }
        }

        // Standard `vault_list_pane` convention:
        // - `selected_connection = None, selected_key = Some(name)` -> Local secret
        // - `selected_connection = Some(conn), selected_key = Some(id)` -> Send (if in sends) or External item
        if let Some(cname) = sel_conn {
            if let Some(rec) = sv
                .sends
                .iter()
                .find(|r| r.id == raw_key && (r.conn == cname || r.conn.is_empty()))
            {
                return ResolvedSelection::Send(rec);
            }
            if let Some(conn) = sv.connections.iter().find(|c| c.conn == cname) {
                let entry = lookup_cached_ext(s, cname, raw_key);
                return ResolvedSelection::External {
                    conn,
                    ref_text: raw_key.to_owned(),
                    entry,
                };
            }
        } else {
            if let Some(sec) = sv.items.iter().find(|it| it.name == raw_key) {
                return ResolvedSelection::Local(sec);
            }
            if let Some(rec) = sv.sends.iter().find(|r| r.id == raw_key) {
                return ResolvedSelection::Send(rec);
            }
            if let Some(conn) = sv.connections.iter().find(|c| c.conn == raw_key) {
                return ResolvedSelection::Connection(conn);
            }
        }
    } else if let Some(cname) = sel_conn {
        if let Some(conn) = sv.connections.iter().find(|c| c.conn == cname) {
            return ResolvedSelection::Connection(conn);
        }
    }

    ResolvedSelection::Empty
}

fn lookup_cached_ext(s: &State, conn: &str, ref_text: &str) -> Option<ExtEntry> {
    if let Some(entry) = DETAIL_UI.with(|cell| {
        cell.borrow()
            .ext_entries_by_conn
            .get(conn)
            .and_then(|list| list.iter().find(|e| e.r#ref == ref_text).cloned())
    }) {
        return Some(entry);
    }
    s.viewers
        .secrets
        .list
        .external_lists
        .get(conn)
        .and_then(|st| st.entries.iter().find(|e| e.r#ref == ref_text).cloned())
}

/// Automatically fetch external item metadata once when an uncached external item is selected.
pub fn poll(s: &mut State) -> bool {
    let conn_to_fetch = match resolve_selection(s) {
        ResolvedSelection::External {
            conn,
            entry: None,
            ..
        } if matches!(conn.status, ConnStatus::Ready) => {
            let should_fetch = DETAIL_UI.with(|cell| {
                let mut ui = cell.borrow_mut();
                if ui.ext_loading_conns.contains(&conn.conn)
                    || ui.ext_entries_by_conn.contains_key(&conn.conn)
                    || ui.ext_auto_fetched_conns.contains(&conn.conn)
                {
                    false
                } else {
                    ui.ext_auto_fetched_conns.insert(conn.conn.clone());
                    true
                }
            });
            should_fetch.then(|| conn.conn.clone())
        }
        _ => None,
    };

    if let Some(conn) = conn_to_fetch {
        fetch_connection_entries(s, conn, None);
        return true;
    }
    false
}

/// Frozen seam signature (`vault_detail_pane::view`).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);

    let body = match resolve_selection(s) {
        ResolvedSelection::Empty => empty_detail_view(s, cx, t),
        ResolvedSelection::Local(secret) => local_secret_detail_view(s, cx, t, secret),
        ResolvedSelection::Send(send) => send_detail_view(s, cx, t, send),
        ResolvedSelection::Connection(conn) => connection_detail_view(s, cx, t, conn),
        ResolvedSelection::External {
            conn,
            ref_text,
            entry,
        } => external_item_detail_view(s, cx, t, conn, &ref_text, entry.as_ref()),
    };

    let mut root = col()
        .key("secrets/detail-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.bg_page)
        .child(
            col()
                .key("secrets/detail-scroll")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .w_full()
                .scroll(ScrollSpec::default())
                .child(body),
        );

    if let Some(confirm_modal) = confirm_dialog_view(cx, t) {
        root = root.child(confirm_modal);
    }

    root
}

// ---------------------------------------------------------------------------
// 1. EmptyDetail
// ---------------------------------------------------------------------------

fn empty_detail_view(s: &State, cx: &mut Cx<State>, t: &Tok) -> El {
    let sv = &s.viewers.secrets;
    let local_count = sv.items.len();
    let conn_count = sv.connections.len();
    let active_sends = sv
        .sends
        .iter()
        .filter(|r| r.status == SendStatus::Active)
        .count();

    let vault_badge = match &sv.vault_status {
        Some(st) if st.state == "unsealed" => {
            let method = key_store_label(st.unsealed_by.as_deref().unwrap_or("keychain"));
            pill_badge(
                t,
                Some(icons::shield_check(11.0, t.success)),
                format!("Unsealed · {method}"),
                t.success_bg,
                t.success_border,
                t.success,
            )
        }
        Some(_) => pill_badge(
            t,
            Some(icons::lock(11.0, t.share_amber)),
            "Vault sealed".to_owned(),
            t.warning_bg,
            t.warning_border,
            t.warning,
        ),
        None => pill_badge(
            t,
            Some(icons::shield(11.0, t.fg_tertiary)),
            "Local keychain".to_owned(),
            t.layer_1,
            t.border,
            t.fg_secondary,
        ),
    };

    let icon_cluster = row()
        .items_center()
        .justify_center()
        .size(64.0, 64.0)
        .radius(radius::XL)
        .fill(t.layer_1)
        .border(1.0, t.border)
        .child(icons::key_round(26.0, t.fg_accent));

    let mut stats_row = row()
        .items_center()
        .justify_center()
        .flex_wrap()
        .gap(8.0)
        .child(pill_badge(
            t,
            Some(icons::lock(11.0, t.fg_secondary)),
            format!(
                "{local_count} local {}",
                if local_count == 1 { "secret" } else { "secrets" }
            ),
            t.layer_1,
            t.border,
            t.fg_secondary,
        ))
        .child(pill_badge(
            t,
            Some(icons::cloud(11.0, t.fg_secondary)),
            format!(
                "{conn_count} {}",
                if conn_count == 1 {
                    "connection"
                } else {
                    "connections"
                }
            ),
            t.layer_1,
            t.border,
            t.fg_secondary,
        ))
        .child(vault_badge);

    if active_sends > 0 {
        stats_row = stats_row.child(pill_badge(
            t,
            Some(icons::send(11.0, t.info)),
            format!(
                "{active_sends} active {}",
                if active_sends == 1 { "Send" } else { "Sends" }
            ),
            t.info_bg,
            t.info_border,
            t.info,
        ));
    }

    let add_secret_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::plus(13.0, t.primary_foreground),
            text: "Add secret".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key("secrets/detail/empty-add-secret")
            .has_svg(true),
    )
    .press_on_return()
    .on_press(|s: &mut State, tx: &mut Tx| {
        add_secret_modal::open_create(s, tx);
    });

    let add_conn_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::cloud(13.0, t.fg_secondary),
            text: "Add connection".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("secrets/detail/empty-add-conn")
            .has_svg(true),
    )
    .press_on_return()
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.viewers.secrets.add_conn.open = true;
    });

    col()
        .key("secrets/detail/empty")
        .w_full()
        .min_h(420.0)
        .items_center()
        .justify_center()
        .padding(32.0)
        .gap(16.0)
        .child(icon_cluster)
        .child(
            col()
                .max_w(420.0)
                .items_center()
                .gap(6.0)
                .child(
                    text("Keychain Vault")
                        .font(text_lg(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text("Select a secret, external connection, or Bitwarden Send from the list to inspect metadata, reveal values, manage versions, or share expiring links.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        )
        .child(stats_row)
        .child(
            row()
                .items_center()
                .justify_center()
                .gap(8.0)
                .pt(4.0)
                .child(add_secret_btn)
                .child(add_conn_btn),
        )
}

// ---------------------------------------------------------------------------
// 2. LocalSecretDetail
// ---------------------------------------------------------------------------

fn local_secret_detail_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    secret: &SecretInfo,
) -> El {
    let name = secret.name.clone();
    let placeholder = format!("{{{{secret:{}}}}}", secret.name);
    let placeholder_fb = format!("placeholder:local:{}", secret.name);
    let placeholder_copied = is_copied(&placeholder_fb);
    let ns = namespace_of(&secret.name);
    let wall_now = now_ms();

    let (versions_open, active_ver, restoring_this) = DETAIL_UI.with(|cell| {
        let ui = cell.borrow();
        let open = ui.versions_expanded.get(&name).copied().unwrap_or(true);
        let sel_v = ui
            .selected_version
            .get(&name)
            .copied()
            .unwrap_or(secret.current);
        let restoring = ui
            .restoring_version
            .as_ref()
            .is_some_and(|(n, _)| n == &name);
        (open, sel_v, restoring)
    });

    // Breadcrumb
    let mut crumb = row()
        .items_center()
        .gap(6.0)
        .child(icons::lock(12.0, t.fg_tertiary).shrink_by(0.0))
        .child(
            text("Local Vault")
                .font(text_px(11.5, 16.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );
    if let Some(ns_label) = ns {
        crumb = crumb
            .child(
                text("/")
                    .font(text_px(11.5, 16.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(
                text(ns_label)
                    .font(text_px(11.5, 16.0, weight::MEDIUM).mono())
                    .color(t.fg_secondary),
            );
    }

    // Header actions: Send, Edit/Rotate, Delete
    let has_bw = s.viewers.secrets.connections.iter().any(|c| c.backend == "bw");
    let send_name = secret.name.clone();
    let send_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::send(12.0, t.fg_secondary),
            text: "Send".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("secrets/detail/local-send/{}", secret.name))
            .has_svg(true),
    )
    .press_on_return()
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        send_dialog::open_for_text(s, send_name.clone(), send_name.clone(), None);
    });

    let sec_for_edit = secret.clone();
    let edit_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::pencil(12.0, t.fg_secondary),
            text: "Edit".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("secrets/detail/local-edit/{}", secret.name))
            .has_svg(true),
    )
    .press_on_return()
    .on_press(move |s: &mut State, tx: &mut Tx| {
        add_secret_modal::open_rotate(s, &sec_for_edit, tx);
    });

    let del_name = secret.name.clone();
    let del_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::trash_2(12.0, t.danger),
            text: "Delete".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("secrets/detail/local-del-hdr/{}", secret.name))
            .has_svg(true),
    )
    .press_on_return()
    .on_press(move |_s: &mut State, _tx: &mut Tx| {
        open_confirm(ConfirmAction::DeleteLocalSecret {
            name: del_name.clone(),
        });
    });

    let mut header_actions = row().items_center().gap(6.0).shrink_by(0.0);
    if has_bw {
        header_actions = header_actions.child(send_btn);
    } else {
        // Still offer Send so user can see the Bitwarden guidance if desired.
        header_actions = header_actions.child(send_btn);
    }
    header_actions = header_actions.child(edit_btn).child(del_btn);

    let title_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            row()
                .min_w(0.0)
                .grow(1.0)
                .items_center()
                .gap(10.0)
                .child(
                    row()
                        .size(34.0, 34.0)
                        .items_center()
                        .justify_center()
                        .radius(radius::MD)
                        .fill(t.layer_1)
                        .border(1.0, t.border)
                        .shrink_by(0.0)
                        .child(icons::key_round(16.0, t.fg_accent)),
                )
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text(secret.name.clone())
                                .font(text_base(weight::SEMIBOLD).mono())
                                .color(t.fg_primary)
                                .truncate(),
                        )
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(pill_badge(
                                    t,
                                    Some(icons::lock(10.0, t.fg_secondary)),
                                    "Local Vault".to_owned(),
                                    t.layer_1,
                                    t.border,
                                    t.fg_secondary,
                                ))
                                .child(pill_badge(
                                    t,
                                    None,
                                    format!("v{}", secret.current),
                                    t.layer_1,
                                    t.border,
                                    t.fg_secondary,
                                )),
                        ),
                ),
        )
        .child(header_actions);

    // Badges row: keystore, expiry, copyable placeholder
    let key_store_name = s
        .viewers
        .secrets
        .vault_status
        .as_ref()
        .and_then(|v| v.unsealed_by.as_deref())
        .unwrap_or("keychain");
    let mut badges = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(6.0)
        .child(pill_badge(
            t,
            Some(icons::shield_check(11.0, t.success)),
            key_store_label(key_store_name).to_owned(),
            t.success_bg,
            t.success_border,
            t.success,
        ));

    if let Some(exp) = &secret.expires {
        let (exp_label, is_expired, is_soon) = describe_expiry(exp, wall_now);
        let (bg, bd, fg) = if is_expired {
            (t.danger_bg, t.danger_border, t.danger)
        } else if is_soon {
            (t.warning_bg, t.warning_border, t.share_amber)
        } else {
            (t.layer_1, t.border, t.fg_secondary)
        };
        badges = badges.child(pill_badge(
            t,
            Some(icons::clock(11.0, fg)),
            exp_label,
            bg,
            bd,
            fg,
        ));
    }

    let ph_copy = placeholder.clone();
    let ph_fb_copy = placeholder_fb.clone();
    badges = badges.child(
        row()
            .key(format!("secrets/detail/local-placeholder/{}", secret.name))
            .items_center()
            .gap(5.0)
            .h(24.0)
            .px(8.0)
            .radius(radius::FULL)
            .fill(t.layer_1)
            .border(1.0, t.border)
            .hover(t.layer_2)
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                copy_plain_text(
                    s,
                    ph_copy.clone(),
                    &ph_fb_copy,
                    Some("Copied placeholder reference"),
                    tx,
                );
            })
            .child(
                text(placeholder)
                    .font(text_px(11.0, 14.0, weight::NORMAL).mono())
                    .color(t.fg_secondary),
            )
            .child(if placeholder_copied {
                icons::check(11.0, t.success)
            } else {
                icons::copy(11.0, t.fg_tertiary)
            })
            .child(
                text(if placeholder_copied { "Copied" } else { "" })
                    .font(text_px(10.5, 14.0, weight::MEDIUM))
                    .color(t.success),
            ),
    );

    // Value / Fields section
    let value_section = local_value_card(s, cx, t, secret, wall_now);

    // Notes section
    let sec_for_note = secret.clone();
    let notes_section = section_card(
        t,
        "Notes",
        None,
        col().w_full().gap(6.0).child(if secret.note.trim().is_empty() {
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    text("No note added for this secret.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    button_with(
                        cx,
                        "Add note",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("secrets/detail/local-add-note/{}", secret.name)),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        add_secret_modal::open_rotate(s, &sec_for_note, tx);
                    }),
                )
        } else {
            text(secret.note.clone())
                .font(text_sm(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
        }),
    );

    // Metadata 2-column grid
    let updated_rel = format_relative_time(&secret.updated, wall_now);
    let updated_abs = format_date_time(&secret.updated);
    let exp_display = secret
        .expires
        .as_deref()
        .map(|e| describe_expiry(e, wall_now).0)
        .unwrap_or_else(|| "Never".to_owned());

    let meta_grid = section_card(
        t,
        "Details",
        None,
        col()
            .w_full()
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(12.0)
                    .child(meta_cell(
                        t,
                        "Updated",
                        &updated_rel,
                        Some(&updated_abs),
                    ))
                    .child(meta_cell(
                        t,
                        "Current version",
                        &format!("v{}", secret.current),
                        Some(&format!("{} kept", secret.versions.len().max(1))),
                    )),
            )
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(12.0)
                    .child(meta_cell(
                        t,
                        "Source",
                        if secret.source.is_empty() {
                            "local"
                        } else {
                            secret.source.as_str()
                        },
                        None,
                    ))
                    .child(meta_cell(t, "Expires", &exp_display, None)),
            ),
    );

    // Version history collapsible list
    let versions_section = local_versions_section(
        cx,
        t,
        secret,
        versions_open,
        active_ver,
        restoring_this,
        wall_now,
    );

    // Danger zone
    let del_name_dz = secret.name.clone();
    let danger_zone = danger_card(
        cx,
        t,
        "Delete secret",
        "Permanently removes this secret and all stored versions from the local vault. References in prompts or configs will stop resolving.",
        "Delete secret",
        &format!("secrets/detail/local-delete/{}", secret.name),
        move |_s: &mut State, _tx: &mut Tx| {
            open_confirm(ConfirmAction::DeleteLocalSecret {
                name: del_name_dz.clone(),
            });
        },
    );

    col()
        .key(format!("secrets/detail/local/{}", secret.name))
        .w_full()
        .min_w(0.0)
        .max_w(760.0)
        .padding(24.0)
        .gap(16.0)
        .child(crumb)
        .child(title_row)
        .child(badges)
        .child(value_section)
        .child(notes_section)
        .child(meta_grid)
        .child(versions_section)
        .child(danger_zone)
}

fn local_value_card(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    secret: &SecretInfo,
    wall_now: u64,
) -> El {
    let key = secret.name.clone();
    let revealed = s.viewers.secrets.revealed.get(&key);
    let shown = DETAIL_UI.with(|cell| cell.borrow().local_shown.contains(&key));
    let copied = is_copied(&format!("local-val:{key}"));

    if let Some(rev) = revealed {
        let rem_secs =
            remaining_ms_for(rev.expires_at_ms, wall_now, wall_now as f64).div_ceil(1_000);
        let val_copy = rev.value.clone();
        let key_eye = key.clone();
        let key_copy = key.clone();
        let key_hide = key.clone();

        let is_totp_like = secret.name.to_ascii_lowercase().contains("totp")
            || (rev.value.trim().len() == 6 && rev.value.trim().chars().all(|c| c.is_ascii_digit()));

        let mut body = col().w_full().min_w(0.0).gap(8.0);
        if is_totp_like {
            let period = 30_u32;
            let rem = period - ((wall_now / 1_000) as u32 % period);
            body = body.child(totp_bar_view(t, &rev.value, rem, period));
        }

        let display = if shown {
            rev.value.clone()
        } else {
            "••••••••••••".to_owned()
        };

        let field_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border)
            .child(
                text(display)
                    .font(text_xs_mono(weight::NORMAL).tracking(if shown { 0.0 } else { 1.5 }))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(
                row()
                    .items_center()
                    .gap(4.0)
                    .shrink_by(0.0)
                    .child(
                        text(format!("{rem_secs}s"))
                            .font(text_px(11.0, 14.0, weight::MEDIUM).mono().features("'tnum' 1"))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        button_with(
                            cx,
                            if shown {
                                icons::eye_off(13.0, t.fg_secondary)
                            } else {
                                icons::eye(13.0, t.fg_secondary)
                            },
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key(format!("secrets/detail/local-eye/{key}"))
                                .a11y_label(if shown { "Hide value" } else { "Show value" }),
                        )
                        .press_on_return()
                        .on_press(move |_s: &mut State, _tx: &mut Tx| {
                            DETAIL_UI.with(|cell| {
                                let mut ui = cell.borrow_mut();
                                if !ui.local_shown.remove(&key_eye) {
                                    ui.local_shown.insert(key_eye.clone());
                                }
                            });
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::IconText {
                                icon: if copied {
                                    icons::check(12.0, t.success)
                                } else {
                                    icons::copy(12.0, t.fg_secondary)
                                },
                                text: if copied {
                                    "Copied".to_owned()
                                } else {
                                    "Copy".to_owned()
                                },
                            },
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .key(format!("secrets/detail/local-copy-val/{key}"))
                                .has_svg(true),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            copy_secret_value(
                                s,
                                val_copy.clone(),
                                &format!("local-val:{key_copy}"),
                                tx,
                            );
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            "Hide",
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("secrets/detail/local-hide/{key}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            hide_key(s, &key_hide, tx);
                            DETAIL_UI.with(|cell| {
                                cell.borrow_mut().local_shown.remove(&key_hide);
                            });
                        }),
                    ),
            );

        body = body.child(field_row);
        return section_card(t, "Secret value", Some("Auto-hides after 30s"), body);
    }

    // Default masked write-only value well for local vault secrets (`VaultDetailPane.tsx`).
    let sec_rotate = secret.clone();
    let placeholder = format!("{{{{secret:{}}}}}", secret.name);
    let ph_fb = format!("local-ref-well:{}", secret.name);
    let ph_copied = is_copied(&ph_fb);

    let masked_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(12.0)
        .py(10.0)
        .radius(radius::SM)
        .fill(t.bg_page)
        .border(1.0, t.border)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .min_w(0.0)
                .child(icons::lock(13.0, t.fg_tertiary).shrink_by(0.0))
                .child(
                    text("••••••••••••")
                        .font(text_sm(weight::MEDIUM).mono().tracking(2.0))
                        .color(t.fg_secondary),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(6.0)
                .shrink_by(0.0)
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: if ph_copied {
                                icons::check(12.0, t.success)
                            } else {
                                icons::copy(12.0, t.fg_secondary)
                            },
                            text: if ph_copied {
                                "Copied".to_owned()
                            } else {
                                "Copy ref".to_owned()
                            },
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("secrets/detail/local-copy-ref/{}", secret.name))
                            .has_svg(true),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        copy_plain_text(
                            s,
                            placeholder.clone(),
                            &ph_fb,
                            Some("Copied placeholder reference"),
                            tx,
                        );
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::refresh_cw(12.0, t.fg_secondary),
                            text: "Rotate".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("secrets/detail/local-rotate/{}", secret.name))
                            .has_svg(true),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        add_secret_modal::open_rotate(s, &sec_rotate, tx);
                    }),
                ),
        );

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(masked_row)
        .child(
            text("Local vault values are write-only at rest. Reference via placeholder in prompts or tools, or rotate to store a new version.")
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );

    if let Some(card_fields) = reveal::show_card_fields_view(s, cx, &secret.name) {
        content = content.child(card_fields);
    }

    section_card(t, "Secret value", None, content)
}

fn local_versions_section(
    cx: &mut Cx<State>,
    t: &Tok,
    secret: &SecretInfo,
    expanded: bool,
    active_ver: u32,
    restoring: bool,
    wall_now: u64,
) -> El {
    let versions: Vec<VersionInfo> = if secret.versions.is_empty() {
        vec![VersionInfo {
            v: secret.current,
            created: secret.updated.clone(),
            source: secret.source.clone(),
        }]
    } else {
        secret.versions.clone()
    };

    let name_toggle = secret.name.clone();
    let header = row()
        .key(format!("secrets/detail/versions-toggle/{}", secret.name))
        .w_full()
        .items_center()
        .justify_between()
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |_s: &mut State, _tx: &mut Tx| {
            DETAIL_UI.with(|cell| {
                let mut ui = cell.borrow_mut();
                let cur = ui.versions_expanded.get(&name_toggle).copied().unwrap_or(true);
                ui.versions_expanded.insert(name_toggle.clone(), !cur);
            });
        })
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(if expanded {
                    icons::chevron_down(14.0, t.fg_secondary)
                } else {
                    icons::chevron_right(14.0, t.fg_secondary)
                })
                .child(
                    text(format!("Version history ({})", versions.len()))
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary),
                ),
        )
        .child(
            text(if expanded { "Hide" } else { "Show" })
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.layer_1)
        .border(1.0, t.border)
        .child(header);

    if !expanded {
        return card;
    }

    // Version pills row
    let mut pills = row().w_full().flex_wrap().items_center().gap(6.0);
    for ver in &versions {
        let is_sel = ver.v == active_ver;
        let is_cur = ver.v == secret.current;
        let n_clone = secret.name.clone();
        let v_num = ver.v;
        pills = pills.child(
            row()
                .key(format!("secrets/detail/ver-pill/{}/{}", secret.name, ver.v))
                .items_center()
                .gap(4.0)
                .h(24.0)
                .px(8.0)
                .radius(radius::FULL)
                .fill(if is_sel { t.layer_2 } else { t.bg_page })
                .border(1.0, if is_sel { t.fg_accent } else { t.border })
                .hover(t.layer_2.alpha(0.7))
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |_s: &mut State, _tx: &mut Tx| {
                    DETAIL_UI.with(|cell| {
                        cell.borrow_mut().selected_version.insert(n_clone.clone(), v_num);
                    });
                })
                .child(
                    text(format!("v{}", ver.v))
                        .font(text_px(
                            11.0,
                            14.0,
                            if is_sel { weight::SEMIBOLD } else { weight::MEDIUM },
                        ).mono())
                        .color(if is_sel { t.fg_primary } else { t.fg_secondary }),
                )
                .child(if is_cur {
                    text("current")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.success)
                } else {
                    el().size(0.0, 0.0)
                }),
        );
    }
    card = card.child(pills);

    // Active version detail card + Restore button
    if let Some((idx, ver)) = versions
        .iter()
        .enumerate()
        .find(|(_, v)| v.v == active_ver)
        .or_else(|| versions.first().map(|v| (0, v)))
    {
        let is_cur = ver.v == secret.current;
        let back_offset = idx.min(u8::MAX as usize) as u8;
        let mut ver_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(10.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle)
            .child(
                col()
                    .min_w(0.0)
                    .grow(1.0)
                    .gap(2.0)
                    .child(
                        text(format!(
                            "Version v{} · {}",
                            ver.v,
                            if ver.source.is_empty() {
                                "user"
                            } else {
                                ver.source.as_str()
                            }
                        ))
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary),
                    )
                    .child(
                        text(format!(
                            "{} ({})",
                            format_relative_time(&ver.created, wall_now),
                            format_date_time(&ver.created)
                        ))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                    ),
            );

        if !is_cur && back_offset > 0 {
            let n_rest = secret.name.clone();
            let v_target = ver.v;
            let mut restore_btn = button_with(
                cx,
                ButtonContent::IconText {
                    icon: if restoring {
                        icons::loader_2(12.0, t.fg_secondary)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        icons::rotate_ccw(12.0, t.fg_secondary)
                    },
                    text: if restoring {
                        "Restoring…".to_owned()
                    } else {
                        format!("Restore v{v_target}")
                    },
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("secrets/detail/ver-restore/{}/{}", secret.name, ver.v))
                    .disabled(restoring)
                    .has_svg(true),
            )
            .press_on_return();
            if !restoring {
                restore_btn = restore_btn.on_press(move |s: &mut State, _tx: &mut Tx| {
                    restore_local_version(s, n_rest.clone(), back_offset, v_target);
                });
            }
            ver_row = ver_row.child(restore_btn);
        }

        card = card.child(ver_row);
    }

    card
}

fn restore_local_version(s: &mut State, name: String, back: u8, target_v: u32) {
    DETAIL_UI.with(|cell| {
        cell.borrow_mut().restoring_version = Some((name.clone(), target_v));
    });
    let name_c = name.clone();
    s.rpc.call::<methods::RestoreSecret>((name, back), move |s, res, _tx| {
        DETAIL_UI.with(|cell| {
            cell.borrow_mut().restoring_version = None;
        });
        match res {
            Ok(info) => {
                if let Some(slot) = s
                    .viewers
                    .secrets
                    .items
                    .iter_mut()
                    .find(|it| it.name == info.name)
                {
                    *slot = info.clone();
                }
                DETAIL_UI.with(|cell| {
                    cell.borrow_mut()
                        .selected_version
                        .insert(info.name.clone(), info.current);
                });
                push_success_notice(s, format!("Restored {} v{target_v} as v{}", info.name, info.current));
            }
            Err(err) => {
                push_error_notice(s, format!("Failed to restore {name_c}: {}", err.message));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 3. ExternalItemDetail
// ---------------------------------------------------------------------------

fn external_item_detail_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    conn: &ConnInfo,
    ref_text: &str,
    entry_opt: Option<&ExtEntry>,
) -> El {
    let wall_now = now_ms();
    let is_aws = conn.backend == "aws";
    let backend_name = if is_aws { "AWS" } else { "Bitwarden" };

    // Synthesize a lightweight view if the entry metadata hasn't been cached yet.
    let fallback_entry = ExtEntry {
        collection_ids: None,
        keys: Vec::new(),
        kind: if is_aws { "string" } else { "login" }.to_owned(),
        location: conn.summary.clone(),
        name: ref_text
            .rsplit('/')
            .next()
            .unwrap_or(ref_text)
            .to_owned(),
        org_id: None,
        recoverable_until: None,
        r#ref: ref_text.to_owned(),
        versions: Vec::new(),
    };
    let entry = entry_opt.unwrap_or(&fallback_entry);
    let is_deleted = entry.recoverable_until.is_some();

    let (revs_open, restoring_ext, import_busy, import_err, selected_import_key) =
        DETAIL_UI.with(|cell| {
            let ui = cell.borrow();
            (
                ui.ext_revisions_expanded
                    .get(&entry.r#ref)
                    .copied()
                    .unwrap_or(false),
                ui.restoring_ext_ref.as_deref() == Some(entry.r#ref.as_str()),
                ui.import_busy,
                ui.import_error.clone(),
                ui.import_field_key.get(&entry.r#ref).cloned(),
            )
        });

    // Clickable connection breadcrumb
    let conn_back = conn.conn.clone();
    let crumb = row()
        .items_center()
        .gap(6.0)
        .child(
            row()
                .key(format!("secrets/detail/ext-crumb/{}", conn.conn))
                .items_center()
                .gap(5.0)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    clear_all_revealed(s, tx);
                    s.viewers.secrets.selected_key = None;
                    s.viewers.secrets.selected_connection = Some(conn_back.clone());
                })
                .child(icons::arrow_left(12.0, t.fg_tertiary))
                .child(
                    text(conn.conn.clone())
                        .font(text_px(11.5, 16.0, weight::MEDIUM).mono())
                        .color(t.fg_secondary),
                ),
        )
        .child(
            text("/")
                .font(text_px(11.5, 16.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(
            text(entry.name.clone())
                .font(text_px(11.5, 16.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );

    // Header actions: Restore (if deleted), Copy ref, Send
    let default_key = default_external_key(entry);
    let primary_ref = match default_key {
        Some(k) => format!("{}#{k}", entry.r#ref),
        None => entry.r#ref.clone(),
    };
    let placeholder = format!("{{{{secret:{primary_ref}}}}}");
    let ph_fb = format!("ext-ph:{}", entry.r#ref);
    let ph_copied = is_copied(&ph_fb);

    let mut actions = row().items_center().gap(6.0).shrink_by(0.0);

    if is_deleted {
        let cname_rest = conn.conn.clone();
        let r_rest = entry.r#ref.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: if restoring_ext {
                        icons::loader_2(12.0, t.primary_foreground)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        icons::rotate_ccw(12.0, t.primary_foreground)
                    },
                    text: if restoring_ext {
                        "Restoring…".to_owned()
                    } else {
                        "Restore".to_owned()
                    },
                },
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("secrets/detail/ext-restore/{}", entry.r#ref))
                    .disabled(restoring_ext)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                restore_external_item(s, cname_rest.clone(), r_rest.clone());
            }),
        );
    }

    let ph_copy = placeholder.clone();
    let ph_fb_c = ph_fb.clone();
    actions = actions.child(
        button_with(
            cx,
            ButtonContent::IconText {
                icon: if ph_copied {
                    icons::check(12.0, t.success)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                },
                text: if ph_copied {
                    "Copied".to_owned()
                } else {
                    "Copy ref".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("secrets/detail/ext-copy-ref/{}", entry.r#ref))
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            copy_plain_text(
                s,
                ph_copy.clone(),
                &ph_fb_c,
                Some("Copied placeholder reference"),
                tx,
            );
        }),
    );

    if !is_deleted {
        let send_src = primary_ref.clone();
        let send_lbl = entry.name.clone();
        let pref_conn = if conn.backend == "bw" {
            Some(conn.conn.clone())
        } else {
            None
        };
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::send(12.0, t.fg_secondary),
                    text: "Send".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("secrets/detail/ext-send/{}", entry.r#ref))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                send_dialog::open_for_text(
                    s,
                    send_src.clone(),
                    send_lbl.clone(),
                    pref_conn.clone(),
                );
            }),
        );
    }

    let title_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            row()
                .min_w(0.0)
                .grow(1.0)
                .items_center()
                .gap(10.0)
                .child(
                    row()
                        .size(34.0, 34.0)
                        .items_center()
                        .justify_center()
                        .radius(radius::MD)
                        .fill(t.layer_1)
                        .border(1.0, t.border)
                        .shrink_by(0.0)
                        .child(if is_aws {
                            icons::cloud(16.0, t.fg_accent)
                        } else {
                            icons::shield(16.0, t.fg_accent)
                        }),
                )
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text(entry.name.clone())
                                .font(text_base(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .truncate(),
                        )
                        .child(
                            row()
                                .items_center()
                                .flex_wrap()
                                .gap(6.0)
                                .child(pill_badge(
                                    t,
                                    None,
                                    format!("{backend_name} · {}", conn.conn),
                                    t.layer_1,
                                    t.border,
                                    t.fg_secondary,
                                ))
                                .child(pill_badge(
                                    t,
                                    None,
                                    entry.kind.replace('_', " "),
                                    t.layer_1,
                                    t.border,
                                    t.fg_secondary,
                                )),
                        ),
                ),
        )
        .child(actions);

    let mut page = col()
        .key(format!("secrets/detail/ext/{}/{}", conn.conn, entry.r#ref))
        .w_full()
        .min_w(0.0)
        .max_w(760.0)
        .padding(24.0)
        .gap(16.0)
        .child(crumb)
        .child(title_row);

    // Recoverable deleted banner if in trash / pending deletion
    if let Some(until) = &entry.recoverable_until {
        page = page.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icons::alert_triangle(14.0, t.share_amber).shrink_by(0.0))
                .child(
                    text(format!(
                        "Scheduled for deletion — recoverable until {}",
                        format_date_time(until)
                    ))
                    .font(text_xs(weight::NORMAL))
                    .color(t.warning)
                    .wrap(),
                ),
        );
    }

    // Reference & Location card
    page = page.child(section_card(
        t,
        "Reference & location",
        None,
        col()
            .w_full()
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(12.0)
                    .child(meta_cell(t, "Reference", &entry.r#ref, None))
                    .child(meta_cell(
                        t,
                        "Location",
                        if entry.location.is_empty() {
                            conn.summary.as_str()
                        } else {
                            entry.location.as_str()
                        },
                        None,
                    )),
            ),
    ));

    // Fields & Reveal rows
    let field_refs = external_value_refs(entry);
    let mut fields_col = col().w_full().min_w(0.0).gap(8.0);
    if !conn.settings.allow_reveal {
        fields_col = fields_col.child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::lock(12.0, t.fg_tertiary).shrink_by(0.0))
                .child(
                    text("Reveal is disabled for this connection in connection settings.")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    for (field_label, full_ref) in &field_refs {
        let ph_str = format!("{{{{secret:{full_ref}}}}}");
        let fb = format!("ext-field-ph:{full_ref}");
        let copied = is_copied(&fb);
        let ph_c = ph_str.clone();
        let fb_c = fb.clone();

        let mut field_card = col()
            .key(format!("secrets/detail/ext-field/{full_ref}"))
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        col()
                            .min_w(0.0)
                            .grow(1.0)
                            .gap(2.0)
                            .child(
                                text(field_label.clone())
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_primary),
                            )
                            .child(
                                text(ph_str)
                                    .font(text_px(11.0, 14.0, weight::NORMAL).mono())
                                    .color(t.fg_tertiary)
                                    .truncate(),
                            ),
                    )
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
                                    "Copy ref".to_owned()
                                },
                            },
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("secrets/detail/ext-field-copy/{full_ref}"))
                                .has_svg(true),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            copy_plain_text(
                                s,
                                ph_c.clone(),
                                &fb_c,
                                Some("Copied field reference"),
                                tx,
                            );
                        }),
                    ),
            );

        // Reveal widget (`Reveal.tsx` 1:1 port: 30 s auto-remask, Eye toggle, Copy, Hide, TOTP bar)
        if !is_deleted {
            if let Some(rev_el) = reveal_field_view(
                s,
                cx,
                &conn.conn,
                full_ref,
                field_label,
                conn.settings.allow_reveal,
            ) {
                field_card = field_card.child(rev_el);
            }
        }

        fields_col = fields_col.child(field_card);
    }

    page = page.child(section_card(
        t,
        "Fields",
        Some("Values auto-hide after 30s"),
        fields_col,
    ));

    // Revisions collapsible section
    if !entry.versions.is_empty() {
        let r_toggle = entry.r#ref.clone();
        let rev_header = row()
            .key(format!("secrets/detail/ext-revs-toggle/{}", entry.r#ref))
            .w_full()
            .items_center()
            .justify_between()
            .cursor(Cursor::Pointer)
            .press_on_return()
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                DETAIL_UI.with(|cell| {
                    let mut ui = cell.borrow_mut();
                    let cur = ui.ext_revisions_expanded.get(&r_toggle).copied().unwrap_or(false);
                    ui.ext_revisions_expanded.insert(r_toggle.clone(), !cur);
                });
            })
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(if revs_open {
                        icons::chevron_down(14.0, t.fg_secondary)
                    } else {
                        icons::chevron_right(14.0, t.fg_secondary)
                    })
                    .child(
                        text(format!("Revisions ({})", entry.versions.len()))
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    ),
            )
            .child(
                text(if revs_open { "Hide" } else { "Show" })
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );

        let mut rev_card = col()
            .w_full()
            .min_w(0.0)
            .padding(14.0)
            .gap(8.0)
            .radius(radius::MD)
            .fill(t.layer_1)
            .border(1.0, t.border)
            .child(rev_header);

        if revs_open {
            for v in &entry.versions {
                let mut vrow = row()
                    .key(format!("secrets/detail/ext-rev/{}/{}", entry.r#ref, v.id))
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
                        text(v.id.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_primary)
                            .truncate(),
                    );
                let mut right = row().items_center().gap(6.0).shrink_by(0.0);
                for stage in &v.stages {
                    right = right.child(pill_badge(
                        t,
                        None,
                        stage.clone(),
                        t.layer_1,
                        t.border,
                        t.fg_secondary,
                    ));
                }
                if let Some(ch) = &v.changed {
                    right = right.child(
                        text(format_relative_time(ch, wall_now))
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    );
                }
                vrow = vrow.child(right);
                rev_card = rev_card.child(vrow);
            }
        }
        page = page.child(rev_card);
    }

    // Import snapshot to local vault form (only for live entries)
    if !is_deleted {
        let suggested = suggest_import_name(&entry.name);
        let name_fallback = TextEdit::new(&suggested);
        let import_name_ref =
            if s.viewers.secrets.add_secret.detail_import_name_edit.text.is_empty() {
                &name_fallback
            } else {
                &s.viewers.secrets.add_secret.detail_import_name_edit
            };
        let eff_import_name = import_name_ref.text.trim().to_owned();
        let import_name_err = validate_secret_name(&eff_import_name);

        let import_ref = match selected_import_key
            .as_deref()
            .or_else(|| default_key)
        {
            Some(k) => format!("{}#{k}", entry.r#ref),
            None => entry.r#ref.clone(),
        };

        let mut import_body = col().w_full().min_w(0.0).gap(8.0);

        if entry.keys.len() > 1 {
            let mut key_chips = row().w_full().flex_wrap().items_center().gap(5.0);
            let cur_k = selected_import_key
                .as_deref()
                .or(default_key)
                .unwrap_or("");
            for k in &entry.keys {
                let active = cur_k == k.as_str();
                let ref_k = entry.r#ref.clone();
                let k_val = k.clone();
                key_chips = key_chips.child(
                    row()
                        .key(format!("secrets/detail/import-key/{}/{}", entry.r#ref, k))
                        .items_center()
                        .h(22.0)
                        .px(8.0)
                        .radius(radius::FULL)
                        .fill(if active { t.layer_2 } else { t.bg_page })
                        .border(1.0, if active { t.fg_accent } else { t.border })
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |_s: &mut State, _tx: &mut Tx| {
                            DETAIL_UI.with(|cell| {
                                cell.borrow_mut()
                                    .import_field_key
                                    .insert(ref_k.clone(), k_val.clone());
                            });
                        })
                        .child(
                            text(k.clone())
                                .font(text_px(11.0, 14.0, weight::MEDIUM).mono())
                                .color(if active { t.fg_primary } else { t.fg_secondary }),
                        ),
                );
            }
            import_body = import_body.child(key_chips);
        }

        let name_input = input_with(
            cx,
            format!("secrets/detail/import-name/{}", entry.r#ref),
            import_name_ref,
            InputProps::default()
                .placeholder("Local vault name")
                .disabled(import_busy)
                .invalid(import_name_err.is_some()),
        )
        .h(32.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.detail_import_name_edit);

        let note_input = input_with(
            cx,
            format!("secrets/detail/import-note/{}", entry.r#ref),
            &s.viewers.secrets.add_secret.detail_import_note_edit,
            InputProps::default()
                .placeholder("Note (optional)")
                .disabled(import_busy),
        )
        .h(32.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.detail_import_note_edit);

        let cname_imp = conn.conn.clone();
        let ref_imp = import_ref.clone();
        let fallback_name_imp = suggested.clone();
        let can_import = !import_busy && import_name_err.is_none();

        let mut imp_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if import_busy {
                    icons::loader_2(12.0, t.primary_foreground)
                        .looping(LoopSpec::rotation(1.0).essential(true))
                } else {
                    icons::download(12.0, t.primary_foreground)
                },
                text: if import_busy {
                    "Importing…".to_owned()
                } else {
                    "Import snapshot".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("secrets/detail/import-submit/{}", entry.r#ref))
                .disabled(!can_import)
                .has_svg(true),
        )
        .press_on_return();
        if can_import {
            imp_btn = imp_btn.on_press(move |s: &mut State, _tx: &mut Tx| {
                let target_name =
                    if s.viewers.secrets.add_secret.detail_import_name_edit.text.trim().is_empty() {
                        fallback_name_imp.clone()
                    } else {
                        s.viewers
                            .secrets
                            .add_secret
                            .detail_import_name_edit
                            .text
                            .trim()
                            .to_owned()
                    };
                let note_raw = s
                    .viewers
                    .secrets
                    .add_secret
                    .detail_import_note_edit
                    .text
                    .trim()
                    .to_owned();
                let note_opt = if note_raw.is_empty() {
                    None
                } else {
                    Some(note_raw)
                };
                import_external_snapshot(s, cname_imp.clone(), ref_imp.clone(), target_name, note_opt);
            });
        }

        import_body = import_body
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(8.0)
                    .child(name_input)
                    .child(note_input),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(if let Some(err) = import_name_err {
                            err.to_owned()
                        } else if let Some(err) = import_err {
                            err
                        } else {
                            "Copies the current value once into the encrypted local vault."
                                .to_owned()
                        })
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(if import_name_err.is_some() {
                            t.danger
                        } else {
                            t.fg_tertiary
                        })
                        .wrap(),
                    )
                    .child(imp_btn),
            );

        page = page.child(section_card(
            t,
            "Import to local vault",
            None,
            import_body,
        ));
    }

    // Danger zone: Delete (recoverable) + optional Delete permanently
    let mut dz_buttons = row().items_center().gap(8.0).shrink_by(0.0);
    if !is_deleted {
        let cname_d = conn.conn.clone();
        let ref_d = entry.r#ref.clone();
        let ename_d = entry.name.clone();
        let rec_days = conn.settings.delete_recovery_days;
        let back_d = conn.backend.clone();
        dz_buttons = dz_buttons.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::trash_2(12.0, t.primary_foreground),
                    text: if is_aws {
                        format!("Delete ({rec_days}d recovery)")
                    } else {
                        "Move to trash".to_owned()
                    },
                },
                ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                    .key(format!("secrets/detail/ext-del/{}", entry.r#ref))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                open_confirm(ConfirmAction::DeleteExternal {
                    conn: cname_d.clone(),
                    ref_text: ref_d.clone(),
                    name: ename_d.clone(),
                    permanent: false,
                    recovery_days: rec_days,
                    backend: back_d.clone(),
                });
            }),
        );
    }

    if conn.settings.allow_permanent_delete {
        let cname_p = conn.conn.clone();
        let ref_p = entry.r#ref.clone();
        let ename_p = entry.name.clone();
        let back_p = conn.backend.clone();
        dz_buttons = dz_buttons.child(
            button_with(
                cx,
                "Delete permanently",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("secrets/detail/ext-del-perm/{}", entry.r#ref)),
            )
            .press_on_return()
            .on_press(move |_s: &mut State, _tx: &mut Tx| {
                open_confirm(ConfirmAction::DeleteExternal {
                    conn: cname_p.clone(),
                    ref_text: ref_p.clone(),
                    name: ename_p.clone(),
                    permanent: true,
                    recovery_days: 0,
                    backend: back_p.clone(),
                });
            }),
        );
    }

    page = page.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(12.0)
            .padding(14.0)
            .radius(radius::MD)
            .fill(t.danger_bg)
            .border(1.0, t.danger_border)
            .child(
                col()
                    .min_w(0.0)
                    .grow(1.0)
                    .gap(2.0)
                    .child(
                        text("Delete external item")
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.danger),
                    )
                    .child(
                        text(if is_aws {
                            format!(
                                "Schedules deletion in AWS Secrets Manager with a {}-day recovery window.",
                                conn.settings.delete_recovery_days
                            )
                        } else {
                            "Moves the item to your Bitwarden trash (or removes it permanently if enabled)."
                                .to_owned()
                        })
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                    ),
            )
            .child(dz_buttons),
    );

    page
}

fn restore_external_item(s: &mut State, conn: String, ref_text: String) {
    DETAIL_UI.with(|cell| {
        cell.borrow_mut().restoring_ext_ref = Some(ref_text.clone());
    });
    let conn_c = conn.clone();
    let ref_c = ref_text.clone();
    s.rpc.call::<methods::RestoreExternalSecret>(
        (conn, ref_text),
        move |s, res, _tx| {
            DETAIL_UI.with(|cell| {
                cell.borrow_mut().restoring_ext_ref = None;
            });
            match res {
                Ok(_) => {
                    DETAIL_UI.with(|cell| {
                        if let Some(list) = cell.borrow_mut().ext_entries_by_conn.get_mut(&conn_c) {
                            if let Some(e) = list.iter_mut().find(|e| e.r#ref == ref_c) {
                                e.recoverable_until = None;
                            }
                        }
                    });
                    push_success_notice(s, "Restored external secret");
                }
                Err(err) => {
                    push_error_notice(s, format!("Restore failed: {}", err.message));
                }
            }
        },
    );
}

fn import_external_snapshot(
    s: &mut State,
    conn: String,
    ref_text: String,
    name: String,
    note: Option<String>,
) {
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.import_busy = true;
        ui.import_error = None;
    });
    let name_c = name.clone();
    s.rpc.call::<methods::ImportExternalSecret>(
        (conn, ref_text, name, note),
        move |s, res, _tx| {
            DETAIL_UI.with(|cell| {
                cell.borrow_mut().import_busy = false;
            });
            match res {
                Ok(info) => {
                    let items = &mut s.viewers.secrets.items;
                    if let Some(slot) = items.iter_mut().find(|it| it.name == info.name) {
                        *slot = info.clone();
                    } else {
                        items.push(info.clone());
                        items.sort_by(|a, b| a.name.cmp(&b.name));
                    }
                    s.viewers
                        .secrets
                        .add_secret
                        .detail_import_name_edit
                        .replace_text("");
                    s.viewers
                        .secrets
                        .add_secret
                        .detail_import_note_edit
                        .replace_text("");
                    push_success_notice(s, format!("Imported snapshot as {}", info.name));
                }
                Err(err) => {
                    DETAIL_UI.with(|cell| {
                        cell.borrow_mut().import_error = Some(err.message.clone());
                    });
                    push_error_notice(s, format!("Import failed for {name_c}: {}", err.message));
                }
            }
        },
    );
}

// ---------------------------------------------------------------------------
// 4. ConnectionDetail
// ---------------------------------------------------------------------------

fn connection_detail_view(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    conn: &ConnInfo,
) -> El {
    let is_aws = conn.backend == "aws";
    let is_bw = conn.backend == "bw";
    let is_ready = matches!(conn.status, ConnStatus::Ready);
    let is_locked = matches!(conn.status, ConnStatus::Locked);

    let (browsing, loading_items, browse_err, entries, lock_busy, unlock_busy, unlock_err, show_pw) =
        DETAIL_UI.with(|cell| {
            let ui = cell.borrow();
            (
                ui.browsing_conns.contains(&conn.conn),
                ui.ext_loading_conns.contains(&conn.conn),
                ui.ext_errors_by_conn.get(&conn.conn).cloned(),
                ui.ext_entries_by_conn
                    .get(&conn.conn)
                    .cloned()
                    .unwrap_or_default(),
                ui.conn_lock_busy.as_deref() == Some(conn.conn.as_str()),
                ui.conn_unlock_busy,
                ui.conn_unlock_error.clone(),
                ui.conn_unlock_show_pw,
            )
        });

    let (st_label, st_detail, st_color, st_bg, st_border) = conn_status_style(t, &conn.status);

    // Breadcrumb
    let crumb = row()
        .items_center()
        .gap(6.0)
        .child(if is_aws {
            icons::cloud(12.0, t.fg_tertiary)
        } else {
            icons::shield(12.0, t.fg_tertiary)
        })
        .child(
            text(format!(
                "Connections / {}",
                if is_aws {
                    "AWS Secrets Manager"
                } else {
                    "Bitwarden"
                }
            ))
            .font(text_px(11.5, 16.0, weight::MEDIUM))
            .color(t.fg_tertiary),
        );

    // Header actions
    let mut actions = row().items_center().gap(6.0).shrink_by(0.0);
    if is_ready {
        let cname_browse = conn.conn.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::folder_open(12.0, t.fg_secondary),
                    text: if browsing {
                        "Hide items".to_owned()
                    } else {
                        "Browse items".to_owned()
                    },
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("secrets/detail/conn-browse/{}", conn.conn))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let now_browsing = DETAIL_UI.with(|cell| {
                    let mut ui = cell.borrow_mut();
                    if ui.browsing_conns.remove(&cname_browse) {
                        false
                    } else {
                        ui.browsing_conns.insert(cname_browse.clone());
                        true
                    }
                });
                if now_browsing {
                    let q = s
                        .viewers
                        .secrets
                        .add_secret
                        .detail_browse_filter_edit
                        .text
                        .clone();
                    fetch_connection_entries(s, cname_browse.clone(), non_empty_opt(&q));
                }
            }),
        );
    }

    if is_bw && is_ready {
        let cname_lock = conn.conn.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: if lock_busy {
                        icons::loader_2(12.0, t.fg_secondary)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        icons::lock(12.0, t.fg_secondary)
                    },
                    text: if lock_busy {
                        "Locking…".to_owned()
                    } else {
                        "Lock".to_owned()
                    },
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("secrets/detail/conn-lock/{}", conn.conn))
                    .disabled(lock_busy)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                lock_connection(s, cname_lock.clone(), tx);
            }),
        );

        let cname_file = conn.conn.clone();
        actions = actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::send(12.0, t.fg_secondary),
                    text: "Send a file…".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("secrets/detail/conn-send-file/{}", conn.conn))
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                pick_file_for_send(tx, Some(cname_file.clone()), true);
            }),
        );
    }

    let title_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            row()
                .min_w(0.0)
                .grow(1.0)
                .items_center()
                .gap(10.0)
                .child(
                    row()
                        .size(34.0, 34.0)
                        .items_center()
                        .justify_center()
                        .radius(radius::MD)
                        .fill(t.layer_1)
                        .border(1.0, t.border)
                        .shrink_by(0.0)
                        .child(if is_aws {
                            icons::cloud(16.0, t.fg_accent)
                        } else {
                            icons::shield(16.0, t.fg_accent)
                        }),
                )
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            row()
                                .items_center()
                                .gap(8.0)
                                .child(
                                    text(conn.conn.clone())
                                        .font(text_base(weight::SEMIBOLD).mono())
                                        .color(t.fg_primary),
                                )
                                .child(pill_badge(
                                    t,
                                    Some(el().size(6.0, 6.0).radius(radius::FULL).fill(st_color)),
                                    st_label.to_owned(),
                                    st_bg,
                                    st_border,
                                    st_color,
                                )),
                        )
                        .child(
                            text(conn.summary.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .truncate(),
                        ),
                ),
        )
        .child(actions);

    let mut page = col()
        .key(format!("secrets/detail/conn/{}", conn.conn))
        .w_full()
        .min_w(0.0)
        .max_w(760.0)
        .padding(24.0)
        .gap(16.0)
        .child(crumb)
        .child(title_row);

    // Status detail notice (expired hint, error detail, unsupported detail)
    if let Some(detail) = st_detail {
        page = page.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .padding(10.0)
                .radius(radius::SM)
                .fill(st_bg)
                .border(1.0, st_border)
                .child(icons::info(14.0, st_color).shrink_by(0.0))
                .child(
                    text(detail)
                        .font(text_xs(weight::NORMAL))
                        .color(st_color)
                        .wrap(),
                ),
        );
    }

    // Inline Bitwarden Unlock card when Locked
    if is_bw && is_locked {
        let cname_unlock = conn.conn.clone();
        let pw_input = input_with(
            cx,
            format!("secrets/detail/conn-unlock-pw/{}", conn.conn),
            &s.viewers.secrets.add_secret.detail_unlock_pw_edit,
            InputProps::default()
                .placeholder("Bitwarden master password")
                .secure(!show_pw)
                .disabled(unlock_busy)
                .a11y_label("Bitwarden master password"),
        )
        .h(34.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.detail_unlock_pw_edit)
        .on_submit(move |s: &mut State, _tx: &mut Tx| {
            unlock_connection(s, cname_unlock.clone());
        });

        let cname_unlock_btn = conn.conn.clone();
        let can_unlock = !unlock_busy
            && !s
                .viewers
                .secrets
                .add_secret
                .detail_unlock_pw_edit
                .text
                .is_empty();

        let mut unlock_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if unlock_busy {
                    icons::loader_2(12.0, t.primary_foreground)
                        .looping(LoopSpec::rotation(1.0).essential(true))
                } else {
                    icons::lock_open(12.0, t.primary_foreground)
                },
                text: if unlock_busy {
                    "Unlocking…".to_owned()
                } else {
                    "Unlock".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                .key(format!("secrets/detail/conn-unlock-submit/{}", conn.conn))
                .disabled(!can_unlock)
                .has_svg(true),
        )
        .press_on_return();
        if can_unlock {
            unlock_btn = unlock_btn.on_press(move |s: &mut State, _tx: &mut Tx| {
                unlock_connection(s, cname_unlock_btn.clone());
            });
        }

        let mut unlock_body = col()
            .w_full()
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(pw_input)
                    .child(
                        button_with(
                            cx,
                            if show_pw {
                                icons::eye_off(13.0, t.fg_secondary)
                            } else {
                                icons::eye(13.0, t.fg_secondary)
                            },
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::IconSm)
                                .key(format!("secrets/detail/conn-unlock-eye/{}", conn.conn))
                                .disabled(unlock_busy)
                                .a11y_label(if show_pw {
                                    "Hide password"
                                } else {
                                    "Show password"
                                }),
                        )
                        .press_on_return()
                        .on_press(|_s: &mut State, _tx: &mut Tx| {
                            DETAIL_UI.with(|cell| {
                                let mut ui = cell.borrow_mut();
                                ui.conn_unlock_show_pw = !ui.conn_unlock_show_pw;
                            });
                        }),
                    )
                    .child(unlock_btn),
            );

        if let Some(err) = unlock_err {
            unlock_body = unlock_body.child(
                text(err)
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            );
        }

        page = page.child(section_card(
            t,
            "Unlock Bitwarden",
            Some("Password is sent once and never stored"),
            unlock_body,
        ));
    }

    // Pending unlock card from sibling lane `secrets-vault-conn` when unseal requests exist
    if !s.viewers.secrets.unseal_requests.is_empty() {
        page = page.child(super::unlock_card::view(s, cx));
    }

    // Inline Browse items section
    if browsing && is_ready {
        let cname_filter = conn.conn.clone();
        let filter_input = input_with(
            cx,
            format!("secrets/detail/conn-browse-filter/{}", conn.conn),
            &s.viewers.secrets.add_secret.detail_browse_filter_edit,
            InputProps::default().placeholder("Filter items by name, folder, or collection…"),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.detail_browse_filter_edit)
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let q = s
                .viewers
                .secrets
                .add_secret
                .detail_browse_filter_edit
                .text
                .clone();
            fetch_connection_entries(s, cname_filter.clone(), non_empty_opt(&q));
        });

        let mut list_col = col().w_full().min_w(0.0).gap(6.0).child(filter_input);
        if loading_items {
            list_col = list_col.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .py(8.0)
                    .child(
                        icons::loader_2(13.0, t.fg_tertiary)
                            .looping(LoopSpec::rotation(1.0).essential(true)),
                    )
                    .child(
                        text("Loading items…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
        } else if let Some(err) = browse_err {
            list_col = list_col.child(
                text(err)
                    .font(text_xs(weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            );
        } else if entries.is_empty() {
            list_col = list_col.child(
                text("No matching items.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .py(6.0),
            );
        } else {
            for entry in entries.iter().take(40) {
                let c_open = conn.conn.clone();
                let e_open = entry.clone();
                list_col = list_col.child(
                    row()
                        .key(format!("secrets/detail/conn-item/{}", entry.r#ref))
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .px(10.0)
                        .py(7.0)
                        .radius(radius::SM)
                        .fill(t.bg_page)
                        .border(1.0, t.border_subtle)
                        .hover(t.layer_2.alpha(0.6))
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            clear_all_revealed(s, tx);
                            select_external_entry(s, c_open.clone(), e_open.clone());
                        })
                        .child(
                            col()
                                .min_w(0.0)
                                .grow(1.0)
                                .gap(1.0)
                                .child(
                                    text(entry.name.clone())
                                        .font(text_xs(weight::MEDIUM))
                                        .color(t.fg_primary)
                                        .truncate(),
                                )
                                .child(
                                    text(entry.location.clone())
                                        .font(text_px(10.5, 14.0, weight::NORMAL))
                                        .color(t.fg_tertiary)
                                        .truncate(),
                                ),
                        )
                        .child(icons::chevron_right(13.0, t.fg_tertiary).shrink_by(0.0)),
                );
            }
        }

        page = page.child(section_card(
            t,
            "Items",
            Some(&format!("{} loaded", entries.len())),
            list_col,
        ));
    }

    // Embedded Connection Settings (`secrets-vault-conn` frozen seam)
    page = page.child(super::conn_settings::view(s, cx, &conn.conn));

    // Danger zone: Remove connection
    let cname_rm = conn.conn.clone();
    page = page.child(danger_card(
        cx,
        t,
        "Remove connection",
        "Removes this connection from theuth. Nothing is deleted from AWS or Bitwarden.",
        "Remove connection",
        &format!("secrets/detail/conn-remove/{}", conn.conn),
        move |_s: &mut State, _tx: &mut Tx| {
            open_confirm(ConfirmAction::RemoveConnection {
                conn: cname_rm.clone(),
            });
        },
    ));

    page
}

fn fetch_connection_entries(s: &mut State, conn: String, query: Option<String>) {
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.ext_loading_conns.insert(conn.clone());
        ui.ext_errors_by_conn.remove(&conn);
    });
    let conn_c = conn.clone();
    let lq = ListQuery {
        cursor: None,
        deleted: None,
        query,
    };
    s.rpc.call::<methods::ListExternalSecrets>((conn, lq), move |_s, res, _tx| {
        DETAIL_UI.with(|cell| {
            let mut ui = cell.borrow_mut();
            ui.ext_loading_conns.remove(&conn_c);
            match res {
                Ok(page) => {
                    ui.ext_entries_by_conn.insert(conn_c.clone(), page.entries);
                    ui.ext_errors_by_conn.remove(&conn_c);
                }
                Err(err) => {
                    ui.ext_errors_by_conn.insert(conn_c.clone(), err.message);
                }
            }
        });
    });
}

fn lock_connection(s: &mut State, conn: String, tx: &mut Tx) {
    // Security invariant: immediately zero all revealed plaintext before locking.
    clear_all_revealed(s, tx);
    DETAIL_UI.with(|cell| {
        cell.borrow_mut().conn_lock_busy = Some(conn.clone());
    });
    let conn_c = conn.clone();
    s.rpc.call::<methods::ConnectionLock>((conn,), move |s, res, _tx| {
        DETAIL_UI.with(|cell| {
            cell.borrow_mut().conn_lock_busy = None;
        });
        match res {
            Ok(updated) => {
                if let Some(slot) = s
                    .viewers
                    .secrets
                    .connections
                    .iter_mut()
                    .find(|c| c.conn == updated.conn)
                {
                    *slot = updated;
                }
                push_success_notice(s, format!("Locked {conn_c}"));
            }
            Err(err) => {
                push_error_notice(s, format!("Failed to lock {conn_c}: {}", err.message));
            }
        }
    });
}

fn unlock_connection(s: &mut State, conn: String) {
    let pw = s
        .viewers
        .secrets
        .add_secret
        .detail_unlock_pw_edit
        .text
        .clone();
    zero_text_edit(&mut s.viewers.secrets.add_secret.detail_unlock_pw_edit);
    if pw.is_empty() {
        return;
    }

    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.conn_unlock_busy = true;
        ui.conn_unlock_error = None;
    });

    let conn_c = conn.clone();
    s.rpc.call::<methods::ConnectionUnlock>((conn, pw), move |s, res, _tx| {
        DETAIL_UI.with(|cell| {
            cell.borrow_mut().conn_unlock_busy = false;
        });
        match res {
            Ok(updated) => {
                if let Some(slot) = s
                    .viewers
                    .secrets
                    .connections
                    .iter_mut()
                    .find(|c| c.conn == updated.conn)
                {
                    *slot = updated;
                }
                DETAIL_UI.with(|cell| {
                    let mut ui = cell.borrow_mut();
                    ui.conn_unlock_error = None;
                    ui.ext_auto_fetched_conns.remove(&conn_c);
                });
                push_success_notice(s, format!("Unlocked {conn_c}"));
            }
            Err(err) => {
                DETAIL_UI.with(|cell| {
                    cell.borrow_mut().conn_unlock_error = Some(err.message.clone());
                });
                push_error_notice(s, format!("Unlock failed: {}", err.message));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 5. SendDetail
// ---------------------------------------------------------------------------

fn send_detail_view(
    _s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    send: &SendRecord,
) -> El {
    let wall_now = now_ms() as i64;
    let is_active = send.status == SendStatus::Active;
    let is_file = send.kind == "file";
    let (st_label, st_color, st_bg, st_border) = send_status_style(t, send.status);

    let title = if send.name.trim().is_empty() {
        send.file_name
            .as_deref()
            .unwrap_or("Untitled Send")
            .to_owned()
    } else {
        send.name.clone()
    };

    let crumb = row()
        .items_center()
        .gap(6.0)
        .child(icons::send(12.0, t.fg_tertiary))
        .child(
            text(format!("Bitwarden Sends / {}", send.conn))
                .font(text_px(11.5, 16.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        );

    let mut badges = row()
        .items_center()
        .flex_wrap()
        .gap(6.0)
        .child(pill_badge(
            t,
            Some(el().size(6.0, 6.0).radius(radius::FULL).fill(st_color)),
            st_label.to_owned(),
            st_bg,
            st_border,
            st_color,
        ))
        .child(pill_badge(
            t,
            Some(if is_file {
                icons::file(10.5, t.fg_secondary)
            } else {
                icons::file_text(10.5, t.fg_secondary)
            }),
            if is_file {
                send.file_bytes
                    .map(|b| format!("File · {}", bytes_label(b.max(0) as u64)))
                    .unwrap_or_else(|| "File".to_owned())
            } else {
                "Text".to_owned()
            },
            t.layer_1,
            t.border,
            t.fg_secondary,
        ));

    if send.has_password {
        badges = badges.child(pill_badge(
            t,
            Some(icons::lock(10.5, t.info)),
            "Password protected".to_owned(),
            t.info_bg,
            t.info_border,
            t.info,
        ));
    }

    let title_block = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .child(
            row()
                .size(34.0, 34.0)
                .items_center()
                .justify_center()
                .radius(radius::MD)
                .fill(t.layer_1)
                .border(1.0, t.border)
                .shrink_by(0.0)
                .child(icons::send(16.0, t.fg_accent)),
        )
        .child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(4.0)
                .child(
                    text(title.clone())
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(badges),
        );

    let mut page = col()
        .key(format!("secrets/detail/send/{}", send.id))
        .w_full()
        .min_w(0.0)
        .max_w(760.0)
        .padding(24.0)
        .gap(16.0)
        .child(crumb)
        .child(title_block);

    // Encrypted Send link well (when active)
    if is_active {
        let sid = send.id.clone();
        let fb_key = format!("send-detail:{}", send.id);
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
                .key(format!("secrets/detail/send-copy/{}", send.id))
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            copy_send_link(s, sid.clone(), Some(fb_key.clone()));
        });

        page = page.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(12.0)
                .padding(14.0)
                .radius(radius::MD)
                .fill(t.layer_1)
                .border(1.0, t.border)
                .child(
                    col()
                        .min_w(0.0)
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            text("Encrypted Send link")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.fg_primary),
                        )
                        .child(
                            text("Links are stored encrypted in your vault and copied with a 60s clipboard clear.")
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .wrap(),
                        ),
                )
                .child(copy_btn),
        );
    }

    // Details 2-column grid
    let expiry_text = send
        .expiration_ms
        .map(|ms| format_send_countdown(ms - wall_now))
        .unwrap_or_else(|| "No expiry".to_owned());
    let expiry_sub = send.expiration_ms.map(format_epoch_ms);
    let deletion_text = format_epoch_ms(send.deletion_ms);
    let created_text = format_epoch_ms(send.created_ms);

    let opens_str = match send.max_access {
        Some(max) => format!("{} / {}", send.access_count, max),
        None => format!("{} (unlimited)", send.access_count),
    };

    let mut opens_cell = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(
            text("Views")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(
            text(opens_str)
                .font(text_xs(weight::MEDIUM).features("'tnum' 1"))
                .color(t.fg_primary),
        );
    if let Some(max) = send.max_access.filter(|&m| m > 0) {
        let frac = (send.access_count as f32 / max as f32).clamp(0.0, 1.0);
        opens_cell = opens_cell.child(
            row()
                .w_full()
                .h(4.0)
                .radius(radius::FULL)
                .fill(t.layer_2)
                .clip_rounded(radius::FULL)
                .child(
                    el()
                        .h_full()
                        .w_frac(frac)
                        .radius(radius::FULL)
                        .fill(if frac >= 1.0 { t.danger } else { t.fg_accent }),
                ),
        );
    }

    let mut details_col = col()
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .child(meta_cell(t, "Expires", &expiry_text, expiry_sub.as_deref()))
                .child(opens_cell),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .child(meta_cell(t, "Deletes on Bitwarden", &deletion_text, None))
                .child(meta_cell(t, "Created", &created_text, None)),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .child(meta_cell(t, "Source", &send.source_ref, None))
                .child(meta_cell(
                    t,
                    "Vault link secret",
                    send.link_secret.as_deref().unwrap_or("Not stored locally"),
                    None,
                )),
        );

    if let Some(fname) = &send.file_name {
        details_col = details_col.child(meta_cell(t, "Recipient file name", fname, None));
    }

    page = page.child(section_card(t, "Details", None, details_col));

    // Danger zone: Revoke Send (when active)
    if is_active {
        let sid_rev = send.id.clone();
        let sname_rev = title.clone();
        page = page.child(danger_card(
            cx,
            t,
            "Revoke Send",
            "Deletes this Send on Bitwarden immediately so the link can no longer be opened.",
            "Revoke Send",
            &format!("secrets/detail/send-revoke/{}", send.id),
            move |_s: &mut State, _tx: &mut Tx| {
                open_confirm(ConfirmAction::RevokeSend {
                    id: sid_rev.clone(),
                    name: sname_rev.clone(),
                });
            },
        ));
    }

    page
}

// ---------------------------------------------------------------------------
// Confirmation Dialog (replaces window.confirm)
// ---------------------------------------------------------------------------

fn open_confirm(action: ConfirmAction) {
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.confirm = Some(action);
        ui.confirm_busy = false;
    });
}

fn close_confirm() {
    DETAIL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.confirm = None;
        ui.confirm_busy = false;
    });
}

fn confirm_dialog_view(cx: &mut Cx<State>, t: &Tok) -> Option<El> {
    let (action, busy) = DETAIL_UI.with(|cell| {
        let ui = cell.borrow();
        (ui.confirm.clone(), ui.confirm_busy)
    });
    let action = action?;

    let (title, description, confirm_label) = match &action {
        ConfirmAction::DeleteLocalSecret { name } => (
            format!("Delete {name}?"),
            "This permanently removes the secret and all of its stored versions from the local vault.".to_owned(),
            "Delete secret".to_owned(),
        ),
        ConfirmAction::DeleteExternal {
            name,
            permanent,
            recovery_days,
            backend,
            ..
        } => {
            if *permanent {
                (
                    format!("Delete {name} permanently?"),
                    "This skips the recovery window and permanently destroys the item in the external manager.".to_owned(),
                    "Delete permanently".to_owned(),
                )
            } else if backend == "aws" {
                (
                    format!("Schedule deletion for {name}?"),
                    format!(
                        "AWS Secrets Manager will hold the secret for {recovery_days} days before permanent removal."
                    ),
                    "Schedule deletion".to_owned(),
                )
            } else {
                (
                    format!("Move {name} to trash?"),
                    "The item will move to your Bitwarden trash and can be restored before it is purged.".to_owned(),
                    "Move to trash".to_owned(),
                )
            }
        }
        ConfirmAction::RemoveConnection { conn } => (
            format!("Remove connection {conn}?"),
            "Removes this connection configuration from theuth. External secrets are not deleted.".to_owned(),
            "Remove connection".to_owned(),
        ),
        ConfirmAction::RevokeSend { name, .. } => (
            format!("Revoke Send \"{name}\"?"),
            "The Send link will stop working immediately for all recipients.".to_owned(),
            "Revoke Send".to_owned(),
        ),
    };

    let title_key = "secrets-detail/confirm/title";
    let desc_key = "secrets-detail/confirm/desc";

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("secrets-detail/confirm/cancel")
            .disabled(busy),
    )
    .press_on_return()
    .on_press(|_s: &mut State, _tx: &mut Tx| {
        close_confirm();
    });

    let confirm_content = if busy {
        ButtonContent::IconText {
            icon: icons::loader_2(12.0, t.primary_foreground)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            text: "Working…".to_owned(),
        }
    } else {
        ButtonContent::Text(confirm_label)
    };

    let action_exec = action.clone();
    let mut confirm_btn = button_with(
        cx,
        confirm_content,
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
            .key("secrets-detail/confirm/ok")
            .disabled(busy)
            .has_svg(busy),
    )
    .press_on_return();
    if !busy {
        confirm_btn = confirm_btn.on_press(move |s: &mut State, tx: &mut Tx| {
            execute_confirm_action(s, action_exec.clone(), tx);
        });
    }

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some(title_key), title),
            dialog_description(cx, Some(desc_key), description),
        ]))
        .child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .gap(8.0)
                .child(spacer())
                .child(cancel_btn)
                .child(confirm_btn),
        );

    Some(dialog_with(
        cx,
        "secrets-detail/confirm-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(420.0)
            .padding(20.0)
            .gap(16.0)
            .title_key(title_key)
            .description_key(desc_key)
            .on_close(|_s: &mut State, _tx: &mut Tx| {
                close_confirm();
            }),
    ))
}

fn execute_confirm_action(s: &mut State, action: ConfirmAction, tx: &mut Tx) {
    DETAIL_UI.with(|cell| {
        cell.borrow_mut().confirm_busy = true;
    });

    match action {
        ConfirmAction::DeleteLocalSecret { name } => {
            clear_all_revealed(s, tx);
            let name_c = name.clone();
            s.rpc.call::<methods::DeleteSecret>((name,), move |s, res, _tx| {
                close_confirm();
                match res {
                    Ok(()) => {
                        s.viewers.secrets.items.retain(|it| it.name != name_c);
                        if s.viewers.secrets.selected_key.as_deref() == Some(name_c.as_str()) {
                            s.viewers.secrets.selected_key = None;
                        }
                        push_success_notice(s, format!("Deleted {name_c}"));
                    }
                    Err(err) => {
                        push_error_notice(s, format!("Delete failed: {}", err.message));
                    }
                }
            });
        }
        ConfirmAction::DeleteExternal {
            conn,
            ref_text,
            name,
            permanent,
            recovery_days,
            ..
        } => {
            clear_all_revealed(s, tx);
            let mode = if permanent {
                DeleteMode::Permanent
            } else {
                DeleteMode::Recoverable {
                    days: if recovery_days >= 7 {
                        Some(recovery_days)
                    } else {
                        None
                    },
                }
            };
            let conn_c = conn.clone();
            let ref_c = ref_text.clone();
            s.rpc.call::<methods::DeleteExternalSecret>(
                (conn, ref_text, mode),
                move |s, res, _tx| {
                    close_confirm();
                    match res {
                        Ok(outcome) => {
                            DETAIL_UI.with(|cell| {
                                if let Some(list) =
                                    cell.borrow_mut().ext_entries_by_conn.get_mut(&conn_c)
                                {
                                    if permanent || outcome.recoverable_until.is_none() {
                                        list.retain(|e| e.r#ref != ref_c);
                                    } else if let Some(e) =
                                        list.iter_mut().find(|e| e.r#ref == ref_c)
                                    {
                                        e.recoverable_until = outcome.recoverable_until.clone();
                                    }
                                }
                            });
                            if permanent {
                                s.viewers.secrets.selected_key = None;
                            }
                            push_success_notice(
                                s,
                                if permanent {
                                    format!("Permanently deleted {name}")
                                } else {
                                    format!("Deleted {name}")
                                },
                            );
                        }
                        Err(err) => {
                            push_error_notice(s, format!("Delete failed: {}", err.message));
                        }
                    }
                },
            );
        }
        ConfirmAction::RemoveConnection { conn } => {
            clear_all_revealed(s, tx);
            let conn_c = conn.clone();
            s.rpc.call::<methods::RemoveSecretConnection>((conn,), move |s, res, _tx| {
                close_confirm();
                match res {
                    Ok(()) => {
                        s.viewers
                            .secrets
                            .connections
                            .retain(|c| c.conn != conn_c);
                        if s.viewers.secrets.selected_connection.as_deref() == Some(conn_c.as_str())
                        {
                            s.viewers.secrets.selected_connection = None;
                            s.viewers.secrets.selected_key = None;
                        }
                        DETAIL_UI.with(|cell| {
                            let mut ui = cell.borrow_mut();
                            ui.ext_entries_by_conn.remove(&conn_c);
                            ui.browsing_conns.remove(&conn_c);
                        });
                        push_success_notice(s, format!("Removed connection {conn_c}"));
                    }
                    Err(err) => {
                        push_error_notice(s, format!("Remove failed: {}", err.message));
                    }
                }
            });
        }
        ConfirmAction::RevokeSend { id, name } => {
            let id_c = id.clone();
            s.rpc.call::<methods::RevokeSend>((id,), move |s, res, _tx| {
                close_confirm();
                match res {
                    Ok(()) => {
                        if let Some(rec) =
                            s.viewers.secrets.sends.iter_mut().find(|r| r.id == id_c)
                        {
                            rec.status = SendStatus::Revoked;
                        }
                        push_success_notice(s, format!("Revoked Send \"{name}\""));
                    }
                    Err(err) => {
                        push_error_notice(s, format!("Revoke failed: {}", err.message));
                    }
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Shared UI & Formatting Helpers
// ---------------------------------------------------------------------------

fn section_card(t: &Tok, title: &str, subtitle: Option<&str>, body: El) -> El {
    let mut header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text(title.to_owned())
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary),
        );
    if let Some(sub) = subtitle {
        header = header.child(
            text(sub.to_owned())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    col()
        .w_full()
        .min_w(0.0)
        .padding(14.0)
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.layer_1)
        .border(1.0, t.border)
        .child(header)
        .child(body)
}

fn danger_card(
    cx: &mut Cx<State>,
    t: &Tok,
    title: &str,
    desc: &str,
    btn_label: &str,
    btn_key: &str,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::trash_2(12.0, t.primary_foreground),
            text: btn_label.to_owned(),
        },
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
            .key(btn_key.to_owned())
            .has_svg(true),
    )
    .press_on_return()
    .on_press(on_press);

    row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(12.0)
        .padding(14.0)
        .radius(radius::MD)
        .fill(t.danger_bg)
        .border(1.0, t.danger_border)
        .child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(2.0)
                .child(
                    text(title.to_owned())
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.danger),
                )
                .child(
                    text(desc.to_owned())
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                ),
        )
        .child(btn)
}

fn meta_cell(t: &Tok, label: &str, value: &str, sub: Option<&str>) -> El {
    let mut c = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(label.to_owned())
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary),
        )
        .child(
            text(value.to_owned())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        );
    if let Some(s) = sub {
        c = c.child(
            text(s.to_owned())
                .font(text_px(10.5, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }
    c
}

fn pill_badge(
    t: &Tok,
    leading: Option<El>,
    label: String,
    bg: rune::Color,
    border: rune::Color,
    fg: rune::Color,
) -> El {
    let _ = t;
    let mut r = row()
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(8.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .shrink_by(0.0);
    if let Some(icon) = leading {
        r = r.child(icon.shrink_by(0.0));
    }
    r.child(
        text(label)
            .font(text_px(11.0, 14.0, weight::MEDIUM))
            .color(fg),
    )
}

fn conn_status_style(
    t: &Tok,
    status: &ConnStatus,
) -> (&'static str, Option<String>, rune::Color, rune::Color, rune::Color) {
    match status {
        ConnStatus::Ready => ("Ready", None, t.success, t.success_bg, t.success_border),
        ConnStatus::Locked => (
            "Locked",
            Some("Enter your master password below to unlock this vault.".to_owned()),
            t.share_amber,
            t.warning_bg,
            t.warning_border,
        ),
        ConnStatus::LoggedOut => (
            "Logged out",
            Some("Sign in to this connection before reading or writing secrets.".to_owned()),
            t.fg_tertiary,
            t.layer_1,
            t.border,
        ),
        ConnStatus::Expired { detail } => (
            "Expired",
            Some(detail.hint.clone()),
            t.share_amber,
            t.warning_bg,
            t.warning_border,
        ),
        ConnStatus::Error { detail } => (
            "Error",
            Some(detail.clone()),
            t.danger,
            t.danger_bg,
            t.danger_border,
        ),
        ConnStatus::Unsupported { detail } => (
            "Unsupported",
            Some(detail.clone()),
            t.danger,
            t.danger_bg,
            t.danger_border,
        ),
    }
}

fn send_status_style(
    t: &Tok,
    status: SendStatus,
) -> (&'static str, rune::Color, rune::Color, rune::Color) {
    match status {
        SendStatus::Active => ("Active", t.success, t.success_bg, t.success_border),
        SendStatus::Expired => ("Expired", t.fg_tertiary, t.layer_1, t.border),
        SendStatus::UsedUp => ("Used up", t.share_amber, t.warning_bg, t.warning_border),
        SendStatus::Revoked => ("Revoked", t.danger, t.danger_bg, t.danger_border),
        SendStatus::DeletedByBitwarden => ("Deleted", t.fg_tertiary, t.layer_1, t.border),
    }
}

fn key_store_label(key_store: &str) -> &'static str {
    match key_store {
        "keychain" => "OS Keychain",
        "password" => "Master password",
        "device" => "Paired device",
        "file" => "Key file",
        "memory" => "Memory only",
        _ => "Encrypted vault",
    }
}

fn namespace_of(name: &str) -> Option<String> {
    if let Some((prefix, _)) = name.split_once('.') {
        if !prefix.is_empty() {
            return Some(prefix.to_owned());
        }
    }
    if let Some((prefix, _)) = name.split_once('_') {
        if !prefix.is_empty() {
            return Some(prefix.to_owned());
        }
    }
    None
}

fn default_external_key(entry: &ExtEntry) -> Option<&str> {
    if entry.keys.is_empty() {
        return None;
    }
    for pref in ["password", "token", "secret", "api_key"] {
        if let Some(found) = entry.keys.iter().find(|k| k.as_str() == pref) {
            return Some(found.as_str());
        }
    }
    entry.keys.first().map(|s| s.as_str())
}

fn external_value_refs(entry: &ExtEntry) -> Vec<(String, String)> {
    if entry.keys.is_empty() {
        return vec![("Value".to_owned(), entry.r#ref.clone())];
    }
    entry
        .keys
        .iter()
        .map(|k| {
            let label = k.strip_prefix("field:").unwrap_or(k.as_str()).to_owned();
            (label, format!("{}#{k}", entry.r#ref))
        })
        .collect()
}

fn suggest_import_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
        if out.len() >= 60 {
            break;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "imported_secret".to_owned()
    } else {
        out
    }
}

fn describe_expiry(rfc3339: &str, wall_now: u64) -> (String, bool, bool) {
    let Some(exp_ms) = parse_rfc3339_ms(rfc3339) else {
        return (rfc3339.to_owned(), false, false);
    };
    if exp_ms <= wall_now {
        return (format!("Expired ({})", format_date_time(rfc3339)), true, false);
    }
    let delta_ms = exp_ms - wall_now;
    let hours = delta_ms / 3_600_000;
    let days = hours / 24;
    let is_soon = days < 7;
    let label = if days >= 1 {
        format!("Expires in {days}d")
    } else if hours >= 1 {
        format!("Expires in {hours}h")
    } else {
        let mins = (delta_ms / 60_000).max(1);
        format!("Expires in {mins}m")
    };
    (label, false, is_soon)
}

fn format_relative_time(rfc3339: &str, wall_now: u64) -> String {
    let Some(ts) = parse_rfc3339_ms(rfc3339) else {
        return if rfc3339.is_empty() {
            "Unknown".to_owned()
        } else {
            rfc3339.to_owned()
        };
    };
    if ts >= wall_now {
        return "just now".to_owned();
    }
    let delta_s = (wall_now - ts) / 1_000;
    if delta_s < 60 {
        "just now".to_owned()
    } else if delta_s < 3_600 {
        format!("{}m ago", delta_s / 60)
    } else if delta_s < 86_400 {
        format!("{}h ago", delta_s / 3_600)
    } else {
        format!("{}d ago", delta_s / 86_400)
    }
}

fn format_date_time(rfc3339: &str) -> String {
    let Some(ms) = parse_rfc3339_ms(rfc3339) else {
        return rfc3339.to_owned();
    };
    format_epoch_ms(ms as i64)
}

fn format_epoch_ms(epoch_ms: i64) -> String {
    let local_ms = epoch_ms.saturating_add(local_utc_offset_ms(epoch_ms));
    let secs = local_ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let hour = sec_of_day / 3_600;
    let min = (sec_of_day % 3_600) / 60;
    let (year, month, day) = civil_from_days(days);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mon_name = MONTHS.get((month.saturating_sub(1)) as usize).copied().unwrap_or("Jan");
    format!("{mon_name} {day}, {year} {hour:02}:{min:02}")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn format_send_countdown(delta_ms: i64) -> String {
    if delta_ms <= 0 {
        return "Expired".to_owned();
    }
    let mins = delta_ms / 60_000;
    let hours = mins / 60;
    let days = hours / 24;
    if days >= 1 {
        format!("in {days}d {}h", hours % 24)
    } else if hours >= 1 {
        format!("in {hours}h {}m", mins % 60)
    } else {
        format!("in {}m", mins.max(1))
    }
}

fn non_empty_opt(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}
