//! Password input (masked with eye reveal toggle), strength estimator/meter, and master
//! password add/change form.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/ui/password-input.tsx`
//! - `crates/desktop/ui/src/components/vault/strength.ts`
//! - `crates/desktop/ui/src/components/vault/PasswordForm.tsx`
//!
//! Owned by lane `secrets-vault-conn`.

use rune::{Align, Color, Cursor, Cx, El, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::rpc::RpcError;
use crate::status::store::push_notice;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{sp, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::input::{InputProps, input_with};
use crate::wire::methods;

use super::add_connection::PasswordFormMode;

/// Minimum master password length (matches `strength.ts` `MIN_PASSWORD`).
pub const MIN_PASSWORD: usize = 12;

/// Master password strength evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strength {
    /// 0 (too short) ..= 4 (strong).
    pub score: u8,
    pub label: &'static str,
    pub hint: &'static str,
}

const WORDS: &[&str] = &[
    "password",
    "passphrase",
    "letmein",
    "welcome",
    "admin",
    "qwerty",
    "abc123",
    "iloveyou",
    "monkey",
    "dragon",
    "sunshine",
    "princess",
    "football",
    "baseball",
    "master",
    "shadow",
    "superman",
    "trustno1",
    "123456",
    "theuth",
    "secret",
    "vault",
];

const ROWS: &[&str] = &[
    "qwertyuiop",
    "asdfghjkl",
    "zxcvbnm",
    "1234567890",
    "abcdefghijklmnopqrstuvwxyz",
];

fn map_leet(c: char) -> char {
    match c {
        '0' => 'o',
        '1' | '!' => 'i',
        '3' => 'e',
        '4' | '@' => 'a',
        '5' | '$' => 's',
        '7' => 't',
        other => other,
    }
}

fn period(chars: &[char]) -> usize {
    let len = chars.len();
    for p in 1..=(len / 2) {
        let mut ok = true;
        for i in p..len {
            if chars[i] != chars[i % p] {
                ok = false;
                break;
            }
        }
        if ok {
            return p;
        }
    }
    len
}

fn char_pool(s: &str) -> u32 {
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_sym = false;
    let mut has_non_ascii = false;
    for c in s.chars() {
        if c.is_ascii_lowercase() {
            has_lower = true;
        } else if c.is_ascii_uppercase() {
            has_upper = true;
        } else if c.is_ascii_digit() {
            has_digit = true;
        } else if c.is_ascii() {
            has_sym = true;
        } else {
            has_non_ascii = true;
        }
    }
    let mut n = 0u32;
    if has_lower {
        n += 26;
    }
    if has_upper {
        n += 26;
    }
    if has_digit {
        n += 10;
    }
    if has_sym {
        n += 32;
    }
    if has_non_ascii {
        n += 64;
    }
    n
}

fn is_step(a: char, b: char) -> bool {
    let ca = a as i32;
    let cb = b as i32;
    if (ca - cb).abs() <= 1 {
        return true;
    }
    let la = a.to_ascii_lowercase();
    let lb = b.to_ascii_lowercase();
    for r in ROWS {
        if let (Some(ia), Some(ib)) = (r.find(la), r.find(lb)) {
            if (ia as isize - ib as isize).abs() == 1 {
                return true;
            }
        }
    }
    false
}

/// Evaluate password strength using the exact `strength.ts` algorithm.
pub fn strength(pw: &str) -> Strength {
    let chars: Vec<char> = pw.chars().collect();
    let len = chars.len();
    if len < MIN_PASSWORD {
        return Strength {
            score: 0,
            label: "Too short",
            hint: "At least 12 characters",
        };
    }

    let mut eff = 0usize;
    for i in 0..len {
        if i == 0 || !is_step(chars[i - 1], chars[i]) {
            eff += 1;
        }
    }
    let eff = eff.min(period(&chars));

    let norm: String = chars
        .iter()
        .map(|&c| map_leet(c.to_ascii_lowercase()))
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let eff = if WORDS.iter().any(|w| norm.contains(w)) {
        eff.saturating_sub(5)
    } else {
        eff
    };

    let pool = char_pool(pw);
    let bits = if pool > 0 {
        (eff as f64) * (pool as f64).log2()
    } else {
        0.0
    };

    if bits >= 75.0 && len >= 16 {
        Strength {
            score: 4,
            label: "Strong",
            hint: "",
        }
    } else if bits >= 55.0 {
        Strength {
            score: 3,
            label: "Good",
            hint: "",
        }
    } else if bits >= 38.0 {
        Strength {
            score: 2,
            label: "Fair",
            hint: "Longer or less predictable",
        }
    } else {
        Strength {
            score: 1,
            label: "Weak",
            hint: "Avoid common words or runs",
        }
    }
}

/// Secure password input with a trailing eye / eye-off visibility toggle.
///
/// Always passes `InputProps::secure(true)` so Rune keeps zeroized secret buffers;
/// toggling the eye button calls `TextEdit::set_revealed(!is_revealed())` and keeps
/// focus on the text field.
#[allow(clippy::too_many_arguments)]
pub fn password_input(
    cx: &Cx<State>,
    key: impl Into<String>,
    edit: &TextEdit,
    placeholder: impl Into<String>,
    disabled: bool,
    invalid: bool,
    autofocus: bool,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + Clone + 'static,
    on_submit: Option<impl Fn(&mut State, &mut Tx) + 'static>,
    on_change: Option<impl Fn(&mut State, &mut Tx) + 'static>,
) -> El {
    let t = tok(cx);
    let input_key = key.into();
    let toggle_key = format!("{input_key}/toggle");
    let shown = edit.is_revealed();

    let props = InputProps::default()
        .placeholder(placeholder)
        .secure(true)
        .disabled(disabled)
        .invalid(invalid)
        .autofocus(autofocus);

    let mut field = input_with(cx, input_key.clone(), edit, props)
        .pr(36.0)
        .on_edit(on_edit.clone());

    if let Some(submit_cb) = on_submit {
        field = field.on_submit(submit_cb);
    }
    if let Some(change_cb) = on_change {
        field = field.on_input_change(change_cb);
    }

    let eye_icon = if shown {
        icons::eye_off(16.0, t.muted_foreground)
    } else {
        icons::eye(16.0, t.muted_foreground)
    };
    let toggle_label = if shown {
        "Hide password"
    } else {
        "Show password"
    };

    let focus_target = input_key.clone();
    let mut toggle = el()
        .key(toggle_key)
        .role("button")
        .label(toggle_label)
        .pin(None, Some(0.0), Some(0.0), Some(0.0))
        .w(36.0)
        .center()
        .radius(t.radius_sm)
        .unselectable();

    if disabled {
        toggle = toggle.disabled(true).cursor(Cursor::NotAllowed).dim(0.4);
    } else {
        toggle = toggle
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.accent.alpha(0.35))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let ed = on_edit(s);
                let next = !ed.is_revealed();
                ed.set_revealed(next);
                tx.focus(focus_target.as_str(), false);
            });
    }
    toggle = toggle.child(eye_icon);

    el().w_full().min_w(0.0).child(field).child(toggle)
}

/// 4-bar password strength meter matching `StrengthMeter` in `PasswordForm.tsx`.
pub fn strength_meter(cx: &Cx<State>, value: &str) -> El {
    let t = tok(cx);
    if value.is_empty() {
        return el().h(0.0);
    }
    let st = strength(value);
    let active_color: Color = if st.score <= 1 {
        t.danger
    } else if st.score == 2 {
        t.warning
    } else {
        t.success
    };

    let mut bars = row().w_full().gap(4.0);
    for i in 1..=4u8 {
        let fill = if st.score >= i {
            active_color
        } else {
            t.border_subtle
        };
        bars = bars.child(el().h(4.0).grow(1.0).radius(9999.0).fill(fill));
    }

    let caption = if st.hint.is_empty() {
        st.label.to_owned()
    } else {
        format!("{} · {}", st.label, st.hint)
    };
    let caption_color = if st.score <= 1 {
        t.danger
    } else {
        t.fg_tertiary
    };

    col()
        .w_full()
        .gap(4.0)
        .child(bars)
        .child(text(caption).font(text_xs(weight::NORMAL)).color(caption_color).w_full().wrap())
}

/// Frozen seam signature: renders the vault master password form (`confirm == true` -> add/setup
/// mode with new + confirm + strength bar; `confirm == false` -> change mode with current + new +
/// confirm + strength bar).
pub fn view(s: &State, cx: &mut Cx<State>, confirm: bool) -> El {
    let mode = if confirm {
        PasswordFormMode::Add
    } else {
        PasswordFormMode::Change
    };
    let name = s
        .viewers
        .secrets
        .vault_status
        .as_ref()
        .and_then(|v| v.name.as_deref())
        .unwrap_or("this machine");
    view_for_machine(s, cx, None, name, mode, false)
}

/// Full `PasswordForm` supporting local or remote peer engine, `'add'` or `'change'` mode, and
/// optional Cancel button.
pub fn view_for_machine(
    s: &State,
    cx: &mut Cx<State>,
    engine: Option<&str>,
    machine_name: &str,
    mode: PasswordFormMode,
    show_cancel: bool,
) -> El {
    let t = tok(cx);
    let pf = &s.viewers.secrets.add_conn.ui.password_form;
    let engine_owned = engine.map(str::to_owned);
    let key_prefix = format!(
        "secrets/pw-form/{}/{}",
        engine.unwrap_or("local"),
        match mode {
            PasswordFormMode::Add => "add",
            PasswordFormMode::Change => "change",
        }
    );

    let pw_len = pf.pw_edit.text.chars().count();
    let too_short = !pf.pw_edit.text.is_empty() && pw_len < MIN_PASSWORD;
    let mismatch = !pf.confirm_edit.text.is_empty() && pf.pw_edit.text != pf.confirm_edit.text;
    let can_submit = !pf.busy
        && pw_len >= MIN_PASSWORD
        && pf.pw_edit.text == pf.confirm_edit.text
        && (mode == PasswordFormMode::Add || !pf.current_edit.text.is_empty());

    let submit_engine = engine_owned.clone();
    let do_submit = move |s: &mut State, tx: &mut Tx| {
        submit_password_form(s, submit_engine.clone(), mode, tx);
    };

    let mut form = col().key(key_prefix.clone()).w_full().gap(sp(3.0));

    if mode == PasswordFormMode::Change {
        let on_sub = do_submit.clone();
        form = form.child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Current password")
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .child(password_input(
                    cx,
                    format!("{key_prefix}/current"),
                    &pf.current_edit,
                    "Current master password",
                    pf.busy,
                    false,
                    true,
                    |s: &mut State| &mut s.viewers.secrets.add_conn.ui.password_form.current_edit,
                    Some(on_sub),
                    Some(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.add_conn.ui.password_form.error = None;
                    }),
                )),
        );
    }

    let new_label = if mode == PasswordFormMode::Change {
        "New password"
    } else {
        "Master password"
    };
    let on_sub_new = do_submit.clone();
    form = form.child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                text(new_label)
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(password_input(
                cx,
                format!("{key_prefix}/new"),
                &pf.pw_edit,
                "At least 12 characters",
                pf.busy,
                too_short,
                mode == PasswordFormMode::Add,
                |s: &mut State| &mut s.viewers.secrets.add_conn.ui.password_form.pw_edit,
                Some(on_sub_new),
                Some(|s: &mut State, _tx: &mut Tx| {
                    s.viewers.secrets.add_conn.ui.password_form.error = None;
                }),
            ))
            .child(strength_meter(cx, &pf.pw_edit.text)),
    );

    let on_sub_confirm = do_submit.clone();
    let mut confirm_col = col()
        .w_full()
        .gap(4.0)
        .child(
            text("Confirm")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        )
        .child(password_input(
            cx,
            format!("{key_prefix}/confirm"),
            &pf.confirm_edit,
            "Type it again",
            pf.busy,
            mismatch,
            false,
            |s: &mut State| &mut s.viewers.secrets.add_conn.ui.password_form.confirm_edit,
            Some(on_sub_confirm),
            Some(|s: &mut State, _tx: &mut Tx| {
                s.viewers.secrets.add_conn.ui.password_form.error = None;
            }),
        ));

    if mismatch {
        confirm_col = confirm_col.child(
            text("Passwords do not match")
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }
    form = form.child(confirm_col);

    form = form.child(
        text(format!(
            "Stored only as a hash on {machine_name}. There is no recovery if it is forgotten."
        ))
        .font(text_xs(weight::NORMAL))
        .color(t.fg_tertiary)
        .w_full()
        .wrap(),
    );

    if let Some(err) = &pf.error {
        form = form.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    let btn_label = if pf.busy {
        "Saving…"
    } else if mode == PasswordFormMode::Change {
        "Change password"
    } else {
        "Set password"
    };

    let mut actions = row().w_full().items_center().gap(sp(2.0)).pt(sp(1.0));
    let submit_btn = button_with(
        cx,
        btn_label,
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
            .key(format!("{key_prefix}/submit"))
            .disabled(!can_submit),
    )
    .on_press(do_submit);
    actions = actions.child(submit_btn);

    if show_cancel {
        let cancel_engine = engine_owned;
        let cancel_btn = button_with(
            cx,
            "Cancel",
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                .key(format!("{key_prefix}/cancel"))
                .disabled(pf.busy),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            clear_password_form(s);
            if let Some(ref eng) = cancel_engine {
                if let Some(slot) = s
                    .viewers
                    .secrets
                    .add_conn
                    .ui
                    .remote_vault_statuses
                    .get_mut(eng)
                {
                    slot.pw_open = false;
                }
            } else {
                s.viewers.secrets.add_conn.ui.local_pw_open = false;
            }
        });
        actions = actions.child(cancel_btn);
    }

    form.child(actions)
}

/// Zeroize and clear all password form inputs and error state.
pub fn clear_password_form(s: &mut State) {
    let pf = &mut s.viewers.secrets.add_conn.ui.password_form;
    pf.current_edit.clear();
    pf.current_edit.set_revealed(false);
    pf.pw_edit.clear();
    pf.pw_edit.set_revealed(false);
    pf.confirm_edit.clear();
    pf.confirm_edit.set_revealed(false);
    pf.error = None;
    pf.busy = false;
}

fn submit_password_form(
    s: &mut State,
    engine: Option<String>,
    mode: PasswordFormMode,
    tx: &mut Tx,
) {
    let (current, pw, confirm, busy) = {
        let pf = &s.viewers.secrets.add_conn.ui.password_form;
        (
            pf.current_edit.text.clone(),
            pf.pw_edit.text.clone(),
            pf.confirm_edit.text.clone(),
            pf.busy,
        )
    };
    if busy {
        return;
    }
    if pw.chars().count() < MIN_PASSWORD {
        s.viewers.secrets.add_conn.ui.password_form.error =
            Some(format!("At least {MIN_PASSWORD} characters"));
        return;
    }
    if pw != confirm {
        s.viewers.secrets.add_conn.ui.password_form.error =
            Some("Passwords do not match".to_owned());
        return;
    }
    if mode == PasswordFormMode::Change && current.is_empty() {
        s.viewers.secrets.add_conn.ui.password_form.error =
            Some("Enter the current password".to_owned());
        return;
    }

    s.viewers.secrets.add_conn.ui.password_form.busy = true;
    s.viewers.secrets.add_conn.ui.password_form.error = None;

    let engine_cb = engine.clone();
    let on_result = move |s: &mut State,
                          res: Result<crate::wire::types::VaultStatus, RpcError>,
                          tx: &mut Tx| {
        let pf = &mut s.viewers.secrets.add_conn.ui.password_form;
        pf.busy = false;
        pf.current_edit.clear();
        pf.current_edit.set_revealed(false);
        pf.pw_edit.clear();
        pf.pw_edit.set_revealed(false);
        pf.confirm_edit.clear();
        pf.confirm_edit.set_revealed(false);

        match res {
            Ok(status) => {
                pf.error = None;
                if let Some(ref eng) = engine_cb {
                    let slot = s
                        .viewers
                        .secrets
                        .add_conn
                        .ui
                        .remote_vault_statuses
                        .entry(eng.clone())
                        .or_default();
                    slot.status = Some(status);
                    slot.error = None;
                    slot.pw_open = false;
                } else {
                    s.viewers.secrets.vault_status = Some(status);
                    s.viewers.secrets.add_conn.ui.local_pw_open = false;
                }
                let msg = if mode == PasswordFormMode::Change {
                    "Password changed"
                } else {
                    "Password set"
                };
                push_notice(
                    s,
                    NoticeItem {
                        id: String::new(),
                        kind: NoticeKind::Done,
                        text: msg.to_owned(),
                        detail: None,
                        created_ms: 0,
                        expires_ms: None,
                        action_label: None,
                        cancel_label: None,
                    },
                );
                tx.instant();
            }
            Err(err) => {
                let msg = if super::unseal::is_wrong_password(&err) {
                    "Current password is wrong".to_owned()
                } else {
                    err.message
                };
                s.viewers.secrets.add_conn.ui.password_form.error = Some(msg);
                tx.instant();
            }
        }
    };

    match mode {
        PasswordFormMode::Add => {
            s.rpc
                .call::<methods::VaultAddPassword>((engine, pw), on_result);
        }
        PasswordFormMode::Change => {
            s.rpc
                .call::<methods::VaultChangePassword>((engine, current, pw), on_result);
        }
    }
    tx.instant();
}
