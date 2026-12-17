// `web_view_state` takes six positional params (209 §4.4) plus the connection's extensions; the
// RPC macro's generated server method trips the argument-count lint.
#![allow(clippy::too_many_arguments)]

use crate as artifact;
use agent::rpc_forward as forward;
use agent::rpc_support::RpcServerExt;
use artifact::rpc_support::artifact;
use artifact::search::ArtifactMatchContext;
use base64::Engine as _;
use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, SubscriptionResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use jsonrpsee::server::{PendingSubscriptionSink, SubscriptionMessage};
use jsonrpsee::types::ErrorObjectOwned;
use rpc_core::{ASK_FAILED, Server, failed, owner, send};
use runtime::SessionId;
use std::path::PathBuf;

/// Maximum raw bytes returned by a single `get_attachment_range` RPC call (4 MiB raw ≈ 5.3 MiB
/// base64, safely below the 64 MiB JSON-RPC frame cap).
pub const MAX_RANGE_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// Binary artifact payload returned by `artifact_bytes` (design 236 §6.3, contract §10).
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ArtifactBytes {
    /// Standard base64-encoded bytes.
    pub bytes: String,
    /// MIME type derived from the file extension (e.g. `model/gltf-binary`).
    pub mime: String,
}

/// Ranged chunk payload returned by `get_attachment_range` so remote/web/private clients can
/// stream and seek large media files without hitting the 64 MiB JSON-RPC frame cap.
#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AttachmentRange {
    /// Standard base64-encoded bytes for `[offset .. offset + len)`.
    pub bytes: String,
    /// MIME type derived from the file extension.
    pub mime: String,
    /// Byte offset where this chunk starts.
    pub offset: u64,
    /// Unencoded byte length of this chunk.
    pub len: u64,
    /// Total file size in bytes.
    pub total_bytes: u64,
    /// `true` when `offset + len >= total_bytes`.
    pub eof: bool,
}

/// Artifacts RPC methods owned by this plugin.
#[rpc_core_macros::rpc_descriptors(owner = "artifact", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ArtifactArtifactsApi {
    /// A client's answer to a `PagePreviewRequested` (120 §11.2): `Started`
    /// extends the wait, the first `Done`/`Failed` resolves it. `true` if the
    /// preview was still pending. 209 §4.4: with `session` (the request's), an
    /// answer for a preview another engine issued is forwarded to that session's owner.
    #[method(name = "answer_page_preview", with_extensions)]
    async fn answer_page_preview(
        &self,
        id: artifact::preview::PreviewId,
        answer: artifact::preview::PagePreviewAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
    /// A client's answer to a `FenceSnapshotRequested` (164 D3): `Started`
    /// extends the wait, the first `Done`/`Failed` resolves it. `true` while
    /// the request was pending. With `session` (the request's), an answer for
    /// a snapshot another engine issued is forwarded to that session's owner.
    #[method(name = "answer_fence_snapshot", with_extensions)]
    async fn answer_fence_snapshot(
        &self,
        id: artifact::snapshot::FenceSnapshotId,
        answer: artifact::snapshot::FenceSnapshotAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
    /// 209 D9: a client's report of one web view tile (address, title, loading), recorded for
    /// the `web_views` tool; `closed` forgets the tile. Forwarded to the session's owner when
    /// another engine owns it.
    #[method(name = "web_view_state", with_extensions)]
    async fn web_view_state(
        &self,
        session: SessionId,
        view: String,
        url: String,
        title: String,
        loading: bool,
        closed: Option<bool>,
    ) -> RpcResult<artifact::webview::WebViewStateReply>;
    /// 212 §2, §6: the text of a file a `show_file` tile shows (at most 2 MiB, `truncated`
    /// past that); `unchanged` with empty text when `if_mtime_ms` is still its mtime. Served for
    /// what the session showed in this engine lifetime or anything inside its working directory
    /// or repository, never a cell record; `not a shown file` otherwise. Forwarded to the
    /// session's owner.
    #[method(name = "file_view_read", with_extensions)]
    async fn file_view_read(
        &self,
        session: SessionId,
        path: String,
        if_mtime_ms: Option<u64>,
    ) -> RpcResult<artifact::codeview::FileViewText>;
    /// 212 §2: the unified patch a `show_diff` tile shows, recomputed now, with per-file
    /// numbers (text at most 1 MiB, then a truncation line). Authorized as `file_view_read`
    /// (`not a shown diff`); forwarded to the session's owner.
    #[method(name = "diff_view_read", with_extensions)]
    async fn diff_view_read(
        &self,
        session: SessionId,
        spec: artifact::codeview::DiffSpec,
    ) -> RpcResult<artifact::codeview::DiffViewText>;
    /// 212 §6: one item each time a shown file settles after a change (written, replaced,
    /// deleted, back). Authorized as `file_view_read`. The watch runs where the file is: a
    /// session owned by another engine is refused with `RUNS_ELSEWHERE` (the tile then polls
    /// `file_view_read` with `if_mtime_ms`).
    #[subscription(name = "subscribe_file_view", unsubscribe = "unsubscribe_file_view", item = artifact::codeview::FileViewChange, with_extensions)]
    async fn subscribe_file_view(&self, session: SessionId, path: String) -> SubscriptionResult;
    /// 209 D8, §4.4: a client's answer to a `WebViewCallRequested`: the first `Claimed` wins
    /// (later ones answer `false`) and binds the call to this connection; only that connection's
    /// `Done`/`Failed` resolves it (before any claim, only a `Failed` "stopped by the user" or
    /// "window closed"). `true` while the call was pending and the answer was taken. Owner
    /// connections only. `session` is the request's: an id another engine issued (the event came
    /// through the relay) is forwarded to that session's owner.
    #[method(name = "answer_web_view_call", with_extensions)]
    async fn answer_web_view_call(
        &self,
        id: artifact::webview::WebViewCallId,
        answer: artifact::webview::WebViewCallAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
    /// Cancel a harness-started OAuth flow that waits in a browser tile (the `flow` of its
    /// `OauthTile` event): the loopback listener closes and its port is free when this returns.
    /// `true` while the flow was waiting. Owner connections only.
    #[method(name = "oauth_cancel", with_extensions)]
    async fn oauth_cancel(&self, flow: String) -> RpcResult<bool>;
    /// A client's report about the tile of an OAuth flow: `closed` cancels it like
    /// `oauth_cancel`; `refused` (the IdP refused the embedded browser) or a `page` matching the
    /// engine's refusal table re-opens the same URL in the system browser on the same listener.
    /// `true` when the report did something. Owner connections only.
    #[method(name = "oauth_tile_report", with_extensions)]
    async fn oauth_tile_report(
        &self,
        flow: String,
        report: artifact::oauth_tile::OauthTileReport,
    ) -> RpcResult<bool>;
    /// A client's answer to a `LayoutCommandRequested`: resolves the pending layout tool call.
    /// Returns `true` if the command was still pending. Owner connections only; forwarded across
    /// the mesh to the session's owner when another engine issued the command.
    #[method(name = "answer_layout_command", with_extensions)]
    async fn answer_layout_command(
        &self,
        id: artifact::layout::LayoutCallId,
        answer: artifact::layout::LayoutCommandAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
    /// A UI media card's reply (`media:reply`) to a `media:control` request (`MediaControlRequested`).
    /// Returns `true` if the request was still pending. Forwarded to the session's owner when
    /// another engine issued the request.
    #[method(name = "media_control_reply", with_extensions)]
    async fn media_control_reply(
        &self,
        reply: artifact::media_control::MediaControlReply,
        session: Option<SessionId>,
    ) -> RpcResult<bool>;
    /// Read persisted W3C Web Annotation notes (`<artifact>.notes.json`) for a media card
    /// (`card` = artifact `call_id` or `id`).
    #[method(name = "media_notes_get", with_extensions)]
    async fn media_notes_get(
        &self,
        card: String,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>>;
    /// Replace all persisted W3C Web Annotation notes (`<artifact>.notes.json`) for a media card
    /// and broadcast `media:notes`.
    #[method(name = "media_notes_put", with_extensions)]
    async fn media_notes_put(
        &self,
        card: String,
        notes: Vec<artifact::media_notes::MediaNote>,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>>;
    /// Append (or update by id) W3C Web Annotation notes on a media card (`<artifact>.notes.json`)
    /// and broadcast `media:notes`.
    #[method(name = "media_notes_add", with_extensions)]
    async fn media_notes_add(
        &self,
        card: String,
        notes: Vec<artifact::media_notes::NewMediaNote>,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>>;
    /// 192: draw one fence through the 164 renderer (a connected desktop/web client) and
    /// return the PNG — the native companions' pictures. `width` is clamped to 240..=1200
    /// CSS px, `scale` to 1..=3. Read-only; guest peers are refused.
    #[method(name = "fence_snapshot", with_extensions)]
    async fn fence_snapshot(
        &self,
        lang: artifact::snapshot::FenceLang,
        source: String,
        width: u32,
        appearance: artifact::snapshot::Appearance,
        scale: u32,
    ) -> RpcResult<artifact::snapshot::FenceSnapshotReply>;
    /// Every artifact shown in `session` (`null` = every session), newest
    /// first; `descendants: true` (default `false`) widens to the session's
    /// subtree (35 §3.5). Optional `limit`, `after` (newer-than), and `before`
    /// (older-than) page by `(created_at DESC, rowid DESC)`; omitted returns
    /// every matching row.
    #[method(name = "list_artifacts", with_extensions)]
    async fn list_artifacts(
        &self,
        session: Option<SessionId>,
        descendants: Option<bool>,
        limit: Option<u32>,
        after: Option<artifact::Cursor>,
        before: Option<artifact::Cursor>,
    ) -> RpcResult<Vec<artifact::Artifact>>;
    /// Copy artifact `id`'s blob to `dest` (parent created; refuses to
    /// overwrite); returns the written path (35 §3.5). A private artifact
    /// needs its owning `session` (authorized, 51 §4.2).
    #[method(name = "export_artifact", with_extensions)]
    async fn export_artifact(
        &self,
        id: String,
        dest: PathBuf,
        session: Option<SessionId>,
    ) -> RpcResult<PathBuf>;
    /// The artifact record of one `show` call, for opening a search hit
    /// without listing everything; vanished record is an error (49 §4.2).
    /// A private record is served only to its tree's owner naming the
    /// `session` (authorized, 51 §4.2), as `get_attachment`.
    #[method(name = "get_artifact", with_extensions)]
    async fn get_artifact(
        &self,
        call_id: String,
        session: Option<SessionId>,
    ) -> RpcResult<artifact::Artifact>;
    /// The member listing of a `Kind::Archive` record (35 §3.2): paths,
    /// sizes and dates from the archive's headers, at most 5,000 entries
    /// (`truncated` past that). Rejects when the record vanished or the
    /// archive was unreadable at show time (no listing sidecar). A private
    /// record needs its owning `session`, as `get_artifact`.
    #[method(name = "get_artifact_listing", with_extensions)]
    async fn get_artifact_listing(
        &self,
        call_id: String,
        session: Option<SessionId>,
    ) -> RpcResult<artifact::archive::ArchiveListing>;
    /// Up to 2,000 characters of the artifact's indexed text around the
    /// occurrence `query` matches, with highlight ranges and content coverage;
    /// unavailable extraction is an error, never the live `origin` (49 §7).
    /// Durable records only: a private tree is never indexed (51 §4.5).
    #[method(name = "artifact_search_match")]
    async fn artifact_search_match(
        &self,
        call_id: String,
        query: String,
    ) -> RpcResult<ArtifactMatchContext>;
    /// Read a file the harness produced or stored, base64-encoded. Only
    /// paths under `<root>/{attachments,browser,computer,artifacts}` (after
    /// canonicalization) are served, where `<root>` is `data_dir`, or with
    /// `session` the tree's own root — a private tree's files are served to
    /// its owner only, and never without naming the session (51 §4.2).
    #[method(name = "get_attachment", with_extensions)]
    async fn get_attachment(&self, path: PathBuf, session: Option<SessionId>) -> RpcResult<String>;
    /// Read a byte range `[offset .. offset + len)` of a stored artifact or attachment as base64
    /// (clamped to [`MAX_RANGE_CHUNK_BYTES`] = 4 MiB per call) so remote/web/private clients can
    /// stream and seek large video/audio files without hitting the 64 MiB JSON-RPC frame cap.
    /// Enforces the exact same allowlist and private-session rules as `get_attachment`.
    #[method(name = "get_attachment_range", with_extensions)]
    async fn get_attachment_range(
        &self,
        path: PathBuf,
        offset: u64,
        len: u64,
        session: Option<SessionId>,
    ) -> RpcResult<AttachmentRange>;
    /// Aggregate stored artifact disk usage grouped by kind (`{kinds: [{kind, bytes, count}], total_bytes}`).
    #[method(name = "artifacts.storage_stats")]
    async fn artifacts_storage_stats(&self) -> RpcResult<artifact::ArtifactStorageStats>;
    /// Read a stored artifact (or sidecar) as base64 bytes plus MIME type
    /// (design 236 §6.3, contract §10). Accepts the same allowlisted paths as
    /// `get_attachment` (`<root>/{attachments,browser,computer,artifacts}`, or
    /// a private tree's root when `session` names its owner); refuses payloads
    /// larger than `artifact::MAX_BYTES` (`artifact::MAX_MODEL_BYTES` for 3D models).
    #[method(name = "artifact_bytes", with_extensions)]
    async fn artifact_bytes(
        &self,
        path: PathBuf,
        session: Option<SessionId>,
    ) -> RpcResult<ArtifactBytes>;
    /// Read an attachment (`attachments/<hex>.<ext>`) referenced by `doc`, base64-encoded.
    /// Callable by the owner or a member (guest) of `doc`; refuses paths outside the strict
    /// `attachments/<hex>.<ext>` shape, non-members, and paths not referenced in `doc`.
    #[method(name = "doc_get_attachment", with_extensions)]
    async fn doc_get_attachment(&self, doc: document::DocId, path: String) -> RpcResult<String>;
}

#[async_trait]
impl ArtifactArtifactsApiServer for Server {
    async fn answer_page_preview(
        &self,
        ext: &Extensions,
        id: artifact::preview::PreviewId,
        answer: artifact::preview::PagePreviewAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        if !artifact::preview::pending_here(id)
            && let Some(session) = session
            && let Some(r) = forward::route(
                ext,
                session,
                "answer_page_preview",
                (id, &answer, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(artifact::preview::answer(id, answer))
    }

    async fn answer_fence_snapshot(
        &self,
        ext: &Extensions,
        id: artifact::snapshot::FenceSnapshotId,
        answer: artifact::snapshot::FenceSnapshotAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        if !artifact::snapshot::pending_here(id)
            && let Some(session) = session
            && let Some(r) = forward::route(
                ext,
                session,
                "answer_fence_snapshot",
                (id, &answer, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(artifact::snapshot::answer(id, answer))
    }

    async fn web_view_state(
        &self,
        ext: &Extensions,
        session: SessionId,
        view: String,
        url: String,
        title: String,
        loading: bool,
        closed: Option<bool>,
    ) -> RpcResult<artifact::webview::WebViewStateReply> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "web_view_state",
            (session, &view, &url, &title, loading, closed),
        )
        .await?
        {
            return Ok(r);
        }
        Ok(artifact::webview::record_state(
            artifact::webview::WebViewState {
                session,
                view,
                url,
                title,
                loading,
                closed: closed.unwrap_or(false),
            },
        ))
    }

    async fn file_view_read(
        &self,
        ext: &Extensions,
        session: SessionId,
        path: String,
        if_mtime_ms: Option<u64>,
    ) -> RpcResult<artifact::codeview::FileViewText> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(
            ext,
            session,
            "file_view_read",
            (session, &path, if_mtime_ms),
        )
        .await?
        {
            return Ok(r);
        }
        let root = self.authorize(ext, session).await?.resources.root.clone();
        tokio::task::spawn_blocking(move || {
            artifact::codeview::file_view_read(session, &root, &path, if_mtime_ms)
        })
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(failed)
    }

    async fn diff_view_read(
        &self,
        ext: &Extensions,
        session: SessionId,
        spec: artifact::codeview::DiffSpec,
    ) -> RpcResult<artifact::codeview::DiffViewText> {
        self.authorize_fwd(ext, session).await?;
        if let Some(r) = forward::route(ext, session, "diff_view_read", (session, &spec)).await? {
            return Ok(r);
        }
        let root = self.authorize(ext, session).await?.resources.root.clone();
        tokio::task::spawn_blocking(move || {
            artifact::codeview::diff_view_read(session, &root, &spec)
        })
        .await
        .map_err(|e| failed(e.to_string()))?
        .map_err(failed)
    }

    async fn subscribe_file_view(
        &self,
        pending: PendingSubscriptionSink,
        ext: &Extensions,
        session: SessionId,
        path: String,
    ) -> SubscriptionResult {
        let admit = async {
            let root = self.authorize(ext, session).await?.resources.root.clone();
            if let Some(owner) = forward::owner_peer(session).await {
                return Err(forward::runs_elsewhere(owner.0));
            }
            artifact::codeview::authorize_file(session, &root, &path).map_err(failed)
        };
        let path = match admit.await {
            Ok(p) => p,
            Err(e) => {
                pending.reject(e).await;
                return Ok(());
            }
        };
        let sink = pending.accept().await?;
        // One watcher per file, whichever spelling of its path the client sent.
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let mut watch = artifact::codeview::watch::watch(&path);
        tokio::spawn(async move {
            loop {
                let change = tokio::select! {
                    _ = sink.closed() => return,
                    c = watch.next() => c,
                };
                let Some(change) = change else { return };
                let item = SubscriptionMessage::from(
                    serde_json::value::to_raw_value(&change).expect("FileViewChange serializes"),
                );
                if sink.send(item).await.is_err() {
                    return;
                }
            }
        });
        Ok(())
    }

    async fn answer_web_view_call(
        &self,
        ext: &Extensions,
        id: artifact::webview::WebViewCallId,
        answer: artifact::webview::WebViewCallAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        use artifact::webview;
        let peer = owner(ext)?;
        // 209 §4.4: the answerer is this connection, or the engine a forwarded answer came from
        // (that engine binds it to its own connection, `webview::relay_allows`).
        let by = match ext.get::<forward::Forwarded>() {
            Some(f) => format!("engine:{}", f.0.0),
            None => format!("conn:{}", peer.id()),
        };
        if !webview::pending_here(&self.rt, id)
            && let Some(session) = session.or_else(|| webview::session_of(id))
        {
            if !webview::relay_allows(id, &answer, &by) {
                return Ok(false);
            }
            if let Some(taken) = forward::route(
                ext,
                session,
                "answer_web_view_call",
                (id, &answer, Some(session)),
            )
            .await?
            {
                webview::relayed(id, &answer, &by, taken);
                return Ok(taken);
            }
        }
        Ok(webview::answer(&self.rt, id, answer, &by))
    }

    async fn oauth_cancel(&self, ext: &Extensions, flow: String) -> RpcResult<bool> {
        owner(ext)?;
        Ok(oauth::tile::cancel(&flow).await)
    }

    async fn oauth_tile_report(
        &self,
        ext: &Extensions,
        flow: String,
        report: artifact::oauth_tile::OauthTileReport,
    ) -> RpcResult<bool> {
        owner(ext)?;
        Ok(artifact::oauth_tile::report(&flow, report).await)
    }

    async fn answer_layout_command(
        &self,
        ext: &Extensions,
        id: artifact::layout::LayoutCallId,
        answer: artifact::layout::LayoutCommandAnswer,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        owner(ext)?;
        if !artifact::layout::pending_here(id)
            && let Some(session) = session
            && let Some(r) = forward::route(
                ext,
                session,
                "answer_layout_command",
                (id, &answer, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(artifact::layout::answer(id, answer))
    }

    async fn media_control_reply(
        &self,
        ext: &Extensions,
        reply: artifact::media_control::MediaControlReply,
        session: Option<SessionId>,
    ) -> RpcResult<bool> {
        owner(ext)?;
        if !artifact::media_control::pending_here(&reply.request_id)
            && let Some(session) = session
            && let Some(r) = forward::route(
                ext,
                session,
                "media_control_reply",
                (&reply, Some(session)),
            )
            .await?
        {
            return Ok(r);
        }
        Ok(artifact::media_control::reply(reply))
    }

    async fn media_notes_get(
        &self,
        ext: &Extensions,
        card: String,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>> {
        self.authorize_opt(ext, session).await?;
        if let Some(s) = session
            && let Some(r) = forward::route(ext, s, "media_notes_get", (&card, Some(s))).await?
        {
            return Ok(r);
        }
        send(&artifact()?, artifact::GetMediaNotes { card, session }).await
    }

    async fn media_notes_put(
        &self,
        ext: &Extensions,
        card: String,
        notes: Vec<artifact::media_notes::MediaNote>,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>> {
        owner(ext)?;
        self.authorize_opt(ext, session).await?;
        if let Some(s) = session
            && let Some(r) =
                forward::route(ext, s, "media_notes_put", (&card, &notes, Some(s))).await?
        {
            return Ok(r);
        }
        send(
            &artifact()?,
            artifact::PutMediaNotes {
                card,
                notes,
                session,
            },
        )
        .await
    }

    async fn media_notes_add(
        &self,
        ext: &Extensions,
        card: String,
        notes: Vec<artifact::media_notes::NewMediaNote>,
        session: Option<SessionId>,
    ) -> RpcResult<Vec<artifact::media_notes::MediaNote>> {
        owner(ext)?;
        self.authorize_opt(ext, session).await?;
        if let Some(s) = session
            && let Some(r) =
                forward::route(ext, s, "media_notes_add", (&card, &notes, Some(s))).await?
        {
            return Ok(r);
        }
        send(
            &artifact()?,
            artifact::AddMediaNotes {
                card,
                notes,
                default_author: artifact::MediaNoteAuthor::User,
                session,
            },
        )
        .await
    }

    async fn fence_snapshot(
        &self,
        ext: &Extensions,
        lang: artifact::snapshot::FenceLang,
        source: String,
        width: u32,
        appearance: artifact::snapshot::Appearance,
        scale: u32,
    ) -> RpcResult<artifact::snapshot::FenceSnapshotReply> {
        owner(ext)?;
        let (width, scale) = (width.clamp(240, 1200), scale.clamp(1, 3));
        Ok(
            artifact::snapshot::render(&self.rt, lang, &source, width, appearance, scale)
                .await
                .into(),
        )
    }

    async fn list_artifacts(
        &self,
        ext: &Extensions,
        session: Option<SessionId>,
        descendants: Option<bool>,
        limit: Option<u32>,
        after: Option<artifact::Cursor>,
        before: Option<artifact::Cursor>,
    ) -> RpcResult<Vec<artifact::Artifact>> {
        self.authorize_opt(ext, session).await?;
        send(
            &artifact()?,
            artifact::List {
                session,
                descendants: descendants.unwrap_or(false),
                limit,
                after,
                before,
            },
        )
        .await
    }

    async fn export_artifact(
        &self,
        ext: &Extensions,
        id: String,
        dest: PathBuf,
        session: Option<SessionId>,
    ) -> RpcResult<PathBuf> {
        self.authorize_opt(ext, session).await?;
        send(&artifact()?, artifact::Export { id, dest, session }).await
    }

    async fn get_artifact(
        &self,
        ext: &Extensions,
        call_id: String,
        session: Option<SessionId>,
    ) -> RpcResult<artifact::Artifact> {
        self.authorize_opt(ext, session).await?;
        match send(
            &artifact()?,
            artifact::search::Get {
                call_id: call_id.clone(),
                session,
            },
        )
        .await
        {
            Ok(a) => Ok(a),
            // 68 §7: the index is engine-local; a record shown elsewhere comes from a peer
            // (peers serve durable records only).
            Err(e) => artifact::mesh::fetch_record(&self.rt.data_dir, &call_id, None)
                .await
                .map_err(|_| e),
        }
    }

    async fn get_artifact_listing(
        &self,
        ext: &Extensions,
        call_id: String,
        session: Option<SessionId>,
    ) -> RpcResult<artifact::archive::ArchiveListing> {
        self.authorize_opt(ext, session).await?;
        let a = send(&artifact()?, artifact::search::Get { call_id, session }).await?;
        if a.kind != artifact::Kind::Archive {
            return Err(ErrorObjectOwned::owned(
                ASK_FAILED,
                format!("{}: not an archive", a.name),
                None::<()>,
            ));
        }
        artifact::archive::read_listing(&a.path)
            .await
            .map_err(|e| ErrorObjectOwned::owned(ASK_FAILED, e, None::<()>))
    }

    async fn artifact_search_match(
        &self,
        call_id: String,
        query: String,
    ) -> RpcResult<ArtifactMatchContext> {
        send(
            &artifact()?,
            artifact::search::ReadSearchMatch { call_id, query },
        )
        .await
    }

    async fn get_attachment(
        &self,
        ext: &Extensions,
        path: PathBuf,
        session: Option<SessionId>,
    ) -> RpcResult<String> {
        // A private tree's files live under its scratch root, never under
        // `data_dir`: without the owning session they are not served at all.
        let root = match session {
            Some(s) => self.authorize(ext, s).await?.resources.root.clone(),
            None => self.rt.data_dir.clone(),
        };
        let real = artifact::mesh::resolve_attachment_file_with(
            &root,
            &self.rt.data_dir,
            &path,
            || async move {
                match session {
                    Some(s) => forward::owner_peer(s).await,
                    None => None,
                }
            },
        )
        .await
        .map_err(failed)?;
        let bytes = tokio::fs::read(&real)
            .await
            .map_err(|e| failed(format!("{}: {e}", path.display())))?;
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }

    async fn get_attachment_range(
        &self,
        ext: &Extensions,
        path: PathBuf,
        offset: u64,
        len: u64,
        session: Option<SessionId>,
    ) -> RpcResult<AttachmentRange> {
        let root = match session {
            Some(s) => self.authorize(ext, s).await?.resources.root.clone(),
            None => self.rt.data_dir.clone(),
        };
        let real = artifact::mesh::resolve_attachment_file_with(
            &root,
            &self.rt.data_dir,
            &path,
            || async move {
                match session {
                    Some(s) => forward::owner_peer(s).await,
                    None => None,
                }
            },
        )
        .await
        .map_err(failed)?;
        read_attachment_range_file(&real, &path, offset, len, MAX_RANGE_CHUNK_BYTES).await
    }

    async fn artifacts_storage_stats(&self) -> RpcResult<artifact::ArtifactStorageStats> {
        send(&artifact()?, artifact::StorageStats).await
    }

    async fn artifact_bytes(
        &self,
        ext: &Extensions,
        path: PathBuf,
        session: Option<SessionId>,
    ) -> RpcResult<ArtifactBytes> {
        let root = match session {
            Some(s) => self.authorize(ext, s).await?.resources.root.clone(),
            None => self.rt.data_dir.clone(),
        };
        let real = artifact::mesh::resolve_attachment_file_with(
            &root,
            &self.rt.data_dir,
            &path,
            || async move {
                match session {
                    Some(s) => forward::owner_peer(s).await,
                    None => None,
                }
            },
        )
        .await
        .map_err(failed)?;
        read_artifact_bytes_file(&real, &path, max_bytes_for_artifact(&real)).await
    }

    async fn doc_get_attachment(
        &self,
        ext: &Extensions,
        doc: document::DocId,
        path: String,
    ) -> RpcResult<String> {
        let docs = document::rpc_support::documents()?;
        doc_get_attachment_with(&docs, &self.rt.data_dir, ext, doc, path).await
    }
}

/// Strict relative path format accepted by `doc_get_attachment`:
/// `attachments/<hex>` (extensionless) or `attachments/<hex>.<ext>` with no traversal,
/// subdirectories, or extra dots.
pub(crate) fn is_valid_doc_attachment_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("attachments/") else {
        return false;
    };
    if rest.is_empty() || rest.contains(['/', '\\', '\0']) {
        return false;
    }
    match rest.split_once('.') {
        Some((hex, ext)) => {
            !hex.is_empty()
                && hex.len() <= 64
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && !ext.is_empty()
                && ext.len() <= 16
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        None => rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_hexdigit()),
    }
}

/// Whether `markdown` references `path` as a standalone path token (not a prefix/suffix of a
/// longer path or filename).
pub(crate) fn markdown_references_attachment(markdown: &str, path: &str) -> bool {
    fn is_path_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\')
    }
    let mut rest = markdown;
    while let Some(idx) = rest.find(path) {
        let before_ok = rest[..idx].chars().next_back().is_none_or(|c| !is_path_char(c));
        let after = &rest[idx + path.len()..];
        let after_ok = after.chars().next().is_none_or(|c| !is_path_char(c));
        if before_ok && after_ok {
            return true;
        }
        let step = rest[idx..].chars().next().map_or(1, char::len_utf8);
        rest = &rest[idx + step..];
    }
    false
}

/// Core implementation of `doc_get_attachment`, parameterized over the document actor and data dir
/// so tests can exercise membership, path validation, and content reference checks in isolation.
async fn doc_get_attachment_with(
    docs: &kameo::actor::ActorRef<document::DocumentActor>,
    data_dir: &std::path::Path,
    ext: &Extensions,
    doc: document::DocId,
    path: String,
) -> RpcResult<String> {
    let (peer, by) = document::rpc_support::principal(ext)?;
    let may = document::rpc_support::doc_send(
        docs,
        document::MayRead {
            doc: doc.clone(),
            by,
        },
    )
    .await;
    document::rpc_support::member_outcome(&peer, &may);
    may?;

    if !is_valid_doc_attachment_path(&path) {
        return Err(failed(format!("{path}: invalid attachment path")));
    }

    let markdown = document::rpc_support::doc_send(
        docs,
        document::Markdown {
            doc,
            blocks: None,
            annotate: false,
        },
    )
    .await?;
    if !markdown_references_attachment(&markdown, &path) {
        return Err(failed(format!("{path}: not referenced in document")));
    }

    let real = artifact::mesh::resolve_attachment_file(
        data_dir,
        data_dir,
        std::path::Path::new(&path),
        None,
    )
    .await
    .map_err(failed)?;
    let att_root = std::fs::canonicalize(data_dir.join("attachments"))
        .map_err(|e| failed(format!("{path}: {e}")))?;
    if !real.starts_with(&att_root) {
        return Err(failed(format!("{path}: not an attachment")));
    }
    let bytes = tokio::fs::read(&real)
        .await
        .map_err(|e| failed(format!("{path}: {e}")))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// MIME type for `artifact_bytes` (design 236 contract §6).
pub(crate) fn mime_for_artifact_bytes(path: &std::path::Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("glb") => "model/gltf-binary".to_string(),
        Some("gltf") => "model/gltf+json".to_string(),
        Some("stl") => "model/stl".to_string(),
        Some("3mf") => "application/vnd.ms-package.3dmanufacturing-3dmodel+xml".to_string(),
        Some("scene3d") => "application/x-theuth-scene3d".to_string(),
        Some("png") => "image/png".to_string(),
        Some("svg") => "image/svg+xml".to_string(),
        Some("mp4" | "m4v") => "video/mp4".to_string(),
        Some("webm") => "video/webm".to_string(),
        Some("mov") => "video/quicktime".to_string(),
        Some("mp3") => "audio/mpeg".to_string(),
        Some("wav") => "audio/wav".to_string(),
        Some("ogg") => "audio/ogg".to_string(),
        Some("m4a") => "audio/mp4".to_string(),
        Some("flac") => "audio/flac".to_string(),
        Some("aac") => "audio/aac".to_string(),
        Some(
            "mkv" | "avi" | "wmv" | "asf" | "m4b" | "oga" | "opus" | "aiff" | "aif" | "aifc" | "caf" | "wma",
        ) => {
            let kind = crate::kind::of(&path.to_string_lossy());
            crate::kind::mime(kind, &path.to_string_lossy())
        }
        _ => mime_guess::from_path(path)
            .first_or_octet_stream()
            .essence_str()
            .to_string(),
    }
}

/// Byte ceiling for `artifact_bytes`: 3D models use [`artifact::MAX_MODEL_BYTES`],
/// everything else uses [`artifact::MAX_BYTES`].
pub(crate) fn max_bytes_for_artifact(path: &std::path::Path) -> u64 {
    if artifact::kind::of(&path.to_string_lossy()) == artifact::Kind::Model {
        artifact::MAX_MODEL_BYTES
    } else {
        artifact::MAX_BYTES
    }
}

/// Read `[offset .. offset + min(len, max_chunk))` from `real`, base64-encoded, with total file
/// length and EOF indicator for chunked media streaming and seeking.
pub(crate) async fn read_attachment_range_file(
    real: &std::path::Path,
    display_path: &std::path::Path,
    offset: u64,
    len: u64,
    max_chunk: u64,
) -> RpcResult<AttachmentRange> {
    use std::io::SeekFrom;
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

    let mut file = tokio::fs::File::open(real)
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?;
    let total_bytes = file
        .metadata()
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?
        .len();
    let mime = mime_for_artifact_bytes(real);

    if offset >= total_bytes || len == 0 {
        return Ok(AttachmentRange {
            bytes: String::new(),
            mime,
            offset: offset.min(total_bytes),
            len: 0,
            total_bytes,
            eof: offset >= total_bytes,
        });
    }

    let want = len.min(max_chunk).min(total_bytes - offset);
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?;
    let mut buf = Vec::with_capacity(usize::try_from(want).unwrap_or(0));
    file.take(want)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?;
    let got = buf.len() as u64;
    Ok(AttachmentRange {
        bytes: base64::engine::general_purpose::STANDARD.encode(&buf),
        mime,
        offset,
        len: got,
        total_bytes,
        eof: offset.saturating_add(got) >= total_bytes,
    })
}

/// Read `real` bounded by `max_bytes`, returning base64 bytes + MIME type.
pub(crate) async fn read_artifact_bytes_file(
    real: &std::path::Path,
    display_path: &std::path::Path,
    max_bytes: u64,
) -> RpcResult<ArtifactBytes> {
    let meta = tokio::fs::metadata(real)
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?;
    if meta.len() > max_bytes {
        return Err(failed(format!(
            "{}: {} bytes exceeds limit ({} bytes)",
            display_path.display(),
            meta.len(),
            max_bytes
        )));
    }
    let raw = tokio::fs::read(real)
        .await
        .map_err(|e| failed(format!("{}: {e}", display_path.display())))?;
    Ok(ArtifactBytes {
        bytes: base64::engine::general_purpose::STANDARD.encode(raw),
        mime: mime_for_artifact_bytes(real),
    })
}

pub(super) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        ArtifactArtifactsApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("artifact RPC descriptors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use artifact::mesh::{is_allowed_attachment, resolve_attachment_candidate};
    use std::path::Path;

    #[test]
    fn resolve_attachment_candidate_handles_relative_absolute_and_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        let att_dir = data_dir.join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();
        let file = att_dir.join("deadbeef12345678.pdf");
        std::fs::write(&file, b"pdf-bytes").unwrap();

        // Relative path under attachments/ resolves against data_dir and passes allowlist.
        let rel = Path::new("attachments/deadbeef12345678.pdf");
        let cand = resolve_attachment_candidate(data_dir, rel).unwrap();
        assert_eq!(cand, file);
        let real = std::fs::canonicalize(&cand).unwrap();
        assert!(is_allowed_attachment(data_dir, &real));

        // Absolute path behavior is preserved.
        let abs = resolve_attachment_candidate(data_dir, &file).unwrap();
        assert_eq!(abs, file);
        assert!(is_allowed_attachment(
            data_dir,
            &std::fs::canonicalize(&abs).unwrap()
        ));

        // Path traversal is strictly rejected.
        assert!(resolve_attachment_candidate(data_dir, Path::new("../secret.txt")).is_err());
        assert!(
            resolve_attachment_candidate(data_dir, Path::new("attachments/../../etc/passwd"))
                .is_err()
        );
        assert!(
            resolve_attachment_candidate(data_dir, &data_dir.join("attachments/../config.yaml"))
                .is_err()
        );

        // Non-allowlisted relative paths are rejected.
        assert!(resolve_attachment_candidate(data_dir, Path::new("config.yaml")).is_err());
        assert!(resolve_attachment_candidate(data_dir, Path::new("attachments")).is_err());
        assert!(
            resolve_attachment_candidate(data_dir, Path::new("other/attachments/deadbeef.pdf"))
                .is_err()
        );

        // A file outside allowlisted subdirs fails allowlist check even when absolute.
        let outside = data_dir.join("config.yaml");
        std::fs::write(&outside, b"secret").unwrap();
        let real_outside = std::fs::canonicalize(&outside).unwrap();
        assert!(!is_allowed_attachment(data_dir, &real_outside));
    }

    #[test]
    fn doc_attachment_path_validation_is_strict() {
        assert!(is_valid_doc_attachment_path(
            "attachments/deadbeef12345678.png"
        ));
        assert!(is_valid_doc_attachment_path(
            "attachments/0123456789ABCDEF.pdf"
        ));
        assert!(is_valid_doc_attachment_path(
            "attachments/deadbeef12345678"
        ));
        assert!(is_valid_doc_attachment_path(
            "attachments/0123456789ABCDEF"
        ));
        let too_long_hex = format!("attachments/{}", "a".repeat(65));
        for bad in [
            "",
            "attachments/",
            "attachments/nothex1234567890",
            &too_long_hex,
            "attachments/deadbeef12345678.",
            "attachments/.png",
            "attachments/nothex1234567890.png",
            "attachments/../../etc/passwd",
            "attachments/../deadbeef12345678.png",
            "attachments/sub/deadbeef12345678.png",
            "attachments/deadbeef12345678..png",
            "attachments/deadbeef12345678.tar.gz",
            "attachments/deadbeef12345678.png/..",
            "attachments/deadbeef12345678.png?v=1",
            "attachments/deadbeef12345678.png\0",
            "/attachments/deadbeef12345678.png",
            "artifacts/deadbeef12345678.png",
            "attachments\\deadbeef12345678.png",
        ] {
            assert!(!is_valid_doc_attachment_path(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn markdown_reference_check_requires_exact_token_boundaries() {
        let md = "Hello\n\n![shot](attachments/deadbeef12345678.png)\n\n[spec](attachments/abcdef0123456789.pdf \"title\")\n";
        assert!(markdown_references_attachment(
            md,
            "attachments/deadbeef12345678.png"
        ));
        assert!(markdown_references_attachment(
            md,
            "attachments/abcdef0123456789.pdf"
        ));
        // Prefix of a longer extension must not match.
        assert!(!markdown_references_attachment(
            md,
            "attachments/deadbeef12345678.p"
        ));
        // Prefixed with another path segment must not match.
        assert!(!markdown_references_attachment(
            "![](other/attachments/deadbeef12345678.png)",
            "attachments/deadbeef12345678.png"
        ));
        assert!(!markdown_references_attachment(
            md,
            "attachments/9999999999999999.png"
        ));
    }

    #[tokio::test]
    async fn doc_get_attachment_enforces_membership_path_and_reference() {
        use kameo::actor::Spawn as _;

        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        let att_dir = data_dir.join("attachments");
        std::fs::create_dir_all(&att_dir).unwrap();

        let img_path = "attachments/deadbeef12345678.png";
        let pdf_path = "attachments/abcdef0123456789.pdf";
        let bare_path = "attachments/1122334455667788";
        let unref_path = "attachments/9999999999999999.png";
        let img_bytes = b"\x89PNG\r\n\x1a\nfake-png-bytes";
        let pdf_bytes = b"%PDF-1.4 fake-pdf";
        let bare_bytes = b"bare Makefile bytes";
        std::fs::write(data_dir.join(img_path), img_bytes).unwrap();
        std::fs::write(data_dir.join(pdf_path), pdf_bytes).unwrap();
        std::fs::write(data_dir.join(bare_path), bare_bytes).unwrap();
        std::fs::write(data_dir.join(unref_path), b"secret-unreferenced").unwrap();

        let rt = runtime::Runtime::new(figment::Figment::new(), data_dir.clone());
        let store = document::store::Store::open(&data_dir).await.unwrap();

        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let helper = document::helper::Helper::new(ev_tx, rt.shutdown.clone());
        let actor1 = document::DocumentActor::spawn(document::DocumentActor::new(
            store.clone(),
            helper,
            document::DocumentsConfig::default(),
            rt.clone(),
        ));
        let a1 = actor1.clone();
        let pump1 = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if a1.tell(ev).await.is_err() {
                    break;
                }
            }
        });

        let summary = actor1
            .ask(document::CreateNote {
                title: "Shared note".into(),
                markdown: format!(
                    "Look at this:\n\n![shot]({img_path})\n\n[spec.pdf]({pdf_path})\n\n[Makefile]({bare_path})\n"
                ),
                by: document::Principal::Owner { device: None },
                home: document::Homing::Here,
            })
            .await
            .unwrap();
        let doc_id = summary.id;
        actor1.ask(document::Flush).await.unwrap();
        actor1.kill();
        let _ = actor1.wait_for_shutdown().await;
        pump1.abort();

        // Add one guest as a viewer member in meta.json, then spawn a fresh actor on the store.
        let member_key = [11u8; 32];
        let member_pub = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(member_key);
        let mut meta = store.read_meta(&doc_id).unwrap();
        meta.members.push(document::Member {
            pub_: member_pub,
            name: "Alice".into(),
            color: "#3b82f6".into(),
            role: document::Role::Viewer,
            added_ms: 1,
            via: None,
            last_seen_ms: 0,
        });
        store.write_meta(&meta).await.unwrap();

        let (ev_tx2, mut ev_rx2) = tokio::sync::mpsc::unbounded_channel();
        let helper2 = document::helper::Helper::new(ev_tx2, rt.shutdown.clone());
        let actor = document::DocumentActor::spawn(document::DocumentActor::new(
            store,
            helper2,
            document::DocumentsConfig::default(),
            rt.clone(),
        ));
        let a2 = actor.clone();
        let pump2 = tokio::spawn(async move {
            while let Some(ev) = ev_rx2.recv().await {
                if a2.tell(ev).await.is_err() {
                    break;
                }
            }
        });

        // 1. Member allowed for referenced image and file.
        let (member_peer, _member_guard) = rpc_core::RpcPeer::open_guest(member_key, [1; 32]);
        let mut member_ext = Extensions::new();
        member_ext.insert(member_peer.clone());
        let got_img = doc_get_attachment_with(
            &actor,
            &data_dir,
            &member_ext,
            doc_id.clone(),
            img_path.into(),
        )
        .await
        .expect("member should read referenced image");
        assert_eq!(
            got_img,
            base64::engine::general_purpose::STANDARD.encode(img_bytes)
        );
        assert!(member_peer.guest().unwrap().joined());

        let got_pdf = doc_get_attachment_with(
            &actor,
            &data_dir,
            &member_ext,
            doc_id.clone(),
            pdf_path.into(),
        )
        .await
        .expect("member should read referenced file");
        assert_eq!(
            got_pdf,
            base64::engine::general_purpose::STANDARD.encode(pdf_bytes)
        );

        let got_bare = doc_get_attachment_with(
            &actor,
            &data_dir,
            &member_ext,
            doc_id.clone(),
            bare_path.into(),
        )
        .await
        .expect("member should read referenced extensionless file");
        assert_eq!(
            got_bare,
            base64::engine::general_purpose::STANDARD.encode(bare_bytes)
        );

        // 2. Owner allowed for referenced attachment.
        let mut owner_ext = Extensions::new();
        owner_ext.insert(rpc_core::RpcPeer::internal());
        let got_owner = doc_get_attachment_with(
            &actor,
            &data_dir,
            &owner_ext,
            doc_id.clone(),
            img_path.into(),
        )
        .await
        .expect("owner should read referenced attachment");
        assert_eq!(got_owner, got_img);

        // 3. Non-member denied (even for referenced attachment).
        let (stranger_peer, _stranger_guard) = rpc_core::RpcPeer::open_guest([22u8; 32], [2; 32]);
        let mut stranger_ext = Extensions::new();
        stranger_ext.insert(stranger_peer.clone());
        let err = doc_get_attachment_with(
            &actor,
            &data_dir,
            &stranger_ext,
            doc_id.clone(),
            img_path.into(),
        )
        .await
        .expect_err("non-member must be denied");
        assert!(
            err.message().contains("not_member"),
            "unexpected error: {}",
            err.message()
        );
        assert!(!stranger_peer.guest().unwrap().joined());

        // 4. Unauthenticated denied.
        let err = doc_get_attachment_with(
            &actor,
            &data_dir,
            &Extensions::new(),
            doc_id.clone(),
            img_path.into(),
        )
        .await
        .expect_err("unauthenticated caller must be denied");
        assert_eq!(err.code(), rpc_core::UNAUTHORIZED);

        // 5. Traversal and malformed paths denied for members and owners.
        for bad in [
            "attachments/../../etc/passwd",
            "attachments/../deadbeef12345678.png",
            "/etc/passwd",
            "artifacts/deadbeef12345678.png",
            "attachments/deadbeef12345678.png/..",
        ] {
            let err = doc_get_attachment_with(
                &actor,
                &data_dir,
                &member_ext,
                doc_id.clone(),
                bad.into(),
            )
            .await
            .expect_err(&format!("traversal/malformed path {bad:?} must be denied"));
            assert!(
                err.message().contains("invalid attachment path"),
                "unexpected error for {bad:?}: {}",
                err.message()
            );
        }

        // 6. Unreferenced attachment path denied (even though file exists on disk).
        let err = doc_get_attachment_with(
            &actor,
            &data_dir,
            &member_ext,
            doc_id.clone(),
            unref_path.into(),
        )
        .await
        .expect_err("unreferenced attachment must be denied for member");
        assert!(
            err.message().contains("not referenced"),
            "unexpected error: {}",
            err.message()
        );

        let err = doc_get_attachment_with(&actor, &data_dir, &owner_ext, doc_id, unref_path.into())
            .await
            .expect_err("unreferenced attachment must be denied for owner too");
        assert!(
            err.message().contains("not referenced"),
            "unexpected error: {}",
            err.message()
        );

        rt.shutdown.cancel();
        actor.kill();
        let _ = actor.wait_for_shutdown().await;
        pump2.abort();
    }

    #[test]
    fn mime_for_artifact_bytes_covers_3d_and_sidecars() {
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/flange.glb")),
            "model/gltf-binary"
        );
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/flange.GLTF")),
            "model/gltf+json"
        );
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/part.stl")),
            "model/stl"
        );
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/part.3mf")),
            "application/vnd.ms-package.3dmanufacturing-3dmodel+xml"
        );
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/plot.scene3d")),
            "application/x-theuth-scene3d"
        );
        assert_eq!(
            mime_for_artifact_bytes(Path::new("artifacts/flange.preview.png")),
            "image/png"
        );
    }

    #[tokio::test]
    async fn read_artifact_bytes_file_roundtrips_and_enforces_cap() {
        let dir = tempfile::tempdir().unwrap();
        let glb = dir.path().join("flange.glb");
        let payload = b"glTF\x02\x00\x00\x00\x0c\x00\x00\x00";
        std::fs::write(&glb, payload).unwrap();

        let res = read_artifact_bytes_file(&glb, Path::new("artifacts/flange.glb"), 1024)
            .await
            .expect("small glb succeeds");
        assert_eq!(res.mime, "model/gltf-binary");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&res.bytes)
            .unwrap();
        assert_eq!(decoded, payload);

        let err = read_artifact_bytes_file(&glb, Path::new("artifacts/flange.glb"), 4)
            .await
            .expect_err("oversize payload must be refused");
        assert!(err.message().contains("exceeds limit"));
    }

    #[test]
    fn max_bytes_for_artifact_uses_model_ceiling_for_3d_models() {
        assert_eq!(
            max_bytes_for_artifact(Path::new("artifacts/flange.glb")),
            artifact::MAX_MODEL_BYTES
        );
        assert_eq!(
            max_bytes_for_artifact(Path::new("artifacts/part.stl")),
            artifact::MAX_MODEL_BYTES
        );
        assert_eq!(
            max_bytes_for_artifact(Path::new("artifacts/part.3mf")),
            artifact::MAX_MODEL_BYTES
        );
        assert_eq!(
            max_bytes_for_artifact(Path::new("artifacts/flange.preview.png")),
            artifact::MAX_BYTES
        );
        assert_eq!(
            max_bytes_for_artifact(Path::new("artifacts/plot.scene3d")),
            artifact::MAX_BYTES
        );
    }

    #[tokio::test]
    async fn read_attachment_range_file_streams_chunks_and_reports_eof() {
        let dir = tempfile::tempdir().unwrap();
        let mp4 = dir.path().join("demo.mp4");
        let payload: Vec<u8> = (0u8..26).map(|i| b'a' + i).collect();
        std::fs::write(&mp4, &payload).unwrap();

        // First chunk clamped by max_chunk (10 bytes).
        let c1 = read_attachment_range_file(&mp4, Path::new("artifacts/demo.mp4"), 0, 20, 10)
            .await
            .unwrap();
        assert_eq!(c1.mime, "video/mp4");
        assert_eq!(c1.offset, 0);
        assert_eq!(c1.len, 10);
        assert_eq!(c1.total_bytes, 26);
        assert!(!c1.eof);
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(&c1.bytes).unwrap(),
            b"abcdefghij"
        );

        // Middle seek chunk.
        let c2 = read_attachment_range_file(&mp4, Path::new("artifacts/demo.mp4"), 10, 10, 10)
            .await
            .unwrap();
        assert_eq!(c2.offset, 10);
        assert_eq!(c2.len, 10);
        assert!(!c2.eof);
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(&c2.bytes).unwrap(),
            b"klmnopqrst"
        );

        // Final tail chunk sets eof = true.
        let c3 = read_attachment_range_file(&mp4, Path::new("artifacts/demo.mp4"), 20, 10, 10)
            .await
            .unwrap();
        assert_eq!(c3.offset, 20);
        assert_eq!(c3.len, 6);
        assert!(c3.eof);
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(&c3.bytes).unwrap(),
            b"uvwxyz"
        );

        // Past-EOF offset returns empty chunk with eof = true.
        let c4 = read_attachment_range_file(&mp4, Path::new("artifacts/demo.mp4"), 100, 10, 10)
            .await
            .unwrap();
        assert_eq!(c4.offset, 26);
        assert_eq!(c4.len, 0);
        assert!(c4.eof);
        assert!(c4.bytes.is_empty());
    }
}
