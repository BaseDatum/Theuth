//! Add external secret connection modal (`Bitwarden` / `AWS Secrets Manager`), multi-stage
//! save -> login -> unlock flow, and shared UI state for the `secrets-vault-conn` lane.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/AddConnection.tsx`.
//!
//! Owned by lane `secrets-vault-conn`.

use std::collections::BTreeMap;

use rune::{Cursor, Cx, El, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{DialogProps, dialog_description, dialog_header, dialog_title, dialog_with};
use crate::ui::input::{InputProps, input_with};
use crate::ui::select::{SelectOption, SelectProps, select_with};
use crate::wire::methods;
use crate::wire::types::{
    AwsProfiles, BwLogin, BwServer, ConnConfig, ConnStatus, ExternalSettings, SecretUxSettings,
    UnlockRequestView, VaultStatus,
};

use super::labels::{status_detail, status_label};
use super::unlock_card::{
    SSO_HINT, init_login_card, reset_login_state, segmented_toggle, upsert_conn_info,
    view_conn_unlock, view_login_card,
};

/// AWS regions matching `AWS_REGIONS` in `AddConnection.tsx`.
pub const AWS_REGIONS: &[&str] = &[
    "us-east-1",
    "us-east-2",
    "us-west-1",
    "us-west-2",
    "eu-west-1",
    "eu-west-2",
    "eu-west-3",
    "eu-central-1",
    "eu-central-2",
    "eu-north-1",
    "eu-south-1",
    "eu-south-2",
    "ap-southeast-1",
    "ap-southeast-2",
    "ap-southeast-3",
    "ap-southeast-4",
    "ap-northeast-1",
    "ap-northeast-2",
    "ap-northeast-3",
    "ap-south-1",
    "ap-south-2",
    "ap-east-1",
    "ca-central-1",
    "ca-west-1",
    "sa-east-1",
    "me-central-1",
    "me-south-1",
    "af-south-1",
    "il-central-1",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddBackend {
    #[default]
    Bw,
    Aws,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AddStage {
    #[default]
    Form,
    Login {
        conn: String,
        email: String,
        method: BwLogin,
        org_identifier: String,
    },
    Unlock {
        conn: String,
        account: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PasswordFormMode {
    #[default]
    Add,
    Change,
}

#[derive(Default)]
pub struct PasswordFormState {
    pub current_edit: TextEdit,
    pub pw_edit: TextEdit,
    pub confirm_edit: TextEdit,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SsoPhase {
    #[default]
    Idle,
    Opening,
    Waiting {
        state: String,
        authorize_url: String,
        redirect_port: u16,
    },
    Completing,
    NeedTwoFactor {
        state: String,
        code: String,
        providers: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveConnAction {
    Login {
        conn: String,
        email: String,
    },
    Unlock {
        conn: String,
        account: String,
    },
}

#[derive(Default)]
pub struct RemoteVaultSlot {
    pub status: Option<VaultStatus>,
    pub loading: bool,
    pub error: Option<String>,
    pub unsupported: bool,
    pub pw_open: bool,
    pub add_peer_id: String,
    pub adding_peer: bool,
    pub removing_method: Option<String>,
    pub confirm_seal: bool,
    pub sealing: bool,
}

#[derive(Default)]
pub struct UxNumEdits {
    pub reveal_timeout: TextEdit,
    pub clipboard_clear: TextEdit,
    pub card_ttl: TextEdit,
    pub batch_idle: TextEdit,
    pub batch_max: TextEdit,
}

#[derive(Default)]
pub struct ConnNumEdits {
    pub delete_recovery_days: TextEdit,
    pub lock_after_idle_mins: TextEdit,
}

/// Consolidated UI & `TextEdit` state for all 8 modules owned by lane `secrets-vault-conn`.
pub struct ConnLaneState {
    // AddConnection form state
    pub stage: AddStage,
    pub backend: AddBackend,
    pub name_edit: TextEdit,
    pub aws_profiles: Option<AwsProfiles>,
    pub aws_profiles_loading: bool,
    pub aws_profile: String,
    pub aws_region: String,
    pub aws_kms_edit: TextEdit,
    pub aws_prefix_edit: TextEdit,
    pub bw_server: BwServer,
    pub bw_base_url_edit: TextEdit,
    pub bw_advanced: bool,
    pub bw_api_url_edit: TextEdit,
    pub bw_identity_url_edit: TextEdit,
    pub bw_web_vault_url_edit: TextEdit,
    pub bw_email_edit: TextEdit,
    pub bw_login: BwLogin,
    pub bw_org_id_edit: TextEdit,
    pub probing: bool,
    pub probe_result: Option<ConnStatus>,
    pub probed_for: Option<String>,

    // PasswordForm state
    pub password_form: PasswordFormState,

    // Vault & connection unlock / login state
    pub vault_unlock_edit: TextEdit,
    pub vault_unlock_engine: Option<String>,
    pub vault_unlock_name: String,
    pub conn_unlock_edits: BTreeMap<String, TextEdit>,
    pub conn_unlock_busy: BTreeMap<String, bool>,
    pub conn_unlock_err: BTreeMap<String, String>,
    pub login_method: BwLogin,
    pub login_client_id_edit: TextEdit,
    pub login_client_secret_edit: TextEdit,
    pub login_email_edit: TextEdit,
    pub login_pw_edit: TextEdit,
    pub login_org_id_edit: TextEdit,
    pub login_two_factor_providers: Vec<String>,
    pub login_two_factor_provider: String,
    pub login_two_factor_code_edit: TextEdit,
    pub login_need_new_device_otp: bool,
    pub login_otp_edit: TextEdit,
    pub login_sso_phase: SsoPhase,
    pub login_sso_callback_edit: TextEdit,
    pub login_busy: bool,
    pub login_error: Option<String>,
    pub active_conn_action: Option<ActiveConnAction>,

    // Unseal & unlock request polling state
    pub unseal_poll_armed: bool,
    pub unseal_last_req_poll_s: f64,
    pub unseal_last_status_poll_s: f64,
    pub unseal_inflight_reqs: bool,
    pub unseal_inflight_status: bool,
    pub unseal_answered: BTreeMap<String, bool>,
    pub unseal_always: BTreeMap<String, bool>,
    pub unseal_busy: BTreeMap<String, bool>,
    pub unseal_error: BTreeMap<String, String>,
    pub unlock_requests: Vec<UnlockRequestView>,
    pub unlock_req_answered: BTreeMap<String, bool>,
    pub unlock_req_inflight: bool,

    // VaultSettings state
    pub remote_vault_statuses: BTreeMap<String, RemoteVaultSlot>,
    pub local_pw_open: bool,
    pub local_add_peer_id: String,
    pub local_adding_peer: bool,
    pub local_removing_method: Option<String>,
    pub local_confirm_seal: bool,
    pub local_sealing: bool,
    pub local_unsupported: bool,
    pub devices_loaded: bool,
    pub devices_loading: bool,
    pub devices_error: Option<String>,
    pub devices_busy_node: Option<String>,
    pub devices_confirm_forget: Option<String>,

    // ConnSettings & SettingsTab state
    pub ux_settings: Option<SecretUxSettings>,
    pub ux_loaded: bool,
    pub ux_loading: bool,
    pub ux_error: Option<String>,
    pub ux_busy: Option<String>,
    pub ux_num_edits: UxNumEdits,
    pub ext_settings: Option<ExternalSettings>,
    pub ext_loaded: bool,
    pub ext_loading: bool,
    pub ext_error: Option<String>,
    pub ext_busy: bool,
    pub conn_num_edits: BTreeMap<String, ConnNumEdits>,
    pub conn_busy_key: Option<String>,
    pub conn_error: BTreeMap<String, String>,
    pub conn_probing: BTreeMap<String, bool>,
    pub conn_confirm_remove: Option<String>,
    pub conn_removing: Option<String>,
    pub settings_initial_load_started: bool,
}

impl Default for ConnLaneState {
    fn default() -> Self {
        Self {
            stage: AddStage::Form,
            backend: AddBackend::Bw,
            name_edit: TextEdit::default(),
            aws_profiles: None,
            aws_profiles_loading: false,
            aws_profile: String::new(),
            aws_region: "us-east-1".to_owned(),
            aws_kms_edit: TextEdit::default(),
            aws_prefix_edit: TextEdit::default(),
            bw_server: BwServer::Us,
            bw_base_url_edit: TextEdit::default(),
            bw_advanced: false,
            bw_api_url_edit: TextEdit::default(),
            bw_identity_url_edit: TextEdit::default(),
            bw_web_vault_url_edit: TextEdit::default(),
            bw_email_edit: TextEdit::default(),
            bw_login: BwLogin::ApiKey,
            bw_org_id_edit: TextEdit::default(),
            probing: false,
            probe_result: None,
            probed_for: None,
            password_form: PasswordFormState::default(),
            vault_unlock_edit: TextEdit::default(),
            vault_unlock_engine: None,
            vault_unlock_name: String::new(),
            conn_unlock_edits: BTreeMap::new(),
            conn_unlock_busy: BTreeMap::new(),
            conn_unlock_err: BTreeMap::new(),
            login_method: BwLogin::ApiKey,
            login_client_id_edit: TextEdit::default(),
            login_client_secret_edit: TextEdit::default(),
            login_email_edit: TextEdit::default(),
            login_pw_edit: TextEdit::default(),
            login_org_id_edit: TextEdit::default(),
            login_two_factor_providers: Vec::new(),
            login_two_factor_provider: String::new(),
            login_two_factor_code_edit: TextEdit::default(),
            login_need_new_device_otp: false,
            login_otp_edit: TextEdit::default(),
            login_sso_phase: SsoPhase::Idle,
            login_sso_callback_edit: TextEdit::default(),
            login_busy: false,
            login_error: None,
            active_conn_action: None,
            unseal_poll_armed: false,
            unseal_last_req_poll_s: 0.0,
            unseal_last_status_poll_s: 0.0,
            unseal_inflight_reqs: false,
            unseal_inflight_status: false,
            unseal_answered: BTreeMap::new(),
            unseal_always: BTreeMap::new(),
            unseal_busy: BTreeMap::new(),
            unseal_error: BTreeMap::new(),
            unlock_requests: Vec::new(),
            unlock_req_answered: BTreeMap::new(),
            unlock_req_inflight: false,
            remote_vault_statuses: BTreeMap::new(),
            local_pw_open: false,
            local_add_peer_id: String::new(),
            local_adding_peer: false,
            local_removing_method: None,
            local_confirm_seal: false,
            local_sealing: false,
            local_unsupported: false,
            devices_loaded: false,
            devices_loading: false,
            devices_error: None,
            devices_busy_node: None,
            devices_confirm_forget: None,
            ux_settings: None,
            ux_loaded: false,
            ux_loading: false,
            ux_error: None,
            ux_busy: None,
            ux_num_edits: UxNumEdits::default(),
            ext_settings: None,
            ext_loaded: false,
            ext_loading: false,
            ext_error: None,
            ext_busy: false,
            conn_num_edits: BTreeMap::new(),
            conn_busy_key: None,
            conn_error: BTreeMap::new(),
            conn_probing: BTreeMap::new(),
            conn_confirm_remove: None,
            conn_removing: None,
            settings_initial_load_started: false,
        }
    }
}

/// Frozen seam struct mounted as `SecretsVaultState::add_conn`.
#[derive(Default)]
pub struct AddConnectionState {
    pub open: bool,
    pub provider: String,
    pub label: String,
    pub server_url: String,
    pub email: String,
    pub password: String,
    pub busy: bool,
    pub error: Option<String>,
    /// Lane-internal UI state and `TextEdit` models.
    pub ui: ConnLaneState,
}

/// Validate a connection name (`^[a-z0-9-]{1,32}$`).
pub fn is_valid_conn_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Open the Add Connection dialog with a fresh form state.
pub fn open_modal(s: &mut State) {
    let ac = &mut s.viewers.secrets.add_conn;
    ac.open = true;
    ac.provider = "bw".to_owned();
    ac.label.clear();
    ac.server_url.clear();
    ac.email.clear();
    ac.password.clear();
    ac.busy = false;
    ac.error = None;

    let ui = &mut ac.ui;
    ui.stage = AddStage::Form;
    ui.backend = AddBackend::Bw;
    ui.name_edit.clear();
    ui.aws_profile.clear();
    if ui.aws_region.is_empty() {
        ui.aws_region = "us-east-1".to_owned();
    }
    ui.aws_kms_edit.clear();
    ui.aws_prefix_edit.clear();
    ui.bw_server = BwServer::Us;
    ui.bw_base_url_edit.clear();
    ui.bw_advanced = false;
    ui.bw_api_url_edit.clear();
    ui.bw_identity_url_edit.clear();
    ui.bw_web_vault_url_edit.clear();
    ui.bw_email_edit.clear();
    ui.bw_login = BwLogin::ApiKey;
    ui.bw_org_id_edit.clear();
    ui.probing = false;
    ui.probe_result = None;
    ui.probed_for = None;
    reset_login_state(s);
}

/// Close the Add Connection dialog and clear transient credentials.
pub fn close_modal(s: &mut State) {
    reset_login_state(s);
    let ac = &mut s.viewers.secrets.add_conn;
    ac.open = false;
    ac.busy = false;
    ac.error = None;
    ac.password.clear();
    ac.ui.stage = AddStage::Form;
    ac.ui.probing = false;
    ac.ui.probe_result = None;
}

/// Load AWS SDK profiles for the AWS backend selector.
pub fn load_aws_profiles(s: &mut State) {
    if s.viewers.secrets.add_conn.ui.aws_profiles_loading
        || s.viewers.secrets.add_conn.ui.aws_profiles.is_some()
    {
        return;
    }
    s.viewers.secrets.add_conn.ui.aws_profiles_loading = true;
    s.rpc
        .call::<methods::ListAwsProfiles>((), |s, res, tx| {
            s.viewers.secrets.add_conn.ui.aws_profiles_loading = false;
            if let Ok(profiles) = res {
                s.viewers.secrets.add_conn.ui.aws_profiles = Some(profiles);
                tx.instant();
            }
        });
}

fn non_empty_trimmed(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn build_conn_config(s: &State) -> Option<ConnConfig> {
    let ui = &s.viewers.secrets.add_conn.ui;
    match ui.backend {
        AddBackend::Aws => {
            let region = if ui.aws_region.trim().is_empty() {
                "us-east-1".to_owned()
            } else {
                ui.aws_region.trim().to_owned()
            };
            Some(ConnConfig::Aws {
                profile: non_empty_trimmed(&ui.aws_profile),
                region,
                kms_key_id: non_empty_trimmed(&ui.aws_kms_edit.text),
                prefix: non_empty_trimmed(&ui.aws_prefix_edit.text),
            })
        }
        AddBackend::Bw => {
            let email = ui.bw_email_edit.text.trim().to_owned();
            if email.is_empty() {
                return None;
            }
            let base_url = if ui.bw_server == BwServer::SelfHosted {
                let u = ui.bw_base_url_edit.text.trim().to_owned();
                if !u.starts_with("https://") {
                    return None;
                }
                Some(u)
            } else {
                None
            };
            Some(ConnConfig::Bw {
                server: ui.bw_server,
                base_url,
                api_url: if ui.bw_server == BwServer::SelfHosted {
                    non_empty_trimmed(&ui.bw_api_url_edit.text)
                } else {
                    None
                },
                identity_url: if ui.bw_server == BwServer::SelfHosted {
                    non_empty_trimmed(&ui.bw_identity_url_edit.text)
                } else {
                    None
                },
                web_vault_url: if ui.bw_server == BwServer::SelfHosted {
                    non_empty_trimmed(&ui.bw_web_vault_url_edit.text)
                } else {
                    None
                },
                email,
                login: Some(ui.bw_login),
                org_identifier: if ui.bw_login == BwLogin::Sso {
                    non_empty_trimmed(&ui.bw_org_id_edit.text)
                } else {
                    None
                },
            })
        }
    }
}

/// Frozen seam signature: returns `Some(El)` modal dialog when `add_conn.open` is true, else `None`.
pub fn view(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if !s.viewers.secrets.add_conn.open {
        return None;
    }

    let content = view_inline(s, cx);
    Some(dialog_with(
        cx,
        "secrets/add-conn-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(512.0)
            .title_key("secrets/add-conn/title")
            .description_key("secrets/add-conn/desc")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                close_modal(s);
            }),
    ))
}

/// Renders the multi-stage Add Connection body (`Form` -> `Login` -> `Unlock`).
pub fn view_inline(s: &State, cx: &mut Cx<State>) -> El {
    let ac = &s.viewers.secrets.add_conn;
    match &ac.ui.stage {
        AddStage::Form => view_form_stage(s, cx),
        AddStage::Login { conn, email, .. } => col()
            .w_full()
            .gap(sp(3.0))
            .child(dialog_header(vec![
                dialog_title(
                    cx,
                    Some("secrets/add-conn/title"),
                    format!("Connect {conn}"),
                ),
                dialog_description(
                    cx,
                    Some("secrets/add-conn/desc"),
                    "Sign in to finish setting up this Bitwarden connection.",
                ),
            ]))
            .child(view_login_card(s, cx, conn, email, true)),
        AddStage::Unlock { conn, account } => col()
            .w_full()
            .gap(sp(3.0))
            .child(dialog_header(vec![
                dialog_title(
                    cx,
                    Some("secrets/add-conn/title"),
                    format!("Unlock {conn}"),
                ),
                dialog_description(
                    cx,
                    Some("secrets/add-conn/desc"),
                    "Enter the master password to unlock this Bitwarden vault.",
                ),
            ]))
            .child(view_conn_unlock(s, cx, conn, account, None, true)),
    }
}

fn view_form_stage(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let ac = &s.viewers.secrets.add_conn;
    let ui = &ac.ui;
    let busy = ac.busy || ui.probing;

    let name_raw = ui.name_edit.text.trim();
    let duplicate = !name_raw.is_empty()
        && s.viewers
            .secrets
            .connections
            .iter()
            .any(|c| c.conn == name_raw);
    let name_err = if name_raw.is_empty() {
        None
    } else if !is_valid_conn_name(name_raw) {
        Some("Lowercase letters, digits, hyphens (1–32).".to_owned())
    } else if duplicate {
        Some(format!("A connection named \"{name_raw}\" already exists."))
    } else {
        None
    };

    let url_err = if ui.backend == AddBackend::Bw
        && ui.bw_server == BwServer::SelfHosted
        && !ui.bw_base_url_edit.text.trim().is_empty()
        && !ui.bw_base_url_edit.text.trim().starts_with("https://")
    {
        Some("Self-hosted Bitwarden requires https://.")
    } else {
        None
    };

    let cfg_ready = build_conn_config(s).is_some();
    let can_probe = !busy && cfg_ready && url_err.is_none();
    let can_save = !busy && is_valid_conn_name(name_raw) && !duplicate && cfg_ready && url_err.is_none();

    let backend_str = match ui.backend {
        AddBackend::Bw => "bw",
        AddBackend::Aws => "aws",
    };

    let mut form = col()
        .key("secrets/add-conn/form")
        .w_full()
        .gap(sp(3.5))
        .child(dialog_header(vec![
            dialog_title(cx, Some("secrets/add-conn/title"), "Add connection"),
            dialog_description(
                cx,
                Some("secrets/add-conn/desc"),
                "Connect an external secret manager to read and write secrets on demand.",
            ),
        ]))
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Provider")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(segmented_toggle(
                    cx,
                    "secrets/add-conn/backend",
                    &[("bw", "Bitwarden"), ("aws", "AWS Secrets Manager")],
                    backend_str,
                    busy,
                    |s: &mut State, v: &str, tx: &mut Tx| {
                        let ac = &mut s.viewers.secrets.add_conn;
                        ac.provider = v.to_owned();
                        ac.error = None;
                        ac.ui.probe_result = None;
                        ac.ui.probed_for = None;
                        if v == "aws" {
                            ac.ui.backend = AddBackend::Aws;
                            load_aws_profiles(s);
                        } else {
                            ac.ui.backend = AddBackend::Bw;
                        }
                        tx.instant();
                    },
                )),
        );

    // Connection name
    let mut name_block = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Connection name")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(
            input_with(
                cx,
                "secrets/add-conn/name",
                &ui.name_edit,
                InputProps::default()
                    .placeholder(if ui.backend == AddBackend::Aws {
                        "prod"
                    } else {
                        "personal"
                    })
                    .disabled(busy)
                    .invalid(name_err.is_some())
                    .autofocus(true),
            )
            .on_edit(|s: &mut State| &mut s.viewers.secrets.add_conn.ui.name_edit)
            .on_input_change(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_conn.label =
                    s.viewers.secrets.add_conn.ui.name_edit.text.clone();
                s.viewers.secrets.add_conn.error = None;
            }),
        );
    if let Some(ref err_text) = name_err {
        name_block = name_block.child(
            text(err_text.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }
    form = form.child(name_block);

    match ui.backend {
        AddBackend::Aws => {
            form = form.child(view_aws_fields(s, cx, busy));
        }
        AddBackend::Bw => {
            form = form.child(view_bw_fields(s, cx, busy, url_err));
        }
    }

    if let Some(status) = &ui.probe_result {
        let lbl = status_label(status);
        let detail = status_detail(status);
        let msg = match detail {
            Some(d) if !d.is_empty() => format!("Test: {lbl} · {d}"),
            _ => format!("Test: {lbl}"),
        };
        let (bg, bdr, fg) = match status {
            ConnStatus::Ready => (t.success_bg, t.success_border, t.success),
            ConnStatus::Locked | ConnStatus::LoggedOut => (t.info_bg, t.info_border, t.info),
            ConnStatus::Expired { .. } => (t.warning_bg, t.warning_border, t.warning),
            ConnStatus::Error { .. } | ConnStatus::Unsupported { .. } => {
                (t.danger_bg, t.danger_border, t.danger)
            }
        };
        form = form.child(
            row()
                .w_full()
                .items_center()
                .gap(sp(2.0))
                .px(sp(3.0))
                .py(sp(2.0))
                .radius(t.radius_md)
                .fill(bg)
                .border(1.0, bdr)
                .child(
                    text(msg)
                        .font(text_xs(weight::MEDIUM))
                        .color(fg)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if let Some(err) = &ac.error {
        form = form.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    // Actions footer: Test, Save, Cancel
    form.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(sp(2.0))
            .pt(sp(1.0))
            .child(
                button_with(
                    cx,
                    if ui.probing { "Testing…" } else { "Test" },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                        .key("secrets/add-conn/test")
                        .disabled(!can_probe),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    run_probe(s, false, tx);
                }),
            )
            .child(
                row()
                    .items_center()
                    .gap(sp(2.0))
                    .child(
                        button_with(
                            cx,
                            "Cancel",
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                                .key("secrets/add-conn/cancel")
                                .disabled(ac.busy),
                        )
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            close_modal(s);
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            if ac.busy { "Saving…" } else { "Save" },
                            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                                .key("secrets/add-conn/save")
                                .disabled(!can_save),
                        )
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            submit_add_connection(s, tx);
                        }),
                    ),
            ),
    )
}

fn view_aws_fields(s: &State, cx: &mut Cx<State>, busy: bool) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;

    let mut profile_opts = vec![SelectOption::new("", "(default chain)")];
    if let Some(profs) = &ui.aws_profiles {
        for p in &profs.profiles {
            profile_opts.push(SelectOption::new(p.clone(), p.clone()));
        }
    }

    let region_opts: Vec<SelectOption> = AWS_REGIONS
        .iter()
        .map(|r| SelectOption::new(*r, *r))
        .collect();

    col()
        .w_full()
        .gap(sp(3.0))
        .child(
            row()
                .w_full()
                .gap(sp(3.0))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("AWS profile")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(select_with(
                            s,
                            cx,
                            "secrets/add-conn/aws-profile",
                            Some(ui.aws_profile.as_str()),
                            profile_opts.into_iter().map(Into::into).collect(),
                            SelectProps::default()
                                .width(200.0)
                                .disabled(busy)
                                .placeholder("(default chain)"),
                            |s: &mut State, val: String, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.aws_profile = val;
                                s.viewers.secrets.add_conn.ui.probe_result = None;
                            },
                        )),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text("Region")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .child(select_with(
                            s,
                            cx,
                            "secrets/add-conn/aws-region",
                            Some(ui.aws_region.as_str()),
                            region_opts.into_iter().map(Into::into).collect(),
                            SelectProps::default()
                                .width(200.0)
                                .max_popup_height(260.0)
                                .disabled(busy)
                                .placeholder("us-east-1"),
                            |s: &mut State, val: String, _tx: &mut Tx| {
                                s.viewers.secrets.add_conn.ui.aws_region = val;
                                s.viewers.secrets.add_conn.ui.probe_result = None;
                            },
                        )),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("KMS key (optional)")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/add-conn/aws-kms",
                        &ui.aws_kms_edit,
                        InputProps::default()
                            .placeholder("alias/app or key ARN")
                            .disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_conn.ui.aws_kms_edit),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Name prefix (optional)")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/add-conn/aws-prefix",
                        &ui.aws_prefix_edit,
                        InputProps::default().placeholder("app/").disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_conn.ui.aws_prefix_edit),
                ),
        )
        .child(
            text("Uses the AWS credential chain from ~/.aws and your environment. No AWS keys are stored in theuth.")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        )
}

fn view_bw_fields(s: &State, cx: &mut Cx<State>, busy: bool, url_err: Option<&str>) -> El {
    let t = tok(cx);
    let ui = &s.viewers.secrets.add_conn.ui;

    let server_str = match ui.bw_server {
        BwServer::Us => "us",
        BwServer::Eu => "eu",
        BwServer::SelfHosted => "self_hosted",
    };
    let login_str = match ui.bw_login {
        BwLogin::ApiKey => "api_key",
        BwLogin::Password => "password",
        BwLogin::Sso => "sso",
    };

    let mut bw = col()
        .w_full()
        .gap(sp(3.0))
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Server")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(segmented_toggle(
                    cx,
                    "secrets/add-conn/bw-server",
                    &[
                        ("us", "US cloud"),
                        ("eu", "EU cloud"),
                        ("self_hosted", "Self-hosted"),
                    ],
                    server_str,
                    busy,
                    |s: &mut State, v: &str, _tx: &mut Tx| {
                        let ui = &mut s.viewers.secrets.add_conn.ui;
                        ui.bw_server = match v {
                            "eu" => BwServer::Eu,
                            "self_hosted" => BwServer::SelfHosted,
                            _ => BwServer::Us,
                        };
                        ui.probe_result = None;
                        ui.probed_for = None;
                    },
                )),
        );

    if ui.bw_server == BwServer::SelfHosted {
        let mut sh = col()
            .w_full()
            .gap(sp(2.0))
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text("Server URL")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(
                        input_with(
                            cx,
                            "secrets/add-conn/bw-base-url",
                            &ui.bw_base_url_edit,
                            InputProps::default()
                                .placeholder("https://vault.example.org")
                                .disabled(busy)
                                .invalid(url_err.is_some()),
                        )
                        .on_edit(|s: &mut State| {
                            &mut s.viewers.secrets.add_conn.ui.bw_base_url_edit
                        })
                        .on_input_change(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.secrets.add_conn.server_url =
                                s.viewers.secrets.add_conn.ui.bw_base_url_edit.text.clone();
                            s.viewers.secrets.add_conn.ui.probe_result = None;
                            s.viewers.secrets.add_conn.ui.probed_for = None;
                        }),
                    )
                    .child(
                        text("Private CAs trusted by the macOS Keychain are accepted.")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .w_full()
                            .wrap(),
                    ),
            );

        if let Some(err_text) = url_err {
            sh = sh.child(
                text(err_text.to_owned())
                    .font(text_xs(weight::NORMAL))
                    .color(t.danger)
                    .w_full()
                    .wrap(),
            );
        }

        // Collapsible Advanced URLs disclosure
        let adv_open = ui.bw_advanced;
        let adv_toggle = row()
            .key("secrets/add-conn/bw-advanced-toggle")
            .role("button")
            .w_fit()
            .items_center()
            .gap(4.0)
            .py(2.0)
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .unselectable()
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_conn.ui.bw_advanced =
                    !s.viewers.secrets.add_conn.ui.bw_advanced;
            })
            .child(if adv_open {
                icons::chevron_down(14.0, t.fg_secondary)
            } else {
                icons::chevron_right(14.0, t.fg_secondary)
            })
            .child(
                text("Advanced URLs")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            );
        sh = sh.child(adv_toggle);

        if adv_open {
            sh = sh.child(
                col()
                    .w_full()
                    .gap(sp(2.0))
                    .pl(sp(3.0))
                    .border_sides([0.0, 0.0, 0.0, 1.0], t.border_subtle)
                    .child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("API URL (optional)")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                input_with(
                                    cx,
                                    "secrets/add-conn/bw-api-url",
                                    &ui.bw_api_url_edit,
                                    InputProps::default()
                                        .placeholder("https://vault.example.org/api")
                                        .disabled(busy),
                                )
                                .on_edit(|s: &mut State| {
                                    &mut s.viewers.secrets.add_conn.ui.bw_api_url_edit
                                }),
                            ),
                    )
                    .child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("Identity URL (optional)")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                input_with(
                                    cx,
                                    "secrets/add-conn/bw-identity-url",
                                    &ui.bw_identity_url_edit,
                                    InputProps::default()
                                        .placeholder("https://vault.example.org/identity")
                                        .disabled(busy),
                                )
                                .on_edit(|s: &mut State| {
                                    &mut s.viewers.secrets.add_conn.ui.bw_identity_url_edit
                                }),
                            ),
                    )
                    .child(
                        col()
                            .w_full()
                            .gap(4.0)
                            .child(
                                text("Web vault URL (optional)")
                                    .font(text_xs(weight::MEDIUM))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                input_with(
                                    cx,
                                    "secrets/add-conn/bw-web-url",
                                    &ui.bw_web_vault_url_edit,
                                    InputProps::default()
                                        .placeholder("https://vault.example.org")
                                        .disabled(busy),
                                )
                                .on_edit(|s: &mut State| {
                                    &mut s.viewers.secrets.add_conn.ui.bw_web_vault_url_edit
                                }),
                            ),
                    ),
            );
        }

        bw = bw.child(sh);
    }

    // Account email (runs quiet prelogin probe on focus lost)
    bw = bw
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Account email")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(
                    input_with(
                        cx,
                        "secrets/add-conn/bw-email",
                        &ui.bw_email_edit,
                        InputProps::default()
                            .placeholder("me@example.com")
                            .disabled(busy),
                    )
                    .on_edit(|s: &mut State| &mut s.viewers.secrets.add_conn.ui.bw_email_edit)
                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.email =
                            s.viewers.secrets.add_conn.ui.bw_email_edit.text.clone();
                        s.viewers.secrets.add_conn.ui.probe_result = None;
                    })
                    .on_focus_lost(|s: &mut State, tx: &mut Tx| {
                        let em = s.viewers.secrets.add_conn.ui.bw_email_edit.text.trim().to_owned();
                        if em.contains('@')
                            && s.viewers.secrets.add_conn.ui.probed_for.as_deref()
                                != Some(em.as_str())
                        {
                            run_probe(s, true, tx);
                        }
                    }),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Login method")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(segmented_toggle(
                    cx,
                    "secrets/add-conn/bw-login",
                    &[
                        ("api_key", "API key (recommended)"),
                        ("password", "Password"),
                        ("sso", "Log in with SSO"),
                    ],
                    login_str,
                    busy,
                    |s: &mut State, v: &str, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.ui.bw_login = match v {
                            "password" => BwLogin::Password,
                            "sso" => BwLogin::Sso,
                            _ => BwLogin::ApiKey,
                        };
                    },
                )),
        );

    if ui.bw_login == BwLogin::Sso {
        bw = bw
            .child(
                text(SSO_HINT)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            )
            .child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        text("Organisation SSO identifier (optional)")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(
                        input_with(
                            cx,
                            "secrets/add-conn/bw-org-id",
                            &ui.bw_org_id_edit,
                            InputProps::default().placeholder("acme").disabled(busy),
                        )
                        .on_edit(|s: &mut State| {
                            &mut s.viewers.secrets.add_conn.ui.bw_org_id_edit
                        }),
                    ),
            );
    }

    bw
}

fn run_probe(s: &mut State, quiet_email_blur: bool, tx: &mut Tx) {
    if s.viewers.secrets.add_conn.ui.probing {
        return;
    }
    let Some(cfg) = build_conn_config(s) else {
        return;
    };
    let name = {
        let raw = s.viewers.secrets.add_conn.ui.name_edit.text.trim();
        if raw.is_empty() {
            "probe".to_owned()
        } else {
            raw.to_owned()
        }
    };
    if quiet_email_blur {
        let em = s
            .viewers
            .secrets
            .add_conn
            .ui
            .bw_email_edit
            .text
            .trim()
            .to_owned();
        s.viewers.secrets.add_conn.ui.probed_for = Some(em);
    }
    s.viewers.secrets.add_conn.ui.probing = true;
    s.viewers.secrets.add_conn.error = None;

    s.rpc
        .call::<methods::ProbeSecretConnection>((name, cfg), move |s, res, tx| {
            s.viewers.secrets.add_conn.ui.probing = false;
            match res {
                Ok(status) => {
                    s.viewers.secrets.add_conn.ui.probe_result = Some(status);
                }
                Err(err) => {
                    if !quiet_email_blur {
                        s.viewers.secrets.add_conn.error = Some(err.message);
                    }
                }
            }
            tx.instant();
        });
    tx.instant();
}

fn submit_add_connection(s: &mut State, tx: &mut Tx) {
    if s.viewers.secrets.add_conn.busy {
        return;
    }
    let name = s
        .viewers
        .secrets
        .add_conn
        .ui
        .name_edit
        .text
        .trim()
        .to_owned();
    if !is_valid_conn_name(&name) {
        s.viewers.secrets.add_conn.error =
            Some("Lowercase letters, digits, hyphens (1–32).".to_owned());
        return;
    }
    let Some(cfg) = build_conn_config(s) else {
        return;
    };
    let is_bw = s.viewers.secrets.add_conn.ui.backend == AddBackend::Bw;
    let email = s
        .viewers
        .secrets
        .add_conn
        .ui
        .bw_email_edit
        .text
        .trim()
        .to_owned();
    let method = s.viewers.secrets.add_conn.ui.bw_login;
    let org_id = s
        .viewers
        .secrets
        .add_conn
        .ui
        .bw_org_id_edit
        .text
        .trim()
        .to_owned();

    s.viewers.secrets.add_conn.busy = true;
    s.viewers.secrets.add_conn.error = None;

    let name_cb = name.clone();
    s.rpc
        .call::<methods::AddSecretConnection>((name, cfg), move |s, res, tx| {
            s.viewers.secrets.add_conn.busy = false;
            match res {
                Ok(info) => {
                    upsert_conn_info(s, info);
                    super::conn_settings::sync_conn_num_edits(
                        s,
                        &s.viewers.secrets.connections.clone(),
                    );
                    if is_bw {
                        init_login_card(s, &email, method, &org_id);
                        s.viewers.secrets.add_conn.ui.stage = AddStage::Login {
                            conn: name_cb,
                            email,
                            method,
                            org_identifier: org_id,
                        };
                    } else {
                        close_modal(s);
                        push_notice(
                            s,
                            NoticeItem {
                                id: String::new(),
                                kind: NoticeKind::Done,
                                text: format!("Added {name_cb}"),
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
                    s.viewers.secrets.add_conn.error = Some(err.message);
                    tx.instant();
                }
            }
        });
    tx.instant();
}
