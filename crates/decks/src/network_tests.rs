//! Unit tests for the built-in `network` Deck template, world map, and mesh sources (lane `L5-network-deck`).

use ::runtime::Runtime;
use ::tools::ToolRegistry;
use document::deck::SectionKind;
use document::{DocumentActor, DocumentsConfig, Principal};
use kameo::actor::Spawn;
use serde_json::json;
use tempfile::TempDir;

use crate::mesh::{SourceEventKind, sanitize_and_validate_source_event};
use crate::model::{ScriptMode, ScriptStatus};
use crate::network_template::{
    DBIP_ATTRIBUTION, NETWORK_MESH_SNAPSHOT_SCHEMA, NETWORK_TEMPLATE_ID, network_declared_actions,
    network_mesh_source_event, network_script, network_world_map_html,
};
use crate::owner::{CreateDeckMsg, DeckSupervisor};
use crate::store::DeckStore;

#[test]
fn network_world_map_embeds_natural_earth_topojson_with_no_cdn() {
    let html = network_world_map_html();

    assert!(
        !html.contains("/*__WORLD_TOPOJSON__*/"),
        "placeholder must be fully substituted"
    );
    assert!(
        html.contains("\"Topology\""),
        "embedded Natural Earth 110m TopoJSON Topology object must be present"
    );
    assert!(
        html.contains("\"countries\""),
        "embedded Natural Earth 110m countries geometry collection must be present"
    );
    assert!(
        html.contains("United States of America"),
        "real Natural Earth country properties must be embedded"
    );
    assert!(
        html.contains(DBIP_ATTRIBUTION),
        "mandatory DB-IP attribution must appear in world-map HTML"
    );
    assert!(
        html.contains("window.theuthDeck"),
        "world-map HTML must subscribe to live deck data via window.theuthDeck"
    );

    let lower = html.to_ascii_lowercase();
    assert!(
        !lower.contains("http://"),
        "strict CSP world-map HTML must contain zero http:// references"
    );
    assert!(
        !lower.contains("https://"),
        "strict CSP world-map HTML must contain zero https:// references"
    );
    assert!(
        !lower.contains("<script src="),
        "strict CSP world-map HTML must not load external scripts"
    );
    assert!(
        !lower.contains("<link "),
        "strict CSP world-map HTML must not load external stylesheets"
    );
    assert!(
        !lower.contains("fetch("),
        "strict CSP world-map HTML must not call fetch()"
    );
}

#[test]
fn network_declared_actions_cover_all_six_controls() {
    let actions = network_declared_actions();
    let names: Vec<&str> = actions.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "start_capture",
            "stop_capture",
            "set_window",
            "set_group_by",
            "set_engines",
            "pause_refresh",
        ]
    );

    for action in &actions {
        assert!(!action.title.trim().is_empty());
        assert!(!action.description.trim().is_empty());
        assert!(action.mutates_state);
        assert!(action.allow_while_paused);
        let validator = jsonschema::validator_for(&action.schema);
        assert!(
            validator.is_ok(),
            "action `{}` has invalid JSON schema: {:?}",
            action.name,
            validator.err()
        );
    }

    // Spot-check schema validation against valid and invalid payloads.
    let set_window = actions.iter().find(|a| a.name == "set_window").unwrap();
    let v_win = jsonschema::validator_for(&set_window.schema).unwrap();
    assert!(v_win.validate(&json!({ "window": "15m" })).is_ok());
    assert!(v_win.validate(&json!({ "window": "99d" })).is_err());
    assert!(v_win.validate(&json!({})).is_err());

    let set_engines = actions.iter().find(|a| a.name == "set_engines").unwrap();
    let v_eng = jsonschema::validator_for(&set_engines.schema).unwrap();
    assert!(
        v_eng
            .validate(&json!({ "engines": ["local", "p50"] }))
            .is_ok()
    );
    assert!(v_eng.validate(&json!({ "engines": [] })).is_err());

    let pause = actions.iter().find(|a| a.name == "pause_refresh").unwrap();
    let v_pause = jsonschema::validator_for(&pause.schema).unwrap();
    assert!(v_pause.validate(&json!({ "paused": true })).is_ok());
    assert!(v_pause.validate(&json!({ "paused": "yes" })).is_err());
}

#[test]
fn network_mesh_source_event_builds_valid_ingestable_event() {
    let snapshot = json!({
        "rates": { "in_bps": 125_000.0, "out_bps": 42_500.0 },
        "top_processes": [
            { "name": "chrome", "bps": 98_000.0 }
        ],
        "countries": [
            { "country": "DE", "bytes": 1_240_000, "flows": 14, "threat": false }
        ],
        "connections_count": 28,
        "findings_count": 1,
        "capture_state": "ready"
    });

    let mut ev = network_mesh_source_event(
        "deck-net-1",
        "p50-netmon",
        "epoch-42",
        7,
        "p50",
        snapshot.clone(),
    );

    let validated = sanitize_and_validate_source_event(&mut ev);
    assert!(
        validated.is_ok(),
        "network_mesh_source_event must pass sanitize_and_validate_source_event: {:?}",
        validated.err()
    );
    assert_eq!(ev.deck_id, "deck-net-1");
    assert_eq!(ev.source_id, "p50-netmon");
    assert!(ev.source_epoch >= 1);
    assert_eq!(ev.seq, 7);
    assert!(!ev.replay);
    assert_eq!(ev.kind, SourceEventKind::Snapshot);
    assert_eq!(ev.payload["schema"], NETWORK_MESH_SNAPSHOT_SCHEMA);
    assert_eq!(ev.payload["engine"], "p50");
    assert_eq!(ev.payload["epoch"], "epoch-42");
    assert_eq!(ev.payload["snapshot"], snapshot);

    let metrics = ev.metrics.as_ref().expect("extracted numeric metrics");
    assert_eq!(metrics.get("rates_in_bps"), Some(&125_000.0));
    assert_eq!(metrics.get("rates_out_bps"), Some(&42_500.0));
    assert_eq!(metrics.get("connections_count"), Some(&28.0));
    assert_eq!(metrics.get("findings_count"), Some(&1.0));

    // Numeric epoch strings parse directly; seq=0 is clamped to >= 1 so validation still passes.
    let mut ev_num = network_mesh_source_event(
        "deck-net-1",
        "mac-333",
        "3",
        0,
        "333",
        json!({ "findings_count": 0 }),
    );
    assert_eq!(ev_num.source_epoch, 3);
    assert_eq!(ev_num.seq, 1);
    assert!(sanitize_and_validate_source_event(&mut ev_num).is_ok());
}

#[test]
fn network_script_is_portable_monty_python() {
    let code = network_script("deck-net-test", "Network monitor");
    assert!(code.contains("DECK_ID: str = \"deck-net-test\""));
    assert!(code.contains("DECK_TITLE: str = \"Network monitor\""));
    assert!(code.contains("async def on_start(last_state):"));
    assert!(code.contains("async def collect():"));
    assert!(code.contains("async def on_step():"));
    assert!(code.contains("async def on_action(action, args, ctx):"));
    assert!(code.contains("net_status"));
    assert!(code.contains("net_usage"));
    assert!(code.contains("net_connections"));
    assert!(code.contains("net_dns"));
    assert!(code.contains("net_capture"));
    assert!(code.contains("deck_emit("));
    assert!(code.contains("deck_sleep("));
    assert!(code.contains("deck_checkpoint("));
    assert!(code.contains(DBIP_ATTRIBUTION));
    assert!(code.contains(NETWORK_MESH_SNAPSHOT_SCHEMA));
    // Portable Monty subset: no classes, no generators.
    assert!(
        !code.contains("\nclass "),
        "Monty script must not define Python classes"
    );
    assert!(
        !code.contains(" yield "),
        "Monty script must not use generators"
    );
    // Monty's parser rejects `del` when it reaches it (a dry run with no traffic never does); use `.pop`.
    assert!(
        !code.lines().any(|l| l.trim_start().starts_with("del ")),
        "Monty script must not use `del`"
    );
}

#[tokio::test]
async fn create_network_deck_scaffolds_all_seven_sections_and_pending_script() {
    let _lock = crate::TEST_LOCK.lock().await;
    crate::evict_actor::<ToolRegistry>(::tools::REGISTRY_ACTOR).await;
    crate::evict_actor::<::tools::Approval>(::tools::APPROVAL_ACTOR).await;
    crate::evict_actor::<::tools::AskUser>(::tools::ASK_ACTOR).await;
    crate::evict_actor::<::tools::Jobs>(::tools::JOBS_ACTOR).await;

    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("create data_dir");

    let rt = Runtime::new(figment::Figment::new(), data_dir.clone());
    let registry = ::tools::registry::start(&rt).await.expect("tool registry");

    let doc_store = document::store::Store::open(&data_dir)
        .await
        .expect("doc store");
    let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
    let helper = document::helper::Helper::new(ev_tx, rt.shutdown.clone());
    let doc_actor = DocumentActor::spawn(DocumentActor::new(
        doc_store,
        helper,
        DocumentsConfig::default(),
        rt.clone(),
    ));

    let deck_store = DeckStore::open(&data_dir).await.expect("deck store");
    let (sup_inst, _shared) = DeckSupervisor::new(deck_store, rt, doc_actor, registry, None);
    let sup = DeckSupervisor::spawn(sup_inst);

    let detail = sup
        .ask(CreateDeckMsg {
            title: None,
            description: None,
            example: false,
            template: Some(NETWORK_TEMPLATE_ID.into()),
            project: None,
            by: Principal::Owner { device: None },
        })
        .send()
        .await
        .expect("create network deck");

    assert_eq!(detail.doc.title, "Network monitor");
    assert_eq!(detail.doc.sections.len(), 7);

    let expected: [(&str, SectionKind, u32, Option<u32>, &str); 7] = [
        ("Overview", SectionKind::JsonRender, 12, None, "overview"),
        (
            "Bandwidth",
            SectionKind::JsonRender,
            12,
            Some(320),
            "bandwidth",
        ),
        ("World Map", SectionKind::Html, 7, Some(420), "geo"),
        (
            "Traffic Flows",
            SectionKind::JsonRender,
            5,
            Some(420),
            "flows",
        ),
        (
            "Active Connections",
            SectionKind::JsonRender,
            12,
            None,
            "connections",
        ),
        ("DNS & Findings", SectionKind::JsonRender, 12, None, "dns"),
        (
            "Controls & Mesh Sources",
            SectionKind::Openui,
            12,
            None,
            "controls",
        ),
    ];

    for (sec, (exp_title, exp_kind, exp_span, exp_height, exp_key)) in
        detail.doc.sections.iter().zip(expected.iter())
    {
        assert_eq!(sec.title, *exp_title);
        assert_eq!(sec.kind, *exp_kind);
        assert_eq!(sec.col_span, *exp_span);
        assert_eq!(sec.height, *exp_height);
        assert_eq!(sec.data_key.as_deref(), Some(*exp_key));

        if sec.kind == SectionKind::JsonRender {
            let parsed = surface::parse(&sec.content);
            assert!(
                parsed.is_ok(),
                "json-render section `{}` failed surface::parse: {:?}",
                sec.title,
                parsed.err()
            );
        }
    }

    // World Map section carries embedded TopoJSON, DB-IP attribution, and zero external URLs.
    let map_sec = &detail.doc.sections[2];
    assert!(map_sec.content.contains("\"Topology\""));
    assert!(map_sec.content.contains("\"countries\""));
    assert!(map_sec.content.contains(DBIP_ATTRIBUTION));
    assert!(map_sec.content.contains("window.theuthDeck"));
    assert!(!map_sec.content.to_ascii_lowercase().contains("http://"));
    assert!(!map_sec.content.to_ascii_lowercase().contains("https://"));

    // Traffic Flows and Active Connections carry DB-IP attribution.
    assert!(detail.doc.sections[3].content.contains(DBIP_ATTRIBUTION));
    assert!(detail.doc.sections[4].content.contains(DBIP_ATTRIBUTION));

    // Pending script rev 1 exists with ScriptMode::Hybrid, 5 s cadence, and all 6 declared actions.
    assert!(detail.active_script.is_none());
    let pending = detail
        .pending_script
        .as_ref()
        .expect("pending script rev 1");
    assert_eq!(pending.rev, 1);
    assert_eq!(pending.status, ScriptStatus::PendingReview);
    assert_eq!(pending.mode, ScriptMode::Hybrid);
    assert_eq!(pending.interval_secs, Some(5));
    assert_eq!(pending.declared_actions.len(), 6);
    assert_eq!(detail.doc.script_ref.pending_rev, Some(1));
    assert_eq!(detail.doc.script_ref.active_rev, None);
    // `build_detail` reconciles `script_ref` from SQLite: `mode` names the ACTIVE script's mode, so it
    // stays empty until rev 1 is approved (the pending rev's mode is asserted `Hybrid` above).
    assert_eq!(detail.doc.script_ref.mode, None);

    // The script must run under Monty, not only read like Python (`del` is unsupported, for one): the same
    // dry run `deck_script_check` does, with tools stubbed. Needs the in-process interpreter.
    #[cfg(feature = "inproc-monty")]
    {
        let check = sup
            .ask(crate::owner::ScriptCheckMsg {
                deck_id: detail.doc.doc_id.clone(),
                code: pending.code.clone(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .expect("script check");
        assert!(
            check.exception.is_none(),
            "network script raised under Monty: {:?}",
            check.exception
        );
    }
}
