//! External secret provider SSO/OAuth helper & banner.
//!
//! Ports `crates/desktop/ui/src/components/library/secrets/sso.ts` and the loopback callback
//! listener of `crates/desktop/src/sso.rs`:
//! binds a one-shot loopback listener on ports `8065..=8070`, calls `connection_sso_begin`,
//! opens the authorize URL in the system browser (`Tx::open_url_redacted`), awaits the OAuth
//! redirect on a background thread, and exchanges it via `connection_sso_complete` (with
//! optional two-factor retry using the same `state` and redirect URL).
//!
//! Owned by lane `secrets-vault-list`.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rune::{Cursor, Cx, El, TextEdit, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{font, radius, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, button_with, input_with};
use crate::wire::{methods, types};

const fn sans(size: f32, w: f32, lh_mult: f32) -> TextStyle {
    TextStyle::new(size, w).lh(size * lh_mult).family(font::SANS)
}

/// Ports Bitwarden's desktop SSO redirect allow-list permits (`crates/desktop/src/sso.rs`).
const PORT_MIN: u16 = 8065;
const PORT_MAX: u16 = 8070;
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const MAX_REQUEST_BYTES: usize = 16 * 1024;

pub const TWO_FACTOR_INPUT_KEY: &str = "vault/sso/2fa-code";

/// Lifecycle phase of an in-flight Bitwarden SSO login (`sso.ts` `SsoPhase`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SsoPhase {
    #[default]
    Idle,
    Browser,
    Completing,
    TwoFactor {
        providers: Vec<String>,
    },
    Done,
}

/// Persistent SSO state stored on `SecretsVaultState`.
#[derive(Default)]
pub struct SsoState {
    pub conn: Option<String>,
    pub phase: SsoPhase,
    pub error: Option<String>,
    pub run_seq: u64,
    pub authorize_url: Option<String>,
    pub pending_state: Option<String>,
    pub pending_redirect: Option<String>,
    pub selected_provider: String,
    pub two_factor_code: TextEdit,
    cancel_flag: Option<Arc<AtomicBool>>,
}

impl SsoState {
    fn cancel_listener(&mut self) {
        if let Some(flag) = self.cancel_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.phase, SsoPhase::Idle) || self.error.is_some()
    }
}

struct BoundListeners {
    port: u16,
    v4: TcpListener,
    v6: Option<TcpListener>,
}

/// Bind a loopback listener on the first available port in `8065..=8070`.
fn bind_loopback_listener() -> Result<BoundListeners, String> {
    for port in PORT_MIN..=PORT_MAX {
        let addr4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        if let Ok(v4) = TcpListener::bind(addr4) {
            let _ = v4.set_nonblocking(true);
            let addr6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
            let v6 = TcpListener::bind(addr6).ok().inspect(|l| {
                let _ = l.set_nonblocking(true);
            });
            return Ok(BoundListeners { port, v4, v6 });
        }
    }
    Err(format!(
        "Could not bind local SSO callback port ({PORT_MIN}–{PORT_MAX} are all in use)."
    ))
}

fn accept_one(listener: &TcpListener) -> Option<TcpStream> {
    match listener.accept() {
        Ok((stream, _)) => Some(stream),
        Err(_) => None,
    }
}

fn read_request_target(stream: &mut TcpStream) -> Option<String> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST_BYTES {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    let head = std::str::from_utf8(&buf).ok()?;
    let first_line = head.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    if !method.eq_ignore_ascii_case("GET") {
        return None;
    }
    Some(target.to_owned())
}

fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn callback_html(ok: bool) -> &'static str {
    if ok {
        "<!doctype html><meta charset=utf-8><title>theuth</title><body style=\"font-family:system-ui,sans-serif;display:grid;place-items:center;min-height:100vh;margin:0;color:#111\"><p>Logged in — you can close this tab.</p></body>"
    } else {
        "<!doctype html><meta charset=utf-8><title>theuth</title><body style=\"font-family:system-ui,sans-serif;display:grid;place-items:center;min-height:100vh;margin:0;color:#111\"><p>Login failed — return to theuth.</p></body>"
    }
}

/// Wait on a background thread for the browser OAuth redirect to `http://localhost:<port>/...`.
fn wait_for_redirect(bound: BoundListeners, cancel: Arc<AtomicBool>) -> Result<String, String> {
    let deadline = Instant::now() + CALLBACK_TIMEOUT;
    while Instant::now() < deadline {
        if cancel.load(Ordering::SeqCst) {
            return Err("SSO login cancelled.".to_owned());
        }

        let incoming = accept_one(&bound.v4).or_else(|| bound.v6.as_ref().and_then(accept_one));
        if let Some(mut stream) = incoming {
            let Some(target) = read_request_target(&mut stream) else {
                write_http_response(&mut stream, "400 Bad Request", callback_html(false));
                continue;
            };
            if target.starts_with("/favicon.ico") {
                write_http_response(&mut stream, "404 Not Found", "");
                continue;
            }
            let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
            let has_code = query.split('&').any(|kv| kv.starts_with("code="));
            let has_error = query.split('&').any(|kv| kv.starts_with("error="));
            if !has_code && !has_error {
                write_http_response(&mut stream, "400 Bad Request", callback_html(false));
                continue;
            }
            write_http_response(&mut stream, "200 OK", callback_html(has_code && !has_error));
            let suffix = if target.starts_with('/') {
                target
            } else {
                format!("/{target}")
            };
            return Ok(format!("http://localhost:{}{suffix}", bound.port));
        }

        thread::sleep(POLL_INTERVAL);
    }

    Err("Timed out waiting for browser SSO redirect.".to_owned())
}

/// Start an SSO login flow for Bitwarden connection `conn` with optional org identifier.
pub fn start_sso_login(s: &mut State, conn: String, org: Option<String>, _tx: &mut Tx) {
    let sso = &mut s.viewers.secrets.sso;
    sso.cancel_listener();
    sso.run_seq = sso.run_seq.wrapping_add(1);
    let seq = sso.run_seq;
    sso.conn = Some(conn.clone());
    sso.phase = SsoPhase::Browser;
    sso.error = None;
    sso.authorize_url = None;
    sso.pending_state = None;
    sso.pending_redirect = None;
    sso.selected_provider.clear();
    sso.two_factor_code.clear();

    let cancel = Arc::new(AtomicBool::new(false));
    sso.cancel_flag = Some(cancel.clone());

    if rune::is_headless() {
        return;
    }

    crate::bg::spawn_then("vault-sso-listen", bind_loopback_listener, move |s, bound_res, tx| {
        if s.viewers.secrets.sso.run_seq != seq {
            return;
        }
        let bound = match bound_res {
            Ok(b) => b,
            Err(err) => {
                s.viewers.secrets.sso.cancel_listener();
                s.viewers.secrets.sso.error = Some(err);
                s.viewers.secrets.sso.phase = SsoPhase::Idle;
                return;
            }
        };

        let port = bound.port;
        let conn_for_cb = conn.clone();
        let cancel_for_wait = cancel.clone();
        // Wrap `BoundListeners` in `Arc<Mutex<Option<_>>>` so it can be moved into the `FnOnce`
        // RPC callback without requiring `BoundListeners: Clone`.
        let bound_slot = Arc::new(std::sync::Mutex::new(Some(bound)));

        s.rpc.call::<methods::ConnectionSsoBegin>(
            (conn, org, Some(port)),
            move |s: &mut State, res, tx: &mut Tx| {
                if s.viewers.secrets.sso.run_seq != seq {
                    let _ = bound_slot.lock().ok().and_then(|mut g| g.take());
                    return;
                }
                match res {
                    Err(err) => {
                        let _ = bound_slot.lock().ok().and_then(|mut g| g.take());
                        s.viewers.secrets.sso.cancel_listener();
                        s.viewers.secrets.sso.error = Some(err.message);
                        s.viewers.secrets.sso.phase = SsoPhase::Idle;
                    }
                    Ok(begun) => {
                        s.viewers.secrets.sso.authorize_url = Some(begun.authorize_url.clone());
                        s.viewers.secrets.sso.pending_state = Some(begun.state.clone());
                        let _ = tx.open_url_redacted(&begun.authorize_url);

                        let Some(bound) = bound_slot.lock().ok().and_then(|mut g| g.take()) else {
                            s.viewers.secrets.sso.error =
                                Some("SSO callback listener closed unexpectedly.".to_owned());
                            s.viewers.secrets.sso.phase = SsoPhase::Idle;
                            return;
                        };
                        let state_token = begun.state;
                        let conn_done = conn_for_cb;
                        crate::bg::spawn_then(
                            "vault-sso-wait",
                            move || wait_for_redirect(bound, cancel_for_wait),
                            move |s, wait_res, tx| {
                                if s.viewers.secrets.sso.run_seq != seq {
                                    return;
                                }
                                s.viewers.secrets.sso.cancel_flag = None;
                                match wait_res {
                                    Err(err) => {
                                        s.viewers.secrets.sso.error = Some(err);
                                        s.viewers.secrets.sso.phase = SsoPhase::Idle;
                                    }
                                    Ok(redirect) => {
                                        s.viewers.secrets.sso.pending_redirect =
                                            Some(redirect.clone());
                                        s.viewers.secrets.sso.phase = SsoPhase::Completing;
                                        complete_sso(s, seq, conn_done, state_token, redirect, None, Vec::new(), tx);
                                    }
                                }
                            },
                        );
                    }
                }
            },
        );
    });
}

fn complete_sso(
    s: &mut State,
    seq: u64,
    conn: String,
    state_token: String,
    redirect: String,
    two_factor: Option<(String, String)>,
    prev_providers: Vec<String>,
    _tx: &mut Tx,
) {
    s.rpc.call::<methods::ConnectionSsoComplete>(
        (conn, state_token, redirect, two_factor),
        move |s: &mut State, res, tx: &mut Tx| {
            if s.viewers.secrets.sso.run_seq != seq {
                return;
            }
            match res {
                Err(err) => {
                    s.viewers.secrets.sso.error = Some(err.message);
                    if prev_providers.is_empty() {
                        s.viewers.secrets.sso.phase = SsoPhase::Idle;
                    } else {
                        s.viewers.secrets.sso.phase = SsoPhase::TwoFactor {
                            providers: prev_providers,
                        };
                    }
                }
                Ok(step) => settle_login_step(s, seq, step, prev_providers, tx),
            }
        },
    );
}

fn settle_login_step(
    s: &mut State,
    seq: u64,
    step: types::LoginStep,
    prev_providers: Vec<String>,
    tx: &mut Tx,
) {
    if s.viewers.secrets.sso.run_seq != seq {
        return;
    }
    match step {
        types::LoginStep::Done => {
            let sso = &mut s.viewers.secrets.sso;
            sso.cancel_listener();
            sso.authorize_url = None;
            sso.pending_state = None;
            sso.pending_redirect = None;
            sso.two_factor_code.clear();
            sso.error = None;
            sso.phase = SsoPhase::Done;
            super::vault_view::refresh_connections(s);
        }
        types::LoginStep::NeedTwoFactor { providers } => {
            let sso = &mut s.viewers.secrets.sso;
            if !providers.iter().any(|p| p == &sso.selected_provider) {
                sso.selected_provider = providers.first().cloned().unwrap_or_default();
            }
            sso.error = None;
            sso.phase = SsoPhase::TwoFactor { providers };
            tx.focus(TWO_FACTOR_INPUT_KEY, false);
        }
        types::LoginStep::NeedNewDeviceOtp => {
            // §9.6: new-device verification never applies to SSO.
            let sso = &mut s.viewers.secrets.sso;
            sso.error = Some("unexpected login step need_new_device_otp".to_owned());
            if prev_providers.is_empty() {
                sso.phase = SsoPhase::Idle;
            } else {
                sso.phase = SsoPhase::TwoFactor {
                    providers: prev_providers,
                };
            }
        }
    }
}

/// Submit the 2FA verification code using the cached SSO `state` and `redirect` URL.
pub fn submit_two_factor(s: &mut State, tx: &mut Tx) {
    let (seq, conn, state_token, redirect, provider, code, providers) = {
        let sso = &mut s.viewers.secrets.sso;
        let SsoPhase::TwoFactor { providers } = &sso.phase else {
            return;
        };
        let Some(conn) = sso.conn.clone() else {
            return;
        };
        let (Some(state_token), Some(redirect)) =
            (sso.pending_state.clone(), sso.pending_redirect.clone())
        else {
            return;
        };
        let code = sso.two_factor_code.text.trim().to_owned();
        if code.is_empty() {
            sso.error = Some("Enter a verification code.".to_owned());
            return;
        }
        let provider = if sso.selected_provider.is_empty() {
            providers.first().cloned().unwrap_or_default()
        } else {
            sso.selected_provider.clone()
        };
        let providers_cloned = providers.clone();
        sso.error = None;
        sso.phase = SsoPhase::Completing;
        (
            sso.run_seq,
            conn,
            state_token,
            redirect,
            provider,
            code,
            providers_cloned,
        )
    };

    complete_sso(
        s,
        seq,
        conn,
        state_token,
        redirect,
        Some((provider, code)),
        providers,
        tx,
    );
}

/// Cancel an in-flight SSO login and close the loopback listener.
pub fn cancel_sso(s: &mut State) {
    let sso = &mut s.viewers.secrets.sso;
    sso.run_seq = sso.run_seq.wrapping_add(1);
    sso.cancel_listener();
    sso.authorize_url = None;
    sso.pending_state = None;
    sso.pending_redirect = None;
    sso.two_factor_code.clear();
    sso.error = None;
    sso.phase = SsoPhase::Idle;
}

/// Dismiss a completed or errored SSO banner.
pub fn dismiss_sso(s: &mut State) {
    let sso = &mut s.viewers.secrets.sso;
    sso.error = None;
    if matches!(sso.phase, SsoPhase::Done | SsoPhase::Idle) {
        sso.phase = SsoPhase::Idle;
        sso.conn = None;
    }
}

fn provider_label(provider: &str) -> &str {
    match provider {
        "authenticator" => "Authenticator app",
        "email" => "Email",
        "yubikey" => "YubiKey",
        "duo" => "Duo",
        "webauthn" => "Security key",
        other => other,
    }
}

/// Top-of-vault SSO status / 2FA / error banner (frozen seam).
pub fn view_banner(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let sso = &s.viewers.secrets.sso;
    let t = tok(cx);
    let conn_name = sso.conn.as_deref().unwrap_or("connection");

    match &sso.phase {
        SsoPhase::Idle => {
            let err = sso.error.as_deref()?;
            Some(
                row()
                    .key("vault/sso/banner/error")
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(10.0)
                    .px(12.0)
                    .py(8.0)
                    .fill(t.danger_bg)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.danger_border)
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(0.0)
                            .items_center()
                            .gap(8.0)
                            .child(icons::alert_triangle(14.0, t.danger))
                            .child(
                                text(format!("SSO login failed for {conn_name}: {err}"))
                                    .font(text_xs(weight::NORMAL))
                                    .color(t.danger)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .wrap(),
                            ),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::Icon(icons::x(14.0, t.danger)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key("vault/sso/banner/dismiss")
                                .a11y_label("Dismiss SSO error"),
                        )
                        .on_press(|s: &mut State, _tx: &mut Tx| dismiss_sso(s)),
                    ),
            )
        }
        SsoPhase::Browser => {
            let auth_url = sso.authorize_url.clone();
            let mut actions = row().items_center().gap(6.0);
            if let Some(url) = auth_url {
                actions = actions.child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::external_link(12.0, t.foreground),
                            text: "Reopen browser".to_owned(),
                        },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key("vault/sso/reopen"),
                    )
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url_redacted(&url);
                    }),
                );
            }
            actions = actions.child(
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                        .key("vault/sso/cancel"),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| cancel_sso(s)),
            );

            Some(
                row()
                    .key("vault/sso/banner/browser")
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(10.0)
                    .px(12.0)
                    .py(8.0)
                    .fill(t.warning_bg)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.warning_border)
                    .child(
                        row()
                            .grow(1.0)
                            .min_w(0.0)
                            .items_center()
                            .gap(8.0)
                            .child(icons::loader_2(14.0, t.warning))
                            .child(
                                text(format!(
                                    "Waiting for browser SSO sign-in for {conn_name}…"
                                ))
                                .font(text_xs(weight::NORMAL))
                                .color(t.foreground)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                            ),
                    )
                    .child(actions),
            )
        }
        SsoPhase::Completing => Some(
            row()
                .key("vault/sso/banner/completing")
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .px(12.0)
                .py(8.0)
                .fill(t.layer_2)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(8.0)
                        .child(icons::loader_2(14.0, t.fg_secondary))
                        .child(
                            text(format!("Completing SSO login for {conn_name}…"))
                                .font(text_xs(weight::NORMAL))
                                .color(t.foreground)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Cancel",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key("vault/sso/cancel-completing"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| cancel_sso(s)),
                ),
        ),
        SsoPhase::TwoFactor { providers } => {
            let mut provider_row = row().items_center().gap(6.0).flex_wrap();
            for prov in providers {
                let active = sso.selected_provider == *prov
                    || (sso.selected_provider.is_empty()
                        && providers.first().map(String::as_str) == Some(prov.as_str()));
                let prov_val = prov.clone();
                let chip = el()
                    .key(format!("vault/sso/prov/{prov}"))
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .h(24.0)
                    .px(10.0)
                    .center()
                    .radius(radius::FULL)
                    .fill(if active {
                        t.foreground
                    } else {
                        t.background
                    })
                    .border(
                        1.0,
                        if active {
                            t.foreground
                        } else {
                            t.border_subtle
                        },
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.viewers.secrets.sso.selected_provider = prov_val.clone();
                    })
                    .child(
                        text(provider_label(prov))
                            .font(sans(11.5, if active { weight::MEDIUM } else { weight::NORMAL }, 1.2))
                            .color(if active {
                                t.background
                            } else {
                                t.fg_secondary
                            }),
                    );
                provider_row = provider_row.child(chip);
            }

            let code_field = input_with(
                cx,
                TWO_FACTOR_INPUT_KEY,
                &sso.two_factor_code,
                InputProps::default()
                    .placeholder("Verification code")
                    .a11y_label("Two-factor verification code")
                    .invalid(sso.error.is_some()),
            )
            .h(30.0)
            .w(190.0)
            .on_edit(|s: &mut State| &mut s.viewers.secrets.sso.two_factor_code)
            .on_submit(|s: &mut State, tx: &mut Tx| submit_two_factor(s, tx));

            let mut inner = col()
                .key("vault/sso/banner/2fa")
                .w_full()
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .fill(t.layer_2)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(icons::shield(14.0, t.fg_secondary))
                                .child(
                                    text(format!(
                                        "Two-factor verification required for {conn_name}"
                                    ))
                                    .font(sans(12.0, weight::MEDIUM, 1.3))
                                    .color(t.foreground),
                                ),
                        )
                        .child(
                            button_with(
                                cx,
                                "Cancel",
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                    .key("vault/sso/cancel-2fa"),
                            )
                            .on_press(|s: &mut State, _tx: &mut Tx| cancel_sso(s)),
                        ),
                );

            if providers.len() > 1 {
                inner = inner.child(provider_row);
            }

            inner = inner.child(
                row()
                    .items_center()
                    .gap(8.0)
                    .child(code_field)
                    .child(
                        button_with(
                            cx,
                            "Verify",
                            ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                                .key("vault/sso/verify-2fa"),
                        )
                        .on_press(|s: &mut State, tx: &mut Tx| submit_two_factor(s, tx)),
                    ),
            );

            if let Some(err) = sso.error.as_deref() {
                inner = inner.child(
                    text(err)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.danger)
                        .wrap(),
                );
            }

            Some(inner)
        }
        SsoPhase::Done => Some(
            row()
                .key("vault/sso/banner/done")
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .px(12.0)
                .py(8.0)
                .fill(t.success_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.success_border)
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .items_center()
                        .gap(8.0)
                        .child(icons::check(14.0, t.success))
                        .child(
                            text(format!("Signed in to {conn_name} via SSO."))
                                .font(text_xs(weight::NORMAL))
                                .color(t.success)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Icon(icons::x(14.0, t.success)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key("vault/sso/done/dismiss")
                            .a11y_label("Dismiss SSO confirmation"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| dismiss_sso(s)),
                ),
        ),
    }
}
