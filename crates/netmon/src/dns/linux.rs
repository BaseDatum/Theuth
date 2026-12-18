//! Linux DNS source (Part B §2.3): systemd-resolved's query monitor, `resolvectl monitor --json=short`, when
//! this user may subscribe (root, or a polkit rule); otherwise no per-query log, only the configured resolvers
//! (`/etc/resolv.conf`, resolved's upstreams) and `resolvectl statistics`. History comes from the journal when
//! resolved logs queries (debug logging), else there is none.
//!
//! Monitor lines are the `io.systemd.Resolve.Monitor.SubscribeQueryResults` objects (systemd
//! `src/resolve/resolved-manager.c` `manager_monitor_send`): `{"state":"success"|"rcode-failure"|…, "rcode"?,
//! "question":[{"class":1,"type":1,"name":"…"}], "answer"?:[{"rr":{"key":{…},"address":[…]|"name":"…"},
//! "raw":"…","ifindex"?}], "client"?:{"transport":"varlink","pid":…,"uid":…}|{"transport":"stub_udp",…}}`.

use std::net::IpAddr;
use std::time::Duration;

use serde_json::Value;

use crate::types::{DnsEvent, DnsTransport, ProcRef};

/// Source name in `sources`.
pub const SOURCE: &str = "resolved_monitor";
/// Source name of journal history.
pub const JOURNAL_SOURCE: &str = "resolved_journal";
/// Deadline of one `journalctl` history read.
pub const HISTORY_DEADLINE: Duration = Duration::from_secs(30);

/// DNS RR type number → mnemonic (the types the heuristics care about; others print as `TYPE<n>`).
pub fn rr_type_name(t: u64) -> String {
    match t {
        1 => "A".into(),
        2 => "NS".into(),
        5 => "CNAME".into(),
        6 => "SOA".into(),
        10 => "NULL".into(),
        12 => "PTR".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        28 => "AAAA".into(),
        33 => "SRV".into(),
        64 => "SVCB".into(),
        65 => "HTTPS".into(),
        255 => "ANY".into(),
        n => format!("TYPE{n}"),
    }
}

/// DNS rcode number → name.
fn rcode_name(n: i64) -> String {
    match n {
        0 => "noerror".into(),
        1 => "formerr".into(),
        2 => "servfail".into(),
        3 => "nxdomain".into(),
        4 => "notimp".into(),
        5 => "refused".into(),
        n => format!("rcode{n}"),
    }
}

/// One `resolvectl monitor --json=short` line → an event (`None` for lines without a question).
pub fn parse_monitor_line(line: &str, ts: i64) -> Option<DnsEvent> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let q = v["question"].as_array()?.first()?;
    let name = q["name"].as_str()?.trim_end_matches('.').to_owned();
    let qtype = q["type"].as_u64().map(rr_type_name);
    let rcode = match v["state"].as_str() {
        Some("success") => Some("noerror".to_owned()),
        Some("rcode-failure") => v["rcode"].as_i64().map(rcode_name),
        Some(other) => Some(other.replace('-', "_")),
        None => None,
    };
    let answers: Vec<String> = v["answer"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| rr_text(&x["rr"])).collect())
        .unwrap_or_default();
    let client = &v["client"];
    let pid = match &client["pid"] {
        Value::Number(n) => n.as_u64(),
        Value::Object(o) => o.get("pid").and_then(Value::as_u64),
        _ => None,
    };
    let proc_ = pid.and_then(|p| u32::try_from(p).ok()).map(|pid| ProcRef {
        pid,
        name: client["commandLine"][0]
            .as_str()
            .map(|c| c.rsplit('/').next().unwrap_or(c).to_owned())
            .or_else(|| comm(pid))
            .unwrap_or_else(|| format!("pid {pid}")),
        path: client["commandLine"][0].as_str().map(str::to_owned),
        user: client["uid"].as_u64().map(|u| u.to_string()),
    });
    let transport = match client["transport"].as_str() {
        Some("stub_tcp") => DnsTransport::Tcp,
        Some("stub_udp") => DnsTransport::Udp,
        _ => DnsTransport::Unknown,
    };
    Some(DnsEvent {
        ts,
        proc_,
        name: Some(name),
        name_hash: None,
        qtype,
        rcode,
        answers,
        ttl: None,
        resolver: None,
        transport,
        source: SOURCE.to_owned(),
    })
}

/// An RR's data as text: addresses for A/AAAA (byte arrays), names for CNAME/PTR/NS.
fn rr_text(rr: &Value) -> Option<String> {
    if let Some(bytes) = rr["address"].as_array() {
        let b: Vec<u8> = bytes
            .iter()
            .filter_map(|x| x.as_u64().and_then(|n| u8::try_from(n).ok()))
            .collect();
        return match b.len() {
            4 => Some(IpAddr::from(<[u8; 4]>::try_from(b.as_slice()).ok()?).to_string()),
            16 => Some(IpAddr::from(<[u8; 16]>::try_from(b.as_slice()).ok()?).to_string()),
            _ => None,
        };
    }
    rr["name"]
        .as_str()
        .map(|n| n.trim_end_matches('.').to_owned())
}

fn comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_owned())
}

/// Nameservers in a `resolv.conf` text.
pub fn resolv_conf_servers(text: &str) -> Vec<IpAddr> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|r| r.split_whitespace().next())
        .filter_map(|a| a.split('%').next()?.parse().ok())
        .collect()
}

/// A journal line of resolved's debug log (`Looking up RR for example.com IN A.`) → an event without a process.
pub fn parse_journal_message(msg: &str, ts: i64) -> Option<DnsEvent> {
    let rest = msg.strip_prefix("Looking up RR for ")?;
    let mut parts = rest.trim_end_matches('.').split_whitespace();
    let name = parts.next()?.trim_end_matches('.').to_owned();
    let qtype = parts.nth(1).map(str::to_owned);
    Some(DnsEvent {
        ts,
        proc_: None,
        name: Some(name),
        name_hash: None,
        qtype,
        rcode: None,
        answers: Vec::new(),
        ttl: None,
        resolver: None,
        transport: DnsTransport::Unknown,
        source: JOURNAL_SOURCE.to_owned(),
    })
}

/// Whether `resolvectl` exists on `PATH`.
pub fn resolvectl_present() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("resolvectl").is_file()))
}

/// Whether a stderr line says the monitor needs more privilege.
pub fn is_permission_error(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("permission denied")
        || s.contains("access denied")
        || s.contains("not permitted")
        || s.contains("interactive authentication required")
}

/// Why there is no per-query log, as blind-spot sentences.
pub fn blind_spots_for(state: MonitorState) -> Vec<String> {
    let mut v = match state {
        MonitorState::Running => Vec::new(),
        MonitorState::Starting => vec!["the resolver monitor is starting; queries before it are not seen".to_owned()],
        MonitorState::Absent => vec![
            "systemd-resolved (resolvectl) is not available on this machine: there is no per-query DNS log without \
             packet capture; only the configured resolvers are known"
                .to_owned(),
        ],
        MonitorState::Unprivileged => vec![
            "the systemd-resolved query monitor (resolvectl monitor) needs root: there is no per-query DNS log as this \
             user; only the configured resolvers and resolved's statistics are known (packet capture through the \
             helper sees queries)"
                .to_owned(),
        ],
        MonitorState::Failed => vec!["the systemd-resolved query monitor keeps failing; no per-query DNS log".to_owned()],
    };
    v.push(
        "queries that bypass systemd-resolved (apps with their own resolver, DoH) are not in its log; resolver bypass \
         is judged from the socket table"
            .to_owned(),
    );
    v.push("resolved's monitor carries no TTLs".to_owned());
    v
}

/// State of the monitor child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorState {
    /// Not started yet / just started.
    Starting,
    /// Streaming.
    Running,
    /// No `resolvectl`.
    Absent,
    /// `resolvectl monitor` refused this user.
    Unprivileged,
    /// It exits for another reason.
    Failed,
}

/// The live source.
#[cfg(target_os = "linux")]
pub struct ResolvedSource {
    monitor: Option<super::supervise::Supervised>,
    state: MonitorState,
}

#[cfg(target_os = "linux")]
impl ResolvedSource {
    /// A source; the monitor starts on the first poll.
    pub fn new() -> Self {
        let state = if resolvectl_present() {
            MonitorState::Starting
        } else {
            MonitorState::Absent
        };
        Self {
            monitor: None,
            state,
        }
    }
}

#[cfg(target_os = "linux")]
impl Default for ResolvedSource {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
impl crate::observe::DnsSource for ResolvedSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>> {
        if matches!(
            self.state,
            MonitorState::Absent | MonitorState::Unprivileged
        ) {
            return Ok(Vec::new());
        }
        if self.monitor.is_none() {
            self.monitor = Some(super::supervise::Supervised::spawn(
                "resolvectl",
                &["monitor", "--json=short"],
                is_permission_error,
            )?);
        }
        let Some(m) = self.monitor.as_mut() else {
            return Ok(Vec::new());
        };
        let lines = m.drain();
        if m.gave_up() {
            self.state = if m.last_stderr().as_deref().is_some_and(is_permission_error) {
                MonitorState::Unprivileged
            } else {
                MonitorState::Failed
            };
            self.monitor = None;
        } else if !lines.is_empty() {
            self.state = MonitorState::Running;
        } else if m.exits() > 3 {
            self.state = MonitorState::Failed;
        }
        let now = super::now_ms();
        Ok(lines
            .iter()
            .filter_map(|l| parse_monitor_line(l, now))
            .collect())
    }

    fn blind_spots(&self) -> Vec<String> {
        blind_spots_for(self.state)
    }

    fn history(&mut self, window: Duration) -> anyhow::Result<Vec<DnsEvent>> {
        // Probe the monitor once so one-shot callers learn whether it is permitted.
        if self.state == MonitorState::Starting && probe_unprivileged() {
            self.state = MonitorState::Unprivileged;
        }
        let since = format!("-{}s", window.as_secs().max(1));
        let Ok((text, _)) = super::supervise::run_bounded(
            "journalctl",
            &[
                "-u",
                "systemd-resolved",
                "--since",
                &since,
                "-o",
                "json",
                "--no-pager",
            ],
            HISTORY_DEADLINE,
        ) else {
            return Ok(Vec::new());
        };
        Ok(text
            .lines()
            .filter_map(|l| {
                let v: Value = serde_json::from_str(l).ok()?;
                let ts = v["__REALTIME_TIMESTAMP"].as_str()?.parse::<i64>().ok()? / 1000;
                parse_journal_message(v["MESSAGE"].as_str()?, ts)
            })
            .collect())
    }
}

/// Run `resolvectl monitor` for a moment: whether it is refused for this user.
#[cfg(target_os = "linux")]
fn probe_unprivileged() -> bool {
    let out = std::process::Command::new("sh")
        .args([
            "-c",
            "timeout 2 resolvectl monitor --json=short 2>&1 >/dev/null | head -c 2000",
        ])
        .output();
    out.is_ok_and(|o| is_permission_error(&String::from_utf8_lossy(&o.stdout)))
}

/// `resolvectl statistics --json=short` (no privilege needed), when available.
pub fn resolved_statistics() -> Option<Value> {
    if !resolvectl_present() {
        return None;
    }
    let (text, _) = super::supervise::run_bounded(
        "resolvectl",
        &["statistics", "--json=short"],
        Duration::from_secs(5),
    )
    .ok()?;
    serde_json::from_str(text.trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: &str = include_str!("../../tests/fixtures/dns/linux_resolved_monitor.jsonl");

    #[test]
    fn monitor_lines_become_events() {
        let events: Vec<DnsEvent> = MONITOR
            .lines()
            .filter_map(|l| parse_monitor_line(l, 1000))
            .collect();
        assert_eq!(events.len(), 3, "{events:#?}");
        let a = &events[0];
        assert_eq!(a.name.as_deref(), Some("example.com"));
        assert_eq!(a.qtype.as_deref(), Some("A"));
        assert_eq!(a.rcode.as_deref(), Some("noerror"));
        assert_eq!(a.answers, ["93.184.215.14"]);
        let p = a.proc_.as_ref().unwrap();
        assert_eq!(
            (p.pid, p.name.as_str(), p.user.as_deref()),
            (4242, "curl", Some("1000"))
        );
        let nx = &events[1];
        assert_eq!(nx.rcode.as_deref(), Some("nxdomain"));
        assert_eq!(nx.transport, DnsTransport::Udp);
        assert!(nx.proc_.is_none());
        assert_eq!(events[2].answers, ["github.com", "2606:50c0:8000::153"]);
    }

    #[test]
    fn resolv_conf_and_journal_parse() {
        let rc = "# x\nnameserver 127.0.0.53\nnameserver fe80::1%eth0\noptions edns0\n";
        assert_eq!(
            resolv_conf_servers(rc),
            [
                "127.0.0.53".parse::<IpAddr>().unwrap(),
                "fe80::1".parse().unwrap()
            ]
        );
        let e = parse_journal_message("Looking up RR for example.org IN AAAA.", 5).unwrap();
        assert_eq!(
            (e.name.as_deref(), e.qtype.as_deref()),
            (Some("example.org"), Some("AAAA"))
        );
        assert!(parse_journal_message("Cache miss", 5).is_none());
    }

    #[test]
    fn unprivileged_and_absent_say_why_there_is_no_log() {
        assert!(is_permission_error(
            "Failed to subscribe: Permission denied"
        ));
        let u = blind_spots_for(MonitorState::Unprivileged).join(" ");
        assert!(u.contains("needs root"), "{u}");
        let a = blind_spots_for(MonitorState::Absent).join(" ");
        assert!(a.contains("not available"), "{a}");
        assert!(
            !blind_spots_for(MonitorState::Running)
                .join(" ")
                .contains("needs root")
        );
    }
}
