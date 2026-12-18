//! `net_lists` (lane `enrich`): the threat and user lists used for list hits, and the geo databases.

use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use super::NetmonCtx;
use crate::cards::{self, Tone};
use crate::enrich::Enricher;
use crate::enrich::geo::GeoUpdate;
use crate::enrich::lists::{self, ListView, UpdateReport};
use crate::types::SourceReport;

/// `list` value that means the geo databases (for `update`).
pub const GEO: &str = "geo";

/// `net_lists` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetListsArgs {
    /// What to do.
    pub action: ListsAction,
    /// List name (for enable, disable, update one; `geo` updates the country/ASN databases).
    #[serde(default)]
    pub list: Option<String>,
    /// Absolute path of a text file (for add_file).
    #[serde(default)]
    pub path: Option<String>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_lists.action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ListsAction {
    /// Show every list.
    #[default]
    List,
    /// Turn a list on (downloads it).
    Enable,
    /// Turn a list off.
    Disable,
    /// Download enabled lists (or `list`) again.
    Update,
    /// Add a local file as a user list.
    AddFile,
}

/// The `net_lists` tool.
pub struct NetListsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetListsTool {
    const NAME: &'static str = "net_lists";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetListsArgs;

    fn description(&self) -> String {
        format!(
            "Threat and user lists behind list hits: `list` shows each with source, licence, size, age and whether it \
             is enabled; `enable`/`disable` one by name; `update` downloads enabled lists again; `add_file` adds \
             a local text file of IPs, CIDRs and domains as a user list. Lists that need a key (URLhaus, \
             ThreatFox) use the user's own key from the vault.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetListsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            Ok(run_lists(&self.ctx.enrich, &a).await)
        })
        .await
    }
}

fn age(fetched_ms: Option<i64>) -> String {
    let Some(t) = fetched_ms else {
        return "never".into();
    };
    let s = (chrono::Utc::now().timestamp_millis() - t).max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86_400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

fn report_line(r: &UpdateReport) -> String {
    let mut s = format!("{}: {}", r.id, r.status);
    if let Some(n) = r.entries {
        s.push_str(&format!(", {n} entries"));
    }
    if let (Some(a), Some(d)) = (r.added, r.removed) {
        s.push_str(&format!(" (+{a} / -{d})"));
    }
    if let Some(n) = r.invalid_lines {
        s.push_str(&format!(", {n} unreadable lines"));
    }
    if let Some(e) = &r.error {
        s.push_str(&format!(" — {e}"));
    }
    s
}

fn geo_line(u: &GeoUpdate) -> String {
    let mut s = format!("geo {:?} ({:?}): {}", u.edition, u.provider, u.status).to_lowercase();
    if let Some(v) = &u.version {
        s.push_str(&format!(" {v}"));
    }
    if let Some(e) = &u.error {
        s.push_str(&format!(" — {e}"));
    }
    s
}

fn lists_table(views: &[ListView]) -> serde_json::Value {
    cards::table(
        &[
            "list",
            "enabled",
            "entries",
            "age",
            "licence",
            "attribution",
        ],
        views.iter().map(|v| {
            vec![
                v.id.clone(),
                if v.enabled { "on".into() } else { "off".into() },
                v.entries.map(|n| n.to_string()).unwrap_or_default(),
                age(v.fetched),
                v.licence.clone(),
                v.attribution.clone(),
            ]
        }),
    )
}

/// The body of `net_lists` over `en`.
pub async fn run_lists(en: &Arc<Enricher>, a: &NetListsArgs) -> ToolOutput {
    let report = SourceReport {
        sources: vec!["netmon_lists".into()],
        blind_spots: vec![],
    };
    let list = a.list.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match a.action {
        ListsAction::List => render_list(en, Vec::new(), Vec::new(), &report),
        ListsAction::Enable | ListsAction::Disable => {
            let on = a.action == ListsAction::Enable;
            let Some(id) = list else {
                return super::unavailable(
                    "`list` is required",
                    Some("net_lists action=list shows the ids"),
                    json!({}),
                );
            };
            if let Err(e) = en.lists().set_enabled(id, on).await {
                return super::unavailable(&e, None, json!({"list": id}));
            }
            let updates = if on {
                en.lists().update(Some(id), false).await
            } else {
                Vec::new()
            };
            render_list(en, updates, Vec::new(), &report)
        }
        ListsAction::Update => {
            let (updates, geo) = match list {
                Some(GEO) => (Vec::new(), en.geo().update(true).await),
                Some(id) => (en.lists().update(Some(id), true).await, Vec::new()),
                None => (
                    en.lists().update(None, true).await,
                    en.geo().update(false).await,
                ),
            };
            render_list(en, updates, geo, &report)
        }
        ListsAction::AddFile => {
            let Some(path) = a.path.as_deref() else {
                return super::unavailable("`path` is required for add_file", None, json!({}));
            };
            match en.lists().add_file(std::path::Path::new(path)).await {
                Ok(r) => render_list(en, vec![r], Vec::new(), &report),
                Err(e) => super::unavailable(&e, None, json!({"path": path})),
            }
        }
    }
}

fn render_list(
    en: &Enricher,
    updates: Vec<UpdateReport>,
    geo_updates: Vec<GeoUpdate>,
    report: &SourceReport,
) -> ToolOutput {
    let views = en.lists().list();
    let geo = en.geo().status();
    let mut lines = Vec::new();
    for u in &updates {
        lines.push(report_line(u));
    }
    for g in &geo_updates {
        lines.push(geo_line(g));
    }
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push("Lists (id · on/off · entries · age · licence · attribution):".into());
    for v in &views {
        let mut l = format!(
            "- {} · {} · {} · {} · {} · {}",
            v.id,
            if v.enabled { "on" } else { "off" },
            v.entries.map_or_else(|| "-".into(), |n| n.to_string()),
            age(v.fetched),
            v.licence,
            v.attribution
        );
        if v.keyed && v.has_key != Some(true) {
            l.push_str(&format!(
                " · needs your key in the vault as {}",
                v.key_secret.as_deref().unwrap_or("?")
            ));
        }
        if let Some(n) = &v.note {
            l.push_str(&format!(" · {n}"));
        }
        if let Some(e) = &v.error {
            l.push_str(&format!(" · last error: {e}"));
        }
        lines.push(l);
    }
    let dbs: Vec<String> = geo
        .databases
        .iter()
        .map(|d| format!("{:?} {} ({})", d.edition, d.version, d.file).to_lowercase())
        .collect();
    lines.push(format!(
        "Geo databases: {} — {} ({}){}",
        if dbs.is_empty() {
            "none downloaded yet".to_owned()
        } else {
            dbs.join(", ")
        },
        geo.attribution,
        geo.licence,
        if geo.downloading {
            "; downloading now"
        } else {
            ""
        }
    ));

    let mut parts = vec![lists_table(&views)];
    if !updates.is_empty() || !geo_updates.is_empty() {
        let rows = updates
            .iter()
            .map(|u| {
                vec![
                    u.id.clone(),
                    u.status.clone(),
                    u.entries.map(|n| n.to_string()).unwrap_or_default(),
                    u.added.map(|n| format!("+{n}")).unwrap_or_default(),
                    u.removed.map(|n| format!("-{n}")).unwrap_or_default(),
                ]
            })
            .chain(geo_updates.iter().map(|g| {
                vec![
                    format!("geo {:?}", g.edition).to_lowercase(),
                    g.status.clone(),
                    g.version.clone().unwrap_or_default(),
                    String::new(),
                    String::new(),
                ]
            }));
        parts.insert(
            0,
            cards::table(
                &["updated", "status", "entries", "added", "removed"],
                rows.collect::<Vec<_>>(),
            ),
        );
    }
    for u in updates.iter().filter(|u| u.error.is_some()).take(4) {
        let tone = if u.status == "needs_key" {
            Tone::Warning
        } else {
            Tone::Error
        };
        parts.push(cards::alert(
            tone,
            &u.id,
            u.error.as_deref().unwrap_or_default(),
        ));
    }
    for g in geo_updates.iter().filter(|g| g.error.is_some()) {
        parts.push(cards::alert(
            Tone::Error,
            "geo database",
            g.error.as_deref().unwrap_or_default(),
        ));
    }
    parts.push(json!({"type": "Text", "props": {"text": format!("{} ({})", geo.attribution, geo.licence)}}));
    let card = cards::card("Network lists", parts);
    let key_hints: Vec<String> = updates
        .iter()
        .filter(|u| u.status == "needs_key")
        .filter_map(|u| lists::def(&u.id).and_then(lists::key_hint))
        .collect();
    let fields = json!({
        "lists": views,
        "updates": updates,
        "geo": geo,
        "geo_updates": geo_updates,
        "key_hints": key_hints,
        "dir": en.lists().dir().display().to_string(),
    });
    super::output(lines.join("\n"), fields, Some(card), report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(action: ListsAction, list: Option<&str>) -> NetListsArgs {
        NetListsArgs {
            action,
            list: list.map(str::to_owned),
            ..NetListsArgs::default()
        }
    }

    #[tokio::test]
    async fn list_enable_disable_and_add_file_offline() {
        let dir = tempfile::tempdir().unwrap();
        let en = Arc::new(crate::enrich::tests::fixture(dir.path()));
        let out = run_lists(&en, &args(ListsAction::List, None)).await;
        let v = out.structured.unwrap();
        let ids: Vec<&str> = v["lists"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_str().unwrap())
            .collect();
        for id in [
            "feodo",
            "sslbl",
            "hagezi-tif",
            "doh",
            "stevenblack",
            "spamhaus-drop",
            "urlhaus",
            "threatfox",
        ] {
            assert!(ids.contains(&id), "{id} missing: {ids:?}");
        }
        assert!(out.content.contains("feodo · on · 2"), "{}", out.content);
        assert!(
            out.content.contains("netmon.urlhaus.key"),
            "{}",
            out.content
        );
        assert!(
            out.content.contains("IP geolocation by DB-IP.com"),
            "{}",
            out.content
        );
        assert!(
            surface::parse(&v["card"].to_string()).is_ok(),
            "{}",
            v["card"]
        );

        let out = run_lists(&en, &args(ListsAction::Disable, Some("feodo"))).await;
        assert!(out.content.contains("feodo · off"), "{}", out.content);
        assert!(en.lists().match_ip("8.8.8.8".parse().unwrap()).is_empty());

        let out = run_lists(&en, &args(ListsAction::Enable, Some("nope"))).await;
        assert_eq!(out.structured.unwrap()["available"], false);

        // Enabling a keyed list without a key: on, never downloaded, with instructions.
        let out = run_lists(&en, &args(ListsAction::Enable, Some("threatfox"))).await;
        let v = out.structured.unwrap();
        assert_eq!(v["updates"][0]["status"], "needs_key");
        assert!(
            v["key_hints"][0]
                .as_str()
                .unwrap()
                .contains("secret_request")
        );
        assert!(surface::parse(&v["card"].to_string()).is_ok());

        let file = dir.path().join("mine.txt");
        std::fs::write(&file, "203.0.113.50\nphish.example\n").unwrap();
        let out = run_lists(
            &en,
            &NetListsArgs {
                action: ListsAction::AddFile,
                path: Some(file.display().to_string()),
                ..NetListsArgs::default()
            },
        )
        .await;
        assert!(
            out.content
                .contains("user:mine: updated, 2 entries (+2 / -0)"),
            "{}",
            out.content
        );
        assert_eq!(
            en.lists().match_domain("x.phish.example")[0].list,
            "user:mine"
        );
    }
}
