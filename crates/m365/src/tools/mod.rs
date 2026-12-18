//! The Microsoft 365 tool families (CONTRACT.md §3). Each family module exposes
//! `pub fn tools() -> Vec<ToolSpec>`; [`all`] concatenates them and the plugin registers the result,
//! so a tool added to a family's list needs no other wiring. Tools fetch the engine's
//! [`GraphClient`] at call time with [`client`] and do their work in a plain
//! `async fn(&GraphClient, Args) -> Result<Value, GraphError>` that tests drive with a wiremock
//! client; [`finish`] turns that result into the model's output.

pub mod calendar;
pub mod files;
pub mod mail;
pub mod people;
pub mod teams;

use std::sync::Arc;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;

use crate::client::{GraphClient, GraphError};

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
    finish(crate::alert::WAITER.scope(waiter, f(c)).await)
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
        Err(e) => ::tools::ToolOutput::err(e.user_message()),
    }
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
    fn encodes_query_values_and_odata_literals() {
        assert_eq!(enc("a b&c"), "a%20b%26c");
        assert_eq!(odata_str("O'Brien"), "'O''Brien'");
    }
}
