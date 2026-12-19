//! Left list pane of the Secrets Vault (search, filter chips, namespace-grouped local secrets,
//! lazy-loaded external connections, and Bitwarden Sends rendered via `El::virtual_rows`).
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/VaultListPane.tsx`.
//!
//! Owned by lane `secrets-vault-list`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, El, FileDialogOptions, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    row, text, text_input,
};

use crate::app::State;
use crate::bg::wake_keys;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::new_chat::header::MOBILE_BREAKPOINT;
use crate::theme::{Tok, font, radius, text_xs, tok, weight};
use crate::ui::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::{methods, types};

const fn sans(size: f32, w: f32, lh_mult: f32) -> TextStyle {
    TextStyle::new(size, w).lh(size * lh_mult).family(font::SANS)
}

const fn mono(size: f32, w: f32, lh_mult: f32) -> TextStyle {
    TextStyle::new(size, w).lh(size * lh_mult).family(font::MONO)
}

use super::labels::{backend_label, send_status_label, status_label};
use super::vault_filter::{
    SecretHealth, VaultFilter, VaultSelection, connection_matches_query, describe_expiry,
    filter_connections, filter_external_entries, filter_local_secrets, filter_sends,
    format_relative_time, format_send_countdown, group_local_secrets, has_expiry_data,
    is_recently_changed, key_store_label, secret_health, send_display_title,
};

/// Switch local list to virtualized mode threshold (mirrored from `VaultListPane.tsx`; Rune
/// renders the full unified list through `El::virtual_rows` for O(visible) layout at every size).
pub const VIRTUALIZE_THRESHOLD: usize = 150;
pub const GROUP_HEADER_HEIGHT: f32 = 32.0;
pub const SECRET_ROW_HEIGHT: f32 = 52.0;
pub const SEARCH_INPUT_KEY: &str = "vault/list/search";
const EXT_SEARCH_DEBOUNCE_SECS: f64 = 0.22;

/// Lazy-loaded paginated external entries for one expanded ready connection.
#[derive(Clone, Debug, Default)]
pub struct ExternalConnListState {
    pub entries: Vec<types::ExtEntry>,
    pub next_cursor: Option<String>,
    pub loading: bool,
    pub fetching_more: bool,
    pub loaded: bool,
    pub error: Option<String>,
    pub deleted: bool,
    pub last_query: String,
    pub req_seq: u64,
}

/// Persistent list, filter, external-browse, and Environments-tab state stored on
/// `SecretsVaultState`.
#[derive(Default)]
pub struct VaultListState {
    pub query_edit: TextEdit,
    pub key_store: Option<String>,
    pub expanded_conns: BTreeSet<String>,
    pub collapsed_groups: BTreeSet<String>,
    pub selection: Option<VaultSelection>,
    pub external_lists: BTreeMap<String, ExternalConnListState>,
    pub sends_loading: BTreeSet<String>,
    pub sends_error: BTreeMap<String, String>,
    pub sends_fetched: BTreeSet<String>,
    pub sealing: bool,
    // Environments tab (`/vault/environments`)
    pub environments: Vec<types::EnvironmentSummary>,
    pub machine_inventory: Option<types::EnvironmentsMachineInventory>,
    pub envs_loaded: bool,
    pub envs_loading: bool,
    pub envs_error: Option<String>,
    pub envs_archived_open: bool,
    pub envs_deleting: Option<String>,
    pub envs_busy: bool,
    pub envs_notice: Option<(bool, String)>,
    // Sync & debounce bookkeeping
    pub last_query_synced: String,
    pub ext_debounce_deadline: Option<f64>,
}

/// Active [`VaultFilter`] derived from `SecretsVaultState`'s frozen filter fields.
pub fn active_filter(s: &State) -> VaultFilter {
    VaultFilter::from_state(
        s.viewers.secrets.category_filter.as_deref(),
        s.viewers.secrets.connection_filter.as_deref(),
    )
}

/// Apply a [`VaultFilter`] and keep `SecretsVaultState`'s frozen `category_filter` and
/// `connection_filter` synchronized. Selecting a connection chip auto-expands that connection.
pub fn set_filter(s: &mut State, filter: VaultFilter) {
    match &filter {
        VaultFilter::All => {
            s.viewers.secrets.category_filter = None;
            s.viewers.secrets.connection_filter = None;
        }
        VaultFilter::Local => {
            s.viewers.secrets.category_filter = Some("local".to_owned());
            s.viewers.secrets.connection_filter = None;
        }
        VaultFilter::Expiring => {
            s.viewers.secrets.category_filter = Some("expiring".to_owned());
            s.viewers.secrets.connection_filter = None;
        }
        VaultFilter::Recent => {
            s.viewers.secrets.category_filter = Some("recent".to_owned());
            s.viewers.secrets.connection_filter = None;
        }
        VaultFilter::Kind(k) => {
            s.viewers.secrets.category_filter = Some(k.clone());
            s.viewers.secrets.connection_filter = None;
        }
        VaultFilter::Conn(conn) => {
            s.viewers.secrets.category_filter = None;
            s.viewers.secrets.connection_filter = Some(conn.clone());
            let conn_name = conn.clone();
            if s.viewers.secrets.list.expanded_conns.insert(conn_name.clone()) {
                ensure_external_loaded(s, &conn_name);
            }
        }
    }
}

/// Reconcile `SecretsVaultState`'s frozen `selected_key` / `selected_connection` fields with
/// the richer `VaultSelection` stored on `list.selection`.
pub fn effective_selection(s: &State) -> Option<VaultSelection> {
    let sv = &s.viewers.secrets;
    let key = sv.selected_key.as_deref();
    let conn = sv.selected_connection.as_deref();

    if key.is_none() && conn.is_none() {
        return None;
    }

    if let Some(sel) = &sv.list.selection {
        let matches = match sel {
            VaultSelection::Local { name } => conn.is_none() && key == Some(name.as_str()),
            VaultSelection::Connection { conn: c } => key.is_none() && conn == Some(c.as_str()),
            VaultSelection::External {
                conn: c,
                r#ref: r,
                ..
            } => conn == Some(c.as_str()) && key == Some(r.as_str()),
            VaultSelection::Send { conn: c, id } => {
                conn == Some(c.as_str()) && key == Some(id.as_str())
            }
        };
        if matches {
            return Some(sel.clone());
        }
    }

    match (conn, key) {
        (Some(c), None) => Some(VaultSelection::Connection { conn: c.to_owned() }),
        (None, Some(name)) => Some(VaultSelection::Local {
            name: name.to_owned(),
        }),
        (Some(c), Some(k)) => {
            if sv.sends.iter().any(|r| r.conn == c && r.id == k) {
                return Some(VaultSelection::Send {
                    conn: c.to_owned(),
                    id: k.to_owned(),
                });
            }
            if let Some(ext_state) = sv.list.external_lists.get(c) {
                if let Some(entry) = ext_state.entries.iter().find(|e| e.r#ref == k) {
                    return Some(VaultSelection::External {
                        conn: c.to_owned(),
                        r#ref: k.to_owned(),
                        deleted: ext_state.deleted,
                        entry: entry.clone(),
                    });
                }
            }
            Some(VaultSelection::External {
                conn: c.to_owned(),
                r#ref: k.to_owned(),
                deleted: false,
                entry: types::ExtEntry {
                    r#ref: k.to_owned(),
                    name: k.to_owned(),
                    ..Default::default()
                },
            })
        }
        (None, None) => None,
    }
}

/// Update the current vault selection and keep `selected_key` / `selected_connection` synchronized
/// for sibling lanes (`vault_detail_pane`, `conn_settings`, etc.).
pub fn select_item(s: &mut State, selection: Option<VaultSelection>) {
    s.viewers.secrets.list.selection = selection.clone();
    match selection {
        None => {
            s.viewers.secrets.selected_key = None;
            s.viewers.secrets.selected_connection = None;
        }
        Some(VaultSelection::Local { name }) => {
            s.viewers.secrets.selected_key = Some(name);
            s.viewers.secrets.selected_connection = None;
        }
        Some(VaultSelection::Connection { conn }) => {
            s.viewers.secrets.selected_key = None;
            s.viewers.secrets.selected_connection = Some(conn);
        }
        Some(VaultSelection::External { conn, r#ref, .. }) => {
            s.viewers.secrets.selected_key = Some(r#ref);
            s.viewers.secrets.selected_connection = Some(conn);
        }
        Some(VaultSelection::Send { conn, id }) => {
            s.viewers.secrets.selected_key = Some(id);
            s.viewers.secrets.selected_connection = Some(conn);
        }
    }
}

/// Toggle expansion of an external connection in the left pane, lazily fetching its items when
/// expanded and `ready`.
pub fn toggle_conn_expand(s: &mut State, conn: &str) {
    let expanded = if s.viewers.secrets.list.expanded_conns.contains(conn) {
        s.viewers.secrets.list.expanded_conns.remove(conn);
        false
    } else {
        s.viewers.secrets.list.expanded_conns.insert(conn.to_owned());
        true
    };
    if expanded {
        ensure_external_loaded(s, conn);
    }
}

/// Toggle collapse of a local secret namespace group header (`porkbun.*`, `Other`).
pub fn toggle_group(s: &mut State, group_id: &str) {
    if s.viewers.secrets.list.collapsed_groups.contains(group_id) {
        s.viewers.secrets.list.collapsed_groups.remove(group_id);
    } else {
        s.viewers
            .secrets
            .list
            .collapsed_groups
            .insert(group_id.to_owned());
    }
}

/// Ensure an expanded ready connection has loaded its first page of external entries.
pub fn ensure_external_loaded(s: &mut State, conn: &str) {
    let is_ready = s
        .viewers
        .secrets
        .connections
        .iter()
        .any(|c| c.conn == conn && matches!(c.status, types::ConnStatus::Ready));
    if !is_ready {
        return;
    }
    let query_trimmed = s.viewers.secrets.query.trim().to_owned();
    let needs_fetch = match s.viewers.secrets.list.external_lists.get(conn) {
        None => true,
        Some(st) => !st.loading && (!st.loaded || st.last_query != query_trimmed),
    };
    if needs_fetch {
        let deleted = s
            .viewers
            .secrets
            .list
            .external_lists
            .get(conn)
            .map(|st| st.deleted)
            .unwrap_or(false);
        fetch_external_entries(s, conn.to_owned(), None, deleted);
    }
}

/// Fetch one page of external entries for `conn` via `methods::ListExternalSecrets`.
pub fn fetch_external_entries(
    s: &mut State,
    conn: String,
    cursor: Option<String>,
    deleted: bool,
) {
    let query_trimmed = s.viewers.secrets.query.trim().to_owned();
    let is_more = cursor.is_some();
    let st = s
        .viewers
        .secrets
        .list
        .external_lists
        .entry(conn.clone())
        .or_default();
    st.req_seq = st.req_seq.wrapping_add(1);
    let seq = st.req_seq;
    st.deleted = deleted;
    st.last_query = query_trimmed.clone();
    st.error = None;
    if is_more {
        st.fetching_more = true;
    } else {
        st.loading = true;
        st.fetching_more = false;
        st.next_cursor = None;
    }

    let query_param = types::ListQuery {
        cursor,
        deleted: Some(deleted),
        query: if query_trimmed.is_empty() {
            None
        } else {
            Some(query_trimmed)
        },
    };
    let conn_cb = conn.clone();
    s.rpc.call::<methods::ListExternalSecrets>(
        (conn, query_param),
        move |s: &mut State, res, _tx: &mut Tx| {
            let st = s
                .viewers
                .secrets
                .list
                .external_lists
                .entry(conn_cb.clone())
                .or_default();
            if st.req_seq != seq {
                return;
            }
            st.loading = false;
            st.fetching_more = false;
            match res {
                Ok(page) => {
                    st.loaded = true;
                    st.error = None;
                    st.next_cursor = page.next;
                    if is_more {
                        st.entries.extend(page.entries);
                    } else {
                        st.entries = page.entries;
                    }
                    let cached_entries = st.entries.clone();
                    super::vault_detail_pane::cache_external_entries(&conn_cb, cached_entries);
                }
                Err(err) => {
                    st.error = Some(err.message);
                }
            }
        },
    );
}

/// Fetch Bitwarden Sends for one `bw` connection via `methods::ListSends`.
pub fn fetch_sends_for_conn(s: &mut State, conn: String) {
    s.viewers.secrets.list.sends_loading.insert(conn.clone());
    s.viewers.secrets.list.sends_error.remove(&conn);
    s.viewers.secrets.list.sends_fetched.insert(conn.clone());
    let conn_cb = conn.clone();
    s.rpc.call::<methods::ListSends>(
        (conn,),
        move |s: &mut State, res, _tx: &mut Tx| {
            s.viewers.secrets.list.sends_loading.remove(&conn_cb);
            match res {
                Ok(records) => {
                    s.viewers.secrets.list.sends_error.remove(&conn_cb);
                    s.viewers.secrets.sends.retain(|r| r.conn != conn_cb);
                    s.viewers.secrets.sends.extend(records);
                }
                Err(err) => {
                    s.viewers
                        .secrets
                        .list
                        .sends_error
                        .insert(conn_cb, err.message);
                }
            }
        },
    );
}

/// Open the native file picker and launch the Send dialog with the chosen path.
pub fn trigger_send_file(_s: &mut State, tx: &mut Tx) {
    let opts = FileDialogOptions {
        title: "Choose a file to Send".to_owned(),
        ..Default::default()
    };
    tx.open_file::<State>(opts, |s: &mut State, res, _tx: &mut Tx| {
        if let Ok(Some(path)) = res {
            let path_str = path.to_string_lossy().into_owned();
            s.viewers.secrets.send_dialog.open = true;
            s.viewers.secrets.send_dialog.secret_key = Some(path_str);
            s.viewers.secrets.send_dialog.created_url = None;
            s.viewers.secrets.send_dialog.error = None;
        }
    });
}

/// Clear the vault search query and sync both `SecretsVaultState.query` and `query_edit`.
pub fn clear_search(s: &mut State, tx: &mut Tx) {
    s.viewers.secrets.query.clear();
    s.viewers.secrets.list.query_edit.clear();
    s.viewers.secrets.list.last_query_synced.clear();
    schedule_external_search_debounce(s, tx);
}

fn on_search_change(s: &mut State, tx: &mut Tx) {
    let next = s.viewers.secrets.list.query_edit.text.clone();
    s.viewers.secrets.query = next.clone();
    s.viewers.secrets.list.last_query_synced = next;
    schedule_external_search_debounce(s, tx);
}

fn schedule_external_search_debounce(s: &mut State, tx: &mut Tx) {
    if s.viewers.secrets.list.expanded_conns.is_empty() {
        s.viewers.secrets.list.ext_debounce_deadline = None;
        return;
    }
    let now = tx.clock();
    s.viewers.secrets.list.ext_debounce_deadline = Some(now + EXT_SEARCH_DEBOUNCE_SECS);
    tx.wake_after_key(
        wake_keys::VAULT_UNSEAL_POLL,
        Duration::from_millis(230),
    );
}

/// Poll hook invoked by `vault_view::poll` to sync external `query` edits and fire debounced
/// external-connection queries.
pub fn poll_list(s: &mut State, now: f64, _tx: &mut Tx) -> bool {
    let mut changed = false;

    // If `s.viewers.secrets.query` was mutated programmatically (e.g. headless scene or peer lane)
    // while the search field isn't focused, mirror it into `query_edit`.
    if !s.viewers.secrets.list.query_edit.focused
        && s.viewers.secrets.query != s.viewers.secrets.list.last_query_synced
    {
        let q = s.viewers.secrets.query.clone();
        s.viewers.secrets.list.query_edit.replace_text(q.clone());
        s.viewers.secrets.list.last_query_synced = q;
        changed = true;
    }

    if let Some(deadline) = s.viewers.secrets.list.ext_debounce_deadline {
        if now >= deadline {
            s.viewers.secrets.list.ext_debounce_deadline = None;
            let expanded: Vec<String> = s
                .viewers
                .secrets
                .list
                .expanded_conns
                .iter()
                .cloned()
                .collect();
            for conn in expanded {
                ensure_external_loaded(s, &conn);
            }
            changed = true;
        }
    }

    changed
}

/// Flattened row descriptors rendered inside the unified virtualized vault list.
#[derive(Clone, Debug)]
enum FlatVaultRow {
    ExternalHeader,
    ExternalEmpty {
        message: &'static str,
    },
    ConnRow {
        conn: types::ConnInfo,
        expanded: bool,
        selected: bool,
    },
    ExtSubHeader {
        conn: String,
        deleted: bool,
    },
    ExtStatus {
        conn: String,
        message: String,
        is_error: bool,
    },
    ExtEntryRow {
        conn: String,
        entry: types::ExtEntry,
        deleted: bool,
        selected: bool,
    },
    ExtLoadMore {
        conn: String,
        cursor: String,
        deleted: bool,
        fetching: bool,
    },
    ExtUnavailable {
        conn: String,
        status_text: String,
        cta: &'static str,
    },
    LocalHeader {
        count: usize,
        top_divider: bool,
    },
    LocalEmpty {
        message: &'static str,
        can_clear: bool,
    },
    GroupHeader {
        id: String,
        label: String,
        is_other: bool,
        count: usize,
        collapsed: bool,
    },
    SecretRow {
        secret: types::SecretInfo,
        selected: bool,
    },
    SendsHeader {
        top_divider: bool,
        can_send_file: bool,
    },
    SendsStatus {
        conn: String,
        message: String,
        is_error: bool,
    },
    SendRow {
        record: types::SendRecord,
        selected: bool,
    },
}

impl FlatVaultRow {
    fn key(&self) -> String {
        match self {
            Self::ExternalHeader => "sec/ext".to_owned(),
            Self::ExternalEmpty { .. } => "sec/ext/empty".to_owned(),
            Self::ConnRow { conn, .. } => format!("conn/{}", conn.conn),
            Self::ExtSubHeader { conn, .. } => format!("ext-hdr/{conn}"),
            Self::ExtStatus { conn, .. } => format!("ext-st/{conn}"),
            Self::ExtEntryRow {
                conn,
                entry,
                deleted,
                ..
            } => format!("ext/{conn}/{}/{}", entry.r#ref, u8::from(*deleted)),
            Self::ExtLoadMore { conn, .. } => format!("ext-more/{conn}"),
            Self::ExtUnavailable { conn, .. } => format!("ext-unavail/{conn}"),
            Self::LocalHeader { .. } => "sec/local".to_owned(),
            Self::LocalEmpty { .. } => "sec/local/empty".to_owned(),
            Self::GroupHeader { id, .. } => format!("grp/{id}"),
            Self::SecretRow { secret, .. } => format!("local/{}", secret.name),
            Self::SendsHeader { .. } => "sec/sends".to_owned(),
            Self::SendsStatus { conn, .. } => format!("sends-st/{conn}"),
            Self::SendRow { record, .. } => format!("send/{}/{}", record.conn, record.id),
        }
    }

    fn as_selection(&self) -> Option<VaultSelection> {
        match self {
            Self::ConnRow { conn, .. } => Some(VaultSelection::Connection {
                conn: conn.conn.clone(),
            }),
            Self::ExtEntryRow {
                conn,
                entry,
                deleted,
                ..
            } => Some(VaultSelection::External {
                conn: conn.clone(),
                r#ref: entry.r#ref.clone(),
                deleted: *deleted,
                entry: entry.clone(),
            }),
            Self::SecretRow { secret, .. } => Some(VaultSelection::Local {
                name: secret.name.clone(),
            }),
            Self::SendRow { record, .. } => Some(VaultSelection::Send {
                conn: record.conn.clone(),
                id: record.id.clone(),
            }),
            _ => None,
        }
    }
}

fn build_flat_rows(s: &State, now: i64) -> Vec<FlatVaultRow> {
    let sv = &s.viewers.secrets;
    let filter = active_filter(s);
    let selection = effective_selection(s);
    let query = sv.query.as_str();
    let query_trimmed = query.trim();
    let has_filter = !matches!(filter, VaultFilter::All) || !query_trimmed.is_empty();

    let show_external = matches!(filter, VaultFilter::All | VaultFilter::Conn(_));
    let show_local = !matches!(filter, VaultFilter::Conn(_));
    let bw_conns: Vec<&types::ConnInfo> = sv
        .connections
        .iter()
        .filter(|c| {
            c.backend == "bw"
                && match &filter {
                    VaultFilter::All => true,
                    VaultFilter::Conn(name) => name == &c.conn,
                    _ => false,
                }
        })
        .collect();
    let show_sends = !bw_conns.is_empty() && matches!(filter, VaultFilter::All | VaultFilter::Conn(_));

    let mut rows = Vec::with_capacity(sv.items.len() + sv.connections.len() + sv.sends.len() + 12);

    // 1. EXTERNAL CONNECTIONS
    if show_external {
        rows.push(FlatVaultRow::ExternalHeader);
        let visible_conns: Vec<types::ConnInfo> = filter_connections(&sv.connections, &filter)
            .into_iter()
            .filter(|c| {
                query_trimmed.is_empty()
                    || connection_matches_query(c, query)
                    || sv.list.expanded_conns.contains(&c.conn)
            })
            .collect();

        if visible_conns.is_empty() {
            rows.push(FlatVaultRow::ExternalEmpty {
                message: if sv.connections.is_empty() {
                    "No external managers connected."
                } else {
                    "No matching connections."
                },
            });
        } else {
            for c in visible_conns {
                let expanded = sv.list.expanded_conns.contains(&c.conn);
                let is_selected = matches!(
                    &selection,
                    Some(VaultSelection::Connection { conn }) if conn == &c.conn
                );
                let conn_name = c.conn.clone();
                let status_clone = c.status.clone();
                rows.push(FlatVaultRow::ConnRow {
                    conn: c,
                    expanded,
                    selected: is_selected,
                });

                if expanded {
                    if matches!(status_clone, types::ConnStatus::Ready) {
                        let ext = sv.list.external_lists.get(&conn_name);
                        let deleted = ext.map(|e| e.deleted).unwrap_or(false);
                        rows.push(FlatVaultRow::ExtSubHeader {
                            conn: conn_name.clone(),
                            deleted,
                        });
                        match ext {
                            None => {
                                rows.push(FlatVaultRow::ExtStatus {
                                    conn: conn_name.clone(),
                                    message: "Loading items…".to_owned(),
                                    is_error: false,
                                });
                            }
                            Some(ext_st) => {
                                if ext_st.loading && ext_st.entries.is_empty() {
                                    rows.push(FlatVaultRow::ExtStatus {
                                        conn: conn_name.clone(),
                                        message: "Loading items…".to_owned(),
                                        is_error: false,
                                    });
                                } else if let Some(err) = &ext_st.error {
                                    rows.push(FlatVaultRow::ExtStatus {
                                        conn: conn_name.clone(),
                                        message: err.clone(),
                                        is_error: true,
                                    });
                                } else {
                                    let entries = filter_external_entries(&ext_st.entries, query);
                                    if entries.is_empty() {
                                        let msg = if deleted {
                                            "No deleted items."
                                        } else if !query_trimmed.is_empty() {
                                            "No matching items."
                                        } else {
                                            "No entries."
                                        };
                                        rows.push(FlatVaultRow::ExtStatus {
                                            conn: conn_name.clone(),
                                            message: msg.to_owned(),
                                            is_error: false,
                                        });
                                    } else {
                                        for entry in entries {
                                            let selected = matches!(
                                                &selection,
                                                Some(VaultSelection::External {
                                                    conn,
                                                    r#ref,
                                                    deleted: sel_del,
                                                    ..
                                                }) if conn == &conn_name
                                                    && r#ref == &entry.r#ref
                                                    && *sel_del == deleted
                                            );
                                            rows.push(FlatVaultRow::ExtEntryRow {
                                                conn: conn_name.clone(),
                                                entry,
                                                deleted,
                                                selected,
                                            });
                                        }
                                        if let Some(next_cursor) = &ext_st.next_cursor {
                                            rows.push(FlatVaultRow::ExtLoadMore {
                                                conn: conn_name.clone(),
                                                cursor: next_cursor.clone(),
                                                deleted,
                                                fetching: ext_st.fetching_more,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        let cta = match status_clone {
                            types::ConnStatus::Locked => "Unlock…",
                            types::ConnStatus::LoggedOut => "Log in…",
                            _ => "Open",
                        };
                        rows.push(FlatVaultRow::ExtUnavailable {
                            conn: conn_name,
                            status_text: status_label(&status_clone).to_owned(),
                            cta,
                        });
                    }
                }
            }
        }
    }

    // 2. LOCAL VAULT SECRETS
    if show_local {
        let filtered_local = filter_local_secrets(&sv.items, &filter, query, now);
        rows.push(FlatVaultRow::LocalHeader {
            count: filtered_local.len(),
            top_divider: show_external,
        });

        if filtered_local.is_empty() {
            rows.push(FlatVaultRow::LocalEmpty {
                message: if sv.items.is_empty() {
                    "No local secrets yet."
                } else {
                    "No local secrets match."
                },
                can_clear: has_filter && !sv.items.is_empty(),
            });
        } else {
            let groups = group_local_secrets(&filtered_local);
            let selected_local_name = match &selection {
                Some(VaultSelection::Local { name }) => Some(name.as_str()),
                _ => None,
            };
            for g in groups {
                let collapsed = sv.list.collapsed_groups.contains(&g.id);
                rows.push(FlatVaultRow::GroupHeader {
                    id: g.id,
                    label: g.label,
                    is_other: g.is_other,
                    count: g.secrets.len(),
                    collapsed,
                });
                if !collapsed {
                    for secret in g.secrets {
                        let selected = selected_local_name == Some(secret.name.as_str());
                        rows.push(FlatVaultRow::SecretRow { secret, selected });
                    }
                }
            }
        }
    }

    // 3. BITWARDEN SENDS
    if show_sends {
        rows.push(FlatVaultRow::SendsHeader {
            top_divider: show_external || show_local,
            can_send_file: true,
        });
        for c in bw_conns {
            if sv.list.sends_loading.contains(&c.conn) {
                rows.push(FlatVaultRow::SendsStatus {
                    conn: c.conn.clone(),
                    message: format!("Loading sends for {}…", c.conn),
                    is_error: false,
                });
                continue;
            }
            if let Some(err) = sv.list.sends_error.get(&c.conn) {
                rows.push(FlatVaultRow::SendsStatus {
                    conn: c.conn.clone(),
                    message: err.clone(),
                    is_error: true,
                });
                continue;
            }
            let conn_sends: Vec<types::SendRecord> = sv
                .sends
                .iter()
                .filter(|r| r.conn == c.conn)
                .cloned()
                .collect();
            let filtered = filter_sends(&conn_sends, &filter, query);
            for rec in filtered {
                let selected = matches!(
                    &selection,
                    Some(VaultSelection::Send { conn, id })
                        if conn == &rec.conn && id == &rec.id
                );
                rows.push(FlatVaultRow::SendRow {
                    record: rec,
                    selected,
                });
            }
        }
    }

    rows
}

/// Ordered list of selectable items currently visible in the left pane (for keyboard Up/Down nav).
pub fn selectable_items(s: &State) -> Vec<VaultSelection> {
    build_flat_rows(s, now_ms() as i64)
        .into_iter()
        .filter_map(|r| r.as_selection())
        .collect()
}

fn secret_kind_icon(secret: &types::SecretInfo, t: &Tok) -> El {
    let lower_name = secret.name.to_ascii_lowercase();
    let lower_note = secret.note.to_ascii_lowercase();
    if lower_name.contains("env") || lower_name.ends_with(".env") || lower_note.contains("env") {
        icons::terminal(13.0, t.fg_tertiary)
    } else if lower_name.contains("note") || lower_note.contains("note") {
        icons::sticky_note(13.0, t.fg_tertiary)
    } else if lower_name.contains("cert") || lower_name.contains("pem") || lower_name.contains("file")
    {
        icons::file(13.0, t.fg_tertiary)
    } else {
        icons::key_round(13.0, t.fg_tertiary)
    }
}

fn conn_status_dot(state: &types::ConnStatus, t: &Tok) -> El {
    let color = match state {
        types::ConnStatus::Ready => t.success,
        types::ConnStatus::Locked | types::ConnStatus::LoggedOut => t.share_amber,
        types::ConnStatus::Expired { .. }
        | types::ConnStatus::Error { .. }
        | types::ConnStatus::Unsupported { .. } => t.danger,
    };
    el().size(8.0, 8.0)
        .radius(radius::FULL)
        .fill(color)
        .a11y_hidden()
}

fn render_mini_switch(checked: bool, t: &Tok, dark: bool) -> El {
    let track_w = 24.0;
    let track_h = 14.0;
    let thumb_d = 12.0;
    let thumb_x = if checked { track_w - 1.0 - thumb_d } else { 1.0 };
    let thumb_y = (track_h - thumb_d) * 0.5;
    let track_fill = if checked {
        t.primary
    } else if dark {
        t.input.alpha(0.8)
    } else {
        t.input
    };
    let thumb_fill = if dark {
        if checked {
            t.primary_foreground
        } else {
            t.foreground
        }
    } else {
        t.background
    };
    el().size(track_w, track_h)
        .radius(radius::FULL)
        .fill(track_fill)
        .child(
            el().size(thumb_d, thumb_d)
                .absolute(thumb_x, thumb_y)
                .radius(radius::FULL)
                .fill(thumb_fill)
                .a11y_hidden(),
        )
}

fn render_flat_row(row_item: &FlatVaultRow, t: &Tok, dark: bool, now: i64) -> El {
    match row_item {
        FlatVaultRow::ExternalHeader => row()
            .w_full()
            .h(28.0)
            .items_center()
            .justify_between()
            .px(8.0)
            .child(
                text("EXTERNAL")
                    .font(sans(10.5, weight::SEMIBOLD, 1.2))
                    .color(t.fg_tertiary),
            )
            .child(
                row()
                    .key("vault/list/add-conn")
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .h(24.0)
                    .px(6.0)
                    .gap(4.0)
                    .items_center()
                    .radius(radius::SM)
                    .hover_fill(t.layer_2)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.open = true;
                        s.viewers.secrets.add_conn.error = None;
                    })
                    .child(icons::plus(12.0, t.fg_secondary))
                    .child(
                        text("Add connection")
                            .font(sans(11.0, weight::MEDIUM, 1.2))
                            .color(t.fg_secondary),
                    ),
            ),

        FlatVaultRow::ExternalEmpty { message } => el().w_full().px(10.0).py(8.0).child(
            text(*message)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        ),

        FlatVaultRow::ConnRow {
            conn,
            expanded,
            selected,
        } => {
            let conn_for_expand = conn.conn.clone();
            let conn_for_select = conn.conn.clone();
            let has_ask = conn.ask.read
                || conn.ask.write
                || conn.ask.delete
                || conn.ask.send.unwrap_or(false);
            let icon = if conn.backend == "aws" {
                icons::cloud(14.0, t.fg_secondary)
            } else {
                icons::key_round(14.0, t.fg_secondary)
            };

            let mut title_row = row().items_center().gap(6.0).min_w(0.0).child(
                text(conn.conn.clone())
                    .font(mono(12.5, weight::MEDIUM, 1.3))
                    .color(t.foreground)
                    .truncate(),
            );
            if has_ask {
                title_row = title_row.child(
                    row()
                        .items_center()
                        .gap(3.0)
                        .px(4.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.layer_2)
                        .child(icons::shield(10.0, t.fg_secondary))
                        .child(
                            text("Ask")
                                .font(sans(9.5, weight::MEDIUM, 1.2))
                                .color(t.fg_secondary),
                        ),
                );
            }

            let subtitle = format!(
                "{} · {}",
                backend_label(&conn.backend),
                status_label(&conn.status)
            );

            row()
                .w_full()
                .h(48.0)
                .items_center()
                .gap(4.0)
                .px(6.0)
                .radius(radius::MD)
                .fill(if *selected {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if *selected {
                        t.border
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if *selected {
                    t.background
                } else {
                    t.layer_2.alpha(0.6)
                })
                .child(
                    el()
                        .key(format!("vault/conn/exp/{}", conn.conn))
                        .role("button")
                        .label(format!(
                            "{} {}",
                            if *expanded { "Collapse" } else { "Expand" },
                            conn.conn
                        ))
                        .size(24.0, 24.0)
                        .center()
                        .radius(radius::SM)
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .hover_fill(t.layer_2)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            toggle_conn_expand(s, &conn_for_expand);
                        })
                        .child(if *expanded {
                            icons::chevron_down(14.0, t.fg_tertiary)
                        } else {
                            icons::chevron_right(14.0, t.fg_tertiary)
                        }),
                )
                .child(
                    row()
                        .key(format!("vault/conn/sel/{}", conn.conn))
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .grow(1.0)
                        .min_w(0.0)
                        .h_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .pr(4.0)
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            select_item(
                                s,
                                Some(VaultSelection::Connection {
                                    conn: conn_for_select.clone(),
                                }),
                            );
                        })
                        .child(
                            row()
                                .grow(1.0)
                                .min_w(0.0)
                                .items_center()
                                .gap(8.0)
                                .child(icon)
                                .child(
                                    col()
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .gap(2.0)
                                        .child(title_row)
                                        .child(
                                            text(subtitle)
                                                .font(sans(11.0, weight::NORMAL, 1.2))
                                                .color(t.fg_tertiary)
                                                .truncate(),
                                        ),
                                ),
                        )
                        .child(conn_status_dot(&conn.status, t)),
                )
        }

        FlatVaultRow::ExtSubHeader { conn, deleted } => {
            let conn_toggle = conn.clone();
            let next_deleted = !*deleted;
            row()
                .w_full()
                .pl(12.0)
                .child(
                    row()
                        .w_full()
                        .h(28.0)
                        .pl(10.0)
                        .pr(8.0)
                        .items_center()
                        .justify_between()
                        .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                        .child(
                            text(if *deleted { "Deleted items" } else { "Items" })
                                .font(sans(11.0, weight::NORMAL, 1.2))
                                .color(t.fg_tertiary),
                        )
                        .child(
                            row()
                                .key(format!("vault/ext/del-toggle/{conn}"))
                                .role("switch")
                                .checked(*deleted)
                                .label(format!("Show deleted entries of {conn}"))
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Pointer)
                                .items_center()
                                .gap(6.0)
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    fetch_external_entries(
                                        s,
                                        conn_toggle.clone(),
                                        None,
                                        next_deleted,
                                    );
                                })
                                .child(
                                    text("Deleted")
                                        .font(sans(11.0, weight::NORMAL, 1.2))
                                        .color(t.fg_tertiary),
                                )
                                .child(render_mini_switch(*deleted, t, dark)),
                        ),
                )
        }

        FlatVaultRow::ExtStatus {
            message, is_error, ..
        } => row().w_full().pl(12.0).child(
            el().w_full()
                .pl(10.0)
                .pr(8.0)
                .py(6.0)
                .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                .child(
                    text(message.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(if *is_error { t.danger } else { t.fg_tertiary })
                        .wrap(),
                ),
        ),

        FlatVaultRow::ExtEntryRow {
            conn,
            entry,
            deleted,
            selected,
        } => {
            let conn_c = conn.clone();
            let entry_c = entry.clone();
            let deleted_c = *deleted;
            let subtitle = if entry.location.is_empty() {
                entry.kind.clone()
            } else {
                format!("{} · {}", entry.kind, entry.location)
            };
            let key_count = entry.keys.len();

            let mut item_row = row()
                .key(format!("vault/ext/row/{}/{}", conn, entry.r#ref))
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .h(48.0)
                .px(8.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .radius(radius::MD)
                .fill(if *selected {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if *selected {
                        t.border
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if *selected {
                    t.background
                } else {
                    t.layer_2.alpha(0.6)
                })
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    select_item(
                        s,
                        Some(VaultSelection::External {
                            conn: conn_c.clone(),
                            r#ref: entry_c.r#ref.clone(),
                            deleted: deleted_c,
                            entry: entry_c.clone(),
                        }),
                    );
                })
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(entry.name.clone())
                                .font(sans(12.5, weight::MEDIUM, 1.3))
                                .color(t.foreground)
                                .truncate(),
                        )
                        .child(
                            text(subtitle)
                                .font(sans(11.0, weight::NORMAL, 1.2))
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                );

            if key_count > 0 {
                item_row = item_row.child(
                    el().px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(t.layer_2)
                        .child(
                            text(key_count.to_string())
                                .font(mono(10.0, weight::NORMAL, 1.2))
                                .color(t.fg_secondary),
                        ),
                );
            }

            row().w_full().pl(12.0).child(
                el().w_full()
                    .pl(8.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                    .child(item_row),
            )
        }

        FlatVaultRow::ExtLoadMore {
            conn,
            cursor,
            deleted,
            fetching,
        } => {
            let conn_c = conn.clone();
            let cursor_c = cursor.clone();
            let del = *deleted;
            let disabled = *fetching;
            row().w_full().pl(12.0).child(
                row()
                    .w_full()
                    .pl(10.0)
                    .py(4.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                    .child(
                        el().key(format!("vault/ext/more/{conn}"))
                            .role("button")
                            .focusable(!disabled)
                            .press_on_return()
                            .cursor(if disabled {
                                Cursor::Default
                            } else {
                                Cursor::Pointer
                            })
                            .h(24.0)
                            .px(8.0)
                            .center()
                            .radius(radius::SM)
                            .hover_fill(t.layer_2)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                if !disabled {
                                    fetch_external_entries(
                                        s,
                                        conn_c.clone(),
                                        Some(cursor_c.clone()),
                                        del,
                                    );
                                }
                            })
                            .child(
                                text(if disabled { "Loading…" } else { "Load more" })
                                    .font(sans(11.5, weight::MEDIUM, 1.2))
                                    .color(t.fg_secondary),
                            ),
                    ),
            )
        }

        FlatVaultRow::ExtUnavailable {
            conn,
            status_text,
            cta,
        } => {
            let conn_c = conn.clone();
            row().w_full().pl(12.0).child(
                row()
                    .w_full()
                    .pl(12.0)
                    .pr(4.0)
                    .py(6.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                    .child(
                        text(format!("Connection is {status_text}."))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        el().key(format!("vault/ext/open/{conn}"))
                            .role("button")
                            .focusable(true)
                            .press_on_return()
                            .cursor(Cursor::Pointer)
                            .h(24.0)
                            .px(8.0)
                            .center()
                            .radius(radius::SM)
                            .fill(t.background)
                            .border(1.0, t.border)
                            .hover_fill(t.accent)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                select_item(
                                    s,
                                    Some(VaultSelection::Connection {
                                        conn: conn_c.clone(),
                                    }),
                                );
                            })
                            .child(
                                text(*cta)
                                    .font(sans(11.5, weight::MEDIUM, 1.2))
                                    .color(t.foreground),
                            ),
                    ),
            )
        }

        FlatVaultRow::LocalHeader { count, top_divider } => {
            let mut header = row()
                .w_full()
                .items_center()
                .justify_between()
                .px(8.0)
                .pt(if *top_divider { 10.0 } else { 4.0 })
                .pb(4.0);
            if *top_divider {
                header = header.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
            }
            header
                .child(
                    text("LOCAL VAULT")
                        .font(sans(10.5, weight::SEMIBOLD, 1.2))
                        .color(t.fg_tertiary),
                )
                .child(
                    text(count.to_string())
                        .font(mono(10.5, weight::NORMAL, 1.2))
                        .color(t.fg_tertiary),
                )
        }

        FlatVaultRow::LocalEmpty { message, can_clear } => {
            let mut box_el = col().w_full().gap(6.0).px(10.0).py(12.0).child(
                text(*message)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
            if *can_clear {
                box_el = box_el.child(
                    el().key("vault/list/clear-filters")
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .h(24.0)
                        .px(8.0)
                        .center()
                        .radius(radius::SM)
                        .border(1.0, t.border_subtle)
                        .hover_fill(t.layer_2)
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            set_filter(s, VaultFilter::All);
                            clear_search(s, tx);
                        })
                        .child(
                            text("Clear filters")
                                .font(sans(11.5, weight::MEDIUM, 1.2))
                                .color(t.fg_secondary),
                        ),
                );
            }
            box_el
        }

        FlatVaultRow::GroupHeader {
            id,
            label,
            is_other,
            count,
            collapsed,
        } => {
            let gid = id.clone();
            row()
                .key(format!("vault/grp/{id}"))
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .h(GROUP_HEADER_HEIGHT)
                .px(8.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .radius(radius::SM)
                .hover_fill(t.layer_2.alpha(0.45))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    toggle_group(s, &gid);
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(4.0)
                        .child(if *collapsed {
                            icons::chevron_right(12.0, t.fg_tertiary)
                        } else {
                            icons::chevron_down(12.0, t.fg_tertiary)
                        })
                        .child(
                            text(label.clone())
                                .font(if *is_other {
                                    sans(11.0, weight::SEMIBOLD, 1.2)
                                } else {
                                    mono(11.0, weight::SEMIBOLD, 1.2)
                                })
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                )
                .child(
                    text(count.to_string())
                        .font(mono(10.5, weight::NORMAL, 1.2))
                        .color(t.fg_tertiary),
                )
        }

        FlatVaultRow::SecretRow { secret, selected } => {
            let health = secret_health(secret, now);
            let exp_text = secret
                .expires
                .as_deref()
                .map(|exp| describe_expiry(exp, now));
            let name_for_press = secret.name.clone();

            let mut title_row = row().items_center().gap(6.0).min_w(0.0).child(
                text(secret.name.clone())
                    .font(mono(12.5, weight::MEDIUM, 1.3))
                    .color(t.foreground)
                    .truncate(),
            );
            if secret.current > 1 {
                title_row = title_row.child(
                    el().px(4.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.layer_2)
                        .child(
                            text(format!("v{}", secret.current))
                                .font(mono(10.0, weight::MEDIUM, 1.15))
                                .color(t.fg_secondary),
                        ),
                );
            }

            let mut sub_row = row().items_center().gap(5.0).min_w(0.0);
            if !secret.note.trim().is_empty() {
                sub_row = sub_row
                    .child(
                        text(secret.note.trim().to_owned())
                            .font(sans(11.0, weight::NORMAL, 1.2))
                            .color(t.fg_tertiary)
                            .truncate(),
                    )
                    .child(
                        text("·")
                            .font(sans(11.0, weight::NORMAL, 1.2))
                            .color(t.fg_tertiary),
                    );
            }
            sub_row = sub_row.child(
                text(format_relative_time(&secret.updated, now))
                    .font(sans(11.0, weight::NORMAL, 1.2))
                    .color(t.fg_tertiary),
            );
            if let (Some(exp_str), Some(h)) = (exp_text, health) {
                let exp_color = match h {
                    SecretHealth::Expired => t.danger,
                    SecretHealth::Expiring => t.share_amber,
                };
                sub_row = sub_row
                    .child(
                        text("·")
                            .font(sans(11.0, weight::NORMAL, 1.2))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        text(exp_str)
                            .font(sans(11.0, weight::MEDIUM, 1.2))
                            .color(exp_color)
                            .truncate(),
                    );
            }

            let mut row_el = row()
                .key(format!("vault/local/{}", secret.name))
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .h(SECRET_ROW_HEIGHT)
                .px(10.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .radius(radius::MD)
                .fill(if *selected {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if *selected {
                        t.border
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if *selected {
                    t.background
                } else {
                    t.layer_2.alpha(0.6)
                })
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    select_item(
                        s,
                        Some(VaultSelection::Local {
                            name: name_for_press.clone(),
                        }),
                    );
                })
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(8.0)
                        .child(secret_kind_icon(secret, t))
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(title_row)
                                .child(sub_row),
                        ),
                );

            if let Some(h) = health {
                let dot_color = match h {
                    SecretHealth::Expired => t.danger,
                    SecretHealth::Expiring => t.share_amber,
                };
                row_el = row_el.child(
                    el().size(8.0, 8.0)
                        .radius(radius::FULL)
                        .fill(dot_color)
                        .a11y_hidden(),
                );
            }

            row_el
        }

        FlatVaultRow::SendsHeader {
            top_divider,
            can_send_file,
        } => {
            let mut header = row()
                .w_full()
                .items_center()
                .justify_between()
                .px(8.0)
                .pt(if *top_divider { 10.0 } else { 4.0 })
                .pb(4.0);
            if *top_divider {
                header = header.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
            }
            header = header.child(
                text("SENDS")
                    .font(sans(10.5, weight::SEMIBOLD, 1.2))
                    .color(t.fg_tertiary),
            );
            if *can_send_file {
                header = header.child(
                    row()
                        .key("vault/list/send-file")
                        .role("button")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .h(24.0)
                        .px(6.0)
                        .gap(4.0)
                        .items_center()
                        .radius(radius::SM)
                        .hover_fill(t.layer_2)
                        .on_press(|s: &mut State, tx: &mut Tx| trigger_send_file(s, tx))
                        .child(icons::send(12.0, t.fg_secondary))
                        .child(
                            text("Send file…")
                                .font(sans(11.0, weight::MEDIUM, 1.2))
                                .color(t.fg_secondary),
                        ),
                );
            }
            header
        }

        FlatVaultRow::SendsStatus {
            message, is_error, ..
        } => el().w_full().px(10.0).py(6.0).child(
            text(message.clone())
                .font(text_xs(weight::NORMAL))
                .color(if *is_error { t.danger } else { t.fg_tertiary })
                .wrap(),
        ),

        FlatVaultRow::SendRow { record, selected } => {
            let disp = send_display_title(record);
            let active = matches!(record.status, types::SendStatus::Active);
            let countdown = if active {
                format_send_countdown(record.expiration_ms.or(Some(record.deletion_ms)), now)
            } else {
                None
            };
            let state_text = countdown.unwrap_or_else(|| send_status_label(record.status).to_owned());
            let opens_text = match record.max_access {
                Some(max) => format!("{}/{max} opens", record.access_count),
                None => format!("{} opens", record.access_count),
            };
            let subtitle = format!("{} · {} · {}", record.conn, state_text, opens_text);

            let mut title_row = row()
                .items_center()
                .gap(6.0)
                .min_w(0.0)
                .child(icons::send(12.0, t.fg_tertiary))
                .child(
                    text(disp.title)
                        .font(mono(12.0, weight::MEDIUM, 1.3))
                        .color(t.foreground)
                        .truncate(),
                );
            if let Some(size) = disp.size {
                title_row = title_row.child(
                    text(format!("· {size}"))
                        .font(sans(11.5, weight::NORMAL, 1.2))
                        .color(t.fg_tertiary),
                );
            }

            let conn_c = record.conn.clone();
            let id_c = record.id.clone();

            row()
                .key(format!("vault/send/{}/{}", record.conn, record.id))
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .h(SECRET_ROW_HEIGHT)
                .px(10.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .radius(radius::MD)
                .fill(if *selected {
                    t.background
                } else {
                    Color::TRANSPARENT
                })
                .border(
                    1.0,
                    if *selected {
                        t.border
                    } else {
                        Color::TRANSPARENT
                    },
                )
                .hover_fill(if *selected {
                    t.background
                } else {
                    t.layer_2.alpha(0.6)
                })
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    select_item(
                        s,
                        Some(VaultSelection::Send {
                            conn: conn_c.clone(),
                            id: id_c.clone(),
                        }),
                    );
                })
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(title_row)
                        .child(
                            text(subtitle)
                                .font(sans(11.0, weight::NORMAL, 1.2))
                                .color(t.fg_tertiary)
                                .truncate(),
                        ),
                )
                .child(
                    el().size(8.0, 8.0)
                        .radius(radius::FULL)
                        .fill(if active {
                            t.success
                        } else {
                            t.fg_tertiary.alpha(0.4)
                        })
                        .a11y_hidden(),
                )
        }
    }
}

fn filter_chip(
    key: String,
    label: String,
    count: Option<usize>,
    icon: Option<El>,
    mono_label: bool,
    active: bool,
    t: &Tok,
    next: VaultFilter,
) -> El {
    let fg = if active { t.background } else { t.fg_secondary };
    let mut chip = row()
        .key(key)
        .role("button")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(26.0)
        .px(10.0)
        .gap(5.0)
        .items_center()
        .radius(radius::FULL)
        .fill(if active {
            t.foreground
        } else {
            Color::TRANSPARENT
        })
        .border(
            1.0,
            if active {
                t.foreground
            } else {
                t.border_subtle
            },
        )
        .hover_fill(if active {
            t.foreground
        } else {
            t.layer_2.alpha(0.7)
        })
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            set_filter(s, next.clone());
        });

    if let Some(ic) = icon {
        chip = chip.child(ic);
    }

    chip = chip.child(
        text(label)
            .font(if mono_label {
                mono(11.5, if active { weight::MEDIUM } else { weight::NORMAL }, 1.2)
            } else {
                sans(11.5, if active { weight::MEDIUM } else { weight::NORMAL }, 1.2)
            })
            .color(fg),
    );

    if let Some(n) = count {
        chip = chip.child(
            text(n.to_string())
                .font(mono(10.5, weight::NORMAL, 1.2))
                .color(fg.alpha(0.75)),
        );
    }

    chip
}

/// Left list pane of the Secrets Vault (frozen seam).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = *tok(cx);
    let dark = cx.system_dark();
    let sv = &s.viewers.secrets;
    let now = now_ms() as i64;
    let filter = active_filter(s);
    let win_w = cx.window_width();
    let is_narrow = win_w < MOBILE_BREAKPOINT;
    let pane_w = if win_w >= 1024.0 { 320.0 } else { 300.0 };

    // Top header: key store pill + Add secret CTA
    let key_store_pill = row()
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(3.0)
        .min_w(0.0)
        .radius(radius::FULL)
        .fill(t.success_bg)
        .border(1.0, t.success_border.alpha(0.35))
        .child(icons::lock(12.0, t.success))
        .child(
            text(key_store_label(sv.list.key_store.as_deref()))
                .font(sans(11.0, weight::MEDIUM, 1.2))
                .color(t.success)
                .truncate(),
        );

    let add_secret_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::plus(13.0, t.primary_foreground),
            text: "Add secret".to_owned(),
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
            .key("vault/list/add-secret")
            .a11y_label("Add secret"),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.viewers.secrets.add_secret.open = true;
        s.viewers.secrets.add_secret.editing_key = None;
        s.viewers.secrets.add_secret.error = None;
    });

    let top_header = row()
        .key("vault/list/header")
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(12.0)
        .py(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(key_store_pill)
        .child(add_secret_btn);

    // Search box
    let search_input = text_input(&sv.list.query_edit, sans(12.5, weight::NORMAL, 1.3))
        .key(SEARCH_INPUT_KEY)
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .h(28.0)
        .align_y(Align::Center)
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .placeholder("Search secrets, notes, connections…", t.fg_tertiary)
        .label("Search vault")
        .on_edit(|s: &mut State| &mut s.viewers.secrets.list.query_edit)
        .on_input_change(|s: &mut State, tx: &mut Tx| on_search_change(s, tx));

    let mut search_bar = row()
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(radius::MD)
        .fill(t.background.alpha(0.75))
        .border(1.0, t.border_subtle)
        .child(icons::search(14.0, t.fg_tertiary))
        .child(search_input);

    if !sv.query.is_empty() {
        search_bar = search_bar.child(
            el().key("vault/list/search-clear")
                .role("button")
                .label("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(4.0)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(t.layer_2)
                .on_press(|s: &mut State, tx: &mut Tx| clear_search(s, tx))
                .child(icons::x(13.0, t.fg_tertiary)),
        );
    }

    let search_wrap = el()
        .key("vault/list/search-wrap")
        .w_full()
        .px(12.0)
        .pt(10.0)
        .pb(8.0)
        .child(search_bar);

    // Filter chips strip
    let show_expiring = has_expiry_data(&sv.items);
    let expiring_count = sv
        .items
        .iter()
        .filter(|item| secret_health(item, now).is_some())
        .count();
    let recent_count = sv
        .items
        .iter()
        .filter(|item| is_recently_changed(&item.updated, now))
        .count();

    let mut chips = row()
        .key("vault/list/chips")
        .w_full()
        .px(12.0)
        .pb(8.0)
        .gap(6.0)
        .items_center()
        .scroll_x()
        .scroll_x_wheel(true)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(filter_chip(
            "vault/chip/all".to_owned(),
            "All".to_owned(),
            None,
            None,
            false,
            matches!(filter, VaultFilter::All),
            &t,
            VaultFilter::All,
        ))
        .child(filter_chip(
            "vault/chip/local".to_owned(),
            "Local".to_owned(),
            Some(sv.items.len()),
            None,
            false,
            matches!(filter, VaultFilter::Local),
            &t,
            VaultFilter::Local,
        ))
        .child(filter_chip(
            "vault/chip/kind/login".to_owned(),
            "Login".to_owned(),
            None,
            None,
            false,
            matches!(&filter, VaultFilter::Kind(k) if k == "login"),
            &t,
            VaultFilter::Kind("login".to_owned()),
        ))
        .child(filter_chip(
            "vault/chip/kind/api_key".to_owned(),
            "API Key".to_owned(),
            None,
            None,
            false,
            matches!(&filter, VaultFilter::Kind(k) if k == "api_key"),
            &t,
            VaultFilter::Kind("api_key".to_owned()),
        ))
        .child(filter_chip(
            "vault/chip/kind/env".to_owned(),
            "Env".to_owned(),
            None,
            None,
            false,
            matches!(&filter, VaultFilter::Kind(k) if k == "env"),
            &t,
            VaultFilter::Kind("env".to_owned()),
        ))
        .child(filter_chip(
            "vault/chip/kind/note".to_owned(),
            "Note".to_owned(),
            None,
            None,
            false,
            matches!(&filter, VaultFilter::Kind(k) if k == "note"),
            &t,
            VaultFilter::Kind("note".to_owned()),
        ));

    for c in &sv.connections {
        let active = matches!(&filter, VaultFilter::Conn(name) if name == &c.conn);
        let icon_color = if active { t.background } else { t.fg_secondary };
        let ic = if c.backend == "aws" {
            icons::cloud(12.0, icon_color)
        } else {
            icons::key_round(12.0, icon_color)
        };
        chips = chips.child(filter_chip(
            format!("vault/chip/conn/{}", c.conn),
            c.conn.clone(),
            None,
            Some(ic),
            true,
            active,
            &t,
            VaultFilter::Conn(c.conn.clone()),
        ));
    }

    if show_expiring {
        chips = chips.child(filter_chip(
            "vault/chip/expiring".to_owned(),
            "Expiring".to_owned(),
            Some(expiring_count),
            None,
            false,
            matches!(filter, VaultFilter::Expiring),
            &t,
            VaultFilter::Expiring,
        ));
    }

    chips = chips.child(filter_chip(
        "vault/chip/recent".to_owned(),
        "Recently changed".to_owned(),
        Some(recent_count),
        None,
        false,
        matches!(filter, VaultFilter::Recent),
        &t,
        VaultFilter::Recent,
    ));

    // Main list body: loading / error / virtualized rows
    let body = if sv.loading && !sv.loaded && sv.items.is_empty() && sv.connections.is_empty() {
        col()
            .key("vault/list/loading")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .gap(8.0)
            .padding(24.0)
            .child(icons::loader_2(18.0, t.fg_tertiary))
            .child(
                text("Loading vault…")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
    } else if let Some(err) = sv
        .error
        .as_deref()
        .filter(|_| sv.items.is_empty() && sv.connections.is_empty())
    {
        col()
            .key("vault/list/error")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .center()
            .gap(10.0)
            .padding(24.0)
            .child(icons::alert_triangle(18.0, t.danger))
            .child(
                text(format!("Could not load vault: {err}"))
                    .font(text_xs(weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            )
            .child(
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: icons::refresh_cw(12.0, t.foreground),
                        text: "Retry".to_owned(),
                    },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key("vault/list/retry"),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    super::vault_view::reload_all(s);
                }),
            )
    } else {
        let rows = Rc::new(build_flat_rows(s, now));
        let row_count = rows.len();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        row_count.hash(&mut hasher);
        for r in rows.iter() {
            r.key().hash(&mut hasher);
        }
        sv.selected_key.hash(&mut hasher);
        sv.selected_connection.hash(&mut hasher);
        let version = hasher.finish();

        let rows_for_key = rows.clone();
        let rows_for_build = rows;

        col()
            .key("vault/list/scroll")
            .grow(1.0)
            .min_h(0.0)
            .w_full()
            .min_w(0.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("vault/list/vrows")
                    .w_full()
                    .min_w(0.0)
                    .px(8.0)
                    .py(8.0)
                    .gap(2.0)
                    .growth(rune::GrowthSpec::default())
                    .virtual_rows::<State>(
                        row_count,
                        SECRET_ROW_HEIGHT,
                        move |_st: &State, idx: usize| {
                            rows_for_key
                                .get(idx)
                                .map(|r| Cow::Owned(r.key()))
                                .unwrap_or(Cow::Borrowed("vault/row/missing"))
                        },
                        move |_st: &State, idx: usize| {
                            rows_for_build
                                .get(idx)
                                .map(|r| render_flat_row(r, &t, dark, now))
                                .unwrap_or_else(|| el().h(1.0))
                        },
                    )
                    .virtual_rows_version(version)
                    .virtual_overscan(0.15, 0.15),
            )
    };

    let mut aside = col()
        .key("vault/list-pane")
        .label("Vault items")
        .h_full()
        .min_h(0.0)
        .fill(t.layer_1.alpha(0.55));

    if is_narrow {
        aside = aside.w_full();
    } else {
        aside = aside
            .w(pane_w)
            .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle);
    }

    aside
        .child(top_header)
        .child(search_wrap)
        .child(chips)
        .child(body)
}
