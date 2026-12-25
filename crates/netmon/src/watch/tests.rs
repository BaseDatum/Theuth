//! Unit tests for `crates/netmon/src/watch` and `net_watch` (lane `L4-watch-sensor`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use ::tools::{SessionResources, Tool, ToolCx};
use runtime::SessionId;
use serde_json::json;

use crate::NetmonActor;
use crate::enrich::Enrich;
use crate::observe::{Observers, SocketSource};
use crate::store::{SeenKind, Store};
use crate::tools::NetmonCtx;
use crate::tools::watch::{NetWatchArgs, NetWatchTool, WatchAction};
use crate::types::{
    Enrichment, Finding, ListHit, ProcRef, Proto, Severity, SocketRow, WatchEvent, WatchFile,
    WatchKind, WatchRule,
};

use super::eval::{evaluate_rule, parse_byte_threshold};
use super::store::{DEDUP_COOLDOWN_MS, WatchEngine, validate_rule_name};
use super::{MAX_WATCH_EVENTS, WATCH_EVENT_TTL_MS, WatchTick, ulid};

const DAY_MS: i64 = 86_400_000;

struct MockEnrich {
    map: HashMap<IpAddr, Enrichment>,
}

impl MockEnrich {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }

    fn insert(mut self, ip: &str, e: Enrichment) -> Self {
        self.map.insert(ip.parse().unwrap(), e);
        self
    }
}

impl Enrich for MockEnrich {
    fn enrich(&self, ip: IpAddr) -> Enrichment {
        self.map
            .get(&ip)
            .cloned()
            .unwrap_or_else(|| Enrichment::bare(ip))
    }

    fn lookup_domain(&self, _name: &str) -> Vec<ListHit> {
        Vec::new()
    }
}

struct StaticSockets(Vec<SocketRow>);

impl SocketSource for StaticSockets {
    fn name(&self) -> &'static str {
        "test_sockets"
    }

    fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>> {
        Ok(self.0.clone())
    }

    fn blind_spots(&self) -> Vec<String> {
        Vec::new()
    }
}

fn sock(proc_name: &str, remote_ip: &str, port: u16) -> SocketRow {
    SocketRow {
        proto: Proto::Tcp,
        local: "127.0.0.1:51000".parse().unwrap(),
        remote: Some(SocketAddr::new(remote_ip.parse().unwrap(), port)),
        state: Some("established".into()),
        proc_: Some(ProcRef {
            pid: 42,
            name: proc_name.into(),
            path: None,
            user: None,
        }),
        bytes_in: None,
        bytes_out: None,
    }
}

fn rule(name: &str, kind: WatchKind, params: serde_json::Value) -> WatchRule {
    WatchRule {
        name: name.into(),
        kind,
        params,
        min_severity: Severity::Low,
        learning_days: 7,
        muted_until: None,
    }
}

fn tick_at<'a>(t: &WatchTick<'a>, now_ms: i64) -> WatchTick<'a> {
    WatchTick {
        now_ms,
        history_since: t.history_since,
        sockets: t.sockets,
        new_findings: t.new_findings,
        sightings: t.sightings,
        enrich: t.enrich,
        store: t.store,
        proc_bytes_window: t.proc_bytes_window,
    }
}

fn tool_cx(dir: &std::path::Path) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: "watch-test".into(),
        quiet: false,
        resources: SessionResources::durable_arc(dir),
        cancel: tokio_util::sync::CancellationToken::new(),
        promote_after: None,
    }
}

#[test]
fn ulid_is_26_chars_crockford_and_monotonic() {
    let alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    assert_eq!(ulid::encode(0, 0), "0".repeat(26));
    assert_eq!(
        ulid::encode((1u64 << 48) - 1, (1u128 << 80) - 1),
        "7ZZZZZZZZZZZZZZZZZZZZZZZZZ"
    );

    let ts = 1_766_600_000_000i64;
    let mut prev = ulid::generate(ts);
    assert_eq!(prev.len(), 26);
    assert!(
        prev.chars().all(|c| alphabet.contains(c)),
        "bad ulid: {prev}"
    );

    for _ in 0..200 {
        let cur = ulid::generate(ts);
        assert_eq!(cur.len(), 26);
        assert!(cur.chars().all(|c| alphabet.contains(c)), "bad ulid: {cur}");
        assert!(prev < cur, "expected strict monotonicity: {prev} < {cur}");
        prev = cur;
    }

    let next_ms = ulid::generate(ts + 1);
    assert!(
        prev < next_ms,
        "expected next ms > prev: {prev} < {next_ms}"
    );
}

#[test]
fn parse_byte_threshold_handles_units() {
    assert_eq!(parse_byte_threshold("512B").unwrap(), 512);
    assert_eq!(parse_byte_threshold("512b").unwrap(), 512);
    assert_eq!(parse_byte_threshold("100KB").unwrap(), 100 * 1024);
    assert_eq!(parse_byte_threshold("100k").unwrap(), 100 * 1024);
    assert_eq!(parse_byte_threshold("500MB").unwrap(), 500 * 1024 * 1024);
    assert_eq!(parse_byte_threshold("500M").unwrap(), 500 * 1024 * 1024);
    assert_eq!(parse_byte_threshold("1.5GB").unwrap(), 1_610_612_736);
    assert_eq!(parse_byte_threshold("2TB").unwrap(), 2 * 1024u64.pow(4));
    assert_eq!(parse_byte_threshold(" 256 KiB ").unwrap(), 256 * 1024);

    assert!(parse_byte_threshold("").is_err());
    assert!(parse_byte_threshold("MB").is_err());
    assert!(parse_byte_threshold("-10MB").is_err());
    assert!(parse_byte_threshold("10XB").is_err());
    assert!(parse_byte_threshold("1.2.3GB").is_err());
}

#[test]
fn watch_store_arm_list_disarm_atomic_roundtrip() {
    assert!(validate_rule_name("feodo_hits").is_ok());
    assert!(validate_rule_name("a1-b2_c3").is_ok());
    assert!(validate_rule_name("").is_err());
    assert!(validate_rule_name("BadUpper").is_err());
    assert!(validate_rule_name("-leading").is_err());
    assert!(validate_rule_name("bad space").is_err());
    assert!(validate_rule_name(&"a".repeat(65)).is_err());

    let dir = tempfile::tempdir().unwrap();
    let engine = WatchEngine::new(dir.path());
    let empty = engine.load().unwrap();
    assert_eq!(empty.version, 1);
    assert!(empty.rules.is_empty());
    assert!(empty.events.is_empty());

    let r1 = rule("feodo", WatchKind::ListHit, json!({"lists": ["feodo"]}));
    let r2 = rule(
        "foreign",
        WatchKind::Country,
        json!({"not_in": ["US", "DE"]}),
    );
    let f = engine.arm(r1.clone()).unwrap();
    assert_eq!(f.rules.len(), 1);
    let f = engine.arm(r2.clone()).unwrap();
    assert_eq!(f.rules.len(), 2);

    // Upsert replaces in place.
    let mut r1_updated = r1;
    r1_updated.min_severity = Severity::High;
    let f = engine.arm(r1_updated.clone()).unwrap();
    assert_eq!(f.rules.len(), 2);
    assert_eq!(f.rules[0].min_severity, Severity::High);

    // Atomic write leaves no `.tmp.` artifact behind.
    let netmon_dir = crate::netmon_dir(dir.path());
    for entry in std::fs::read_dir(&netmon_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "leftover temp file: {name}");
    }

    // Roundtrip from a fresh handle.
    let reloaded = WatchEngine::new(dir.path()).load().unwrap();
    assert_eq!(reloaded.version, 1);
    assert_eq!(reloaded.rules, vec![r1_updated, r2]);

    // Disarm existing and absent rules.
    let (removed, after) = engine.disarm("feodo").unwrap();
    assert!(removed);
    assert_eq!(after.rules.len(), 1);
    assert_eq!(after.rules[0].name, "foreign");

    let (removed_missing, _) = engine.disarm("nonexistent").unwrap();
    assert!(!removed_missing);
}

#[test]
fn eval_list_hit_country_asn_threshold_dns_finding_and_new_destination_learning_window() {
    let now = 1_766_600_000_000i64;
    let mut e_bad = Enrichment::bare("1.2.3.4".parse().unwrap());
    e_bad.country = Some("RU".into());
    e_bad.asn = Some(64512);
    e_bad.as_name = Some("BadNet".into());
    e_bad.domain = Some("evil.example".into());
    e_bad.list_hits.push(ListHit {
        list: "feodo".into(),
        entry: "1.2.3.4/32".into(),
        licence: "CC0".into(),
    });

    let mut e_us = Enrichment::bare("8.8.4.4".parse().unwrap());
    e_us.country = Some("US".into());
    e_us.asn = Some(15169);
    e_us.domain = Some("dns.google".into());

    let enrich = MockEnrich::new()
        .insert("1.2.3.4", e_bad)
        .insert("8.8.4.4", e_us);

    let sockets = vec![sock("curl", "1.2.3.4", 443), sock("dig", "8.8.4.4", 53)];
    let findings = vec![
        Finding {
            id: "f1".into(),
            kind: "dga".into(),
            severity: Severity::High,
            reason: "high entropy domain".into(),
            evidence: vec!["q=xj29kq.biz".into()],
            first_seen: now,
            last_seen: now,
            process: Some("curl".into()),
            domain: Some("xj29kq.biz".into()),
        },
        Finding {
            id: "f2".into(),
            kind: "nxdomain_burst".into(),
            severity: Severity::Low,
            reason: "burst".into(),
            evidence: vec![],
            first_seen: now,
            last_seen: now,
            process: Some("curl".into()),
            domain: None,
        },
    ];

    let mut store = Store::in_memory().unwrap();
    let sightings = vec![
        (
            SeenKind::ProcessDomain,
            "curl → brandnew.example".to_owned(),
            now,
            Some("curl".to_owned()),
        ),
        (
            SeenKind::Domain,
            "brandnew.example".to_owned(),
            now,
            Some("curl".to_owned()),
        ),
        (SeenKind::Process, "brandnewproc".to_owned(), now, None),
    ];
    store.see(&sightings).unwrap();

    let proc_bytes = |metric: &str, _win: i64, group: &str| -> u64 {
        if metric == "bytes_out" && (group == "curl" || group == "*") {
            600 * 1024 * 1024
        } else {
            1024
        }
    };

    // 1. Learning window blocks NewDestination & NewProcessOnline before learning_days.
    let tick_learning = WatchTick {
        now_ms: now,
        history_since: Some(now - 3 * DAY_MS),
        sockets: &sockets,
        new_findings: &findings,
        sightings: &sightings,
        enrich: &enrich,
        store: Some(&store),
        proc_bytes_window: &proc_bytes,
    };
    let r_new_dest = rule(
        "new_dest",
        WatchKind::NewDestination,
        json!({"process": "*"}),
    );
    let r_new_proc = rule("new_proc", WatchKind::NewProcessOnline, json!({}));
    assert!(evaluate_rule(&r_new_dest, &tick_learning).is_empty());
    assert!(evaluate_rule(&r_new_proc, &tick_learning).is_empty());

    // 2. After learning_days, both fire!
    let tick_mature = WatchTick {
        now_ms: now,
        history_since: Some(now - 8 * DAY_MS),
        sockets: &sockets,
        new_findings: &findings,
        sightings: &sightings,
        enrich: &enrich,
        store: Some(&store),
        proc_bytes_window: &proc_bytes,
    };
    let ev_dest = evaluate_rule(&r_new_dest, &tick_mature);
    assert_eq!(ev_dest.len(), 1);
    assert!(ev_dest[0].title.contains("brandnew.example"));
    assert_eq!(ev_dest[0].process.as_deref(), Some("curl"));

    let ev_proc = evaluate_rule(&r_new_proc, &tick_mature);
    assert_eq!(ev_proc.len(), 1);
    assert!(ev_proc[0].title.contains("brandnewproc"));

    // 3. ListHit, Country, ASN, Threshold, DnsFinding, Favourite.
    let ev_list = evaluate_rule(
        &rule("feodo", WatchKind::ListHit, json!({"lists": ["feodo"]})),
        &tick_mature,
    );
    assert_eq!(ev_list.len(), 1);
    assert_eq!(ev_list[0].severity, Severity::High);
    assert!(ev_list[0].title.contains("feodo"));

    let ev_country = evaluate_rule(
        &rule(
            "non_us",
            WatchKind::Country,
            json!({"not_in": ["US", "DE"]}),
        ),
        &tick_mature,
    );
    assert_eq!(ev_country.len(), 1);
    assert_eq!(ev_country[0].country.as_deref(), Some("RU"));

    let ev_asn = evaluate_rule(
        &rule("watch_asn", WatchKind::Asn, json!({"in": ["AS64512"]})),
        &tick_mature,
    );
    assert_eq!(ev_asn.len(), 1);
    assert!(ev_asn[0].title.contains("AS64512"));

    let ev_thresh = evaluate_rule(
        &rule(
            "big_upload",
            WatchKind::Threshold,
            json!({"metric": "bytes_out", "group": "process", "over": "500MB", "window": "10m"}),
        ),
        &tick_mature,
    );
    assert_eq!(ev_thresh.len(), 1);
    assert_eq!(ev_thresh[0].process.as_deref(), Some("curl"));

    let ev_dns = evaluate_rule(
        &rule(
            "dns_dga",
            WatchKind::DnsFinding,
            json!({"kinds": ["dga", "tunnel"]}),
        ),
        &tick_mature,
    );
    assert_eq!(ev_dns.len(), 1);
    assert!(ev_dns[0].title.contains("dga"));

    let mut r_fav = rule(
        "fav",
        WatchKind::Favourite,
        json!({"hosts": ["dns.google"], "processes": []}),
    );
    r_fav.min_severity = Severity::Info;
    let ev_fav = evaluate_rule(&r_fav, &tick_mature);
    assert_eq!(ev_fav.len(), 1);
    assert_eq!(ev_fav[0].severity, Severity::Info);

    // 4. muted_until suppresses evaluation.
    let mut r_muted = rule("feodo_muted", WatchKind::ListHit, json!({}));
    r_muted.muted_until = Some(now + 60_000);
    assert!(evaluate_rule(&r_muted, &tick_mature).is_empty());

    // 5. 60 s dedup cooldown via WatchEngine.
    let dir = tempfile::tempdir().unwrap();
    let engine = WatchEngine::new(dir.path());
    engine
        .arm(rule(
            "feodo",
            WatchKind::ListHit,
            json!({"lists": ["feodo"]}),
        ))
        .unwrap();
    let fired1 = engine.evaluate_tick(&tick_mature).unwrap();
    assert_eq!(fired1.len(), 1);

    let tick_soon = tick_at(&tick_mature, now + DEDUP_COOLDOWN_MS / 2);
    assert!(engine.evaluate_tick(&tick_soon).unwrap().is_empty());

    let tick_after = tick_at(&tick_mature, now + DEDUP_COOLDOWN_MS + 1);
    assert_eq!(engine.evaluate_tick(&tick_after).unwrap().len(), 1);

    // 6. 500-event ring cap & 7-day pruning.
    let prune_dir = tempfile::tempdir().unwrap();
    let prune_engine = WatchEngine::new(prune_dir.path());
    prune_engine
        .arm(rule(
            "feodo",
            WatchKind::ListHit,
            json!({"lists": ["feodo"]}),
        ))
        .unwrap();
    let mut seed = prune_engine.load().unwrap();
    // 1 expired event (8 days old) + 505 fresh events.
    seed.events.push(WatchEvent {
        id: ulid::generate(now - WATCH_EVENT_TTL_MS - DAY_MS),
        rule: "feodo".into(),
        kind: WatchKind::ListHit,
        ts: now - WATCH_EVENT_TTL_MS - DAY_MS,
        severity: Severity::High,
        title: "expired".into(),
        process: None,
        host: None,
        country: None,
        evidence: vec![],
    });
    for i in 0..505i64 {
        let ts = now - 10_000 + i;
        seed.events.push(WatchEvent {
            id: ulid::generate(ts),
            rule: "feodo".into(),
            kind: WatchKind::ListHit,
            ts,
            severity: Severity::High,
            title: format!("seed-{i}"),
            process: None,
            host: None,
            country: None,
            evidence: vec![],
        });
    }
    std::fs::write(prune_engine.path(), serde_json::to_string(&seed).unwrap()).unwrap();

    let added = prune_engine.evaluate_tick(&tick_mature).unwrap();
    assert_eq!(added.len(), 1);
    let after_prune = prune_engine.load().unwrap();
    assert_eq!(after_prune.events.len(), MAX_WATCH_EVENTS);
    assert!(
        after_prune.events.iter().all(|e| e.title != "expired"),
        "8-day-old event should have been pruned"
    );
    assert_eq!(after_prune.events.last().unwrap().id, added[0].id);
}

#[tokio::test]
async fn net_watch_tool_arm_list_events_disarm_and_cards_validate() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Arc::new(NetmonCtx::offline(dir.path().to_path_buf()));
    let tool = NetWatchTool { ctx: ctx.clone() };

    // Missing rule on arm -> error.
    let err_out = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Arm,
                rule: None,
                name: None,
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(err_out.is_error);

    // Arm rule with default draft_routine=true.
    let r = rule("feodo", WatchKind::ListHit, json!({"lists": ["feodo"]}));
    let arm_out = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Arm,
                rule: Some(r.clone()),
                name: None,
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(!arm_out.is_error, "{}", arm_out.content);
    let arm_v = arm_out.structured.unwrap();
    assert_eq!(arm_v["available"], true);
    assert_eq!(arm_v["action"], "arm");
    assert_eq!(arm_v["rules_count"], 1);
    assert_eq!(arm_v["sources"], json!(["watch_rules"]));
    assert_eq!(arm_v["blind_spots"], json!([]));
    assert_eq!(arm_v["routine_draft"]["name"], "net-watch-feodo");
    assert_eq!(
        arm_v["routine_draft"]["when"],
        "net_watch.py rule=feodo min_severity=low"
    );
    assert_eq!(arm_v["routine_draft"]["every"], "15s");
    assert_eq!(arm_v["routine_draft"]["fire"], "on_change");
    surface::parse(&arm_v["card"].to_string()).unwrap();

    // Arm with draft_routine=false omits draft.
    let arm_nodraft = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Arm,
                rule: Some(r),
                name: None,
                draft_routine: Some(false),
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(arm_nodraft.structured.unwrap()["routine_draft"].is_null());

    // List rules.
    let list_out = tool
        .call(
            NetWatchArgs {
                action: WatchAction::List,
                rule: None,
                name: None,
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(!list_out.is_error);
    let list_v = list_out.structured.unwrap();
    assert_eq!(list_v["action"], "list");
    assert_eq!(list_v["rules"].as_array().unwrap().len(), 1);
    surface::parse(&list_v["card"].to_string()).unwrap();

    // Empty events card validates.
    let empty_ev = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Events,
                rule: None,
                name: Some("feodo".into()),
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(!empty_ev.is_error);
    surface::parse(&empty_ev.structured.unwrap()["card"].to_string()).unwrap();

    // Fire an event then read events.
    let mut e_bad = Enrichment::bare("1.2.3.4".parse().unwrap());
    e_bad.list_hits.push(ListHit {
        list: "feodo".into(),
        entry: "1.2.3.4/32".into(),
        licence: "CC0".into(),
    });
    let enrich = MockEnrich::new().insert("1.2.3.4", e_bad);
    let sockets = vec![sock("curl", "1.2.3.4", 443)];
    let zero_bytes = |_: &str, _: i64, _: &str| 0u64;
    let tick = WatchTick {
        now_ms: 1_766_600_000_000,
        history_since: None,
        sockets: &sockets,
        new_findings: &[],
        sightings: &[],
        enrich: &enrich,
        store: None,
        proc_bytes_window: &zero_bytes,
    };
    assert_eq!(ctx.watch.evaluate_tick(&tick).unwrap().len(), 1);

    let ev_out = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Events,
                rule: None,
                name: Some("feodo".into()),
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(!ev_out.is_error);
    let ev_v = ev_out.structured.unwrap();
    assert_eq!(ev_v["action"], "events");
    assert_eq!(ev_v["events"].as_array().unwrap().len(), 1);
    surface::parse(&ev_v["card"].to_string()).unwrap();

    // Disarm rule.
    let disarm_out = tool
        .call(
            NetWatchArgs {
                action: WatchAction::Disarm,
                rule: None,
                name: Some("feodo".into()),
                draft_routine: None,
                engine: None,
            },
            tool_cx(dir.path()),
        )
        .await
        .unwrap();
    assert!(!disarm_out.is_error);
    let disarm_v = disarm_out.structured.unwrap();
    assert_eq!(disarm_v["action"], "disarm");
    assert_eq!(disarm_v["removed"], true);
    assert_eq!(disarm_v["rules_count"], 0);
    surface::parse(&disarm_v["card"].to_string()).unwrap();
}

#[test]
fn actor_tick_evaluates_watch_rules_and_writes_watch_json() {
    let dir = tempfile::tempdir().unwrap();
    let watch = Arc::new(WatchEngine::new(dir.path()));
    watch
        .arm(rule(
            "feodo",
            WatchKind::ListHit,
            json!({"lists": ["feodo"]}),
        ))
        .unwrap();
    watch
        .arm(rule(
            "foreign",
            WatchKind::Country,
            json!({"not_in": ["US"]}),
        ))
        .unwrap();

    let mut e_bad = Enrichment::bare("1.2.3.4".parse().unwrap());
    e_bad.country = Some("RU".into());
    e_bad.list_hits.push(ListHit {
        list: "feodo".into(),
        entry: "1.2.3.4/32".into(),
        licence: "CC0".into(),
    });
    let enrich = Arc::new(MockEnrich::new().insert("1.2.3.4", e_bad));

    let mut observers = Observers::default();
    observers
        .sockets
        .push(Box::new(StaticSockets(vec![sock("curl", "1.2.3.4", 443)])));

    let mut actor =
        NetmonActor::with_data_dir(observers, dir.path(), enrich).with_watch(watch.clone());
    actor.tick_at(1_766_600_000_000);

    let raw = std::fs::read_to_string(watch.path()).unwrap();
    let persisted: WatchFile = serde_json::from_str(&raw).unwrap();
    assert_eq!(persisted.version, 1);
    assert_eq!(persisted.events.len(), 2);
    assert!(persisted.events.iter().all(|e| e.id.len() == 26));
    assert!(persisted.events.iter().any(|e| e.rule == "feodo"));
    assert!(persisted.events.iter().any(|e| e.rule == "foreign"));
}
