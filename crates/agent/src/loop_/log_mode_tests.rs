//! 232 §12: focused tests for `MemoryMode::Log` in the turn loop —
//! cache invariant across trims and coarsening, marker + ledger-below-markers
//! layout, direct tool gating & dispatch, `<log_hits>` prefetch, mode switching
//! + B3 private refusal, and isolated-memory session clamping.

use kameo::actor::Spawn;
use serde_json::Value;

use super::vision_fallback_tests::{Fake, Harness, system, texts};
use super::*;
use crate::endless::{EndlessConfig, TailMode, ViewBlock};
use crate::log_index::{LogConfig, LogIndex};

/// A registry for `rebase`'s `ListTools`; process-global, so one per scenario.
async fn registry() -> crate::TestDir {
    let scratch = crate::test_dir("log-mode-reg");
    let reg_rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    tools::registry::start(&reg_rt).await.unwrap();
    scratch
}

async fn send(h: &mut Harness, actor: &ActorRef<Session>, text: &str) {
    actor
        .tell(UserInput {
            channel: None,
            id: None,
            text: text.into(),
            files: Vec::new(),
            ticket: None,
            scope: None,
            defer: false,
        })
        .await
        .unwrap();
    h.drain_until(
        |e| matches!(e, AgentEvent::ContextChanged { reason, .. } if reason == "settled"),
    )
    .await;
}

fn tool_names(b: &Value) -> Vec<String> {
    b["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

/// The main (round) calls: title/summary frames carry no `tools` key.
async fn main_calls(h: &Harness) -> Vec<Value> {
    h.requests()
        .await
        .into_iter()
        .filter(|r| r["tools"].is_array())
        .collect()
}

/// Count of leading `messages` elements that are byte-identical between two requests.
fn shared_message_prefix(a: &Value, b: &Value) -> usize {
    let ma = a["messages"].as_array().unwrap();
    let mb = b["messages"].as_array().unwrap();
    ma.iter()
        .zip(mb.iter())
        .take_while(|(x, y)| serde_json::to_string(x).unwrap() == serde_json::to_string(y).unwrap())
        .count()
}

/// Indices of `<log ...>` marker messages (user role) in a request's `messages` array.
fn marker_indices(req: &Value) -> Vec<usize> {
    req["messages"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            if m["role"].as_str() != Some("user") {
                return None;
            }
            let s = m["content"].as_str().unwrap_or("");
            s.contains("<log seq=").then_some(i)
        })
        .collect()
}

/// Index of the `<ledger_snapshot>` message (user role) in a request's `messages` array.
fn ledger_index(req: &Value) -> Option<usize> {
    req["messages"].as_array().unwrap().iter().position(|m| {
        m["role"].as_str() == Some("user")
            && m["content"]
                .as_str()
                .unwrap_or("")
                .contains("<ledger_snapshot>")
    })
}

#[test]
fn memory_mode_log_parse_display_and_notes() {
    assert_eq!(MemoryMode::Log.as_str(), "log");
    assert_eq!(MemoryMode::Log.to_string(), "log");
    assert_eq!("log".parse::<MemoryMode>().unwrap(), MemoryMode::Log);
    assert_eq!(serde_json::to_string(&MemoryMode::Log).unwrap(), "\"log\"");
    assert_eq!(
        serde_json::from_str::<MemoryMode>("\"log\"").unwrap(),
        MemoryMode::Log
    );
    assert_eq!(
        crate::endless_ext::input_note("<log_hits>\nseq 1: hi\n</log_hits>"),
        Some("seq 1: hi")
    );
    let m = crate::endless::SessionMemory {
        mode: MemoryMode::Log,
        ..Default::default()
    };
    assert!(crate::endless_ext::reply(MemoryMode::Log, &m).contains("Log mode on"));
    assert!(crate::endless_ext::status(&m).contains("log mode"));
}

#[test]
fn log_mode_anthropic_view_marks_place_deep_on_markers_and_last_on_ledger() {
    let blocks = vec![
        ViewBlock {
            text: "<log seq=\"0-5\" turns=\"2\">batch 1</log>".into(),
            mark: true,
        },
        ViewBlock {
            text: "<log seq=\"6-11\" turns=\"2\">batch 2</log>".into(),
            mark: true,
        },
        ViewBlock {
            text: "<ledger_snapshot>\n...\n</ledger_snapshot>".into(),
            mark: false,
        },
    ];
    let msgs = frame::view_messages(&blocks, Transport::Anthropic);
    assert_eq!(msgs.len(), 3);
    assert!(msgs[0].options.is_none(), "older marker batch unmarked");
    assert!(
        msgs[1].options.is_some(),
        "deep mark lands on the last marker block (previous view end)"
    );
    assert!(
        msgs[2].options.is_some(),
        "last mark lands on the ledger snapshot below the markers"
    );
}

#[test]
fn isolated_memory_sessions_clamps_to_lineage() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = crate::test_dir("log-iso");
        let store = Store::open(&dir.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let desk_root = SessionId::new();
        let child = SessionId::new();
        let grandchild = SessionId::new();
        let other = SessionId::new();
        store
            .create_session(desk_root, "openai/textonly", None, None, None)
            .await
            .unwrap();
        store
            .create_session(child, "openai/textonly", Some(desk_root), None, None)
            .await
            .unwrap();
        store
            .create_session(grandchild, "openai/textonly", Some(child), None, None)
            .await
            .unwrap();
        store
            .create_session(other, "openai/textonly", None, None, None)
            .await
            .unwrap();

        // Non-isolated sessions are unrestricted.
        assert_eq!(store.isolated_memory_sessions(other).await.unwrap(), None);

        // Mark desk_root as isolated_memory = true.
        store
            .set_memory_identity(desk_root, "ops", true)
            .await
            .unwrap();
        for s in [desk_root, child, grandchild] {
            let allowed = store
                .isolated_memory_sessions(s)
                .await
                .unwrap()
                .expect("isolated lineage must clamp");
            assert!(allowed.contains(&desk_root), "{allowed:?}");
            assert!(allowed.contains(&child), "{allowed:?}");
            assert!(allowed.contains(&grandchild), "{allowed:?}");
            assert!(!allowed.contains(&other), "{allowed:?}");
        }
        // Unknown session fails closed (Err).
        assert!(
            store
                .isolated_memory_sessions(SessionId::new())
                .await
                .is_err()
        );
    });
}

#[test]
fn log_mode_switching_and_private_refusal() {
    crate::with_test_registry(scenario_switching_and_private());
}

async fn scenario_switching_and_private() {
    let _reg_dir = registry().await;
    // 1. Private (:memory:) store refuses MemoryMode::Log with the B3 message.
    {
        let h = Harness::new(Fake::compact_held(Duration::ZERO)).await;
        let priv_store = Store::open_memory().await.unwrap();
        let priv_id = SessionId::new();
        priv_store
            .create_session(priv_id, "openai/textonly", None, None, None)
            .await
            .unwrap();
        let session = Session::new(
            priv_id,
            0,
            (
                h.catalog.resolve("openai/textonly", &|_| true).unwrap(),
                None,
            ),
            None,
            SessionState::resume(0, None, Vec::new()),
            Arc::new(AgentConfig::default()),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            priv_store,
            h.client.clone(),
            Auth::stub(&h.dir),
            h.rt.clone(),
            h.catalog.clone(),
            None,
            Arc::new(Semaphore::new(1)),
            SessionResources::durable_arc(&h.dir),
        );
        let actor = Session::spawn(session);
        let err = actor
            .ask(SetMemoryNow {
                mode: MemoryMode::Log,
                filter: UnitFilter::All,
                restore_previous: false,
            })
            .await
            .unwrap_err();
        let msg = match err {
            kameo::error::SendError::HandlerError(m) => m,
            other => panic!("expected HandlerError, got {other:?}"),
        };
        assert_eq!(
            msg,
            "log mode needs the on-disk index; private sessions cannot use it"
        );
    }

    // 2. Durable store: Epochs -> Log (immediate trim if over high) -> restore_previous (Epochs with marker head).
    let mut h = Harness::new(Fake::compact_held(Duration::ZERO)).await;
    let log_cfg = LogConfig {
        marker_turns: 1,
        prefetch_bytes: 0,
        ..LogConfig::default()
    };
    let log = LogIndex::open(
        h.dir.join("log.sqlite"),
        h.dir.join("sessions.sqlite"),
        log_cfg,
    )
    .await
    .unwrap();
    h.store.set_log_sink(log.sink());

    let mut cfg = AgentConfig::default();
    cfg.endless = EndlessConfig {
        tail_mode: TailMode::Fixed,
        tail_low_bytes: 8_000,
        tail_high_bytes: 16_000,
        cold_after_secs: 3_600,
        ledger: true,
        ..EndlessConfig::default()
    };
    let (epoch, head, history) = h.store.frame(h.id).await.unwrap();
    let session = Session::new(
        h.id,
        0,
        (
            h.catalog.resolve("openai/textonly", &|_| true).unwrap(),
            None,
        ),
        None,
        SessionState::resume(epoch, head, history),
        Arc::new(cfg),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        h.store.clone(),
        h.client.clone(),
        Auth::stub(&h.dir),
        h.rt.clone(),
        h.catalog.clone(),
        None,
        Arc::new(Semaphore::new(1)),
        SessionResources::durable_arc(&h.dir),
    )
    .with_log(log.clone());
    let actor = Session::spawn(session);

    // Seed two turns in Epochs mode exceeding clamped tail_high_bytes (16_000).
    let pad = "alpha ".repeat(1_800);
    send(&mut h, &actor, &format!("Turn A {pad}")).await;
    send(&mut h, &actor, &format!("Turn B {pad}")).await;

    // Switch Epochs -> Log: stores previous_mode = "epochs" and trims immediately.
    let switched = actor
        .ask(SetMemoryNow {
            mode: MemoryMode::Log,
            filter: UnitFilter::All,
            restore_previous: false,
        })
        .await
        .unwrap();
    assert_eq!(switched.memory.mode, MemoryMode::Log);
    assert_eq!(h.store.session_memory(h.id).await.unwrap(), MemoryMode::Log);
    assert_eq!(log.previous_mode(h.id).await.as_deref(), Some("epochs"));
    let ms = log.markers(h.id).await.unwrap();
    assert!(
        !ms.is_empty(),
        "switching onto Log over high mark writes markers immediately"
    );

    // Switch back via restore_previous (/log off): returns to Epochs with markers as epoch head.
    let restored = actor
        .ask(SetMemoryNow {
            mode: MemoryMode::Epochs,
            filter: UnitFilter::All,
            restore_previous: true,
        })
        .await
        .unwrap();
    assert_eq!(restored.memory.mode, MemoryMode::Epochs);
    assert_eq!(
        h.store.session_memory(h.id).await.unwrap(),
        MemoryMode::Epochs
    );
    let head_text = restored
        .head
        .expect("Log -> Epochs writes markers as epoch head");
    assert!(
        head_text.contains("style=\"log\"") && head_text.contains("<log seq="),
        "{head_text}"
    );
}

#[test]
fn log_mode_cache_invariant_across_trims_and_coarsening() {
    crate::with_test_registry(scenario_cache_invariant());
}

/// Design 232 §12 cache invariant:
/// - Between trims, every request is a byte-for-byte extension of the previous one.
/// - At a trim, the shared prefix ends at the previous view end (right after the
///   previous marker blocks, before the rewritten ledger snapshot and new markers).
/// - At a coarsening (when markers pass `view_bytes`), the shared prefix ends at
///   the system prompt (message 0), and the marker blocks collapse into one.
async fn scenario_cache_invariant() {
    let _reg_dir = registry().await;
    let mut h = Harness::new(Fake::compact_held(Duration::ZERO)).await;
    let log_cfg = LogConfig {
        marker_turns: 1,
        marker_bytes: 300,
        // Minimum valid view_bytes so coarsening triggers reliably within the script.
        view_bytes: 4_000,
        prefetch_bytes: 0,
        ..LogConfig::default()
    };
    let log = LogIndex::open(
        h.dir.join("log.sqlite"),
        h.dir.join("sessions.sqlite"),
        log_cfg,
    )
    .await
    .unwrap();
    h.store.set_log_sink(log.sink());
    h.store
        .set_session_memory(h.id, MemoryMode::Log)
        .await
        .unwrap();

    let mut cfg = AgentConfig::default();
    cfg.endless = EndlessConfig {
        tail_mode: TailMode::Fixed,
        tail_low_bytes: 8_000,
        tail_high_bytes: 16_000,
        cold_after_secs: 3_600,
        ledger: true,
        ..EndlessConfig::default()
    };
    let (epoch, head, history) = h.store.frame(h.id).await.unwrap();
    let session = Session::new(
        h.id,
        0,
        (
            h.catalog.resolve("openai/textonly", &|_| true).unwrap(),
            None,
        ),
        None,
        SessionState::resume(epoch, head, history),
        Arc::new(cfg),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        h.store.clone(),
        h.client.clone(),
        Auth::stub(&h.dir),
        h.rt.clone(),
        h.catalog.clone(),
        None,
        Arc::new(Semaphore::new(1)),
        SessionResources::durable_arc(&h.dir),
    )
    .with_log(log.clone());
    let actor = Session::spawn(session);

    // Each turn is ~4_300 bytes: ~4 turns exceed tail_high_bytes (16_000) and
    // cut 3 turns (~3 markers), giving multiple between-trim extensions, >= 2
    // append-only trims, and a coarsening once rendered markers pass view_bytes.
    let filler = "payload ".repeat(530);
    let mut trim_events = 0usize;
    let mut coarsen_events = 0usize;
    let mut between_trim_checks = 0usize;

    let mut prev_req: Option<Value> = None;

    for turn_i in 0..80 {
        let msg = format!(
            "Turn-{turn_i:02} unique_topic_{turn_i:02} checking cache prefix behavior {filler}"
        );
        send(&mut h, &actor, &msg).await;
        let calls = main_calls(&h).await;
        let req = calls.last().unwrap().clone();

        // System prompt and direct tools are constant across every turn.
        assert!(
            system(&req).ends_with(frame::LOG_DOC),
            "core.log closes the system prompt"
        );
        assert!(
            !system(&req).contains("\nDate: "),
            "log mode omits date from system prompt"
        );
        let names = tool_names(&req);
        assert!(names.windows(2).all(|w| w[0] <= w[1]), "sorted: {names:?}");
        for t in [
            "ledger",
            "log_describe",
            "log_query",
            "log_read",
            "log_search",
        ] {
            assert!(names.iter().any(|n| n == t), "{t} missing from {names:?}");
        }
        for forbidden in ["zoom", "recall", "date"] {
            assert!(
                !names.iter().any(|n| n == forbidden),
                "{forbidden} must not be offered in log mode: {names:?}"
            );
        }

        let m_idx = marker_indices(&req);
        let l_idx = ledger_index(&req).expect("ledger snapshot present");
        if let Some(&last_m) = m_idx.last() {
            assert!(
                l_idx > last_m,
                "ledger snapshot ({l_idx}) must sit BELOW markers ({m_idx:?})"
            );
        }

        if let Some(prev) = &prev_req {
            assert_eq!(system(prev), system(&req), "system prompt byte-identical");
            assert_eq!(prev["tools"], req["tools"], "tools byte-identical");
            let prev_m = marker_indices(prev);
            let shared = shared_message_prefix(prev, &req);
            let prev_msgs = prev["messages"].as_array().unwrap();
            let cur_msgs = req["messages"].as_array().unwrap();

            if m_idx.len() == prev_m.len() && cur_msgs.len() > prev_msgs.len() {
                // Between trims: strict byte-for-byte extension of previous request!
                assert_eq!(
                    shared,
                    prev_msgs.len(),
                    "turn {turn_i}: between trims, request must be a byte-extension of previous (shared {shared} vs prev {})",
                    prev_msgs.len()
                );
                between_trim_checks += 1;
            } else if m_idx.len() > prev_m.len() {
                // Append-only trim: shared prefix ends right after the previous marker blocks!
                let expected_prefix = 1 + prev_m.len(); // system + previous marker blocks
                assert_eq!(
                    shared, expected_prefix,
                    "turn {turn_i}: at a trim, shared prefix must end at previous view end ({expected_prefix}), got {shared} (prev markers {prev_m:?}, cur markers {m_idx:?})"
                );
                trim_events += 1;
            } else if prev_m.len() > 1 && m_idx.len() == 1 {
                // Coarsening: all old marker blocks collapsed into 1; shared prefix ends at system (1)!
                assert_eq!(
                    shared, 1,
                    "turn {turn_i}: at a coarsening, shared prefix must end at system (1), got {shared}"
                );
                coarsen_events += 1;
                break;
            }
        }
        prev_req = Some(req);
    }

    assert!(
        between_trim_checks >= 4,
        "expected between-trim extension checks, got {between_trim_checks}"
    );
    assert!(trim_events >= 2, "expected >= 2 trims, got {trim_events}");
    assert!(
        coarsen_events >= 1,
        "expected >= 1 coarsening, got {coarsen_events}"
    );
}

/// Answers the first two main calls with `calls[0]` and `calls[1]`, then delegates to `Fake`.
struct CallSeq {
    inner: Fake,
    calls: Vec<(&'static str, Value)>,
    n: AtomicU32,
}

impl CallSeq {
    fn new(calls: Vec<(&'static str, Value)>) -> Self {
        Self {
            inner: Fake::compact_held(Duration::ZERO),
            calls,
            n: AtomicU32::new(0),
        }
    }
}

impl wiremock::Respond for CallSeq {
    fn respond(&self, r: &wiremock::Request) -> wiremock::ResponseTemplate {
        if super::vision_fallback_tests::body(r)["tools"].is_array() {
            let idx = self.n.fetch_add(1, Ordering::SeqCst) as usize;
            if let Some((name, args)) = self.calls.get(idx) {
                return super::vision_fallback_tests::sse_tool_call(
                    &format!("call_log_{idx}"),
                    name,
                    &args.to_string(),
                );
            }
        }
        self.inner.respond(r)
    }
}

#[test]
fn log_mode_dispatches_log_tools_and_ledger_and_prefetches_log_hits() {
    crate::with_test_registry(scenario_tools_and_prefetch());
}

async fn scenario_tools_and_prefetch() {
    let _reg_dir = registry().await;
    let mut h = Harness::new(CallSeq::new(vec![
        ("log_describe", serde_json::json!({})),
        (
            "ledger",
            serde_json::json!({"section": "goals", "op": "add", "text": "verify quasar telemetry"}),
        ),
    ]))
    .await;
    let log_cfg = LogConfig {
        prefetch_bytes: 2_000,
        ..LogConfig::default()
    };
    let log = LogIndex::open(
        h.dir.join("log.sqlite"),
        h.dir.join("sessions.sqlite"),
        log_cfg,
    )
    .await
    .unwrap();
    h.store.set_log_sink(log.sink());
    h.store
        .set_session_memory(h.id, MemoryMode::Log)
        .await
        .unwrap();

    // Seed > 200 background events in another session so the unique term in `h.id`
    // stays below the 1% document-frequency threshold even if both the earlier row
    // and the new turn input are indexed.
    let bg = SessionId::new();
    h.store
        .create_session(bg, "openai/textonly", None, None, None)
        .await
        .unwrap();
    let filler_msgs: Vec<ChatMessage> = (0..220)
        .map(|i| ChatMessage::user(format!("Background chatter number {i}.")))
        .collect();
    h.store
        .append_messages_batch(bg, &filler_msgs)
        .await
        .unwrap();
    h.store
        .append(
            h.id,
            &ChatMessage::user("Earlier note about quasarbeam configuration."),
        )
        .await
        .unwrap();
    for _ in 0..100 {
        if log.session_ready(h.id).is_ok() && log.status().rows >= 221 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (epoch, head, history) = h.store.frame(h.id).await.unwrap();
    let session = Session::new(
        h.id,
        0,
        (
            h.catalog.resolve("openai/textonly", &|_| true).unwrap(),
            None,
        ),
        None,
        SessionState::resume(epoch, head, history),
        Arc::new(AgentConfig::default()),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        h.store.clone(),
        h.client.clone(),
        Auth::stub(&h.dir),
        h.rt.clone(),
        h.catalog.clone(),
        None,
        Arc::new(Semaphore::new(1)),
        SessionResources::durable_arc(&h.dir),
    )
    .with_log(log.clone());
    let actor = Session::spawn(session);

    // Turn 1: model invokes `log_describe` then `ledger` directly in log mode.
    send(&mut h, &actor, "Describe the log and track our goal.").await;
    // Turn 2: `<ledger>` change note appears after input, and querying the rare token triggers `<log_hits>`.
    send(&mut h, &actor, "What about quasarbeam?").await;

    let calls = main_calls(&h).await;
    // Round 2 of turn 1 carries the `log_describe` tool result (events/sessions views).
    let turn1_round2 = &calls[1];
    let has_describe_result = turn1_round2["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| {
            m["role"].as_str() == Some("tool")
                && m["content"].as_str().is_some_and(|s| s.contains("events"))
        });
    assert!(
        has_describe_result,
        "expected log_describe tool result in turn 1 round 2"
    );

    let last = calls.last().unwrap();
    let last_texts = texts(last);
    assert!(
        last_texts
            .iter()
            .any(|t| t.contains("<ledger>") && t.contains("verify quasar telemetry")),
        "expected <ledger> change note in turn 2: {last_texts:?}"
    );
    assert!(
        last_texts
            .iter()
            .any(|t| t.contains("<log_hits>") && t.contains("quasarbeam")),
        "expected <log_hits> prefetch note in turn 2: {last_texts:?}"
    );
}

#[test]
fn endless_to_log_preserves_tree_and_restore_previous_returns_to_endless() {
    crate::with_test_registry(scenario_endless_log_roundtrip());
}

async fn scenario_endless_log_roundtrip() {
    let _reg_dir = registry().await;
    let mut h = Harness::new(Fake::compact_held(Duration::ZERO)).await;
    let endless = Endless::new(
        h.store.clone(),
        h.rt.clone(),
        h.client.clone(),
        Auth::stub(&h.dir),
        h.catalog.clone(),
        EndlessConfig::default(),
        None,
    );
    let log = LogIndex::open(
        h.dir.join("log.sqlite"),
        h.dir.join("sessions.sqlite"),
        LogConfig {
            prefetch_bytes: 0,
            ..LogConfig::default()
        },
    )
    .await
    .unwrap();
    h.store.set_log_sink(log.sink());
    h.store
        .set_session_memory(h.id, MemoryMode::Endless)
        .await
        .unwrap();
    endless
        .attach(
            h.id,
            crate::endless::Attached {
                model: h.resolve("openai/textonly"),
                effort: None,
                agent: "theuth".into(),
                store: None,
            },
        )
        .await
        .unwrap();
    endless.pause(h.id, true).await.unwrap();

    let (epoch, head, history) = h.store.frame(h.id).await.unwrap();
    let session = Session::new(
        h.id,
        0,
        (h.resolve("openai/textonly"), None),
        None,
        SessionState::resume(epoch, head, history),
        Arc::new(AgentConfig::default()),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        h.store.clone(),
        h.client.clone(),
        Auth::stub(&h.dir),
        h.rt.clone(),
        h.catalog.clone(),
        None,
        Arc::new(Semaphore::new(1)),
        SessionResources::durable_arc(&h.dir),
    )
    .with_endless(endless.clone())
    .with_log(log.clone());
    let actor = Session::spawn(session);

    // Switch Endless -> Log: stores previous_mode = "endless" and stops serving endless.
    let to_log = actor
        .ask(SetMemoryNow {
            mode: MemoryMode::Log,
            filter: UnitFilter::All,
            restore_previous: false,
        })
        .await
        .unwrap();
    h.drain_until(
        |e| matches!(e, AgentEvent::ContextChanged { reason, .. } if reason == "settled"),
    )
    .await;
    assert_eq!(to_log.memory.mode, MemoryMode::Log);
    assert_eq!(log.previous_mode(h.id).await.as_deref(), Some("endless"));
    assert!(!endless.active(h.id));
    assert!(!endless.served(h.id));

    // A turn in Log mode offers `log_*`, not `zoom`/`recall`/`date`.
    send(&mut h, &actor, "Hello in log mode.").await;
    let req = main_calls(&h).await.pop().unwrap();
    let names = tool_names(&req);
    assert!(names.iter().any(|n| n == "log_search"), "{names:?}");
    assert!(!names.iter().any(|n| n == "zoom"), "{names:?}");

    // `/log off` (`restore_previous: true`) returns to Endless.
    let back = actor
        .ask(SetMemoryNow {
            mode: MemoryMode::Epochs,
            filter: UnitFilter::All,
            restore_previous: true,
        })
        .await
        .unwrap();
    assert_eq!(back.memory.mode, MemoryMode::Endless);
    assert_eq!(
        h.store.session_memory(h.id).await.unwrap(),
        MemoryMode::Endless
    );
    assert!(endless.served(h.id));
}
