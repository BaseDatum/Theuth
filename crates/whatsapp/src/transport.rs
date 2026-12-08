//! Backend-neutral WhatsApp transport abstraction.
//!
//! Mirrors the `SignalTransport` boundary in `crates/signal/src/transport.rs`:
//! every protocol type is owned, plain Rust data with JSON serialization so
//! both the pure-Rust `whatsapp-rust` backend and a future C-ABI `whatsmeow`
//! backend (`-buildmode=c-archive`) implement the exact same trait without
//! leaking backend types into the channel layer.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// Convenience result alias for transport operations.
pub type Result<T> = std::result::Result<T, TransportError>;

/// Errors surfaced by a [`WhatsAppTransport`] backend.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The transport has not been opened/connected with a store yet.
    #[error("transport is not open")]
    NotOpen,

    /// The device is not linked to a WhatsApp account yet.
    #[error("device is not linked")]
    NotLinked,

    /// The transport is currently disconnected from WhatsApp servers.
    #[error("transport is disconnected: {0}")]
    Disconnected(String),

    /// A JID string failed basic `user@server` validation.
    #[error("invalid jid `{0}`: expected `user@server`")]
    InvalidJid(String),

    /// An argument (phone number, message ID, media payload, etc.) was invalid.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Pairing failed, timed out, or was rejected by the server.
    #[error("pairing failed: {0}")]
    Pairing(String),

    /// Persistent store initialization or I/O failed.
    #[error("store error: {0}")]
    Store(String),

    /// Operation is not supported by this backend.
    #[error("unsupported operation: {0}")]
    Unsupported(&'static str),

    /// Backend-specific protocol, network, or FFI failure.
    #[error("transport error: {0}")]
    Backend(String),
}

/// A backend-neutral WhatsApp JID (`user@server`, optionally with `:device`
/// suffix on `user`, e.g. `15551234567@s.whatsapp.net`, `120363040237990503@g.us`,
/// or `1234567890@lid`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Jid(String);

impl Jid {
    /// Standard WhatsApp individual user server domain.
    pub const USER_SERVER: &'static str = "s.whatsapp.net";
    /// Standard WhatsApp group server domain.
    pub const GROUP_SERVER: &'static str = "g.us";
    /// WhatsApp LID (Linked Identity) server domain.
    pub const LID_SERVER: &'static str = "lid";
    /// WhatsApp broadcast / status server domain.
    pub const BROADCAST_SERVER: &'static str = "broadcast";
    /// WhatsApp newsletter / channel server domain.
    pub const NEWSLETTER_SERVER: &'static str = "newsletter";

    /// Parses and validates a `user@server` JID string.
    pub fn parse(raw: impl Into<String>) -> Result<Self> {
        let s = raw.into();
        let Some((user, server)) = s.split_once('@') else {
            return Err(TransportError::InvalidJid(s));
        };
        if user.is_empty() || server.is_empty() || server.contains('@') {
            return Err(TransportError::InvalidJid(s));
        }
        Ok(Self(s))
    }

    /// Constructs a direct-message JID from a phone number (stripping leading
    /// `+` and non-digit formatting characters).
    pub fn from_phone(phone: &str) -> Result<Self> {
        let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
        if digits.len() < 7 || digits.len() > 15 {
            return Err(TransportError::InvalidArgument(format!(
                "invalid phone number `{phone}` (expected 7..=15 digits)"
            )));
        }
        Ok(Self(format!("{digits}@{}", Self::USER_SERVER)))
    }

    /// Constructs a [`Jid`] directly from a trusted backend string without
    /// rejecting unusual server-side JIDs (such as bare server JIDs).
    #[must_use]
    pub fn from_raw(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// Full JID string (`user@server`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Local user part before `@` (including any `:device` suffix if present).
    #[must_use]
    pub fn user(&self) -> &str {
        self.0.split_once('@').map_or(self.0.as_str(), |(u, _)| u)
    }

    /// Server domain after `@`.
    #[must_use]
    pub fn server(&self) -> &str {
        self.0.split_once('@').map_or("", |(_, s)| s)
    }

    /// Returns a bare JID with any `:device` suffix stripped from the user part.
    #[must_use]
    pub fn to_bare(&self) -> Self {
        match self.0.split_once('@') {
            Some((user, server)) => {
                let bare_user = user.split_once(':').map_or(user, |(u, _)| u);
                Self(format!("{bare_user}@{server}"))
            }
            None => self.clone(),
        }
    }

    /// Returns `true` if this JID addresses a group (`@g.us`).
    #[must_use]
    pub fn is_group(&self) -> bool {
        self.server() == Self::GROUP_SERVER
    }

    /// Returns `true` if this JID addresses a direct chat (`@s.whatsapp.net` or `@lid`).
    #[must_use]
    pub fn is_direct(&self) -> bool {
        matches!(self.server(), Self::USER_SERVER | Self::LID_SERVER)
    }

    /// Returns `true` if this JID uses the phone-number server (`@s.whatsapp.net`).
    #[must_use]
    pub fn is_phone(&self) -> bool {
        self.server() == Self::USER_SERVER
    }

    /// Returns `true` if this JID uses the anonymous LID server (`@lid`).
    #[must_use]
    pub fn is_lid(&self) -> bool {
        self.server() == Self::LID_SERVER
    }

    /// Extracts an E.164 phone number (`+<digits>`) if this is a phone-number
    /// JID (`@s.whatsapp.net`), stripping any `:device` suffix.
    #[must_use]
    pub fn to_e164(&self) -> Option<String> {
        if !self.is_phone() {
            return None;
        }
        let user = self.user();
        let bare = user.split_once(':').map_or(user, |(u, _)| u);
        if (7..=15).contains(&bare.len()) && bare.bytes().all(|b| b.is_ascii_digit()) {
            Some(format!("+{bare}"))
        } else {
            None
        }
    }
}

impl fmt::Display for Jid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Jid {
    type Err = TransportError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl AsRef<str> for Jid {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Backend-neutral WhatsApp message identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(String);

impl MessageId {
    /// Creates a new [`MessageId`].
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Underlying string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for MessageId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for MessageId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl AsRef<str> for MessageId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Lifecycle state of the WhatsApp companion-device link.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LinkState {
    /// No credentials in the store (or explicitly unlinked / logged out).
    #[default]
    Unlinked,
    /// Connected in unregistered mode, waiting for QR scan or pair-code entry.
    Pairing,
    /// Authenticated and connected as a linked companion device.
    Linked {
        /// Linked account JID (bare `user@s.whatsapp.net`).
        jid: Jid,
    },
    /// Previously linked (or connecting), currently disconnected from servers.
    Disconnected {
        /// Optional human-readable disconnect reason.
        reason: Option<String>,
    },
}

/// One rotating QR code payload emitted during pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QrCode {
    /// Raw WhatsApp QR string (`ref,noise_pub,identity_pub,adv_secret,client_type`).
    pub code: String,
    /// Validity duration in seconds before the next rotation (typically 60 s first, 20 s next).
    pub timeout_secs: u64,
}

/// An 8-character phone-number pairing code alternative to QR scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairCode {
    /// 8-character Crockford Base32 code to enter on the primary phone.
    pub code: String,
    /// Approximate remaining validity window in seconds (~180 s).
    pub timeout_secs: u64,
}

/// Distinguishes direct 1:1 chats from multi-participant groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    /// Direct 1:1 conversation.
    Direct,
    /// Group chat (`@g.us`).
    Group,
}

/// Media category for inbound references and outbound uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    /// Raster image (`image/*`).
    Image,
    /// Video clip (`video/*`).
    Video,
    /// Audio clip or voice note (`audio/*`).
    Audio,
    /// Arbitrary document / file attachment.
    Document,
    /// WebP sticker (`image/webp`).
    Sticker,
}

/// Lazy reference to media attached to an [`InboundMessage`].
///
/// Carries the WhatsApp CDN metadata as plain JSON-safe strings so callers can
/// inspect attachments cheaply and call [`WhatsAppTransport::download_media`]
/// only when needed (and so the `whatsmeow` C ABI never shoves raw megabyte
/// blobs into the JSON event queue).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    /// High-level media category.
    pub kind: MediaKind,
    /// MIME type reported by the sender, if present.
    pub mime: Option<String>,
    /// Original file name (primarily for documents).
    pub file_name: Option<String>,
    /// Optional media caption.
    pub caption: Option<String>,
    /// Plaintext byte length reported by the sender.
    pub file_length: Option<u64>,
    /// Whether an audio attachment is flagged as push-to-talk (voice note).
    pub voice_note: bool,
    /// Duration in seconds for audio/video messages, when known.
    pub duration_secs: Option<u32>,
    /// WhatsApp CDN direct path (e.g. `/v/t62.7118-24/...`).
    pub direct_path: Option<String>,
    /// Direct CDN URL, when present.
    pub url: Option<String>,
    /// Base64-encoded 32-byte media encryption key.
    pub media_key_b64: Option<String>,
    /// Base64-encoded SHA-256 of the plaintext media bytes.
    pub file_sha256_b64: Option<String>,
    /// Base64-encoded SHA-256 of the encrypted media blob.
    pub file_enc_sha256_b64: Option<String>,
}

/// Outbound media payload passed to [`WhatsAppTransport::send_media`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaAttachment {
    /// High-level media category.
    pub kind: MediaKind,
    /// MIME type (e.g. `image/png`, `audio/ogg; codecs=opus`, `application/pdf`).
    pub mime: String,
    /// Raw plaintext bytes to encrypt and upload.
    pub bytes: Vec<u8>,
    /// Optional file name (shown for documents).
    pub file_name: Option<String>,
    /// Optional caption text.
    pub caption: Option<String>,
    /// Mark audio as a push-to-talk voice note.
    pub voice_note: bool,
    /// Duration in seconds for audio/video messages, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u32>,
    /// 64-byte amplitude waveform (`0..=100` per bucket) for voice notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<Vec<u8>>,
    /// Optional message being replied to / quoted.
    pub reply_to: Option<ReplyTo>,
}

/// Quote / reply metadata referencing a prior message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyTo {
    /// ID of the quoted message.
    pub message_id: MessageId,
    /// Sender JID of the quoted message (required for groups; optional for DMs).
    pub sender: Option<Jid>,
    /// Quoted body text preview, if available.
    pub quoted_text: Option<String>,
}

/// Addressing handle identifying an existing message for reactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageTarget {
    /// Chat where the target message lives (DM or group JID).
    pub chat: Jid,
    /// Target message identifier.
    pub id: MessageId,
    /// Original sender JID (required when targeting a group message).
    pub sender: Option<Jid>,
    /// Whether the target message was sent by our own account.
    pub from_me: bool,
}

/// Normalized inbound WhatsApp message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMessage {
    /// Unique WhatsApp message ID.
    pub id: MessageId,
    /// Chat JID (peer JID for direct chats, `@g.us` for groups).
    pub chat: Jid,
    /// Sender JID (equals `chat` in direct chats; participant JID in groups).
    pub sender: Jid,
    /// Alternate identity for `sender` when known (phone JID when `sender` is
    /// a `@lid`, or LID JID when `sender` is `@s.whatsapp.net`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_alt: Option<Jid>,
    /// Whether this message arrived in a direct chat or a group.
    pub chat_kind: ChatKind,
    /// `true` if sent by our own account (e.g. synced from primary phone).
    pub from_me: bool,
    /// Sender's push/display name if supplied by the server.
    pub push_name: Option<String>,
    /// Message timestamp in Unix milliseconds.
    pub timestamp_ms: u64,
    /// Decrypted text body (from `conversation`, `extended_text_message`, or media caption).
    pub text: Option<String>,
    /// Quoted reply context, if this message replies to an earlier message.
    pub reply_to: Option<ReplyTo>,
    /// Lazy media reference, if this message carries an attachment.
    pub media: Option<MediaRef>,
}

impl InboundMessage {
    /// Convenience helper building a [`MessageTarget`] to react to this message.
    #[must_use]
    pub fn as_target(&self) -> MessageTarget {
        MessageTarget {
            chat: self.chat.clone(),
            id: self.id.clone(),
            sender: if self.chat_kind == ChatKind::Group {
                Some(self.sender.clone())
            } else {
                None
            },
            from_me: self.from_me,
        }
    }

    /// Convenience helper building a [`ReplyTo`] to quote this message.
    #[must_use]
    pub fn as_reply(&self) -> ReplyTo {
        ReplyTo {
            message_id: self.id.clone(),
            sender: Some(self.sender.clone()),
            quoted_text: self.text.clone(),
        }
    }
}

/// An emoji reaction added to or removed from an existing message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundReaction {
    /// Chat JID where the reacted-to message lives.
    pub chat: Jid,
    /// Sender who placed or removed the reaction.
    pub sender: Jid,
    /// Alternate identity for `sender` when known (PN ⇄ LID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_alt: Option<Jid>,
    /// Whether this happened in a direct chat or a group.
    pub chat_kind: ChatKind,
    /// Message ID that was reacted to.
    pub target_id: MessageId,
    /// Original sender of the reacted-to message, when known.
    pub target_sender: Option<Jid>,
    /// Emoji glyph; empty string means the sender removed their reaction.
    pub emoji: String,
    /// Event timestamp in Unix milliseconds.
    pub timestamp_ms: u64,
}

/// Kind of delivery/read receipt reported by WhatsApp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    /// Delivered to recipient device.
    Delivered,
    /// Read by recipient.
    Read,
    /// Read on our own primary/companion device.
    ReadSelf,
    /// Voice note or video note played by recipient.
    Played,
    /// Server acknowledgement, sent-not-delivered, or companion sender-sync receipt.
    ServerAck,
    /// Other/unknown receipt variant.
    Other,
}

/// Inbound delivery/read/played receipt for one or more messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundReceipt {
    /// Chat JID where the messages live.
    pub chat: Jid,
    /// Peer who emitted the receipt (participant JID in groups).
    pub sender: Jid,
    /// Alternate identity for `sender` when known (PN ⇄ LID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_alt: Option<Jid>,
    /// Whether this receipt belongs to a direct chat or a group.
    pub chat_kind: ChatKind,
    /// Receipt type.
    pub kind: ReceiptKind,
    /// Message IDs acknowledged by this receipt.
    pub message_ids: Vec<MessageId>,
    /// Receipt timestamp in Unix milliseconds.
    pub timestamp_ms: u64,
}

/// Outbound and inbound chat typing / recording indicator state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypingState {
    /// User is actively typing a text message (`<composing/>`).
    Composing,
    /// User is recording a voice note (`<composing media="audio"/>`).
    RecordingAudio,
    /// User stopped typing or recording (`<paused/>`).
    Paused,
}

/// Inbound typing/recording notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingEvent {
    /// Chat JID where typing occurred.
    pub chat: Jid,
    /// Participant JID in groups (`None` in 1:1 chats).
    pub sender: Option<Jid>,
    /// Reported activity state.
    pub state: TypingState,
}

/// All events emitted on [`WhatsAppTransport::events`].
///
/// Tagged with `"type"` in snake_case so a C-ABI shim (such as `whatsmeow`
/// returning JSON over `wa_next_event`) serializes straight into this enum
/// via `serde_json::from_str`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TransportEvent {
    /// Link or connection state transitioned.
    LinkStateChanged {
        /// New link state.
        state: LinkState,
    },
    /// A new QR code payload is ready to be scanned.
    QrCode(QrCode),
    /// An 8-character phone-number pairing code was generated.
    PairCode(PairCode),
    /// An inbound text or media message arrived.
    Message(Box<InboundMessage>),
    /// An inbound emoji reaction arrived.
    Reaction(InboundReaction),
    /// A delivery, read, or played receipt arrived.
    Receipt(InboundReceipt),
    /// A peer's typing / recording state changed.
    Typing(TypingEvent),
    /// The server refused device pairing with a reason.
    PairingRefused {
        /// Human-readable server refusal reason.
        reason: String,
    },
}

/// Backend-neutral WhatsApp protocol transport.
///
/// Implemented by:
/// - [`crate::wa_rs::WaRsTransport`] (feature `backend-whatsapp-rust`, pure Rust)
/// - [`crate::whatsmeow::WhatsmeowTransport`] (feature `backend-whatsmeow`, C ABI stub)
/// - [`crate::mock::MockTransport`] (in-memory test double)
#[async_trait]
pub trait WhatsAppTransport: Send + Sync {
    /// Returns `true` if `store_path` already holds a persisted linked device
    /// identity, without opening a network connection or constructing a client.
    async fn has_saved_session(&self, store_path: &Path) -> Result<bool> {
        let _ = store_path;
        Ok(false)
    }

    /// Opens the persistent session store at `store_path` and connects to
    /// WhatsApp servers.
    ///
    /// If the store already holds linked credentials, the backend authenticates
    /// and transitions to [`LinkState::Linked`]. If unlinked, it enters
    /// [`LinkState::Pairing`] and emits QR codes on both [`Self::qr_codes`] and
    /// [`Self::events`].
    async fn connect(&self, store_path: &Path) -> Result<()>;

    /// Gracefully disconnects from WhatsApp servers without unlinking the
    /// companion device (credentials remain in the store for later reconnect).
    async fn disconnect(&self) -> Result<()>;

    /// Returns the current [`LinkState`] snapshot.
    fn link_state(&self) -> LinkState;

    /// Returns a watch receiver tracking [`LinkState`] transitions.
    fn watch_link_state(&self) -> watch::Receiver<LinkState>;

    /// Returns a stream of rotating [`QrCode`] payloads while pairing.
    ///
    /// Ends once the device is linked, disconnected, or QR refs are exhausted.
    fn qr_codes(&self) -> BoxStream<'static, QrCode>;

    /// Requests an 8-character phone-number pairing code as an alternative to
    /// scanning a QR code.
    ///
    /// `phone_number` should be in international format (e.g. `"+15551234567"`
    /// or `"15551234567"`). The transport must already be connected in
    /// [`LinkState::Pairing`] state.
    async fn request_pair_code(&self, phone_number: &str) -> Result<PairCode>;

    /// Subscribes to the inbound [`TransportEvent`] stream (messages,
    /// reactions, receipts, typing, pairing codes, and link-state transitions).
    ///
    /// Replacing an existing subscription drops the previous receiver's sender,
    /// matching `SignalTransport::incoming`.
    fn events(&self) -> BoxStream<'static, TransportEvent>;

    /// Sends a plain-text message (optionally quoting `reply_to`) and returns
    /// the generated WhatsApp [`MessageId`].
    async fn send_text(
        &self,
        to: &Jid,
        text: &str,
        reply_to: Option<&ReplyTo>,
    ) -> Result<MessageId>;

    /// Encrypts, uploads, and sends a media attachment and returns its
    /// [`MessageId`].
    async fn send_media(&self, to: &Jid, media: MediaAttachment) -> Result<MessageId>;

    /// Downloads and decrypts an inbound [`MediaRef`] back into plaintext bytes.
    async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>>;

    /// Reacts to an existing message with `emoji` (or removes a reaction when
    /// `emoji` is empty) and returns the reaction message's [`MessageId`].
    async fn send_reaction(&self, target: &MessageTarget, emoji: &str) -> Result<MessageId>;

    /// Sends read receipts for `message_ids` in `chat`.
    ///
    /// For group chats, `sender` must identify the original message author.
    async fn mark_read(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[MessageId],
    ) -> Result<()>;

    /// Updates our typing / voice-recording presence indicator in `to`.
    async fn typing(&self, to: &Jid, state: TypingState) -> Result<()>;

    /// Resolves a JID (typically `@lid`) to its bare phone-number JID
    /// (`<digits>@s.whatsapp.net`) when the mapping is known to the backend.
    ///
    /// Passing a phone-number JID returns its bare form directly; passing a
    /// group or unknown LID returns `Ok(None)`.
    async fn resolve_phone(&self, jid: &Jid) -> Result<Option<Jid>>;

    /// Resolves a JID (typically `@s.whatsapp.net`) to its bare anonymous LID
    /// JID (`<digits>@lid`) when the mapping is known to the backend.
    ///
    /// Passing a LID JID returns its bare form directly; passing a group or
    /// unmapped phone number returns `Ok(None)`.
    async fn resolve_lid(&self, jid: &Jid) -> Result<Option<Jid>>;

    /// Resolves `jid` to its canonical user identity: bare phone-number JID
    /// (`@s.whatsapp.net`) when known, otherwise the bare `jid` unchanged.
    async fn canonical_jid(&self, jid: &Jid) -> Result<Jid> {
        if jid.is_lid()
            && let Some(pn) = self.resolve_phone(jid).await?
        {
            return Ok(pn);
        }
        Ok(jid.to_bare())
    }

    /// Logs out and unlinks this companion device from the WhatsApp account,
    /// transitioning back to [`LinkState::Unlinked`].
    async fn unlink(&self) -> Result<()>;
}
