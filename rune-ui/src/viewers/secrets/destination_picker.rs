//! Vault destination picker (Local Vault vs connected External vaults) and full external
//! destination configuration panel.
//!
//! Ported from `crates/desktop/ui/src/components/library/secrets/DestinationPicker.tsx`.
//!
//! Owned by lane `secrets-vault-detail`.

#![allow(dead_code)]

use std::collections::BTreeMap;

use rune::{Align, Cursor, Cx, El, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::input::{InputProps, input_with};
use crate::ui::select::{SelectEntry, SelectOption, SelectProps, SelectSize, select_with};
use crate::ui::switch::{SwitchProps, SwitchSize, switch_with};
use crate::wire::methods;
use crate::wire::types::{AwsFormat, BwKind, ConnInfo, ConnStatus, DestinationView, ExtEntry, ListQuery};

/// Bitwarden field slot options (`DestinationPicker.tsx:BW_FIELD_SLOTS`).
const BW_FIELD_SLOTS: [(&str, &str); 6] = [
    ("password", "password"),
    ("username", "username"),
    ("totp", "totp"),
    ("notes", "notes"),
    ("uri", "uri"),
    ("field:", "custom field"),
];

/// Interactive draft state for external destination configuration (`DestinationPicker.tsx`),
/// stored inside `AddSecretModalState` so Rune's `on_edit` closures bind directly to `State`.
#[derive(Default)]
pub struct DestinationDraft {
    /// Selected connection name (`None` = Local Vault).
    pub connection: Option<String>,
    /// Backend tag (`"aws"` | `"bw"`).
    pub backend: String,
    /// Connection summary line (`work-admin · eu-west-1` | `me@… · vault.bitwarden.eu`).
    pub summary: String,
    /// Connection status snapshot.
    pub status: Option<ConnStatus>,
    /// `false` = Create new, `true` = Replace existing.
    pub replace_mode: bool,
    /// Selected existing entry ref when `replace_mode` is true.
    pub replace_ref: Option<String>,
    /// Live search input for existing entries in replace mode.
    pub search_edit: TextEdit,
    /// Fetched entries matching `search_edit` from `methods::ListExternalSecrets`.
    pub entries: Vec<ExtEntry>,
    /// Whether an entry search is currently in-flight.
    pub searching: bool,
    /// Last search error message (if any).
    pub search_error: Option<String>,
    /// Secret / item name input (AWS name or Bitwarden item name).
    pub name_edit: TextEdit,
    /// AWS KMS key id (optional).
    pub kms_edit: TextEdit,
    /// AWS format (`AwsFormat::String` = Plain, `AwsFormat::Json` = JSON).
    pub aws_format: Option<AwsFormat>,
    /// Bitwarden item kind (`BwKind::Login` | `BwKind::SecureNote`).
    pub bw_item: Option<BwKind>,
    /// Bitwarden organisation name or id.
    pub org_edit: TextEdit,
    /// Bitwarden collection (when org is set) or folder (personal).
    pub collection_edit: TextEdit,
    /// Bitwarden folder name.
    pub folder_edit: TextEdit,
    /// Bitwarden login URI.
    pub uri_edit: TextEdit,
    /// Bitwarden per-field mapping (`field_name` -> `"password"` | `"username"` | `"totp"` |
    /// `"notes"` | `"uri"` | `"field:<custom>"`).
    pub field_slots: BTreeMap<String, String>,
    /// Custom field-name text edits for fields mapped to `"field:<name>"`.
    pub custom_field_edits: BTreeMap<String, TextEdit>,
    /// Whether to also keep a local copy (`DestinationView::keep_local`).
    pub keep_local: bool,
}

impl DestinationDraft {
    /// Reset back to Local Vault and clear all draft inputs.
    pub fn reset_local(&mut self) {
        self.connection = None;
        self.backend.clear();
        self.summary.clear();
        self.status = None;
        self.replace_mode = false;
        self.replace_ref = None;
        self.search_edit.replace_text("");
        self.entries.clear();
        self.searching = false;
        self.search_error = None;
        self.name_edit.replace_text("");
        self.kms_edit.replace_text("");
        self.aws_format = None;
        self.bw_item = None;
        self.org_edit.replace_text("");
        self.collection_edit.replace_text("");
        self.folder_edit.replace_text("");
        self.uri_edit.replace_text("");
        self.field_slots.clear();
        self.custom_field_edits.clear();
        self.keep_local = false;
    }

    /// Initialize the draft for a chosen external connection.
    pub fn select_connection(
        &mut self,
        conn: &ConnInfo,
        default_name: &str,
        field_names: &[String],
    ) {
        let changing = self.connection.as_deref() != Some(conn.conn.as_str());
        self.connection = Some(conn.conn.clone());
        self.backend = conn.backend.clone();
        self.summary = conn.summary.clone();
        self.status = Some(conn.status.clone());
        if changing {
            self.replace_mode = false;
            self.replace_ref = None;
            self.search_edit.replace_text("");
            self.entries.clear();
            self.searching = false;
            self.search_error = None;
            if self.name_edit.text.trim().is_empty() && !default_name.trim().is_empty() {
                self.name_edit.replace_text(default_name.trim());
            }
            if conn.backend == "aws" {
                self.aws_format = Some(if field_names.len() > 1 {
                    AwsFormat::Json
                } else {
                    AwsFormat::String
                });
                self.bw_item = None;
            } else {
                self.bw_item = Some(BwKind::Login);
                self.aws_format = None;
            }
        }
        for fname in field_names {
            if !fname.is_empty() && !self.field_slots.contains_key(fname) {
                let default_slot = default_bw_slot_for(fname);
                self.field_slots.insert(fname.clone(), default_slot);
            }
        }
    }

    /// Convert the current draft into a wire [`DestinationView`] when an external connection is
    /// selected.
    pub fn to_destination_view(&self) -> Option<DestinationView> {
        let conn = self.connection.as_ref()?;
        let is_aws = self.backend == "aws";
        let fields = if !is_aws && !self.field_slots.is_empty() {
            let mut map = BTreeMap::new();
            for (k, v) in &self.field_slots {
                if v.starts_with("field:") {
                    let custom = self
                        .custom_field_edits
                        .get(k)
                        .map(|e| e.text.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| v.strip_prefix("field:").unwrap_or(k));
                    map.insert(k.clone(), format!("field:{custom}"));
                } else {
                    map.insert(k.clone(), v.clone());
                }
            }
            Some(map)
        } else {
            None
        };

        let org = non_empty_trimmed(&self.org_edit.text);
        let collection = if org.is_some() {
            non_empty_trimmed(&self.collection_edit.text)
        } else {
            None
        };
        let folder = if org.is_none() {
            non_empty_trimmed(&self.folder_edit.text)
        } else {
            None
        };

        Some(DestinationView {
            backend: self.backend.clone(),
            collection,
            connection: conn.clone(),
            current_rev: None,
            fields,
            folder,
            format: if is_aws {
                Some(self.aws_format.unwrap_or(AwsFormat::String))
            } else {
                None
            },
            item: if !is_aws {
                Some(self.bw_item.unwrap_or(BwKind::Login))
            } else {
                None
            },
            keep_local: self.keep_local,
            kms_key_id: if is_aws {
                non_empty_trimmed(&self.kms_edit.text)
            } else {
                None
            },
            name: self.name_edit.text.trim().to_owned(),
            org,
            replace: if self.replace_mode {
                self.replace_ref.clone()
            } else {
                None
            },
            status: self.status.clone().unwrap_or(ConnStatus::Ready),
            summary: self.summary.clone(),
            uri: if !is_aws {
                non_empty_trimmed(&self.uri_edit.text)
            } else {
                None
            },
        })
    }
}

/// Pure formatting helper matching `DestinationPicker.tsx:destinationLine`.
pub fn destination_line(d: &DestinationView) -> String {
    let verb = if d.replace.is_some() {
        "Replaces"
    } else {
        "Saves to"
    };
    let mut parts: Vec<&str> = Vec::new();
    let backend_label = if d.backend == "aws" {
        "AWS"
    } else {
        "Bitwarden"
    };
    parts.push(backend_label);
    if !d.connection.is_empty() {
        parts.push(d.connection.as_str());
    }
    if let Some(org) = d.org.as_deref().filter(|s| !s.is_empty()) {
        parts.push(org);
    }
    if let Some(col) = d.collection.as_deref().filter(|s| !s.is_empty()) {
        parts.push(col);
    }
    if let Some(folder) = d.folder.as_deref().filter(|s| !s.is_empty()) {
        parts.push(folder);
    }
    if !d.name.is_empty() {
        parts.push(d.name.as_str());
    }
    let place = parts.join(" · ");
    let suffix = if d.keep_local {
        " (and a local copy)"
    } else {
        ""
    };
    format!("{verb} {place}{suffix}")
}

/// Frozen seam signature (`destination_picker::view`).
///
/// Renders the Local Vault vs connected External vaults selector and, when an external
/// connection is selected, expands the full `DestinationPicker.tsx` configuration form.
pub fn view(s: &State, cx: &mut Cx<State>, selected: Option<&str>) -> El {
    let t = tok(cx);
    let conns = &s.viewers.secrets.connections;
    let disabled = s.viewers.secrets.add_secret.saving;

    let mut container = col()
        .key("secrets/dest-picker")
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    // Header label
    container = container.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(8.0)
            .child(
                text("Destination")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text(if selected.is_none() {
                    "Encrypted locally".to_owned()
                } else {
                    s.viewers
                        .secrets
                        .add_secret
                        .dest_draft
                        .to_destination_view()
                        .map(|d| destination_line(&d))
                        .unwrap_or_else(|| "External manager".to_owned())
                })
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
            ),
    );

    // Destination chips row: Local Vault + each connected external vault.
    let mut chips = row().w_full().flex_wrap().items_center().gap(6.0);

    let local_active = selected.is_none();
    chips = chips.child(dest_chip(
        t,
        "secrets/dest-picker/local",
        icons::lock(12.0, if local_active { t.fg_primary } else { t.fg_tertiary }),
        "Local Vault",
        None,
        local_active,
        disabled,
        |s: &mut State, _tx: &mut Tx| {
            s.viewers.secrets.add_secret.destination = None;
            s.viewers.secrets.add_secret.dest_draft.reset_local();
        },
    ));

    for conn in conns {
        let is_active = selected == Some(conn.conn.as_str());
        let is_aws = conn.backend == "aws";
        let icon = if is_aws {
            icons::cloud(
                12.0,
                if is_active {
                    t.fg_primary
                } else {
                    t.fg_tertiary
                },
            )
        } else {
            icons::shield(
                12.0,
                if is_active {
                    t.fg_primary
                } else {
                    t.fg_tertiary
                },
            )
        };
        let status_dot = match &conn.status {
            ConnStatus::Ready => Some(t.success),
            ConnStatus::Locked | ConnStatus::Expired { .. } => Some(t.share_amber),
            ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => Some(t.danger),
            ConnStatus::LoggedOut => Some(t.fg_tertiary),
        };
        let conn_clone = conn.clone();
        chips = chips.child(dest_chip(
            t,
            &format!("secrets/dest-picker/conn/{}", conn.conn),
            icon,
            &conn.conn,
            status_dot,
            is_active,
            disabled,
            move |s: &mut State, _tx: &mut Tx| {
                let default_name = if !s.viewers.secrets.add_secret.name_edit.text.trim().is_empty()
                {
                    s.viewers.secrets.add_secret.name_edit.text.clone()
                } else {
                    s.viewers.secrets.add_secret.name.clone()
                };
                let field_names: Vec<String> = s
                    .viewers
                    .secrets
                    .add_secret
                    .fields
                    .iter()
                    .map(|(k, _, _)| k.clone())
                    .filter(|k| !k.is_empty())
                    .collect();
                s.viewers.secrets.add_secret.destination = Some(conn_clone.conn.clone());
                s.viewers
                    .secrets
                    .add_secret
                    .dest_draft
                    .select_connection(&conn_clone, &default_name, &field_names);
            },
        ));
    }

    container = container.child(chips);

    // When an external connection is selected, show the full `DestinationPicker.tsx` form.
    if let Some(sel_conn_name) = selected {
        if let Some(conn) = conns.iter().find(|c| c.conn == sel_conn_name) {
            container = container.child(external_destination_panel(s, cx, conn, disabled));
        } else {
            container = container.child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .px(10.0)
                    .py(8.0)
                    .radius(radius::SM)
                    .fill(t.bg_page)
                    .border(1.0, t.border)
                    .child(icons::alert_triangle(13.0, t.share_amber).shrink_by(0.0))
                    .child(
                        text(format!("Connection \"{sel_conn_name}\" is not connected."))
                            .font(text_px(11.0, 15.0, weight::NORMAL))
                            .color(t.fg_secondary),
                    ),
            );
        }
    }

    container
}

#[allow(clippy::too_many_arguments)]
fn dest_chip(
    t: &Tok,
    key: &str,
    icon: El,
    label: &str,
    status_dot: Option<rune::Color>,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut chip = row()
        .key(key.to_owned())
        .items_center()
        .gap(6.0)
        .h(28.0)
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

    if let Some(dot_color) = status_dot {
        chip = chip.child(
            el().size(6.0, 6.0)
                .radius(radius::FULL)
                .fill(dot_color)
                .shrink_by(0.0),
        );
    }

    if disabled {
        chip.disabled(true).opacity(0.55)
    } else {
        chip.hover(t.layer_2.alpha(0.6))
            .press_on_return()
            .on_press(on_press)
    }
}

/// Full 1:1 port of `DestinationPicker.tsx` external destination options panel.
fn external_destination_panel(
    s: &State,
    cx: &mut Cx<State>,
    conn: &ConnInfo,
    disabled: bool,
) -> El {
    let t = tok(cx);
    let draft = &s.viewers.secrets.add_secret.dest_draft;
    let is_aws = conn.backend == "aws";
    let field_names: Vec<String> = s
        .viewers
        .secrets
        .add_secret
        .fields
        .iter()
        .map(|(k, _, _)| k.clone())
        .filter(|k| !k.is_empty())
        .collect();

    let mut panel = col()
        .key(format!("secrets/dest-picker/panel/{}", conn.conn))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.bg_page)
        .border(1.0, t.border);

    // Connection status note if not ready.
    if !matches!(conn.status, ConnStatus::Ready) {
        let msg = match &conn.status {
            ConnStatus::Locked => "This connection is locked — unlock it before storing remotely.",
            ConnStatus::LoggedOut => "This connection is signed out — sign in under Connections.",
            ConnStatus::Expired { .. } => "Credentials expired — refresh before storing remotely.",
            ConnStatus::Error { detail } => detail.as_str(),
            ConnStatus::Unsupported { detail } => detail.as_str(),
            ConnStatus::Ready => "",
        };
        panel = panel.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .child(icons::alert_triangle(12.0, t.warning).shrink_by(0.0))
                .child(
                    text(msg.to_owned())
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.warning)
                        .wrap(),
                ),
        );
    }

    // Create new / Replace existing segmented toggle (`DestinationPicker.tsx` lines 42-58).
    let conn_name_search = conn.conn.clone();
    let create_btn = seg_btn(
        t,
        "secrets/dest-picker/mode-create",
        "Create new",
        !draft.replace_mode,
        disabled,
        |s: &mut State, _tx: &mut Tx| {
            let d = &mut s.viewers.secrets.add_secret.dest_draft;
            d.replace_mode = false;
            d.replace_ref = None;
        },
    );
    let replace_btn = seg_btn(
        t,
        "secrets/dest-picker/mode-replace",
        "Replace existing",
        draft.replace_mode,
        disabled,
        move |s: &mut State, _tx: &mut Tx| {
            let d = &mut s.viewers.secrets.add_secret.dest_draft;
            d.replace_mode = true;
            if d.replace_ref.is_none() {
                d.replace_ref = d.entries.first().map(|e| e.r#ref.clone());
            }
            let query = d.search_edit.text.clone();
            fetch_replace_entries(s, conn_name_search.clone(), query);
        },
    );

    panel = panel.child(
        row()
            .items_center()
            .gap(6.0)
            .child(create_btn)
            .child(replace_btn),
    );

    if draft.replace_mode {
        // Replace existing: live search input + entry select (`DestinationPicker.tsx` lines 60-76).
        let conn_for_query = conn.conn.clone();
        let search_input = input_with(
            cx,
            "secrets/dest-picker/replace-search",
            &draft.search_edit,
            InputProps::default()
                .placeholder("Search entries…")
                .disabled(disabled),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.search_edit)
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let q = s
                .viewers
                .secrets
                .add_secret
                .dest_draft
                .search_edit
                .text
                .clone();
            fetch_replace_entries(s, conn_for_query.clone(), q);
        });

        let mut options: Vec<SelectEntry> = vec![SelectEntry::Option(SelectOption::new(
            "",
            if draft.searching {
                "Searching…".to_owned()
            } else if draft.entries.is_empty() {
                "No entries found".to_owned()
            } else {
                "Pick an entry…".to_owned()
            },
        ))];
        for entry in &draft.entries {
            let label = if entry.location.is_empty() {
                entry.name.clone()
            } else {
                format!("{} · {}", entry.name, entry.location)
            };
            options.push(SelectEntry::Option(SelectOption::new(
                entry.r#ref.clone(),
                label,
            )));
        }

        let entry_select = select_with(
            s,
            cx,
            "secrets/dest-picker/replace-select",
            draft.replace_ref.as_deref(),
            options,
            SelectProps::default()
                .size(SelectSize::Sm)
                .placeholder("Pick an entry…")
                .disabled(disabled)
                .min_popup_width(240.0),
            |s: &mut State, val: String, _tx: &mut Tx| {
                let d = &mut s.viewers.secrets.add_secret.dest_draft;
                if val.is_empty() {
                    d.replace_ref = None;
                } else {
                    if let Some(entry) = d.entries.iter().find(|e| e.r#ref == val) {
                        d.name_edit.replace_text(&entry.name);
                    }
                    d.replace_ref = Some(val);
                }
            },
        );

        let mut replace_col = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(search_input)
            .child(entry_select);

        if let Some(err) = &draft.search_error {
            replace_col = replace_col.child(
                text(err.clone())
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            );
        }

        panel = panel.child(replace_col);
    } else if is_aws {
        // AWS create fields (`DestinationPicker.tsx` lines 78-96):
        // Name input + KMS key input + Plain/JSON format toggle (when multi-field).
        let name_input = input_with(
            cx,
            "secrets/dest-picker/aws-name",
            &draft.name_edit,
            InputProps::default()
                .placeholder("AWS secret name (e.g. app/prod/token)")
                .disabled(disabled),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.name_edit);

        let kms_input = input_with(
            cx,
            "secrets/dest-picker/aws-kms",
            &draft.kms_edit,
            InputProps::default()
                .placeholder("KMS key ID (optional)")
                .disabled(disabled),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.kms_edit);

        let mut aws_col = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(name_input)
            .child(kms_input);

        if field_names.len() > 1 {
            let is_json = matches!(draft.aws_format, Some(AwsFormat::Json));
            aws_col = aws_col.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text("Format")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    )
                    .child(seg_btn(
                        t,
                        "secrets/dest-picker/aws-fmt-string",
                        "Plain",
                        !is_json,
                        disabled,
                        |s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.add_secret.dest_draft.aws_format =
                                Some(AwsFormat::String);
                        },
                    ))
                    .child(seg_btn(
                        t,
                        "secrets/dest-picker/aws-fmt-json",
                        "JSON",
                        is_json,
                        disabled,
                        |s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.add_secret.dest_draft.aws_format =
                                Some(AwsFormat::Json);
                        },
                    )),
            );
        }

        panel = panel.child(aws_col);
    } else {
        // Bitwarden create fields (`DestinationPicker.tsx` lines 97-112):
        // Name, Org, Collection/Folder, Item kind (Login / Secure note), URI, per-field mapping.
        let name_input = input_with(
            cx,
            "secrets/dest-picker/bw-name",
            &draft.name_edit,
            InputProps::default()
                .placeholder("Bitwarden item name")
                .disabled(disabled),
        )
        .h(30.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.name_edit);

        let has_org = !draft.org_edit.text.trim().is_empty();
        let org_input = input_with(
            cx,
            "secrets/dest-picker/bw-org",
            &draft.org_edit,
            InputProps::default()
                .placeholder("Organisation (blank = personal)")
                .disabled(disabled),
        )
        .h(30.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.org_edit);

        let place_input = if has_org {
            input_with(
                cx,
                "secrets/dest-picker/bw-collection",
                &draft.collection_edit,
                InputProps::default()
                    .placeholder("Collection")
                    .disabled(disabled),
            )
            .h(30.0)
            .grow(1.0)
            .min_w(0.0)
            .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.collection_edit)
        } else {
            input_with(
                cx,
                "secrets/dest-picker/bw-folder",
                &draft.folder_edit,
                InputProps::default()
                    .placeholder("Folder")
                    .disabled(disabled),
            )
            .h(30.0)
            .grow(1.0)
            .min_w(0.0)
            .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.folder_edit)
        };

        let bw_item_val = match draft.bw_item.unwrap_or(BwKind::Login) {
            BwKind::Login => "login",
            BwKind::SecureNote => "secure_note",
        };
        let kind_select = select_with(
            s,
            cx,
            "secrets/dest-picker/bw-kind",
            Some(bw_item_val),
            vec![
                SelectEntry::Option(SelectOption::new("login", "Login")),
                SelectEntry::Option(SelectOption::new("secure_note", "Secure note")),
            ],
            SelectProps::default()
                .size(SelectSize::Sm)
                .disabled(disabled)
                .width(126.0),
            |s: &mut State, val: String, _tx: &mut Tx| {
                s.viewers.secrets.add_secret.dest_draft.bw_item = Some(if val == "secure_note" {
                    BwKind::SecureNote
                } else {
                    BwKind::Login
                });
            },
        );

        let uri_input = input_with(
            cx,
            "secrets/dest-picker/bw-uri",
            &draft.uri_edit,
            InputProps::default()
                .placeholder("URI (optional)")
                .disabled(disabled),
        )
        .h(30.0)
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.viewers.secrets.add_secret.dest_draft.uri_edit);

        let mut bw_col = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(name_input)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .child(org_input)
                    .child(place_input),
            )
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(kind_select)
                    .child(uri_input),
            );

        // Per-field Bitwarden slot mapping (`DestinationPicker.tsx:BwFields`).
        if !field_names.is_empty() {
            let mut map_col = col().w_full().min_w(0.0).gap(4.0).pt(2.0);
            for fname in &field_names {
                let raw_slot = draft
                    .field_slots
                    .get(fname)
                    .cloned()
                    .unwrap_or_else(|| default_bw_slot_for(fname));
                let is_custom = raw_slot.starts_with("field:");
                let select_val = if is_custom {
                    "field:"
                } else {
                    raw_slot.as_str()
                };

                let slot_entries: Vec<SelectEntry> = BW_FIELD_SLOTS
                    .iter()
                    .map(|(v, lbl)| SelectEntry::Option(SelectOption::new(*v, *lbl)))
                    .collect();

                let fn_sel = fname.clone();
                let slot_sel = select_with(
                    s,
                    cx,
                    format!("secrets/dest-picker/bw-field/{fname}"),
                    Some(select_val),
                    slot_entries,
                    SelectProps::default()
                        .size(SelectSize::Sm)
                        .disabled(disabled)
                        .width(126.0),
                    move |s: &mut State, val: String, _tx: &mut Tx| {
                        let d = &mut s.viewers.secrets.add_secret.dest_draft;
                        if val == "field:" {
                            d.field_slots
                                .insert(fn_sel.clone(), format!("field:{fn_sel}"));
                            d.custom_field_edits
                                .entry(fn_sel.clone())
                                .or_insert_with(|| TextEdit::new(&fn_sel));
                        } else {
                            d.field_slots.insert(fn_sel.clone(), val);
                        }
                    },
                );

                let mut frow = row()
                    .key(format!("secrets/dest-picker/bw-field-row/{fname}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(
                        text(fname.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_secondary)
                            .truncate()
                            .w(110.0)
                            .shrink_by(0.0),
                    )
                    .child(slot_sel);

                if is_custom {
                    let custom_fallback = TextEdit::new(
                        raw_slot.strip_prefix("field:").unwrap_or(fname.as_str()),
                    );
                    let custom_ref = draft
                        .custom_field_edits
                        .get(fname)
                        .unwrap_or(&custom_fallback);
                    let fn_edit = fname.clone();
                    let custom_input = input_with(
                        cx,
                        format!("secrets/dest-picker/bw-custom/{fname}"),
                        custom_ref,
                        InputProps::default()
                            .placeholder("Custom field name")
                            .disabled(disabled),
                    )
                    .h(28.0)
                    .grow(1.0)
                    .min_w(0.0)
                    .on_edit(move |s: &mut State| {
                        s.viewers
                            .secrets
                            .add_secret
                            .dest_draft
                            .custom_field_edits
                            .entry(fn_edit.clone())
                            .or_default()
                    });
                    frow = frow.child(custom_input);
                }

                map_col = map_col.child(frow);
            }
            bw_col = bw_col.child(map_col);
        }

        panel = panel.child(bw_col);
    }

    // `Also keep a local copy` switch (`DestinationPicker.tsx` lines 113-118).
    let keep_local_switch = switch_with(
        cx,
        "secrets/dest-picker/keep-local",
        draft.keep_local,
        SwitchProps::default()
            .size(SwitchSize::Sm)
            .disabled(disabled)
            .a11y_label("Also keep a local copy"),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        let cur = s.viewers.secrets.add_secret.dest_draft.keep_local;
        s.viewers.secrets.add_secret.dest_draft.keep_local = !cur;
    });

    panel = panel.child(
        row()
            .w_full()
            .items_center()
            .gap(8.0)
            .pt(2.0)
            .child(keep_local_switch)
            .child(
                text("Also keep a local copy")
                    .font(text_px(11.5, 16.0, weight::NORMAL))
                    .color(t.fg_secondary),
            ),
    );

    panel
}

fn seg_btn(
    t: &Tok,
    key: &str,
    label: &str,
    active: bool,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut b = row()
        .key(key.to_owned())
        .items_center()
        .justify_center()
        .h(24.0)
        .px(8.0)
        .radius(radius::SM)
        .fill(if active { t.layer_2 } else { rune::Color::TRANSPARENT })
        .border(1.0, if active { t.border } else { t.border_subtle })
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text(label.to_owned())
                .font(text_px(11.0, 14.0, if active { weight::MEDIUM } else { weight::NORMAL }))
                .color(if active {
                    t.fg_primary
                } else {
                    t.fg_tertiary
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

fn fetch_replace_entries(s: &mut State, conn: String, query: String) {
    s.viewers.secrets.add_secret.dest_draft.searching = true;
    s.viewers.secrets.add_secret.dest_draft.search_error = None;
    let list_q = ListQuery {
        cursor: None,
        deleted: None,
        query: non_empty_trimmed(&query),
    };
    s.rpc.call::<methods::ListExternalSecrets>(
        (conn, list_q),
        move |s, res, _tx| {
            let d = &mut s.viewers.secrets.add_secret.dest_draft;
            d.searching = false;
            match res {
                Ok(page) => {
                    d.entries = page.entries;
                    d.search_error = None;
                }
                Err(err) => {
                    d.search_error = Some(err.message);
                }
            }
        },
    );
}

fn default_bw_slot_for(field_name: &str) -> String {
    let lower = field_name.to_ascii_lowercase();
    if lower.contains("user") || lower.contains("email") || lower.contains("login") {
        "username".to_owned()
    } else if lower.contains("totp") || lower.contains("otp") || lower.contains("2fa") {
        "totp".to_owned()
    } else if lower.contains("url") || lower.contains("uri") || lower.contains("host") {
        "uri".to_owned()
    } else if lower.contains("note") {
        "notes".to_owned()
    } else {
        "password".to_owned()
    }
}

fn non_empty_trimmed(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}
