//! Share chat dialog (`ShareChatDialog`), active links manager (`ChatSharesList`),
//! shared-session banner (`SharedBanner`), and `chatshare-wire.ts` helpers.
//!
//! Lane: `session-peers-harness`.
//! React sources:
//! - `crates/desktop/ui/src/components/chatshare/ShareChatDialog.tsx`
//! - `crates/desktop/ui/src/components/chatshare/ChatSharesList.tsx`
//! - `crates/desktop/ui/src/components/chatshare/SharedBanner.tsx`
//! - `crates/desktop/ui/src/components/chatshare/chatshare-wire.ts`

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::OpenSheet;
use crate::session::message_peer::{
    chip, editable_field, get_draft, is_recently_copied, mark_copied, neutral_chip, set_draft,
    spinner,
};
use crate::theme::{Tok, radius, text_px, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, DialogProps, SwitchProps, SwitchSize, button, dialog_description,
    dialog_header, dialog_title, dialog_with, switch_with,
};
use crate::wire::methods::{
    ChatShareCreate, ChatShareLink as ChatShareLinkRpc, ChatShareList, ChatSharePresence as ChatSharePresenceRpc,
    ChatShareRevoke, ChatShareRotateKey,
};
use crate::wire::types::{
    ChatShare, ChatShareCreated, ChatShareCreatedBy, ChatShareMode, ChatSharePresence,
    ChatShareState, ChatShareViewer, Expiry, Risk,
};

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/chatshare-wire.ts`
// ---------------------------------------------------------------------------

pub const LABEL_MAX: usize = 60;
pub const DEFAULT_EXPIRY: Expiry = Expiry::V8h;

pub const EXPIRIES: &[(Expiry, &str)] = &[
    (Expiry::V1h, "1 hour"),
    (Expiry::V8h, "8 hours"),
    (Expiry::V24h, "24 hours"),
    (Expiry::V7d, "7 days"),
];

pub fn ceiling_label(risk: Risk) -> &'static str {
    match risk {
        Risk::ReadOnly => "Read only",
        Risk::Mutating => "Can edit",
        Risk::Destructive => "Can delete",
    }
}

pub fn mode_label(mode: ChatShareMode) -> &'static str {
    match mode {
        ChatShareMode::Observe => "Read-only",
        ChatShareMode::Interact => "Collaborate",
    }
}

pub fn live_shares(shares: &[ChatShare]) -> Vec<&ChatShare> {
    shares
        .iter()
        .filter(|sh| sh.state != ChatShareState::Ended)
        .collect()
}

pub fn presence_of<'a>(
    presences: &'a [ChatSharePresence],
    share_id: &str,
) -> Option<&'a ChatSharePresence> {
    presences.iter().find(|p| p.share == share_id)
}

pub fn viewers_text(count: u32) -> String {
    match count {
        0 => "No viewers".to_string(),
        1 => "1 viewer".to_string(),
        n => format!("{n} viewers"),
    }
}

pub fn names_text(viewers: &[ChatShareViewer]) -> String {
    let names: Vec<&str> = viewers
        .iter()
        .map(|v| v.name.trim())
        .filter(|n| !n.is_empty())
        .collect();
    match names.len() {
        0 => String::new(),
        1 => names[0].to_string(),
        2 => format!("{} and {}", names[0], names[1]),
        n => format!("{}, {} +{} more", names[0], names[1], n - 2),
    }
}

pub fn expires_text(expires_ms: u64, now: u64) -> String {
    if expires_ms <= now {
        return "expired".to_string();
    }
    let rem_s = (expires_ms - now) / 1_000;
    if rem_s < 60 {
        "<1m left".to_string()
    } else if rem_s < 3_600 {
        format!("{}m left", rem_s / 60)
    } else if rem_s < 86_400 {
        let h = rem_s / 3_600;
        let m = (rem_s % 3_600) / 60;
        if m == 0 {
            format!("{h}h left")
        } else {
            format!("{h}h {m}m left")
        }
    } else {
        let d = rem_s / 86_400;
        format!("{d}d left")
    }
}

pub fn banner_text(shares: &[&ChatShare], total_viewers: u32) -> String {
    let has_interact = shares.iter().any(|s| s.mode == ChatShareMode::Interact);
    let mode_word = if has_interact { "Collaborate" } else { "Read-only" };
    if total_viewers > 0 {
        format!("Shared · {mode_word} · {}", viewers_text(total_viewers))
    } else {
        format!(
            "Shared · {mode_word} · {} active link{}",
            shares.len(),
            if shares.len() == 1 { "" } else { "s" }
        )
    }
}

/// Detect setup refusal error messages where public sharing / tunnel must be configured first.
pub fn setup_refusal(err: &str) -> Option<&'static str> {
    let low = err.to_ascii_lowercase();
    if low.contains("sharing is off")
        || low.contains("public sharing")
        || low.contains("not enabled")
        || low.contains("disabled")
        || low.contains("edge")
        || low.contains("tunnel")
    {
        Some("Public chat sharing is not enabled on this engine yet.")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Reactive sidecar store for ShareChatDialog & live shares/presence
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct FormState {
    mode: ChatShareMode,
    ceiling: Risk,
    expiry: Expiry,
    key_required: bool,
    submitting: bool,
    error: Option<String>,
    created: Option<ChatShareCreated>,
}

impl Default for FormState {
    fn default() -> Self {
        Self {
            mode: ChatShareMode::Observe,
            ceiling: Risk::ReadOnly,
            expiry: DEFAULT_EXPIRY,
            key_required: true,
            submitting: false,
            error: None,
            created: None,
        }
    }
}

#[derive(Default)]
struct ShareChatStore {
    forms: BTreeMap<String, FormState>,
    shares_by_session: BTreeMap<String, Vec<ChatShare>>,
    presence_by_session: BTreeMap<String, Vec<ChatSharePresence>>,
    loading_sessions: BTreeSet<String>,
    loaded_sessions: BTreeSet<String>,
    /// Share ids currently executing rotate-key or revoke or copy-link.
    busy_shares: BTreeSet<String>,
    /// One-time rotated keys revealed inline per share id.
    rotated_keys: BTreeMap<String, String>,
    /// Per-share action error message.
    share_errors: BTreeMap<String, String>,
}

fn share_store() -> &'static Mutex<ShareChatStore> {
    static STORE: OnceLock<Mutex<ShareChatStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(ShareChatStore::default()))
}

/// Read cached active shares for `session_id` (also used by `PresenceChip`).
pub(crate) fn session_shares(session_id: &str) -> Vec<ChatShare> {
    share_store()
        .lock()
        .ok()
        .and_then(|g| g.shares_by_session.get(session_id).cloned())
        .unwrap_or_default()
}

/// Read cached presence records for `session_id` (also used by `PresenceChip`).
pub(crate) fn session_presence(session_id: &str) -> Vec<ChatSharePresence> {
    share_store()
        .lock()
        .ok()
        .and_then(|g| g.presence_by_session.get(session_id).cloned())
        .unwrap_or_default()
}

/// Upsert a `ChatShareChanged` event into the local share cache.
pub fn on_share_changed(share: ChatShare) {
    if let Ok(mut g) = share_store().lock() {
        let list = g.shares_by_session.entry(share.session.clone()).or_default();
        if let Some(pos) = list.iter().position(|x| x.id == share.id) {
            if share.state == ChatShareState::Ended {
                list.remove(pos);
            } else {
                list[pos] = share;
            }
        } else if share.state != ChatShareState::Ended {
            list.insert(0, share);
        }
    }
}

/// Upsert a `ChatSharePresence` event into the local presence cache.
pub fn on_presence_event(p: ChatSharePresence) {
    if let Ok(mut g) = share_store().lock() {
        let list = g.presence_by_session.entry(p.session.clone()).or_default();
        if let Some(pos) = list.iter().position(|x| x.share == p.share) {
            list[pos] = p.clone();
        } else {
            list.push(p.clone());
        }
        if let Some(shares) = g.shares_by_session.get_mut(&p.session)
            && let Some(sh) = shares.iter_mut().find(|x| x.id == p.share)
        {
            sh.viewers = p.count;
        }
    }
}

/// Fetch active shares and presence for `session_id` via `ChatShareList` & `ChatSharePresence`.
pub fn refresh_shares(s: &mut State, session_id: String) {
    {
        let Ok(mut g) = share_store().lock() else {
            return;
        };
        if g.loading_sessions.contains(&session_id) {
            return;
        }
        g.loading_sessions.insert(session_id.clone());
    }
    let sid_list = session_id.clone();
    s.rpc.call::<ChatShareList>(
        (Some(session_id.clone()), Some(false)),
        move |_s, res, tx| {
            if let Ok(mut g) = share_store().lock() {
                g.loading_sessions.remove(&sid_list);
                g.loaded_sessions.insert(sid_list.clone());
                if let Ok(shares) = res {
                    g.shares_by_session.insert(sid_list.clone(), shares);
                }
            }
            tx.instant();
        },
    );
    let sid_pres = session_id.clone();
    s.rpc.call::<ChatSharePresenceRpc>((Some(session_id),), move |_s, res, tx| {
        if let Ok(mut g) = share_store().lock()
            && let Ok(presences) = res
        {
            g.presence_by_session.insert(sid_pres.clone(), presences);
        }
        tx.instant();
    });
}

fn form_for(session_id: &str) -> FormState {
    share_store()
        .lock()
        .ok()
        .and_then(|g| g.forms.get(session_id).cloned())
        .unwrap_or_default()
}

fn update_form(session_id: &str, f: impl FnOnce(&mut FormState)) {
    if let Ok(mut g) = share_store().lock() {
        let entry = g.forms.entry(session_id.to_string()).or_default();
        f(entry);
    }
}

fn close_share_dialog(s: &mut State, session_id: &str, tx: &mut Tx) {
    if let Some((sid, OpenSheet::ShareChat)) = &s.session.open_sheet
        && sid == session_id
    {
        s.session.open_sheet = None;
    }
    s.ui.close(&format!("share-chat:{session_id}"));
    update_form(session_id, |f| {
        f.created = None;
        f.error = None;
    });
    if let Ok(mut g) = share_store().lock() {
        g.rotated_keys.clear();
    }
    tx.instant();
}

// ---------------------------------------------------------------------------
// Sub-components: Field, Choice, Secret, Created, Refusal
// ---------------------------------------------------------------------------

fn field_block(t: &Tok, title: &str, subtitle: Option<&str>, content: El) -> El {
    let mut c = col().w_full().min_w(0.0).gap(6.0).child(
        col()
            .w_full()
            .min_w(0.0)
            .gap(1.0)
            .child(
                text(title.to_string())
                    .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(if let Some(sub) = subtitle {
                text(sub.to_string())
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap()
            } else {
                el()
            }),
    );
    c = c.child(content);
    c
}

fn choice_card(
    t: &Tok,
    key: String,
    selected: bool,
    icon: El,
    title: &str,
    subtitle: &str,
    on_pick: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let border_col = if selected {
        t.fg_accent
    } else {
        t.border_default
    };
    let bg_col = if selected {
        t.fg_accent.alpha(0.08)
    } else {
        t.bg_layer_1
    };

    col()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .gap(3.0)
        .px(10.0)
        .py(8.0)
        .radius(radius::SM)
        .fill(bg_col)
        .border(if selected { 1.5 } else { 1.0 }, border_col)
        .hover_fill(if selected {
            t.fg_accent.alpha(0.12)
        } else {
            t.bg_layer_2
        })
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_pick)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icon)
                .child(
                    text(title.to_string())
                        .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .single_line(),
                ),
        )
        .child(
            text(subtitle.to_string())
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
}

fn secret_box(
    cx: &Cx<State>,
    key: String,
    label: &str,
    value: &str,
    copy_label: &str,
    highlight_warning: bool,
) -> El {
    let t = tok(cx);
    let copied = is_recently_copied(&key);
    let val_copy = value.to_string();
    let ck = key.clone();

    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(label.to_string())
                .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                .color(if highlight_warning {
                    t.warning
                } else {
                    t.fg_secondary
                }),
        )
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(if highlight_warning {
                    t.warning_bg
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if highlight_warning {
                        t.warning_border.alpha(0.45)
                    } else {
                        t.border_default
                    },
                )
                .child(
                    text(value.to_string())
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0)
                        .single_line()
                        .truncate(),
                )
                .child(
                    button(
                        cx,
                        if copied { "Copied" } else { copy_label },
                        ButtonVariant::Secondary,
                        ButtonSize::Xs,
                    )
                    .key(key)
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        tx.copy(val_copy.clone());
                        mark_copied(&ck, tx);
                    }),
                ),
        )
}

fn created_view(
    cx: &Cx<State>,
    session_id: &str,
    created: &ChatShareCreated,
) -> El {
    let t = tok(cx);
    let mut body = col().w_full().min_w(0.0).gap(12.0);

    body = body.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(7.0)
            .radius(radius::SM)
            .fill(t.success_bg)
            .border(1.0, t.success_border.alpha(0.4))
            .child(icons::check_circle_2(14.0, t.success))
            .child(
                text(format!(
                    "Share link is live ({} · {})",
                    mode_label(created.share.mode),
                    expires_text(created.share.expires_ms, now_ms())
                ))
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(t.success)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
            ),
    );

    body = body.child(secret_box(
        cx,
        format!("share-created-url:{}", created.share.id),
        "Share link",
        &created.url,
        "Copy link",
        false,
    ));

    if let Some(key_val) = created.key.as_deref().filter(|v| !v.is_empty()) {
        body = body.child(secret_box(
            cx,
            format!("share-created-key:{}", created.share.id),
            "Access key (shown once)",
            key_val,
            "Copy key",
            true,
        ));
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(icons::key_round(12.0, t.warning))
                .child(
                    text("Save or share this key now. It cannot be viewed again — you can rotate it anytime to generate a new one.")
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    let sid_another = session_id.to_string();
    let sid_done = session_id.to_string();
    body = body.child(
        row()
            .w_full()
            .items_center()
            .justify_end()
            .gap(8.0)
            .pt(4.0)
            .child(
                button(cx, "Create another", ButtonVariant::Ghost, ButtonSize::Sm)
                    .key(format!("share-another:{session_id}"))
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        update_form(&sid_another, |f| {
                            f.created = None;
                            f.error = None;
                        });
                        tx.instant();
                    }),
            )
            .child(
                button(cx, "Done", ButtonVariant::Default, ButtonSize::Sm)
                    .key(format!("share-done:{session_id}"))
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        close_share_dialog(s, &sid_done, tx);
                    }),
            ),
    );

    body
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/ChatSharesList.tsx`
// ---------------------------------------------------------------------------

/// Active shares list with presence count, copy link, rotate key, and revoke (`ChatSharesList`).
pub fn view_shares_list(
    _s: &State,
    cx: &Cx<State>,
    session_id: &str,
) -> El {
    let t = tok(cx);
    let shares = session_shares(session_id);
    let presences = session_presence(session_id);
    let live = live_shares(&shares);
    let (loading, busy_set, rotated_map, err_map) = share_store()
        .lock()
        .ok()
        .map(|g| {
            (
                g.loading_sessions.contains(session_id),
                g.busy_shares.clone(),
                g.rotated_keys.clone(),
                g.share_errors.clone(),
            )
        })
        .unwrap_or_default();

    let mut section = col().w_full().min_w(0.0).gap(8.0);
    let sid_refresh = session_id.to_string();
    let hdr = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(
            text(format!("Active links ({})", live.len()))
                .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                .color(t.fg_secondary),
        )
        .child(spacer())
        .child(
            button(
                cx,
                vec![if loading {
                    spinner(11.0, t.fg_tertiary)
                } else {
                    icons::refresh_cw(11.0, t.fg_tertiary)
                }],
                ButtonVariant::Ghost,
                ButtonSize::IconXs,
            )
            .key(format!("share-refresh:{session_id}"))
            .help("Refresh active links")
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                refresh_shares(s, sid_refresh.clone());
            }),
        );
    section = section.child(hdr);

    if live.is_empty() {
        return section.child(
            text(if loading {
                "Checking active links…"
            } else {
                "No active share links for this chat."
            })
            .font(text_px(11.5, 15.0, weight::NORMAL))
            .color(t.fg_tertiary),
        );
    }

    let now = now_ms();
    for sh in live {
        let is_busy = busy_set.contains(&sh.id);
        let is_locked = sh.state == ChatShareState::Locked;
        let pres = presence_of(&presences, &sh.id);
        let viewers_n = pres.map(|p| p.count).unwrap_or(sh.viewers);
        let title_str = sh
            .label
            .as_deref()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(&sh.host);

        let mut detail_parts = vec![mode_label(sh.mode).to_string()];
        if let Some(c) = sh.ceiling {
            detail_parts.push(ceiling_label(c).to_string());
        }
        if sh.key_required {
            detail_parts.push("key required".to_string());
        }
        detail_parts.push(expires_text(sh.expires_ms, now));
        if viewers_n > 0 {
            detail_parts.push(viewers_text(viewers_n));
        }
        if sh.created_by == ChatShareCreatedBy::Agent {
            detail_parts.push("created by agent".to_string());
        }

        let copy_key = format!("share-list-copy:{}", sh.id);
        let copied = is_recently_copied(&copy_key);

        let mut card = col()
            .key(format!("share-item:{}", sh.id))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1)
            .border(
                1.0,
                if is_locked {
                    t.warning_border.alpha(0.55)
                } else {
                    t.border_subtle
                },
            );

        let mut top = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(7.0)
            .child(if sh.mode == ChatShareMode::Interact {
                icons::messages_square(13.0, t.fg_accent)
            } else {
                icons::eye(13.0, t.fg_secondary)
            })
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .flex_wrap()
                            .child(
                                text(title_str.to_string())
                                    .font(text_px(12.0, 16.0, weight::SEMIBOLD))
                                    .color(t.fg_primary)
                                    .single_line()
                                    .truncate(),
                            )
                            .child(if viewers_n > 0 {
                                chip(
                                    viewers_text(viewers_n),
                                    t.success,
                                    t.success_bg,
                                    Some(t.success_border.alpha(0.4)),
                                )
                            } else {
                                el()
                            }),
                    )
                    .child(
                        text(detail_parts.join(" · "))
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .w_full()
                            .wrap(),
                    ),
            );

        // Actions: Copy link · New key · Stop
        let id_copy = sh.id.clone();
        let ck = copy_key.clone();
        let id_rot = sh.id.clone();
        let id_rev = sh.id.clone();
        let sid_rev = session_id.to_string();

        top = top
            .child(
                button(
                    cx,
                    if copied { "Copied" } else { "Copy link" },
                    ButtonVariant::Ghost,
                    ButtonSize::Xs,
                )
                .key(copy_key)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Ok(mut g) = share_store().lock() {
                        g.busy_shares.insert(id_copy.clone());
                        g.share_errors.remove(&id_copy);
                    }
                    let sid_c = id_copy.clone();
                    let ck_c = ck.clone();
                    s.rpc.call::<ChatShareLinkRpc>((id_copy.clone(),), move |_s, res, tx| {
                        if let Ok(mut g) = share_store().lock() {
                            g.busy_shares.remove(&sid_c);
                            match res {
                                Ok(link) => {
                                    drop(g);
                                    tx.copy(link.url);
                                    mark_copied(&ck_c, tx);
                                }
                                Err(err) => {
                                    g.share_errors.insert(sid_c, err.message);
                                }
                            }
                        }
                        tx.instant();
                    });
                    tx.instant();
                }),
            )
            .child(
                button(
                    cx,
                    if sh.key_required { "New key" } else { "Add key" },
                    ButtonVariant::Ghost,
                    ButtonSize::Xs,
                )
                .key(format!("share-rotate:{}", sh.id))
                .opacity(if is_busy { 0.5 } else { 1.0 })
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Ok(mut g) = share_store().lock() {
                        if g.busy_shares.contains(&id_rot) {
                            return;
                        }
                        g.busy_shares.insert(id_rot.clone());
                        g.share_errors.remove(&id_rot);
                    }
                    let sid_r = id_rot.clone();
                    s.rpc.call::<ChatShareRotateKey>(
                        (id_rot.clone(), true),
                        move |_s, res, tx| {
                            if let Ok(mut g) = share_store().lock() {
                                g.busy_shares.remove(&sid_r);
                                match res {
                                    Ok(created) => {
                                        if let Some(k) = created.key {
                                            g.rotated_keys.insert(sid_r.clone(), k);
                                        }
                                        drop(g);
                                        on_share_changed(created.share);
                                    }
                                    Err(err) => {
                                        g.share_errors.insert(sid_r, err.message);
                                    }
                                }
                            }
                            tx.instant();
                        },
                    );
                    tx.instant();
                }),
            )
            .child(
                button(cx, "Stop", ButtonVariant::Destructive, ButtonSize::Xs)
                    .key(format!("share-revoke:{}", sh.id))
                    .opacity(if is_busy { 0.5 } else { 1.0 })
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Ok(mut g) = share_store().lock() {
                            if g.busy_shares.contains(&id_rev) {
                                return;
                            }
                            g.busy_shares.insert(id_rev.clone());
                            g.share_errors.remove(&id_rev);
                        }
                        let sid_d = id_rev.clone();
                        let sess = sid_rev.clone();
                        s.rpc.call::<ChatShareRevoke>((id_rev.clone(),), move |_s, res, tx| {
                            if let Ok(mut g) = share_store().lock() {
                                g.busy_shares.remove(&sid_d);
                                g.rotated_keys.remove(&sid_d);
                                match res {
                                    Ok(updated) => {
                                        g.shares_by_session.insert(sess, updated);
                                    }
                                    Err(err) => {
                                        g.share_errors.insert(sid_d, err.message);
                                    }
                                }
                            }
                            tx.instant();
                        });
                        tx.instant();
                    }),
            );

        card = card.child(top);

        if is_locked {
            card = card.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(5.0)
                    .px(8.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .fill(t.warning_bg)
                    .child(icons::triangle_alert(12.0, t.warning))
                    .child(
                        text("Locked after too many wrong keys. Press New key to reopen.")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.warning)
                            .grow(1.0)
                            .min_w(0.0)
                            .wrap(),
                    ),
            );
        }

        if let Some(rot_key) = rotated_map.get(&sh.id) {
            card = card.child(secret_box(
                cx,
                format!("share-rot-copy:{}", sh.id),
                "New access key (shown once)",
                rot_key,
                "Copy key",
                true,
            ));
        }

        if let Some(err) = err_map.get(&sh.id) {
            card = card.child(
                text(err.clone())
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.danger)
                    .w_full()
                    .wrap(),
            );
        }

        section = section.child(card);
    }

    section
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/ShareChatDialog.tsx`
// ---------------------------------------------------------------------------

/// Frozen skeleton entry point for `ShareChatDialog`.
pub fn view_dialog(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let dialog_ui_key = format!("share-chat:{session_id}");
    let open = matches!(
        &s.session.open_sheet,
        Some((sid, OpenSheet::ShareChat)) if sid == session_id
    ) || s.ui.is_open(&dialog_ui_key);

    if !open {
        return el();
    }

    let t = tok(cx);
    let form = form_for(session_id);
    let note_key = format!("share-chat-note:{session_id}");
    let note_val = get_draft(&note_key);

    let mut content = col()
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .child(dialog_header(vec![
            dialog_title(cx, None, "Share chat"),
            dialog_description(
                cx,
                None,
                "Create a link for guests to follow or collaborate in this session.",
            ),
        ]));

    if let Some(created) = &form.created {
        content = content.child(created_view(cx, session_id, created));
    } else {
        // 1. Mode selector: Read-only (Observe) vs Collaborate (Interact)
        let sid_obs = session_id.to_string();
        let sid_int = session_id.to_string();
        let mode_row = row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .child(choice_card(
                t,
                format!("share-mode-observe:{session_id}"),
                form.mode == ChatShareMode::Observe,
                icons::eye(14.0, t.fg_primary),
                "Read-only",
                "Guests watch live without sending messages.",
                move |_s: &mut State, tx: &mut Tx| {
                    update_form(&sid_obs, |f| f.mode = ChatShareMode::Observe);
                    tx.instant();
                },
            ))
            .child(choice_card(
                t,
                format!("share-mode-interact:{session_id}"),
                form.mode == ChatShareMode::Interact,
                icons::messages_square(14.0, t.fg_accent),
                "Collaborate",
                "Guests can send messages within a tool ceiling.",
                move |_s: &mut State, tx: &mut Tx| {
                    update_form(&sid_int, |f| f.mode = ChatShareMode::Interact);
                    tx.instant();
                },
            ));
        content = content.child(field_block(t, "Access mode", None, mode_row));

        // 2. Risk ceiling picker when Interact selected
        if form.mode == ChatShareMode::Interact {
            let mut risk_row = row().w_full().min_w(0.0).gap(6.0).flex_wrap();
            for risk in [Risk::ReadOnly, Risk::Mutating, Risk::Destructive] {
                let selected = form.ceiling == risk;
                let sid_r = session_id.to_string();
                let is_destr = risk == Risk::Destructive;
                let active_col = if is_destr { t.danger } else { t.fg_accent };
                risk_row = risk_row.child(
                    row()
                        .key(format!("share-risk:{session_id}:{risk:?}"))
                        .items_center()
                        .px(10.0)
                        .py(5.0)
                        .radius(radius::SM)
                        .fill(if selected {
                            active_col.alpha(0.14)
                        } else {
                            t.bg_layer_1
                        })
                        .border(
                            1.0,
                            if selected {
                                active_col
                            } else {
                                t.border_default
                            },
                        )
                        .hover_fill(t.bg_layer_2)
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            update_form(&sid_r, |f| f.ceiling = risk);
                            tx.instant();
                        })
                        .child(
                            text(ceiling_label(risk))
                                .font(text_px(12.0, 16.0, weight::MEDIUM))
                                .color(if selected {
                                    active_col
                                } else {
                                    t.fg_primary
                                })
                                .single_line(),
                        ),
                );
            }

            let mut risk_block = col().w_full().min_w(0.0).gap(6.0).child(risk_row);
            if form.ceiling == Risk::Destructive {
                risk_block = risk_block.child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .gap(6.0)
                        .px(9.0)
                        .py(6.0)
                        .radius(radius::SM)
                        .fill(t.danger_bg)
                        .border(1.0, t.danger_border.alpha(0.45))
                        .child(icons::triangle_alert(13.0, t.danger))
                        .child(
                            text("Guest turns may run shell commands, delete files, or write to the network.")
                                .font(text_px(11.5, 15.0, weight::MEDIUM))
                                .color(t.danger)
                                .grow(1.0)
                                .min_w(0.0)
                                .wrap(),
                        ),
                );
            }
            content = content.child(field_block(
                t,
                "Tool ceiling",
                Some("Maximum tool risk allowed on guest-triggered turns."),
                risk_block,
            ));
        }

        // 3. Expiry picker (1h / 8h / 24h / 7d)
        let mut exp_row = row().w_full().min_w(0.0).gap(6.0).flex_wrap();
        for (exp, lbl) in EXPIRIES {
            let selected = form.expiry == *exp;
            let sid_e = session_id.to_string();
            let ev = *exp;
            exp_row = exp_row.child(
                row()
                    .key(format!("share-exp:{session_id}:{ev:?}"))
                    .items_center()
                    .px(10.0)
                    .py(5.0)
                    .radius(radius::SM)
                    .fill(if selected {
                        t.fg_accent.alpha(0.14)
                    } else {
                        t.bg_layer_1
                    })
                    .border(
                        1.0,
                        if selected {
                            t.fg_accent
                        } else {
                            t.border_default
                        },
                    )
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .press_on_return()
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        update_form(&sid_e, |f| f.expiry = ev);
                        tx.instant();
                    })
                    .child(
                        text(*lbl)
                            .font(text_px(12.0, 16.0, weight::MEDIUM))
                            .color(if selected { t.fg_accent } else { t.fg_primary })
                            .single_line(),
                    ),
            );
        }
        content = content.child(field_block(t, "Expires after", None, exp_row));

        // 4. Access key toggle (`Switch`)
        let sid_key = session_id.to_string();
        let key_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(10.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icons::key_round(14.0, t.fg_secondary))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text("Require access key")
                            .font(text_px(12.0, 16.0, weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .child(
                        text("Guests enter an 8-character code in addition to the link.")
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .w_full()
                            .wrap(),
                    ),
            )
            .child(
                switch_with(
                    cx,
                    format!("share-key-switch:{session_id}"),
                    form.key_required,
                    SwitchProps::default()
                        .size(SwitchSize::Sm)
                        .a11y_label("Require access key"),
                )
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    update_form(&sid_key, |f| f.key_required = !f.key_required);
                    tx.instant();
                }),
            );
        content = content.child(key_row);

        // 5. Optional note input (`LABEL_MAX = 60`)
        content = content.child(field_block(
            t,
            "Note (optional)",
            Some("Only visible to you in the active links list."),
            editable_field(
                cx,
                note_key.clone(),
                &note_val,
                "e.g. for Ana",
                false,
                Some(LABEL_MAX),
                form.submitting,
                None,
            ),
        ));

        // 6. Error / Setup refusal banner
        if let Some(err) = &form.error {
            if let Some(refusal) = setup_refusal(err) {
                content = content.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .gap(6.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(radius::SM)
                        .fill(t.warning_bg)
                        .border(1.0, t.warning_border.alpha(0.45))
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(icons::triangle_alert(13.0, t.warning))
                                .child(
                                    text(refusal)
                                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                                        .color(t.warning)
                                        .grow(1.0)
                                        .min_w(0.0)
                                        .wrap(),
                                ),
                        )
                        .child(
                            text(err.clone())
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        )
                        .child(
                            row().justify_end().child(
                                button(
                                    cx,
                                    "Open Settings › Sharing",
                                    ButtonVariant::Secondary,
                                    ButtonSize::Xs,
                                )
                                .key(format!("share-open-settings:{session_id}"))
                                .on_press(|s: &mut State, tx: &mut Tx| {
                                    s.ui.open("settings:sharing");
                                    tx.instant();
                                }),
                            ),
                        ),
                );
            } else {
                content = content.child(
                    text(err.clone())
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            }
        }

        // 7. Footer: Cancel + Create link
        let sid_cancel = session_id.to_string();
        let sid_create = session_id.to_string();
        let nk_create = note_key.clone();
        let form_snap = form.clone();

        let create_btn = if form.submitting {
            button(
                cx,
                vec![
                    spinner(12.0, t.primary_foreground),
                    text("Creating…")
                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                        .color(t.primary_foreground),
                ],
                ButtonVariant::Default,
                ButtonSize::Sm,
            )
        } else {
            button(
                cx,
                vec![
                    icons::link_2(13.0, t.primary_foreground),
                    text("Create link")
                        .font(text_px(12.0, 16.0, weight::MEDIUM))
                        .color(t.primary_foreground),
                ],
                ButtonVariant::Default,
                ButtonSize::Sm,
            )
        };

        content = content.child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .gap(8.0)
                .child(
                    button(cx, "Cancel", ButtonVariant::Ghost, ButtonSize::Sm)
                        .key(format!("share-cancel:{session_id}"))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            close_share_dialog(s, &sid_cancel, tx);
                        }),
                )
                .child(
                    create_btn
                        .key(format!("share-create:{session_id}"))
                        .opacity(if form.submitting { 0.65 } else { 1.0 })
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            if form_snap.submitting {
                                return;
                            }
                            let label_raw = get_draft(&nk_create);
                            let label = {
                                let tr = label_raw.trim();
                                if tr.is_empty() {
                                    None
                                } else {
                                    Some(tr.to_string())
                                }
                            };
                            let ceiling = if form_snap.mode == ChatShareMode::Interact {
                                Some(form_snap.ceiling)
                            } else {
                                None
                            };
                            update_form(&sid_create, |f| {
                                f.submitting = true;
                                f.error = None;
                            });
                            tx.instant();
                            let sid_done = sid_create.clone();
                            let nk_done = nk_create.clone();
                            s.rpc.call::<ChatShareCreate>(
                                (
                                    sid_create.clone(),
                                    form_snap.mode,
                                    Some(form_snap.expiry),
                                    Some(form_snap.key_required),
                                    ceiling,
                                    label,
                                ),
                                move |_s, res, tx| {
                                    match res {
                                        Ok(created) => {
                                            set_draft(&nk_done, String::new());
                                            on_share_changed(created.share.clone());
                                            update_form(&sid_done, |f| {
                                                f.submitting = false;
                                                f.error = None;
                                                f.created = Some(created);
                                            });
                                        }
                                        Err(err) => {
                                            update_form(&sid_done, |f| {
                                                f.submitting = false;
                                                f.error = Some(err.message);
                                            });
                                        }
                                    }
                                    tx.instant();
                                },
                            );
                        }),
                ),
        );
    }

    // Divider + Active shares list (`ChatLinksSection`)
    content = content
        .child(el().w_full().h(1.0).fill(t.border_subtle))
        .child(view_shares_list(s, cx, session_id));

    let body = col()
        .key(format!("share-dialog-scroll:{session_id}"))
        .w_full()
        .min_w(0.0)
        .max_h(560.0)
        .scroll(ScrollSpec::default())
        .child(content);

    let sid_close = session_id.to_string();
    dialog_with(
        cx,
        dialog_ui_key,
        true,
        body,
        DialogProps::default()
            .max_width(480.0)
            .a11y_label("Share chat")
            .on_close(move |s: &mut State, tx: &mut Tx| {
                close_share_dialog(s, &sid_close, tx);
            }),
    )
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chatshare/SharedBanner.tsx`
// ---------------------------------------------------------------------------

/// Top-of-session banner shown whenever at least one live share link exists (`SharedBanner.tsx`).
pub fn view_shared_banner(_s: &State, cx: &Cx<State>, session_id: &str) -> El {
    let shares = session_shares(session_id);
    let live = live_shares(&shares);
    if live.is_empty() {
        return el();
    }
    let presences = session_presence(session_id);
    let total_viewers: u32 = live
        .iter()
        .map(|sh| {
            presence_of(&presences, &sh.id)
                .map(|p| p.count)
                .unwrap_or(sh.viewers)
        })
        .sum();

    let t = tok(cx);
    let has_interact = live.iter().any(|sh| sh.mode == ChatShareMode::Interact);
    let sid_links = session_id.to_string();
    let ids_stop: Vec<String> = live.iter().map(|sh| sh.id.clone()).collect();
    let sid_stop = session_id.to_string();

    row()
        .key(format!("shared-banner:{session_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(if has_interact {
            t.info_bg
        } else {
            t.bg_layer_1
        })
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(if has_interact {
            icons::messages_square(13.0, t.info)
        } else {
            icons::eye(13.0, t.fg_secondary)
        })
        .child(
            text(banner_text(&live, total_viewers))
                .font(text_px(12.0, 16.0, weight::MEDIUM))
                .color(if has_interact { t.info } else { t.fg_primary })
                .grow(1.0)
                .min_w(0.0)
                .single_line()
                .truncate(),
        )
        .child(
            button(cx, "Links", ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("shared-banner-links:{session_id}"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.session.open_sheet = Some((sid_links.clone(), OpenSheet::ShareChat));
                    refresh_shares(s, sid_links.clone());
                    tx.instant();
                }),
        )
        .child(
            button(cx, "Stop sharing", ButtonVariant::Destructive, ButtonSize::Xs)
                .key(format!("shared-banner-stop:{session_id}"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    for id in &ids_stop {
                        let sess = sid_stop.clone();
                        s.rpc.call::<ChatShareRevoke>((id.clone(),), move |_s, res, tx| {
                            if let Ok(updated) = res
                                && let Ok(mut g) = share_store().lock()
                            {
                                g.shares_by_session.insert(sess, updated);
                            }
                            tx.instant();
                        });
                    }
                    tx.instant();
                }),
        )
}
