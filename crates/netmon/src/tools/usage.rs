//! `net_usage` (lane `core`): top talkers over a window, from the actor's rollups.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;

use serde_json::json;

use super::NetmonCtx;
use crate::actor::report::{self, UsageQuery, UsageReport};
use crate::cards;
use crate::types::SourceReport;

/// `net_usage` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetUsageArgs {
    /// Window ending now: `1m`, `5m` (default), `1h`, `24h`, `7d`, `30d`, or any `<n><s|m|h|d>`.
    #[serde(default)]
    pub window: Option<String>,
    /// How to group (default `process`).
    #[serde(default)]
    pub group_by: Option<UsageGroup>,
    /// How many groups to list (default 10).
    #[serde(default)]
    pub top: Option<u32>,
    /// Count received, sent or both (default both).
    #[serde(default)]
    pub direction: Option<Direction>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_usage.group_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroup {
    /// By process.
    Process,
    /// By remote host.
    Host,
    /// By registrable domain.
    Domain,
    /// By remote country.
    Country,
    /// By remote autonomous system.
    Asn,
    /// By service (port).
    Service,
    /// By network interface.
    Interface,
}

/// `net_usage.direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Received.
    In,
    /// Sent.
    Out,
    /// Both.
    Both,
}

/// The `net_usage` tool.
pub struct NetUsageTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetUsageTool {
    const NAME: &'static str = "net_usage";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetUsageArgs;

    fn description(&self) -> String {
        format!(
            "What is using the network: top talkers over a window ending now, with bytes in/out, share and average \
             rate, plus a per-bucket series for a chart. Answers 'what is using my bandwidth?', 'which app uploaded \
             the most today?', 'which countries/ASNs do I talk to most?'. Args: `window` (`1m`…`30d`, default \
             `5m`; up to 10 minutes at 1 s resolution, longer windows from 1-minute history), `group_by` \
             (`process` default, `interface`, or the per-remote groups `host`, `domain`, `country`, `asn`, \
             `service`, which need per-connection byte counters from this OS), `top` (default 10, max 200), \
             `direction` (`in`, `out`, `both` default; ranks and charts that direction). History starts when the \
             engine started monitoring; the result says when it covers less than the window (`covered_secs`). For \
             what is connected right now use net_connections; for first-time destinations use net_new.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetUsageArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let window_text = a.window.clone().unwrap_or_else(|| "5m".into());
            let window = super::window_ms(&window_text)?;
            let group = a.group_by.unwrap_or(UsageGroup::Process);
            let direction = a.direction.unwrap_or(Direction::Both);
            let top = a.top.unwrap_or(10).clamp(1, cards::MAX_TABLE_ROWS as u32) as usize;
            let ctx = self.ctx.clone();
            let (r, src) = tokio::task::spawn_blocking(move || {
                usage_report(&ctx, window, group, direction, top)
            })
            .await??;
            Ok(render(&window_text, &r, src))
        })
        .await
    }
}

/// The report from the running actor, else from `netmon.sqlite` alone (one-shot: no actor in this process).
fn usage_report(
    ctx: &NetmonCtx,
    window: i64,
    group: UsageGroup,
    direction: Direction,
    top: usize,
) -> anyhow::Result<(UsageReport, SourceReport)> {
    let mut src = SourceReport::default();
    if let Some(h) = &ctx.handle {
        let st = h.status();
        src.sources = st.sources;
        src.blind_spots = st.blind_spots;
        let r = h.usage(window, group, direction, top);
        if r.window_secs > 600 {
            src.sources.push("netmon.sqlite".into());
        }
        return Ok((r, src));
    }
    let now = crate::actor::now_ms();
    let path = crate::store::db_path(&ctx.data_dir);
    src.blind_spots.push(
        "the monitor is not running in this process: only the stored 1-minute history is shown, not the last \
         unfinished minute"
            .into(),
    );
    let (samples, history) = if path.exists() {
        src.sources.push("netmon.sqlite".into());
        let store = crate::store::Store::open(&path)?;
        let rows = store.rollups(report::group_kind(group), now - window, now)?;
        let samples: Vec<report::Sample> = rows
            .into_iter()
            .map(|r| report::Sample {
                ts: r.ts,
                key: r.key,
                bytes_in: r.bytes_in,
                bytes_out: r.bytes_out,
            })
            .collect();
        (samples, crate::actor::history_since(&store))
    } else {
        (Vec::new(), None)
    };
    let covered = history.map(|h| (now - h).clamp(0, window)).unwrap_or(0);
    let q = UsageQuery {
        now,
        window_ms: window,
        covered_ms: covered,
        resolution_ms: 60_000,
        group,
        direction,
        top,
    };
    Ok((report::usage(q, &samples), src))
}

fn fmt_rate(bps: f64) -> String {
    format!("{}/s", platform::fmt::bytes(bps.round() as u64))
}

fn render(window: &str, r: &UsageReport, mut src: SourceReport) -> ToolOutput {
    let b = platform::fmt::bytes;
    let per_remote = !matches!(r.group_by.as_str(), "process" | "interface");
    if per_remote && r.rows.is_empty() {
        src.blind_spots.push(
            "no per-connection byte counters were seen, so bytes cannot be split by host, domain, country, ASN or \
             service here; group by process or interface"
                .into(),
        );
    }
    let mut text = format!(
        "Network usage, last {window} by {} ({}): {} in, {} out.",
        r.group_by,
        r.direction,
        b(r.total_in),
        b(r.total_out)
    );
    if r.covered_secs < r.window_secs {
        text.push_str(&format!(
            " Monitoring covers only the last {} of the {window} asked.",
            report::ago(r.covered_secs as i64 * 1_000).trim_start_matches('-')
        ));
    }
    if r.rows.is_empty() {
        text.push_str(" No traffic recorded in this window.");
    }
    for (i, row) in r.rows.iter().enumerate() {
        text.push_str(&format!(
            "\n{}. {} — {} in, {} out ({:.0}%, {})",
            i + 1,
            row.key,
            b(row.bytes_in),
            b(row.bytes_out),
            row.share * 100.0,
            fmt_rate(row.rate_bps)
        ));
    }
    if let Some(o) = &r.others {
        text.push_str(&format!(
            "\n{} — {} in, {} out",
            o.key,
            b(o.bytes_in),
            b(o.bytes_out)
        ));
    }
    let top = r
        .rows
        .first()
        .map(|t| format!("{} {:.0}%", t.key, t.share * 100.0))
        .unwrap_or_else(|| "—".into());
    let mut parts = vec![
        cards::metric_grid(&[
            ("Down", b(r.total_in)),
            ("Up", b(r.total_out)),
            ("Top", top),
            (
                "Covered",
                report::ago(r.covered_secs as i64 * 1_000)
                    .trim_start_matches('-')
                    .to_owned(),
            ),
        ]),
        cards::table(
            &["#", r.group_by.as_str(), "in", "out", "share", "rate"],
            r.rows.iter().enumerate().map(|(i, row)| {
                vec![
                    (i + 1).to_string(),
                    row.key.clone(),
                    b(row.bytes_in),
                    b(row.bytes_out),
                    format!("{:.0}%", row.share * 100.0),
                    fmt_rate(row.rate_bps),
                ]
            }),
        ),
    ];
    if !r.series.series.is_empty() {
        let series: Vec<(&str, Vec<f64>)> = r
            .series
            .series
            .iter()
            .map(|l| (l.name.as_str(), l.values.clone()))
            .collect();
        parts.push(cards::area_chart(
            &format!("Bytes per {} s ({})", r.series.bin_secs, r.direction),
            "B",
            &r.series.labels,
            &series,
        ));
    }
    if matches!(r.group_by.as_str(), "country" | "asn") {
        parts.push(cards::attribution());
    }
    let card = cards::card(
        &format!("Network usage — last {window} by {}", r.group_by),
        parts,
    );
    let mut fields = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
    fields["window"] = json!(window);
    super::output(text, fields, Some(card), &src)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::report::{SeriesLine, UsageRow, UsageSeries};

    #[test]
    fn render_reports_short_history_and_validates() {
        let r = UsageReport {
            window_secs: 3_600,
            covered_secs: 120,
            resolution: "1m".into(),
            group_by: "country".into(),
            direction: "both".into(),
            total_in: 2_000,
            total_out: 100,
            rows: vec![UsageRow {
                key: "US".into(),
                bytes_in: 2_000,
                bytes_out: 100,
                share: 1.0,
                rate_bps: 17.5,
            }],
            others: None,
            series: UsageSeries {
                bin_secs: 60,
                labels: vec!["-2m".into(), "-1m".into()],
                series: vec![SeriesLine {
                    name: "US".into(),
                    values: vec![1_000.0, 1_100.0],
                }],
            },
        };
        let out = render("1h", &r, SourceReport::default());
        assert!(
            out.content.contains("covers only the last 2m of the 1h"),
            "{}",
            out.content
        );
        assert!(out.content.contains("1. US"), "{}", out.content);
        let v = out.structured.unwrap();
        assert_eq!(v["rows"][0]["key"], "US");
        assert_eq!(v["covered_secs"], 120);
        let card = v["card"].to_string();
        assert!(card.contains(cards::DBIP_ATTRIBUTION));
        surface::parse(&card).unwrap();
    }

    #[test]
    fn empty_per_remote_group_says_why() {
        let r = report::usage(
            UsageQuery {
                now: 0,
                window_ms: 60_000,
                covered_ms: 60_000,
                resolution_ms: 1_000,
                group: UsageGroup::Host,
                direction: Direction::Both,
                top: 10,
            },
            &[],
        );
        let v = render("1m", &r, SourceReport::default())
            .structured
            .unwrap();
        assert!(
            v["blind_spots"][0]
                .as_str()
                .unwrap()
                .contains("per-connection byte counters"),
            "{v}"
        );
    }
}
