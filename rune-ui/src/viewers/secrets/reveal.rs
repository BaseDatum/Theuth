//! Timed reveal / auto-remask manager (`WakeKey::SECRETS_REVEAL`) and `Reveal` field widget.
//!
//! Ported from `crates/desktop/ui/src/components/library/secrets/Reveal.tsx` and
//! `crates/desktop/ui/src/lib/secret-clipboard.ts`.
//!
//! Owned by lane `secrets-vault-detail`.
//!
//! Security invariants:
//! - Revealed plaintext is stored ONLY in `State::viewers.secrets.revealed` with an expiry
//!   deadline (`REVEAL_MS = 30_000` ms) and never persisted or copied into thread-local state.
//! - Plaintext is scrubbed via [`zero_string`] and removed immediately when:
//!   1. Its 30 s deadline expires in [`poll`],
//!   2. The user presses `Hide`,
//!   3. The vault transitions to sealed/locked, or
//!   4. The selected secret or connection changes.
//! - Clipboard copies of secret values use Rune's native [`Tx::copy_secret`] with a 60 s
//!   auto-clear timeout (excluding the secret from OS clipboard history).

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Duration;

use rune::{Align, Cursor, Cx, El, LoopSpec, TextEdit, Tx, col, el, row, text, text_input};

use crate::app::State;
use crate::bg::wake_keys::SECRETS_REVEAL;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::status::{NoticeItem, NoticeKind, store as status_store};
use crate::theme::{Tok, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::viewers::secrets::RevealedSecret;
use crate::wire::methods;
use crate::wire::types::{
    SecretShowCardView, SecretShowFieldKind, SecretShowPurpose, SecretShowTotp,
};

/// Auto-remask duration for revealed values (`Reveal.tsx`: `REVEAL_MS = 30_000`).
pub const REVEAL_MS: u64 = 30_000;

/// Clipboard auto-clear timeout for copied secret values (`secret-clipboard.ts`: 60 s).
pub const CLIPBOARD_CLEAR_SECS: u64 = 60;

/// Inline "Copied" badge feedback duration (`2_500` ms).
pub const COPIED_FEEDBACK_MS: u64 = 2_500;

/// Default TOTP period in seconds when backend metadata omits one.
pub const DEFAULT_TOTP_PERIOD_SECS: u32 = 30;

/// Non-secret TOTP countdown metadata for a revealed TOTP field.
#[derive(Clone, Debug)]
pub struct TotpMeta {
    pub period_secs: u32,
    pub fetched_at_ms: u64,
    pub initial_remaining_secs: u32,
    pub last_rendered_remaining: u32,
    pub source: TotpRefreshSource,
    pub refreshing: bool,
}

#[derive(Clone, Debug)]
pub enum TotpRefreshSource {
    External { conn: String, ref_text: String },
    ShowCard { card_id: String, field_key: Option<String> },
    None,
}

impl TotpMeta {
    pub fn remaining_at(&self, now: u64) -> u32 {
        let elapsed_secs = now.saturating_sub(self.fetched_at_ms) / 1000;
        self.initial_remaining_secs
            .saturating_sub(elapsed_secs as u32)
    }

    pub fn progress_frac(&self, now: u64) -> f32 {
        let period = self.period_secs.max(1) as f32;
        (self.remaining_at(now) as f32 / period).clamp(0.0, 1.0)
    }
}

#[derive(Default)]
struct RevealUiStore {
    /// Whether an active reveal key is currently shown unmasked (Eye toggle).
    shown: BTreeMap<String, bool>,
    /// Keys currently waiting on an in-flight reveal RPC.
    busy: BTreeMap<String, bool>,
    /// Last reveal error message per key (non-secret error text only).
    errors: BTreeMap<String, String>,
    /// Active TOTP countdown metadata per reveal key (never stores the code).
    totp: BTreeMap<String, TotpMeta>,
    /// Inline "Copied" feedback deadlines (Unix ms) keyed by UI badge key.
    copied_until_ms: BTreeMap<String, u64>,
    /// Cached `SecretShowCardView` metadata (never carries plaintext values).
    show_cards: BTreeMap<String, SecretShowCardView>,
    /// Last observed `(selected_key, selected_connection)` for automatic scrub on change.
    last_selection: Option<(Option<String>, Option<String>)>,
    /// Last rendered remaining second per revealed key so `poll` only returns `true` on tick.
    last_countdown_secs: BTreeMap<String, u64>,
}

thread_local! {
    static REVEAL_UI: RefCell<RevealUiStore> = RefCell::new(RevealUiStore::default());
}

/// Safe (`#![deny(unsafe_code)]`) best-effort scrubbing of a plaintext secret `String`.
/// Overwrites the string's capacity with NUL bytes, prevents dead-store elimination via
/// [`std::hint::black_box`], clears, and releases the allocation.
pub fn zero_string(secret: &mut String) {
    if !secret.is_empty() {
        let len = secret.len();
        let zeros = "\0".repeat(len);
        secret.replace_range(.., &zeros);
        black_box(secret.as_bytes());
        secret.clear();
    }
    secret.shrink_to_fit();
}

/// Scrub a [`TextEdit`] that may have held secret plaintext.
pub fn zero_text_edit(edit: &mut TextEdit) {
    if !edit.text.is_empty() {
        let zeros = "\0".repeat(edit.text.len());
        edit.replace_text(&zeros);
        black_box(edit.text.as_bytes());
    }
    edit.replace_text("");
}

/// Build the canonical `s.viewers.secrets.revealed` key for an external secret ref.
pub fn external_reveal_key(conn: &str, ref_text: &str) -> String {
    format!("ext:{conn}:{ref_text}")
}

/// Build the canonical `s.viewers.secrets.revealed` key for a `SecretShowCard` field.
pub fn show_card_reveal_key(card_id: &str, field_key: &str) -> String {
    format!("card:{card_id}:{field_key}")
}

/// Push a positive status-bar notice (`NoticeKind::Done`).
pub fn push_success_notice(s: &mut State, text: impl Into<String>) {
    status_store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Done,
            text: text.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Push an error status-bar notice (`NoticeKind::Error`).
pub fn push_error_notice(s: &mut State, text: impl Into<String>) {
    status_store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind: NoticeKind::Error,
            text: text.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

/// Mark a copy control as showing "Copied" feedback for [`COPIED_FEEDBACK_MS`] and arm wake.
pub fn mark_copied(key: impl Into<String>, tx: &mut Tx) {
    let deadline = now_ms().saturating_add(COPIED_FEEDBACK_MS);
    REVEAL_UI.with(|cell| {
        cell.borrow_mut().copied_until_ms.insert(key.into(), deadline);
    });
    arm_wake_if_needed_quick(COPIED_FEEDBACK_MS, tx);
}

/// Whether the given copy control should currently render its "Copied" feedback state.
pub fn is_copied(key: &str) -> bool {
    let now = now_ms();
    REVEAL_UI.with(|cell| {
        cell.borrow()
            .copied_until_ms
            .get(key)
            .is_some_and(|&until| until > now)
    })
}

/// Copy a plaintext secret value via Rune's secret clipboard (auto-clears after 60 s),
/// mark inline copied feedback, and post a notice.
pub fn copy_secret_value(s: &mut State, value: String, feedback_key: &str, tx: &mut Tx) {
    let _ = tx.copy_secret(value, Duration::from_secs(CLIPBOARD_CLEAR_SECS));
    mark_copied(feedback_key.to_owned(), tx);
    push_success_notice(
        s,
        format!("Copied to clipboard (clears in {CLIPBOARD_CLEAR_SECS}s)"),
    );
}

/// Copy a non-secret reference / placeholder string (e.g. `{{secret:name}}`) to the clipboard.
pub fn copy_plain_text(
    s: &mut State,
    text: String,
    feedback_key: &str,
    notice_text: Option<&str>,
    tx: &mut Tx,
) {
    let _ = tx.copy(text);
    mark_copied(feedback_key.to_owned(), tx);
    if let Some(msg) = notice_text {
        push_success_notice(s, msg);
    }
}

/// Store a revealed plaintext value under `key` with a 30 s auto-remask deadline and arm wake.
pub fn store_revealed(
    s: &mut State,
    key: String,
    value: String,
    ttl_ms: u64,
    shown_initially: bool,
    totp: Option<TotpMeta>,
    tx: &mut Tx,
) {
    let expires_at_ms = now_ms().saturating_add(ttl_ms) as f64;
    if let Some(mut old) = s.viewers.secrets.revealed.insert(
        key.clone(),
        RevealedSecret {
            value,
            expires_at_ms,
        },
    ) {
        zero_string(&mut old.value);
    }
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.shown.insert(key.clone(), shown_initially);
        ui.busy.remove(&key);
        ui.errors.remove(&key);
        ui.last_countdown_secs.insert(key.clone(), ttl_ms / 1000);
        if let Some(meta) = totp {
            ui.totp.insert(key, meta);
        } else {
            ui.totp.remove(&key);
        }
    });
    tx.wake_after_key(SECRETS_REVEAL, Duration::from_millis(1_000.min(ttl_ms.max(50))));
}

/// Immediately zero and remove one revealed key. Returns `true` if anything was removed.
pub fn hide_key(s: &mut State, key: &str, tx: &mut Tx) -> bool {
    let mut removed = false;
    if let Some(mut sec) = s.viewers.secrets.revealed.remove(key) {
        zero_string(&mut sec.value);
        removed = true;
    }
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.shown.remove(key);
        ui.busy.remove(key);
        ui.errors.remove(key);
        ui.totp.remove(key);
        ui.last_countdown_secs.remove(key);
    });
    if s.viewers.secrets.revealed.is_empty() && !has_active_copied_feedback(now_ms()) {
        tx.cancel_wake(SECRETS_REVEAL);
    }
    removed
}

/// Immediately zero and clear ALL revealed plaintext values in `State::viewers.secrets.revealed`
/// and clear reveal UI flags. Call on vault lock/seal, selection change, or route leave.
pub fn clear_all_revealed(s: &mut State, tx: &mut Tx) -> bool {
    let mut cleared = false;
    if !s.viewers.secrets.add_secret.detail_unlock_pw_edit.text.is_empty() {
        zero_text_edit(&mut s.viewers.secrets.add_secret.detail_unlock_pw_edit);
        cleared = true;
    }
    let drained: Vec<(String, RevealedSecret)> =
        std::mem::take(&mut s.viewers.secrets.revealed).into_iter().collect();
    for (_, mut sec) in drained {
        zero_string(&mut sec.value);
        cleared = true;
    }
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        if !ui.shown.is_empty() || !ui.totp.is_empty() || !ui.errors.is_empty() || !ui.busy.is_empty() {
            cleared = true;
        }
        ui.shown.clear();
        ui.busy.clear();
        ui.errors.clear();
        ui.totp.clear();
        ui.last_countdown_secs.clear();
    });
    if !has_active_copied_feedback(now_ms()) {
        tx.cancel_wake(SECRETS_REVEAL);
    }
    cleared
}

/// Fetch a `SecretShowCardView` (metadata only) via `methods::SecretShowCard`.
pub fn fetch_show_card(s: &mut State, card_id: String) {
    let id_clone = card_id.clone();
    s.rpc.call::<methods::SecretShowCard>((card_id,), move |_s, res, _tx| {
        if let Ok(Some(card)) = res {
            REVEAL_UI.with(|cell| {
                cell.borrow_mut().show_cards.insert(id_clone, card);
            });
        }
    });
}

/// Reveal or copy a `SecretShowCard` field via `methods::SecretShowReveal`.
pub fn reveal_show_field(
    s: &mut State,
    card_id: String,
    field_key: Option<String>,
    purpose: SecretShowPurpose,
    ttl_secs: u64,
    tx: &mut Tx,
) {
    let key_suffix = field_key.as_deref().unwrap_or("value");
    let reveal_key = show_card_reveal_key(&card_id, key_suffix);
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.busy.insert(reveal_key.clone(), true);
        ui.errors.remove(&reveal_key);
    });
    tx.wake_after_key(SECRETS_REVEAL, Duration::from_millis(1_000));

    let cid = card_id.clone();
    let fkey = field_key.clone();
    let rkey = reveal_key.clone();
    s.rpc.call::<methods::SecretShowReveal>(
        (card_id, field_key, purpose),
        move |s, res, tx| match res {
            Ok(mut payload) => {
                if purpose == SecretShowPurpose::Copy {
                    let val = std::mem::take(&mut payload.value);
                    copy_secret_value(s, val, &rkey, tx);
                    REVEAL_UI.with(|cell| {
                        cell.borrow_mut().busy.remove(&rkey);
                    });
                } else {
                    let now = now_ms();
                    let totp_meta = payload.totp.map(|t: SecretShowTotp| TotpMeta {
                        period_secs: t.period_secs.max(1),
                        fetched_at_ms: now,
                        initial_remaining_secs: t.remaining_secs,
                        last_rendered_remaining: t.remaining_secs,
                        source: TotpRefreshSource::ShowCard {
                            card_id: cid,
                            field_key: fkey,
                        },
                        refreshing: false,
                    });
                    let show_plain = totp_meta.is_some();
                    let ttl_ms = ttl_secs.max(5).saturating_mul(1_000);
                    let val = std::mem::take(&mut payload.value);
                    store_revealed(s, rkey, val, ttl_ms, show_plain, totp_meta, tx);
                }
            }
            Err(err) => {
                REVEAL_UI.with(|cell| {
                    let mut ui = cell.borrow_mut();
                    ui.busy.remove(&rkey);
                    ui.errors.insert(rkey, err.message.clone());
                });
                push_error_notice(s, format!("Reveal failed: {}", err.message));
            }
        },
    );
}

/// Frozen seam wired from `secrets/mod.rs`:
/// `vault_view::poll(s, now, tx) | reveal::poll(s, now, tx) | unseal::poll(s, now, tx)`
///
/// Enforces:
/// 1. Immediate plaintext zeroization on vault seal/lock or selection change.
/// 2. Immediate plaintext zeroization on 30 s auto-remask expiry.
/// 3. 1 s countdown & TOTP progress bar updates while a reveal is active (zero polling when idle).
/// 4. Inline "Copied" badge expiration.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let wall_now = now_ms();
    let logical_now_ms = now * 1_000.0;
    let mut changed = false;

    // 1. Vault lock/seal guard: immediately scrub all revealed plaintext if vault is not unsealed.
    let vault_sealed = s
        .viewers
        .secrets
        .vault_status
        .as_ref()
        .is_some_and(|st| st.state != "unsealed");
    if vault_sealed && !s.viewers.secrets.revealed.is_empty() {
        if clear_all_revealed(s, tx) {
            changed = true;
        }
    }

    // 2. Selection-change guard: scrub revealed plaintext whenever the user selects a different
    //    secret or switches connection.
    let current_sel = (
        s.viewers.secrets.selected_key.clone(),
        s.viewers.secrets.selected_connection.clone(),
    );
    let sel_changed = REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        match &ui.last_selection {
            Some(prev) if prev != &current_sel => {
                ui.last_selection = Some(current_sel.clone());
                true
            }
            None => {
                ui.last_selection = Some(current_sel.clone());
                false
            }
            _ => false,
        }
    });
    if sel_changed && !s.viewers.secrets.revealed.is_empty() {
        if clear_all_revealed(s, tx) {
            changed = true;
        }
    }

    // 3. Expire revealed entries whose deadline has passed, and compute remaining countdowns.
    let mut expired_keys: Vec<String> = Vec::new();
    let mut soonest_wake_ms: Option<u64> = None;

    for (key, sec) in &s.viewers.secrets.revealed {
        let remaining_ms = remaining_ms_for(sec.expires_at_ms, wall_now, logical_now_ms);
        if remaining_ms == 0 {
            expired_keys.push(key.clone());
        } else {
            let secs = remaining_ms.div_ceil(1_000);
            let ticked = REVEAL_UI.with(|cell| {
                let mut ui = cell.borrow_mut();
                let prev = ui.last_countdown_secs.insert(key.clone(), secs);
                prev != Some(secs)
            });
            if ticked {
                changed = true;
            }
            let next_step = remaining_ms.min(1_000);
            soonest_wake_ms = Some(match soonest_wake_ms {
                Some(cur) => cur.min(next_step),
                None => next_step,
            });
        }
    }

    for key in expired_keys {
        if let Some(mut sec) = s.viewers.secrets.revealed.remove(&key) {
            zero_string(&mut sec.value);
            changed = true;
        }
        REVEAL_UI.with(|cell| {
            let mut ui = cell.borrow_mut();
            ui.shown.remove(&key);
            ui.busy.remove(&key);
            ui.totp.remove(&key);
            ui.last_countdown_secs.remove(&key);
        });
    }

    // 4. Advance active TOTP countdowns and auto-refresh when a window rolls over.
    let mut totp_refreshes: Vec<(String, TotpRefreshSource)> = Vec::new();
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        let active_keys: Vec<String> = ui.totp.keys().cloned().collect();
        for key in active_keys {
            if !s.viewers.secrets.revealed.contains_key(&key) {
                ui.totp.remove(&key);
                continue;
            }
            if let Some(meta) = ui.totp.get_mut(&key) {
                let rem = meta.remaining_at(wall_now);
                if rem != meta.last_rendered_remaining {
                    meta.last_rendered_remaining = rem;
                    changed = true;
                }
                if rem == 0 && !meta.refreshing {
                    meta.refreshing = true;
                    totp_refreshes.push((key.clone(), meta.source.clone()));
                }
                soonest_wake_ms = Some(match soonest_wake_ms {
                    Some(cur) => cur.min(1_000),
                    None => 1_000,
                });
            }
        }
    });

    for (key, source) in totp_refreshes {
        match source {
            TotpRefreshSource::External { conn, ref_text } => {
                trigger_external_reveal(s, conn, ref_text, true, tx);
            }
            TotpRefreshSource::ShowCard { card_id, field_key } => {
                let ttl_secs = REVEAL_UI.with(|cell| {
                    cell.borrow()
                        .show_cards
                        .get(&card_id)
                        .map(|c| c.reveal_timeout_secs)
                        .unwrap_or(30)
                });
                reveal_show_field(s, card_id, field_key, SecretShowPurpose::Totp, ttl_secs, tx);
            }
            TotpRefreshSource::None => {
                // Re-arm a fresh local 30 s window visually if no RPC source is attached.
                REVEAL_UI.with(|cell| {
                    if let Some(meta) = cell.borrow_mut().totp.get_mut(&key) {
                        meta.fetched_at_ms = wall_now;
                        meta.initial_remaining_secs = meta.period_secs.max(1);
                        meta.last_rendered_remaining = meta.initial_remaining_secs;
                        meta.refreshing = false;
                    }
                });
            }
        }
    }

    // 5. Prune expired inline "Copied" feedback flags.
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        let mut expired_copied: Vec<String> = Vec::new();
        for (k, &until) in &ui.copied_until_ms {
            if until <= wall_now {
                expired_copied.push(k.clone());
            } else {
                let wait = until.saturating_sub(wall_now);
                soonest_wake_ms = Some(match soonest_wake_ms {
                    Some(cur) => cur.min(wait),
                    None => wait,
                });
            }
        }
        for k in expired_copied {
            ui.copied_until_ms.remove(&k);
            changed = true;
        }
    });

    // 6. Arm or cancel the single `SECRETS_REVEAL` wake key.
    if let Some(delay_ms) = soonest_wake_ms {
        tx.wake_after_key(SECRETS_REVEAL, Duration::from_millis(delay_ms.max(50)));
    } else {
        tx.cancel_wake(SECRETS_REVEAL);
    }

    changed
}

/// Trigger `methods::RevealExternalSecret` for `(conn, ref_text)` and store the result in
/// `s.viewers.secrets.revealed` for 30 s.
pub fn trigger_external_reveal(
    s: &mut State,
    conn: String,
    ref_text: String,
    is_totp_refresh: bool,
    tx: &mut Tx,
) {
    let rkey = external_reveal_key(&conn, &ref_text);
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.busy.insert(rkey.clone(), true);
        ui.errors.remove(&rkey);
    });
    tx.wake_after_key(SECRETS_REVEAL, Duration::from_millis(1_000));

    let conn_c = conn.clone();
    let ref_c = ref_text.clone();
    let rkey_c = rkey.clone();
    s.rpc.call::<methods::RevealExternalSecret>(
        (conn, ref_text),
        move |s, res, tx| match res {
            Ok(value) => {
                let now = now_ms();
                let is_totp = is_totp_ref(&ref_c);
                let totp_meta = if is_totp {
                    let period = DEFAULT_TOTP_PERIOD_SECS;
                    let rem = period - ((now / 1_000) as u32 % period);
                    Some(TotpMeta {
                        period_secs: period,
                        fetched_at_ms: now,
                        initial_remaining_secs: rem,
                        last_rendered_remaining: rem,
                        source: TotpRefreshSource::External {
                            conn: conn_c,
                            ref_text: ref_c,
                        },
                        refreshing: false,
                    })
                } else {
                    None
                };
                // Match Reveal.tsx: standard secrets start masked (`shown = false`) until Eye is
                // clicked; TOTP codes show directly with their 30 s bar.
                let shown = is_totp || is_totp_refresh;
                store_revealed(s, rkey_c, value, REVEAL_MS, shown, totp_meta, tx);
            }
            Err(err) => {
                REVEAL_UI.with(|cell| {
                    let mut ui = cell.borrow_mut();
                    ui.busy.remove(&rkey_c);
                    ui.errors.insert(rkey_c, err.message.clone());
                });
                push_error_notice(s, format!("Reveal failed: {}", err.message));
            }
        },
    );
}

/// 1:1 port of `Reveal.tsx` (`Reveal` component):
///
/// - Returns `None` when `!allowed` (D25 `allow_reveal` gate).
/// - When idle: renders the `Reveal <label>` button (or `Revealing…` with spinner) and any error.
/// - When revealed: renders the masked/unmasked read-only value input, live remaining-seconds
///   countdown, Eye/EyeOff toggle, Copy button (60 s secret clipboard + `"Copied"` feedback),
///   Hide button, and for TOTP fields renders the live 6-digit code + 30 s progress bar.
pub fn reveal_field_view(
    s: &State,
    cx: &mut Cx<State>,
    conn: &str,
    ref_text: &str,
    label: &str,
    allowed: bool,
) -> Option<El> {
    if !allowed {
        return None;
    }

    let t = tok(cx);
    let rkey = external_reveal_key(conn, ref_text);
    let wall_now = now_ms();

    let (shown, busy, err_msg, totp_meta) = REVEAL_UI.with(|cell| {
        let ui = cell.borrow();
        (
            ui.shown.get(&rkey).copied().unwrap_or(false),
            ui.busy.get(&rkey).copied().unwrap_or(false),
            ui.errors.get(&rkey).cloned(),
            ui.totp.get(&rkey).cloned(),
        )
    });

    if let Some(revealed) = s.viewers.secrets.revealed.get(&rkey) {
        let rem_secs = remaining_ms_for(revealed.expires_at_ms, wall_now, wall_now as f64)
            .div_ceil(1_000);
        let copied = is_copied(&rkey);
        let value_for_copy = revealed.value.clone();
        let display_text = if shown {
            revealed.value.clone()
        } else {
            masked_dots(revealed.value.chars().count())
        };

        let mut wrap = col().w_full().min_w(0.0).gap(6.0);

        // Live TOTP 6-digit code + 30 s progress bar when this field is a TOTP field.
        if let Some(meta) = totp_meta {
            let rem = meta.remaining_at(wall_now);
            wrap = wrap.child(totp_bar_view(t, &revealed.value, rem, meta.period_secs));
        }

        // Read-only masked/unmasked value box + countdown + Eye + Copy + Hide
        let ro_edit = TextEdit::new(&display_text);
        let mut value_box = text_input(&ro_edit, text_xs_mono(weight::NORMAL))
            .key(format!("secrets/reveal/input/{rkey}"))
            .single_line()
            .read_only(true)
            .align_y(Align::Center)
            .h(28.0)
            .grow(1.0)
            .min_w(0.0)
            .shrink()
            .px(8.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border)
            .color(t.fg_primary);
        if !shown {
            value_box = value_box.secure();
        }

        let countdown = text(format!("{rem_secs}s"))
            .font(text_px(11.0, 14.0, weight::MEDIUM).mono().features("'tnum' 1"))
            .color(t.fg_tertiary)
            .shrink_by(0.0);

        let rkey_eye = rkey.clone();
        let eye_btn = button_with(
            cx,
            if shown {
                icons::eye_off(13.0, t.fg_secondary)
            } else {
                icons::eye(13.0, t.fg_secondary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                .key(format!("secrets/reveal/eye/{rkey}"))
                .a11y_label(if shown { "Hide value" } else { "Show value" }),
        )
        .press_on_return()
        .on_press(move |_s: &mut State, _tx: &mut Tx| {
            REVEAL_UI.with(|cell| {
                let mut ui = cell.borrow_mut();
                let next = !ui.shown.get(&rkey_eye).copied().unwrap_or(false);
                ui.shown.insert(rkey_eye.clone(), next);
            });
        });

        let rkey_copy = rkey.clone();
        let copy_btn = button_with(
            cx,
            ButtonContent::IconText {
                icon: if copied {
                    icons::check(12.0, t.success)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                },
                text: if copied {
                    "Copied".to_owned()
                } else {
                    "Copy".to_owned()
                },
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("secrets/reveal/copy/{rkey}"))
                .has_svg(true),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            copy_secret_value(s, value_for_copy.clone(), &rkey_copy, tx);
        });

        let rkey_hide = rkey.clone();
        let hide_btn = button_with(
            cx,
            "Hide",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("secrets/reveal/hide/{rkey}")),
        )
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            hide_key(s, &rkey_hide, tx);
        });

        let controls = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .child(value_box)
            .child(countdown)
            .child(eye_btn)
            .child(copy_btn)
            .child(hide_btn);

        wrap = wrap.child(controls);
        return Some(wrap);
    }

    // Idle state: `Reveal <label>` trigger button + optional error line.
    let conn_owned = conn.to_owned();
    let ref_owned = ref_text.to_owned();
    let trigger_content = if busy {
        ButtonContent::IconText {
            icon: icons::loader_2(12.0, t.fg_secondary)
                .looping(LoopSpec::rotation(1.0).essential(true)),
            text: "Revealing…".to_owned(),
        }
    } else {
        ButtonContent::IconText {
            icon: icons::eye(12.0, t.fg_secondary),
            text: format!("Reveal {label}"),
        }
    };

    let mut btn = button_with(
        cx,
        trigger_content,
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("secrets/reveal/trigger/{rkey}"))
            .disabled(busy)
            .has_svg(true),
    )
    .press_on_return();

    if !busy {
        btn = btn.on_press(move |s: &mut State, tx: &mut Tx| {
            trigger_external_reveal(s, conn_owned.clone(), ref_owned.clone(), false, tx);
        });
    }

    let mut out = row()
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .child(btn);

    if let Some(err) = err_msg {
        out = out.child(
            text(err)
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.danger)
                .wrap(),
        );
    }

    Some(out)
}

/// Renders a live 6-digit TOTP code + 30 s countdown progress bar.
pub fn totp_bar_view(t: &Tok, raw_code: &str, remaining_secs: u32, period_secs: u32) -> El {
    let formatted = format_totp_code(raw_code);
    let period = period_secs.max(1);
    let frac = (remaining_secs as f32 / period as f32).clamp(0.0, 1.0);
    let bar_color = if remaining_secs <= 5 {
        t.danger
    } else {
        t.fg_accent
    };

    let top = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::clock(13.0, bar_color).shrink_by(0.0))
                .child(
                    text(formatted)
                        .font(
                            text_px(16.0, 20.0, weight::SEMIBOLD)
                                .mono()
                                .tracking(1.6)
                                .features("'tnum' 1"),
                        )
                        .color(t.fg_primary),
                ),
        )
        .child(
            text(format!("{remaining_secs}s / {period}s"))
                .font(text_px(11.0, 14.0, weight::MEDIUM).mono().features("'tnum' 1"))
                .color(if remaining_secs <= 5 {
                    t.danger
                } else {
                    t.fg_tertiary
                }),
        );

    let track = row()
        .w_full()
        .h(4.0)
        .radius(radius::FULL)
        .fill(t.layer_2)
        .clip_rounded(radius::FULL)
        .child(
            el()
                .h_full()
                .w_frac(frac)
                .radius(radius::FULL)
                .fill(bar_color),
        );

    col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .radius(radius::SM)
        .fill(t.bg_page)
        .border(1.0, t.border)
        .child(top)
        .child(track)
}

/// Render a `SecretShowCardView` field list (for vault/card detail views that use
/// `SecretShowCard` + `SecretShowReveal`).
pub fn show_card_fields_view(s: &State, cx: &mut Cx<State>, card_id: &str) -> Option<El> {
    let card = REVEAL_UI.with(|cell| cell.borrow().show_cards.get(card_id).cloned())?;
    let t = tok(cx);
    let wall_now = now_ms();

    let mut list = col().w_full().min_w(0.0).gap(6.0);
    for field in &card.fields {
        let rkey = show_card_reveal_key(&card.id, &field.key);
        let revealed = s.viewers.secrets.revealed.get(&rkey);
        let (shown, busy, totp_meta) = REVEAL_UI.with(|cell| {
            let ui = cell.borrow();
            (
                ui.shown.get(&rkey).copied().unwrap_or(false),
                ui.busy.get(&rkey).copied().unwrap_or(false),
                ui.totp.get(&rkey).cloned(),
            )
        });
        let copied = is_copied(&rkey);

        let mut field_card = col()
            .key(format!("secrets/show-card-field/{}/{}", card.id, field.key))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .px(12.0)
            .py(10.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(1.0, t.border_subtle);

        let mut header_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .child(
                text(field.label.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary)
                    .truncate(),
            );

        let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

        if let Some(rev) = revealed {
            let rem_secs =
                remaining_ms_for(rev.expires_at_ms, wall_now, wall_now as f64).div_ceil(1_000);
            actions = actions.child(
                text(format!("{rem_secs}s"))
                    .font(text_px(11.0, 14.0, weight::MEDIUM).mono().features("'tnum' 1"))
                    .color(t.fg_tertiary),
            );
            if field.kind != SecretShowFieldKind::Totp {
                let rk_eye = rkey.clone();
                actions = actions.child(
                    button_with(
                        cx,
                        if shown {
                            icons::eye_off(13.0, t.fg_secondary)
                        } else {
                            icons::eye(13.0, t.fg_secondary)
                        },
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("secrets/show-card/eye/{rkey}"))
                            .a11y_label(if shown { "Hide" } else { "Show" }),
                    )
                    .press_on_return()
                    .on_press(move |_s: &mut State, _tx: &mut Tx| {
                        REVEAL_UI.with(|cell| {
                            let mut ui = cell.borrow_mut();
                            let next = !ui.shown.get(&rk_eye).copied().unwrap_or(false);
                            ui.shown.insert(rk_eye.clone(), next);
                        });
                    }),
                );
            }
            let val_copy = rev.value.clone();
            let rk_copy = rkey.clone();
            actions = actions.child(
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: if copied {
                            icons::check(12.0, t.success)
                        } else {
                            icons::copy(12.0, t.fg_secondary)
                        },
                        text: if copied {
                            "Copied".to_owned()
                        } else {
                            "Copy".to_owned()
                        },
                    },
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("secrets/show-card/copy/{rkey}"))
                        .has_svg(true),
                )
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    copy_secret_value(s, val_copy.clone(), &rk_copy, tx);
                }),
            );
            let rk_hide = rkey.clone();
            actions = actions.child(
                button_with(
                    cx,
                    "Hide",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("secrets/show-card/hide/{rkey}")),
                )
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    hide_key(s, &rk_hide, tx);
                }),
            );
        } else if card.allow_reveal && !card.expired {
            let cid = card.id.clone();
            let fk = field.key.clone();
            let ttl = card.reveal_timeout_secs;
            let purpose = if field.kind == SecretShowFieldKind::Totp {
                SecretShowPurpose::Totp
            } else {
                SecretShowPurpose::Reveal
            };
            let mut rev_btn = button_with(
                cx,
                ButtonContent::IconText {
                    icon: if busy {
                        icons::loader_2(12.0, t.fg_secondary)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                    } else {
                        icons::eye(12.0, t.fg_secondary)
                    },
                    text: if busy {
                        "Revealing…".to_owned()
                    } else {
                        "Reveal".to_owned()
                    },
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("secrets/show-card/reveal/{rkey}"))
                    .disabled(busy)
                    .has_svg(true),
            )
            .press_on_return();
            if !busy {
                rev_btn = rev_btn.on_press(move |s: &mut State, tx: &mut Tx| {
                    reveal_show_field(s, cid.clone(), Some(fk.clone()), purpose, ttl, tx);
                });
            }
            actions = actions.child(rev_btn);

            let cid_c = card.id.clone();
            let fk_c = field.key.clone();
            actions = actions.child(
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon: if copied {
                            icons::check(12.0, t.success)
                        } else {
                            icons::copy(12.0, t.fg_secondary)
                        },
                        text: if copied {
                            "Copied".to_owned()
                        } else {
                            "Copy".to_owned()
                        },
                    },
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("secrets/show-card/copy-direct/{rkey}"))
                        .has_svg(true),
                )
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    reveal_show_field(
                        s,
                        cid_c.clone(),
                        Some(fk_c.clone()),
                        SecretShowPurpose::Copy,
                        ttl,
                        tx,
                    );
                }),
            );
        }

        header_row = header_row.child(actions);
        field_card = field_card.child(header_row);

        if let Some(rev) = revealed {
            if let Some(meta) = totp_meta {
                let rem = meta.remaining_at(wall_now);
                field_card = field_card.child(totp_bar_view(t, &rev.value, rem, meta.period_secs));
            } else {
                let display = if shown || field.kind == SecretShowFieldKind::Plain {
                    rev.value.clone()
                } else {
                    "••••••••".to_owned()
                };
                field_card = field_card.child(
                    text(display)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                );
            }
        } else {
            field_card = field_card.child(
                text("••••••••")
                    .font(text_xs_mono(weight::NORMAL).tracking(1.5))
                    .color(t.fg_tertiary),
            );
        }

        list = list.child(field_card);
    }

    Some(list)
}

/// Format a 6-digit TOTP code as `123 456` for readability.
pub fn format_totp_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_digit()) {
        format!("{} {}", &trimmed[..3], &trimmed[3..])
    } else if trimmed.len() == 8 && trimmed.chars().all(|c| c.is_ascii_digit()) {
        format!("{} {}", &trimmed[..4], &trimmed[4..])
    } else {
        trimmed.to_owned()
    }
}

/// Whether a secret reference refers to a TOTP code field.
pub fn is_totp_ref(ref_text: &str) -> bool {
    ref_text.ends_with("#totp") || ref_text.contains("#totp:")
}

/// Fixed-width masked placeholder string (`••••••••`) so reveal never leaks value length visually.
pub fn masked_dots(_len: usize) -> String {
    "••••••••••••".to_owned()
}

/// Compute remaining milliseconds until `expires_at_ms`, handling both Unix-epoch ms deadlines
/// (`>= 1e12`, compared against `wall_now`) and logical-clock ms deadlines (`< 1e12`, compared
/// against `logical_now_ms`).
pub fn remaining_ms_for(expires_at_ms: f64, wall_now: u64, logical_now_ms: f64) -> u64 {
    let baseline = if expires_at_ms >= 1_000_000_000_000.0 {
        wall_now as f64
    } else {
        logical_now_ms
    };
    let diff = expires_at_ms - baseline;
    if diff <= 0.0 || !diff.is_finite() {
        0
    } else {
        diff.ceil() as u64
    }
}

fn has_active_copied_feedback(now: u64) -> bool {
    REVEAL_UI.with(|cell| cell.borrow().copied_until_ms.values().any(|&u| u > now))
}

fn arm_wake_if_needed_quick(delay_ms: u64, tx: &mut Tx) {
    tx.wake_after_key(SECRETS_REVEAL, Duration::from_millis(delay_ms.max(50)));
}
