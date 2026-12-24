//! The Microsoft 365 tool families (CONTRACT.md §3). Each family module exposes
//! `pub fn tools() -> Vec<ToolSpec>`; [`all`] concatenates them and the plugin registers the result,
//! so a tool added to a family's list needs no other wiring. Tools fetch the engine's
//! [`GraphClient`] at call time with [`client`] and do their work in a plain
//! `async fn(&GraphClient, Args) -> Result<Value, GraphError>` that tests drive with a wiremock
//! client; [`finish`] turns that result into the model's output.
//!
//! The write tools ([`write_tools`]: `mail_write`, `calendar_write`, `chat_write`) are not in
//! [`all`]; [`apply_writes`] registers them while `m365.writes` is on.

pub mod calendar;
pub mod calendar_write;
pub mod chat_write;
pub mod files;
pub mod mail;
pub mod mail_write;
pub mod people;
pub mod teams;

use std::sync::Arc;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use kameo::actor::ActorRef;
use serde_json::{Map, Value, json};

use crate::backend::{BackendKind, Route};
use crate::client::{GraphClient, GraphError};
use crate::token::Resource;

/// What a family hands the registry: a native tool (`tools::Tool` impl, `Arc`-erased).
pub type ToolSpec = ::tools::DynTool;

/// Every family's tools.
#[must_use]
pub fn all() -> Vec<ToolSpec> {
    let mut v = calendar::tools();
    v.extend(people::tools());
    v.extend(mail::tools());
    v.extend(files::tools());
    v.extend(teams::tools());
    v
}

/// The seven write tools (design 255 §3). Never part of [`all`]: they are registered only while
/// `m365.writes` is on ([`apply_writes`]).
#[must_use]
pub fn write_tools() -> Vec<ToolSpec> {
    let mut v = mail_write::tools();
    v.extend(calendar_write::tools());
    v.extend(chat_write::tools());
    v
}

/// Names of [`write_tools`].
pub const WRITE_TOOLS: &[&str] = &[
    mail_write::DRAFT,
    mail_write::SEND,
    mail_write::REPLY,
    mail_write::FORWARD,
    calendar_write::CREATE_EVENT,
    calendar_write::RESPOND,
    chat_write::CHAT_SEND,
];

/// The send-type write tools that join `tools.always_ask` while `m365.always_ask_sends` is on
/// (design 255 §4). Only these: `mail_send` / `mail_reply` / `mail_forward` are never forced
/// (owner ruling 11.1.3), and `m365_mail_draft` stays policy-gated.
pub const SEND_TOOLS: &[&str] = &[
    mail_write::SEND,
    mail_write::REPLY,
    mail_write::FORWARD,
    calendar_write::CREATE_EVENT,
    calendar_write::RESPOND,
    chat_write::CHAT_SEND,
];

/// Add ([`SEND_TOOLS`] `on`) or remove them from the harness-wide `tools.always_ask` (219
/// `SetAlwaysAsk`, persisted to config.yaml first). Setting the current state writes nothing.
/// Called by the "Always ask before anything is sent as me" switch.
pub async fn set_send_always_ask(
    reg: &ActorRef<::tools::ToolRegistry>,
    on: bool,
) -> Result<(), String> {
    for name in SEND_TOOLS {
        reg.ask(::tools::SetAlwaysAsk {
            session: None,
            tool: (*name).to_owned(),
            on,
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Apply `m365.writes` / `m365.always_ask_sends` to the registry (plugin start and the Settings
/// switches). Writes off: the write tools are unregistered (`tools.always_ask` is left alone).
/// Writes on: with `always_ask_sends` the send tools join `tools.always_ask` *first*, and if that
/// cannot be stored nothing is registered (fail closed: "sending asks" must hold); then the seven
/// tools are registered. Idempotent.
pub async fn apply_writes(
    reg: &ActorRef<::tools::ToolRegistry>,
    writes: bool,
    always_ask_sends: bool,
) -> Result<(), String> {
    if !writes {
        for name in WRITE_TOOLS {
            reg.ask(::tools::UnregisterTool((*name).to_owned()))
                .await
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    if always_ask_sends {
        set_send_always_ask(reg, true).await?;
    }
    for t in write_tools() {
        reg.ask(::tools::RegisterTool(t))
            .await
            .map_err(|e| e.to_string())?;
    }
    tracing::info!(target: "m365", always_ask_sends, "Microsoft 365 write tools registered");
    Ok(())
}

/// The engine's client, installed by the plugin at start.
pub fn client() -> Result<Arc<GraphClient>, GraphError> {
    crate::client_handle().ok_or_else(|| {
        GraphError::Other(
            "the Microsoft 365 tools are not running in this engine (m365.enabled is false, or the \
             engine is still starting)"
                .into(),
        )
    })
}

/// Run a tool body: fetch the engine's client, run `f` with the calling tool and session recorded
/// for the sign-in Attention item ([`crate::alert::WAITER`]), and [`finish`] the result. Every
/// family's `Tool::call` should be `Ok(super::run(&cx, Self::NAME, |c| async move { foo(&c,
/// args).await }).await)`.
pub async fn run<F, Fut>(cx: &::tools::ToolCx, tool: &str, f: F) -> ::tools::ToolOutput
where
    F: FnOnce(Arc<GraphClient>) -> Fut,
    Fut: Future<Output = Result<Value, GraphError>>,
{
    let c = match client() {
        Ok(c) => c,
        Err(e) => return finish(Err(e)),
    };
    let waiter = crate::alert::Waiter {
        session: Some(cx.session.to_string()),
        tool: tool.to_owned(),
    };
    let kind = c.kind();
    finish_on(kind, crate::alert::WAITER.scope(waiter, f(c)).await)
}

/// [`finish`] for a result made on a `kind` client: an object result gains `backend`
/// (`"browser"` | `"direct"`, design 255 §3) unless it already says, because ids from one
/// sign-in do not work on the other.
#[must_use]
pub fn finish_on(kind: BackendKind, r: Result<Value, GraphError>) -> ::tools::ToolOutput {
    finish(r.map(|mut v| {
        if let Value::Object(o) = &mut v {
            o.entry("backend")
                .or_insert_with(|| Value::String(kind.as_str().to_owned()));
        }
        v
    }))
}

/// The model's output for a tool result: compact JSON text plus the same value as `structured`;
/// an error becomes [`GraphError::user_message`].
#[must_use]
pub fn finish(r: Result<Value, GraphError>) -> ::tools::ToolOutput {
    match r {
        Ok(v) => {
            let mut out = ::tools::ToolOutput::ok(v.to_string());
            out.structured = Some(v);
            out
        }
        Err(e) => {
            let mut out = ::tools::ToolOutput::err(e.user_message());
            // Fix plan F6: a latched sign-in failure is final for the agent; say so in a form
            // agents and routines can branch on.
            if let GraphError::SignInRequired { do_not_retry, .. } = &e {
                out.structured = Some(json!({
                    "error": "m365_signin_failed",
                    "retryable": !*do_not_retry,
                }));
            }
            out
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers shared by the write tools (Graph answers camelCase, Outlook REST PascalCase).

/// The resource a route talks to.
#[must_use]
pub fn route_resource(route: Route) -> Resource {
    match route {
        Route::Graph => Resource::Graph,
        Route::OutlookRest => Resource::Outlook,
    }
}

/// The `backend` field of write results: which sign-in the ids belong to (Outlook REST ids come
/// from the browser sign-in, Graph mail/calendar ids from the direct one).
#[must_use]
pub fn backend_label(route: Route) -> &'static str {
    match route {
        Route::Graph => "direct",
        Route::OutlookRest => "browser",
    }
}

/// `v[key]`, the key matched case-insensitively (`toRecipients` finds `ToRecipients`).
#[must_use]
pub fn get_ci<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    o.get(key).or_else(|| {
        o.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    })
}

/// [`get_ci`] along a path of keys, as a non-empty trimmed string.
#[must_use]
pub fn str_ci<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for k in path {
        cur = get_ci(cur, k)?;
    }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// A request body written in Graph's camelCase, as `route` wants it: unchanged for Graph; for
/// Outlook REST every object key gets an upper-case first letter (`@odata.*` keys kept).
#[must_use]
pub fn for_route(route: Route, v: Value) -> Value {
    if route == Route::Graph {
        return v;
    }
    fn pascal(v: Value) -> Value {
        match v {
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, v)| {
                        let k = if k.starts_with('@') {
                            k
                        } else {
                            let mut c = k.chars();
                            c.next()
                                .map(|f| f.to_uppercase().chain(c).collect())
                                .unwrap_or_default()
                        };
                        (k, pascal(v))
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.into_iter().map(pascal).collect()),
            other => other,
        }
    }
    pascal(v)
}

/// A Graph enum value (`required`, `html`, `teamsForBusiness`) as `route` spells it (Outlook
/// REST: `Required`, `HTML`, `TeamsForBusiness`).
#[must_use]
pub fn enum_for_route(route: Route, graph: &str) -> String {
    match route {
        Route::Graph => graph.to_owned(),
        Route::OutlookRest if graph.eq_ignore_ascii_case("html") => "HTML".to_owned(),
        Route::OutlookRest => {
            let mut c = graph.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// `$select` field names for `route` (written camelCase).
#[must_use]
pub fn select_for_route(route: Route, fields: &[&str]) -> String {
    fields
        .iter()
        .map(|f| enum_for_route(route, f))
        .collect::<Vec<_>>()
        .join(",")
}

/// A recipient argument (`a@b.com` or `Name <a@b.com>`) as `(name, address)`.
pub fn parse_recipient(s: &str) -> Result<(Option<String>, String), GraphError> {
    let s = s.trim();
    let (name, addr) = match (s.rfind('<'), s.ends_with('>')) {
        (Some(i), true) => {
            let name = s[..i].trim().trim_matches('"').trim();
            (
                (!name.is_empty()).then(|| name.to_owned()),
                s[i + 1..s.len() - 1].trim(),
            )
        }
        _ => (None, s),
    };
    let valid = !addr.contains(char::is_whitespace)
        && addr
            .split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@'));
    if !valid {
        return Err(GraphError::Other(format!(
            "`{s}` is not an email address; use a@b.com or Name <a@b.com>"
        )));
    }
    Ok((name, addr.to_owned()))
}

/// Graph `recipient` objects for recipient arguments.
pub fn recipients_json(list: &[String]) -> Result<Vec<Value>, GraphError> {
    list.iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            let (name, address) = parse_recipient(s)?;
            let mut e = Map::new();
            e.insert("address".into(), address.into());
            if let Some(n) = name {
                e.insert("name".into(), n.into());
            }
            Ok(json!({ "emailAddress": e }))
        })
        .collect()
}

/// `Name <address>` / `address` of a Graph or Outlook recipient object.
#[must_use]
pub fn recipient_line(r: &Value) -> Option<String> {
    let e = get_ci(r, "emailAddress").unwrap_or(r);
    match (str_ci(e, &["name"]), str_ci(e, &["address"])) {
        (Some(n), Some(a)) if !n.eq_ignore_ascii_case(a) => Some(format!("{n} <{a}>")),
        (_, Some(a)) => Some(a.to_owned()),
        (Some(n), None) => Some(n.to_owned()),
        (None, None) => None,
    }
}

/// [`recipient_line`] of every entry of a recipient list.
#[must_use]
pub fn recipient_lines(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|l| l.iter().filter_map(recipient_line).collect())
        .unwrap_or_default()
}

/// At most `max` characters of `s`, `…` marking a cut.
#[must_use]
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// An approval card: the non-empty `(field, text)` pairs.
#[must_use]
pub fn card(pairs: &[(&str, String)]) -> Map<String, Value> {
    pairs
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| ((*k).to_owned(), Value::String(v.clone())))
        .collect()
}

/// The engine's client for an approval preview, or the refusal.
pub fn preview_client() -> anyhow::Result<Arc<GraphClient>> {
    client().map_err(|e| anyhow::anyhow!(e.user_message()))
}

/// A Graph/Outlook date-time (`2026-05-04T09:00:00.0000000`, UTC because every request sends
/// `Prefer: outlook.timezone="UTC"`; an explicit offset or `Z` is honoured) as RFC 3339 in the
/// engine's local zone with its offset, to the second: `2026-05-04T11:00:00+02:00`.
#[must_use]
pub fn local_time(s: &str) -> Option<String> {
    let s = s.trim();
    let utc = if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        dt.with_timezone(&Utc)
    } else {
        let naive = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
            .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
            .ok()?;
        Utc.from_utc_datetime(&naive)
    };
    Some(
        utc.with_timezone(&Local)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    )
}

/// A Graph `{dateTime, timeZone}` / Outlook `{DateTime, TimeZone}` object as [`local_time`].
#[must_use]
pub fn local_time_obj(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let s = v
        .get("dateTime")
        .or_else(|| v.get("DateTime"))
        .and_then(Value::as_str)?;
    local_time(s)
}

/// A tool's time argument: RFC 3339 (`2026-05-04T09:00:00+02:00` / `...Z`), a local date-time
/// (`2026-05-04T09:00`, `2026-05-04 09:00`), or a local date (`2026-05-04`, midnight).
pub fn parse_time_arg(s: &str) -> Result<DateTime<Utc>, String> {
    let s = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    let naive = [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
    .or_else(|| {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    })
    .ok_or_else(|| {
        format!("`{s}` is not a date or time; use 2026-05-04, 2026-05-04T09:00 or RFC 3339")
    })?;
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
        .ok_or_else(|| format!("`{s}` does not exist in the local time zone"))
}

/// A UTC instant as the `startDateTime`/`endDateTime` query form (`2026-05-04T07:00:00Z`).
#[must_use]
pub fn query_time(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Percent-encode a query value or path segment.
#[must_use]
pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// A string literal for OData `$filter` (single quotes doubled), unencoded.
#[must_use]
pub fn odata_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The engine's IANA zone name when known (for outputs that name the zone).
#[must_use]
pub fn local_zone_name() -> Option<String> {
    std::env::var("TZ")
        .ok()
        .filter(|z| !z.is_empty())
        .or_else(|| {
            std::fs::read_link("/etc/localtime").ok().and_then(|p| {
                let s = p.to_string_lossy().into_owned();
                s.split("zoneinfo/").nth(1).map(str::to_owned)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_carries_an_offset_and_keeps_the_instant() {
        let s = local_time("2026-05-04T09:00:00.0000000").expect("parses");
        let back = DateTime::parse_from_rfc3339(&s).expect("rfc3339");
        assert_eq!(
            back.with_timezone(&Utc).to_rfc3339(),
            "2026-05-04T09:00:00+00:00"
        );
        assert!(local_time("not a time").is_none());
    }

    #[test]
    fn time_args_accept_dates_local_times_and_rfc3339() {
        assert_eq!(
            parse_time_arg("2026-05-04T09:00:00Z").unwrap().to_rfc3339(),
            "2026-05-04T09:00:00+00:00"
        );
        assert!(parse_time_arg("2026-05-04").is_ok());
        assert!(parse_time_arg("2026-05-04T09:30").is_ok());
        assert!(parse_time_arg("tomorrow").is_err());
    }

    #[test]
    fn outlook_bodies_are_pascal_case_and_graph_bodies_untouched() {
        let v = json!({"toRecipients": [{"emailAddress": {"address": "a@b.com"}}],
                       "@odata.type": "#x", "body": {"contentType": "html"}});
        assert_eq!(for_route(Route::Graph, v.clone()), v);
        assert_eq!(
            for_route(Route::OutlookRest, v),
            json!({"ToRecipients": [{"EmailAddress": {"Address": "a@b.com"}}],
                   "@odata.type": "#x", "Body": {"ContentType": "html"}})
        );
        assert_eq!(enum_for_route(Route::OutlookRest, "html"), "HTML");
        assert_eq!(
            enum_for_route(Route::OutlookRest, "teamsForBusiness"),
            "TeamsForBusiness"
        );
        assert_eq!(enum_for_route(Route::Graph, "tentative"), "tentative");
    }

    #[test]
    fn recipients_accept_names_and_refuse_non_addresses() {
        assert_eq!(
            parse_recipient("Ada Lovelace <ada@contoso.com>").unwrap(),
            (Some("Ada Lovelace".into()), "ada@contoso.com".into())
        );
        assert_eq!(
            parse_recipient(" bob@contoso.com ").unwrap(),
            (None, "bob@contoso.com".into())
        );
        assert!(parse_recipient("Bob").is_err());
        assert!(parse_recipient("a b@contoso.com").is_err());
        assert_eq!(
            recipient_line(&json!({"EmailAddress": {"Name": "Ada", "Address": "ada@c.com"}})),
            Some("Ada <ada@c.com>".into())
        );
    }

    #[test]
    fn a_signin_failure_is_marked_not_retryable() {
        let out = finish(Err(GraphError::SignInRequired {
            reason: "the IdP refused".into(),
            do_not_retry: true,
        }));
        assert!(out.is_error);
        assert_eq!(out.structured.as_ref().unwrap()["retryable"], false);
        assert_eq!(
            out.structured.as_ref().unwrap()["error"],
            "m365_signin_failed"
        );
    }

    #[test]
    fn results_name_the_backend_their_ids_belong_to() {
        let out = finish_on(BackendKind::Direct, Ok(json!({"id": "AAMk"})));
        assert_eq!(out.structured.as_ref().unwrap()["backend"], "direct");
        // A tool that already says (the write tools, by route) keeps its own value.
        let out = finish_on(
            BackendKind::Direct,
            Ok(json!({"id": "x", "backend": "browser"})),
        );
        assert_eq!(out.structured.as_ref().unwrap()["backend"], "browser");
        let out = finish_on(BackendKind::Browser, Ok(json!([1, 2])));
        assert_eq!(out.structured.as_ref().unwrap(), &json!([1, 2]));
        let out = finish_on(BackendKind::Browser, Ok(json!({})));
        assert_eq!(out.structured.as_ref().unwrap()["backend"], "browser");
    }

    #[test]
    fn encodes_query_values_and_odata_literals() {
        assert_eq!(enc("a b&c"), "a%20b%26c");
        assert_eq!(odata_str("O'Brien"), "'O''Brien'");
    }
}
