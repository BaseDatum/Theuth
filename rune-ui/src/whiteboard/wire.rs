//! Whiteboard RPC wire helpers (`DocList`, `WhiteboardCreate`, `DocDelete`, `DocRename`,
//! `WbBlobPut`, `WbBlobGet`, `WhiteboardSessions`, `SessionWhiteboards`, `WhiteboardBind`,
//! `WhiteboardUnbind`, `WhiteboardTurn`, `WhiteboardUndoTurn`, `WhiteboardSendContext`).
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/wire.ts`, `useWhiteboards.ts`,
//! `useSessionWhiteboards.ts`, and `canvas/turns.ts` RPCs.
//!
//! Owned by lane `whiteboard-model`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use rune::Tx;

use crate::app::State;
use crate::doc_sync;
use crate::rpc::RpcError;
use crate::wire::methods;
use crate::wire::types::{
    DocId, DocKind, DocSummary, SessionId, WbBlob, WbSendContext, WbTurnInfo, WbUndoResult,
    WhiteboardCreated, WhiteboardSession,
};

/// Deduplication set for in-flight `wb_blob_get` RPCs keyed by `(doc_id, blob_key)`.
fn inflight_blobs() -> &'static Mutex<BTreeSet<(String, String)>> {
    static SET: OnceLock<Mutex<BTreeSet<(String, String)>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn mark_blob_inflight(doc_id: &str, blob_id: &str) -> bool {
    let Ok(mut set) = inflight_blobs().lock() else {
        return true;
    };
    set.insert((doc_id.to_owned(), blob_id.to_owned()))
}

fn clear_blob_inflight(doc_id: &str, blob_id: &str) {
    if let Ok(mut set) = inflight_blobs().lock() {
        set.remove(&(doc_id.to_owned(), blob_id.to_owned()));
    }
}

/// Clear all tracked in-flight blob entries for a closed board.
pub fn clear_inflight_for_doc(doc_id: &str) {
    if let Ok(mut set) = inflight_blobs().lock() {
        set.retain(|(d, _)| d != doc_id);
    }
}

// ============================================================================
// Frozen entry point
// ============================================================================

/// Fetch a whiteboard image/snapshot blob via `wb_blob_get` and store the decoded bytes in
/// `OpenBoardState.blob_cache[blob_id]`. Base64 decoding runs on the `theuth-rpc` worker thread.
pub fn fetch_blob(s: &mut State, doc_id: &str, blob_id: &str) {
    if doc_id.is_empty() || blob_id.is_empty() {
        return;
    }
    if s.whiteboard
        .open
        .get(doc_id)
        .is_some_and(|ob| ob.blob_cache.contains_key(blob_id))
    {
        return;
    }
    if !mark_blob_inflight(doc_id, blob_id) {
        return;
    }

    let doc = doc_id.to_owned();
    let key = blob_id.to_owned();
    let doc_cb = doc.clone();
    let key_cb = key.clone();

    s.rpc.call_map::<methods::WbBlobGet, Option<Vec<u8>>>(
        (doc, key),
        |maybe_blob| {
            let data = maybe_blob?;
            base64::engine::general_purpose::STANDARD
                .decode(data.data.as_bytes())
                .ok()
        },
        move |s, res, _tx| {
            clear_blob_inflight(&doc_cb, &key_cb);
            if let Ok(Some(bytes)) = res {
                if let Some(ob) = s.whiteboard.open.get_mut(&doc_cb) {
                    ob.blob_cache.insert(key_cb, bytes);
                }
            }
        },
    );
}

// ============================================================================
// Blob upload (`wb_blob_put`)
// ============================================================================

/// Upload raw image/snapshot bytes via `wb_blob_put` and populate `blob_cache` immediately.
pub fn put_blob(
    s: &mut State,
    doc_id: &str,
    key: &str,
    mime: &str,
    bytes: Vec<u8>,
    on_done: impl FnOnce(&mut State, Result<WbBlob, RpcError>, &mut Tx) + Send + 'static,
) {
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.blob_cache.insert(key.to_owned(), bytes.clone());
    }
    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    put_blob_b64(s, doc_id, key, mime, data_b64, on_done);
}

/// Upload an already base64-encoded blob via `wb_blob_put`.
pub fn put_blob_b64(
    s: &mut State,
    doc_id: &str,
    key: &str,
    mime: &str,
    data_b64: String,
    on_done: impl FnOnce(&mut State, Result<WbBlob, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<methods::WbBlobPut>(
        (doc_id.to_owned(), key.to_owned(), mime.to_owned(), data_b64),
        on_done,
    );
}

// ============================================================================
// Whiteboard CRUD (`doc_list`, `whiteboard_create`, `doc_delete`, `doc_rename`)
// ============================================================================

/// Fetch all whiteboards via `doc_list(kind = Whiteboard)` and sort by `updated_ms` descending.
pub fn list_whiteboards(s: &mut State) {
    if s.whiteboard.list_loading {
        return;
    }
    s.whiteboard.list_loading = true;
    s.rpc.call::<methods::DocList>(
        (Some(DocKind::Whiteboard), None),
        |s, res, _tx| {
            s.whiteboard.list_loading = false;
            if let Ok(mut docs) = res {
                docs.retain(|d| d.kind == DocKind::Whiteboard);
                docs.sort_by(|a, b| {
                    b.updated_ms
                        .cmp(&a.updated_ms)
                        .then_with(|| a.id.cmp(&b.id))
                });
                s.whiteboard.list = docs;
                s.whiteboard.list_loaded = true;
            }
        },
    );
}

/// Create a new whiteboard (`whiteboard_create`) and refresh the whiteboard list.
pub fn create_whiteboard(
    s: &mut State,
    title: Option<String>,
    project: Option<String>,
    on_done: impl FnOnce(&mut State, Result<WhiteboardCreated, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<methods::WhiteboardCreate>(
        (title, project),
        move |s, res, tx| {
            if res.is_ok() {
                s.whiteboard.list_loading = false;
                list_whiteboards(s);
            }
            on_done(s, res, tx);
        },
    );
}

/// Delete a whiteboard (`doc_delete`), removing it from the list, closing any open instance,
/// and releasing its `doc_sync` channel.
pub fn delete_whiteboard(
    s: &mut State,
    doc_id: &str,
    on_done: impl FnOnce(&mut State, Result<(), RpcError>, &mut Tx) + Send + 'static,
) {
    let id = doc_id.to_owned();
    let id_cb = id.clone();
    s.rpc.call::<methods::DocDelete>((id,), move |s, res, tx| {
        if res.is_ok() {
            s.whiteboard.list.retain(|d| d.id != id_cb);
            if s.whiteboard.open.remove(&id_cb).is_some() {
                doc_sync::release(s, &id_cb);
            }
            clear_inflight_for_doc(&id_cb);
        }
        on_done(s, res, tx);
    });
}

/// Rename a whiteboard (`doc_rename`), optimistically updating local list & open board titles.
pub fn rename_whiteboard(s: &mut State, doc_id: &str, title: String) {
    let trimmed = title.trim().to_owned();
    if trimmed.is_empty() {
        return;
    }
    if let Some(row) = s.whiteboard.list.iter_mut().find(|d| d.id == doc_id) {
        row.title = trimmed.clone();
    }
    if let Some(ob) = s.whiteboard.open.get_mut(doc_id) {
        ob.board.title = trimmed.clone();
    }
    let id = doc_id.to_owned();
    s.rpc
        .call::<methods::DocRename>((id, trimmed), |_s, _res, _tx| {});
}

// ============================================================================
// Session binding (`whiteboard_sessions`, `session_whiteboards`, `whiteboard_bind/unbind`)
// ============================================================================

/// Fetch sessions bound to `doc_id` via `whiteboard_sessions` and update `OpenBoardState`.
pub fn fetch_sessions(s: &mut State, doc_id: &str) {
    let doc = doc_id.to_owned();
    let doc_cb = doc.clone();
    s.rpc
        .call::<methods::WhiteboardSessions>((doc,), move |s, res, _tx| {
            let Ok(mut sessions) = res else {
                return;
            };
            sessions.sort_by(|a, b| {
                b.bound_ms
                    .cmp(&a.bound_ms)
                    .then_with(|| a.session.cmp(&b.session))
            });
            if let Some(ob) = s.whiteboard.open.get_mut(&doc_cb) {
                let keep_active = ob.active_session.as_deref().is_some_and(|act| {
                    sessions.iter().any(|bs| bs.session == act)
                });
                if !keep_active {
                    ob.active_session = sessions.first().map(|bs| bs.session.clone());
                }
                ob.bound_sessions = sessions;
            }
        });
}

/// Fetch whiteboard doc IDs bound to a chat `session_id` (`session_whiteboards`).
pub fn fetch_session_whiteboards(
    s: &mut State,
    session_id: &str,
    on_done: impl FnOnce(&mut State, Result<Vec<DocId>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc
        .call::<methods::SessionWhiteboards>((session_id.to_owned(),), on_done);
}

/// Bind `session_id` to `doc_id` (`whiteboard_bind`) and refresh `bound_sessions`.
pub fn bind_session(s: &mut State, session_id: &str, doc_id: &str) {
    let sess = session_id.to_owned();
    let doc = doc_id.to_owned();
    let doc_cb = doc.clone();
    let sess_cb = sess.clone();
    s.rpc
        .call::<methods::WhiteboardBind>((sess, doc), move |s, res, _tx| {
            if res.is_ok() {
                if let Some(ob) = s.whiteboard.open.get_mut(&doc_cb) {
                    ob.active_session = Some(sess_cb);
                }
                fetch_sessions(s, &doc_cb);
            }
        });
}

/// Unbind `session_id` from `doc_id` (`whiteboard_unbind`) and refresh `bound_sessions`.
pub fn unbind_session(s: &mut State, session_id: &str, doc_id: &str) {
    let sess = session_id.to_owned();
    let doc = doc_id.to_owned();
    let doc_cb = doc.clone();
    s.rpc
        .call::<methods::WhiteboardUnbind>((sess, doc), move |s, res, _tx| {
            if res.is_ok() {
                fetch_sessions(s, &doc_cb);
            }
        });
}

// ============================================================================
// Turn inspection, undo-turn, and send-context (`whiteboard_turn`, `whiteboard_undo_turn`,
// `whiteboard_send_context`)
// ============================================================================

/// Fetch the latest agent turn summary for `(doc_id, session_id)` (`whiteboard_turn`).
pub fn fetch_turn(
    s: &mut State,
    doc_id: &str,
    session_id: &str,
    on_done: impl FnOnce(&mut State, Result<Option<WbTurnInfo>, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<methods::WhiteboardTurn>(
        (doc_id.to_owned(), session_id.to_owned()),
        on_done,
    );
}

/// Revert an agent turn's writes on `doc_id` (`whiteboard_undo_turn`).
pub fn undo_turn(
    s: &mut State,
    doc_id: &str,
    session_id: &str,
    turn: Option<u32>,
    on_done: impl FnOnce(&mut State, Result<WbUndoResult, RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<methods::WhiteboardUndoTurn>(
        (doc_id.to_owned(), session_id.to_owned(), turn),
        on_done,
    );
}

/// Send whiteboard context (selected items, in-view items, and mark/card images) to a chat
/// session (`whiteboard_send_context`).
pub fn send_context(
    s: &mut State,
    session_id: Option<SessionId>,
    doc_id: &str,
    ctx: WbSendContext,
    on_done: impl FnOnce(&mut State, Result<(), RpcError>, &mut Tx) + Send + 'static,
) {
    s.rpc.call::<methods::WhiteboardSendContext>(
        (session_id, doc_id.to_owned(), ctx),
        on_done,
    );
}

/// Ensure every image card on `doc_id` with a `blob_id` has its blob fetch kicked off.
pub fn prefetch_card_blobs(s: &mut State, doc_id: &str) {
    let missing: Vec<String> = match s.whiteboard.open.get(doc_id) {
        Some(ob) => ob
            .board
            .cards
            .values()
            .filter_map(|c| match &c.kind {
                super::model::CardKind::Image {
                    blob_id: Some(bid), ..
                } if !bid.is_empty() && !ob.blob_cache.contains_key(bid) => Some(bid.clone()),
                _ => None,
            })
            .collect(),
        None => return,
    };
    for bid in missing {
        fetch_blob(s, doc_id, &bid);
    }
}
