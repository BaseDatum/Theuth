//! `net_new` (lane `core`): what was seen for the first time since a point in time.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use serde_json::json;

use super::NetmonCtx;
use crate::actor::NewThing;
use crate::cards;
use crate::types::SourceReport;

/// Most rows listed.
const MAX_ROWS: usize = cards::MAX_TABLE_ROWS;

/// `net_new` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetNewArgs {
    /// `today` (default), or an ISO date/time.
    #[serde(default)]
    pub since: Option<String>,
    /// What to list (default `destinations`).
    #[serde(default)]
    pub kind: Option<NewKind>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_new.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NewKind {
    /// Remote hosts/IPs.
    Destinations,
    /// Registrable domains.
    Domains,
    /// Processes that went online.
    Processes,
    /// Countries.
    Countries,
    /// Autonomous systems.
    Asns,
}

/// The `net_new` tool.
pub struct NetNewTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetNewTool {
    const NAME: &'static str = "net_new";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetNewArgs;

    fn description(&self) -> String {
        format!(
            "What started talking to the network for the first time: destinations (remote IPs), domains \
             (registrable, from DNS), processes that went online, countries or ASNs first seen since `since`, each \
             with the first process, bytes since then and threat/user list hits. Answers 'did anything new start \
             talking to the internet today?', 'which new domains did this machine contact this week?'. Args: \
             `since` (`today` default = local midnight, `yesterday`, a window like `24h`/`7d`, or an ISO date/time \
             such as `2026-12-17` or `2026-12-17T09:00:00Z`), `kind` (`destinations` default, `domains`, \
             `processes`, `countries`, `asns`). Knows only what happened while the engine was monitoring (seen-sets \
             are kept 90 days); the result says when history starts after `since`.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetNewArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let since_text = a.since.clone().unwrap_or_else(|| "today".into());
            let since = parse_since(&since_text, chrono::Local::now())?;
            let kind = a.kind.unwrap_or(NewKind::Destinations);
            let ctx = self.ctx.clone();
            let found =
                tokio::task::spawn_blocking(move || new_things(&ctx, since, kind)).await??;
            Ok(render(&since_text, since, kind, found))
        })
        .await
    }
}

/// What [`new_things`] found.
struct Found {
    items: Vec<NewThing>,
    total: usize,
    history_since: Option<i64>,
    src: SourceReport,
}

/// `since` → unix ms: `today` / `yesterday` (local midnight), `<n><s|m|h|d>` ago, an RFC 3339 time, a local
/// `YYYY-MM-DDTHH:MM[:SS]` or a local `YYYY-MM-DD`.
pub fn parse_since(s: &str, now: chrono::DateTime<chrono::Local>) -> anyhow::Result<i64> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone};
    let s = s.trim();
    let midnight = |d: NaiveDate| {
        chrono::Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default())
            .earliest()
            .map(|t| t.timestamp_millis())
    };
    let local = |t: NaiveDateTime| {
        chrono::Local
            .from_local_datetime(&t)
            .earliest()
            .map(|t| t.timestamp_millis())
    };
    let today = now.date_naive();
    let v = match s.to_ascii_lowercase().as_str() {
        "" | "today" => midnight(today),
        "yesterday" => today.pred_opt().and_then(midnight),
        _ => {
            if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
                Some(t.timestamp_millis())
            } else if let Ok(t) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
                local(t)
            } else if let Ok(t) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M") {
                local(t)
            } else if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
                midnight(d)
            } else if let Ok(w) = super::window_ms(s) {
                Some(now.timestamp_millis() - w)
            } else {
                anyhow::bail!(
                    "since `{s}`: use today, yesterday, a window like 24h, or an ISO date/time"
                )
            }
        }
    };
    v.ok_or_else(|| anyhow::anyhow!("since `{s}` is not a valid local time"))
}

fn kind_name(k: NewKind) -> &'static str {
    match k {
        NewKind::Destinations => "destinations",
        NewKind::Domains => "domains",
        NewKind::Processes => "processes",
        NewKind::Countries => "countries",
        NewKind::Asns => "asns",
    }
}

fn new_things(ctx: &NetmonCtx, since: i64, kind: NewKind) -> anyhow::Result<Found> {
    let sk = crate::actor::seen_kind(kind);
    let mut src = SourceReport {
        sources: vec!["netmon.sqlite".into()],
        blind_spots: Vec::new(),
    };
    let run = |s: &crate::store::Store| -> anyhow::Result<(Vec<NewThing>, usize, Option<i64>)> {
        Ok((
            crate::actor::new_since(s, ctx.enrich.as_ref(), since, kind, MAX_ROWS)?,
            s.count_new_since(sk, since)?,
            crate::actor::history_since(s),
        ))
    };
    let (items, total, history_since) = if let Some(h) = &ctx.handle {
        let st = h.status();
        src.sources.extend(st.sources);
        src.blind_spots.extend(st.blind_spots);
        h.with_store(run)
            .unwrap_or_else(|| anyhow::bail!("the netmon store is not available"))?
    } else {
        src.blind_spots.push(
            "the monitor is not running in this process: only what it stored earlier is known"
                .into(),
        );
        let path = crate::store::db_path(&ctx.data_dir);
        if path.exists() {
            run(&crate::store::Store::open(&path)?)?
        } else {
            (Vec::new(), 0, None)
        }
    };
    if matches!(kind, NewKind::Countries | NewKind::Asns) && history_since.is_some() && total == 0 {
        src.blind_spots
            .push("countries and ASNs need the DB-IP database (downloaded on first use)".into());
    }
    Ok(Found {
        items,
        total,
        history_since,
        src,
    })
}

fn when(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| ms.to_string())
}

fn render(since_text: &str, since: i64, kind: NewKind, f: Found) -> ToolOutput {
    let b = platform::fmt::bytes;
    let k = kind_name(kind);
    let mut text = format!("{} new {k} since {since_text} ({}).", f.total, when(since));
    match f.history_since {
        None => text.push_str(" No monitoring history yet: nothing can be called new."),
        Some(h) if h > since => text.push_str(&format!(
            " History starts {}, after `since`: anything first seen before that is not known.",
            when(h)
        )),
        Some(_) => {}
    }
    for t in &f.items {
        text.push_str(&format!("\n- {} — first {}", t.key, when(t.first_seen)));
        if let Some(p) = &t.first_process {
            text.push_str(&format!(" by {p}"));
        }
        if t.bytes_in + t.bytes_out > 0 {
            text.push_str(&format!(", {} in / {} out", b(t.bytes_in), b(t.bytes_out)));
        }
        for h in &t.list_hits {
            text.push_str(&if crate::enrich::lists::is_threat(h) {
                format!(" [on list {} ({})]", h.list, h.licence)
            } else {
                " [public DNS-over-HTTPS resolver]".to_owned()
            });
        }
    }
    let truncated = f.total > f.items.len();
    if truncated {
        text.push_str(&format!(
            "\n… {} more (oldest {MAX_ROWS} listed)",
            f.total - f.items.len()
        ));
    }
    let rows = f.items.iter().map(|t| {
        vec![
            t.key.clone(),
            when(t.first_seen),
            t.first_process.clone().unwrap_or_default(),
            b(t.bytes_in),
            b(t.bytes_out),
            t.list_hits
                .iter()
                .map(|h| h.list.clone())
                .collect::<Vec<_>>()
                .join(", "),
        ]
    });
    let mut parts = vec![cards::table(
        &[k, "first seen", "first process", "in", "out", "lists"],
        rows,
    )];
    if matches!(kind, NewKind::Countries | NewKind::Asns) {
        parts.push(cards::attribution());
    }
    let card = cards::card(&format!("New {k} since {since_text}"), parts);
    super::output(
        text,
        json!({
            "kind": k,
            "since": since,
            "total": f.total,
            "items": f.items,
            "truncated": truncated,
            "history_since": f.history_since,
        }),
        Some(card),
        &f.src,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn since_forms() {
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 17, 15, 30, 0)
            .unwrap();
        let midnight = chrono::Local
            .with_ymd_and_hms(2026, 12, 17, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(parse_since("today", now).unwrap(), midnight);
        assert_eq!(parse_since("2026-12-17", now).unwrap(), midnight);
        assert_eq!(
            parse_since("yesterday", now).unwrap(),
            midnight - 86_400_000
        );
        assert_eq!(
            parse_since("2h", now).unwrap(),
            now.timestamp_millis() - 7_200_000
        );
        assert_eq!(
            parse_since("2026-12-17T10:00:00Z", now).unwrap(),
            1_797_501_600_000
        );
        assert!(parse_since("last tuesday", now).is_err());
    }

    #[test]
    fn render_says_when_history_starts_late() {
        let f = Found {
            items: vec![NewThing {
                kind: "domain".into(),
                key: "example.com".into(),
                first_seen: 2_000,
                last_seen: 3_000,
                first_process: Some("curl".into()),
                bytes_in: 10,
                bytes_out: 0,
                list_hits: vec![],
            }],
            total: 1,
            history_since: Some(1_000),
            src: SourceReport::default(),
        };
        let out = render("today", 0, NewKind::Domains, f);
        assert!(out.content.contains("History starts"), "{}", out.content);
        assert!(
            out.content.contains("example.com") && out.content.contains("by curl"),
            "{}",
            out.content
        );
        let v = out.structured.unwrap();
        assert_eq!(v["items"][0]["key"], "example.com");
        surface::parse(&v["card"].to_string()).unwrap();
    }
}
