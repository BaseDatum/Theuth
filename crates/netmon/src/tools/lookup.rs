//! `net_lookup` (lane `enrich`): everything known locally about IPs, domains, CIDRs and ASNs.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::NetmonCtx;
use crate::cards::{self, Tone};
use crate::enrich::lists::is_threat;
use crate::enrich::{Enricher, LookupOpts, LookupResult, Target, rdap};
use crate::store::{SeenKind, Store};
use crate::types::{ListHit, SourceReport};

/// Most targets per call.
pub const MAX_TARGETS: usize = 32;
/// Most list-hit alerts on a card (the table has them all).
const MAX_ALERTS: usize = 5;

/// `net_lookup` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetLookupArgs {
    /// What to look up: IPs, domains, CIDRs or ASNs (`AS123`).
    pub targets: Vec<String>,
    /// Reverse-resolve IPs through the OS resolver (default true).
    #[serde(default)]
    pub rdns: Option<bool>,
    /// Also query RDAP (sends the targets out of this machine; default false).
    #[serde(default)]
    pub whois: Option<bool>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// The `net_lookup` tool.
pub struct NetLookupTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetLookupTool {
    const NAME: &'static str = "net_lookup";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetLookupArgs;

    fn description(&self) -> String {
        format!(
            "Look up IPs, domains, CIDRs or ASNs (`AS13335`): reverse DNS, forward answers, country, ASN and AS \
             name, private/bogon scope, service guesses, threat list hits with each list's licence, first/last \
             seen here and the processes that contacted it. Local data only, unless `whois` is true: then the \
             target is sent to RDAP and the result says so.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetLookupArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let ctx = self.ctx.clone();
            Ok(run_lookup(self.ctx.enrich.clone(), &a, move |rs| seen_here(&ctx, rs)).await)
        })
        .await
    }
}

/// Fill `seen_here` of IP and domain results from the netmon store (the running actor's, else the file);
/// `false` when this engine has no store yet.
fn seen_here(ctx: &NetmonCtx, results: &mut [LookupResult]) -> bool {
    let fill = |s: &Store, results: &mut [LookupResult]| {
        for r in results.iter_mut().filter(|r| r.error.is_none()) {
            let key = match r.kind.as_str() {
                "ip" => r
                    .addresses
                    .first()
                    .map(|a| (SeenKind::Ip, a.ip.to_string())),
                "domain" => r.registrable_domain.clone().map(|d| (SeenKind::Domain, d)),
                _ => None,
            };
            if let Some((kind, key)) = key {
                r.seen_here = s.seen_summary(kind, &key).ok().flatten();
            }
        }
    };
    if let Some(h) = &ctx.handle {
        return h.with_store(|s| fill(s, results)).is_some();
    }
    let path = crate::store::db_path(&ctx.data_dir);
    match path.exists().then(|| Store::open(&path)) {
        Some(Ok(s)) => {
            fill(&s, results);
            true
        }
        _ => false,
    }
}

/// The body of `net_lookup` over `en`; `seen` fills [`LookupResult::seen_here`] and says whether a store was
/// there to ask.
pub async fn run_lookup(
    en: Arc<Enricher>,
    a: &NetLookupArgs,
    seen: impl FnOnce(&mut [LookupResult]) -> bool + Send + 'static,
) -> ToolOutput {
    let mut targets: Vec<String> = Vec::new();
    for t in &a.targets {
        let t = t.trim().to_owned();
        if !t.is_empty() && !targets.contains(&t) {
            targets.push(t);
        }
    }
    if targets.is_empty() {
        return super::unavailable(
            "no targets given",
            Some("pass targets: [\"1.1.1.1\", \"example.com\", \"AS13335\"]"),
            json!({}),
        );
    }
    let dropped = targets.len().saturating_sub(MAX_TARGETS);
    targets.truncate(MAX_TARGETS);
    let opts = LookupOpts {
        rdns: a.rdns.unwrap_or(true),
    };
    let whois = a.whois.unwrap_or(false);

    let handles: Vec<_> = targets
        .iter()
        .map(|t| {
            let (en, t) = (en.clone(), t.clone());
            tokio::task::spawn_blocking(move || en.lookup(&t, opts))
        })
        .collect();
    let mut results = Vec::with_capacity(handles.len());
    for (h, t) in handles.into_iter().zip(&targets) {
        results.push(
            h.await
                .unwrap_or_else(|e| LookupResult::failed(t, format!("lookup failed: {e}"))),
        );
    }
    if whois {
        for r in &mut results {
            if let Ok(t) = Target::parse(&r.target) {
                r.rdap = Some(rdap::query(&t, &r.target).await);
            }
        }
    }
    let history = tokio::task::spawn_blocking(move || {
        let ok = seen(&mut results);
        (results, ok)
    })
    .await;
    let (results, history) = match history {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(format!("lookup failed: {e}")),
    };
    render(&en, &results, opts, whois, dropped, history)
}

fn hits_text(r: &LookupResult) -> String {
    let (threats, doh): (Vec<&ListHit>, Vec<&ListHit>) =
        r.all_hits().into_iter().partition(|h| is_threat(h));
    let mut parts = Vec::new();
    if !threats.is_empty() {
        let hits: Vec<String> = threats
            .iter()
            .map(|h| format!("{} lists {} ({})", h.list, h.entry, h.licence))
            .collect();
        parts.push(format!("LIST HIT: {}", hits.join("; ")));
    }
    if let Some(h) = doh.first() {
        parts.push(format!(
            "a public DNS-over-HTTPS resolver ({} list, {})",
            h.list, h.licence
        ));
    }
    if parts.is_empty() {
        "no list hits".into()
    } else {
        parts.join("; ")
    }
}

fn scope_name(s: crate::types::AddrScope) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn addr_line(a: &crate::enrich::AddrReport) -> String {
    let e = &a.enrichment;
    let mut parts = vec![scope_name(e.scope)];
    if let Some(c) = &e.country {
        parts.push(c.clone());
    }
    if let Some(n) = e.asn {
        parts.push(match &e.as_name {
            Some(name) => format!("AS{n} {name:?}"),
            None => format!("AS{n}"),
        });
    }
    if let Some(r) = &e.rdns {
        parts.push(format!("rDNS {r:?}"));
    }
    format!("{} ({})", a.ip, parts.join(", "))
}

fn when(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map_or_else(
        || ms.to_string(),
        |t| t.format("%Y-%m-%d %H:%M").to_string(),
    )
}

fn seen_text(r: &LookupResult, history: bool) -> Option<String> {
    if !history || r.error.is_some() || !matches!(r.kind.as_str(), "ip" | "domain") {
        return None;
    }
    let Some(s) = &r.seen_here else {
        return Some("never seen on this engine".into());
    };
    let mut t = format!("seen here {} … {}", when(s.first_seen), when(s.last_seen));
    if let Some(p) = &s.first_process {
        t.push_str(&format!(", first by {p}"));
    }
    if !s.processes.is_empty() {
        t.push_str(&format!(", contacted by {}", s.processes.join(", ")));
    }
    Some(t)
}

fn render(
    en: &Enricher,
    results: &[LookupResult],
    opts: LookupOpts,
    whois: bool,
    dropped: usize,
    history: bool,
) -> ToolOutput {
    let geo = en.geo().status();
    let provider = en.geo().provider();
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let mut alerts = Vec::new();
    for r in results {
        let head = match (&r.error, r.kind.as_str()) {
            (Some(e), _) => format!("{}: {e}", r.target),
            (None, "domain") => {
                let addrs: Vec<String> = r.addresses.iter().map(addr_line).collect();
                format!(
                    "{} (registrable {}) → {}",
                    r.target,
                    r.registrable_domain.as_deref().unwrap_or("?"),
                    if addrs.is_empty() {
                        "no addresses".into()
                    } else {
                        addrs.join("; ")
                    }
                )
            }
            (None, "cidr") => {
                let n = r.network.as_ref();
                format!(
                    "{} ({} network, {} addresses; network address {})",
                    r.target,
                    n.map(|n| scope_name(n.scope)).unwrap_or_default(),
                    n.map_or("?", |n| n.addresses.as_str()),
                    r.addresses.first().map(addr_line).unwrap_or_default()
                )
            }
            (None, "asn") => match &r.asn {
                Some(a) => match &a.as_name {
                    Some(name) => format!(
                        "AS{} {name:?}: {} prefixes{}",
                        a.asn,
                        a.prefix_count,
                        if a.prefixes.is_empty() {
                            String::new()
                        } else {
                            format!(
                                " (e.g. {})",
                                a.prefixes
                                    .iter()
                                    .take(5)
                                    .cloned()
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        }
                    ),
                    None => format!("AS{}: not in the ASN database", a.asn),
                },
                None => r.target.clone(),
            },
            _ => r
                .addresses
                .first()
                .map(addr_line)
                .unwrap_or_else(|| r.target.clone()),
        };
        let mut line = format!("- {head}; {}", hits_text(r));
        if let Some(s) = seen_text(r, history) {
            line.push_str(&format!("; {s}"));
        }
        for n in &r.notes {
            line.push_str(&format!(" [{n}]"));
        }
        lines.push(line);
        if let Some(rd) = &r.rdap {
            let body = match (&rd.summary, &rd.error) {
                (Some(s), _) => s.to_string(),
                (None, Some(e)) => e.clone(),
                _ => String::new(),
            };
            lines.push(format!("  {}: {body}", rd.title));
            alerts.push(cards::alert(
                Tone::Info,
                &rd.title,
                &body.chars().take(400).collect::<String>(),
            ));
        }
        let hit_cell = |h: &[crate::types::ListHit]| {
            h.iter()
                .map(|h| format!("{}: {}", h.list, h.entry))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if r.addresses.is_empty() {
            let hits: Vec<crate::types::ListHit> = r.all_hits().into_iter().cloned().collect();
            let (asn, name) = r.asn.as_ref().map_or((String::new(), String::new()), |a| {
                (
                    format!("AS{}", a.asn),
                    a.as_name.clone().unwrap_or_default(),
                )
            });
            rows.push(vec![
                r.target.clone(),
                String::new(),
                String::new(),
                String::new(),
                asn,
                name,
                String::new(),
                hit_cell(&hits),
            ]);
        }
        for a in &r.addresses {
            let e = &a.enrichment;
            let mut hits = r.domain_hits.clone();
            hits.extend(e.list_hits.iter().cloned());
            if let Some(n) = &r.network {
                hits.extend(n.list_hits.iter().cloned());
            }
            rows.push(vec![
                r.target.clone(),
                a.ip.to_string(),
                scope_name(e.scope),
                e.country.clone().unwrap_or_default(),
                e.asn.map(|n| format!("AS{n}")).unwrap_or_default(),
                e.as_name.clone().unwrap_or_default(),
                e.rdns.clone().unwrap_or_default(),
                hit_cell(&hits),
            ]);
        }
        for h in r.all_hits().into_iter().filter(|h| is_threat(h)) {
            if alerts.len() < MAX_ALERTS {
                let msg = format!(
                    "{} lists {} for {} (licence: {})",
                    h.list, h.entry, r.target, h.licence
                );
                alerts.push(cards::alert(Tone::Error, "Threat list hit", &msg));
            }
        }
    }
    let total_hits: usize = results
        .iter()
        .map(|r| r.all_hits().into_iter().filter(|h| is_threat(h)).count())
        .sum();
    let shows_geo = results.iter().any(LookupResult::shows_geo);
    if shows_geo {
        lines.push(format!(
            "Country/ASN: {} ({}).",
            provider.attribution(),
            provider.licence()
        ));
    }
    if dropped > 0 {
        lines.push(format!(
            "{dropped} more targets were not looked up (at most {MAX_TARGETS} per call)."
        ));
    }
    let mut parts = vec![cards::table(
        &[
            "target",
            "address",
            "scope",
            "country",
            "ASN",
            "AS name",
            "rDNS",
            "list hits",
        ],
        rows,
    )];
    parts.extend(alerts);
    if shows_geo {
        parts.push(json!({"type": "Text", "props": {"text": provider.attribution()}}));
    }
    let title = if total_hits > 0 {
        format!("Lookup — {total_hits} list hit(s)")
    } else {
        "Lookup".to_owned()
    };
    let card = cards::card(&title, parts);

    let mut sources = Vec::new();
    if en.geo().ready() {
        sources.push(match provider {
            crate::enrich::geo::Provider::Dbip => "dbip_lite_mmdb",
            crate::enrich::geo::Provider::Geolite2 => "geolite2_mmdb",
        });
    }
    let lists_loaded: Vec<String> = en
        .lists()
        .list()
        .into_iter()
        .filter(|l| l.enabled && l.entries.is_some())
        .map(|l| l.id)
        .collect();
    if !lists_loaded.is_empty() {
        sources.push("threat_lists");
    }
    if opts.rdns || results.iter().any(|r| r.kind == "domain") {
        sources.push("os_resolver");
    }
    if whois {
        sources.push("rdap");
    }
    let mut blind = Vec::new();
    if history {
        sources.push("netmon_store");
    } else {
        blind.push("no netmon history on this engine yet: first/last seen here and contacting processes unknown".to_owned());
    }
    if !en.geo().ready() {
        blind.push("no geo database loaded: country/ASN unknown".into());
    }
    if lists_loaded.is_empty() {
        blind.push("no threat list downloaded yet: list hits unknown".into());
    }
    let report = SourceReport {
        sources: sources.into_iter().map(str::to_owned).collect(),
        blind_spots: blind,
    };
    let mut content = lines.join("\n");
    if whois {
        content.push_str(
            "\nRDAP: the targets above were sent to rdap.org (and the registry it redirects to).",
        );
    }
    let fields = json!({
        "results": results,
        "lists_used": lists_loaded,
        "geo": {
            "provider": provider,
            "versions": geo.databases.iter().map(|d| json!({"edition": d.edition, "version": d.version})).collect::<Vec<Value>>(),
            "attribution": provider.attribution(),
            "licence": provider.licence(),
        },
    });
    super::output(content, fields, Some(card), &report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lookup_tool_reports_geo_hits_and_attribution_offline() {
        let dir = tempfile::tempdir().unwrap();
        let en = Arc::new(crate::enrich::tests::fixture(dir.path()));
        let a = NetLookupArgs {
            targets: vec![
                "8.8.8.8".into(),
                "1.1.1.1".into(),
                "AS13335".into(),
                "10.0.0.0/8".into(),
                "bad target!".into(),
            ],
            rdns: Some(false),
            ..NetLookupArgs::default()
        };
        let out = run_lookup(en, &a, |_| false).await;
        assert!(!out.is_error);
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true);
        let r = &v["results"];
        assert_eq!(r[0]["addresses"][0]["country"], "US");
        assert_eq!(r[0]["addresses"][0]["list_hits"][0]["list"], "feodo");
        assert_eq!(r[1]["addresses"][0]["as_name"], "Cloudflare, Inc.");
        assert_eq!(r[2]["asn"]["as_name"], "Cloudflare, Inc.");
        assert_eq!(r[3]["network"]["scope"], "private");
        assert_eq!(r[4]["kind"], "invalid");
        assert!(
            out.content
                .contains("LIST HIT: feodo lists 8.8.8.8 (CC0-1.0)"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("IP geolocation by DB-IP.com"),
            "{}",
            out.content
        );
        assert_eq!(v["geo"]["attribution"], "IP geolocation by DB-IP.com");
        assert!(
            v["sources"]
                .as_array()
                .unwrap()
                .contains(&json!("dbip_lite_mmdb"))
        );
        let card = v["card"].to_string();
        assert!(surface::parse(&card).is_ok(), "{card}");
        assert!(card.contains("Threat list hit") && card.contains("IP geolocation by DB-IP.com"));
    }

    #[tokio::test]
    async fn empty_targets_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let en = Arc::new(crate::enrich::tests::fixture(dir.path()));
        let out = run_lookup(en, &NetLookupArgs::default(), |_| false).await;
        assert_eq!(out.structured.unwrap()["available"], false);
    }
}
