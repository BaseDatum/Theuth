//! Port of `crates/desktop/ui/src/components/public-share/*`:
//! - `SharePublishCard.tsx`
//! - `SharePublishApproval.tsx`
//! - `LiveBadge.tsx`
//! - `PasswordOnce.tsx`
//! - `wire.ts` & `actions.ts`
//! - `describeSharePublish` from `lib/describe.ts`
//!
//! Renders public share publishing cards and approval cards in the transcript:
//! - Public URL with open-external and copy-URL actions
//! - Visibility (`Public`, `Password`, `Mesh only`) and expiry (`1h`, `8h`, `24h`, `7d`) badges
//! - `LiveBadge` (`Live`, `Pending`, `Stopped`, `Expired`, `Revoked`)
//! - `TermsCard` refusal flow (`ShareTermsAccept`)
//! - `PasswordOnce` one-time generated password reveal (`SharePassword`)
//! - `Stop` / revoke control (`ShareStop`) with `edge_pending` warning support
//! - `SharePublishApproval` (`view_approval`) for `session-approvals` reuse
//!
//! Decoupling invariant: never imports `trellis`.

use rune::{Color, Cursor, Cx, El, TextStyle, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, button_with, text_sm_medium, text_xs, text_xs_medium,
};
use crate::wire::methods;

// ---------------------------------------------------------------------------
// Pure wire & description helpers (`public-share/wire.ts`, `describe.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharePublishDescription {
    pub url: Option<String>,
    pub source_label: String,
    pub is_localhost_port: bool,
    pub port: Option<u16>,
    pub access_label: String,
    pub access_raw: String,
    pub expiry_label: String,
}

pub fn format_access_label(raw: &str) -> &'static str {
    match raw {
        "password" => "Password protected",
        "mesh" | "owner" => "Mesh only",
        _ => "Anyone with the link",
    }
}

pub fn format_access_chip(raw: &str) -> &'static str {
    match raw {
        "password" => "Password",
        "mesh" | "owner" => "Mesh only",
        _ => "Public",
    }
}

pub fn format_expiry_label(raw: &str) -> String {
    match raw {
        "1h" => "1 hour".to_owned(),
        "8h" => "8 hours".to_owned(),
        "24h" => "24 hours".to_owned(),
        "7d" => "7 days".to_owned(),
        other if !other.is_empty() => other.to_owned(),
        _ => "8 hours".to_owned(),
    }
}

pub fn describe_share_publish(args: &Value) -> SharePublishDescription {
    let source_obj = args.get("source").and_then(Value::as_object);
    let port = source_obj
        .and_then(|s| s.get("port"))
        .or_else(|| args.get("port"))
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok());
    let dir = source_obj
        .and_then(|s| s.get("dir"))
        .or_else(|| args.get("dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (source_label, is_localhost_port) = if let Some(p) = port {
        (format!("localhost:{p}"), true)
    } else if let Some(d) = dir {
        (d, false)
    } else {
        ("Local source".to_owned(), false)
    };

    let access_raw = args
        .get("access")
        .and_then(Value::as_str)
        .unwrap_or("public")
        .to_ascii_lowercase();
    let expiry_raw = args
        .get("expiry")
        .and_then(Value::as_str)
        .unwrap_or("8h");

    let url = args
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let name = args.get("name").and_then(Value::as_str)?;
            let label = args.get("label").and_then(Value::as_str);
            let path = args.get("path").and_then(Value::as_str).unwrap_or("");
            if let Some(lbl) = label {
                Some(format!("https://{lbl}.{name}{path}"))
            } else {
                Some(format!("https://{name}{path}"))
            }
        });

    SharePublishDescription {
        url,
        source_label,
        is_localhost_port,
        port,
        access_label: format_access_label(&access_raw).to_owned(),
        access_raw,
        expiry_label: format_expiry_label(expiry_raw),
    }
}

#[derive(Clone, Debug)]
struct TermsRefusal {
    edge: String,
    url: String,
    revision: String,
}

fn parse_terms_refusal(output: &str) -> Option<TermsRefusal> {
    // Pattern: `accept the terms of <edge> first (<url>, revision <rev>)`
    let lower = output.to_ascii_lowercase();
    let idx = lower.find("accept the terms of ")?;
    let after = &output[idx + "accept the terms of ".len()..];
    let first_idx = after.to_ascii_lowercase().find(" first (")?;
    let edge = after[..first_idx].trim().to_owned();
    let inside_start = first_idx + " first (".len();
    let inside_end = after[inside_start..].find(')')? + inside_start;
    let inside = &after[inside_start..inside_end];
    let (url_part, rev_part) = inside.split_once(',')?;
    let url = url_part.trim().to_owned();
    let revision = rev_part
        .trim()
        .strip_prefix("revision")
        .unwrap_or(rev_part.trim())
        .trim()
        .to_owned();
    if edge.is_empty() || url.is_empty() || revision.is_empty() {
        return None;
    }
    Some(TermsRefusal {
        edge,
        url,
        revision,
    })
}

#[derive(Clone, Debug)]
struct PublishedReceipt {
    share_id: String,
    url: String,
    state: String,
    stopped_by: Option<String>,
    password: Option<String>,
    visitors: Option<u64>,
    time_left: Option<String>,
}

fn parse_published_receipt(input: &Value, output: Option<&str>) -> Option<PublishedReceipt> {
    let text = output?.trim();
    if text.is_empty() {
        return None;
    }

    // Structured JSON payload
    if text.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<Value>(text) {
            if let Some(obj) = val.as_object() {
                let share_obj = obj.get("share").and_then(Value::as_object).unwrap_or(obj);
                let url = share_obj
                    .get("url")
                    .or_else(|| obj.get("url"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        share_obj
                            .get("host")
                            .and_then(Value::as_str)
                            .map(|h| format!("https://{h}"))
                    })?;
                let share_id = share_obj
                    .get("id")
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let state = share_obj
                    .get("state")
                    .or_else(|| obj.get("state"))
                    .and_then(Value::as_str)
                    .unwrap_or("live")
                    .to_ascii_lowercase();
                let stopped_by = share_obj
                    .get("stopped_by")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let password = obj
                    .get("password")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let visitors = share_obj
                    .get("visitors")
                    .or_else(|| obj.get("visitors"))
                    .and_then(Value::as_u64);
                let time_left = share_obj
                    .get("time_left")
                    .or_else(|| obj.get("time_left"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                return Some(PublishedReceipt {
                    share_id,
                    url,
                    state,
                    stopped_by,
                    password,
                    visitors,
                    time_left,
                });
            }
        }
    }

    // Text receipt: `Published <url> (<state>)`
    if let Some(rest) = text
        .strip_prefix("Published ")
        .or_else(|| text.strip_prefix("published "))
    {
        let mut tokens = rest.split_whitespace();
        let url = tokens.next()?.trim_end_matches(',').to_owned();
        let state = rest
            .find('(')
            .and_then(|s| rest[s + 1..].find(')').map(|e| &rest[s + 1..s + 1 + e]))
            .unwrap_or("live")
            .trim()
            .to_ascii_lowercase();
        let share_id = input
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        return Some(PublishedReceipt {
            share_id,
            url,
            state,
            stopped_by: None,
            password: None,
            visitors: None,
            time_left: None,
        });
    }

    None
}

fn extract_output_text(output: &Option<Value>) -> Option<String> {
    let val = output.as_ref()?;
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(s) = map.get("output").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            serde_json::to_string(val).ok()
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn text_11(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::SANS)
}

fn text_11_mono(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::MONO)
}

fn text_12_mono(weight: f32) -> TextStyle {
    TextStyle::new(12.0, weight).lh(16.0).family(font::MONO)
}

fn pill(label: impl Into<String>, fg: Color, bg: Color, border: Color) -> El {
    el().px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .shrink()
        .child(text(label.into()).font(text_11(500.0)).color(fg))
}

fn dl_row(t: &Tok, label: &str, value: String, mono: bool) -> El {
    row()
        .w_full()
        .items_center()
        .gap(12.0)
        .child(
            el().w(84.0).shrink().child(
                text(label)
                    .font(text_11(500.0))
                    .color(t.fg_secondary),
            ),
        )
        .child(
            text(value)
                .font(if mono { text_12_mono(400.0) } else { text_xs() })
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .selectable(true),
        )
}

// ---------------------------------------------------------------------------
// Exported reusable sub-components (`LiveBadge`, `PasswordOnce`, `SharePublishApproval`)
// ---------------------------------------------------------------------------

/// Port of `public-share/LiveBadge.tsx`.
pub fn live_badge(cx: &Cx<State>, state: &str, stopped_by: Option<&str>) -> El {
    let t = tok(cx);
    let (label, dot, fg, bg, border) = match state {
        "live" | "active" => (
            "Live",
            t.status_danger_fg,
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
        ),
        "pending" | "provisioning" => (
            "Pending",
            t.share_amber,
            t.share_amber,
            t.status_warning_bg,
            t.status_warning_border,
        ),
        "stopped" | "ended" | "revoked" => {
            let lbl = match stopped_by {
                Some("expiry") => "Expired",
                Some("user") => "Revoked",
                Some("edge_ban") | Some("budget") | Some("switch_off") => "Stopped",
                _ => "Ended",
            };
            (lbl, t.fg_tertiary, t.fg_secondary, t.bg_layer_2, t.border_subtle)
        }
        _ => (
            "Ended",
            t.fg_tertiary,
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
        ),
    };

    row()
        .items_center()
        .gap(5.0)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .shrink()
        .child(el().w(6.0).h(6.0).radius(3.0).fill(dot))
        .child(text(label).font(text_11(600.0)).color(fg))
}

/// Port of `public-share/PasswordOnce.tsx` — one-time generated share password box.
pub fn password_once(
    s: &State,
    cx: &Cx<State>,
    key: &str,
    password: &str,
    on_done: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let copied_key = format!("share-publish/pw-copied/{key}");
    let copied = s.ui.is_open(&copied_key);

    let pw_copy = password.to_owned();
    let ck = copied_key.clone();

    col()
        .key(format!("share-publish/pw/{key}"))
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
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
                        .child(icons::key_round(13.0, t.fg_secondary))
                        .child(
                            text("One-time share password")
                                .font(text_xs_medium())
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    text("Shown once")
                        .font(text_11(400.0))
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    el().grow(1.0)
                        .min_w(0.0)
                        .px(10.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(t.background)
                        .border(1.0, t.border_subtle)
                        .child(
                            text(password.to_owned())
                                .font(text_12_mono(600.0))
                                .color(t.fg_primary)
                                .selectable(true),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        vec![
                            if copied {
                                icons::check(12.0, t.status_success_fg)
                            } else {
                                icons::copy(12.0, t.foreground)
                            },
                            text(if copied { "Copied" } else { "Copy" })
                                .font(text_xs_medium())
                                .color(if copied {
                                    t.status_success_fg
                                } else {
                                    t.foreground
                                }),
                        ],
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("share-publish/pw-copy/{key}"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.copy(pw_copy.clone());
                        s.ui.set_open(ck.clone(), true);
                        tx.instant();
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Done",
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("share-publish/pw-done/{key}")),
                    )
                    .on_press(on_done),
                ),
        )
}

/// Port of `public-share/SharePublishApproval.tsx` — human approval card before publishing to the internet.
pub fn view_approval(
    _s: &State,
    cx: &mut Cx<State>,
    key: &str,
    args: &Value,
    busy: bool,
    on_decide: impl Fn(&mut State, bool, &mut Tx) + Clone + 'static,
) -> El {
    let t = tok(cx);
    let desc = describe_share_publish(args);

    let on_deny = on_decide.clone();
    let on_allow = on_decide;

    let mut card = col()
        .key(format!("share-publish/approval/{key}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.status_danger_bg)
        .border(2.0, t.status_danger_border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::globe(16.0, t.status_danger_fg))
                        .child(
                            text("Publish to the public internet?")
                                .font(text_sm_medium())
                                .color(t.status_danger_fg)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(pill(
                            format_access_chip(&desc.access_raw),
                            t.status_danger_fg,
                            t.background.alpha(0.7),
                            t.status_danger_border,
                        ))
                        .child(pill(
                            desc.expiry_label.clone(),
                            t.fg_primary,
                            t.background.alpha(0.7),
                            t.border_default,
                        )),
                ),
        );

    if let Some(url) = &desc.url {
        card = card.child(
            el().w_full()
                .px(10.0)
                .py(7.0)
                .radius(8.0)
                .fill(t.background)
                .border(1.0, t.status_danger_border.alpha(0.5))
                .child(
                    text(url.clone())
                        .font(text_12_mono(500.0))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    }

    card = card.child(
        col()
            .w_full()
            .gap(4.0)
            .child(dl_row(&t, "Source", desc.source_label.clone(), true))
            .child(dl_row(&t, "Access", desc.access_label.clone(), false))
            .child(dl_row(&t, "Expires", desc.expiry_label.clone(), false)),
    );

    if desc.is_localhost_port {
        let port_label = desc
            .port
            .map(|p| format!("localhost:{p}"))
            .unwrap_or_else(|| "this local port".to_owned());
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(8.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::triangle_alert(14.0, t.status_warning_fg))
                .child(
                    text(format!(
                        "Everything served on {port_label} will be reachable from the internet while this share is live."
                    ))
                    .font(text_xs())
                    .color(t.status_warning_fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
                ),
        );
    }

    card = card
        .child(
            text("Only you (the owner) can approve public internet shares. You can stop the share at any time.")
                .font(text_11(400.0))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .gap(8.0)
                .child(
                    button_with(
                        cx,
                        "Deny",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key(format!("share-publish/approval-deny/{key}"))
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        on_deny(s, false, tx);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        format!("Publish for {}", desc.expiry_label),
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                            .key(format!("share-publish/approval-allow/{key}"))
                            .disabled(busy),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        on_allow(s, true, tx);
                    }),
                ),
        );

    card
}

// ---------------------------------------------------------------------------
// Terms acceptance refusal card (`SharePublishCard.tsx:TermsCard`)
// ---------------------------------------------------------------------------

fn render_terms_card(
    s: &State,
    cx: &mut Cx<State>,
    call_id: &str,
    terms: &TermsRefusal,
    read_only: bool,
) -> El {
    let t = tok(cx);
    let check_key = format!("share-publish/terms-check/{call_id}");
    let accepted_key = format!("share-publish/terms-accepted/{call_id}");
    let err_key = format!("share-publish/terms-err/{call_id}");

    let checked = s.ui.is_open(&check_key);
    let accepted = s.ui.is_open(&accepted_key);
    let err = s.ui.highlighted(&err_key);

    let ck = check_key.clone();
    let terms_url = terms.url.clone();
    let edge = terms.edge.clone();
    let rev = terms.revision.clone();
    let ak = accepted_key.clone();
    let ek = err_key.clone();

    let mut card = col()
        .key(format!("share-publish/terms/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(icons::shield_alert(15.0, t.status_warning_fg))
                .child(
                    text(format!("Accept edge terms for {}", terms.edge))
                        .font(text_sm_medium())
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(
            text(format!(
                "Publishing requires accepting revision {} of the edge provider's terms before a public URL can be issued.",
                terms.revision
            ))
            .font(text_xs())
            .color(t.fg_secondary)
            .w_full()
            .wrap(),
        );

    if let Some(e) = err {
        card = card.child(
            text(e.to_owned())
                .font(text_xs())
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    if accepted {
        card = card.child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::check(14.0, t.status_success_fg))
                .child(
                    text("Terms accepted — ask the agent to retry publishing.")
                        .font(text_xs_medium())
                        .color(t.status_success_fg),
                ),
        );
    } else {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(8.0)
                .child(
                    row()
                        .key(format!("share-publish/terms-toggle/{call_id}"))
                        .items_center()
                        .gap(8.0)
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            if !read_only {
                                s.ui.toggle(ck.clone());
                                tx.instant();
                            }
                        })
                        .child(
                            el().w(16.0)
                                .h(16.0)
                                .radius(4.0)
                                .center()
                                .fill(if checked { t.primary } else { t.background })
                                .border(1.0, if checked { t.primary } else { t.border_strong })
                                .child(if checked {
                                    icons::check(11.0, t.primary_foreground)
                                } else {
                                    el()
                                }),
                        )
                        .child(
                            text("I accept the terms")
                                .font(text_xs_medium())
                                .color(t.fg_primary),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(
                            button_with(
                                cx,
                                vec![
                                    icons::external_link(11.0, t.foreground),
                                    text("Read terms").font(text_xs_medium()).color(t.foreground),
                                ],
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                    .key(format!("share-publish/terms-read/{call_id}"))
                                    .has_svg(true),
                            )
                            .on_press(move |_s: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url(&terms_url);
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                "Accept",
                                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                                    .key(format!("share-publish/terms-accept/{call_id}"))
                                    .disabled(read_only || !checked),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                let ak2 = ak.clone();
                                let ek2 = ek.clone();
                                s.rpc.call::<methods::ShareTermsAccept>(
                                    (edge.clone(), rev.clone()),
                                    move |s, res, tx| {
                                        match res {
                                            Ok(()) => {
                                                s.ui.set_open(ak2, true);
                                                s.ui.clear_highlighted(&ek2);
                                            }
                                            Err(e) => {
                                                s.ui.set_highlighted(ek2, e.to_string());
                                            }
                                        }
                                        tx.instant();
                                    },
                                );
                                tx.instant();
                            }),
                        ),
                ),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// Public frozen seam: `share_publish_card::view`
// ---------------------------------------------------------------------------

/// Renders `SharePublishCard` (and handles terms-refusal, running, error, live, and revoked states)
/// for a `share_publish` tool call in the transcript.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return el().key(format!("share-publish/empty/{}", entry.id));
    };

    let out_text = extract_output_text(output);
    let desc = describe_share_publish(input);

    // 1. Running state
    if *status == ToolStatus::Running {
        return col()
            .key(format!("share-publish/running/{call_id}"))
            .w_full()
            .min_w(0.0)
            .my(8.0)
            .px(16.0)
            .py(12.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .child(icons::loader_2(14.0, t.fg_secondary))
                    .child(
                        text("Publishing to the public internet…")
                            .font(text_sm_medium())
                            .color(t.fg_primary),
                    ),
            )
            .child(
                text(format!(
                    "{} · {} · {}",
                    desc.source_label, desc.access_label, desc.expiry_label
                ))
                .font(text_11_mono(400.0))
                .color(t.fg_secondary),
            );
    }

    // 2. Terms refusal card
    if let Some(txt) = out_text.as_deref() {
        if let Some(terms) = parse_terms_refusal(txt) {
            return render_terms_card(s, cx, call_id, &terms, ctx.read_only);
        }
    }

    // 3. Error / not published state
    let is_error = *status == ToolStatus::Error
        || output
            .as_ref()
            .and_then(|o| o.get("isError").or_else(|| o.get("is_error")))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if is_error {
        return col()
            .key(format!("share-publish/error/{call_id}"))
            .w_full()
            .min_w(0.0)
            .my(8.0)
            .px(16.0)
            .py(12.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.status_danger_bg)
            .border(1.0, t.status_danger_border)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .child(icons::circle_alert(15.0, t.status_danger_fg))
                    .child(
                        text("Not published")
                            .font(text_sm_medium())
                            .color(t.status_danger_fg),
                    ),
            )
            .child(
                text(
                    out_text
                        .unwrap_or_else(|| "Share publishing failed or was denied.".to_owned()),
                )
                .font(text_12_mono(400.0))
                .color(t.status_danger_fg)
                .w_full()
                .wrap()
                .selectable(true),
            );
    }

    // 4. Published / Live / Revoked card
    let receipt = parse_published_receipt(input, out_text.as_deref()).unwrap_or(PublishedReceipt {
        share_id: String::new(),
        url: desc.url.clone().unwrap_or_default(),
        state: "live".to_owned(),
        stopped_by: None,
        password: None,
        visitors: None,
        time_left: Some(desc.expiry_label.clone()),
    });

    let stopped_key = format!("share-publish/stopped/{call_id}");
    let edge_pending_key = format!("share-publish/edge-pending/{call_id}");
    let stop_err_key = format!("share-publish/stop-err/{call_id}");
    let copied_key = format!("share-publish/copied/{call_id}");
    let pw_dismissed_key = format!("share-publish/pw-dismissed/{call_id}");
    let pw_fetched_key = format!("share-publish/pw-fetched/{call_id}");

    let locally_stopped = s.ui.is_open(&stopped_key);
    let effective_state = if locally_stopped {
        "revoked"
    } else {
        receipt.state.as_str()
    };
    let effective_stopped_by = if locally_stopped {
        Some("user")
    } else {
        receipt.stopped_by.as_deref()
    };
    let is_live = effective_state == "live" || effective_state == "active" || effective_state == "pending";
    let copied = s.ui.is_open(&copied_key);
    let pw_dismissed = s.ui.is_open(&pw_dismissed_key);
    let password = receipt
        .password
        .clone()
        .or_else(|| s.ui.highlighted(&pw_fetched_key).map(str::to_owned));

    let frame_bg = if is_live {
        t.status_danger_bg
    } else {
        t.bg_layer_1
    };
    let frame_border = if is_live {
        t.status_danger_border
    } else {
        t.border_subtle
    };
    let title_color = if is_live {
        t.status_danger_fg
    } else {
        t.fg_primary
    };

    let mut card = col()
        .key(format!("share-publish/card/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .radius(12.0)
        .fill(frame_bg)
        .border(1.0, frame_border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::globe(15.0, title_color))
                        .child(
                            text(if is_live {
                                "Public share live"
                            } else {
                                "Public share ended"
                            })
                            .font(text_sm_medium())
                            .color(title_color)
                            .truncate()
                            .min_w(0.0),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .shrink()
                        .child(pill(
                            format_access_chip(&desc.access_raw),
                            t.fg_secondary,
                            t.background.alpha(0.75),
                            t.border_subtle,
                        ))
                        .child(pill(
                            desc.expiry_label.clone(),
                            t.fg_secondary,
                            t.background.alpha(0.75),
                            t.border_subtle,
                        ))
                        .child(live_badge(cx, effective_state, effective_stopped_by)),
                ),
        );

    // Public URL bar + Copy + Open external
    if !receipt.url.is_empty() {
        let link_open = receipt.url.clone();
        let link_copy = receipt.url.clone();
        let ck = copied_key.clone();
        let ext_open = receipt.url.clone();

        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(10.0)
                .py(7.0)
                .radius(8.0)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .child(
                    el().key(format!("share-publish/url-link/{call_id}"))
                        .grow(1.0)
                        .min_w(0.0)
                        .cursor(Cursor::Pointer)
                        .press_on_return()
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&link_open);
                        })
                        .child(
                            text(receipt.url.clone())
                                .font(text_12_mono(500.0))
                                .color(t.fg_accent)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .shrink()
                        .child(
                            button_with(
                                cx,
                                vec![
                                    if copied {
                                        icons::check(12.0, t.status_success_fg)
                                    } else {
                                        icons::copy(12.0, t.foreground)
                                    },
                                    text(if copied { "Copied" } else { "Copy URL" })
                                        .font(text_xs_medium())
                                        .color(if copied {
                                            t.status_success_fg
                                        } else {
                                            t.foreground
                                        }),
                                ],
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                    .key(format!("share-publish/copy/{call_id}"))
                                    .has_svg(true),
                            )
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                tx.copy(link_copy.clone());
                                s.ui.set_open(ck.clone(), true);
                                tx.instant();
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                vec![icons::external_link(12.0, t.foreground)],
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                    .key(format!("share-publish/open-ext/{call_id}"))
                                    .a11y_label("Open public URL in browser"),
                            )
                            .help("Open in browser")
                            .on_press(move |_s: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url(&ext_open);
                            }),
                        ),
                ),
        );
    }

    // Metadata `<dl>`: Source, Access, State, Time left, Visitors
    let mut dl = col()
        .w_full()
        .gap(4.0)
        .child(dl_row(&t, "Source", desc.source_label.clone(), true))
        .child(dl_row(&t, "Access", desc.access_label.clone(), false))
        .child(dl_row(&t, "State", effective_state.to_owned(), false));
    if let Some(tl) = &receipt.time_left {
        if is_live {
            dl = dl.child(dl_row(&t, "Time left", tl.clone(), false));
        }
    }
    if let Some(v) = receipt.visitors {
        dl = dl.child(dl_row(&t, "Visitors", v.to_string(), true));
    }
    card = card.child(dl);

    // One-time password reveal box (`PasswordOnce`)
    if desc.access_raw == "password" && !pw_dismissed {
        if let Some(pw) = &password {
            let pdk = pw_dismissed_key.clone();
            card = card.child(password_once(s, cx, call_id, pw, move |s, tx| {
                s.ui.set_open(pdk.clone(), true);
                tx.instant();
            }));
        } else if !receipt.share_id.is_empty() && is_live && !ctx.read_only {
            let sid = receipt.share_id.clone();
            let pfk = pw_fetched_key.clone();
            card = card.child(
                row().items_center().gap(8.0).child(
                    button_with(
                        cx,
                        vec![
                            icons::key_round(12.0, t.foreground),
                            text("Reveal one-time password")
                                .font(text_xs_medium())
                                .color(t.foreground),
                        ],
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("share-publish/pw-fetch/{call_id}"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let pfk2 = pfk.clone();
                        s.rpc
                            .call::<methods::SharePassword>((sid.clone(),), move |s, res, tx| {
                                if let Ok(Some(pw)) = res {
                                    s.ui.set_highlighted(pfk2, pw);
                                }
                                tx.instant();
                            });
                        tx.instant();
                    }),
                ),
            );
        }
    }

    // `edge_pending` warning or stop error
    if let Some(pending_msg) = s.ui.highlighted(&edge_pending_key) {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(6.0)
                .radius(8.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::triangle_alert(13.0, t.status_warning_fg))
                .child(
                    text(format!("Edge stop pending: {pending_msg}"))
                        .font(text_xs())
                        .color(t.status_warning_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }
    if let Some(stop_err) = s.ui.highlighted(&stop_err_key) {
        card = card.child(
            text(stop_err.to_owned())
                .font(text_xs())
                .color(t.status_danger_fg)
                .w_full()
                .wrap(),
        );
    }

    // Footer action: Stop / Revoke button (`ShareStop` RPC)
    if is_live && !ctx.read_only {
        let stop_target = if !receipt.share_id.is_empty() {
            receipt.share_id.clone()
        } else {
            receipt.url.clone()
        };
        let sk = stopped_key.clone();
        let epk = edge_pending_key.clone();
        let sek = stop_err_key.clone();

        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_end()
                .gap(8.0)
                .child(
                    button_with(
                        cx,
                        vec![
                            icons::ban(12.0, t.primary_foreground),
                            text("Revoke share")
                                .font(text_xs_medium())
                                .color(t.primary_foreground),
                        ],
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                            .key(format!("share-publish/stop/{call_id}"))
                            .has_svg(true),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        let sk2 = sk.clone();
                        let epk2 = epk.clone();
                        let sek2 = sek.clone();
                        s.rpc.call::<methods::ShareStop>(
                            (stop_target.clone(),),
                            move |s, res, tx| {
                                match res {
                                    Ok(stopped) => {
                                        s.ui.set_open(sk2, true);
                                        s.ui.clear_highlighted(&sek2);
                                        if let Some(ep) = stopped.edge_pending {
                                            s.ui.set_highlighted(epk2, ep);
                                        }
                                    }
                                    Err(e) => {
                                        s.ui.set_highlighted(sek2, e.to_string());
                                    }
                                }
                                tx.instant();
                            },
                        );
                        tx.instant();
                    }),
                ),
        );
    }

    card
}
