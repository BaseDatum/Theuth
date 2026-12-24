//! Watch rule evaluator for all 8 [`crate::types::WatchKind`] variants
//! (design 251 Part B §3.5, Part C FC4, lane `L4-watch-sensor`).
//!
//! Frozen contract: lane `L4-watch-sensor` owns this file.

use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use crate::store::SeenKind;
use crate::types::{AddrScope, Severity, WatchEvent, WatchKind, WatchRule};

use super::{WatchTick, ulid};

const DAY_MS: i64 = 86_400_000;
const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * 1024 * 1024;
const TIB: u64 = 1024 * 1024 * 1024 * 1024;

/// Evaluate one armed `rule` against `tick` and return any fired [`WatchEvent`]s
/// (already filtered by `rule.min_severity` and `rule.muted_until`).
pub fn evaluate_rule(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    if rule.muted_until.is_some_and(|until| tick.now_ms < until) {
        return Vec::new();
    }

    let mut events = match rule.kind {
        WatchKind::NewDestination => eval_new_destination(rule, tick),
        WatchKind::NewProcessOnline => eval_new_process_online(rule, tick),
        WatchKind::Threshold => eval_threshold(rule, tick),
        WatchKind::ListHit => eval_list_hit(rule, tick),
        WatchKind::DnsFinding => eval_dns_finding(rule, tick),
        WatchKind::Favourite => eval_favourite(rule, tick),
        WatchKind::Country => eval_country(rule, tick),
        WatchKind::Asn => eval_asn(rule, tick),
    };

    events.retain(|ev| ev.severity >= rule.min_severity);
    events
}

/// Parse a human byte threshold like `"500MB"`, `"10GB"`, `"1024KB"`, `"512B"` into bytes.
pub fn parse_byte_threshold(s: &str) -> anyhow::Result<u64> {
    let trimmed = s.trim();
    anyhow::ensure!(!trimmed.is_empty(), "byte threshold is empty");

    let mut num_end = 0usize;
    let mut dot_count = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_digit() {
            num_end = idx + ch.len_utf8();
        } else if ch == '.' {
            dot_count += 1;
            anyhow::ensure!(dot_count <= 1, "invalid byte threshold `{s}`");
            num_end = idx + 1;
        } else {
            break;
        }
    }

    let num_str = &trimmed[..num_end];
    anyhow::ensure!(
        !num_str.is_empty() && num_str != ".",
        "invalid byte threshold `{s}`: missing number"
    );

    let unit = trimmed[num_end..].trim().to_ascii_lowercase();
    let mult: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => KIB,
        "m" | "mb" | "mib" => MIB,
        "g" | "gb" | "gib" => GIB,
        "t" | "tb" | "tib" => TIB,
        _ => anyhow::bail!("invalid byte threshold unit `{unit}` in `{s}`"),
    };

    if dot_count == 0 {
        let n: u64 = num_str
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid byte threshold number `{s}`"))?;
        n.checked_mul(mult)
            .ok_or_else(|| anyhow::anyhow!("byte threshold `{s}` overflows u64"))
    } else {
        let n: f64 = num_str
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid byte threshold number `{s}`"))?;
        anyhow::ensure!(
            n.is_finite() && n >= 0.0,
            "invalid byte threshold number `{s}`"
        );
        let scaled = (n * (mult as f64)).round();
        anyhow::ensure!(
            scaled.is_finite() && (0.0..=(u64::MAX as f64)).contains(&scaled),
            "byte threshold `{s}` overflows u64"
        );
        Ok(scaled as u64)
    }
}

fn learning_complete(rule: &WatchRule, tick: &WatchTick<'_>) -> bool {
    if rule.learning_days == 0 {
        return true;
    }
    let learn_ms = i64::from(rule.learning_days).saturating_mul(DAY_MS);
    tick.history_since
        .is_some_and(|since| tick.now_ms.saturating_sub(since) >= learn_ms)
}

fn is_newly_seen(tick: &WatchTick<'_>, kind: SeenKind, key: &str, sighting_ts: i64) -> bool {
    match tick.store {
        Some(store) => match store.first_seen(kind, key).ok().flatten() {
            Some(ts) => ts == tick.now_ms,
            None => sighting_ts == tick.now_ms,
        },
        None => sighting_ts == tick.now_ms,
    }
}

fn param_severity(params: &Value, default: Severity) -> Severity {
    params
        .get("severity")
        .and_then(|v| serde_json::from_value::<Severity>(v.clone()).ok())
        .unwrap_or(default)
}

fn param_string<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn param_string_list(params: &Value, key: &str) -> Vec<String> {
    let Some(arr) = params.get(key).and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn param_asn_set(params: &Value, key: &str) -> HashSet<u32> {
    let Some(arr) = params.get(key).and_then(Value::as_array) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for v in arr {
        if let Some(n) = v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            out.insert(n);
        } else if let Some(s) = v.as_str() {
            let trimmed = s.trim();
            let digits = trimmed
                .strip_prefix("AS")
                .or_else(|| trimmed.strip_prefix("as"))
                .or_else(|| trimmed.strip_prefix("As"))
                .or_else(|| trimmed.strip_prefix("aS"))
                .unwrap_or(trimmed);
            if let Ok(n) = digits.parse::<u32>() {
                out.insert(n);
            }
        }
    }
    out
}

fn process_matches(filter: &str, proc_name: &str) -> bool {
    filter == "*" || filter.eq_ignore_ascii_case(proc_name)
}

fn host_matches(actual: &str, want: &str) -> bool {
    let a = actual.trim().trim_end_matches('.');
    let w = want.trim().trim_end_matches('.');
    if a.eq_ignore_ascii_case(w) {
        return true;
    }
    let a_low = a.to_ascii_lowercase();
    let w_low = w.to_ascii_lowercase();
    a_low
        .strip_suffix(&w_low)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

struct EventDetails {
    process: Option<String>,
    host: Option<String>,
    country: Option<String>,
    evidence: Vec<String>,
}

fn make_event(
    rule: &WatchRule,
    ts: i64,
    severity: Severity,
    title: String,
    details: EventDetails,
) -> WatchEvent {
    WatchEvent {
        id: ulid::generate(ts),
        rule: rule.name.clone(),
        kind: rule.kind,
        ts,
        severity,
        title,
        process: details.process,
        host: details.host,
        country: details.country,
        evidence: details.evidence,
    }
}

fn eval_new_destination(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    if !learning_complete(rule, tick) {
        return Vec::new();
    }
    let proc_filter = param_string(&rule.params, "process").unwrap_or("*");
    let severity = param_severity(&rule.params, Severity::Low);
    let mut emitted: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();

    // Check ProcessDomain sightings first (`<proc> → <domain>`).
    for (kind, key, ts, _) in tick.sightings {
        if *kind != SeenKind::ProcessDomain {
            continue;
        }
        let Some((proc_name, domain)) = key.split_once(" → ") else {
            continue;
        };
        if !process_matches(proc_filter, proc_name) {
            continue;
        }
        if !is_newly_seen(tick, *kind, key, *ts) {
            continue;
        }
        let dedup_key = (proc_name.to_ascii_lowercase(), domain.to_ascii_lowercase());
        if !emitted.insert(dedup_key) {
            continue;
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("New destination {domain} contacted by {proc_name}"),
            EventDetails {
                process: Some(proc_name.to_owned()),
                host: Some(domain.to_owned()),
                country: None,
                evidence: vec![format!("kind=process_domain key={key}")],
            },
        ));
    }

    // Check bare Domain sightings (when ProcessDomain was not emitted for the same pair).
    for (kind, key, ts, first_process) in tick.sightings {
        if *kind != SeenKind::Domain {
            continue;
        }
        let proc_label = first_process.as_deref().unwrap_or("unknown");
        if proc_filter != "*"
            && !first_process
                .as_deref()
                .is_some_and(|p| process_matches(proc_filter, p))
        {
            continue;
        }
        if !is_newly_seen(tick, *kind, key, *ts) {
            continue;
        }
        let dedup_key = (proc_label.to_ascii_lowercase(), key.to_ascii_lowercase());
        if !emitted.insert(dedup_key) {
            continue;
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("New destination {key} contacted by {proc_label}"),
            EventDetails {
                process: first_process.clone(),
                host: Some(key.clone()),
                country: None,
                evidence: vec![format!("kind=domain key={key}")],
            },
        ));
    }

    out
}

fn eval_new_process_online(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    if !learning_complete(rule, tick) {
        return Vec::new();
    }
    let severity = param_severity(&rule.params, Severity::Medium);
    let mut emitted: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for (kind, key, ts, _) in tick.sightings {
        if *kind != SeenKind::Process {
            continue;
        }
        if !is_newly_seen(tick, *kind, key, *ts) {
            continue;
        }
        if !emitted.insert(key.to_ascii_lowercase()) {
            continue;
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("New process online: {key}"),
            EventDetails {
                process: Some(key.clone()),
                host: None,
                country: None,
                evidence: vec![format!("kind=process first_seen_ms={}", tick.now_ms)],
            },
        ));
    }

    out
}

fn eval_threshold(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let metric = param_string(&rule.params, "metric").unwrap_or("bytes_out");
    let (threshold_bytes, over_label) = match rule.params.get("over") {
        Some(Value::String(s)) => match parse_byte_threshold(s) {
            Ok(b) => (b, s.clone()),
            Err(_) => return Vec::new(),
        },
        Some(Value::Number(n)) => match n.as_u64() {
            Some(b) => (b, format!("{b}B")),
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let window_str = param_string(&rule.params, "window").unwrap_or("10m");
    let Ok(win_ms) = crate::tools::window_ms(window_str) else {
        return Vec::new();
    };
    let proc_filter = param_string(&rule.params, "process").unwrap_or("*");
    let group = param_string(&rule.params, "group");
    let severity = param_severity(&rule.params, Severity::Medium);

    let mut out = Vec::new();
    if group == Some("process") && proc_filter == "*" {
        let active_procs: BTreeSet<String> = tick
            .sockets
            .iter()
            .filter_map(|s| s.proc_.as_ref().map(|p| p.name.clone()))
            .collect();
        if !active_procs.is_empty() {
            for proc_name in active_procs {
                let bytes = (tick.proc_bytes_window)(metric, win_ms, &proc_name);
                if bytes >= threshold_bytes {
                    out.push(make_event(
                        rule,
                        tick.now_ms,
                        severity,
                        format!(
                            "Traffic threshold exceeded: {proc_name} {bytes} B >= {over_label} in {window_str}"
                        ),
                        EventDetails {
                            process: Some(proc_name),
                            host: None,
                            country: None,
                            evidence: vec![format!(
                                "metric={metric} bytes={bytes} threshold={threshold_bytes} window={window_str}"
                            )],
                        },
                    ));
                }
            }
            return out;
        }
    }

    let bytes = (tick.proc_bytes_window)(metric, win_ms, proc_filter);
    if bytes >= threshold_bytes {
        let group_label = if proc_filter == "*" {
            "all"
        } else {
            proc_filter
        };
        let proc_opt = if proc_filter == "*" {
            None
        } else {
            Some(proc_filter.to_owned())
        };
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!(
                "Traffic threshold exceeded: {group_label} {bytes} B >= {over_label} in {window_str}"
            ),
            EventDetails {
                process: proc_opt,
                host: None,
                country: None,
                evidence: vec![format!(
                    "metric={metric} bytes={bytes} threshold={threshold_bytes} window={window_str}"
                )],
            },
        ));
    }

    out
}

fn eval_list_hit(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let lists = param_string_list(&rule.params, "lists");
    let severity = param_severity(&rule.params, Severity::High);
    let mut emitted: HashSet<(String, String, String)> = HashSet::new();
    let mut out = Vec::new();

    for s in tick.sockets {
        let Some(remote) = s.remote else {
            continue;
        };
        let ip = remote.ip();
        if matches!(
            AddrScope::of(ip),
            AddrScope::Loopback | AddrScope::LinkLocal | AddrScope::Multicast
        ) {
            continue;
        }
        let e = tick.enrich.enrich(ip);
        let proc_name = s.proc_.as_ref().map_or("unknown", |p| p.name.as_str());
        let proc_opt = s.proc_.as_ref().map(|p| p.name.clone());

        for hit in &e.list_hits {
            if !lists.is_empty() && !lists.iter().any(|l| l.eq_ignore_ascii_case(&hit.list)) {
                continue;
            }
            let dedup_key = (
                proc_name.to_ascii_lowercase(),
                ip.to_string(),
                hit.list.to_ascii_lowercase(),
            );
            if !emitted.insert(dedup_key) {
                continue;
            }
            out.push(make_event(
                rule,
                tick.now_ms,
                severity,
                format!("Threat list hit ({}): {} -> {}", hit.list, proc_name, ip),
                EventDetails {
                    process: proc_opt.clone(),
                    host: Some(ip.to_string()),
                    country: e.country.clone(),
                    evidence: vec![format!(
                        "list={} entry={} licence={}",
                        hit.list, hit.entry, hit.licence
                    )],
                },
            ));
        }
    }

    for f in tick.new_findings {
        if !f.kind.eq_ignore_ascii_case("known_bad") {
            continue;
        }
        if !lists.is_empty() {
            let matches_list = lists.iter().any(|l| {
                let low = l.to_ascii_lowercase();
                f.reason.to_ascii_lowercase().contains(&low)
                    || f.evidence
                        .iter()
                        .any(|ev| ev.to_ascii_lowercase().contains(&low))
            });
            if !matches_list {
                continue;
            }
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            f.severity,
            format!("Threat list hit (known_bad): {}", f.reason),
            EventDetails {
                process: f.process.clone(),
                host: f.domain.clone(),
                country: None,
                evidence: f.evidence.clone(),
            },
        ));
    }

    out
}

fn eval_dns_finding(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let kinds = param_string_list(&rule.params, "kinds");
    let mut out = Vec::new();

    for f in tick.new_findings {
        if !kinds.is_empty() && !kinds.iter().any(|k| k.eq_ignore_ascii_case(&f.kind)) {
            continue;
        }
        if f.severity < rule.min_severity {
            continue;
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            f.severity,
            format!("DNS finding ({}): {}", f.kind, f.reason),
            EventDetails {
                process: f.process.clone(),
                host: f.domain.clone(),
                country: None,
                evidence: f.evidence.clone(),
            },
        ));
    }

    out
}

fn eval_favourite(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let hosts = param_string_list(&rule.params, "hosts");
    let processes = param_string_list(&rule.params, "processes");
    if hosts.is_empty() && processes.is_empty() {
        return Vec::new();
    }
    let severity = param_severity(&rule.params, Severity::Info);
    let mut emitted: HashSet<(String, String)> = HashSet::new();
    let mut out = Vec::new();

    for s in tick.sockets {
        let Some(remote) = s.remote else {
            continue;
        };
        let ip = remote.ip();
        let ip_str = ip.to_string();
        let proc_name = s.proc_.as_ref().map_or("unknown", |p| p.name.as_str());
        let proc_opt = s.proc_.as_ref().map(|p| p.name.clone());
        let proc_match = s.proc_.as_ref().is_some_and(|p| {
            processes
                .iter()
                .any(|want| want.eq_ignore_ascii_case(&p.name))
        });
        let e = tick.enrich.enrich(ip);
        let host_match = hosts.iter().any(|want| {
            want.eq_ignore_ascii_case(&ip_str)
                || e.domain.as_deref().is_some_and(|d| host_matches(d, want))
                || e.rdns.as_deref().is_some_and(|d| host_matches(d, want))
        });
        if !proc_match && !host_match {
            continue;
        }
        let host_label = e
            .domain
            .clone()
            .or_else(|| e.rdns.clone())
            .unwrap_or_else(|| ip_str.clone());
        let dedup_key = (proc_name.to_ascii_lowercase(), host_label.to_ascii_lowercase());
        if !emitted.insert(dedup_key) {
            continue;
        }
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("Favourite active: {proc_name} -> {host_label}"),
            EventDetails {
                process: proc_opt,
                host: Some(host_label),
                country: e.country,
                evidence: vec![format!("remote={remote} ip={ip_str}")],
            },
        ));
    }

    out
}

fn eval_country(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let in_set: HashSet<String> = param_string_list(&rule.params, "in")
        .into_iter()
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let not_in_set: HashSet<String> = param_string_list(&rule.params, "not_in")
        .into_iter()
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if in_set.is_empty() && not_in_set.is_empty() {
        return Vec::new();
    }
    let severity = param_severity(&rule.params, Severity::Medium);
    let mut emitted: HashSet<(String, String, String)> = HashSet::new();
    let mut out = Vec::new();

    for s in tick.sockets {
        let Some(remote) = s.remote else {
            continue;
        };
        let ip = remote.ip();
        if matches!(
            AddrScope::of(ip),
            AddrScope::Private | AddrScope::Loopback | AddrScope::LinkLocal | AddrScope::Multicast
        ) {
            continue;
        }
        let e = tick.enrich.enrich(ip);
        let Some(raw_cc) = e.country.as_deref() else {
            continue;
        };
        let cc = raw_cc.trim().to_ascii_uppercase();
        if cc.is_empty() {
            continue;
        }
        let in_match = !in_set.is_empty() && in_set.contains(&cc);
        let not_in_match = !not_in_set.is_empty() && !not_in_set.contains(&cc);
        if !in_match && !not_in_match {
            continue;
        }
        let proc_name = s.proc_.as_ref().map_or("unknown", |p| p.name.as_str());
        let dedup_key = (proc_name.to_ascii_lowercase(), ip.to_string(), cc.clone());
        if !emitted.insert(dedup_key) {
            continue;
        }
        let ev_line = match &e.as_name {
            Some(as_name) => format!("remote={remote} country={cc} as_name={as_name}"),
            None => format!("remote={remote} country={cc}"),
        };
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("Connection to country {cc}: {proc_name} -> {ip}"),
            EventDetails {
                process: s.proc_.as_ref().map(|p| p.name.clone()),
                host: Some(ip.to_string()),
                country: Some(cc),
                evidence: vec![ev_line],
            },
        ));
    }

    out
}

fn eval_asn(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent> {
    let in_set = param_asn_set(&rule.params, "in");
    let not_in_set = param_asn_set(&rule.params, "not_in");
    if in_set.is_empty() && not_in_set.is_empty() {
        return Vec::new();
    }
    let severity = param_severity(&rule.params, Severity::Medium);
    let mut emitted: HashSet<(String, String, u32)> = HashSet::new();
    let mut out = Vec::new();

    for s in tick.sockets {
        let Some(remote) = s.remote else {
            continue;
        };
        let ip = remote.ip();
        if matches!(
            AddrScope::of(ip),
            AddrScope::Private | AddrScope::Loopback | AddrScope::LinkLocal | AddrScope::Multicast
        ) {
            continue;
        }
        let e = tick.enrich.enrich(ip);
        let Some(asn) = e.asn else {
            continue;
        };
        let in_match = !in_set.is_empty() && in_set.contains(&asn);
        let not_in_match = !not_in_set.is_empty() && !not_in_set.contains(&asn);
        if !in_match && !not_in_match {
            continue;
        }
        let proc_name = s.proc_.as_ref().map_or("unknown", |p| p.name.as_str());
        let dedup_key = (proc_name.to_ascii_lowercase(), ip.to_string(), asn);
        if !emitted.insert(dedup_key) {
            continue;
        }
        let ev_line = match &e.as_name {
            Some(as_name) => format!("remote={remote} asn=AS{asn} as_name={as_name}"),
            None => format!("remote={remote} asn=AS{asn}"),
        };
        out.push(make_event(
            rule,
            tick.now_ms,
            severity,
            format!("Connection to AS{asn}: {proc_name} -> {ip}"),
            EventDetails {
                process: s.proc_.as_ref().map(|p| p.name.clone()),
                host: Some(ip.to_string()),
                country: e.country,
                evidence: vec![ev_line],
            },
        ));
    }

    out
}
