//! Secret request, unlock, and secret display cards (`SecretRequestCard` & `SecretShowCard`)
//! plus `secret-expiry` and `secret-show-wire` pure helpers.
//!
//! Security invariants:
//! - Revealed secret values live ONLY in ephemeral module-local memory (never written to
//!   persisted `SessionState` or transcripts) and auto-re-mask after `reveal_timeout_secs`.
//! - Clipboard copies use Rune's native `Tx::copy_secret(val, Duration::from_secs(clear_secs))`.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/SecretRequestCard.tsx`
//! - `crates/desktop/ui/src/components/chat/SecretShowCard.tsx`
//! - `crates/desktop/ui/src/components/chat/secret-expiry.ts`
//! - `crates/desktop/ui/src/lib/secret-show-wire.ts`

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::time::Duration;

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, LineCap, LoopSpec, Shape, Tx, canvas, col, el, row, text,
};
use serde_json::Value;

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, PendingSecret, ToolStatus};
use crate::theme::{Tok, radius, sp, text_px, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, SelectOption, button_with, select,
};
use crate::wire::methods;
use crate::wire::types::{
    SecretShowCardView, SecretShowFieldKind, SecretShowFieldView, SecretShowPurpose,
    SecretShowTotp, SecretSourceKind, SecretsDestination,
};

// ---------------------------------------------------------------------------
// `secret-expiry.ts` pure helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpiryUnit {
    Minutes,
    Hours,
    Days,
    Weeks,
    Months,
}

impl ExpiryUnit {
    pub const fn secs(self) -> u64 {
        match self {
            Self::Minutes => 60,
            Self::Hours => 3_600,
            Self::Days => 86_400,
            Self::Weeks => 604_800,
            Self::Months => 2_592_000,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Hours => "hours",
            Self::Days => "days",
            Self::Weeks => "weeks",
            Self::Months => "months",
        }
    }

    pub fn from_key(s: &str) -> Self {
        match s {
            "minutes" => Self::Minutes,
            "days" => Self::Days,
            "weeks" => Self::Weeks,
            "months" => Self::Months,
            _ => Self::Hours,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Hours => "hours",
            Self::Days => "days",
            Self::Weeks => "weeks",
            Self::Months => "months",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpiryChoice {
    Preset15m,
    Preset1h,
    Preset24h,
    Session,
    Never,
    Custom { amount: String, unit: ExpiryUnit },
}

impl Default for ExpiryChoice {
    fn default() -> Self {
        Self::Never
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedExpiry {
    pub ttl_secs: Option<u64>,
    pub error: Option<String>,
    pub preview: String,
}

/// Resolve an [`ExpiryChoice`] into wire `ttl_secs`, validation error, and preview text
/// (`resolveExpiry` in `secret-expiry.ts`).
pub fn resolve_expiry(choice: &ExpiryChoice) -> ResolvedExpiry {
    match choice {
        ExpiryChoice::Preset15m => ResolvedExpiry {
            ttl_secs: Some(15 * 60),
            error: None,
            preview: "Expires in 15 minutes".to_owned(),
        },
        ExpiryChoice::Preset1h => ResolvedExpiry {
            ttl_secs: Some(3_600),
            error: None,
            preview: "Expires in 1 hour".to_owned(),
        },
        ExpiryChoice::Preset24h => ResolvedExpiry {
            ttl_secs: Some(86_400),
            error: None,
            preview: "Expires in 24 hours".to_owned(),
        },
        ExpiryChoice::Session => ResolvedExpiry {
            ttl_secs: Some(0),
            error: None,
            preview: "Cleared when this session ends".to_owned(),
        },
        ExpiryChoice::Never => ResolvedExpiry {
            ttl_secs: None,
            error: None,
            preview: "Does not expire automatically".to_owned(),
        },
        ExpiryChoice::Custom { amount, unit } => {
            let trimmed = amount.trim();
            if trimmed.is_empty() {
                return ResolvedExpiry {
                    ttl_secs: None,
                    error: Some("Enter a positive duration.".to_owned()),
                    preview: String::new(),
                };
            }
            match trimmed.parse::<u64>() {
                Ok(n) if n > 0 => {
                    let secs = n.saturating_mul(unit.secs());
                    ResolvedExpiry {
                        ttl_secs: Some(secs),
                        error: None,
                        preview: format!("Expires in {}", format_expiry(secs)),
                    }
                }
                _ => ResolvedExpiry {
                    ttl_secs: None,
                    error: Some("Duration must be a whole number greater than 0.".to_owned()),
                    preview: String::new(),
                },
            }
        }
    }
}

/// Human-readable expiry duration (`formatExpiry` in `secret-expiry.ts`).
pub fn format_expiry(secs: u64) -> String {
    if secs == 0 {
        return "session end".to_owned();
    }
    if secs % 2_592_000 == 0 {
        let m = secs / 2_592_000;
        return format!("{m} month{}", if m == 1 { "" } else { "s" });
    }
    if secs % 604_800 == 0 {
        let w = secs / 604_800;
        return format!("{w} week{}", if w == 1 { "" } else { "s" });
    }
    if secs % 86_400 == 0 {
        let d = secs / 86_400;
        return format!("{d} day{}", if d == 1 { "" } else { "s" });
    }
    if secs % 3_600 == 0 {
        let h = secs / 3_600;
        return format!("{h} hour{}", if h == 1 { "" } else { "s" });
    }
    let m = secs.div_ceil(60);
    format!("{m} minute{}", if m == 1 { "" } else { "s" })
}

// ---------------------------------------------------------------------------
// `SecretRequestCard` transient state & view (`view_request`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct SecretRequestUiState {
    value: String,
    show_value: bool,
    field_values: BTreeMap<String, String>,
    show_fields: BTreeMap<String, bool>,
    expiry: ExpiryChoice,
    destination: String,
    custom_connection: String,
    unlock_conn_open: bool,
    unlock_conn_password: String,
    unlock_conn_busy: bool,
    unlock_conn_error: Option<String>,
    busy: bool,
    error: Option<String>,
    resolved_label: Option<String>,
}

thread_local! {
    static SECRET_REQ_UI: RefCell<BTreeMap<String, SecretRequestUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_req_ui(id: &str) -> SecretRequestUiState {
    SECRET_REQ_UI.with(|m| m.borrow().get(id).cloned().unwrap_or_default())
}

fn update_req_ui(id: &str, f: impl FnOnce(&mut SecretRequestUiState)) {
    SECRET_REQ_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(id.to_owned()).or_default();
        f(entry);
    });
}

fn submit_secret_request(s: &mut State, tx: &mut Tx, secret: PendingSecret) {
    let ui = read_req_ui(&secret.id);
    let meta = crate::session::approvals_store::get_secret_meta(&secret.id);
    let multi_fields = meta
        .as_ref()
        .map(|m| m.fields.clone())
        .unwrap_or_default();

    if secret.is_unlock {
        if ui.value.trim().is_empty() {
            update_req_ui(&secret.id, |u| {
                u.error = Some("Enter your vault password.".to_owned());
            });
            tx.instant();
            return;
        }
        let id = secret.id.clone();
        let pw = ui.value.clone();
        update_req_ui(&id, |u| {
            u.busy = true;
            u.error = None;
        });
        tx.instant();

        let id_cb = id.clone();
        s.rpc
            .call::<methods::AnswerUnlock>((id, Some(pw)), move |s, res, tx| {
                match res {
                    Ok(_) => {
                        s.session.secrets.remove(&id_cb);
                        update_req_ui(&id_cb, |u| {
                            u.value.clear();
                            u.busy = false;
                            u.error = None;
                            u.resolved_label = Some("Unlocked".to_owned());
                        });
                    }
                    Err(err) => {
                        update_req_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = Some(err.message);
                        });
                    }
                }
                tx.instant();
            });
        return;
    }

    let (single_val, fields_map) = if !multi_fields.is_empty() {
        let mut out = BTreeMap::new();
        for f in &multi_fields {
            let v = ui
                .field_values
                .get(&f.name)
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            if v.is_empty() {
                update_req_ui(&secret.id, |u| {
                    u.error = Some(format!("Enter a value for {}.", f.label));
                });
                tx.instant();
                return;
            }
            out.insert(f.name.clone(), v);
        }
        (None, Some(out))
    } else {
        if ui.value.trim().is_empty() {
            update_req_ui(&secret.id, |u| {
                u.error = Some("Enter a secret value before storing.".to_owned());
            });
            tx.instant();
            return;
        }
        (Some(ui.value.clone()), None)
    };

    let resolved = resolve_expiry(&ui.expiry);
    if let Some(err) = resolved.error {
        update_req_ui(&secret.id, |u| u.error = Some(err));
        tx.instant();
        return;
    }

    let server_dest = meta.as_ref().and_then(|m| m.destination.as_ref());
    let dest_choice = if ui.destination.is_empty() {
        if server_dest.is_some() {
            "server"
        } else {
            "vault"
        }
    } else {
        ui.destination.as_str()
    };

    let dest = match dest_choice {
        "server" => server_dest.map(|d| SecretsDestination {
            collection: d.collection.clone(),
            connection: d.connection.clone(),
            fields: d.fields.clone(),
            folder: d.folder.clone(),
            format: d.format.clone(),
            item: d.item.clone(),
            keep_local: None,
            kms_key_id: d.kms_key_id.clone(),
            name: d.name.clone(),
            org: d.org.clone(),
            replace: d.replace.clone(),
            uri: d.uri.clone(),
        }),
        "external" if !ui.custom_connection.trim().is_empty() => Some(SecretsDestination {
            collection: None,
            connection: ui.custom_connection.trim().to_owned(),
            fields: None,
            folder: None,
            format: None,
            item: None,
            keep_local: None,
            kms_key_id: None,
            name: secret.name.clone(),
            org: None,
            replace: None,
            uri: None,
        }),
        _ => None,
    };

    let id = secret.id.clone();
    update_req_ui(&id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let id_cb = id.clone();
    let name_cb = secret.name.clone();
    s.rpc.call::<methods::AnswerSecret>(
        (id, single_val, fields_map, resolved.ttl_secs, dest),
        move |s, res, tx| {
            match res {
                Ok(_) => {
                    s.session.secrets.remove(&id_cb);
                    update_req_ui(&id_cb, |u| {
                        u.value.clear();
                        u.field_values.clear();
                        u.busy = false;
                        u.error = None;
                        u.resolved_label = Some(format!("Stored {name_cb}"));
                    });
                }
                Err(err) => {
                    update_req_ui(&id_cb, |u| {
                        u.busy = false;
                        u.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        },
    );
}

fn decline_secret_request(s: &mut State, tx: &mut Tx, secret: PendingSecret) {
    let id = secret.id.clone();
    let is_unlock = secret.is_unlock;
    update_req_ui(&id, |u| {
        u.busy = true;
        u.error = None;
    });
    tx.instant();

    let id_cb = id.clone();
    if is_unlock {
        s.rpc
            .call::<methods::AnswerUnlock>((id, None), move |s, res, tx| {
                match res {
                    Ok(_) => {
                        s.session.secrets.remove(&id_cb);
                        update_req_ui(&id_cb, |u| {
                            u.value.clear();
                            u.busy = false;
                            u.resolved_label = Some("Unlock cancelled".to_owned());
                        });
                    }
                    Err(err) => {
                        update_req_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = Some(err.message);
                        });
                    }
                }
                tx.instant();
            });
    } else {
        s.rpc.call::<methods::AnswerSecret>(
            (id, None, None, None, None),
            move |s, res, tx| {
                match res {
                    Ok(_) => {
                        s.session.secrets.remove(&id_cb);
                        update_req_ui(&id_cb, |u| {
                            u.value.clear();
                            u.busy = false;
                            u.resolved_label = Some("Declined".to_owned());
                        });
                    }
                    Err(err) => {
                        update_req_ui(&id_cb, |u| {
                            u.busy = false;
                            u.error = Some(err.message);
                        });
                    }
                }
                tx.instant();
            },
        );
    }
}

/// Frozen seam: render a `SecretRequestCard` (both secret entry and vault/connection unlock modes).
pub fn view_request(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    secret: &PendingSecret,
    from: Option<&str>,
) -> El {
    let t = tok(cx);
    let ui = read_req_ui(&secret.id);
    let card_key = format!("secret-req:{}", secret.id);

    if let Some(ref resolved) = ui.resolved_label {
        return row()
            .key(card_key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.0))
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(icons::check_circle_2(14.0, t.status_success_fg).shrink_by(0.0))
            .child(
                text(resolved.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );
    }

    let disabled = ctx.read_only || ui.busy;
    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.project_plum.alpha(0.55))
        .clip_rounded(radius::MD);

    // 1. Header
    let mut header_left = row()
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .grow(1.0)
        .child(if secret.is_unlock {
            icons::lock_open(15.0, t.project_plum).shrink_by(0.0)
        } else {
            icons::key_round(15.0, t.project_plum).shrink_by(0.0)
        })
        .child(
            text(if secret.is_unlock {
                format!("Unlock {}", secret.name)
            } else {
                format!("Secret requested: {}", secret.name)
            })
            .font(text_px(13.0, 18.0, weight::SEMIBOLD))
            .color(t.fg_primary)
            .wrap(),
        );

    if let Some(origin) = from.filter(|f| !f.trim().is_empty()) {
        header_left = header_left.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(icons::users(10.5, t.fg_tertiary))
                .child(
                    text(format!("from {origin}"))
                        .font(text_px(10.0, 14.0, weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        );
    }

    card = card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(sp(3.5))
            .py(sp(2.5))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(header_left),
    );

    // 2. Body: reason + masked input with eye toggle + (for non-unlock) expiry presets & destination.
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(3.0))
        .gap(10.0);

    if !secret.reason.trim().is_empty() {
        body = body.child(
            text(secret.reason.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    let secret_meta = crate::session::approvals_store::get_secret_meta(&secret.id);
    let multi_fields = secret_meta
        .as_ref()
        .map(|m| m.fields.as_slice())
        .unwrap_or(&[]);

    if !secret.is_unlock && !multi_fields.is_empty() {
        for field in multi_fields {
            let fname = field.name.clone();
            let cur_val = ui
                .field_values
                .get(&field.name)
                .cloned()
                .unwrap_or_default();
            let show_f = !field.masked
                || ui.show_fields.get(&field.name).copied().unwrap_or(false);
            let f_empty = cur_val.is_empty();
            let f_display = if f_empty {
                format!("Enter {}…", field.label)
            } else if show_f {
                cur_val.clone()
            } else {
                "•".repeat(cur_val.chars().count())
            };
            let f_key = format!("{card_key}/field/{}", field.name);
            let fk_focus = f_key.clone();
            let sid_fp = secret.id.clone();
            let fn_fp = fname.clone();
            let sid_fk = secret.id.clone();
            let fn_fk = fname.clone();
            let sec_enter = secret.clone();

            let mut f_box = row()
                .key(f_key)
                .min_w(0.0)
                .grow(1.0)
                .h(34.0)
                .items_center()
                .px(10.0)
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(
                    1.0,
                    if ui.error.is_some() && f_empty {
                        t.status_danger_border
                    } else {
                        t.border_default
                    },
                )
                .focus_border(t.fg_accent)
                .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
                .focus_ring_always()
                .focusable(!disabled)
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Text
                })
                .label(field.label.clone())
                .child(
                    text(f_display)
                        .font(if f_empty {
                            text_xs(weight::NORMAL)
                        } else {
                            text_xs_mono(weight::NORMAL)
                        })
                        .color(if f_empty {
                            t.fg_tertiary
                        } else {
                            t.fg_primary
                        })
                        .w_full()
                        .truncate_fade(),
                );
            if !disabled {
                f_box = f_box
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        tx.focus(fk_focus.clone(), true);
                    })
                    .on_paste(move |_s: &mut State, pasted: &str, tx: &mut Tx| {
                        let clean = pasted.trim_matches(['\r', '\n']);
                        update_req_ui(&sid_fp, |u| {
                            u.field_values
                                .entry(fn_fp.clone())
                                .or_default()
                                .push_str(clean);
                            u.error = None;
                        });
                        tx.instant();
                    })
                    .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                        Key::Enter => {
                            submit_secret_request(s, tx, sec_enter.clone());
                            true
                        }
                        Key::Backspace => {
                            update_req_ui(&sid_fk, |u| {
                                let entry = u.field_values.entry(fn_fk.clone()).or_default();
                                if ev.mods.cmd {
                                    entry.clear();
                                } else {
                                    entry.pop();
                                }
                                u.error = None;
                            });
                            tx.instant();
                            true
                        }
                        Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                            update_req_ui(&sid_fk, |u| {
                                u.field_values
                                    .entry(fn_fk.clone())
                                    .or_default()
                                    .push_str(ch);
                                u.error = None;
                            });
                            tx.instant();
                            true
                        }
                        _ => false,
                    });
            }

            let mut f_label_row = row().items_center().justify_between().gap(6.0).child(
                text(field.label.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            );
            if let Some(cur_v) = field.current {
                f_label_row = f_label_row.child(
                    text(format!("v{cur_v} → v{}", cur_v + 1))
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            let mut f_input_row = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(f_box);
            if field.masked {
                let sid_fe = secret.id.clone();
                let fn_fe = fname.clone();
                f_input_row = f_input_row.child(
                    button_with(
                        cx,
                        if show_f {
                            icons::eye_off(14.0, t.fg_secondary)
                        } else {
                            icons::eye(14.0, t.fg_secondary)
                        },
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                            .key(format!("{card_key}/field-eye/{}", field.name))
                            .disabled(disabled)
                            .a11y_label(if show_f { "Hide field" } else { "Show field" }),
                    )
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        update_req_ui(&sid_fe, |u| {
                            let cur = u.show_fields.get(&fn_fe).copied().unwrap_or(false);
                            u.show_fields.insert(fn_fe.clone(), !cur);
                        });
                        tx.instant();
                    }),
                );
            }

            body = body.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .child(f_label_row)
                    .child(f_input_row),
            );
        }
    } else {
        // Masked secret/password input + Eye toggle.
        let input_key = format!("{card_key}/value-input");
        let empty = ui.value.is_empty();
        let display_val = if empty {
            if secret.is_unlock {
                "Enter password…".to_owned()
            } else {
                format!("Paste or type value for {}…", secret.name)
            }
        } else if ui.show_value {
            ui.value.clone()
        } else {
            "•".repeat(ui.value.chars().count())
        };

        let ik_press = input_key.clone();
        let sid_paste = secret.id.clone();
        let sid_key = secret.id.clone();
        let secret_enter = secret.clone();

        let mut value_box = row()
            .key(input_key)
            .min_w(0.0)
            .grow(1.0)
            .h(34.0)
            .items_center()
            .px(10.0)
            .radius(radius::SM)
            .fill(t.bg_page)
            .border(
                1.0,
                if ui.error.is_some() {
                    t.status_danger_border
                } else {
                    t.border_default
                },
            )
            .focus_border(t.fg_accent)
            .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
            .focus_ring_always()
            .focusable(!disabled)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Text
            })
            .label(if secret.is_unlock {
                "Unlock password".to_owned()
            } else {
                format!("Secret value for {}", secret.name)
            })
            .child(
                text(display_val)
                    .font(if empty {
                        text_xs(weight::NORMAL)
                    } else {
                        text_xs_mono(weight::NORMAL)
                    })
                    .color(if empty { t.fg_tertiary } else { t.fg_primary })
                    .w_full()
                    .truncate_fade(),
            );

        if !disabled {
            value_box = value_box
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.focus(ik_press.clone(), true);
                })
                .on_paste(move |_s: &mut State, pasted: &str, tx: &mut Tx| {
                    let clean = pasted.trim_matches(['\r', '\n']);
                    update_req_ui(&sid_paste, |u| {
                        u.value.push_str(clean);
                        u.error = None;
                    });
                    tx.instant();
                })
                .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                    match &ev.key {
                        Key::Enter => {
                            submit_secret_request(s, tx, secret_enter.clone());
                            true
                        }
                        Key::Backspace => {
                            update_req_ui(&sid_key, |u| {
                                if ev.mods.cmd {
                                    u.value.clear();
                                } else {
                                    u.value.pop();
                                }
                                u.error = None;
                            });
                            tx.instant();
                            true
                        }
                        Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                            update_req_ui(&sid_key, |u| {
                                u.value.push_str(ch);
                                u.error = None;
                            });
                            tx.instant();
                            true
                        }
                        _ => false,
                    }
                });
        }

        let sid_eye = secret.id.clone();
        let eye_btn = button_with(
            cx,
            if ui.show_value {
                icons::eye_off(14.0, t.fg_secondary)
            } else {
                icons::eye(14.0, t.fg_secondary)
            },
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("{card_key}/eye"))
                .disabled(disabled)
                .a11y_label(if ui.show_value {
                    "Hide secret"
                } else {
                    "Show secret"
                }),
        )
        .on_press(move |_s: &mut State, tx: &mut Tx| {
            update_req_ui(&sid_eye, |u| u.show_value = !u.show_value);
            tx.instant();
        });

        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(value_box)
                .child(eye_btn),
        );
    }

    // Non-unlock controls: Expiry preset pills + custom duration + destination selector.
    if !secret.is_unlock {
        let resolved_exp = resolve_expiry(&ui.expiry);

        let presets: [(&str, ExpiryChoice); 6] = [
            ("15m", ExpiryChoice::Preset15m),
            ("1h", ExpiryChoice::Preset1h),
            ("24h", ExpiryChoice::Preset24h),
            ("session", ExpiryChoice::Session),
            ("Never", ExpiryChoice::Never),
            (
                "Custom",
                ExpiryChoice::Custom {
                    amount: "7".to_owned(),
                    unit: ExpiryUnit::Days,
                },
            ),
        ];

        let mut pills_row = row().items_center().gap(5.0).flex_wrap().min_w(0.0);
        for (lbl, preset) in presets {
            let active = match (&ui.expiry, &preset) {
                (ExpiryChoice::Custom { .. }, ExpiryChoice::Custom { .. }) => true,
                (a, b) => a == b,
            };
            let sid_p = secret.id.clone();
            let next_choice = preset.clone();
            let mut pill = el()
                .key(format!("{card_key}/exp/{lbl}"))
                .px(8.0)
                .py(3.0)
                .radius(radius::FULL)
                .fill(if active { t.primary } else { t.bg_layer_2 })
                .border(
                    1.0,
                    if active { t.primary } else { t.border_subtle },
                )
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                })
                .focusable(!disabled)
                .press_on_return()
                .child(
                    text(lbl)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if active {
                            t.primary_foreground
                        } else {
                            t.fg_secondary
                        }),
                );
            if !disabled {
                pill = pill.on_press(move |_s: &mut State, tx: &mut Tx| {
                    update_req_ui(&sid_p, |u| {
                        u.expiry = next_choice.clone();
                        u.error = None;
                    });
                    tx.instant();
                });
            }
            pills_row = pills_row.child(pill);
        }

        let mut expiry_col = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .flex_wrap()
                    .child(
                        text("Expiry")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(
                        text(if let Some(ref e) = resolved_exp.error {
                            e.clone()
                        } else {
                            resolved_exp.preview.clone()
                        })
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(if resolved_exp.error.is_some() {
                            t.status_danger_fg
                        } else {
                            t.fg_tertiary
                        }),
                    ),
            )
            .child(pills_row);

        if let ExpiryChoice::Custom { ref amount, unit } = ui.expiry {
            let amt_key = format!("{card_key}/exp-amount");
            let ak_focus = amt_key.clone();
            let sid_amt = secret.id.clone();
            let amt_text = if amount.is_empty() {
                "7".to_owned()
            } else {
                amount.clone()
            };
            let amt_empty = amount.is_empty();

            let amt_input = row()
                .key(amt_key)
                .w(68.0)
                .h(30.0)
                .items_center()
                .px(8.0)
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(1.0, t.border_default)
                .focus_border(t.fg_accent)
                .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
                .focus_ring_always()
                .focusable(!disabled)
                .cursor(Cursor::Text)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.focus(ak_focus.clone(), true);
                })
                .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                    Key::Backspace => {
                        update_req_ui(&sid_amt, |u| {
                            if let ExpiryChoice::Custom { amount, .. } = &mut u.expiry {
                                amount.pop();
                            }
                        });
                        tx.instant();
                        true
                    }
                    Key::Text(ch) if ch.chars().all(|c| c.is_ascii_digit()) => {
                        update_req_ui(&sid_amt, |u| {
                            if let ExpiryChoice::Custom { amount, .. } = &mut u.expiry {
                                amount.push_str(ch);
                            }
                        });
                        tx.instant();
                        true
                    }
                    _ => false,
                })
                .child(
                    text(amt_text)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(if amt_empty { t.fg_tertiary } else { t.fg_primary }),
                );

            let unit_opts = vec![
                SelectOption::new("minutes", "minutes"),
                SelectOption::new("hours", "hours"),
                SelectOption::new("days", "days"),
                SelectOption::new("weeks", "weeks"),
                SelectOption::new("months", "months"),
            ];
            let sid_unit = secret.id.clone();
            let unit_select = select(
                s,
                cx,
                format!("{card_key}/exp-unit"),
                Some(unit.key()),
                unit_opts,
                move |_s: &mut State, chosen: String, tx: &mut Tx| {
                    update_req_ui(&sid_unit, |u| {
                        if let ExpiryChoice::Custom { unit, .. } = &mut u.expiry {
                            *unit = ExpiryUnit::from_key(&chosen);
                        }
                    });
                    tx.instant();
                },
            );

            expiry_col = expiry_col.child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text("In")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_secondary),
                    )
                    .child(amt_input)
                    .child(unit_select),
            );
        }

        body = body.child(expiry_col);

        // Destination selector strip
        let server_dest = secret_meta.as_ref().and_then(|m| m.destination.as_ref());
        let dest_val = if ui.destination.is_empty() {
            if server_dest.is_some() {
                "server"
            } else {
                "vault"
            }
        } else {
            ui.destination.as_str()
        };
        let mut dest_opts = Vec::new();
        if let Some(d) = server_dest {
            let label = format!("{}/{} · {}", d.backend, d.connection, d.name);
            dest_opts.push(SelectOption::new("server", label));
        }
        dest_opts.push(SelectOption::new("vault", "Local encrypted vault"));
        dest_opts.push(SelectOption::new("external", "External secret manager…"));

        let sid_dest = secret.id.clone();
        let dest_select = select(
            s,
            cx,
            format!("{card_key}/dest"),
            Some(dest_val),
            dest_opts,
            move |_s: &mut State, chosen: String, tx: &mut Tx| {
                update_req_ui(&sid_dest, |u| u.destination = chosen);
                tx.instant();
            },
        );

        let mut dest_col = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .flex_wrap()
                    .child(
                        text("Destination")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                    )
                    .child(dest_select),
            );

        if dest_val == "external" {
            let conn_key = format!("{card_key}/conn-input");
            let ck_focus = conn_key.clone();
            let sid_conn = secret.id.clone();
            let conn_empty = ui.custom_connection.is_empty();
            let conn_input = row()
                .key(conn_key)
                .min_w(0.0)
                .grow(1.0)
                .h(30.0)
                .items_center()
                .px(8.0)
                .radius(radius::SM)
                .fill(t.bg_page)
                .border(1.0, t.border_default)
                .focus_border(t.fg_accent)
                .focus_ring(2.0, 0.0, t.fg_accent.alpha(0.3))
                .focus_ring_always()
                .focusable(!disabled)
                .cursor(Cursor::Text)
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    tx.focus(ck_focus.clone(), true);
                })
                .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                    Key::Backspace => {
                        update_req_ui(&sid_conn, |u| {
                            u.custom_connection.pop();
                        });
                        tx.instant();
                        true
                    }
                    Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                        update_req_ui(&sid_conn, |u| u.custom_connection.push_str(ch));
                        tx.instant();
                        true
                    }
                    _ => false,
                })
                .child(
                    text(if conn_empty {
                        "Connection name (e.g. prod, personal)".to_owned()
                    } else {
                        ui.custom_connection.clone()
                    })
                    .font(text_xs(weight::NORMAL))
                    .color(if conn_empty {
                        t.fg_tertiary
                    } else {
                        t.fg_primary
                    })
                    .w_full()
                    .truncate_fade(),
                );

            let sid_ul_toggle = secret.id.clone();
            dest_col = dest_col.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .child(conn_input)
                    .child(
                        button_with(
                            cx,
                            if ui.unlock_conn_open {
                                "Hide unlock"
                            } else {
                                "Unlock connection"
                            },
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("{card_key}/unlock-conn-toggle"))
                                .disabled(disabled || ui.custom_connection.trim().is_empty()),
                        )
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            update_req_ui(&sid_ul_toggle, |u| {
                                u.unlock_conn_open = !u.unlock_conn_open;
                                u.unlock_conn_error = None;
                            });
                            tx.instant();
                        }),
                    ),
            );

            if ui.unlock_conn_open {
                let upw_key = format!("{card_key}/conn-unlock-pw");
                let upw_focus = upw_key.clone();
                let sid_upw = secret.id.clone();
                let sid_do_ul = secret.id.clone();
                let conn_name_ul = ui.custom_connection.trim().to_owned();
                let upw_empty = ui.unlock_conn_password.is_empty();

                dest_col = dest_col.child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .items_center()
                        .gap(6.0)
                        .child(
                            row()
                                .key(upw_key)
                                .min_w(0.0)
                                .grow(1.0)
                                .h(30.0)
                                .items_center()
                                .px(8.0)
                                .radius(radius::SM)
                                .fill(t.bg_page)
                                .border(1.0, t.border_default)
                                .focus_border(t.fg_accent)
                                .focusable(!ui.unlock_conn_busy)
                                .cursor(Cursor::Text)
                                .on_press(move |_s: &mut State, tx: &mut Tx| {
                                    tx.focus(upw_focus.clone(), true);
                                })
                                .on_key(move |_s: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                                    Key::Backspace => {
                                        update_req_ui(&sid_upw, |u| {
                                            u.unlock_conn_password.pop();
                                        });
                                        tx.instant();
                                        true
                                    }
                                    Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                                        update_req_ui(&sid_upw, |u| {
                                            u.unlock_conn_password.push_str(ch);
                                        });
                                        tx.instant();
                                        true
                                    }
                                    _ => false,
                                })
                                .child(
                                    text(if upw_empty {
                                        "Master password to unlock connection…".to_owned()
                                    } else {
                                        "•".repeat(ui.unlock_conn_password.chars().count())
                                    })
                                    .font(text_xs_mono(weight::NORMAL))
                                    .color(if upw_empty {
                                        t.fg_tertiary
                                    } else {
                                        t.fg_primary
                                    }),
                                ),
                        )
                        .child(
                            button_with(
                                cx,
                                if ui.unlock_conn_busy { "Unlocking…" } else { "Unlock" },
                                ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                                    .key(format!("{card_key}/conn-unlock-go"))
                                    .disabled(ui.unlock_conn_busy || upw_empty),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                let pw = read_req_ui(&sid_do_ul).unlock_conn_password;
                                update_req_ui(&sid_do_ul, |u| {
                                    u.unlock_conn_busy = true;
                                    u.unlock_conn_error = None;
                                });
                                tx.instant();
                                let sid_cb = sid_do_ul.clone();
                                s.rpc.call::<methods::ConnectionUnlock>(
                                    (conn_name_ul.clone(), pw),
                                    move |_s, res, tx| {
                                        update_req_ui(&sid_cb, |u| {
                                            u.unlock_conn_busy = false;
                                            match res {
                                                Ok(_) => {
                                                    u.unlock_conn_open = false;
                                                    u.unlock_conn_password.clear();
                                                }
                                                Err(err) => {
                                                    u.unlock_conn_error = Some(err.message);
                                                }
                                            }
                                        });
                                        tx.instant();
                                    },
                                );
                            }),
                        ),
                );
                if let Some(ref uerr) = ui.unlock_conn_error {
                    dest_col = dest_col.child(
                        text(uerr.clone())
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.status_danger_fg),
                    );
                }
            }
        }

        body = body.child(dest_col);
    }

    if let Some(ref err_msg) = ui.error {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .child(icons::alert_circle(13.0, t.status_danger_fg).shrink_by(0.0))
                .child(
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(body);

    // 3. Footer
    let secret_decline = secret.clone();
    let secret_submit = secret.clone();

    let decline_btn = button_with(
        cx,
        if secret.is_unlock { "Cancel" } else { "Decline" },
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("{card_key}/decline"))
            .disabled(disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        decline_secret_request(s, tx, secret_decline.clone());
    });

    let submit_disabled = disabled || ui.value.trim().is_empty();
    let submit_btn = button_with(
        cx,
        if ui.busy {
            if secret.is_unlock {
                "Unlocking…"
            } else {
                "Storing…"
            }
        } else if secret.is_unlock {
            "Unlock"
        } else {
            "Store"
        },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{card_key}/submit"))
            .disabled(submit_disabled)
            .default_button(!submit_disabled),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        submit_secret_request(s, tx, secret_submit.clone());
    });

    card.child(
        row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .flex_wrap()
            .px(sp(3.5))
            .py(sp(2.5))
            .fill(t.bg_page.alpha(0.35))
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(5.0)
                    .min_w(0.0)
                    .child(icons::lock(12.0, t.fg_tertiary).shrink_by(0.0))
                    .child(
                        text(if secret.is_unlock {
                            "Password unlocks your local vault session"
                        } else {
                            "Stored encrypted; never shown to the agent"
                        })
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .shrink_by(0.0)
                    .child(decline_btn)
                    .child(submit_btn),
            ),
    )
}

// ---------------------------------------------------------------------------
// `SecretShowCard` pure helpers (`lib/secret-show-wire.ts` & `SecretShowCard.tsx`)
// ---------------------------------------------------------------------------

const MASK_FIXED: &str = "••••••••••••••••";
const MASK_TOTP: &str = "••• •••";

/// Format remaining milliseconds as `m:ss` (`formatCountdown`).
pub fn format_countdown(rem_ms: u64) -> String {
    let total_secs = rem_ms.div_ceil(1000);
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Format a 6-digit TOTP code as `123 456` (`formatTotpCode`).
pub fn format_totp_code(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.len() == 6 {
        format!("{} {}", &clean[..3], &clean[3..])
    } else if clean.len() == 8 {
        format!("{} {}", &clean[..4], &clean[4..])
    } else {
        clean
    }
}

/// True when the TOTP window has fewer than 6 seconds remaining (`isTotpUrgent`).
pub const fn is_totp_urgent(remaining_secs: u32) -> bool {
    remaining_secs < 6
}

/// Parsed receipt extracted from a `secret_show` tool entry.
#[derive(Clone, Debug)]
pub struct SecretShowReceipt {
    pub card_id: Option<String>,
    pub inline_card: Option<SecretShowCardView>,
    pub name: String,
    pub reason: String,
    pub error: Option<String>,
}

/// Parse `secret_show` tool input/output/meta (`parseSecretShowReceipt`).
pub fn parse_secret_show_receipt(entry: &Entry) -> SecretShowReceipt {
    let EntryKind::Tool {
        input,
        output,
        meta,
        ..
    } = &entry.kind
    else {
        return SecretShowReceipt {
            card_id: None,
            inline_card: None,
            name: String::new(),
            reason: String::new(),
            error: None,
        };
    };

    // If `meta` or `output` already deserializes as `SecretShowCardView`, use it directly.
    let inline_card = serde_json::from_value::<SecretShowCardView>(meta.clone())
        .ok()
        .or_else(|| {
            output
                .as_ref()
                .and_then(|o| serde_json::from_value::<SecretShowCardView>(o.clone()).ok())
        })
        .or_else(|| {
            output.as_ref().and_then(|o| {
                o.get("card")
                    .and_then(|c| serde_json::from_value::<SecretShowCardView>(c.clone()).ok())
            })
        });

    let card_id = inline_card
        .as_ref()
        .map(|c| c.id.clone())
        .or_else(|| {
            meta.get("card_id")
                .or_else(|| meta.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            output.as_ref().and_then(|o| {
                if let Some(id) = o
                    .get("card_id")
                    .or_else(|| o.get("id"))
                    .and_then(Value::as_str)
                {
                    return Some(id.to_owned());
                }
                if let Some(raw) = o.as_str() {
                    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
                        if let Some(id) = parsed
                            .get("card_id")
                            .or_else(|| parsed.get("id"))
                            .and_then(Value::as_str)
                        {
                            return Some(id.to_owned());
                        }
                    }
                    // Plain receipt format: `secret_show_card:<uuid>` or `card_id=<uuid>`
                    for line in raw.lines() {
                        if let Some(rest) = line.trim().strip_prefix("card_id:") {
                            return Some(rest.trim().to_owned());
                        }
                        if let Some(rest) = line.trim().strip_prefix("card_id=") {
                            return Some(rest.trim().to_owned());
                        }
                    }
                }
                None
            })
        });

    let name = inline_card
        .as_ref()
        .map(|c| c.title.clone())
        .or_else(|| {
            input
                .get("name")
                .or_else(|| input.get("secret"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Secret".to_owned());

    let reason = inline_card
        .as_ref()
        .map(|c| c.reason.clone())
        .or_else(|| input.get("reason").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();

    let error = output.as_ref().and_then(|o| {
        o.get("error")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });

    SecretShowReceipt {
        card_id,
        inline_card,
        name,
        reason,
        error,
    }
}

// ---------------------------------------------------------------------------
// Ephemeral revealed-plaintext memory store (auto-expires, never persisted)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RevealedField {
    value: String,
    hide_at_ms: u64,
    totp: Option<(SecretShowTotp, u64)>,
}

#[derive(Clone, Debug, Default)]
struct SecretShowUiState {
    card: Option<SecretShowCardView>,
    loading: bool,
    error: Option<String>,
    revealed: BTreeMap<String, RevealedField>,
    copied_until: BTreeMap<String, (u64, u64)>,
    busy_field: Option<String>,
}

thread_local! {
    static SECRET_SHOW_UI: RefCell<BTreeMap<String, SecretShowUiState>> =
        const { RefCell::new(BTreeMap::new()) };
}

fn read_show_ui(key: &str, now: u64) -> SecretShowUiState {
    SECRET_SHOW_UI.with(|m| {
        let mut map = m.borrow_mut();
        let Some(st) = map.get_mut(key) else {
            return SecretShowUiState::default();
        };
        // Auto-re-mask any field past its `hide_at_ms`, and wipe all fields if card expired.
        let card_expired = st
            .card
            .as_ref()
            .is_some_and(|c| c.expired || now >= c.expires_ms);
        if card_expired {
            st.revealed.clear();
        } else {
            st.revealed.retain(|_, rf| now < rf.hide_at_ms);
        }
        st.copied_until.retain(|_, (until, _)| now < *until);
        st.clone()
    })
}

fn update_show_ui(key: &str, f: impl FnOnce(&mut SecretShowUiState)) {
    SECRET_SHOW_UI.with(|m| {
        let mut map = m.borrow_mut();
        let entry = map.entry(key.to_owned()).or_default();
        f(entry);
    });
}

/// Prefetches a `SecretShowCardView` when a `secret_show` tool call finishes.
pub fn prefetch_show_card(s: &mut State, card_id: String) {
    if card_id.is_empty() || s.conn != crate::rpc::ConnState::Open {
        return;
    }
    let already = SECRET_SHOW_UI.with(|m| {
        m.borrow()
            .get(&card_id)
            .is_some_and(|st| st.loading || st.card.is_some())
    });
    if already {
        return;
    }
    update_show_ui(&card_id, |st| {
        st.loading = true;
        st.error = None;
    });
    let cid = card_id.clone();
    s.rpc
        .call::<methods::SecretShowCard>((card_id,), move |_s, res, tx| {
            update_show_ui(&cid, |st| {
                st.loading = false;
                match res {
                    Ok(Some(card)) => {
                        st.card = Some(card);
                        st.error = None;
                    }
                    Ok(None) => {
                        st.error = Some("Secret card expired or unavailable.".to_owned());
                    }
                    Err(err) => {
                        st.error = Some(err.message);
                    }
                }
            });
            tx.instant();
        });
}

/// Returns `true` while any mounted `SecretShowCard` has an active expiry, reveal, or copy countdown.
pub fn has_active_show_countdown(now: u64) -> bool {
    SECRET_SHOW_UI.with(|m| {
        m.borrow().values().any(|st| {
            let active_card = st
                .card
                .as_ref()
                .is_some_and(|c| !c.expired && now < c.expires_ms);
            let active_reveal = st.revealed.values().any(|rf| now < rf.hide_at_ms);
            let active_copy = st.copied_until.values().any(|(until, _)| now < *until);
            active_card || active_reveal || active_copy
        })
    })
}

fn source_accent(t: &Tok, kind: SecretSourceKind) -> (Color, &'static str) {
    match kind {
        SecretSourceKind::Vault => (t.project_plum, "Vault"),
        SecretSourceKind::Bw => (t.project_lapis, "Bitwarden"),
        SecretSourceKind::Aws => (t.share_amber, "AWS"),
        SecretSourceKind::External => (t.fg_secondary, "External"),
    }
}

/// Circular TOTP countdown ring drawn with Rune `canvas(Shape)` (`TotpRing`).
fn render_totp_ring(remaining_secs: u32, period_secs: u32, color: Color, track: Color) -> El {
    let period = period_secs.max(1) as f32;
    let frac = (remaining_secs as f32 / period).clamp(0.0, 1.0);
    let r = 8.0_f32;
    let cx_pt = 11.0_f32;
    let cy_pt = 11.0_f32;

    let mut shape = Shape::new().view_box(22.0, 22.0).stroke_svg(
        "M3 11 a8 8 0 1 0 16 0 a8 8 0 1 0 -16 0 Z",
        2.0,
        LineCap::Round,
        track,
    );

    if frac > 0.01 {
        if frac >= 0.995 {
            shape = shape.stroke_svg(
                "M3 11 a8 8 0 1 0 16 0 a8 8 0 1 0 -16 0 Z",
                2.0,
                LineCap::Round,
                color,
            );
        } else {
            let angle = frac * TAU;
            let end_x = cx_pt + r * angle.sin();
            let end_y = cy_pt - r * angle.cos();
            let large_arc = if frac > 0.5 { 1 } else { 0 };
            let d = format!(
                "M{cx_pt:.2} {:.2} A{r:.2} {r:.2} 0 {large_arc} 1 {end_x:.2} {end_y:.2}",
                cy_pt - r
            );
            shape = shape.stroke_svg(&d, 2.0, LineCap::Round, color);
        }
    }

    canvas(shape).size(22.0, 22.0).shrink_by(0.0).a11y_hidden()
}

fn fetch_show_card(s: &mut State, tx: &mut Tx, store_key: String, card_id: String) {
    update_show_ui(&store_key, |u| {
        u.loading = true;
        u.error = None;
    });
    tx.instant();

    let sk = store_key.clone();
    s.rpc
        .call::<methods::SecretShowCard>((card_id,), move |_s, res, tx| {
            update_show_ui(&sk, |u| {
                u.loading = false;
                match res {
                    Ok(Some(card)) => {
                        u.card = Some(card);
                        u.error = None;
                    }
                    Ok(None) => {
                        u.error = Some("This secret view has expired or is unavailable.".to_owned());
                    }
                    Err(err) => {
                        u.error = Some(err.message);
                    }
                }
            });
            tx.instant();
        });
}

fn trigger_reveal(
    s: &mut State,
    tx: &mut Tx,
    store_key: String,
    card_id: String,
    field_key: String,
    purpose: SecretShowPurpose,
    reveal_timeout_secs: u64,
    clipboard_clear_secs: u64,
) {
    update_show_ui(&store_key, |u| {
        u.busy_field = Some(field_key.clone());
        u.error = None;
    });
    tx.instant();

    let sk = store_key.clone();
    let fk = field_key.clone();
    s.rpc.call::<methods::SecretShowReveal>(
        (card_id, Some(field_key), purpose),
        move |_s, res, tx| {
            let now = now_ms();
            match res {
                Ok(payload) => {
                    if purpose == SecretShowPurpose::Copy {
                        let clear = clipboard_clear_secs.max(1);
                        let _ = tx.copy_secret(payload.value, Duration::from_secs(clear));
                        update_show_ui(&sk, |u| {
                            u.busy_field = None;
                            u.copied_until.insert(fk, (now + 3_000, clear));
                        });
                        tx.wake_at_unix((now + 3_100) as i64);
                    } else {
                        let timeout_ms = reveal_timeout_secs.max(5) * 1000;
                        let hide_at = now + timeout_ms;
                        let totp_meta = payload.totp.map(|t| (t, now));
                        update_show_ui(&sk, |u| {
                            u.busy_field = None;
                            u.revealed.insert(
                                fk,
                                RevealedField {
                                    value: payload.value,
                                    hide_at_ms: hide_at,
                                    totp: totp_meta,
                                },
                            );
                        });
                        tx.wake_at_unix(hide_at as i64);
                    }
                }
                Err(err) => {
                    update_show_ui(&sk, |u| {
                        u.busy_field = None;
                        u.error = Some(err.message);
                    });
                }
            }
            tx.instant();
        },
    );
}

// ---------------------------------------------------------------------------
// Frozen seam 2: `view_show` (`SecretShowCard`)
// ---------------------------------------------------------------------------

/// Frozen seam: render a `SecretShowCard` for a `secret_show` tool entry.
pub fn view_show(_s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let now = now_ms();
    let receipt = parse_secret_show_receipt(entry);
    let store_key = receipt
        .card_id
        .clone()
        .unwrap_or_else(|| format!("entry:{}", entry.id));
    let card_key = format!("secret-show:{store_key}");
    let ui = read_show_ui(&store_key, now);

    // 1. Running tool state.
    if let EntryKind::Tool {
        status: ToolStatus::Running,
        ..
    } = &entry.kind
    {
        return row()
            .key(card_key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.5))
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_default)
            .child(
                icons::loader_2(14.0, t.fg_accent)
                    .looping(LoopSpec::rotation(1.0).essential(true))
                    .shrink_by(0.0),
            )
            .child(
                text(format!("Preparing secret card for {}…", receipt.name))
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );
    }

    // 2. Error tool state.
    if let EntryKind::Tool {
        status: ToolStatus::Error,
        ..
    } = &entry.kind
    {
        let err_txt = receipt
            .error
            .unwrap_or_else(|| "Could not show secret.".to_owned());
        return row()
            .key(card_key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.5))
            .radius(radius::MD)
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border.alpha(0.45))
            .child(icons::alert_circle(14.0, t.status_danger_fg).shrink_by(0.0))
            .child(
                text(err_txt)
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .min_w(0.0)
                    .grow(1.0)
                    .wrap(),
            );
    }

    // Resolve card view from local cache or inline receipt.
    let card_opt = ui.card.clone().or(receipt.inline_card.clone());

    let Some(card_view) = card_opt else {
        // Card metadata not yet hydrated: offer one-press Load button (calls `SecretShowCard`).
        let mut prompt_row = row()
            .key(card_key.clone())
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(sp(3.0))
            .py(sp(2.5))
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_default)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .min_w(0.0)
                    .grow(1.0)
                    .child(if ui.loading {
                        icons::loader_2(14.0, t.fg_accent)
                            .looping(LoopSpec::rotation(1.0).essential(true))
                            .shrink_by(0.0)
                    } else {
                        icons::key_round(14.0, t.project_plum).shrink_by(0.0)
                    })
                    .child(
                        col()
                            .min_w(0.0)
                            .grow(1.0)
                            .gap(2.0)
                            .child(
                                text(receipt.name.clone())
                                    .font(text_xs_mono(weight::SEMIBOLD))
                                    .color(t.fg_primary)
                                    .truncate_fade(),
                            )
                            .child(
                                text(if let Some(ref e) = ui.error {
                                    e.clone()
                                } else if !receipt.reason.is_empty() {
                                    receipt.reason.clone()
                                } else {
                                    "Click to load secret view".to_owned()
                                })
                                .font(text_px(11.0, 15.0, weight::NORMAL))
                                .color(if ui.error.is_some() {
                                    t.status_danger_fg
                                } else {
                                    t.fg_secondary
                                })
                                .w_full()
                                .wrap(),
                            ),
                    ),
            );

        if let Some(cid) = receipt.card_id {
            let sk = store_key.clone();
            prompt_row = prompt_row.child(
                button_with(
                    cx,
                    if ui.loading { "Loading…" } else { "Load secret" },
                    ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Sm)
                        .key(format!("{card_key}/load"))
                        .disabled(ui.loading || ctx.read_only),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    fetch_show_card(s, tx, sk.clone(), cid.clone());
                }),
            );
        }
        return prompt_row;
    };

    // 3. Expired card state.
    let expired = card_view.expired || now >= card_view.expires_ms;
    let (accent, source_name) = source_accent(t, card_view.source_kind);

    if expired {
        return col()
            .key(card_key)
            .w_full()
            .min_w(0.0)
            .px(sp(3.5))
            .py(sp(2.5))
            .gap(4.0)
            .radius(radius::MD)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(icons::clock(13.0, t.fg_tertiary).shrink_by(0.0))
                    .child(
                        text(format!("{} · Expired", card_view.title))
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .min_w(0.0)
                            .grow(1.0)
                            .truncate_fade(),
                    ),
            )
            .child(
                text("This secret view has expired. Ask the agent to show it again if needed.")
                    .font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .w_full()
                    .wrap(),
            );
    }

    // 4. Active secret show card.
    let source_icon = match card_view.source_kind {
        SecretSourceKind::Vault => icons::lock(14.0, accent),
        SecretSourceKind::Bw => icons::shield(14.0, accent),
        SecretSourceKind::Aws => icons::cloud(14.0, accent),
        SecretSourceKind::External => icons::key_round(14.0, accent),
    };
    let badge_text = if card_view.source_badge.trim().is_empty() {
        source_name.to_owned()
    } else {
        card_view.source_badge.clone()
    };

    let mut header_left = row()
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .min_w(0.0)
        .grow(1.0)
        .child(source_icon.shrink_by(0.0))
        .child(
            text(card_view.title.clone())
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_primary),
        )
        .child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(accent.alpha(0.14))
                .border(1.0, accent.alpha(0.35))
                .child(
                    text(badge_text)
                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                        .color(accent),
                ),
        );

    if !card_view.subtitle.trim().is_empty() {
        header_left = header_left.child(
            text(card_view.subtitle.clone())
                .font(text_px(10.5, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    if card_view.approved_by_you {
        header_left = header_left.child(
            el()
                .px(6.0)
                .py(1.0)
                .radius(radius::FULL)
                .fill(t.status_success_bg)
                .child(
                    text("Approved")
                        .font(text_px(10.0, 14.0, weight::MEDIUM))
                        .color(t.status_success_fg),
                ),
        );
    }

    let rem_ms = card_view.expires_ms.saturating_sub(now);
    let total_ms = card_view
        .expires_ms
        .saturating_sub(card_view.created_ms)
        .max(1);
    let rem_frac = (rem_ms as f32 / total_ms as f32).clamp(0.0, 1.0);

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, accent.alpha(0.5))
        .clip_rounded(radius::MD)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(sp(3.5))
                .py(sp(2.5))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(header_left)
                .child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .shrink_by(0.0)
                        .child(icons::clock(11.0, t.fg_tertiary))
                        .child(
                            text(format_countdown(rem_ms))
                                .font(text_xs_mono(weight::MEDIUM))
                                .color(t.fg_secondary),
                        ),
                ),
        );

    // Body: reason + field rows.
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(sp(3.5))
        .py(sp(2.5))
        .gap(8.0);

    if !card_view.reason.trim().is_empty() {
        body = body.child(
            el()
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_page.alpha(0.55))
                .border(1.0, t.border_subtle)
                .child(
                    text(card_view.reason.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    for field in &card_view.fields {
        body = body.child(render_show_field_row(
            cx,
            &card_key,
            &store_key,
            &card_view,
            field,
            &ui,
            now,
            ctx.read_only,
        ));
    }

    if let Some(ref err_msg) = ui.error {
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .child(icons::alert_circle(13.0, t.status_danger_fg).shrink_by(0.0))
                .child(
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .min_w(0.0)
                        .grow(1.0)
                        .wrap(),
                ),
        );
    }

    card = card.child(body);

    // Card expiry progress bar footer.
    let bar_w = (ctx.pane_width - 56.0).clamp(140.0, 480.0);
    card.child(
        col()
            .w_full()
            .min_w(0.0)
            .px(sp(3.5))
            .py(6.0)
            .gap(4.0)
            .fill(t.bg_page.alpha(0.35))
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                el()
                    .w(bar_w)
                    .h(3.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .clip_rounded(radius::FULL)
                    .child(
                        el()
                            .w(bar_w * rem_frac)
                            .h(3.0)
                            .radius(radius::FULL)
                            .fill(accent),
                    ),
            )
            .child(
                text(format!(
                    "Auto-re-masks after {}s · Clipboard clears after {}s",
                    card_view.reveal_timeout_secs, card_view.clipboard_clear_secs
                ))
                .font(text_px(10.5, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_show_field_row(
    cx: &Cx<State>,
    card_key: &str,
    store_key: &str,
    card: &SecretShowCardView,
    field: &SecretShowFieldView,
    ui: &SecretShowUiState,
    now: u64,
    read_only: bool,
) -> El {
    let t = tok(cx);
    let fkey = format!("{card_key}/field/{}", field.key);
    let revealed = ui.revealed.get(&field.key);
    let copied = ui.copied_until.get(&field.key).copied();
    let is_busy = ui.busy_field.as_deref() == Some(field.key.as_str());
    let is_totp = field.kind == SecretShowFieldKind::Totp;

    let display_val = match revealed {
        Some(rf) => {
            if is_totp {
                format_totp_code(&rf.value)
            } else {
                rf.value.clone()
            }
        }
        None => {
            if is_totp {
                MASK_TOTP.to_owned()
            } else {
                MASK_FIXED.to_owned()
            }
        }
    };

    let mut value_row = row().items_center().gap(8.0).min_w(0.0).child(
        text(display_val)
            .font(text_xs_mono(if revealed.is_some() {
                weight::SEMIBOLD
            } else {
                weight::NORMAL
            }))
            .color(if revealed.is_some() {
                t.fg_primary
            } else {
                t.fg_tertiary
            })
            .min_w(0.0)
            .wrap_anywhere(),
    );

    // TOTP countdown ring when revealed.
    if let Some(rf) = revealed {
        if let Some((ref totp, fetched_at)) = rf.totp {
            let elapsed_secs = (now.saturating_sub(fetched_at) / 1000) as u32;
            let rem_secs = totp.remaining_secs.saturating_sub(elapsed_secs);
            let ring_color = if is_totp_urgent(rem_secs) {
                t.status_danger_fg
            } else {
                t.fg_accent
            };
            value_row = value_row
                .child(render_totp_ring(rem_secs, totp.period_secs, ring_color, t.bg_layer_2))
                .child(
                    text(format!("{rem_secs}s"))
                        .font(text_px(10.5, 14.0, weight::MEDIUM))
                        .color(ring_color),
                );
        } else {
            let rem_s = rf.hide_at_ms.saturating_sub(now).div_ceil(1000);
            value_row = value_row.child(
                text(format!("({rem_s}s)"))
                    .font(text_px(10.5, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
    }

    let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

    // Reveal / Hide button
    if card.allow_reveal {
        if revealed.is_some() {
            let sk_hide = store_key.to_owned();
            let fk_hide = field.key.clone();
            actions = actions.child(
                button_with(
                    cx,
                    row()
                        .items_center()
                        .gap(4.0)
                        .child(icons::eye_off(12.0, t.fg_secondary))
                        .child(
                            text("Hide")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary),
                        ),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("{fkey}/hide")),
                )
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    update_show_ui(&sk_hide, |u| {
                        u.revealed.remove(&fk_hide);
                    });
                    tx.instant();
                }),
            );
        } else {
            let sk_rev = store_key.to_owned();
            let cid_rev = card.id.clone();
            let fk_rev = field.key.clone();
            let purpose = if is_totp {
                SecretShowPurpose::Totp
            } else {
                SecretShowPurpose::Reveal
            };
            let rev_secs = card.reveal_timeout_secs;
            let clr_secs = card.clipboard_clear_secs;
            actions = actions.child(
                button_with(
                    cx,
                    row()
                        .items_center()
                        .gap(4.0)
                        .child(if is_busy {
                            icons::loader_2(12.0, t.fg_accent)
                                .looping(LoopSpec::rotation(1.0).essential(true))
                        } else {
                            icons::eye(12.0, t.fg_secondary)
                        })
                        .child(
                            text("Reveal")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary),
                        ),
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key(format!("{fkey}/reveal"))
                        .disabled(read_only || is_busy),
                )
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    trigger_reveal(
                        s,
                        tx,
                        sk_rev.clone(),
                        cid_rev.clone(),
                        fk_rev.clone(),
                        purpose,
                        rev_secs,
                        clr_secs,
                    );
                }),
            );
        }
    }

    // Copy button
    let sk_cp = store_key.to_owned();
    let cid_cp = card.id.clone();
    let fk_cp = field.key.clone();
    let rev_secs_cp = card.reveal_timeout_secs;
    let clr_secs_cp = card.clipboard_clear_secs;
    let copy_label = match copied {
        Some((_, clear_s)) => format!("Copied ({clear_s}s)"),
        None => "Copy".to_owned(),
    };
    actions = actions.child(
        button_with(
            cx,
            row()
                .items_center()
                .gap(4.0)
                .child(if copied.is_some() {
                    icons::check(12.0, t.status_success_fg)
                } else {
                    icons::copy(12.0, t.fg_secondary)
                })
                .child(
                    text(copy_label)
                        .font(text_xs(weight::NORMAL))
                        .color(if copied.is_some() {
                            t.status_success_fg
                        } else {
                            t.fg_secondary
                        }),
                ),
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{fkey}/copy"))
                .disabled(read_only || is_busy),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            trigger_reveal(
                s,
                tx,
                sk_cp.clone(),
                cid_cp.clone(),
                fk_cp.clone(),
                SecretShowPurpose::Copy,
                rev_secs_cp,
                clr_secs_cp,
            );
        }),
    );

    row()
        .key(fkey)
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .flex_wrap()
        .px(10.0)
        .py(7.0)
        .radius(radius::SM)
        .fill(t.bg_page.alpha(0.55))
        .border(1.0, t.border_subtle)
        .child(
            col()
                .min_w(0.0)
                .grow(1.0)
                .gap(2.0)
                .child(
                    text(field.label.clone())
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(value_row),
        )
        .child(actions)
}
