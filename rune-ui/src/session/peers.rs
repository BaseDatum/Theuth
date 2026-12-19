//! Peers directory & requests panel (`Peers.tsx`), subagent roster card (`RosterCard.tsx`),
//! contact file transfer cards & attachments (`ContactFiles.tsx`), shared-session live viewer
//! presence chip (`PresenceChip.tsx`), and broadcast session-tree helpers (`broadcast.ts`).
//!
//! Lane: `session-peers-harness`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/Peers.tsx`
//! - `crates/desktop/ui/src/components/chat/RosterCard.tsx`
//! - `crates/desktop/ui/src/components/chat/ContactFiles.tsx`
//! - `crates/desktop/ui/src/components/chatshare/PresenceChip.tsx`
//! - `crates/desktop/ui/src/components/chat/broadcast.ts`

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{
    Cursor, Cx, El, ImageLimits, Pixels, ScrollSpec, Side, SurfaceFit, Tx, col, el, row, spacer,
    text,
};
use serde_json::Value;

use crate::app::{Route, State, navigate};
use crate::composer_meta::money::{ago, cost_short, fmt_bytes, now_ms};
use crate::icons;
use crate::session::message_peer::{
    Directory, TrackTone, accent_card, answer_form_view, cache_peer_record, cap_label, card_shell,
    chip, clock_el, decode_base64, editable_field, first_line, format_clock, get_draft,
    is_expanded, is_recently_copied, mark_copied, neutral_chip, provenance_view, resolve_sender,
    sender_circle, sender_head, short_id, spinner, toggle_expanded, track_of,
};
use crate::session::share_chat::{
    live_shares, names_text, presence_of, refresh_shares, session_presence, session_shares,
    viewers_text,
};
use crate::session::{CardCtx, Entry, EntryKind, OpenSheet, ToolStatus};
use crate::sidebar::indicators::pulse_dot;
use crate::theme::{Tok, radius, text_px, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, PopoverProps, SwitchProps, SwitchSize, button, popover_with,
    switch_with,
};
use crate::wire::methods::{
    ContactAnswer, ContactFileExport, ContactFileFetch,
    ContactFileThumbnail as ContactFileThumbnailRpc, ListPeerMessages, ListPeers,
};
use crate::wire::types::{
    ChatShareMode, ContactFile, ContactFileVariant, InState, OutState, PeerInfo, PeerKind,
    PeerMessagePage, PeerPage, PeerRecord, PeerRelationship, PeerState, SessionCost,
    SessionSummary,
};

// ---------------------------------------------------------------------------
// Reactive sidecar caches for Peers panel & ContactFiles thumbnails/transfers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PeersTab {
    #[default]
    Directory,
    Requests,
}

#[derive(Default)]
struct PeersPanelStore {
    active_tab: BTreeMap<String, PeersTab>,
    pending_only: BTreeMap<String, bool>,
    peer_pages: BTreeMap<String, PeerPage>,
    message_pages: BTreeMap<String, PeerMessagePage>,
    loading_peers: BTreeSet<String>,
    loading_messages: BTreeSet<String>,
    peer_errors: BTreeMap<String, String>,
    message_errors: BTreeMap<String, String>,
    /// Live contact files keyed by `(holder, id)` AND by `id`.
    files: BTreeMap<(String, String), ContactFile>,
    files_by_id: BTreeMap<String, ContactFile>,
    /// Decoded thumbnail pixels keyed by `(holder, id)`.
    thumbs: BTreeMap<(String, String), Option<Pixels>>,
    loading_thumbs: BTreeSet<(String, String)>,
    /// Fetched local paths keyed by `(holder, id)`.
    fetched_paths: BTreeMap<(String, String), String>,
    fetching_files: BTreeSet<(String, String)>,
    file_errors: BTreeMap<(String, String), String>,
    /// Cached `SessionCost` per session id for `RosterCard`.
    costs: BTreeMap<String, SessionCost>,
}

fn panel_store() -> &'static Mutex<PeersPanelStore> {
    static STORE: OnceLock<Mutex<PeersPanelStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(PeersPanelStore::default()))
}

/// Whether `exchange_id` is currently awaiting an answer in `session_id` (used by `message_peer.rs`).
pub(crate) fn is_exchange_awaited(session_id: &str, exchange_id: &str) -> bool {
    if exchange_id.is_empty() {
        return false;
    }
    panel_store()
        .lock()
        .ok()
        .and_then(|g| {
            g.message_pages.get(session_id).map(|p| {
                p.awaiting_answer.iter().any(|id| id == exchange_id)
                    || p.awaiting_reply.iter().any(|id| id == exchange_id)
            })
        })
        .unwrap_or(false)
}

/// Upsert a live `ContactFile` event (`ContactFileChanged`).
pub fn on_contact_file_changed(file: ContactFile) {
    if let Ok(mut g) = panel_store().lock() {
        g.files_by_id.insert(file.id.clone(), file.clone());
        g.files.insert((file.holder.clone(), file.id.clone()), file);
    }
}

/// Fetch `ListPeers` directory page for `session_id`.
pub fn refresh_peers(s: &mut State, session_id: String, cursor: Option<String>) {
    {
        let Ok(mut g) = panel_store().lock() else {
            return;
        };
        if g.loading_peers.contains(&session_id) {
            return;
        }
        g.loading_peers.insert(session_id.clone());
        g.peer_errors.remove(&session_id);
    }
    let sid = session_id.clone();
    let append = cursor.is_some();
    s.rpc.call::<ListPeers>(
        (session_id, None, cursor, Some(50)),
        move |_s, res, tx| {
            if let Ok(mut g) = panel_store().lock() {
                g.loading_peers.remove(&sid);
                match res {
                    Ok(page) => {
                        if append && let Some(existing) = g.peer_pages.get_mut(&sid) {
                            existing.peers.extend(page.peers);
                            existing.cursor = page.cursor;
                            existing.partial = page.partial;
                        } else {
                            g.peer_pages.insert(sid.clone(), page);
                        }
                    }
                    Err(err) => {
                        g.peer_errors.insert(sid.clone(), err.message);
                    }
                }
            }
            tx.instant();
        },
    );
}

/// Fetch `ListPeerMessages` requests page for `session_id`.
pub fn refresh_peer_messages(
    s: &mut State,
    session_id: String,
    cursor: Option<String>,
    pending_only: bool,
) {
    {
        let Ok(mut g) = panel_store().lock() else {
            return;
        };
        if g.loading_messages.contains(&session_id) {
            return;
        }
        g.loading_messages.insert(session_id.clone());
        g.message_errors.remove(&session_id);
    }
    let sid = session_id.clone();
    let append = cursor.is_some();
    s.rpc.call::<ListPeerMessages>(
        (session_id, cursor, Some(40), pending_only),
        move |_s, res, tx| {
            if let Ok(mut g) = panel_store().lock() {
                g.loading_messages.remove(&sid);
                match res {
                    Ok(page) => {
                        for rec in &page.messages {
                            cache_peer_record(&sid, rec.clone());
                            for f in &rec.files {
                                g.files_by_id.insert(f.id.clone(), f.clone());
                                g.files.insert((f.holder.clone(), f.id.clone()), f.clone());
                            }
                        }
                        if append && let Some(existing) = g.message_pages.get_mut(&sid) {
                            existing.messages.extend(page.messages);
                            existing.cursor = page.cursor;
                            existing.awaiting_answer = page.awaiting_answer;
                            existing.awaiting_reply = page.awaiting_reply;
                        } else {
                            g.message_pages.insert(sid.clone(), page);
                        }
                    }
                    Err(err) => {
                        g.message_errors.insert(sid.clone(), err.message);
                    }
                }
            }
            tx.instant();
        },
    );
}

fn fetch_thumbnail(s: &mut State, holder: String, id: String) {
    let key = (holder.clone(), id.clone());
    {
        let Ok(mut g) = panel_store().lock() else {
            return;
        };
        if g.thumbs.contains_key(&key) || g.loading_thumbs.contains(&key) {
            return;
        }
        g.loading_thumbs.insert(key.clone());
    }
    let k_done = key.clone();
    s.rpc
        .call::<ContactFileThumbnailRpc>((holder, id), move |_s, res, tx| {
            let decoded = res.ok().and_then(|thumb| {
                let bytes = decode_base64(&thumb.data)?;
                let (w, h, rgba) =
                    rune::raster_rgba_contain(&bytes, 96, 96, ImageLimits::new()).ok()?;
                Some(Pixels::from_rgba(w, h, rgba))
            });
            if let Ok(mut g) = panel_store().lock() {
                g.loading_thumbs.remove(&k_done);
                g.thumbs.insert(k_done, decoded);
            }
            tx.instant();
        });
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/ContactFiles.tsx`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct FileView {
    pub holder: String,
    pub id: String,
    pub name: String,
    pub size: Option<u64>,
    pub done: u64,
    pub media_type: String,
    pub path: Option<String>,
    pub error: Option<String>,
    pub inbound: bool,
    pub status_label: String,
    pub is_failed: bool,
    pub is_active: bool,
    pub is_complete: bool,
    pub is_held: bool,
    pub exchange: String,
}

pub fn file_view_from_record(f: &ContactFile) -> FileView {
    let (inbound, status_label, is_failed, is_active, is_complete, is_held) = match &f.variant {
        ContactFileVariant::In { state } => match state {
            InState::Queued => (true, "Queued".to_string(), false, true, false, false),
            InState::Receiving => (true, "Receiving…".to_string(), false, true, false, false),
            InState::Publishing => (true, "Verifying…".to_string(), false, true, false, false),
            InState::Saved => (true, "Saved · held".to_string(), false, false, false, true),
            InState::Received => (true, "Received".to_string(), false, false, true, false),
            InState::Failed => (true, "Failed".to_string(), true, false, false, false),
        },
        ContactFileVariant::Out { state } => match state {
            OutState::Queued => (false, "Offered".to_string(), false, true, false, false),
            OutState::Sending => (false, "Sending…".to_string(), false, true, false, false),
            OutState::Sent => (false, "Sent".to_string(), false, false, true, false),
            OutState::Failed => (false, "Failed".to_string(), true, false, false, false),
        },
    };
    FileView {
        holder: f.holder.clone(),
        id: f.id.clone(),
        name: f.name.clone(),
        size: f.size,
        done: f.done,
        media_type: f.media_type.clone(),
        path: f.path.clone(),
        error: f.error.clone(),
        inbound,
        status_label,
        is_failed,
        is_active,
        is_complete,
        is_held,
        exchange: f.exchange.clone(),
    }
}

fn is_image_mime(mime: &str, name: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    if m.starts_with("image/") {
        return true;
    }
    let low = name.to_ascii_lowercase();
    low.ends_with(".png")
        || low.ends_with(".jpg")
        || low.ends_with(".jpeg")
        || low.ends_with(".webp")
        || low.ends_with(".gif")
}

fn file_type_icon(t: &Tok, mime: &str, name: &str, failed: bool) -> El {
    if failed {
        return icons::file_x(16.0, t.danger);
    }
    let m = mime.to_ascii_lowercase();
    let low = name.to_ascii_lowercase();
    if is_image_mime(&m, &low) {
        icons::image(16.0, t.project_faience)
    } else if m.contains("zip")
        || m.contains("tar")
        || m.contains("gzip")
        || low.ends_with(".zip")
        || low.ends_with(".tar.gz")
    {
        icons::file_archive(16.0, t.project_sand)
    } else if m.starts_with("text/")
        || m.contains("json")
        || m.contains("pdf")
        || low.ends_with(".md")
        || low.ends_with(".txt")
        || low.ends_with(".pdf")
    {
        icons::file_text(16.0, t.project_lapis)
    } else {
        icons::file(16.0, t.fg_secondary)
    }
}

/// Render a single contact file transfer card (`FileCard` / `IncomingFile` in `ContactFiles.tsx`).
pub fn view_file_card(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
    key_prefix: &str,
    fv: &FileView,
) -> El {
    let t = tok(cx);
    let cache_key = (fv.holder.clone(), fv.id.clone());
    let (thumb_px, loading_thumb, fetched_path, fetching, fetch_err) = panel_store()
        .lock()
        .ok()
        .map(|g| {
            (
                g.thumbs.get(&cache_key).cloned().flatten(),
                g.loading_thumbs.contains(&cache_key),
                g.fetched_paths.get(&cache_key).cloned(),
                g.fetching_files.contains(&cache_key),
                g.file_errors.get(&cache_key).cloned(),
            )
        })
        .unwrap_or((None, false, None, false, None));

    let effective_path = fetched_path.or_else(|| fv.path.clone());
    let can_thumb = is_image_mime(&fv.media_type, &fv.name) && !fv.holder.is_empty() && !fv.id.is_empty();

    let thumb_box = if let Some(px) = &thumb_px {
        el().size(40.0, 40.0)
            .radius(radius::SM)
            .clip_rounded(radius::SM)
            .border(1.0, t.border_subtle)
            .pixels_fit(px, SurfaceFit::Fill)
    } else {
        let mut box_el = row()
            .size(40.0, 40.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .items_center()
            .justify_center()
            .child(if loading_thumb {
                spinner(14.0, t.fg_tertiary)
            } else {
                file_type_icon(t, &fv.media_type, &fv.name, fv.is_failed)
            });
        if can_thumb && !loading_thumb {
            let h_t = fv.holder.clone();
            let i_t = fv.id.clone();
            box_el = box_el
                .cursor(Cursor::Pointer)
                .help("Load thumbnail")
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    fetch_thumbnail(s, h_t.clone(), i_t.clone());
                });
        }
        box_el
    };

    let size_text = fv.size.map(fmt_bytes).unwrap_or_default();
    let mut sub_parts = Vec::new();
    if !size_text.is_empty() {
        sub_parts.push(size_text);
    }
    if !fv.status_label.is_empty() {
        sub_parts.push(fv.status_label.clone());
    }

    let pct = fv
        .size
        .filter(|&sz| sz > 0 && fv.is_active)
        .map(|sz| (fv.done as f32 / sz as f32).clamp(0.02, 1.0));

    let mut card = col()
        .key(format!("{key_prefix}/file-{}", fv.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::SM)
        .fill(t.bg_layer_1)
        .border(
            1.0,
            if fv.is_failed {
                t.danger_border.alpha(0.45)
            } else {
                t.border_subtle
            },
        );

    let mut top = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(9.0)
        .child(thumb_box)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(fv.name.clone())
                        .font(text_px(12.5, 16.0, weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line()
                        .truncate(),
                )
                .child(
                    text(sub_parts.join(" · "))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(if fv.is_failed {
                            t.danger
                        } else if fv.is_complete {
                            t.success
                        } else {
                            t.fg_tertiary
                        })
                        .single_line(),
                ),
        );

    // Actions: Fetch here · Open · Save as… · Copy path · Allow/Block (when held)
    let mut actions = row().items_center().gap(4.0).flex_wrap();

    if fv.is_held && !fv.exchange.is_empty() {
        let ex_allow = fv.exchange.clone();
        let ex_block = fv.exchange.clone();
        actions = actions
            .child(
                button(cx, "Allow", ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("{key_prefix}/allow-{}", fv.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.rpc.fire::<ContactAnswer>((ex_allow.clone(), true));
                    }),
            )
            .child(
                button(cx, "Block", ButtonVariant::Destructive, ButtonSize::Xs)
                    .key(format!("{key_prefix}/block-{}", fv.id))
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.rpc.fire::<ContactAnswer>((ex_block.clone(), false));
                    }),
            );
    }

    if let Some(local_path) = effective_path {
        let open_path = local_path.clone();
        let copy_path = local_path.clone();
        let copy_key = format!("{key_prefix}/copy-path-{}", fv.id);
        let copied = is_recently_copied(&copy_key);
        let ck = copy_key.clone();

        actions = actions
            .child(
                button(cx, "Open", ButtonVariant::Secondary, ButtonSize::Xs)
                    .key(format!("{key_prefix}/open-{}", fv.id))
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&format!("file://{open_path}"));
                    }),
            )
            .child(
                button(
                    cx,
                    if copied { "Copied" } else { "Copy path" },
                    ButtonVariant::Ghost,
                    ButtonSize::Xs,
                )
                .key(copy_key)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.copy(copy_path.clone());
                    mark_copied(&ck, tx);
                }),
            );

        if !fv.holder.is_empty() && !fv.id.is_empty() {
            let h_exp = fv.holder.clone();
            let i_exp = fv.id.clone();
            let default_name = fv.name.clone();
            actions = actions.child(
                button(cx, "Save as…", ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key_prefix}/export-{}", fv.id))
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let h_cb = h_exp.clone();
                        let i_cb = i_exp.clone();
                        let mut opts = rune::FileDialogOptions::new();
                        opts.title = "Save file".to_owned();
                        opts.file_name = Some(default_name.clone());
                        tx.save_file::<State>(opts, move |s, res, _tx2| {
                            if let Ok(Some(path)) = res {
                                let dest = path.to_string_lossy().into_owned();
                                let k_e = (h_cb.clone(), i_cb.clone());
                                s.rpc.call::<ContactFileExport>(
                                    (h_cb.clone(), i_cb.clone(), dest),
                                    move |_s, exp_res, tx3| {
                                        if let Ok(mut g) = panel_store().lock() {
                                            match exp_res {
                                                Ok(exported) => {
                                                    g.fetched_paths.insert(k_e, exported);
                                                }
                                                Err(err) => {
                                                    g.file_errors.insert(k_e, err.message);
                                                }
                                            }
                                        }
                                        tx3.instant();
                                    },
                                );
                            }
                        });
                    }),
            );
        }
    } else if !fv.holder.is_empty() && !fv.id.is_empty() && !fv.is_failed {
        let sid_f = session_id.to_string();
        let h_f = fv.holder.clone();
        let i_f = fv.id.clone();
        actions = actions.child(
            button(
                cx,
                if fetching {
                    vec![
                        spinner(11.0, t.fg_primary),
                        text("Fetching…")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_primary),
                    ]
                } else {
                    vec![
                        icons::download(11.0, t.fg_primary),
                        text("Fetch here")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_primary),
                    ]
                },
                ButtonVariant::Secondary,
                ButtonSize::Xs,
            )
            .key(format!("{key_prefix}/fetch-{}", fv.id))
            .opacity(if fetching { 0.6 } else { 1.0 })
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let kf = (h_f.clone(), i_f.clone());
                if let Ok(mut g) = panel_store().lock() {
                    if g.fetching_files.contains(&kf) {
                        return;
                    }
                    g.fetching_files.insert(kf.clone());
                    g.file_errors.remove(&kf);
                }
                tx.instant();
                let kf_done = kf.clone();
                s.rpc.call::<ContactFileFetch>(
                    (sid_f.clone(), h_f.clone(), i_f.clone()),
                    move |_s, res, tx| {
                        if let Ok(mut g) = panel_store().lock() {
                            g.fetching_files.remove(&kf_done);
                            match res {
                                Ok(path) => {
                                    g.fetched_paths.insert(kf_done, path);
                                }
                                Err(err) => {
                                    g.file_errors.insert(kf_done, err.message);
                                }
                            }
                        }
                        tx.instant();
                    },
                );
            }),
        );
    }

    top = top.child(actions);
    card = card.child(top);

    if let Some(p) = pct {
        card = card.child(
            col()
                .w_full()
                .h(4.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .child(el().w_frac(p).h_full().radius(radius::FULL).fill(t.fg_accent)),
        );
    }

    if let Some(err) = fv.error.as_deref().or(fetch_err.as_deref()) {
        card = card.child(
            text(err.to_string())
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    card
}

/// Render attached files on `MessagePeer` / `GuestMessage` / `ContactMessageCard` (`PeerFiles`).
pub(crate) fn view_peer_file_refs(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    key_prefix: &str,
    refs: &[String],
    records: &[ContactFile],
) -> El {
    let mut stack = col().w_full().min_w(0.0).gap(5.0);
    if !records.is_empty() {
        for rec in records {
            let fv = file_view_from_record(rec);
            stack = stack.child(view_file_card(s, cx, session_id, key_prefix, &fv));
        }
        return stack;
    }
    let cached_map = panel_store()
        .lock()
        .ok()
        .map(|g| g.files_by_id.clone())
        .unwrap_or_default();

    for (i, r) in refs.iter().enumerate() {
        if let Some(rec) = cached_map.get(r) {
            let fv = file_view_from_record(rec);
            stack = stack.child(view_file_card(s, cx, session_id, key_prefix, &fv));
        } else {
            let name = r.rsplit('/').next().unwrap_or(r).to_string();
            let fv = FileView {
                holder: String::new(),
                id: format!("ref-{i}"),
                name,
                size: None,
                done: 0,
                media_type: String::new(),
                path: if r.starts_with('/') {
                    Some(r.clone())
                } else {
                    None
                },
                error: None,
                inbound: true,
                status_label: "Attached".to_string(),
                is_failed: false,
                is_active: false,
                is_complete: true,
                is_held: false,
                exchange: String::new(),
            };
            stack = stack.child(view_file_card(s, cx, session_id, key_prefix, &fv));
        }
    }
    stack
}

/// Render outbound files on `SendCard` (`SentFiles`).
pub(crate) fn view_sent_files(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    key_prefix: &str,
    input_files: &[String],
    records: &[ContactFile],
) -> El {
    view_peer_file_refs(s, cx, session_id, key_prefix, input_files, records)
}

/// Attach-files bar used inside `AnswerForm` (`AttachFiles` in `ContactFiles.tsx`).
pub(crate) fn view_attach_files(
    cx: &Cx<State>,
    form_key: &str,
    files: &[String],
    disabled: bool,
    on_change: impl Fn(Vec<String>) + 'static,
) -> El {
    let t = tok(cx);
    let cb = std::rc::Rc::new(on_change);
    let mut bar = row().w_full().min_w(0.0).items_center().gap(6.0).flex_wrap();

    if !disabled {
        let existing: Vec<String> = files.to_vec();
        let cb_add = cb.clone();
        bar = bar.child(
            row()
                .key(format!("{form_key}/att-add"))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .cursor(Cursor::Pointer)
                .press_on_return()
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    let mut opts = rune::FileDialogOptions::new();
                    opts.title = "Attach files".to_owned();
                    let cur = existing.clone();
                    let cb_inner = cb_add.clone();
                    tx.open_files::<State>(opts, move |_s, res, tx2| {
                        if let Ok(Some(picked)) = res {
                            let mut next = cur;
                            for p in picked {
                                let ps = p.to_string_lossy().into_owned();
                                if !next.contains(&ps) {
                                    next.push(ps);
                                }
                            }
                            cb_inner(next);
                            tx2.instant();
                        }
                    });
                })
                .child(icons::paperclip(10.0, t.fg_secondary))
                .child(
                    text("Attach…")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                ),
        );
    } else if files.is_empty() {
        return bar.child(
            row()
                .items_center()
                .gap(4.0)
                .child(icons::paperclip(11.0, t.fg_tertiary))
                .child(
                    text("No files attached")
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    for (idx, path) in files.iter().enumerate() {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let mut next = files.to_vec();
        next.remove(idx);
        let cb_rm = cb.clone();
        let chip_el = row()
            .key(format!("{form_key}/att/{idx}"))
            .items_center()
            .gap(4.0)
            .px(6.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .child(icons::paperclip(10.0, t.fg_secondary))
            .child(
                text(name)
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_primary)
                    .single_line()
                    .truncate(),
            )
            .child(if !disabled {
                row()
                    .key(format!("{form_key}/att-rm/{idx}"))
                    .padding(2.0)
                    .radius(radius::FULL)
                    .hover_fill(t.bg_layer_3)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        cb_rm(next.clone());
                        tx.instant();
                    })
                    .child(icons::x(10.0, t.fg_tertiary))
            } else {
                el()
            });
        bar = bar.child(chip_el);
    }

    bar
}

/// Frozen skeleton entry point for `EntryKind::File` (`ContactFiles`).
pub fn view_contact_file(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::File {
        transfer_id,
        name,
        size,
        mime,
        status,
    } = &entry.kind
    else {
        return el();
    };

    let key_prefix = format!("contact-file/{}/{}", ctx.pane_leaf, entry.id);

    // Enrich with live `ContactFile` record if cached
    let live = panel_store()
        .lock()
        .ok()
        .and_then(|g| g.files_by_id.get(transfer_id).cloned());

    let fv = if let Some(rec) = live {
        file_view_from_record(&rec)
    } else {
        let st_low = status.trim().to_ascii_lowercase();
        let is_failed = matches!(st_low.as_str(), "failed" | "error");
        let is_active = matches!(
            st_low.as_str(),
            "queued" | "receiving" | "publishing" | "sending" | "downloading" | "uploading"
        );
        let is_complete = matches!(st_low.as_str(), "received" | "sent" | "done" | "complete");
        let is_held = matches!(st_low.as_str(), "saved" | "held");
        FileView {
            holder: String::new(),
            id: transfer_id.clone(),
            name: name.clone(),
            size: if *size > 0 { Some(*size) } else { None },
            done: if is_complete { *size } else { *size / 2 },
            media_type: mime.clone().unwrap_or_default(),
            path: None,
            error: None,
            inbound: true,
            status_label: status.clone(),
            is_failed,
            is_active,
            is_complete,
            is_held,
            exchange: String::new(),
        }
    };

    view_file_card(s, cx, ctx.session_id, &key_prefix, &fv)
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/RosterCard.tsx`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RosterRow {
    session_id: String,
    name: String,
    status: String,
    running: bool,
    done: bool,
    failed: bool,
    summary: Option<String>,
    tool_calls: Option<u64>,
    cost_label: Option<String>,
}

fn extract_roster_rows(s: &State, ctx: &CardCtx<'_>, input: &Value, output: Option<&Value>, meta: &Value) -> Vec<RosterRow> {
    let mut rows = Vec::new();
    let arr = output
        .and_then(|o| {
            o.as_array()
                .or_else(|| o.get("children").and_then(Value::as_array))
                .or_else(|| o.get("agents").and_then(Value::as_array))
                .or_else(|| o.get("roster").and_then(Value::as_array))
                .or_else(|| o.get("sessions").and_then(Value::as_array))
                .or_else(|| o.get("rows").and_then(Value::as_array))
        })
        .or_else(|| meta.get("rows").and_then(Value::as_array))
        .or_else(|| input.get("agents").and_then(Value::as_array));

    if let Some(items) = arr {
        for item in items {
            let sid = item
                .get("session_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = item
                .get("name")
                .or_else(|| item.get("title"))
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| {
                    if sid.is_empty() {
                        "Subagent".to_string()
                    } else {
                        short_id(&sid)
                    }
                });
            let status = item
                .get("status")
                .or_else(|| item.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("idle")
                .to_string();
            let st_low = status.to_ascii_lowercase();
            let running = matches!(st_low.as_str(), "running" | "active" | "working" | "streaming");
            let failed = matches!(st_low.as_str(), "failed" | "error" | "lost" | "cancelled");
            let done = matches!(st_low.as_str(), "done" | "completed" | "finished" | "idle");
            let summary = item
                .get("summary")
                .or_else(|| item.get("last"))
                .and_then(Value::as_str)
                .map(String::from);
            let tool_calls = item.get("tool_calls").and_then(Value::as_u64);
            let cost_label = item
                .get("cost_usd")
                .and_then(Value::as_f64)
                .filter(|&c| c > 0.0001)
                .map(|c| format!("${c:.3}"));

            rows.push(RosterRow {
                session_id: sid,
                name,
                status,
                running,
                done,
                failed,
                summary,
                tool_calls,
                cost_label,
            });
        }
    }

    // Fallback to live child sessions in `SidebarStore` if tool output had no explicit rows
    if rows.is_empty() {
        for sess in &s.sidebar.store.sessions {
            if sess.parent.as_deref() == Some(ctx.session_id) {
                let name = if !sess.title.trim().is_empty() {
                    sess.title.clone()
                } else {
                    sess.name
                        .clone()
                        .unwrap_or_else(|| short_id(&sess.id))
                };
                rows.push(RosterRow {
                    session_id: sess.id.clone(),
                    name,
                    status: if sess.running {
                        "running".to_string()
                    } else {
                        "idle".to_string()
                    },
                    running: sess.running,
                    done: !sess.running,
                    failed: false,
                    summary: sess.agent.clone(),
                    tool_calls: None,
                    cost_label: None,
                });
            }
        }
    }

    rows
}

/// Frozen skeleton entry point for `RosterCard` (`RosterCard.tsx`).
pub fn view_roster_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        name: tool_name,
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el();
    };

    let t = tok(cx);
    let accent = t.project_lapis;
    let key_prefix = format!("roster-card/{}/{}", ctx.pane_leaf, entry.id);
    let raw_key = format!("roster-raw:{}", entry.id);
    let raw_open = is_expanded(s, ctx.session_id, &raw_key);

    let rows = extract_roster_rows(s, ctx, input, output.as_ref(), meta);
    let total = rows.len();
    let running_n = rows.iter().filter(|r| r.running).count();
    let done_n = rows.iter().filter(|r| r.done).count();
    let failed_n = rows.iter().filter(|r| r.failed).count();
    let tool_running = matches!(status, ToolStatus::Running);

    let cached_cost = panel_store()
        .lock()
        .ok()
        .and_then(|g| g.costs.get(ctx.session_id).cloned());
    let cost_str = cached_cost
        .as_ref()
        .map(|c| cost_short(&[&c.total]))
        .filter(|v| !v.is_empty());

    let mut card = col().w_full().min_w(0.0).px(12.0).py(9.0).gap(8.0);

    // Header
    let sid_raw = ctx.session_id.to_string();
    let rk = raw_key.clone();
    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(if tool_running {
            spinner(14.0, accent)
        } else {
            icons::users(14.0, accent)
        })
        .child(
            text("Roster")
                .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                .color(t.fg_primary)
                .single_line(),
        )
        .child(neutral_chip(
            t,
            format!("{total} agent{}", if total == 1 { "" } else { "s" }),
        ));

    if running_n > 0 {
        hdr = hdr.child(chip(
            format!("{running_n} running"),
            t.info,
            t.info_bg,
            Some(t.info_border.alpha(0.4)),
        ));
    }
    if failed_n > 0 {
        hdr = hdr.child(chip(
            format!("{failed_n} failed"),
            t.danger,
            t.danger_bg,
            Some(t.danger_border.alpha(0.4)),
        ));
    }
    if let Some(cs) = cost_str {
        hdr = hdr.child(neutral_chip(t, cs));
    }

    hdr = hdr.child(spacer()).child(
        button(
            cx,
            vec![if raw_open {
                icons::chevron_down(12.0, t.fg_tertiary)
            } else {
                icons::chevron_right(12.0, t.fg_tertiary)
            }],
            ButtonVariant::Ghost,
            ButtonSize::IconXs,
        )
        .key(format!("{key_prefix}/raw-toggle"))
        .help("Toggle raw tool payload")
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_expanded(s, &sid_raw, &rk);
            tx.instant();
        }),
    );
    card = card.child(hdr);

    // Progress bar when > 0 rows
    if total > 0 {
        let frac = ((done_n + failed_n) as f32 / total as f32).clamp(0.0, 1.0);
        card = card.child(
            col()
                .w_full()
                .h(4.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .child(
                    el().w_frac(frac)
                        .h_full()
                        .radius(radius::FULL)
                        .fill(if failed_n > 0 { t.warning } else { t.success }),
                ),
        );
    }

    // Roster rows (click opens child session)
    if rows.is_empty() {
        card = card.child(
            text(format!("No subagents reported by {tool_name}."))
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else {
        let mut list = col().w_full().min_w(0.0).gap(4.0);
        for (idx, r) in rows.iter().enumerate() {
            let dot = if r.running {
                pulse_dot(7.0, t.info)
            } else if r.failed {
                el().size(7.0, 7.0).radius(radius::FULL).fill(t.danger)
            } else if r.done {
                el().size(7.0, 7.0).radius(radius::FULL).fill(t.success)
            } else {
                el().size(7.0, 7.0)
                    .radius(radius::FULL)
                    .fill(t.fg_tertiary)
            };

            let mut item = row()
                .key(format!("{key_prefix}/row/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(7.0)
                .px(8.0)
                .py(5.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .child(dot)
                .child(
                    text(r.name.clone())
                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                        .color(t.fg_primary)
                        .single_line()
                        .truncate(),
                )
                .child(neutral_chip(t, r.status.clone()));

            if let Some(sum) = &r.summary {
                item = item.child(
                    text(first_line(sum))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .truncate(),
                );
            } else {
                item = item.child(spacer());
            }

            if let Some(tc) = r.tool_calls {
                item = item.child(
                    text(format!("{tc} tools"))
                        .font(text_px(10.5, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .single_line(),
                );
            }
            if let Some(cl) = &r.cost_label {
                item = item.child(
                    text(cl.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .single_line(),
                );
            }

            if !r.session_id.is_empty() {
                let target = r.session_id.clone();
                item = item
                    .hover_fill(t.bg_layer_2)
                    .press_fill(t.bg_layer_3)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        navigate(s, Route::Session(target.clone()), tx);
                    })
                    .child(icons::arrow_up_right(11.0, t.fg_tertiary));
            }

            list = list.child(item);
        }
        card = card.child(list);
    }

    // Raw tool args/output disclosure
    if raw_open {
        let payload = serde_json::json!({
            "tool": tool_name,
            "input": input,
            "output": output,
        });
        let pretty = serde_json::to_string_pretty(&payload).unwrap_or_default();
        card = card.child(
            col()
                .key(format!("{key_prefix}/raw-scroll"))
                .w_full()
                .min_w(0.0)
                .max_h(200.0)
                .padding(8.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec::default())
                .child(
                    text(pretty)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    accent_card(t, key_prefix, accent, card)
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/PresenceChip.tsx`
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceMode {
    Observe,
    Interact,
    Mixed,
}

pub fn presence_label(count: u32, mode: PresenceMode) -> String {
    match (count, mode) {
        (0, PresenceMode::Interact) => "Shared · collaborate".to_string(),
        (0, _) => "Shared".to_string(),
        (1, _) => "1 live".to_string(),
        (n, _) => format!("{n} live"),
    }
}

/// Compact phone/narrow presence pill (`PhonePresence` in `PresenceChip.tsx`).
pub fn view_phone_presence(_s: &State, cx: &Cx<State>, count: u32) -> El {
    if count == 0 {
        return el();
    }
    let t = tok(cx);
    row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(radius::FULL)
        .fill(t.success_bg)
        .border(1.0, t.success_border.alpha(0.4))
        .child(pulse_dot(6.0, t.success))
        .child(
            text(count.to_string())
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(t.success)
                .single_line(),
        )
}

/// Lightweight signature for `view_presence_chip` used by `header::view` memoization.
pub(crate) fn presence_sig(s: &State, session_id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let shares = session_shares(session_id);
    let live = live_shares(&shares);
    let presences = session_presence(session_id);
    let slice_guests = s
        .session
        .slices
        .get(session_id)
        .map(|sl| sl.shared_guests as u32)
        .unwrap_or(0);
    slice_guests.hash(&mut h);
    live.len().hash(&mut h);
    for sh in &live {
        sh.id.hash(&mut h);
        std::mem::discriminant(&sh.mode).hash(&mut h);
        sh.viewers.hash(&mut h);
    }
    presences.len().hash(&mut h);
    for p in &presences {
        p.share.hash(&mut h);
        p.count.hash(&mut h);
    }
    h.finish()
}

/// Frozen skeleton entry point for `PresenceChip` (`PresenceChip.tsx`).
pub fn view_presence_chip(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let shares = session_shares(session_id);
    let live = live_shares(&shares);
    let presences = session_presence(session_id);
    let slice_guests = s
        .session
        .slices
        .get(session_id)
        .map(|sl| sl.shared_guests as u32)
        .unwrap_or(0);

    if live.is_empty() && slice_guests == 0 {
        return el();
    }

    let t = tok(cx);
    let total_viewers: u32 = if !live.is_empty() {
        live.iter()
            .map(|sh| {
                presence_of(&presences, &sh.id)
                    .map(|p| p.count)
                    .unwrap_or(sh.viewers)
            })
            .sum::<u32>()
            .max(slice_guests)
    } else {
        slice_guests
    };

    let has_interact = live.iter().any(|sh| sh.mode == ChatShareMode::Interact);
    let has_observe = live.iter().any(|sh| sh.mode == ChatShareMode::Observe);
    let mode = match (has_interact, has_observe) {
        (true, true) => PresenceMode::Mixed,
        (true, false) => PresenceMode::Interact,
        _ => PresenceMode::Observe,
    };

    let pop_key = format!("presence-popover:{session_id}");
    let open = s.ui.is_open(&pop_key);
    let pk_toggle = pop_key.clone();

    let (fg, bg, border) = if total_viewers > 0 {
        (t.success, t.success_bg, t.success_border.alpha(0.45))
    } else if has_interact {
        (t.info, t.info_bg, t.info_border.alpha(0.45))
    } else {
        (t.fg_secondary, t.bg_layer_1, t.border_default)
    };

    let trigger = row()
        .key(format!("presence-chip:{session_id}"))
        .items_center()
        .gap(5.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .hover_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.toggle(pk_toggle.clone());
            tx.instant();
        })
        .child(if total_viewers > 0 {
            pulse_dot(6.5, t.success)
        } else if has_interact {
            icons::messages_square(12.0, fg)
        } else {
            icons::eye(12.0, fg)
        })
        .child(
            text(presence_label(total_viewers, mode))
                .font(text_px(11.5, 14.0, weight::MEDIUM))
                .color(fg)
                .single_line(),
        );

    // Popover `ViewerList`
    let mut pop_content = col().w_full().min_w(0.0).gap(8.0);
    pop_content = pop_content.child(
        row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(
                text(viewers_text(total_viewers))
                    .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(spacer())
            .child(neutral_chip(
                t,
                format!("{} link{}", live.len().max(1), if live.len() <= 1 { "" } else { "s" }),
            )),
    );

    let all_viewers: Vec<_> = presences.iter().flat_map(|p| p.viewers.iter()).collect();
    if all_viewers.is_empty() {
        let note = if total_viewers > 0 {
            format!("{} connected right now.", viewers_text(total_viewers))
        } else {
            "No guests are currently connected.".to_string()
        };
        pop_content = pop_content.child(
            text(note)
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    } else {
        let mut vlist = col().w_full().min_w(0.0).gap(5.0);
        for (idx, v) in all_viewers.iter().enumerate() {
            let name = if v.name.trim().is_empty() {
                "Guest".to_string()
            } else {
                v.name.clone()
            };
            let since = if v.since_ms > 0 {
                ago(v.since_ms, now_ms())
            } else {
                String::new()
            };
            vlist = vlist.child(
                row()
                    .key(format!("presence-v:{session_id}:{idx}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(sender_circle(t, &format!("guest:{name}"), &name, 18.0))
                    .child(
                        text(name)
                            .font(text_px(12.0, 16.0, weight::MEDIUM))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .single_line()
                            .truncate(),
                    )
                    .child(if v.sockets > 1 {
                        neutral_chip(t, format!("{} tabs", v.sockets))
                    } else {
                        el()
                    })
                    .child(clock_el(t, &since)),
            );
        }
        pop_content = pop_content.child(vlist);
        let summary = names_text(
            &all_viewers
                .iter()
                .map(|v| (*v).clone())
                .collect::<Vec<_>>(),
        );
        if !summary.is_empty() {
            pop_content = pop_content.child(
                text(summary)
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            );
        }
    }

    let sid_manage = session_id.to_string();
    let pk_close = pop_key.clone();
    pop_content = pop_content
        .child(el().w_full().h(1.0).fill(t.border_subtle))
        .child(
            row().w_full().justify_end().child(
                button(cx, "Manage links…", ButtonVariant::Secondary, ButtonSize::Xs)
                    .key(format!("presence-manage:{session_id}"))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.close(&pk_close);
                        s.session.open_sheet = Some((sid_manage.clone(), OpenSheet::ShareChat));
                        refresh_shares(s, sid_manage.clone());
                        tx.instant();
                    }),
            ),
        );

    let pk_on_close = pop_key.clone();
    popover_with(
        cx,
        pop_key,
        open,
        trigger,
        pop_content,
        PopoverProps::default()
            .side(Side::Bottom)
            .width(Some(260.0))
            .padding(10.0)
            .wire_trigger_toggle(false)
            .a11y_label("Live viewers")
            .on_close(move |s: &mut State, tx: &mut Tx| {
                s.ui.close(&pk_on_close);
                tx.instant();
            }),
    )
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/Peers.tsx`
// ---------------------------------------------------------------------------

fn peer_kind_label(kind: PeerKind) -> &'static str {
    match kind {
        PeerKind::Native => "session",
        PeerKind::Acp => "harness",
        PeerKind::Node => "node",
        PeerKind::A2a => "a2a",
        PeerKind::Parent => "parent",
    }
}

fn peer_rel_label(rel: PeerRelationship) -> &'static str {
    match rel {
        PeerRelationship::Parent => "parent",
        PeerRelationship::Child => "child",
        PeerRelationship::Sibling => "sibling",
        PeerRelationship::Ancestor => "ancestor",
        PeerRelationship::Descendant => "descendant",
        PeerRelationship::Root => "root",
        PeerRelationship::Remote => "remote",
    }
}

fn peer_state_label(st: PeerState) -> &'static str {
    match st {
        PeerState::Idle => "idle",
        PeerState::Running => "running",
        PeerState::Awaiting => "awaiting",
        PeerState::Stored => "stored",
        PeerState::Offline => "offline",
        PeerState::Remote => "remote",
    }
}

/// Full `Peers` panel (`Directory`, `Requests`, `Focused` deep-link) from `Peers.tsx`.
pub fn view_peers_panel(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    focused_exchange: Option<&str>,
) -> El {
    let t = tok(cx);
    let (tab, pending_only, peer_page, msg_page, loading_p, loading_m, err_p, err_m) =
        panel_store()
            .lock()
            .ok()
            .map(|g| {
                (
                    g.active_tab.get(session_id).copied().unwrap_or_default(),
                    g.pending_only.get(session_id).copied().unwrap_or(false),
                    g.peer_pages.get(session_id).cloned(),
                    g.message_pages.get(session_id).cloned(),
                    g.loading_peers.contains(session_id),
                    g.loading_messages.contains(session_id),
                    g.peer_errors.get(session_id).cloned(),
                    g.message_errors.get(session_id).cloned(),
                )
            })
            .unwrap_or_default();

    let mut panel = col()
        .key(format!("peers-panel:{session_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .gap(10.0)
        .padding(12.0);

    // Tab bar + Refresh
    let sid_dir = session_id.to_string();
    let sid_req = session_id.to_string();
    let sid_ref = session_id.to_string();
    let pend_count = msg_page
        .as_ref()
        .map(|p| p.awaiting_answer.len() + p.awaiting_reply.len())
        .unwrap_or(0);

    let tabs = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(
            button(
                cx,
                "Directory",
                if tab == PeersTab::Directory {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::Xs,
            )
            .key(format!("peers-tab-dir:{session_id}"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Ok(mut g) = panel_store().lock() {
                    g.active_tab.insert(sid_dir.clone(), PeersTab::Directory);
                }
                refresh_peers(s, sid_dir.clone(), None);
                tx.instant();
            }),
        )
        .child(
            button(
                cx,
                if pend_count > 0 {
                    format!("Requests ({pend_count})")
                } else {
                    "Requests".to_string()
                },
                if tab == PeersTab::Requests {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Ghost
                },
                ButtonSize::Xs,
            )
            .key(format!("peers-tab-req:{session_id}"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if let Ok(mut g) = panel_store().lock() {
                    g.active_tab.insert(sid_req.clone(), PeersTab::Requests);
                }
                refresh_peer_messages(s, sid_req.clone(), None, pending_only);
                tx.instant();
            }),
        )
        .child(spacer())
        .child(
            button(
                cx,
                vec![if loading_p || loading_m {
                    spinner(12.0, t.fg_tertiary)
                } else {
                    icons::refresh_cw(12.0, t.fg_tertiary)
                }],
                ButtonVariant::Ghost,
                ButtonSize::IconXs,
            )
            .key(format!("peers-refresh:{session_id}"))
            .help("Refresh peers and requests")
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                refresh_peers(s, sid_ref.clone(), None);
                refresh_peer_messages(s, sid_ref.clone(), None, pending_only);
            }),
        );
    panel = panel.child(tabs);

    // Optional Focused exchange deep-link card
    if let Some(focus_id) = focused_exchange.filter(|v| !v.is_empty()) {
        let rec = crate::session::message_peer::cached_peer_record(session_id, focus_id);
        panel = panel.child(provenance_view(
            cx,
            &format!("peers-focused:{session_id}"),
            session_id,
            focus_id,
            rec.as_ref().map(|r| r.from.as_str()).unwrap_or(""),
            rec.as_ref(),
            false,
            None,
        ));
    }

    match tab {
        PeersTab::Directory => {
            let filter_key = format!("peers-filter:{session_id}");
            let filter_q = get_draft(&filter_key);
            panel = panel.child(editable_field(
                cx,
                filter_key,
                &filter_q,
                "Filter peers by name, project, or address…",
                false,
                None,
                false,
                None,
            ));

            if let Some(err) = err_p {
                panel = panel.child(
                    text(err)
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }

            if let Some(page) = peer_page {
                if !page.partial.is_empty() {
                    let sid_retry = session_id.to_string();
                    panel = panel.child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .items_center()
                            .gap(6.0)
                            .px(9.0)
                            .py(6.0)
                            .radius(radius::SM)
                            .fill(t.warning_bg)
                            .border(1.0, t.warning_border.alpha(0.45))
                            .child(icons::triangle_alert(12.0, t.warning))
                            .child(
                                text(format!(
                                    "Unreachable machines: {}",
                                    page.partial.join(", ")
                                ))
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.warning)
                                .grow(1.0)
                                .min_w(0.0)
                                .wrap(),
                            )
                            .child(
                                button(cx, "Retry", ButtonVariant::Ghost, ButtonSize::Xs).on_press(
                                    move |s: &mut State, _tx: &mut Tx| {
                                        refresh_peers(s, sid_retry.clone(), None);
                                    },
                                ),
                            ),
                    );
                }

                let q = filter_q.trim().to_ascii_lowercase();
                let filtered: Vec<&PeerInfo> = page
                    .peers
                    .iter()
                    .filter(|p| {
                        q.is_empty()
                            || p.name.to_ascii_lowercase().contains(&q)
                            || p.address.to_ascii_lowercase().contains(&q)
                            || p.title
                                .as_deref()
                                .is_some_and(|v| v.to_ascii_lowercase().contains(&q))
                            || p.project
                                .as_deref()
                                .is_some_and(|v| v.to_ascii_lowercase().contains(&q))
                    })
                    .collect();

                let mut list = col()
                    .key(format!("peers-dir-scroll:{session_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(6.0)
                    .scroll(ScrollSpec::default());

                if filtered.is_empty() {
                    list = list.child(
                        text("No matching peers.")
                            .font(text_px(12.0, 16.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    );
                } else {
                    for (idx, peer) in filtered.iter().enumerate() {
                        let title = peer
                            .title
                            .as_deref()
                            .filter(|v| !v.trim().is_empty())
                            .unwrap_or(&peer.name);
                        let copy_key = format!("peer-addr-copy:{session_id}:{idx}");
                        let copied = is_recently_copied(&copy_key);
                        let addr_copy = peer.address.clone();
                        let ck = copy_key.clone();
                        let open_sid = peer.address.strip_prefix("session:").map(String::from);

                        let mut row_card = col()
                            .key(format!("peer-row:{session_id}:{idx}"))
                            .w_full()
                            .min_w(0.0)
                            .gap(5.0)
                            .px(10.0)
                            .py(8.0)
                            .radius(radius::SM)
                            .fill(t.bg_layer_1)
                            .border(1.0, t.border_subtle);

                        let mut top = row()
                            .w_full()
                            .min_w(0.0)
                            .items_center()
                            .gap(6.0)
                            .flex_wrap()
                            .child(sender_circle(t, &peer.address, title, 20.0))
                            .child(
                                text(title.to_string())
                                    .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                                    .color(t.fg_primary)
                                    .single_line()
                                    .truncate(),
                            )
                            .child(neutral_chip(t, peer_kind_label(peer.kind)))
                            .child(neutral_chip(t, peer_rel_label(peer.relationship)))
                            .child(neutral_chip(t, peer_state_label(peer.state)))
                            .child(spacer());

                        if let Some(sid_open) = open_sid {
                            top = top.child(
                                button(cx, "Open", ButtonVariant::Ghost, ButtonSize::Xs)
                                    .key(format!("peer-open:{session_id}:{idx}"))
                                    .on_press(move |s: &mut State, tx: &mut Tx| {
                                        navigate(s, Route::Session(sid_open.clone()), tx);
                                    }),
                            );
                        }
                        top = top.child(
                            button(
                                cx,
                                if copied { "Copied" } else { "Copy address" },
                                ButtonVariant::Ghost,
                                ButtonSize::Xs,
                            )
                            .key(copy_key)
                            .on_press(move |_s: &mut State, tx: &mut Tx| {
                                tx.copy(addr_copy.clone());
                                mark_copied(&ck, tx);
                            }),
                        );
                        row_card = row_card.child(top);

                        let mut sub = vec![peer.address.clone()];
                        if let Some(eng) = &peer.engine {
                            sub.push(eng.clone());
                        }
                        if let Some(proj) = &peer.project {
                            sub.push(proj.clone());
                        }
                        row_card = row_card.child(
                            text(sub.join(" · "))
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_tertiary)
                                .single_line()
                                .truncate(),
                        );

                        list = list.child(row_card);
                    }
                }

                if let Some(cursor) = page.cursor {
                    let sid_more = session_id.to_string();
                    list = list.child(
                        row().w_full().justify_center().pt(4.0).child(
                            button(cx, "More peers", ButtonVariant::Secondary, ButtonSize::Xs)
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    refresh_peers(s, sid_more.clone(), Some(cursor.clone()));
                                }),
                        ),
                    );
                }

                panel = panel.child(list);
            } else {
                let sid_load = session_id.to_string();
                panel = panel.child(
                    row().items_center().gap(8.0).child(
                        button(cx, "Load peer directory", ButtonVariant::Secondary, ButtonSize::Xs)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                refresh_peers(s, sid_load.clone(), None);
                            }),
                    ),
                );
            }
        }
        PeersTab::Requests => {
            let sid_p = session_id.to_string();
            let toggle_row = row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    switch_with(
                        cx,
                        format!("peers-pending-only:{session_id}"),
                        pending_only,
                        SwitchProps::default()
                            .size(SwitchSize::Sm)
                            .a11y_label("Pending only"),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let next = !pending_only;
                        if let Ok(mut g) = panel_store().lock() {
                            g.pending_only.insert(sid_p.clone(), next);
                        }
                        refresh_peer_messages(s, sid_p.clone(), None, next);
                        tx.instant();
                    }),
                )
                .child(
                    text("Pending only")
                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                );
            panel = panel.child(toggle_row);

            if let Some(err) = err_m {
                panel = panel.child(
                    text(err)
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }

            if let Some(page) = msg_page {
                let mut list = col()
                    .key(format!("peers-req-scroll:{session_id}"))
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(8.0)
                    .scroll(ScrollSpec::default());

                if page.messages.is_empty() {
                    list = list.child(
                        text("No peer requests yet.")
                            .font(text_px(12.0, 16.0, weight::NORMAL))
                            .color(t.fg_tertiary),
                    );
                } else {
                    for rec in &page.messages {
                        let await_ans = page.awaiting_answer.iter().any(|x| x == &rec.receipt.id);
                        let await_rep = page.awaiting_reply.iter().any(|x| x == &rec.receipt.id);
                        list = list.child(view_peer_request_row(
                            s,
                            cx,
                            session_id,
                            rec,
                            await_ans,
                            await_rep,
                        ));
                    }
                }

                if let Some(cursor) = page.cursor {
                    let sid_old = session_id.to_string();
                    list = list.child(
                        row().w_full().justify_center().pt(4.0).child(
                            button(cx, "Older requests", ButtonVariant::Secondary, ButtonSize::Xs)
                                .on_press(move |s: &mut State, _tx: &mut Tx| {
                                    refresh_peer_messages(
                                        s,
                                        sid_old.clone(),
                                        Some(cursor.clone()),
                                        pending_only,
                                    );
                                }),
                        ),
                    );
                }
                panel = panel.child(list);
            } else {
                let sid_load = session_id.to_string();
                panel = panel.child(
                    row().items_center().gap(8.0).child(
                        button(cx, "Load peer requests", ButtonVariant::Secondary, ButtonSize::Xs)
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                refresh_peer_messages(s, sid_load.clone(), None, pending_only);
                            }),
                    ),
                );
            }
        }
    }

    panel
}

fn view_peer_request_row(
    s: &State,
    cx: &Cx<State>,
    session_id: &str,
    rec: &PeerRecord,
    awaiting_answer: bool,
    awaiting_reply: bool,
) -> El {
    let t = tok(cx);
    let key_prefix = format!("peer-req:{session_id}:{}", rec.receipt.id);
    let sender = resolve_sender(s, &rec.from, None, &Directory::default());
    let clock = format_clock(0, Some(&rec.created_at));
    let tr = track_of(
        rec.receipt.state,
        rec.receipt.error.as_deref(),
        awaiting_answer || awaiting_reply,
    );
    let ans_key = format!("peer-req-ans:{}", rec.receipt.id);
    let insp_key = format!("peer-req-insp:{}", rec.receipt.id);
    let ans_open = is_expanded(s, session_id, &ans_key);
    let insp_open = is_expanded(s, session_id, &insp_key);

    let mut card = card_shell(t, key_prefix.clone()).px(10.0).py(8.0).gap(6.0);
    card = card.child(sender_head(
        cx,
        &key_prefix,
        &sender,
        &clock,
        rec.contact_mode,
        awaiting_answer,
    ));

    let mut badges = row().items_center().gap(5.0).flex_wrap();
    let (fg, bg, brd) = match tr.tone {
        TrackTone::Success => (t.success, t.success_bg, t.success_border.alpha(0.4)),
        TrackTone::Warning => (t.warning, t.warning_bg, t.warning_border.alpha(0.4)),
        TrackTone::Danger => (t.danger, t.danger_bg, t.danger_border.alpha(0.4)),
        TrackTone::Muted => (t.fg_secondary, t.bg_layer_2, t.border_subtle),
    };
    badges = badges.child(chip(tr.label, fg, bg, Some(brd)));
    if awaiting_reply {
        badges = badges.child(chip(
            "Waiting for reply",
            t.warning,
            t.warning_bg,
            Some(t.warning_border.alpha(0.45)),
        ));
    }
    if let Some(m) = rec.contact_mode {
        badges = badges.child(neutral_chip(t, cap_label(m)));
    }
    card = card.child(badges);

    if !rec.text.trim().is_empty() {
        card = card.child(
            text(first_line(&rec.text))
                .font(text_px(12.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    let sid_a = session_id.to_string();
    let ak = ans_key.clone();
    let sid_i = session_id.to_string();
    let ik = insp_key.clone();
    let mut actions = row().items_center().gap(6.0).flex_wrap();
    if awaiting_answer || awaiting_reply {
        let lbl = if awaiting_answer {
            "Answer as this chat"
        } else {
            "Resolve wait"
        };
        actions = actions.child(
            button(cx, lbl, ButtonVariant::Secondary, ButtonSize::Xs)
                .key(format!("{key_prefix}/btn-ans"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    toggle_expanded(s, &sid_a, &ak);
                    tx.instant();
                }),
        );
    }
    actions = actions.child(
        button(
            cx,
            if insp_open { "Hide inspect" } else { "Inspect" },
            ButtonVariant::Ghost,
            ButtonSize::Xs,
        )
        .key(format!("{key_prefix}/btn-insp"))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_expanded(s, &sid_i, &ik);
            tx.instant();
        }),
    );
    card = card.child(actions);

    if ans_open {
        card = card.child(answer_form_view(
            cx,
            &format!("peer-req-form:{session_id}:{}", rec.receipt.id),
            session_id,
            &rec.receipt.id,
            if awaiting_answer {
                "Send answer"
            } else {
                "Resolve wait"
            },
            if awaiting_answer {
                "Answer on behalf of this session…"
            } else {
                "Provide text to resolve the waiting tool call…"
            },
            awaiting_answer,
            Some((session_id.to_string(), ans_key)),
        ));
    }

    if insp_open {
        card = card.child(provenance_view(
            cx,
            &key_prefix,
            session_id,
            &rec.receipt.id,
            &rec.from,
            Some(rec),
            false,
            None,
        ));
    }

    card
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/broadcast.ts`
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BroadcastCounts {
    pub total: usize,
    pub running: usize,
    pub idle: usize,
    pub desks: usize,
}

pub fn is_root(sess: &SessionSummary) -> bool {
    sess.parent.is_none() && sess.stream_of.is_none()
}

pub fn session_title(sess: &SessionSummary) -> String {
    if !sess.title.trim().is_empty() {
        sess.title.clone()
    } else if let Some(d) = sess.desk.as_deref().filter(|v| !v.is_empty()) {
        format!("{d}'s desk")
    } else if let Some(n) = sess.name.as_deref().filter(|v| !v.is_empty()) {
        n.to_string()
    } else {
        short_id(&sess.id)
    }
}

pub fn is_busy(sess: &SessionSummary) -> bool {
    sess.running
}

pub fn active_descendants<'a>(
    sessions: &'a [SessionSummary],
    root_id: &str,
) -> Vec<&'a SessionSummary> {
    sessions
        .iter()
        .filter(|s| s.parent.as_deref() == Some(root_id) && is_busy(s))
        .collect()
}

pub fn running_roots(sessions: &[SessionSummary]) -> Vec<&SessionSummary> {
    sessions
        .iter()
        .filter(|s| is_root(s) && !s.archived && is_busy(s))
        .collect()
}

pub fn all_roots(sessions: &[SessionSummary]) -> Vec<&SessionSummary> {
    sessions
        .iter()
        .filter(|s| is_root(s) && !s.archived && s.desk.is_none())
        .collect()
}

pub fn desk_roots(sessions: &[SessionSummary]) -> Vec<&SessionSummary> {
    sessions
        .iter()
        .filter(|s| is_root(s) && !s.archived && s.desk.is_some())
        .collect()
}

pub fn counts(sessions: &[SessionSummary]) -> BroadcastCounts {
    let mut c = BroadcastCounts::default();
    for s in sessions {
        if !is_root(s) || s.archived {
            continue;
        }
        c.total += 1;
        if s.desk.is_some() {
            c.desks += 1;
        }
        if is_busy(s) {
            c.running += 1;
        } else {
            c.idle += 1;
        }
    }
    c
}

pub fn summarize(selected: &[&SessionSummary]) -> String {
    let n = selected.len();
    if n == 0 {
        return "No sessions selected".to_string();
    }
    let running = selected.iter().filter(|s| is_busy(s)).count();
    if running > 0 {
        format!(
            "{n} session{} ({running} running)",
            if n == 1 { "" } else { "s" }
        )
    } else {
        format!("{n} session{}", if n == 1 { "" } else { "s" })
    }
}

pub fn outcome_lines(results: &[(String, Result<(), String>)]) -> Vec<String> {
    results
        .iter()
        .map(|(name, res)| match res {
            Ok(()) => format!("✓ {name}"),
            Err(e) => format!("✗ {name}: {e}"),
        })
        .collect()
}
