//! Pure-Rust [`WhatsAppTransport`] backend built on `whatsapp-rust` 0.8.0.
//!
//! Enabled by the `backend-whatsapp-rust` Cargo feature (on by default).
//! Uses `whatsapp-rust`'s `sqlite-storage` feature WITHOUT `sqlite-storage-bundled`
//! so Diesel links against the workspace's vendored `libsqlite3-sys 0.36`
//! (`vendor/libsqlite3-sys`) instead of pulling a conflicting `0.40`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};
use whatsapp_rust::bot::{Bot, BotRunOutcome};
use whatsapp_rust::client::Client;
use whatsapp_rust::download::{DownloadLimits, DownloadParams};
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::proto_helpers::{MessageBuilderExt, MessageExt};
use whatsapp_rust::protobuf::MessageField;
use whatsapp_rust::store::SqliteStore;
use whatsapp_rust::wacore::download::MediaType;
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::wacore::store::traits::DeviceStore;
use whatsapp_rust::wacore::types::events::{
    self as wa_events, Event, EventHandler, EventInterest, EventKind, Subscription,
};
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::wacore_binary::jid::Jid as WaJid;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{ChatActivity, ChatStateEvent};

use crate::transport::{
    ChatKind, InboundMessage, InboundReaction, InboundReceipt, Jid, LinkState, MediaAttachment,
    MediaKind, MediaRef, MessageId, MessageTarget, PairCode, QrCode, ReceiptKind, ReplyTo, Result,
    TransportError, TransportEvent, TypingEvent, TypingState, WhatsAppTransport,
};

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct ActiveSession {
    client: Arc<Client>,
    run_done_rx: oneshot::Receiver<BotRunOutcome>,
    run_watcher: tokio::task::JoinHandle<()>,
    _chatstate_sub: Subscription,
}

impl ActiveSession {
    async fn shutdown(self) {
        let report = self.client.shutdown().await;
        let run = tokio::time::timeout(std::time::Duration::from_secs(5), self.run_done_rx).await;
        self.run_watcher.abort();
        tracing::debug!(?report, ?run, "whatsapp-rust session shut down");
    }
}

/// Synchronous raw event handler for terminal/lifecycle events.
///
/// `BotBuilder::on_event` delivers events asynchronously through
/// `CallbackEventHandler`, which immediately cancels pending queued events
/// when `client.shutdown()` fires (as `whatsapp-rust` does right after
/// dispatching `Event::PairingQrCodesExhausted`). Handling lifecycle events
/// synchronously on the event bus ensures QR exhaustion, pairing refusals,
/// and logouts always reach the supervisor before shutdown tears down async
/// callback workers.
struct LifecycleHandler {
    inner: Arc<Inner>,
    session_gen: u64,
}

impl EventHandler for LifecycleHandler {
    fn handle_event(&self, event: Arc<Event>) {
        if !self.inner.is_current_session(self.session_gen) {
            return;
        }
        handle_lifecycle_event(&self.inner, &event);
    }

    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::PairingQrCodesExhausted,
            EventKind::PairError,
            EventKind::QrScannedWithoutMultidevice,
            EventKind::LoggedOut,
            EventKind::ConnectFailure,
            EventKind::ClientOutdated,
            EventKind::StreamReplaced,
            EventKind::Disconnected,
        ])
    }
}

struct Inner {
    device_name: String,
    session: AsyncMutex<Option<ActiveSession>>,
    session_gen: AtomicU64,
    state_tx: watch::Sender<LinkState>,
    state_rx: watch::Receiver<LinkState>,
    event_sink: StdMutex<Option<mpsc::UnboundedSender<TransportEvent>>>,
    qr_sink: StdMutex<Option<mpsc::UnboundedSender<QrCode>>>,
    latest_qr: StdMutex<Option<QrCode>>,
    store_path: StdMutex<Option<PathBuf>>,
}

impl Inner {
    fn next_session_gen(&self) -> u64 {
        self.session_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_current_session(&self, session_gen: u64) -> bool {
        self.session_gen.load(Ordering::SeqCst) == session_gen
    }
    fn set_state(&self, state: LinkState) {
        if *self.state_rx.borrow() != state {
            let _ = self.state_tx.send(state.clone());
            self.emit(TransportEvent::LinkStateChanged { state });
        }
    }

    fn force_state(&self, state: LinkState) {
        let _ = self.state_tx.send(state.clone());
        self.emit(TransportEvent::LinkStateChanged { state });
    }

    fn emit(&self, event: TransportEvent) {
        if let Some(sink) = lock(&self.event_sink).as_ref() {
            let _ = sink.send(event);
        }
    }

    fn emit_qr(&self, qr: QrCode) {
        *lock(&self.latest_qr) = Some(qr.clone());
        if let Some(sink) = lock(&self.qr_sink).as_ref() {
            let _ = sink.send(qr.clone());
        }
        self.emit(TransportEvent::QrCode(qr));
    }

    fn clear_qr_stream(&self) {
        *lock(&self.latest_qr) = None;
        lock(&self.qr_sink).take();
    }
}

/// Pure-Rust [`WhatsAppTransport`] backed by `whatsapp-rust`.
#[derive(Clone)]
pub struct WaRsTransport {
    inner: Arc<Inner>,
}

impl Default for WaRsTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for WaRsTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaRsTransport")
            .field("link_state", &self.link_state())
            .field("store_path", &*lock(&self.inner.store_path))
            .finish_non_exhaustive()
    }
}

/// Default linked-device display name shown on the phone.
pub const DEFAULT_DEVICE_NAME: &str = "theuth";

impl WaRsTransport {
    /// Creates an idle [`WaRsTransport`] using the default device name (`"theuth"`).
    /// Call [`WhatsAppTransport::connect`] with a SQLite database path to open
    /// the store and connect.
    #[must_use]
    pub fn new() -> Self {
        Self::with_device_name(DEFAULT_DEVICE_NAME)
    }

    /// Creates an idle [`WaRsTransport`] whose companion device appears on the
    /// phone as `device_name` with a desktop platform type.
    #[must_use]
    pub fn with_device_name(device_name: impl Into<String>) -> Self {
        let name = device_name.into();
        let device_name = if name.trim().is_empty() {
            DEFAULT_DEVICE_NAME.to_owned()
        } else {
            name
        };
        let (state_tx, state_rx) = watch::channel(LinkState::Unlinked);
        Self {
            inner: Arc::new(Inner {
                device_name,
                session: AsyncMutex::new(None),
                session_gen: AtomicU64::new(0),
                state_tx,
                state_rx,
                event_sink: StdMutex::new(None),
                qr_sink: StdMutex::new(None),
                latest_qr: StdMutex::new(None),
                store_path: StdMutex::new(None),
            }),
        }
    }

    /// Configured companion device display name.
    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.inner.device_name
    }

    async fn client(&self) -> Result<Arc<Client>> {
        let guard = self.inner.session.lock().await;
        guard
            .as_ref()
            .map(|s| s.client.clone())
            .ok_or(TransportError::NotOpen)
    }

    async fn linked_client(&self) -> Result<Arc<Client>> {
        let client = self.client().await?;
        if !client.is_logged_in() {
            return Err(TransportError::NotLinked);
        }
        Ok(client)
    }
}

#[async_trait]
impl WhatsAppTransport for WaRsTransport {
    async fn has_saved_session(&self, store_path: &Path) -> Result<bool> {
        if !store_path.exists() {
            return Ok(false);
        }
        let db_url = store_path.to_string_lossy().into_owned();
        let backend = SqliteStore::open(&db_url)
            .await
            .map_err(|e| TransportError::Store(format!("open sqlite store `{db_url}`: {e}")))?;
        let device = DeviceStore::load(&backend)
            .await
            .map_err(|e| TransportError::Store(format!("load device `{db_url}`: {e}")))?;
        Ok(device.is_some_and(|d| d.is_registered() || d.lid.is_some()))
    }

    async fn connect(&self, store_path: &Path) -> Result<()> {
        if let Some(parent) = store_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| TransportError::Store(format!("create store dir: {e}")))?;
        }

        // Tear down any previous session cleanly before opening a new one.
        let session_gen = self.inner.next_session_gen();
        if let Some(prev) = self.inner.session.lock().await.take() {
            prev.shutdown().await;
        }

        let db_url = store_path.to_string_lossy().into_owned();
        let backend = SqliteStore::open(&db_url)
            .await
            .map_err(|e| TransportError::Store(format!("open sqlite store `{db_url}`: {e}")))?;
        *lock(&self.inner.store_path) = Some(store_path.to_path_buf());

        let inner_ev = self.inner.clone();
        let inner_lifecycle = self.inner.clone();
        let device_props = DevicePropsOverride::new()
            .with_os(self.inner.device_name.clone())
            .with_platform_type(wa::device_props::PlatformType::DESKTOP);
        let bot = Bot::builder()
            .with_backend(backend)
            .with_device_props(device_props)
            .with_event_handler(LifecycleHandler {
                inner: inner_lifecycle,
                session_gen,
            })
            .on_event(move |event, client| {
                let inner = inner_ev.clone();
                async move {
                    if !inner.is_current_session(session_gen) {
                        return;
                    }
                    handle_wa_event(&inner, &event, &client).await;
                }
            })
            .build()
            .await
            .map_err(|e| TransportError::Backend(format!("build whatsapp-rust bot: {e}")))?;

        let client = bot.client();
        let inner_cs = self.inner.clone();
        let chatstate_sub =
            client.subscribe_chatstate_handler(Arc::new(move |cs: ChatStateEvent| {
                if !inner_cs.is_current_session(session_gen) {
                    return;
                }
                inner_cs.emit(TransportEvent::Typing(TypingEvent {
                    chat: wa_jid_to_neutral(&cs.chat),
                    sender: cs.participant.as_ref().map(wa_jid_to_neutral),
                    state: map_chat_activity_in(cs.state),
                }));
            }));

        // Only enter Pairing immediately when the store has no saved companion
        // identity. When a saved identity exists, wait for `Event::Connected`
        // (or `Event::LoggedOut` / `Event::ConnectFailure` if revoked on the phone)
        // rather than emitting `Disconnected` synchronously during `connect()`.
        if !client.is_logged_in() && client.pn().is_none() && client.lid().is_none() {
            self.inner.set_state(LinkState::Pairing);
        }

        let handle = bot.spawn();
        let (run_done_tx, run_done_rx) = oneshot::channel();
        let inner_exit = self.inner.clone();
        let run_watcher = tokio::spawn(async move {
            let outcome = handle.await;
            if inner_exit.is_current_session(session_gen) {
                tracing::info!(?outcome, "whatsapp-rust client run loop exited");
                inner_exit.clear_qr_stream();
                let already_ended = matches!(
                    *inner_exit.state_rx.borrow(),
                    LinkState::Disconnected { .. } | LinkState::Unlinked
                );
                if !already_ended {
                    inner_exit.set_state(LinkState::Disconnected {
                        reason: Some(format!("client run loop exited: {outcome:?}")),
                    });
                }
            }
            let _ = run_done_tx.send(outcome);
        });
        *self.inner.session.lock().await = Some(ActiveSession {
            client,
            run_done_rx,
            run_watcher,
            _chatstate_sub: chatstate_sub,
        });
        Ok(())
    }

    async fn disconnect(&self) -> Result<()> {
        let _ = self.inner.next_session_gen();
        let active = self.inner.session.lock().await.take();
        self.inner.clear_qr_stream();
        if let Some(session) = active {
            session.shutdown().await;
        }
        self.inner.set_state(LinkState::Disconnected {
            reason: Some("requested".into()),
        });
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
        if let Some(latest) = lock(&self.inner.latest_qr).clone() {
            let _ = tx.send(latest);
        }
        *lock(&self.inner.qr_sink) = Some(tx);
        futures::stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|qr| (qr, rx)) },
        )
        .boxed()
    }

    async fn request_pair_code(&self, phone_number: &str) -> Result<PairCode> {
        let client = self.client().await?;
        let digits: String = phone_number.chars().filter(char::is_ascii_digit).collect();
        if digits.len() < 7 || digits.len() > 15 {
            return Err(TransportError::InvalidArgument(format!(
                "invalid phone number `{phone_number}`"
            )));
        }
        let opts = PairCodeOptions {
            phone_number: digits,
            show_push_notification: true,
            ..Default::default()
        };
        let code = client
            .pair_with_code(opts)
            .await
            .map_err(|e| TransportError::Pairing(format!("pair_with_code: {e}")))?;
        Ok(PairCode {
            code,
            timeout_secs: 180,
        })
    }

    fn events(&self) -> BoxStream<'static, TransportEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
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
        let client = self.linked_client().await?;
        let wa_to = parse_wa_jid(to)?;
        let sent = match reply_to {
            None => client
                .send_text(&wa_to, text)
                .await
                .map_err(|e| TransportError::Backend(format!("send_text: {e}")))?,
            Some(reply) => {
                let ctx = build_context_info(reply);
                let msg = wa::Message::text_with_context(text, ctx);
                client
                    .send_message(&wa_to, msg)
                    .await
                    .map_err(|e| TransportError::Backend(format!("send_message (reply): {e}")))?
            }
        };
        Ok(MessageId::new(sent.message_id.as_str()))
    }

    async fn send_media(&self, to: &Jid, media: MediaAttachment) -> Result<MessageId> {
        let client = self.linked_client().await?;
        let wa_to = parse_wa_jid(to)?;
        let MediaAttachment {
            kind,
            mime,
            bytes,
            file_name,
            caption,
            voice_note,
            duration_secs,
            waveform,
            reply_to,
        } = media;
        let wa_media_type = map_media_kind_out(kind);
        let upload = client
            .upload(bytes, wa_media_type, Default::default())
            .await
            .map_err(|e| TransportError::Backend(format!("upload media: {e}")))?;

        let context_info = reply_to
            .as_ref()
            .map(|r| MessageField::some(build_context_info(r)))
            .unwrap_or_default();

        let msg = build_media_message(
            MediaMeta {
                kind,
                mime,
                file_name,
                caption,
                voice_note,
                duration_secs,
                waveform,
            },
            upload.into(),
            context_info,
        );
        let sent = client
            .send_message(&wa_to, msg)
            .await
            .map_err(|e| TransportError::Backend(format!("send media message: {e}")))?;
        Ok(MessageId::new(sent.message_id.as_str()))
    }

    async fn download_media(&self, media: &MediaRef) -> Result<Vec<u8>> {
        let client = self.linked_client().await?;
        let direct_path = media.direct_path.as_deref().ok_or_else(|| {
            TransportError::InvalidArgument("media ref missing direct_path".into())
        })?;
        let media_key = decode_b64_field(media.media_key_b64.as_deref(), "media_key_b64")?;
        let file_sha256 = decode_b64_field(media.file_sha256_b64.as_deref(), "file_sha256_b64")?;
        let file_enc_sha256 =
            decode_b64_field(media.file_enc_sha256_b64.as_deref(), "file_enc_sha256_b64")?;
        let file_length = media.file_length.ok_or_else(|| {
            TransportError::InvalidArgument("media ref missing file_length".into())
        })?;

        let params = DownloadParams::encrypted(
            direct_path,
            &media_key,
            &file_sha256,
            &file_enc_sha256,
            file_length,
            map_media_kind_out(media.kind),
        )
        .map_err(|e| TransportError::InvalidArgument(format!("download params: {e}")))?;

        client
            .download(&params, DownloadLimits::default())
            .await
            .map_err(|e| TransportError::Backend(format!("download media: {e}")))
    }

    async fn send_reaction(&self, target: &MessageTarget, emoji: &str) -> Result<MessageId> {
        let client = self.linked_client().await?;
        let wa_chat = parse_wa_jid(&target.chat)?;
        let mut key = wa::MessageKey::default();
        key.remote_jid = Some(target.chat.as_str().to_owned());
        key.from_me = Some(target.from_me);
        key.id = Some(target.id.as_str().to_owned());
        key.participant = target.sender.as_ref().map(|s| s.as_str().to_owned());

        let sent = client
            .send_reaction_raw(wa_chat, key, emoji)
            .await
            .map_err(|e| TransportError::Backend(format!("send_reaction: {e}")))?;
        Ok(MessageId::new(sent.message_id.as_str()))
    }

    async fn mark_read(
        &self,
        chat: &Jid,
        sender: Option<&Jid>,
        message_ids: &[MessageId],
    ) -> Result<()> {
        if message_ids.is_empty() {
            return Ok(());
        }
        let client = self.linked_client().await?;
        let wa_chat = parse_wa_jid(chat)?;
        let wa_sender = sender.map(parse_wa_jid).transpose()?;
        let id_refs: Vec<&str> = message_ids.iter().map(MessageId::as_str).collect();
        client
            .mark_as_read(&wa_chat, wa_sender.as_ref(), &id_refs)
            .await
            .map_err(|e| TransportError::Backend(format!("mark_as_read: {e}")))
    }

    async fn typing(&self, to: &Jid, state: TypingState) -> Result<()> {
        let client = self.linked_client().await?;
        let wa_to = parse_wa_jid(to)?;
        client
            .chatstate()
            .send(&wa_to, map_chat_activity_out(state))
            .await
            .map_err(|e| TransportError::Backend(format!("chatstate: {e}")))
    }

    async fn resolve_phone(&self, jid: &Jid) -> Result<Option<Jid>> {
        if jid.is_phone() {
            return Ok(Some(jid.to_bare()));
        }
        if !jid.is_lid() {
            return Ok(None);
        }
        let client = self.client().await?;
        let wa_jid = parse_wa_jid(jid)?;
        let entry = client
            .get_lid_pn_entry(&wa_jid)
            .await
            .map_err(|e| TransportError::Store(format!("resolve_phone({jid}): {e}")))?;
        Ok(entry
            .filter(|e| !e.phone_number.is_empty())
            .map(|e| Jid::from_raw(format!("{}@{}", e.phone_number, Jid::USER_SERVER))))
    }

    async fn resolve_lid(&self, jid: &Jid) -> Result<Option<Jid>> {
        if jid.is_lid() {
            return Ok(Some(jid.to_bare()));
        }
        if !jid.is_phone() {
            return Ok(None);
        }
        let client = self.client().await?;
        let wa_jid = parse_wa_jid(jid)?;
        let entry = client
            .get_lid_pn_entry(&wa_jid)
            .await
            .map_err(|e| TransportError::Store(format!("resolve_lid({jid}): {e}")))?;
        Ok(entry
            .filter(|e| !e.lid.is_empty())
            .map(|e| Jid::from_raw(format!("{}@{}", e.lid, Jid::LID_SERVER))))
    }

    async fn unlink(&self) -> Result<()> {
        let _ = self.inner.next_session_gen();
        let active = self.inner.session.lock().await.take();
        self.inner.clear_qr_stream();
        if let Some(session) = active {
            let released = session.client.store_release();
            let report = session.client.logout().await;
            tracing::info!(?report, "whatsapp-rust companion logout finished");
            session.run_watcher.abort();
            drop(session);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), released.wait()).await;
        }
        if let Some(path) = lock(&self.inner.store_path).clone() {
            remove_sqlite_files(&path)?;
        }
        self.inner.set_state(LinkState::Unlinked);
        Ok(())
    }
}

fn handle_lifecycle_event(inner: &Inner, event: &Event) {
    match event {
        Event::PairingQrCodesExhausted(ex) => {
            tracing::info!(
                disconnected = ex.disconnected,
                "whatsapp QR pairing codes exhausted"
            );
            inner.clear_qr_stream();
            inner.set_state(LinkState::Disconnected {
                reason: Some("QR pairing codes exhausted".into()),
            });
        }
        Event::PairError(err) => {
            tracing::warn!(error = %err.error, "whatsapp pairing failed");
            inner.clear_qr_stream();
            inner.emit(TransportEvent::PairingRefused {
                reason: err.error.clone(),
            });
        }
        Event::QrScannedWithoutMultidevice(_) => {
            tracing::warn!("whatsapp QR scanned on phone without multi-device support");
            inner.clear_qr_stream();
            inner.emit(TransportEvent::PairingRefused {
                reason: "phone does not have multi-device enabled".into(),
            });
        }
        Event::Disconnected(d) => {
            inner.set_state(LinkState::Disconnected {
                reason: Some(format!("{:?}", d.reason)),
            });
        }
        Event::LoggedOut(logout) => {
            tracing::warn!(reason = ?logout.reason, "whatsapp session logged out");
            inner.clear_qr_stream();
            inner.force_state(LinkState::Unlinked);
        }
        Event::ConnectFailure(fail) => {
            tracing::warn!(reason = ?fail.reason, message = ?fail.message, "whatsapp connect failure");
            if fail.reason.is_logged_out() {
                inner.clear_qr_stream();
                inner.force_state(LinkState::Unlinked);
            } else if matches!(*inner.state_rx.borrow(), LinkState::Pairing)
                && !fail.reason.should_reconnect()
            {
                let reason = match &fail.message {
                    Some(msg) if !msg.is_empty() => format!("{:?}: {msg}", fail.reason),
                    _ => format!("{:?}", fail.reason),
                };
                inner.clear_qr_stream();
                inner.emit(TransportEvent::PairingRefused { reason });
            } else {
                inner.set_state(LinkState::Disconnected {
                    reason: Some(format!("{:?}", fail.reason)),
                });
            }
        }
        Event::StreamReplaced(_) => {
            tracing::warn!("whatsapp stream replaced by another client");
            inner.set_state(LinkState::Disconnected {
                reason: Some("stream replaced".into()),
            });
        }
        Event::ClientOutdated(_) => {
            tracing::error!("whatsapp client version outdated (405)");
            if matches!(*inner.state_rx.borrow(), LinkState::Pairing) {
                inner.clear_qr_stream();
                inner.emit(TransportEvent::PairingRefused {
                    reason: "client outdated (405)".into(),
                });
            } else {
                inner.set_state(LinkState::Disconnected {
                    reason: Some("client outdated".into()),
                });
            }
        }
        _ => {}
    }
}

async fn handle_wa_event(inner: &Inner, event: &Event, client: &Client) {
    match event {
        Event::PairingQrCode(qr) => {
            inner.set_state(LinkState::Pairing);
            inner.emit_qr(QrCode {
                code: qr.code.clone(),
                timeout_secs: qr.timeout.as_secs(),
            });
        }
        Event::PairingCode(pc) => {
            inner.emit(TransportEvent::PairCode(PairCode {
                code: pc.code.clone(),
                timeout_secs: pc.timeout.as_secs(),
            }));
        }
        Event::PairSuccess(info) => {
            inner.clear_qr_stream();
            inner.set_state(LinkState::Linked {
                jid: wa_jid_to_neutral(&info.id).to_bare(),
            });
        }
        Event::Connected(_) => {
            inner.clear_qr_stream();
            let jid = client
                .pn()
                .or_else(|| client.lid())
                .map(|j| wa_jid_to_neutral(&j).to_bare())
                .unwrap_or_else(|| Jid::from_raw("unknown@s.whatsapp.net"));
            inner.set_state(LinkState::Linked { jid });
        }
        Event::PairingCodeError(err) => {
            tracing::warn!(rejection = ?err.rejection, error = %err.error, "whatsapp pair-code error");
        }
        Event::PairingCodeRefresh(refresh) => {
            tracing::info!(
                force_manual = refresh.force_manual,
                "whatsapp pair-code refresh requested"
            );
        }
        Event::Messages(batch) => {
            for wa_events::InboundMessage { message, info, .. } in batch.iter() {
                dispatch_inbound_message(inner, client, message, info).await;
            }
        }
        Event::Receipt(receipt) => {
            let chat = wa_jid_to_neutral(&receipt.source.chat);
            let sender = wa_jid_to_neutral(&receipt.source.sender);
            let sender_alt = resolve_sender_alt(
                client,
                &receipt.source.sender,
                receipt.source.sender_alt.as_ref(),
            )
            .await;
            let chat_kind = if receipt.source.is_group {
                ChatKind::Group
            } else {
                ChatKind::Direct
            };
            let kind = map_receipt_type(&receipt.r#type);
            let message_ids = receipt
                .message_ids
                .iter()
                .map(|id| MessageId::new(id.as_str()))
                .collect();
            inner.emit(TransportEvent::Receipt(InboundReceipt {
                chat,
                sender,
                sender_alt,
                chat_kind,
                kind,
                message_ids,
                timestamp_ms: ts_to_u64(receipt.timestamp.as_millis()),
            }));
        }
        _ => {}
    }
}

fn map_receipt_type(rt: &ReceiptType) -> ReceiptKind {
    match rt {
        ReceiptType::Delivered => ReceiptKind::Delivered,
        ReceiptType::Read => ReceiptKind::Read,
        ReceiptType::ReadSelf => ReceiptKind::ReadSelf,
        ReceiptType::Played | ReceiptType::PlayedSelf => ReceiptKind::Played,
        ReceiptType::Sent | ReceiptType::Sender | ReceiptType::Inactive => ReceiptKind::ServerAck,
        ReceiptType::Other(raw) => match raw.as_str() {
            "" | "delivery" => ReceiptKind::Delivered,
            "read" => ReceiptKind::Read,
            "read-self" => ReceiptKind::ReadSelf,
            "played" | "played-self" => ReceiptKind::Played,
            "sent" | "sender" | "inactive" => ReceiptKind::ServerAck,
            _ => ReceiptKind::Other,
        },
        _ => ReceiptKind::Other,
    }
}

async fn resolve_sender_alt(
    client: &Client,
    sender: &WaJid,
    explicit_alt: Option<&WaJid>,
) -> Option<Jid> {
    if let Some(alt) = explicit_alt {
        let neutral = wa_jid_to_neutral(alt).to_bare();
        if !neutral.as_str().is_empty() {
            return Some(neutral);
        }
    }
    let entry = client.get_lid_pn_entry(sender).await.ok().flatten()?;
    if sender.server.is_lid_family() {
        (!entry.phone_number.is_empty())
            .then(|| Jid::from_raw(format!("{}@{}", entry.phone_number, Jid::USER_SERVER)))
    } else if sender.server.is_pn_family() {
        (!entry.lid.is_empty()).then(|| Jid::from_raw(format!("{}@{}", entry.lid, Jid::LID_SERVER)))
    } else {
        None
    }
}

async fn dispatch_inbound_message(
    inner: &Inner,
    client: &Client,
    message: &wa::Message,
    info: &whatsapp_rust::wacore::types::message::MessageInfo,
) {
    let base = message.get_base_message();
    let chat = wa_jid_to_neutral(&info.source.chat);
    let sender = wa_jid_to_neutral(&info.source.sender);
    let sender_alt =
        resolve_sender_alt(client, &info.source.sender, info.source.sender_alt.as_ref()).await;
    let chat_kind = if info.source.is_group {
        ChatKind::Group
    } else {
        ChatKind::Direct
    };
    let timestamp_ms = ts_to_u64(info.timestamp.as_millis());

    if let Some(rxn) = base.reaction_message.as_option() {
        let target_id = rxn
            .key
            .as_option()
            .and_then(|k| k.id.as_deref())
            .unwrap_or_default();
        let target_sender = rxn
            .key
            .as_option()
            .and_then(|k| k.participant.as_deref())
            .map(Jid::from_raw);
        let emoji = rxn.text.clone().unwrap_or_default();
        inner.emit(TransportEvent::Reaction(InboundReaction {
            chat,
            sender,
            sender_alt,
            chat_kind,
            target_id: MessageId::new(target_id),
            target_sender,
            emoji,
            timestamp_ms,
        }));
        return;
    }

    let text = message
        .text_content()
        .map(str::to_owned)
        .or_else(|| message.get_caption().map(str::to_owned));
    let media = extract_media_ref(base);
    if text.is_none() && media.is_none() {
        return;
    }

    let reply_to = extract_reply_to(base);
    let push_name = (!info.push_name.is_empty()).then(|| info.push_name.to_string());

    inner.emit(TransportEvent::Message(Box::new(InboundMessage {
        id: MessageId::new(info.id.as_str()),
        chat,
        sender,
        sender_alt,
        chat_kind,
        from_me: info.source.is_from_me,
        push_name,
        timestamp_ms,
        text,
        reply_to,
        media,
    })));
}

fn extract_reply_to(base: &wa::Message) -> Option<ReplyTo> {
    let ctx = base.context_info()?;
    let stanza_id = ctx.stanza_id.as_deref().filter(|s| !s.is_empty())?;
    let sender = ctx
        .participant
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(Jid::from_raw);
    let quoted_text = ctx
        .quoted_message
        .as_option()
        .and_then(|m| m.text_content().or_else(|| m.get_caption()))
        .map(str::to_owned);
    Some(ReplyTo {
        message_id: MessageId::new(stanza_id),
        sender,
        quoted_text,
    })
}

fn extract_media_ref(base: &wa::Message) -> Option<MediaRef> {
    if let Some(img) = base.image_message.as_option() {
        return Some(MediaRef {
            kind: MediaKind::Image,
            mime: img.mimetype.clone(),
            file_name: None,
            caption: img.caption.clone(),
            file_length: img.file_length,
            voice_note: false,
            duration_secs: None,
            direct_path: img.direct_path.clone(),
            url: img.url.clone(),
            media_key_b64: img.media_key.as_deref().map(|b| B64.encode(b)),
            file_sha256_b64: img.file_sha256.as_deref().map(|b| B64.encode(b)),
            file_enc_sha256_b64: img.file_enc_sha256.as_deref().map(|b| B64.encode(b)),
        });
    }
    if let Some(vid) = base.video_message.as_option() {
        return Some(MediaRef {
            kind: MediaKind::Video,
            mime: vid.mimetype.clone(),
            file_name: None,
            caption: vid.caption.clone(),
            file_length: vid.file_length,
            voice_note: false,
            duration_secs: vid.seconds,
            direct_path: vid.direct_path.clone(),
            url: vid.url.clone(),
            media_key_b64: vid.media_key.as_deref().map(|b| B64.encode(b)),
            file_sha256_b64: vid.file_sha256.as_deref().map(|b| B64.encode(b)),
            file_enc_sha256_b64: vid.file_enc_sha256.as_deref().map(|b| B64.encode(b)),
        });
    }
    if let Some(aud) = base.audio_message.as_option() {
        return Some(MediaRef {
            kind: MediaKind::Audio,
            mime: aud.mimetype.clone(),
            file_name: None,
            caption: None,
            file_length: aud.file_length,
            voice_note: aud.ptt.unwrap_or(false),
            duration_secs: aud.seconds,
            direct_path: aud.direct_path.clone(),
            url: aud.url.clone(),
            media_key_b64: aud.media_key.as_deref().map(|b| B64.encode(b)),
            file_sha256_b64: aud.file_sha256.as_deref().map(|b| B64.encode(b)),
            file_enc_sha256_b64: aud.file_enc_sha256.as_deref().map(|b| B64.encode(b)),
        });
    }
    if let Some(doc) = base.document_message.as_option() {
        return Some(MediaRef {
            kind: MediaKind::Document,
            mime: doc.mimetype.clone(),
            file_name: doc.file_name.clone(),
            caption: doc.caption.clone(),
            file_length: doc.file_length,
            voice_note: false,
            duration_secs: None,
            direct_path: doc.direct_path.clone(),
            url: doc.url.clone(),
            media_key_b64: doc.media_key.as_deref().map(|b| B64.encode(b)),
            file_sha256_b64: doc.file_sha256.as_deref().map(|b| B64.encode(b)),
            file_enc_sha256_b64: doc.file_enc_sha256.as_deref().map(|b| B64.encode(b)),
        });
    }
    if let Some(stk) = base.sticker_message.as_option() {
        return Some(MediaRef {
            kind: MediaKind::Sticker,
            mime: stk.mimetype.clone(),
            file_name: None,
            caption: None,
            file_length: stk.file_length,
            voice_note: false,
            duration_secs: None,
            direct_path: stk.direct_path.clone(),
            url: stk.url.clone(),
            media_key_b64: stk.media_key.as_deref().map(|b| B64.encode(b)),
            file_sha256_b64: stk.file_sha256.as_deref().map(|b| B64.encode(b)),
            file_enc_sha256_b64: stk.file_enc_sha256.as_deref().map(|b| B64.encode(b)),
        });
    }
    None
}

fn build_context_info(reply: &ReplyTo) -> wa::ContextInfo {
    let mut ctx = wa::ContextInfo::default();
    ctx.stanza_id = Some(reply.message_id.as_str().to_owned());
    ctx.participant = reply.sender.as_ref().map(|s| s.as_str().to_owned());
    if let Some(quoted) = &reply.quoted_text {
        ctx.quoted_message = MessageField::some(wa::Message::text(quoted));
    }
    ctx
}

struct MediaMeta {
    kind: MediaKind,
    mime: String,
    file_name: Option<String>,
    caption: Option<String>,
    voice_note: bool,
    duration_secs: Option<u32>,
    waveform: Option<Vec<u8>>,
}

struct UploadedMedia {
    url: String,
    direct_path: String,
    media_key: [u8; 32],
    file_enc_sha256: [u8; 32],
    file_sha256: [u8; 32],
    file_length: u64,
    media_key_timestamp: i64,
    streaming_sidecar: Option<Vec<u8>>,
}

impl From<whatsapp_rust::upload::UploadResponse> for UploadedMedia {
    fn from(u: whatsapp_rust::upload::UploadResponse) -> Self {
        Self {
            url: u.url,
            direct_path: u.direct_path,
            media_key: u.media_key,
            file_enc_sha256: u.file_enc_sha256,
            file_sha256: u.file_sha256,
            file_length: u.file_length,
            media_key_timestamp: u.media_key_timestamp,
            streaming_sidecar: u.streaming_sidecar,
        }
    }
}

fn build_media_message(
    media: MediaMeta,
    upload: UploadedMedia,
    context_info: MessageField<wa::ContextInfo>,
) -> wa::Message {
    let mut msg = wa::Message::default();
    match media.kind {
        MediaKind::Image => {
            let mut m = wa::message::ImageMessage::default();
            m.url = Some(upload.url);
            m.direct_path = Some(upload.direct_path);
            m.media_key = Some(upload.media_key.to_vec());
            m.file_sha256 = Some(upload.file_sha256.to_vec());
            m.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            m.file_length = Some(upload.file_length);
            m.media_key_timestamp = Some(upload.media_key_timestamp);
            m.mimetype = Some(media.mime);
            m.caption = media.caption;
            m.context_info = context_info;
            msg.image_message = MessageField::some(m);
        }
        MediaKind::Video => {
            let mut m = wa::message::VideoMessage::default();
            m.url = Some(upload.url);
            m.direct_path = Some(upload.direct_path);
            m.media_key = Some(upload.media_key.to_vec());
            m.file_sha256 = Some(upload.file_sha256.to_vec());
            m.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            m.file_length = Some(upload.file_length);
            m.media_key_timestamp = Some(upload.media_key_timestamp);
            m.mimetype = Some(media.mime);
            m.caption = media.caption;
            m.seconds = media.duration_secs;
            m.streaming_sidecar = upload.streaming_sidecar;
            m.context_info = context_info;
            msg.video_message = MessageField::some(m);
        }
        MediaKind::Audio => {
            let mut m = wa::message::AudioMessage::default();
            m.url = Some(upload.url);
            m.direct_path = Some(upload.direct_path);
            m.media_key = Some(upload.media_key.to_vec());
            m.file_sha256 = Some(upload.file_sha256.to_vec());
            m.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            m.file_length = Some(upload.file_length);
            m.media_key_timestamp = Some(upload.media_key_timestamp);
            m.mimetype = Some(media.mime);
            m.ptt = Some(media.voice_note);
            m.seconds = media.duration_secs;
            m.waveform = media.waveform;
            m.streaming_sidecar = upload.streaming_sidecar;
            m.context_info = context_info;
            msg.audio_message = MessageField::some(m);
        }
        MediaKind::Document => {
            let mut m = wa::message::DocumentMessage::default();
            m.url = Some(upload.url);
            m.direct_path = Some(upload.direct_path);
            m.media_key = Some(upload.media_key.to_vec());
            m.file_sha256 = Some(upload.file_sha256.to_vec());
            m.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            m.file_length = Some(upload.file_length);
            m.media_key_timestamp = Some(upload.media_key_timestamp);
            m.mimetype = Some(media.mime);
            m.file_name = media.file_name;
            m.caption = media.caption;
            m.context_info = context_info;
            msg.document_message = MessageField::some(m);
        }
        MediaKind::Sticker => {
            let mut m = wa::message::StickerMessage::default();
            m.url = Some(upload.url);
            m.direct_path = Some(upload.direct_path);
            m.media_key = Some(upload.media_key.to_vec());
            m.file_sha256 = Some(upload.file_sha256.to_vec());
            m.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            m.file_length = Some(upload.file_length);
            m.media_key_timestamp = Some(upload.media_key_timestamp);
            m.mimetype = Some(media.mime);
            m.context_info = context_info;
            msg.sticker_message = MessageField::some(m);
        }
    }
    msg
}

fn parse_wa_jid(jid: &Jid) -> Result<WaJid> {
    jid.as_str()
        .parse::<WaJid>()
        .map_err(|_| TransportError::InvalidJid(jid.as_str().to_owned()))
}

fn wa_jid_to_neutral(jid: &WaJid) -> Jid {
    Jid::from_raw(jid.to_string())
}

fn map_media_kind_out(kind: MediaKind) -> MediaType {
    match kind {
        MediaKind::Image => MediaType::Image,
        MediaKind::Video => MediaType::Video,
        MediaKind::Audio => MediaType::Audio,
        MediaKind::Document => MediaType::Document,
        MediaKind::Sticker => MediaType::Sticker,
    }
}

fn map_chat_activity_out(state: TypingState) -> ChatActivity {
    match state {
        TypingState::Composing => ChatActivity::Typing,
        TypingState::RecordingAudio => ChatActivity::RecordingAudio,
        TypingState::Paused => ChatActivity::Idle,
    }
}

fn map_chat_activity_in(activity: ChatActivity) -> TypingState {
    match activity {
        ChatActivity::Typing => TypingState::Composing,
        ChatActivity::RecordingAudio => TypingState::RecordingAudio,
        _ => TypingState::Paused,
    }
}

fn decode_b64_field(value: Option<&str>, name: &str) -> Result<Vec<u8>> {
    let raw = value
        .ok_or_else(|| TransportError::InvalidArgument(format!("media ref missing {name}")))?;
    B64.decode(raw)
        .map_err(|e| TransportError::InvalidArgument(format!("invalid base64 in {name}: {e}")))
}

fn ts_to_u64(millis: i64) -> u64 {
    u64::try_from(millis).unwrap_or(0)
}

/// Removes a SQLite database file and its `-wal`/`-shm` sidecars, ignoring
/// `NotFound` errors (mirrors `crates/signal`'s `delete_store`).
fn remove_sqlite_files(db_path: &Path) -> Result<()> {
    let base = db_path.as_os_str();
    let mut wal = base.to_os_string();
    wal.push("-wal");
    let mut shm = base.to_os_string();
    shm.push("-shm");
    for candidate in [
        db_path.to_path_buf(),
        PathBuf::from(wal),
        PathBuf::from(shm),
    ] {
        match std::fs::remove_file(&candidate) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(TransportError::Store(format!(
                    "remove `{}`: {e}",
                    candidate.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_store_opens_and_migrates_against_vendored_libsqlite3_sys() {
        let tmp = std::env::temp_dir().join(format!(
            "theuth-wa-spike-sqlite-test-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);
        let store = SqliteStore::open(&tmp.to_string_lossy())
            .await
            .expect("SqliteStore::open must succeed against vendor/libsqlite3-sys 0.36");
        drop(store);
        assert!(tmp.exists(), "sqlite db file should be created");
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(format!("{}-wal", tmp.display()));
        let _ = std::fs::remove_file(format!("{}-shm", tmp.display()));
    }

    #[tokio::test]
    async fn idle_transport_rejects_sends_with_not_open() {
        let t = WaRsTransport::new();
        assert_eq!(t.link_state(), LinkState::Unlinked);
        let peer = Jid::parse("15551234567@s.whatsapp.net").unwrap();
        let err = t.send_text(&peer, "hello", None).await.unwrap_err();
        assert!(matches!(err, TransportError::NotOpen));
    }

    #[test]
    fn jid_conversion_round_trips() {
        let neutral = Jid::parse("15551234567@s.whatsapp.net").unwrap();
        let wa = parse_wa_jid(&neutral).unwrap();
        assert_eq!(wa_jid_to_neutral(&wa), neutral);

        let group = Jid::parse("120363040237990503@g.us").unwrap();
        let wa_group = parse_wa_jid(&group).unwrap();
        assert_eq!(wa_jid_to_neutral(&wa_group), group);
    }

    #[test]
    fn media_ref_and_reply_extraction() {
        let mut img = wa::message::ImageMessage::default();
        img.mimetype = Some("image/png".into());
        img.caption = Some("chart".into());
        img.file_length = Some(1234);
        img.direct_path = Some("/v/t62.7118-24/xyz".into());
        img.media_key = Some(vec![7u8; 32]);
        img.file_sha256 = Some(vec![8u8; 32]);
        img.file_enc_sha256 = Some(vec![9u8; 32]);

        let mut ctx = wa::ContextInfo::default();
        ctx.stanza_id = Some("PREV-1".into());
        ctx.participant = Some("15550001111@s.whatsapp.net".into());
        ctx.quoted_message = MessageField::some(wa::Message::text("original"));
        img.context_info = MessageField::some(ctx);

        let mut msg = wa::Message::default();
        msg.image_message = MessageField::some(img);

        let media = extract_media_ref(&msg).expect("image ref");
        assert_eq!(media.kind, MediaKind::Image);
        assert_eq!(media.mime.as_deref(), Some("image/png"));
        assert_eq!(media.caption.as_deref(), Some("chart"));
        assert_eq!(media.file_length, Some(1234));
        assert_eq!(
            media.media_key_b64.as_deref(),
            Some(B64.encode([7u8; 32]).as_str())
        );

        let reply = extract_reply_to(&msg).expect("reply context");
        assert_eq!(reply.message_id, MessageId::new("PREV-1"));
        assert_eq!(
            reply.sender.as_ref().map(Jid::as_str),
            Some("15550001111@s.whatsapp.net")
        );
        assert_eq!(reply.quoted_text.as_deref(), Some("original"));
    }

    #[test]
    fn receipt_types_map_cleanly() {
        assert_eq!(
            map_receipt_type(&ReceiptType::Delivered),
            ReceiptKind::Delivered
        );
        assert_eq!(map_receipt_type(&ReceiptType::Read), ReceiptKind::Read);
        assert_eq!(
            map_receipt_type(&ReceiptType::ReadSelf),
            ReceiptKind::ReadSelf
        );
        assert_eq!(map_receipt_type(&ReceiptType::Played), ReceiptKind::Played);
        assert_eq!(
            map_receipt_type(&ReceiptType::PlayedSelf),
            ReceiptKind::Played
        );
        assert_eq!(map_receipt_type(&ReceiptType::Sent), ReceiptKind::ServerAck);
        assert_eq!(
            map_receipt_type(&ReceiptType::Sender),
            ReceiptKind::ServerAck
        );
        assert_eq!(
            map_receipt_type(&ReceiptType::Inactive),
            ReceiptKind::ServerAck
        );
        assert_eq!(
            map_receipt_type(&ReceiptType::Other("read".into())),
            ReceiptKind::Read
        );
        assert_eq!(
            map_receipt_type(&ReceiptType::Other("read-self".into())),
            ReceiptKind::ReadSelf
        );
        assert_eq!(
            map_receipt_type(&ReceiptType::Other("custom".into())),
            ReceiptKind::Other
        );
    }

    #[test]
    fn default_and_custom_device_names() {
        assert_eq!(WaRsTransport::new().device_name(), "theuth");
        assert_eq!(
            WaRsTransport::with_device_name("  ").device_name(),
            "theuth"
        );
        assert_eq!(
            WaRsTransport::with_device_name("theuth-office").device_name(),
            "theuth-office"
        );
    }

    #[test]
    fn build_audio_ptt_message_sets_seconds_and_waveform() {
        let upload = UploadedMedia {
            url: "https://mmg.whatsapp.net/v/t62/aud".into(),
            direct_path: "/v/t62/aud".into(),
            media_key: [1u8; 32],
            file_enc_sha256: [2u8; 32],
            file_sha256: [3u8; 32],
            file_length: 2048,
            media_key_timestamp: 1_700_000_000,
            streaming_sidecar: None,
        };
        let wf = vec![42u8; 64];
        let msg = build_media_message(
            MediaMeta {
                kind: MediaKind::Audio,
                mime: "audio/ogg; codecs=opus".into(),
                file_name: None,
                caption: None,
                voice_note: true,
                duration_secs: Some(7),
                waveform: Some(wf.clone()),
            },
            upload,
            MessageField::none(),
        );
        let aud = msg.audio_message.into_option().expect("audio_message");
        assert_eq!(aud.mimetype.as_deref(), Some("audio/ogg; codecs=opus"));
        assert_eq!(aud.ptt, Some(true));
        assert_eq!(aud.seconds, Some(7));
        assert_eq!(aud.waveform.as_deref(), Some(wf.as_slice()));
    }

    #[tokio::test]
    async fn has_saved_session_is_false_without_creating_db_or_for_unpaired_store() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("wa.db");
        let t = WaRsTransport::new();

        assert!(!t.has_saved_session(&db).await.unwrap());
        assert!(!db.exists(), "has_saved_session must not create wa.db");

        // An empty migrated store with no paired device is also false.
        let store = SqliteStore::open(&db.to_string_lossy()).await.unwrap();
        drop(store);
        assert!(db.exists());
        assert!(!t.has_saved_session(&db).await.unwrap());
    }

    #[tokio::test]
    async fn lifecycle_handler_surfaces_qr_exhaustion_and_pair_error_synchronously() {
        let t = WaRsTransport::new();
        let mut events = t.events();
        let session_gen = t.inner.next_session_gen();
        let handler = LifecycleHandler {
            inner: t.inner.clone(),
            session_gen,
        };
        t.inner.set_state(LinkState::Pairing);
        let _ = events.next().await;

        handler.handle_event(Arc::new(Event::PairingQrCodesExhausted(
            wa_events::PairingQrCodesExhausted::builder()
                .disconnected(true)
                .build(),
        )));
        let ev = events.next().await.expect("disconnected event");
        assert!(matches!(
            ev,
            TransportEvent::LinkStateChanged {
                state: LinkState::Disconnected { reason: Some(ref r) }
            } if r.contains("exhausted")
        ));

        handler.handle_event(Arc::new(Event::PairError(
            wa_events::PairError::builder()
                .id(WaJid::pn("15551234567"))
                .lid(WaJid::lid("1234567890"))
                .business_name(String::new())
                .platform("android".into())
                .error("server rejected pairing".into())
                .build(),
        )));
        let ev2 = events.next().await.expect("pairing refused event");
        assert_eq!(
            ev2,
            TransportEvent::PairingRefused {
                reason: "server rejected pairing".into(),
            }
        );
    }
}
