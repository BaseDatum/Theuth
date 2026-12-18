//! In-memory [`WhatsAppTransport`] test double and trait-contract tests.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::{mpsc, watch};

use crate::transport::{
    ChatKind, InboundMessage, Jid, LinkState, MediaAttachment, MediaKind, MediaRef, MessageId,
    MessageTarget, PairCode, QrCode, ReplyTo, Result, TransportError, TransportEvent, TypingState,
    WhatsAppTransport,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Recorded outbound operation performed against [`MockTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedOp {
    /// `connect(store_path)`
    Connect(PathBuf),
    /// `disconnect()`
    Disconnect,
    /// `request_pair_code(phone)`
    RequestPairCode(String),
    /// `send_text(to, text, reply_to)`
    SendText {
        /// Destination JID.
        to: Jid,
        /// Message body.
        text: String,
        /// Optional quoted reply context.
        reply_to: Option<ReplyTo>,
        /// Assigned message ID.
        id: MessageId,
    },
    /// `send_media(to, media)`
    SendMedia {
        /// Destination JID.
        to: Jid,
        /// Media kind.
        kind: MediaKind,
        /// MIME type.
        mime: String,
        /// Byte count.
        len: usize,
        /// Optional filename.
        file_name: Option<String>,
        /// Optional caption.
        caption: Option<String>,
        /// Push-to-talk voice note flag.
        voice_note: bool,
        /// Audio/video duration in seconds.
        duration_secs: Option<u32>,
        /// Voice-note waveform bytes.
        waveform: Option<Vec<u8>>,
        /// Assigned message ID.
        id: MessageId,
    },
    /// `send_reaction(target, emoji)`
    SendReaction {
        /// Target message reference.
        target: MessageTarget,
        /// Emoji (or empty string to remove).
        emoji: String,
        /// Assigned message ID.
        id: MessageId,
    },
    /// `mark_read(chat, sender, message_ids)`
    MarkRead {
        /// Chat JID.
        chat: Jid,
        /// Original sender (for groups).
        sender: Option<Jid>,
        /// Acknowledged message IDs.
        message_ids: Vec<MessageId>,
    },
    /// `typing(to, state)`
    Typing {
        /// Chat JID.
        to: Jid,
        /// Typing state.
        state: TypingState,
    },
    /// `unlink()`
    Unlink,
}

struct Inner {
    state_tx: watch::Sender<LinkState>,
    state_rx: watch::Receiver<LinkState>,
    initial_linked_jid: Mutex<Option<Jid>>,
    scripted_qrs: Mutex<VecDeque<QrCode>>,
    scripted_pair_codes: Mutex<VecDeque<PairCode>>,
    event_sink: Mutex<Option<mpsc::UnboundedSender<TransportEvent>>>,
    qr_sink: Mutex<Option<mpsc::UnboundedSender<QrCode>>>,
    pending_events: Mutex<VecDeque<TransportEvent>>,
    ops: Mutex<Vec<RecordedOp>>,
    next_id: AtomicU64,
    echo_sends: Mutex<bool>,
    send_error: Mutex<Option<String>>,
    media_blobs: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    lid_to_pn: Mutex<std::collections::HashMap<Jid, Jid>>,
    pn_to_lid: Mutex<std::collections::HashMap<Jid, Jid>>,
    touch_store_on_connect: Mutex<bool>,
}

/// Scriptable in-memory [`WhatsAppTransport`] for unit tests.
#[derive(Clone)]
pub struct MockTransport {
    inner: Arc<Inner>,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl MockTransport {
    /// Creates a new unlinked [`MockTransport`].
    #[must_use]
    pub fn new() -> Self {
        let (state_tx, state_rx) = watch::channel(LinkState::Unlinked);
        Self {
            inner: Arc::new(Inner {
                state_tx,
                state_rx,
                initial_linked_jid: Mutex::new(None),
                scripted_qrs: Mutex::new(VecDeque::new()),
                scripted_pair_codes: Mutex::new(VecDeque::new()),
                event_sink: Mutex::new(None),
                qr_sink: Mutex::new(None),
                pending_events: Mutex::new(VecDeque::new()),
                ops: Mutex::new(Vec::new()),
                next_id: AtomicU64::new(1),
                echo_sends: Mutex::new(false),
                send_error: Mutex::new(None),
                media_blobs: Mutex::new(std::collections::HashMap::new()),
                lid_to_pn: Mutex::new(std::collections::HashMap::new()),
                pn_to_lid: Mutex::new(std::collections::HashMap::new()),
                touch_store_on_connect: Mutex::new(false),
            }),
        }
    }

    /// Simulates `SqliteStore::open` creating `wa.db` (plus `-wal`/`-shm`) on
    /// every `connect()`, including unpaired pairing cycles.
    pub fn with_touch_store_on_connect(self, enabled: bool) -> Self {
        *lock(&self.inner.touch_store_on_connect) = enabled;
        self
    }

    /// Configures `connect()` to immediately authenticate as `jid` (simulating
    /// a store that already holds saved companion credentials).
    pub fn with_saved_session(self, jid: Jid) -> Self {
        *lock(&self.inner.initial_linked_jid) = Some(jid);
        self
    }

    /// Enables echoing every `send_text` back onto the inbound event stream as
    /// a `from_me: true` [`InboundMessage`].
    pub fn set_echo_sends(&self, enabled: bool) {
        *lock(&self.inner.echo_sends) = enabled;
    }

    /// Enqueues a QR code to be emitted when `connect()` enters pairing mode.
    pub fn script_qr(&self, code: impl Into<String>, timeout_secs: u64) {
        lock(&self.inner.scripted_qrs).push_back(QrCode {
            code: code.into(),
            timeout_secs,
        });
    }

    /// Enqueues a pair code returned by the next [`WhatsAppTransport::request_pair_code`].
    pub fn script_pair_code(&self, code: impl Into<String>, timeout_secs: u64) {
        lock(&self.inner.scripted_pair_codes).push_back(PairCode {
            code: code.into(),
            timeout_secs,
        });
    }

    /// Seeds a fake media blob keyed by `direct_path` for `download_media`.
    pub fn seed_media(&self, direct_path: impl Into<String>, bytes: Vec<u8>) {
        lock(&self.inner.media_blobs).insert(direct_path.into(), bytes);
    }

    /// Seeds a bidirectional LID ⇄ phone-number JID mapping for
    /// [`WhatsAppTransport::resolve_phone`] / [`WhatsAppTransport::resolve_lid`].
    pub fn seed_lid_pn(&self, lid: &Jid, phone: &Jid) {
        let lid_bare = lid.to_bare();
        let pn_bare = phone.to_bare();
        lock(&self.inner.lid_to_pn).insert(lid_bare.clone(), pn_bare.clone());
        lock(&self.inner.pn_to_lid).insert(pn_bare, lid_bare);
    }

    /// Seeds only the phone-number → LID mapping so [`WhatsAppTransport::resolve_phone`]
    /// returns `None` and the channel's reverse candidate scan is exercised.
    #[cfg(test)]
    pub(crate) fn seed_pn_to_lid(&self, phone: &Jid, lid: &Jid) {
        lock(&self.inner.pn_to_lid).insert(phone.to_bare(), lid.to_bare());
    }

    /// Forces `send_text` / `send_media` to fail with `err` when `Some`.
    pub fn set_send_error(&self, err: Option<String>) {
        *lock(&self.inner.send_error) = err;
    }

    /// Clears recorded operations.
    pub fn clear_ops(&self) {
        lock(&self.inner.ops).clear();
    }

    /// Transitions the link state and emits [`TransportEvent::LinkStateChanged`].
    pub fn set_link_state(&self, state: LinkState) {
        let _ = self.inner.state_tx.send(state.clone());
        self.push_event(TransportEvent::LinkStateChanged { state });
    }

    /// Simulates the user scanning the QR / entering the pair code and
    /// completing linking as `jid`.
    pub fn complete_pairing(&self, jid: Jid) {
        *lock(&self.inner.initial_linked_jid) = Some(jid.clone());
        // Close any active QR stream.
        lock(&self.inner.qr_sink).take();
        self.set_link_state(LinkState::Linked { jid });
    }

    /// Simulates a server-side pairing refusal.
    pub fn refuse_pairing(&self, reason: impl Into<String>) {
        lock(&self.inner.qr_sink).take();
        self.push_event(TransportEvent::PairingRefused {
            reason: reason.into(),
        });
    }

    /// Number of recorded `connect()` calls.
    #[must_use]
    pub fn connect_count(&self) -> usize {
        lock(&self.inner.ops)
            .iter()
            .filter(|op| matches!(op, RecordedOp::Connect(_)))
            .count()
    }

    /// Number of recorded `disconnect()` calls.
    #[must_use]
    pub fn disconnect_count(&self) -> usize {
        lock(&self.inner.ops)
            .iter()
            .filter(|op| matches!(op, RecordedOp::Disconnect))
            .count()
    }

    /// Pushes an arbitrary [`TransportEvent`] onto the inbound stream (or
    /// queues it until a consumer calls [`WhatsAppTransport::events`]).
    pub fn push_event(&self, event: TransportEvent) {
        if let Some(sink) = lock(&self.inner.event_sink).as_ref()
            && sink.send(event.clone()).is_ok()
        {
            return;
        }
        lock(&self.inner.pending_events).push_back(event);
    }

    /// Returns a snapshot of all recorded outbound operations in order.
    #[must_use]
    pub fn ops(&self) -> Vec<RecordedOp> {
        lock(&self.inner.ops).clone()
    }

    fn next_message_id(&self) -> MessageId {
        let n = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        MessageId::new(format!("MOCK-{n:06}"))
    }

    fn ensure_linked(&self) -> Result<()> {
        match &*self.inner.state_rx.borrow() {
            LinkState::Linked { .. } => Ok(()),
            LinkState::Unlinked | LinkState::Pairing => Err(TransportError::NotLinked),
            LinkState::Disconnected { reason } => Err(TransportError::Disconnected(
                reason.clone().unwrap_or_else(|| "disconnected".into()),
            )),
        }
    }
}

#[async_trait]
impl WhatsAppTransport for MockTransport {
    async fn has_saved_session(&self, _store_path: &Path) -> Result<bool> {
        Ok(lock(&self.inner.initial_linked_jid).is_some())
    }

    async fn connect(&self, store_path: &Path) -> Result<()> {
        lock(&self.inner.ops).push(RecordedOp::Connect(store_path.to_path_buf()));
        if *lock(&self.inner.touch_store_on_connect) {
            if let Some(parent) = store_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(store_path, b"mock-sqlite");
            let mut wal = store_path.as_os_str().to_os_string();
            wal.push("-wal");
            let _ = std::fs::write(PathBuf::from(wal), b"mock-wal");
            let mut shm = store_path.as_os_str().to_os_string();
            shm.push("-shm");
            let _ = std::fs::write(PathBuf::from(shm), b"mock-shm");
        }
        let saved = lock(&self.inner.initial_linked_jid).clone();
        match saved {
            Some(jid) => {
                self.set_link_state(LinkState::Linked { jid });
            }
            None => {
                self.set_link_state(LinkState::Pairing);
                let qrs: Vec<QrCode> = lock(&self.inner.scripted_qrs).drain(..).collect();
                for qr in qrs {
                    if let Some(qr_sink) = lock(&self.inner.qr_sink).as_ref() {
                        let _ = qr_sink.send(qr.clone());
                    }
                    self.push_event(TransportEvent::QrCode(qr));
                }
            }
        }
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        lock(&self.inner.ops).push(RecordedOp::Disconnect);
        lock(&self.inner.qr_sink).take();
        lock(&self.inner.pending_events).clear();
        let state = LinkState::Disconnected {
            reason: Some("requested".into()),
        };
        let _ = self.inner.state_tx.send(state.clone());
        if let Some(sink) = lock(&self.inner.event_sink).as_ref() {
            let _ = sink.send(TransportEvent::LinkStateChanged { state });
        }
        Ok(())
    }

    fn link_state(&self) -> LinkState {
        self.inner.state_rx.borrow().clone()
    }

    fn watch_link_state(&self) -> watch::Receiver<LinkState> {
        self.inner.state_rx.clone()
    }

    fn qr_codes(&self) -> BoxStream<'static, QrCode> {
        let (tx, rx) = mpsc::unbounded_channel();
        // Flush any scripted QR codes not yet drained by connect().
        let buffered: Vec<QrCode> = lock(&self.inner.scripted_qrs).drain(..).collect();
        for qr in buffered {
            let _ = tx.send(qr);
        }
        *lock(&self.inner.qr_sink) = Some(tx);
        futures::stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|qr| (qr, rx)) },
        )
        .boxed()
    }

    async fn request_pair_code(&self, phone_number: &str) -> Result<PairCode> {
        let digits: String = phone_number.chars().filter(char::is_ascii_digit).collect();
        if digits.len() < 7 {
            return Err(TransportError::InvalidArgument(format!(
                "phone number too short: {phone_number}"
            )));
        }
        if !matches!(self.link_state(), LinkState::Pairing) {
            return Err(TransportError::Pairing(
                "must be in Pairing state to request a pair code".into(),
            ));
        }
        lock(&self.inner.ops).push(RecordedOp::RequestPairCode(digits));
        let pair_code = lock(&self.inner.scripted_pair_codes)
            .pop_front()
            .unwrap_or_else(|| PairCode {
                code: "ABCD1234".into(),
                timeout_secs: 180,
            });
        self.push_event(TransportEvent::PairCode(pair_code.clone()));
        Ok(pair_code)
    }

    fn events(&self) -> BoxStream<'static, TransportEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let backlog: Vec<TransportEvent> = lock(&self.inner.pending_events).drain(..).collect();
        for ev in backlog {
            let _ = tx.send(ev);
        }
        *lock(&self.inner.event_sink) = Some(tx);
        futures::stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|ev| (ev, rx)) },
        )
        .boxed()
    }

    async fn send_text(
        &self,
        to: &Jid,
        text: &str,
        reply_to: Option<&ReplyTo>,
    ) -> Result<MessageId> {
        self.ensure_linked()?;
        if let Some(err) = lock(&self.inner.send_error).clone() {
            return Err(TransportError::Backend(err));
        }
        let id = self.next_message_id();
        lock(&self.inner.ops).push(RecordedOp::SendText {
            to: to.clone(),
            text: text.to_owned(),
            reply_to: reply_to.cloned(),
            id: id.clone(),
        });
        if *lock(&self.inner.echo_sends) {
            let sender = match self.link_state() {
                LinkState::Linked { jid } => jid,
                _ => to.clone(),
            };
            let sender_alt = if sender.is_phone() {
                lock(&self.inner.pn_to_lid).get(&sender.to_bare()).cloned()
            } else if sender.is_lid() {
                lock(&self.inner.lid_to_pn).get(&sender.to_bare()).cloned()
            } else {
                None
            };
            self.push_event(TransportEvent::Message(Box::new(InboundMessage {
                id: id.clone(),
                chat: to.clone(),
                sender,
                sender_alt,
                chat_kind: if to.is_group() {
                    ChatKind::Group
                } else {
                    ChatKind::Direct
                },
                from_me: true,
                push_name: None,
                timestamp_ms: 1_700_000_000_000,
                text: Some(text.to_owned()),
                reply_to: reply_to.cloned(),
                media: None,
            })));
        }
        Ok(id)
    }

    async fn send_media(&self, to: &Jid, media: MediaAttachment) -> Result<MessageId> {
        self.ensure_linked()?;
        if let Some(err) = lock(&self.inner.send_error).clone() {
            return Err(TransportError::Backend(err));
        }
        let id = self.next_message_id();
        lock(&self.inner.ops).push(RecordedOp::SendMedia {
            to: to.clone(),
            kind: media.kind,
            mime: media.mime,
            len: media.bytes.len(),
            file_name: media.file_name,
            caption: media.caption,
            voice_note: media.voice_note,
            duration_secs: media.duration_secs,
            waveform: media.waveform,
            id: id.clone(),
        });
        Ok(id)
    }

    async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>> {
        self.ensure_linked()?;
        let path = media.direct_path.as_deref().ok_or_else(|| {
            TransportError::InvalidArgument("media reference has no direct_path".into())
        })?;
        lock(&self.inner.media_blobs)
            .get(path)
            .cloned()
            .ok_or_else(|| TransportError::Backend(format!("no mock media at {path}")))
    }

    async fn send_reaction(&self, target: &MessageTarget, emoji: &str) -> Result<MessageId> {
        self.ensure_linked()?;
        let id = self.next_message_id();
        lock(&self.inner.ops).push(RecordedOp::SendReaction {
            target: target.clone(),
            emoji: emoji.to_owned(),
            id: id.clone(),
        });
        Ok(id)
    }

    async fn mark_read(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[MessageId],
    ) -> Result<()> {
        self.ensure_linked()?;
        lock(&self.inner.ops).push(RecordedOp::MarkRead {
            chat: chat.clone(),
            sender: sender.cloned(),
            message_ids: message_ids.to_vec(),
        });
        Ok(())
    }

    async fn typing(&self, to: &Jid, state: TypingState) -> Result<()> {
        self.ensure_linked()?;
        lock(&self.inner.ops).push(RecordedOp::Typing {
            to: to.clone(),
            state,
        });
        Ok(())
    }

    async fn resolve_phone(&self, jid: &Jid) -> Result<Option<Jid>> {
        if jid.is_phone() {
            return Ok(Some(jid.to_bare()));
        }
        if !jid.is_lid() {
            return Ok(None);
        }
        Ok(lock(&self.inner.lid_to_pn).get(&jid.to_bare()).cloned())
    }

    async fn resolve_lid(&self, jid: &Jid) -> Result<Option<Jid>> {
        if jid.is_lid() {
            return Ok(Some(jid.to_bare()));
        }
        if !jid.is_phone() {
            return Ok(None);
        }
        Ok(lock(&self.inner.pn_to_lid).get(&jid.to_bare()).cloned())
    }

    async fn unlink(&self) -> Result<()> {
        lock(&self.inner.ops).push(RecordedOp::Unlink);
        *lock(&self.inner.initial_linked_jid) = None;
        lock(&self.inner.qr_sink).take();
        lock(&self.inner.pending_events).clear();
        let state = LinkState::Unlinked;
        let _ = self.inner.state_tx.send(state.clone());
        if let Some(sink) = lock(&self.inner.event_sink).as_ref() {
            let _ = sink.send(TransportEvent::LinkStateChanged { state });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{InboundReaction, InboundReceipt, ReceiptKind};

    #[test]
    fn jid_parsing_and_helpers() {
        let dm = Jid::parse("15551234567@s.whatsapp.net").unwrap();
        assert!(dm.is_direct());
        assert!(!dm.is_group());
        assert_eq!(dm.user(), "15551234567");
        assert_eq!(dm.server(), "s.whatsapp.net");

        let device = Jid::parse("15551234567:12@s.whatsapp.net").unwrap();
        assert_eq!(device.to_bare(), dm);

        let grp = Jid::parse("120363040237990503@g.us").unwrap();
        assert!(grp.is_group());
        assert!(!grp.is_direct());

        assert_eq!(Jid::from_phone("+1 (555) 123-4567").unwrap(), dm);
        assert!(Jid::parse("not-a-jid").is_err());
        assert!(Jid::parse("@s.whatsapp.net").is_err());
        assert!(Jid::parse("123@").is_err());
    }

    #[test]
    fn transport_events_round_trip_json_for_c_abi() {
        let events = vec![
            TransportEvent::LinkStateChanged {
                state: LinkState::Linked {
                    jid: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                },
            },
            TransportEvent::QrCode(QrCode {
                code: "ref,noise,id,adv,1".into(),
                timeout_secs: 60,
            }),
            TransportEvent::PairCode(PairCode {
                code: "ABCD1234".into(),
                timeout_secs: 180,
            }),
            TransportEvent::Message(Box::new(InboundMessage {
                id: MessageId::new("MSG-1"),
                chat: Jid::parse("120363040237990503@g.us").unwrap(),
                sender: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender_alt: Some(Jid::parse("11163324698812@lid").unwrap()),
                chat_kind: ChatKind::Group,
                from_me: false,
                push_name: Some("Alice".into()),
                timestamp_ms: 1_700_000_000_000,
                text: Some("hello group".into()),
                reply_to: Some(ReplyTo {
                    message_id: MessageId::new("MSG-0"),
                    sender: Some(Jid::parse("15550001111@s.whatsapp.net").unwrap()),
                    quoted_text: Some("previous".into()),
                }),
                media: Some(MediaRef {
                    kind: MediaKind::Image,
                    mime: Some("image/jpeg".into()),
                    file_name: None,
                    caption: Some("hello group".into()),
                    file_length: Some(4096),
                    voice_note: false,
                    duration_secs: None,
                    direct_path: Some("/v/t62.7118-24/abc".into()),
                    url: Some("https://mmg.whatsapp.net/v/t62.7118-24/abc".into()),
                    media_key_b64: Some("AAAA".into()),
                    file_sha256_b64: Some("BBBB".into()),
                    file_enc_sha256_b64: Some("CCCC".into()),
                }),
            })),
            TransportEvent::Reaction(InboundReaction {
                chat: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender_alt: None,
                chat_kind: ChatKind::Direct,
                target_id: MessageId::new("MSG-1"),
                target_sender: None,
                emoji: "👍".into(),
                timestamp_ms: 1_700_000_001_000,
            }),
            TransportEvent::Receipt(InboundReceipt {
                chat: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender: Jid::parse("11163324698812@lid").unwrap(),
                sender_alt: Some(Jid::parse("15551234567@s.whatsapp.net").unwrap()),
                chat_kind: ChatKind::Direct,
                kind: ReceiptKind::Read,
                message_ids: vec![MessageId::new("MSG-1")],
                timestamp_ms: 1_700_000_002_000,
            }),
            TransportEvent::Receipt(InboundReceipt {
                chat: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender: Jid::parse("15551234567@s.whatsapp.net").unwrap(),
                sender_alt: None,
                chat_kind: ChatKind::Direct,
                kind: ReceiptKind::ServerAck,
                message_ids: vec![MessageId::new("MSG-2")],
                timestamp_ms: 1_700_000_003_000,
            }),
        ];

        for ev in events {
            let json = serde_json::to_string(&ev).expect("serialize");
            let back: TransportEvent = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, ev);
        }
    }

    #[tokio::test]
    async fn link_state_transitions_and_pairing_flows() {
        let mock = MockTransport::new();
        assert_eq!(mock.link_state(), LinkState::Unlinked);

        mock.script_qr("qr-payload-1", 60);
        mock.script_qr("qr-payload-2", 20);
        mock.script_pair_code("WXYZ5678", 180);

        let mut events = mock.events();
        let mut watch = mock.watch_link_state();

        mock.connect(Path::new("/tmp/mock-wa.db")).await.unwrap();
        assert_eq!(mock.link_state(), LinkState::Pairing);
        watch.changed().await.unwrap();
        assert_eq!(*watch.borrow(), LinkState::Pairing);

        // Sends before linking must fail with NotLinked.
        let peer = Jid::parse("15559990000@s.whatsapp.net").unwrap();
        let err = mock.send_text(&peer, "too early", None).await.unwrap_err();
        assert!(matches!(err, TransportError::NotLinked));

        // Request phone-number pairing code while in Pairing state.
        let code = mock.request_pair_code("+1 (555) 111-2222").await.unwrap();
        assert_eq!(code.code, "WXYZ5678");

        // Complete pairing.
        let me = Jid::parse("15551112222@s.whatsapp.net").unwrap();
        mock.complete_pairing(me.clone());
        assert_eq!(mock.link_state(), LinkState::Linked { jid: me.clone() });

        // Verify strict event ordering: Pairing -> QR1 -> QR2 -> PairCode -> Linked.
        let e1 = events.next().await.unwrap();
        let e2 = events.next().await.unwrap();
        let e3 = events.next().await.unwrap();
        let e4 = events.next().await.unwrap();
        let e5 = events.next().await.unwrap();
        assert_eq!(
            e1,
            TransportEvent::LinkStateChanged {
                state: LinkState::Pairing
            }
        );
        assert_eq!(
            e2,
            TransportEvent::QrCode(QrCode {
                code: "qr-payload-1".into(),
                timeout_secs: 60
            })
        );
        assert_eq!(
            e3,
            TransportEvent::QrCode(QrCode {
                code: "qr-payload-2".into(),
                timeout_secs: 20
            })
        );
        assert_eq!(
            e4,
            TransportEvent::PairCode(PairCode {
                code: "WXYZ5678".into(),
                timeout_secs: 180
            })
        );
        assert_eq!(
            e5,
            TransportEvent::LinkStateChanged {
                state: LinkState::Linked { jid: me }
            }
        );

        // Disconnect and unlink transitions.
        mock.disconnect().await.unwrap();
        assert!(matches!(mock.link_state(), LinkState::Disconnected { .. }));
        mock.unlink().await.unwrap();
        assert_eq!(mock.link_state(), LinkState::Unlinked);
    }

    #[tokio::test]
    async fn send_echo_reactions_receipts_typing_and_media() {
        let me = Jid::parse("15551112222@s.whatsapp.net").unwrap();
        let peer = Jid::parse("15559990000@s.whatsapp.net").unwrap();
        let mock = MockTransport::new().with_saved_session(me);
        mock.set_echo_sends(true);
        mock.seed_media("/v/t62/test", b"hello-bytes".to_vec());

        let mut events = mock.events();
        mock.connect(Path::new("/tmp/mock-wa.db")).await.unwrap();

        // Drain initial Linked event.
        assert!(matches!(
            events.next().await.unwrap(),
            TransportEvent::LinkStateChanged {
                state: LinkState::Linked { .. }
            }
        ));

        let reply_ctx = ReplyTo {
            message_id: MessageId::new("ORIG-1"),
            sender: Some(peer.clone()),
            quoted_text: Some("hi".into()),
        };
        let sent_id = mock
            .send_text(&peer, "pong", Some(&reply_ctx))
            .await
            .unwrap();

        // Echoed outbound message arrives in order on the event stream.
        match events.next().await.unwrap() {
            TransportEvent::Message(msg) => {
                assert_eq!(msg.id, sent_id);
                assert_eq!(msg.chat, peer);
                assert_eq!(msg.chat_kind, ChatKind::Direct);
                assert!(msg.from_me);
                assert_eq!(msg.text.as_deref(), Some("pong"));
                assert_eq!(msg.reply_to.as_ref(), Some(&reply_ctx));
            }
            other => panic!("expected echoed message, got {other:?}"),
        }

        // Exercise remaining trait methods.
        let media_id = mock
            .send_media(
                &peer,
                MediaAttachment {
                    kind: MediaKind::Document,
                    mime: "text/plain".into(),
                    bytes: b"payload".to_vec(),
                    file_name: Some("note.txt".into()),
                    caption: Some("see attached".into()),
                    voice_note: false,
                    duration_secs: None,
                    waveform: None,
                    reply_to: None,
                },
            )
            .await
            .unwrap();

        let target = MessageTarget {
            chat: peer.clone(),
            id: media_id.clone(),
            sender: None,
            from_me: true,
        };
        mock.send_reaction(&target, "🔥").await.unwrap();
        mock.mark_read(&peer, None, std::slice::from_ref(&sent_id))
            .await
            .unwrap();
        mock.typing(&peer, TypingState::Composing).await.unwrap();

        let downloaded = mock
            .download_media(&MediaRef {
                kind: MediaKind::Document,
                mime: Some("text/plain".into()),
                file_name: None,
                caption: None,
                file_length: Some(11),
                voice_note: false,
                duration_secs: None,
                direct_path: Some("/v/t62/test".into()),
                url: None,
                media_key_b64: None,
                file_sha256_b64: None,
                file_enc_sha256_b64: None,
            })
            .await
            .unwrap();
        assert_eq!(downloaded, b"hello-bytes");

        // Verify recorded ops include every call in order.
        let ops = mock.ops();
        assert_eq!(ops.len(), 6);
        assert!(matches!(ops[0], RecordedOp::Connect(_)));
        assert!(matches!(ops[1], RecordedOp::SendText { .. }));
        assert!(matches!(ops[2], RecordedOp::SendMedia { len: 7, .. }));
        assert!(matches!(ops[3], RecordedOp::SendReaction { .. }));
        assert!(matches!(ops[4], RecordedOp::MarkRead { .. }));
        assert!(matches!(
            ops[5],
            RecordedOp::Typing {
                state: TypingState::Composing,
                ..
            }
        ));
    }

    /// Spike regression: sending to `14092230336@s.whatsapp.net` with a receipt
    /// returning from `11163324698812@lid` resolves to the exact same canonical
    /// user identity in both directions.
    #[tokio::test]
    async fn lid_pn_resolution_maps_same_user() {
        let pn = Jid::parse("14092230336@s.whatsapp.net").unwrap();
        let lid = Jid::parse("11163324698812@lid").unwrap();
        let lid_with_device = Jid::parse("11163324698812:4@lid").unwrap();
        let mock = MockTransport::new();
        mock.seed_lid_pn(&lid, &pn);

        assert_eq!(mock.resolve_phone(&lid).await.unwrap(), Some(pn.clone()));
        assert_eq!(
            mock.resolve_phone(&lid_with_device).await.unwrap(),
            Some(pn.clone())
        );
        assert_eq!(mock.resolve_phone(&pn).await.unwrap(), Some(pn.clone()));
        assert_eq!(mock.resolve_lid(&pn).await.unwrap(), Some(lid.clone()));
        assert_eq!(mock.resolve_lid(&lid).await.unwrap(), Some(lid.clone()));
        assert_eq!(mock.canonical_jid(&lid).await.unwrap(), pn);
        assert_eq!(mock.canonical_jid(&pn).await.unwrap(), pn);
        assert_eq!(pn.to_e164().as_deref(), Some("+14092230336"));
        assert_eq!(lid.to_e164(), None);

        let unknown = Jid::parse("99999999999999@lid").unwrap();
        assert_eq!(mock.resolve_phone(&unknown).await.unwrap(), None);
        assert_eq!(mock.canonical_jid(&unknown).await.unwrap(), unknown);
    }
}
