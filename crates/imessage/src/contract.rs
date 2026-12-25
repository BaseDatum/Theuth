//! Shared types, vault secret names, transport/host traits, and user-facing strings
//! for the built-in iMessage channel (design 258).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------------------------
// Frozen constants: channel identity, vault keys, tools, and literal strings.

/// Built-in channel name (`message_user via=imessage`, config section `imessage:`).
pub const CHANNEL_NAME: &str = "imessage";

/// Vault secret keys (native built-in namespace `imessage.*`).
pub const SECRET_PREFIX: &str = "imessage.";
/// Vault secret holding the Apple ID email.
pub const SECRET_APPLE_ID: &str = "imessage.apple_id";
/// Ephemeral vault secret holding the Apple ID password during sign-in/2FA only.
pub const SECRET_PASSWORD: &str = "imessage.password";
/// Ephemeral vault secret holding the 6-digit trusted-device 2FA code during submission only.
pub const SECRET_TWOFA: &str = "imessage.twofa";
/// Encrypted JSON map of sensitive `imsg` runtime state files stored in the vault.
pub const SECRET_STATE_BUNDLE: &str = "imessage.state.bundle";

/// Agent tool names registered by the built-in iMessage plugin.
pub const TOOL_STATUS: &str = "imessage_status";
/// Agent tool name for starting Apple ID sign-in via native masked `SecretRequestCard`.
pub const TOOL_SIGN_IN: &str = "imessage_sign_in";
/// Agent tool name for setting the owner handle.
pub const TOOL_OWNER_SET: &str = "imessage_owner_set";
/// Agent tool name for adding an allowed sender handle.
pub const TOOL_ALLOW: &str = "imessage_allow";
/// Agent tool name for removing an allowed sender handle.
pub const TOOL_REMOVE_ALLOWED: &str = "imessage_remove_allowed";

/// Maximum plain-text chunk length per outbound iMessage (characters).
pub const MAX_CHUNK_CHARS: usize = 4000;

/// Exact user-facing literal strings.
pub mod strings {
    /// Native masked vault card title for Apple ID sign-in.
    pub const SIGN_IN_CARD_TITLE: &str = "Sign in to iMessage (Apple ID)";
    /// Native masked vault card title for 6-digit 2FA verification.
    pub const TWOFA_CARD_TITLE: &str = "iMessage two-factor verification";
    /// Hint shown when Apple returns activation block `6005` or `6009`.
    pub const APPLE_BLOCKED_HINT: &str = "Apple blocked iMessage activation (6005/6009). Stop retrying and request reinstatement at https://apple.co/IMFT-mac";
    /// Reply sent to `/new`.
    pub const CMD_NEW_REPLY: &str = "Started a new session.";
    /// Reply sent to `/help`.
    pub const CMD_HELP_REPLY: &str =
        "Commands: /new (fresh session), /status (channel status), /help (this list)";
    /// Neutral reply sent when a non-owner sends `/status`.
    pub const CMD_STATUS_OWNER_ONLY: &str = "Status is only available to the owner.";
    /// Prefix for secret request notices forwarded to bound chats.
    pub const SECRET_NOTICE_PREFIX: &str = "theuth asks for secret";
    /// Suffix reminding the user never to enter secrets in chat.
    pub const SECRET_NOTICE_SUFFIX: &str =
        "Enter it in the desktop app or TUI; it will not be read from this chat.";
    /// Suffix for tool approval notices forwarded to bound chats.
    pub const APPROVAL_NOTICE_SUFFIX: &str = "Approve or deny it in the desktop app or TUI.";
    /// Error returned when fallback delivery has no owner configured.
    pub const ERR_NO_OWNER: &str = "imessage: no owner configured";
    /// Error returned when delivery is attempted while disconnected.
    pub const ERR_NOT_CONNECTED: &str = "imessage: not connected";
    /// Validation error for malformed email/phone handles.
    pub const ERR_INVALID_HANDLE: &str = "invalid iMessage handle (expected email like alice@example.com or phone like +15551234567)";
    /// Error returned when adding the owner to the allowed list.
    pub const ERR_OWNER_IS_ALREADY_OWNER: &str = "handle is already the owner";
    /// Error returned when removing a handle not in the allowed list.
    pub const ERR_HANDLE_NOT_ALLOWED: &str = "handle is not in the allowed list";
}

// ---------------------------------------------------------------------------------------------
// Shared configuration, state, and status types.

fn default_enabled() -> bool {
    true
}

/// `[imessage]` config section (`config.yaml` and `<data_dir>/imessage/config.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IMessageConfig {
    /// The daemon starts the channel when enabled.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Owner iMessage handle (`mailto:...` or `tel:+...`), empty when unset.
    #[serde(default)]
    pub owner: String,
    /// Additional allowed handles (all normalized `mailto:` / `tel:`).
    #[serde(default)]
    pub allowed: Vec<String>,
    /// Active registered iMessage handle for this device (`mailto:...` or `tel:+...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_handle: Option<String>,
    /// Optional local BAA signer command (e.g. path to `baa-signer` binary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baa_signer_cmd: Option<String>,
    /// Optional remote BAA signer HTTP(S) URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baa_signer_url: Option<String>,
    /// Test/demo-only switch selecting the in-memory `MockTransport` instead of Apple APNs.
    #[serde(default)]
    pub mock: bool,
}

impl Default for IMessageConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            owner: String::new(),
            allowed: Vec::new(),
            self_handle: None,
            baa_signer_cmd: None,
            baa_signer_url: None,
            mock: false,
        }
    }
}

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Partial overlay deserialized from the `[imessage]` section of `config.yaml`.
///
/// Uses presence-aware fields (`Option<Option<T>>`) so an omitted key preserves the
/// persisted `config.json` value, whereas a key that is present in `config.yaml` —
/// even when empty (`owner: ""`, `allowed: []`) or null (`baa_signer_cmd: ~`) —
/// authoritatively overwrites or clears the persisted value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct IMessageConfigPatch {
    /// Explicit `enabled` flag when present in `config.yaml`.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Explicit `owner` value (`Some(None)` / `Some(Some(""))` clears owner).
    #[serde(default, deserialize_with = "deserialize_some")]
    pub owner: Option<Option<String>>,
    /// Explicit `allowed` list (`Some(None)` / `Some(Some([]))` clears allowlist).
    #[serde(default, deserialize_with = "deserialize_some")]
    pub allowed: Option<Option<Vec<String>>>,
    /// Explicit `self_handle` (`Some(None)` / `Some(Some(""))` clears self handle).
    #[serde(default, deserialize_with = "deserialize_some")]
    pub self_handle: Option<Option<String>>,
    /// Explicit `baa_signer_cmd` (`Some(None)` / `Some(Some(""))` clears signer cmd).
    #[serde(default, deserialize_with = "deserialize_some")]
    pub baa_signer_cmd: Option<Option<String>>,
    /// Explicit `baa_signer_url` (`Some(None)` / `Some(Some(""))` clears signer URL).
    #[serde(default, deserialize_with = "deserialize_some")]
    pub baa_signer_url: Option<Option<String>>,
    /// Explicit `mock` flag when present in `config.yaml`.
    #[serde(default)]
    pub mock: Option<bool>,
}

impl IMessageConfigPatch {
    /// Convert a materialized [`IMessageConfig`] into an authoritative overlay patch.
    ///
    /// Treats `owner`, `allowed`, `baa_signer_cmd`, `baa_signer_url`, `enabled`, and `mock`
    /// as authoritative (including empty/`None`), while only overriding `self_handle` when set.
    #[must_use]
    pub fn from_config(cfg: &IMessageConfig) -> Self {
        Self {
            enabled: Some(cfg.enabled),
            owner: Some(Some(cfg.owner.clone())),
            allowed: Some(Some(cfg.allowed.clone())),
            self_handle: cfg.self_handle.clone().map(Some),
            baa_signer_cmd: Some(cfg.baa_signer_cmd.clone()),
            baa_signer_url: Some(cfg.baa_signer_url.clone()),
            mock: Some(cfg.mock),
        }
    }
}

/// Persisted thread binding in `<data_dir>/imessage/threads.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ThreadBinding {
    /// Normalized peer handle (`mailto:...` / `tel:+...`) or group chat id.
    pub chat_id: String,
    /// Bound theuth session UUID string.
    pub session: String,
    /// `"dm"` or `"group"`.
    pub chat_kind: String,
    /// Optional group title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub title: Option<String>,
    /// Last activity timestamp (Unix ms).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub updated_ms: u64,
}

/// High-level authentication & connection lifecycle phase.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum ChannelState {
    /// No Apple ID credentials or state bundle stored yet.
    Unconfigured,
    /// SRP-6a login started and Apple requested a 6-digit trusted-device 2FA code.
    AwaitingTwoFactor {
        /// Apple ID awaiting 2FA verification.
        apple_id: String,
    },
    /// Signed in (GrandSlam + MME + IDS auth cert valid), waiting for one-time SEP BAA `id-register`.
    NeedsRegistration {
        /// Signed-in Apple ID.
        apple_id: String,
        /// Candidate handles returned by Apple IDS.
        handles: Vec<String>,
    },
    /// Connecting to APNs courier.
    Connecting,
    /// Connected to APNs packed courier and ready to send/receive.
    Connected {
        /// Active registered handle (`mailto:...` or `tel:+...`).
        handle: String,
    },
    /// Transient courier disconnect; reconnecting with backoff.
    Disconnected {
        /// Seconds until the next reconnect attempt.
        #[cfg_attr(feature = "ts", ts(type = "number"))]
        retry_in_secs: u64,
        /// Human-readable disconnect reason.
        reason: String,
    },
    /// Apple returned activation block (`6005`/`6009`); retries halted.
    Blocked {
        /// Block reason / reinstatement hint.
        reason: String,
    },
    /// Fatal error requiring user action.
    Error {
        /// Error detail.
        message: String,
    },
    /// Terminal mode: the channel only runs in `t --headless`.
    DaemonOnly,
}

/// Health report returned by [`IMessageTransport::doctor`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DoctorReport {
    /// `true` when all local certificates, keys, and default handle are present and valid.
    pub ok: bool,
    /// Whether ClearADI device provisioning state exists.
    pub adi_provisioned: bool,
    /// Whether a completed GrandSlam login session exists.
    pub signed_in: bool,
    /// Days remaining on the IDS auth certificate, if present.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub ids_auth_cert_days: Option<i64>,
    /// Days remaining on the APNs push certificate, if present.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub push_cert_days: Option<i64>,
    /// Days remaining on the Madrid IDS registration certificate, if present.
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub madrid_cert_days: Option<i64>,
    /// Active default handle known to the transport.
    pub default_handle: Option<String>,
    /// Concise health summary.
    pub summary: String,
}

/// Snapshot returned by `imessage_status` and rendered in Settings › Channels › iMessage.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct IMessageStatus {
    /// Current lifecycle state.
    pub state: ChannelState,
    /// Masked Apple ID (e.g. `"a***@example.com"`), never a password.
    pub apple_id_masked: Option<String>,
    /// Active registered iMessage handle (`mailto:...` or `tel:+...`).
    pub self_handle: Option<String>,
    /// Owner handle (`mailto:...` or `tel:+...`), if configured.
    pub owner: Option<String>,
    /// Allowed sender handles.
    pub allowed: Vec<String>,
    /// Active thread bindings.
    pub threads: Vec<ThreadBinding>,
    /// Latest doctor check summary.
    pub doctor: DoctorReport,
    /// Configured BAA signer command or URL (if any).
    pub baa_signer: Option<String>,
    /// Outbound messages sent since startup.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub sent_count: u64,
    /// Inbound messages routed since startup.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub received_count: u64,
}

/// Wire response for `imessage_owner_set`.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, kameo::Reply,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct IMessageOwner {
    /// Normalized owner handle (`mailto:...` or `tel:+...`).
    pub owner: String,
}

// ---------------------------------------------------------------------------------------------
// Transport & Host abstraction traits (swappable for deterministic offline tests).

/// One downloaded attachment on an inbound iMessage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundAttachment {
    /// Absolute path saved inside `<data_dir>/imessage/inbox/`.
    pub path: PathBuf,
    /// Sanitized filename.
    pub filename: String,
    /// MIME type.
    pub mime: String,
}

/// One decoded inbound message from the APNs courier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMsg {
    /// Unique Apple message GUID.
    pub guid: String,
    /// Normalized sender handle (`mailto:...` or `tel:+...`).
    pub sender: String,
    /// Conversation key: normalized peer handle for DMs, or group UUID for groups.
    pub chat_id: String,
    /// `true` for multi-participant group chats.
    pub is_group: bool,
    /// Optional group title.
    pub group_title: Option<String>,
    /// Plain text body (may be empty if attachment-only).
    pub text: String,
    /// Downloaded attachments inside `inbox/`.
    pub attachments: Vec<InboundAttachment>,
    /// True if originated from our own device/handle.
    pub from_self: bool,
}

/// Outcome of [`IMessageTransport::login`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginResult {
    /// Full session achieved (GrandSlam + MME + IDS auth cert minted).
    Authenticated {
        /// Candidate/confirmed handles on the Apple ID.
        handles: Vec<String>,
    },
    /// Trusted-device 2FA code required; call `submit_2fa` next.
    NeedsTwoFactor,
    /// Apple blocked account (`6005`/`6009`).
    Blocked(String),
}

/// Outcome of sending one message or file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendReceipt {
    /// Apple message GUID.
    pub guid: String,
}

/// Backend-neutral iMessage transport trait (real impl uses `ehmo/imsg`; tests use `MockTransport`).
pub trait IMessageTransport: Send + Sync {
    /// Check local state files, certificates, and handle readiness without network calls.
    fn doctor(&self) -> DoctorReport;

    /// Run ClearADI provision (if needed) + GrandSlam SRP-6a login + MME + `authenticateDS`.
    fn login(&self, apple_id: &str, password: &str) -> Result<LoginResult, String>;

    /// Submit 6-digit trusted-device 2FA code and complete MME + `authenticateDS`.
    fn submit_2fa(&self, apple_id: &str, password: &str, code: &str)
    -> Result<LoginResult, String>;

    /// Register this device and handle with Apple IDS using the configured SEP BAA signer
    /// (command or URL), then run fail-closed `id-query` verification.
    fn register_device(
        &self,
        handle: &str,
        baa_cmd: Option<&str>,
        baa_url: Option<&str>,
    ) -> Result<String, String>;

    /// Verify live registration & optionally loopback delivery.
    fn verify_registration(&self, loopback: bool) -> Result<String, String>;

    /// Connect the APNs packed courier (`TOPIC_MADRID`, `TOPIC_PRIVATE_IDS`).
    fn connect(&self) -> Result<String, String>;

    /// Poll for inbound events up to `timeout_ms`, downloading attachments into `inbox_dir`.
    fn poll(&self, timeout_ms: u64, inbox_dir: &Path) -> Result<Vec<InboundMsg>, String>;

    /// Send plain text to `recipient` (normalized handle) with `status=5032` retry.
    fn send_text(&self, recipient: &str, text: &str) -> Result<SendReceipt, String>;

    /// Upload and send a file attachment via MMCS to `recipient`.
    fn send_file(
        &self,
        recipient: &str,
        path: &Path,
        filename: &str,
        mime: &str,
        caption: Option<&str>,
    ) -> Result<SendReceipt, String>;

    /// Best-effort typing indicator (`typing = true` started, `false` stopped).
    fn send_typing(&self, recipient: &str, typing: bool) -> Result<(), String>;

    /// Disconnect courier and clear all local runtime state files.
    fn sign_out(&self) -> Result<(), String>;
}

/// In-process host bridge abstraction so `auth`, `channel`, and integration tests remain
/// deterministic and unit-testable without live actors.
pub trait HostBridge: Send + Sync {
    /// Deliver an inbound channel message into the agent supervisor.
    fn input_with(&self, params: Value) -> Result<Value, String>;
    /// Request credentials from the owner through the native masked `SecretRequestCard`.
    fn secret_request(
        &self,
        title: &str,
        fields: Value,
        expires: Option<&str>,
    ) -> Result<Value, String>;
    /// Read a secret from the vault.
    fn secret_get(&self, name: &str) -> Result<Option<(String, u32)>, String>;
    /// Store a secret in the vault.
    fn secret_set(&self, name: &str, value: &str, note: Option<&str>) -> Result<u32, String>;
    /// Delete a secret from the vault.
    fn secret_delete(&self, name: &str) -> Result<bool, String>;
    /// Emit a channel telemetry event.
    fn emit(&self, event: &str, data: Value, session: Option<&str>);
    /// Log a diagnostic message.
    fn log(&self, level: &str, message: &str);
}

// ---------------------------------------------------------------------------------------------
// Delivery DTOs shared by `agent::UserSink` and router unit tests.

/// One validated file to send out of band.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDeliverFile {
    /// Absolute file path on disk.
    pub path: String,
    /// Display filename.
    pub name: String,
    /// MIME type.
    pub mime: String,
    /// Byte length.
    pub bytes: u64,
}

/// Parameters for delivering an out-of-band `message_user` message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDeliverParams {
    /// Channel name (`"imessage"`).
    pub channel: String,
    /// `false` for bound-session pass, `true` for owner fallback pass.
    pub fallback: bool,
    /// Calling session chain (leaf first, root last).
    pub sessions: Vec<String>,
    /// Origin line prepended on fallback delivery.
    pub origin: String,
    /// Message text (Markdown).
    pub text: String,
    /// Optional file attachments.
    #[serde(default)]
    pub files: Vec<ChannelDeliverFile>,
}

/// Outcome of delivering an out-of-band `message_user` message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDeliverResult {
    /// `true` when delivered.
    pub delivered: bool,
    /// Destination description (e.g. `"imessage: tel:+15551234567"`).
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Error message when delivery failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
