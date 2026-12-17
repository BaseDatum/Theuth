//! `net_connections` (lane `observe`): the OS connection table with processes and enrichment.
//!
//! One-shot: every call takes its own snapshot from [`crate::observe::platform`]'s socket sources, so the tool
//! answers without a running actor. Rows are filtered (process name/pid/glob/app, state, protocol, remote only),
//! enriched through [`Enrich`] (rDNS, last DNS name, country, ASN, service, list hits), optionally grouped, and
//! paged at 200 with `next_offset`.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use ::tools::{Risk, Tool, ToolCx, ToolOutput};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::NetmonCtx;
use crate::cards;
use crate::enrich::{Enrich, NullEnrich};
use crate::types::{AddrScope, ListHit, ProcRef, Proto, SocketRow, SourceReport};

/// Most rows (or groups) per page.
pub const MAX_ROWS: usize = 200;

/// `net_connections` arguments.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct NetConnectionsArgs {
    /// Only this process: a pid, a name (case-insensitive; also matches the app bundle, so `Google Chrome`
    /// includes its helpers), or a glob (`*chrome*`, `Google Chrome*`) over the name, app and executable path.
    #[serde(default)]
    pub process: Option<String>,
    /// Only these TCP states (`established`, `listen`, `time_wait`, …).
    #[serde(default)]
    pub state: Option<Vec<String>>,
    /// Only this protocol.
    #[serde(default)]
    pub proto: Option<NetProto>,
    /// Leave out listening and loopback-only sockets (default true).
    #[serde(default)]
    pub remote_only: Option<bool>,
    /// Name remote addresses from DNS answers and reverse DNS (default true).
    #[serde(default)]
    pub resolve: Option<bool>,
    /// Group rows and count instead of listing sockets.
    #[serde(default)]
    pub group_by: Option<ConnGroup>,
    /// First row to return (from a previous `next_offset`).
    #[serde(default)]
    pub offset: Option<u32>,
    /// Rows to return (default and max 200).
    #[serde(default)]
    pub limit: Option<u32>,
    /// Mesh engine (name or id) to run on; default this engine.
    #[serde(default)]
    pub engine: Option<String>,
}

/// `net_connections.proto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NetProto {
    /// TCP only.
    Tcp,
    /// UDP only.
    Udp,
}

/// `net_connections.group_by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnGroup {
    /// By owning process.
    Process,
    /// By remote host.
    Host,
    /// By remote country.
    Country,
    /// By remote autonomous system.
    Asn,
}

/// One result row: a socket with its process and what enrichment knows about the remote end.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConnRow {
    /// Owning process id (absent when the OS hides the owner).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Process name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Application bundle (`Google Chrome` for `…/Google Chrome.app/…/Google Chrome Helper`), macOS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Executable path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `tcp` / `udp`.
    pub proto: String,
    /// Local address.
    pub local: String,
    /// Remote address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// TCP state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Best name of the remote: last DNS answer, else reverse DNS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
    /// Last DNS name that resolved to the remote IP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Reverse DNS of the remote IP.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdns: Option<String>,
    /// Remote country (ISO 3166-1 alpha-2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Remote autonomous system number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asn: Option<u32>,
    /// Remote autonomous system name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_name: Option<String>,
    /// Service guess from the port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// Remote address scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<AddrScope>,
    /// Threat/user list hits of the remote IP or name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub threat_hits: Vec<ListHit>,
    /// Bytes received on this socket, when the OS counts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    /// Bytes sent on this socket, when the OS counts them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
}

/// One group of rows.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ConnGroupRow {
    /// Group key (process name, host, country code or `AS<n> <name>`; `unknown` when not known).
    pub key: String,
    /// Sockets in the group.
    pub connections: usize,
    /// Distinct remote IPs.
    pub remotes: usize,
    /// Distinct process names (at most 5).
    pub processes: Vec<String>,
    /// Distinct pids (at most 10).
    pub pids: Vec<u32>,
}

/// Keep the rows `a` asks for.
pub(crate) fn select(rows: Vec<SocketRow>, a: &NetConnectionsArgs) -> Vec<SocketRow> {
    let _ = a;
    rows
}

/// Rows → sorted [`ConnRow`]s (by app/process, pid, remote), enriched through `e`.
pub(crate) fn enrich_rows(rows: Vec<SocketRow>, e: &dyn Enrich, resolve: bool) -> Vec<ConnRow> {
    let _ = (rows, e, resolve);
    Vec::new()
}

/// Group rows, largest group first.
pub(crate) fn group(rows: &[ConnRow], by: ConnGroup) -> Vec<ConnGroupRow> {
    let _ = (rows, by);
    Vec::new()
}

/// The page `[start, end)` of `len` items and the next offset when more follow.
pub(crate) fn page(len: usize, offset: Option<u32>, limit: Option<u32>) -> (usize, usize, Option<usize>) {
    let _ = (offset, limit);
    (0, len, None)
}

/// The full answer for a snapshot.
pub(crate) fn answer(rows: Vec<SocketRow>, report: SourceReport, a: &NetConnectionsArgs, e: &dyn Enrich) -> ToolOutput {
    let _ = (rows, a, e);
    super::output(String::new(), json!({}), None, &report)
}

/// The `net_connections` tool.
pub struct NetConnectionsTool {
    /// Shared netmon state.
    pub ctx: Arc<NetmonCtx>,
}

#[async_trait::async_trait]
impl Tool for NetConnectionsTool {
    const NAME: &'static str = "net_connections";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = NetConnectionsArgs;

    fn description(&self) -> String {
        format!(
            "What is connected right now: one row per socket with process (pid, name, app, path), protocol, local \
             and remote address, state, remote host (last DNS answer or reverse DNS), country, ASN, service and \
             threat list hits; or counts grouped by process, host, country or ASN. Answers 'what is this app \
             connecting to?' (process: a pid, a name, or a glob such as 'Google Chrome*'). Needs no permissions; \
             on macOS and Linux other users' sockets may be invisible (listed in blind_spots). Pages of 200 rows \
             with next_offset.{}",
            super::ENGINE_NOTE
        )
    }

    async fn call(&self, a: NetConnectionsArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        super::run(Self::NAME, a.engine.as_deref(), async || {
            let _ = &self.ctx;
            Ok(super::not_implemented(Self::NAME))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use ::tools::{ErasedTool, SessionResources};
    use serde_json::Value;

    use super::*;
    use crate::types::Enrichment;

    const CHROME_HELPER: &str = "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/143.0.7499.170/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";

    fn proc_(pid: u32, name: &str, path: Option<&str>) -> Option<ProcRef> {
        Some(ProcRef { pid, name: name.into(), path: path.map(str::to_owned), user: None })
    }

    fn row(proto: Proto, local: &str, remote: Option<&str>, state: Option<&str>, p: Option<ProcRef>) -> SocketRow {
        SocketRow {
            proto,
            local: local.parse().unwrap(),
            remote: remote.map(|r| r.parse().unwrap()),
            state: state.map(str::to_owned),
            proc_: p,
            bytes_in: None,
            bytes_out: None,
        }
    }

    /// Chrome (main + helper), curl, an ownerless socket, a listener, a loopback pair and an unconnected UDP.
    fn fixture() -> Vec<SocketRow> {
        let chrome = proc_(800, "Google Chrome", Some("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        let helper = proc_(811, "Google Chrome Helper", Some(CHROME_HELPER));
        let curl = proc_(5, "curl", Some("/usr/bin/curl"));
        vec![
            row(Proto::Tcp, "192.168.1.5:50001", Some("142.250.74.46:443"), Some("established"), helper.clone()),
            row(Proto::Tcp, "192.168.1.5:50002", Some("142.250.74.78:443"), Some("established"), helper.clone()),
            row(Proto::Udp, "192.168.1.5:50003", Some("142.250.74.46:443"), None, helper),
            row(Proto::Tcp, "192.168.1.5:50004", Some("17.253.144.10:443"), Some("close_wait"), chrome),
            row(Proto::Tcp, "192.168.1.5:50005", Some("93.184.216.34:80"), Some("established"), curl.clone()),
            row(Proto::Tcp, "10.0.0.2:40000", Some("1.1.1.1:853"), Some("established"), None),
            row(Proto::Tcp, "0.0.0.0:8080", None, Some("listen"), curl.clone()),
            row(Proto::Tcp, "127.0.0.1:50006", Some("127.0.0.1:8080"), Some("established"), curl.clone()),
            row(Proto::Udp, "0.0.0.0:5353", None, None, curl),
        ]
    }

    fn args(v: Value) -> NetConnectionsArgs {
        serde_json::from_value(v).unwrap()
    }

    fn pids(rows: &[SocketRow]) -> Vec<Option<u32>> {
        rows.iter().map(|r| r.proc_.as_ref().map(|p| p.pid)).collect()
    }

    /// Countries and ASNs by first octet; a DNS name for the Google IPs; a list hit for 93.184.216.34.
    struct FakeEnrich;
    impl Enrich for FakeEnrich {
        fn enrich(&self, ip: IpAddr) -> Enrichment {
            let mut e = Enrichment::bare(ip);
            let o = match ip {
                IpAddr::V4(v4) => v4.octets()[0],
                IpAddr::V6(_) => 0,
            };
            match o {
                142 => {
                    e.country = Some("US".into());
                    e.asn = Some(15169);
                    e.as_name = Some("GOOGLE".into());
                    e.domain = Some("www.google.com".into());
                    e.rdns = Some("fra16s48-in-f14.1e100.net".into());
                }
                17 => {
                    e.country = Some("US".into());
                    e.asn = Some(714);
                    e.as_name = Some("APPLE-ENGINEERING".into());
                    e.rdns = Some("usscz2-vip-bx-008.aaplimg.com".into());
                }
                93 => {
                    e.country = Some("GB".into());
                    e.list_hits = vec![ListHit { list: "user:bad.txt".into(), entry: "93.184.216.0/24".into(), licence: "user".into() }];
                }
                _ => {}
            }
            e
        }
        fn lookup_domain(&self, _name: &str) -> Vec<ListHit> {
            Vec::new()
        }
    }

    #[test]
    fn process_filter_takes_pid_name_app_and_glob() {
        let sel = |p: &str| pids(&select(fixture(), &args(json!({"process": p, "remote_only": false}))));
        assert_eq!(sel("Google Chrome*"), vec![Some(811), Some(811), Some(811), Some(800)]);
        assert_eq!(sel("google chrome"), vec![Some(811), Some(811), Some(811), Some(800)], "name or app bundle");
        assert_eq!(sel("Google Chrome Helper"), vec![Some(811); 3]);
        assert_eq!(sel("*helper*"), vec![Some(811); 3]);
        assert_eq!(sel("5"), vec![Some(5); 4]);
        assert_eq!(sel("CURL"), vec![Some(5); 4]);
        assert_eq!(sel("*/usr/bin/*"), vec![Some(5); 4], "glob over the path");
        assert_eq!(sel("chrome"), Vec::<Option<u32>>::new(), "a plain name is not a substring match");
    }

    #[test]
    fn remote_only_state_and_proto_filters() {
        let all = fixture();
        assert_eq!(select(all.clone(), &args(json!({}))).len(), 6, "listener, loopback and unconnected UDP left out");
        assert_eq!(select(all.clone(), &args(json!({"remote_only": false}))).len(), 9);
        let est = select(all.clone(), &args(json!({"state": ["ESTABLISHED"]})));
        assert_eq!(est.len(), 4);
        assert!(est.iter().all(|r| r.state.as_deref() == Some("established")));
        let listen = select(all.clone(), &args(json!({"state": ["listen"], "remote_only": false})));
        assert_eq!(pids(&listen), vec![Some(5)]);
        let udp = select(all, &args(json!({"proto": "udp", "remote_only": false})));
        assert_eq!(udp.len(), 2);
    }

    #[test]
    fn rows_are_enriched_and_sorted_by_app() {
        let rows = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, true);
        let order: Vec<_> = rows.iter().map(|r| (r.app.clone().or(r.process.clone()), r.pid)).collect();
        assert_eq!(
            order,
            vec![
                (Some("curl".into()), Some(5)),
                (Some("Google Chrome".into()), Some(800)),
                (Some("Google Chrome".into()), Some(811)),
                (Some("Google Chrome".into()), Some(811)),
                (Some("Google Chrome".into()), Some(811)),
                (None, None),
            ]
        );
        let g = rows.iter().find(|r| r.remote.as_deref() == Some("142.250.74.46:443") && r.proto == "tcp").unwrap();
        assert_eq!(g.remote_host.as_deref(), Some("www.google.com"), "the DNS name beats rDNS");
        assert_eq!((g.country.as_deref(), g.asn, g.scope), (Some("US"), Some(15169), Some(AddrScope::Public)));
        assert_eq!(g.app.as_deref(), Some("Google Chrome"));
        let apple = rows.iter().find(|r| r.pid == Some(800)).unwrap();
        assert_eq!(apple.remote_host.as_deref(), Some("usscz2-vip-bx-008.aaplimg.com"), "rDNS when no DNS name");
        assert_eq!(rows[0].threat_hits.len(), 1);
        let bare = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, false);
        assert!(bare.iter().all(|r| r.remote_host.is_none() && r.rdns.is_none() && r.domain.is_none()));
        assert!(bare.iter().any(|r| r.country.is_some()), "resolve=false keeps offline geo");
    }

    #[test]
    fn grouping_counts_sockets_remotes_and_processes() {
        let rows = enrich_rows(select(fixture(), &args(json!({}))), &FakeEnrich, true);
        let by = |g: ConnGroup| group(&rows, g).into_iter().map(|g| (g.key, g.connections, g.remotes)).collect::<Vec<_>>();
        assert_eq!(
            by(ConnGroup::Process),
            vec![("Google Chrome Helper".into(), 3, 2), ("curl".into(), 1, 1), ("Google Chrome".into(), 1, 1), ("unknown".into(), 1, 1)]
        );
        assert_eq!(
            by(ConnGroup::Country),
            vec![("US".into(), 4, 3), ("GB".into(), 1, 1), ("unknown".into(), 1, 1)]
        );
        assert_eq!(by(ConnGroup::Asn)[0], ("AS15169 GOOGLE".into(), 3, 2));
        let hosts = group(&rows, ConnGroup::Host);
        assert_eq!((hosts[0].key.as_str(), hosts[0].connections), ("www.google.com", 3));
        assert_eq!(hosts[0].processes, vec!["Google Chrome Helper".to_owned()]);
        assert!(hosts.iter().any(|h| h.key == "1.1.1.1"), "no name: the IP is the host");
    }

    #[test]
    fn pages_cap_at_200_with_next_offset() {
        assert_eq!(page(450, None, None), (0, 200, Some(200)));
        assert_eq!(page(450, Some(200), Some(500)), (200, 400, Some(400)));
        assert_eq!(page(450, Some(400), None), (400, 450, None));
        assert_eq!(page(450, Some(900), None), (450, 450, None));
        assert_eq!(page(450, None, Some(10)), (0, 10, Some(10)));
        assert_eq!(page(3, None, Some(0)), (0, 1, Some(1)), "limit 0 means 1");
    }

    fn many(n: usize) -> Vec<SocketRow> {
        (0..n)
            .map(|i| {
                let remote = format!("142.250.{}.{}:443", i / 250, i % 250);
                row(Proto::Tcp, &format!("10.0.0.2:{}", 20_000 + i), Some(&remote), Some("established"), proc_(9, "busy", None))
            })
            .collect()
    }

    #[test]
    fn answer_has_rows_page_card_sources_and_blind_spots() {
        let report = SourceReport { sources: vec!["socket_table".into()], blind_spots: vec!["other users".into()] };
        let out = answer(many(450), report.clone(), &args(json!({})), &FakeEnrich);
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true);
        assert_eq!((v["total"].as_u64(), v["offset"].as_u64(), v["next_offset"].as_u64()), (Some(450), Some(0), Some(200)));
        assert_eq!(v["rows"].as_array().unwrap().len(), 200);
        assert_eq!(v["rows"][0]["process"], "busy");
        assert_eq!(v["rows"][0]["remote_host"], "www.google.com");
        assert_eq!(v["sources"], json!(["socket_table"]));
        assert_eq!(v["blind_spots"], json!(["other users"]));
        let card = &v["card"];
        surface::parse(&card.to_string()).unwrap_or_else(|e| panic!("{e:?}\n{card:#}"));
        let s = card.to_string();
        assert!(s.contains("\"Table\"") && s.contains(cards::DBIP_ATTRIBUTION), "{s}");
        assert!(out.content.contains("450") && out.content.contains("next_offset=200"), "{}", out.content);

        let last = answer(many(450), report.clone(), &args(json!({"offset": 400})), &FakeEnrich).structured.unwrap();
        assert_eq!(last["rows"].as_array().unwrap().len(), 50);
        assert_eq!(last["next_offset"], Value::Null);

        let grouped = answer(fixture(), report, &args(json!({"group_by": "process"})), &NullEnrich);
        let g = grouped.structured.unwrap();
        assert_eq!(g["group_by"], "process");
        assert_eq!(g["groups"][0]["key"], "Google Chrome Helper");
        assert_eq!(g["groups"][0]["connections"], 3);
        assert!(g.get("rows").is_none());
        surface::parse(&g["card"].to_string()).unwrap();
        assert!(!g["card"].to_string().contains(cards::DBIP_ATTRIBUTION), "no geo shown, no attribution");
        assert!(grouped.content.contains("Google Chrome Helper"), "{}", grouped.content);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn tool_snapshot_finds_this_process_connection() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let _c = std::net::TcpStream::connect(addr).unwrap();
        let _s = l.accept().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tool: Arc<dyn ErasedTool> =
            Arc::new(NetConnectionsTool { ctx: Arc::new(NetmonCtx { data_dir: dir.path().to_path_buf() }) });
        let cx = ::tools::ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c".into(),
            quiet: false,
            resources: SessionResources::durable_arc(dir.path()),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        };
        let me = std::process::id().to_string();
        let out = tool.call(json!({"process": me, "remote_only": false}), cx).await.unwrap();
        let v = out.structured.unwrap();
        assert_eq!(v["available"], true, "{v}");
        let rows = v["rows"].as_array().unwrap();
        let want = addr.to_string();
        assert!(rows.iter().any(|r| r["remote"] == want.as_str() && r["state"] == "established"), "{v:#}");
        assert!(!v["sources"].as_array().unwrap().is_empty());
        assert!(!v["blind_spots"].as_array().unwrap().is_empty());
    }
}
