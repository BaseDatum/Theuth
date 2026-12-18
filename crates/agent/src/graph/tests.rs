use super::*;

const H: u64 = 3_600_000;
const NOW: u64 = 1_800_000_000_000;

fn at(ms_: u64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms_ as i64).unwrap()
}

fn row(parent: Option<SessionId>, updated: u64) -> SessionSummary {
    SessionSummary {
        id: SessionId::new(),
        created_at: at(updated.saturating_sub(1000)),
        updated_at: at(updated),
        finished_at: None,
        title: "t".into(),
        tags: vec![],
        model: "m".into(),
        parent,
        name: parent.map(|_| "kid".into()),
        effort: None,
        agent: None,
        cwd: None,
        harness_model: None,
        context_size: None,
        desk: None,
        pinned: false,
        archived: false,
        project: None,
        notebook: None,
        retention: tools::Retention::Durable,
        running: false,
        owner: String::new(),
        epoch: 1,
        here: true,
        kind: SessionKind::Chat,
        memory: Default::default(),
        observed: None,
        mesh_id: None,
        stream_of: None,
        stream_fork_seq: None,
        environments: Vec::new(),
        remote_parent: None,
        remote_parent_engine: None,
        remote_session: None,
        remote_engine: None,
    }
}

fn observed_meta(state: ObservedState) -> ObservedMeta {
    serde_json::from_value(serde_json::json!({
        "source": "omp_task", "external": "x", "state": state, "cost_rule": "inside_parent",
        "can_cancel": false, "description": null, "tool_call": null, "stop": null, "detail": null
    }))
    .unwrap()
}

#[test]
fn node_kind_covers_every_row() {
    let root = row(None, NOW);
    assert_eq!(node_kind(&root), Some(GraphNodeKind::Root));
    let mut desk = row(None, NOW);
    desk.desk = Some("ops".into());
    assert_eq!(node_kind(&desk), Some(GraphNodeKind::Desk));
    let child = row(Some(root.id), NOW);
    assert_eq!(node_kind(&child), Some(GraphNodeKind::Child));
    let mut acp = row(Some(root.id), NOW);
    acp.agent = Some("claude".into());
    assert_eq!(node_kind(&acp), Some(GraphNodeKind::Child));
    let mut obs = row(Some(acp.id), NOW);
    obs.kind = SessionKind::Observed;
    assert_eq!(node_kind(&obs), Some(GraphNodeKind::Observed));
    let mut stream = row(Some(desk.id), NOW);
    stream.kind = SessionKind::Stream;
    stream.stream_of = Some(desk.id);
    assert_eq!(node_kind(&stream), Some(GraphNodeKind::Stream));
    let mut adv = row(Some(root.id), NOW);
    adv.kind = SessionKind::Advisor;
    assert_eq!(node_kind(&adv), None);
    let mut ask = row(None, NOW);
    ask.kind = SessionKind::Ask;
    assert_eq!(node_kind(&ask), None);
}

#[test]
fn a_harness_child_shows_its_reported_model_never_the_harness_name() {
    let root = row(None, NOW);
    let mut acp = row(Some(root.id), NOW);
    acp.agent = Some("omp".into());
    acp.model = "omp".into();
    acp.harness_model = Some("anthropic/claude-opus-5-5".into());
    let n = node_of(&acp, root.id, NOW, None, None, None).unwrap();
    assert_eq!(n.model, "anthropic/claude-opus-5-5");
    assert_eq!(n.agent.as_deref(), Some("omp"));

    acp.harness_model = None;
    let n = node_of(&acp, root.id, NOW, None, None, None).unwrap();
    assert_eq!(n.model, "");

    let native = row(Some(root.id), NOW);
    let n = node_of(&native, root.id, NOW, None, None, None).unwrap();
    assert_eq!(n.model, "m");
}

#[test]
fn outcome_wait_endpoint_pair_and_title() {
    assert_eq!(outcome_of("error"), Some(GraphOutcome::Failed));
    assert_eq!(outcome_of("cancelled"), Some(GraphOutcome::Cancelled));
    assert_eq!(outcome_of("timed_out"), Some(GraphOutcome::TimedOut));
    for r in ["interrupted", "suspended", "harness_continued"] {
        assert_eq!(outcome_of(r), None, "{r}");
    }
    assert_eq!(outcome_of("end_turn"), Some(GraphOutcome::Finished));
    assert_eq!(wait_of("question"), Some(GraphWait::User));
    assert_eq!(wait_of("job"), Some(GraphWait::Job));
    assert_eq!(wait_of("pty_wait"), Some(GraphWait::Job));
    assert_eq!(wait_of("child_result"), Some(GraphWait::Children));
    assert_eq!(wait_of("peer_reply"), None);

    let u = SessionId::new();
    assert_eq!(endpoint(&format!("session:{u}")), Some(u.to_string()));
    assert_eq!(endpoint("peer:mini"), Some("peer:mini".into()));
    assert_eq!(
        endpoint(&format!("peer:alice/session:{u}")),
        Some("peer:alice".into())
    );
    assert_eq!(endpoint("parent"), None);
    assert_eq!(endpoint("session:nope"), None);
    assert_eq!(endpoint("peer:"), None);

    assert_eq!(pair("b", "a"), ("a|b".into(), "a".into(), "b".into()));
    assert_eq!(pair("a", "b"), pair("b", "a"));

    let mut desk = row(None, NOW);
    desk.title = String::new();
    desk.desk = Some("ops".into());
    assert_eq!(title_of(&desk), "ops desk");
    let mut bare = row(None, NOW);
    bare.title = String::new();
    assert_eq!(title_of(&bare), bare.id.to_string()[..8]);
    assert_eq!(title_of(&row(Some(bare.id), NOW)), "kid");
}

#[test]
fn select_window_rules() {
    let window = 24 * H;
    let recent = row(None, NOW - H);
    let old_child = row(Some(recent.id), NOW - 48 * H);
    let old_root = row(None, NOW - 48 * H);
    let recent_child = row(Some(old_root.id), NOW - H);
    let live_root = row(None, NOW - 72 * H);
    let inc_root = row(None, NOW - 90 * H);
    let inc_child = row(Some(inc_root.id), NOW - 90 * H);
    let mut private = row(None, NOW);
    private.retention = tools::Retention::Private;
    let mut advisor = row(Some(recent.id), NOW);
    advisor.kind = SessionKind::Advisor;
    let gone = row(None, NOW - 100 * H);
    let all = vec![
        recent.clone(),
        old_child.clone(),
        old_root.clone(),
        recent_child.clone(),
        live_root.clone(),
        inc_root.clone(),
        inc_child.clone(),
        private.clone(),
        advisor.clone(),
        gone.clone(),
    ];
    let live: HashSet<SessionId> = [live_root.id].into();
    let (ids, older) = select_window(
        &all,
        &HashMap::new(),
        &live,
        &[inc_child.id],
        NOW,
        window,
        100,
    );
    let set: HashSet<SessionId> = ids.iter().copied().collect();
    assert!(set.contains(&recent.id));
    assert!(
        !set.contains(&old_child.id),
        "an old child of an active root stays out"
    );
    assert!(
        set.contains(&old_root.id) && set.contains(&recent_child.id),
        "the root comes with an entered node"
    );
    assert!(set.contains(&live_root.id));
    assert!(
        set.contains(&inc_child.id) && set.contains(&inc_root.id),
        "included + ancestors"
    );
    assert!(!set.contains(&private.id) && !set.contains(&advisor.id) && !set.contains(&gone.id));
    assert_eq!(older, None);
    let pos = |id: SessionId| ids.iter().position(|x| *x == id).unwrap();
    assert!(pos(old_root.id) < pos(recent_child.id), "parents first");

    // A clock entry beats updated_at.
    let last: HashMap<SessionId, u64> = [(gone.id, NOW - H)].into();
    let (ids, _) = select_window(&all, &last, &live, &[], NOW, window, 100);
    assert!(ids.contains(&gone.id));

    // Over the cap: idle trees fold oldest first; live and included trees never fold.
    let a = row(None, NOW - 3 * H);
    let b = row(None, NOW - 2 * H);
    let c = row(None, NOW - H);
    let all = vec![
        a.clone(),
        b.clone(),
        c.clone(),
        live_root.clone(),
        inc_root.clone(),
    ];
    let (ids, older) = select_window(&all, &HashMap::new(), &live, &[inc_root.id], NOW, window, 3);
    assert_eq!(
        older,
        Some(GraphOlder {
            roots: 2,
            nodes: 2,
            newest_ms: NOW - 2 * H
        })
    );
    let set: HashSet<SessionId> = ids.into_iter().collect();
    assert_eq!(set, [c.id, live_root.id, inc_root.id].into());
}

fn ex(id: &str, from: &str, to: &str, req: &str, state: &str, at_s: u32) -> ExchangeEdgeRow {
    ExchangeEdgeRow {
        id: id.into(),
        sender: from.into(),
        recipient: to.into(),
        sender_session: None,
        recipient_session: None,
        request_id: req.into(),
        state: state.into(),
        created_at: format!("2027-01-01T00:00:{at_s:02}+00:00"),
        updated_at: format!("2027-01-01T00:00:{at_s:02}+00:00"),
    }
}

#[test]
fn aggregate_counts_pairs() {
    let (p, c) = (SessionId::new(), SessionId::new());
    let (sp, sc) = (format!("session:{p}"), format!("session:{c}"));
    let rows = vec![
        ex("x4", &sc, &sp, "result:t1", "accepted", 40),
        ex("x3", &sp, &sc, "r3", "consumed", 30),
        ex("x2", &sp, "peer:alice/session:abc", "r2", "held", 20),
        ex("x1", &sp, "parent", "r1", "replied", 10),
    ];
    let (edges, peers) = aggregate(&rows, 10);
    assert_eq!(peers, ["peer:alice"]);
    assert_eq!(edges.len(), 2);
    let pc = edges
        .iter()
        .find(|e| e.id == pair(&p.to_string(), &c.to_string()).0)
        .unwrap();
    let (ab, ba) = if pc.a == p.to_string() {
        (pc.ab, pc.ba)
    } else {
        (pc.ba, pc.ab)
    };
    assert_eq!((ab, ba), (1, 1), "p→c once, c→p once");
    assert_eq!((pc.results, pc.open), (1, 1));
    assert_eq!(
        (pc.last_from.as_str(), pc.last_id.as_str()),
        (c.to_string().as_str(), "x4")
    );
    let pa = edges
        .iter()
        .find(|e| e.b == "peer:alice" || e.a == "peer:alice")
        .unwrap();
    assert_eq!(pa.open, 1);
    let (edges, peers) = aggregate(&rows, 1);
    assert_eq!(edges.len(), 1, "MAX_EDGES keeps the newest pairs");
    assert!(peers.is_empty());
}

fn model_with(nodes: &[GraphNode]) -> Model {
    let mut m = Model::empty(NOW, 24 * H);
    for n in nodes {
        m.nodes.insert(n.id.clone(), n.clone());
    }
    m.published = m.nodes.clone();
    m
}

fn gnode(id: &str, parent: Option<&str>) -> GraphNode {
    let mut n = peer_node(id, NOW - H);
    n.kind = if parent.is_some() {
        GraphNodeKind::Child
    } else {
        GraphNodeKind::Root
    };
    n.parent = parent.map(str::to_owned);
    n.remote = false;
    n
}

#[test]
fn coalescer_spacing_equality_and_resync() {
    let (p, c) = (SessionId::new(), SessionId::new());
    let mut m = model_with(&[
        gnode(&p.to_string(), None),
        gnode(&c.to_string(), Some(&p.to_string())),
    ]);
    // The first mark schedules now; later marks do not reschedule.
    assert_eq!(m.mark(&p.to_string(), NOW), Some(NOW));
    assert_eq!(m.mark(&c.to_string(), NOW + 5), None);
    assert_eq!(m.mark("unknown", NOW + 6), None);
    let batch = m.begin_flush(NOW);
    assert_eq!(batch.sessions(&m).len(), 2);
    let running = SessionActivity {
        state: AgentState::Running,
        live: true,
        ..SessionActivity::default()
    };
    let act: HashMap<SessionId, SessionActivity> = [(p, running.clone()), (c, running)].into();
    let ev = m
        .finish_flush(batch, &act, &HashMap::new(), &HashMap::new(), NOW)
        .unwrap();
    assert_eq!((ev.seq, ev.nodes.len()), (1, 2), "one delta with both");
    assert_eq!(ev.nodes[0].id, p.to_string(), "parents first");
    // The next flush waits FLUSH_MS after the last.
    assert_eq!(m.mark(&p.to_string(), NOW + 10), Some(NOW + FLUSH_MS));
    let batch = m.begin_flush(NOW + FLUSH_MS);
    // Same facts: nothing visible changed, nothing published.
    assert_eq!(
        m.finish_flush(
            batch,
            &act,
            &HashMap::new(),
            &HashMap::new(),
            NOW + FLUSH_MS
        ),
        None
    );
    assert_eq!(m.seq, 1);

    // Delta-class: re-published only once the published clock is QUIET_BUMP_MS old.
    let t = NOW + 2 * FLUSH_MS;
    assert_eq!(
        m.bump(&p.to_string(), t),
        Some(t),
        "published clock is NOW - 1h"
    );
    let batch = m.begin_flush(t);
    let last: HashMap<SessionId, u64> = [(p, t)].into();
    let ev = m
        .finish_flush(batch, &act, &HashMap::new(), &last, t)
        .unwrap();
    assert_eq!(ev.nodes[0].last_event_ms, t);
    assert_eq!(
        m.bump(&p.to_string(), t + 1000),
        None,
        "within 30 s: not dirty"
    );
    assert!(m.flush_at.is_none());

    // Over MAX_UPSERTS: resync, all lists empty.
    let many: Vec<GraphNode> = (0..=MAX_UPSERTS)
        .map(|_| gnode(&SessionId::new().to_string(), None))
        .collect();
    let mut m = Model::empty(NOW, 24 * H);
    let t = NOW + 10_000;
    for n in &many {
        m.nodes.insert(n.id.clone(), n.clone());
        m.mark(&n.id, t);
    }
    let batch = m.begin_flush(t);
    let ev = m
        .finish_flush(batch, &HashMap::new(), &HashMap::new(), &HashMap::new(), t)
        .unwrap();
    assert!(ev.resync && ev.nodes.is_empty() && ev.edges.is_empty() && ev.pulses.is_empty());
}

#[test]
fn peer_messages_make_edges_and_pulses() {
    let (p, c) = (SessionId::new(), SessionId::new());
    let (ps, cs) = (p.to_string(), c.to_string());
    let mut m = model_with(&[gnode(&ps, None), gnode(&cs, Some(&ps))]);
    let id = Uuid::now_v7();
    let ev = |state, result| PeerMessageChanged {
        session: p,
        id,
        state,
        from: format!("session:{c}"),
        to: format!("session:{p}"),
        result,
    };
    m.peer(&ev(PeerMessageState::Accepted, true), NOW);
    m.peer(&ev(PeerMessageState::Accepted, true), NOW); // the other participant's copy
    let b = m.begin_flush(NOW);
    let d = m
        .finish_flush(b, &HashMap::new(), &HashMap::new(), &HashMap::new(), NOW)
        .unwrap();
    assert_eq!(d.edges.len(), 1);
    let e = &d.edges[0];
    assert_eq!((e.results, e.open, e.ab + e.ba), (1, 1, 1));
    assert_eq!(e.last_from, cs);
    assert_eq!(
        d.pulses.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [GraphPulseKind::Result]
    );
    m.peer(&ev(PeerMessageState::Consumed, true), NOW + 300);
    m.peer(&ev(PeerMessageState::Replied, true), NOW + 300);
    let b = m.begin_flush(NOW + 300);
    let d = m
        .finish_flush(
            b,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            NOW + 300,
        )
        .unwrap();
    assert_eq!(d.edges[0].open, 0, "closed once per id");
    assert_eq!(
        d.pulses.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [GraphPulseKind::Delivered, GraphPulseKind::Replied]
    );

    // A plain message to a boundary peer: a peer node and a `sent` pulse.
    let id2 = Uuid::now_v7();
    m.peer(
        &PeerMessageChanged {
            session: p,
            id: id2,
            state: PeerMessageState::Accepted,
            from: format!("session:{p}"),
            to: "peer:alice".into(),
            result: false,
        },
        NOW + 1000,
    );
    let b = m.begin_flush(NOW + 1000);
    let d = m
        .finish_flush(
            b,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            NOW + 1000,
        )
        .unwrap();
    assert!(
        d.nodes
            .iter()
            .any(|n| n.id == "peer:alice" && n.kind == GraphNodeKind::Peer)
    );
    assert_eq!(d.pulses[0].kind, GraphPulseKind::Sent);

    // Deleting the child removes it and its edge.
    m.remove(&cs, NOW + 2000);
    let b = m.begin_flush(NOW + 2000);
    let d = m
        .finish_flush(
            b,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            NOW + 2000,
        )
        .unwrap();
    assert_eq!(d.removed, std::slice::from_ref(&cs));
    assert_eq!(d.edges_removed, [pair(&ps, &cs).0]);
}

#[test]
fn reply_cursor_children_lease_and_prune() {
    let p = SessionId::new();
    let mut m = model_with(&[gnode(&p.to_string(), None)]);
    let full = m.reply(None, NOW);
    assert!(!full.unchanged && full.nodes.len() == 1 && full.seq == 0 && full.epoch_ms == NOW);
    let same = m.reply(
        Some(GraphCursor {
            epoch_ms: NOW,
            seq: 0,
        }),
        NOW,
    );
    assert!(same.unchanged && same.nodes.is_empty());
    let stale = m.reply(
        Some(GraphCursor {
            epoch_ms: NOW - 1,
            seq: 0,
        }),
        NOW,
    );
    assert!(!stale.unchanged && stale.nodes.len() == 1);

    let c = SessionId::new();
    assert!(m.child(p, c, "builder", None, Some(&"m2".to_string()), None, NOW));
    assert!(!m.child(
        SessionId::new(),
        SessionId::new(),
        "x",
        None,
        None,
        None,
        NOW
    ));
    let o = SessionId::new();
    assert!(m.child(
        c,
        o,
        "explore",
        None,
        None,
        Some(&observed_meta(ObservedState::Completed)),
        NOW
    ));
    let b = m.begin_flush(NOW);
    let d = m
        .finish_flush(b, &HashMap::new(), &HashMap::new(), &HashMap::new(), NOW)
        .unwrap();
    assert_eq!(
        d.nodes.len(),
        2,
        "the child and the observed child (the parent is unchanged)"
    );
    let obs = d.nodes.iter().find(|n| n.id == o.to_string()).unwrap();
    assert_eq!(
        (obs.kind, obs.outcome),
        (GraphNodeKind::Observed, Some(GraphOutcome::Finished))
    );
    assert_eq!(obs.root, p.to_string());

    assert!(!lease_expired(
        NOW + LEASE_SECS * 1000,
        NOW + LEASE_SECS * 1000
    ));
    assert!(lease_expired(
        NOW + LEASE_SECS * 1000,
        NOW + LEASE_SECS * 1000 + 1
    ));

    // Prune: idle leaves out of the window go, bottom-up; included ones stay.
    let later = NOW + 30 * H;
    m.include(&[p]);
    m.prune(later);
    assert_eq!(m.nodes.len(), 1, "only the included root is left");
}

#[test]
fn observed_state_is_the_harness_view_unless_approval() {
    let o = observed_meta(ObservedState::Running);
    assert_eq!(observed_state(&o, &AgentState::Idle), AgentState::Running);
    let a = AgentState::Approval {
        tool: "bash".into(),
    };
    assert_eq!(observed_state(&o, &a), a);
    assert_eq!(
        observed_state(&observed_meta(ObservedState::Failed), &AgentState::Idle),
        AgentState::Error
    );
}

/// 208 §6 (actor): a seed through a live `Agents`, a delta for a spawned child, an `unchanged` renewal.
#[tokio::test]
async fn actor_seeds_publishes_one_delta_and_renews_unchanged() {
    use std::sync::{Arc, Mutex};
    #[derive(kameo::Actor)]
    struct Seen(Arc<Mutex<Vec<AgentGraphChanged>>>);
    impl Message<AgentGraphChanged> for Seen {
        type Reply = ();
        async fn handle(&mut self, ev: AgentGraphChanged, _: &mut Context<Self, ()>) {
            self.0.lock().unwrap().push(ev);
        }
    }
    let scratch = crate::test_dir("graph-actor");
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let store = a.store.clone();
    let agents = Agents::spawn(a);
    let root = SessionId::new();
    store
        .create_session(root, "m", None, None, None)
        .await
        .unwrap();
    let graph = Graph::spawn_with_mailbox(
        Graph::new(rt.clone(), store.clone(), agents),
        runtime::subscriber_mailbox(),
    );
    Graph::subscribe(&rt, &graph).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sub = Seen::spawn(Seen(seen.clone()));
    rt.subscribe::<Seen, AgentGraphChanged>(&sub).await;

    let g = graph
        .ask(Snapshot {
            window_ms: None,
            include: vec![],
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!((g.seq, g.unchanged), (0, false));
    assert!(
        g.nodes
            .iter()
            .any(|n| n.id == root.to_string() && n.kind == GraphNodeKind::Root)
    );

    let child = SessionId::new();
    rt.publish(AgentEvent::SubagentSpawned {
        parent: root,
        child,
        name: "builder".into(),
        cap: None,
        agent: None,
        model: Some("m".into()),
    })
    .await;
    rt.publish(AgentEvent::TurnStarted {
        session: child,
        turn: crate::TurnId::new(),
        text: "go".into(),
        model: "m".into(),
        turn_seq: 0,
        channel: None,
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let got = seen.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "one coalesced delta: {got:?}");
    let ids: HashSet<String> = got[0].nodes.iter().map(|n| n.id.clone()).collect();
    assert!(
        ids.contains(&child.to_string()),
        "the spawned child is in the delta"
    );
    assert_eq!(got[0].seq, 1);

    let renew = graph
        .ask(Snapshot {
            window_ms: None,
            include: vec![],
            cursor: Some(GraphCursor {
                epoch_ms: g.epoch_ms,
                seq: 1,
            }),
        })
        .await
        .unwrap();
    assert!(renew.unchanged && renew.nodes.is_empty());
}

/// The `rpc-compose` golden samples of `agent.graph` and `agent.peer-message` are what these types parse and emit
/// (the golden runner reaches them only after `agent.events`, red on main).
#[test]
fn wire_fixtures_round_trip() {
    fn check<E: serde::de::DeserializeOwned + Serialize>(name: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpc-compose/tests/fixtures/wire")
            .join(format!("{name}.json"));
        let samples: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for s in samples {
            let ev: E = serde_json::from_value(s["input"].clone()).unwrap();
            assert_eq!(
                serde_json::to_value(&ev).unwrap(),
                s["notification"]["params"]["result"],
                "{name}"
            );
        }
    }
    check::<AgentGraphChanged>("agent.graph");
    check::<PeerMessageChanged>("agent.peer-message");
}

// ---- review fixes ----

use std::sync::{Arc, Mutex};

#[derive(kameo::Actor)]
struct PeerSeen(Arc<Mutex<Vec<PeerMessageChanged>>>);

impl Message<PeerMessageChanged> for PeerSeen {
    type Reply = ();
    async fn handle(&mut self, ev: PeerMessageChanged, _: &mut Context<Self, ()>) {
        self.0.lock().unwrap().push(ev);
    }
}

/// Wait (bounded) until `n` items arrived.
async fn settle<T: Clone>(seen: &Arc<Mutex<Vec<T>>>, n: usize) -> Vec<T> {
    for _ in 0..300 {
        if seen.lock().unwrap().len() >= n {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    seen.lock().unwrap().clone()
}

fn turn_started(session: SessionId) -> AgentEvent {
    AgentEvent::TurnStarted {
        session,
        turn: crate::TurnId::new(),
        text: "go".into(),
        model: "m".into(),
        turn_seq: 0,
        channel: None,
    }
}

/// A live `Agents`, its store, and the runtime.
async fn engine(name: &str) -> (crate::TestDir, Runtime, Store, ActorRef<Agents>) {
    let scratch = crate::test_dir(name);
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let store = a.store.clone();
    (scratch, rt, store, Agents::spawn(a))
}

/// A later `agent_graph` asking a wider window than the seed read re-seeds: the older tree appears, in a new epoch.
#[tokio::test]
async fn wider_window_reads_older_trees() {
    let scratch = crate::test_dir("graph-wider");
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let store = a.store.clone();
    let agents = Agents::spawn(a);
    let (fresh, old) = (SessionId::new(), SessionId::new());
    for s in [fresh, old] {
        store
            .create_session(s, "m", None, None, None)
            .await
            .unwrap();
    }
    store
        .upsert_last_events(&[(old, now_ms() - 3 * H)])
        .await
        .unwrap();
    let graph = Graph::spawn_with_mailbox(
        Graph::new(rt.clone(), store.clone(), agents),
        runtime::subscriber_mailbox(),
    );
    let ask = |window_ms: u64, cursor: Option<GraphCursor>| Snapshot {
        window_ms: Some(window_ms),
        include: vec![],
        cursor,
    };
    let ids =
        |g: &AgentGraph| -> HashSet<String> { g.nodes.iter().map(|n| n.id.clone()).collect() };

    let first = graph.ask(ask(H, None)).await.unwrap();
    assert!(ids(&first).contains(&fresh.to_string()));
    assert!(
        !ids(&first).contains(&old.to_string()),
        "outside the 1 h window"
    );
    let cursor = GraphCursor {
        epoch_ms: first.epoch_ms,
        seq: first.seq,
    };
    // Same or narrower window with a current cursor: unchanged, no re-read.
    let same = graph.ask(ask(H / 2, Some(cursor))).await.unwrap();
    assert!(same.unchanged);

    let wide = graph.ask(ask(4 * H, Some(cursor))).await.unwrap();
    assert!(!wide.unchanged);
    assert!(wide.epoch_ms > first.epoch_ms, "a new epoch");
    assert_eq!(wide.window_ms, 4 * H);
    assert!(
        ids(&wide).contains(&old.to_string()),
        "the older tree is read"
    );
    assert!(ids(&wide).contains(&fresh.to_string()));
}

/// `Agents::peer_changed` (the publisher every send / delivery / reply path calls) fills `from`, `to` and `result`
/// from the stored exchange, for a normal message and a child's final result, to both local parties.
#[tokio::test]
async fn peer_changed_fills_ends_and_result() {
    use crate::store::communication::AcceptExchange;
    let scratch = crate::test_dir("graph-peer-changed");
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let (p, c) = (SessionId::new(), SessionId::new());
    a.store
        .create_session(p, "m", None, None, None)
        .await
        .unwrap();
    a.store
        .create_session(c, "m", Some(p), Some("kid"), None)
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sub = PeerSeen::spawn(PeerSeen(seen.clone()));
    rt.subscribe::<PeerSeen, PeerMessageChanged>(&sub).await;
    let (sp, sc) = (format!("session:{p}"), format!("session:{c}"));
    let accept = |sender: &str,
                  recipient: &str,
                  from: SessionId,
                  to: SessionId,
                  request_id: Option<&str>| {
        let store = a.store.clone();
        let (sender, recipient, request_id) = (
            sender.to_owned(),
            recipient.to_owned(),
            request_id.map(str::to_owned),
        );
        async move {
            store
                .accept_exchange(&AcceptExchange {
                    sender: &sender,
                    recipient: &recipient,
                    sender_session: Some(from),
                    recipient_session: Some(to),
                    request_id: request_id.as_deref(),
                    reply_to: None,
                    request_scope: None,
                    generation: 1,
                    body: "hi",
                })
                .await
                .unwrap()
        }
    };
    let message = accept(&sp, &sc, p, c, Some("r1")).await;
    let result = accept(&sc, &sp, c, p, Some("result:t1")).await;
    a.peer_changed(&message).await;
    a.peer_changed(&result).await;
    let got = settle(&seen, 4).await;
    let of = |id: Uuid| -> Vec<&PeerMessageChanged> { got.iter().filter(|e| e.id == id).collect() };

    let m = of(message.id);
    assert_eq!(
        m.iter().map(|e| e.session).collect::<HashSet<_>>(),
        HashSet::from([p, c]),
        "both local parties"
    );
    for e in &m {
        assert_eq!(
            (e.from.as_str(), e.to.as_str(), e.result),
            (sp.as_str(), sc.as_str(), false)
        );
    }
    let r = of(result.id);
    assert_eq!(r.len(), 2);
    for e in &r {
        assert_eq!(
            (e.from.as_str(), e.to.as_str(), e.result),
            (sc.as_str(), sp.as_str(), true)
        );
    }
}
/// Review 2: only real activity moves the clock; renames, model and owner changes and deletion do not.
#[test]
fn metadata_events_do_not_move_the_clock() {
    let s = SessionId::new();
    let meta = [
        AgentEvent::TitleChanged {
            session: s,
            title: "renamed".into(),
            tags: vec![],
        },
        AgentEvent::ModelChanged {
            session: s,
            model: "m2".into(),
        },
        AgentEvent::SessionOwnerChanged {
            session: s,
            owner: "e2".into(),
            epoch: 2,
            here: false,
            moved_from: None,
        },
        AgentEvent::SessionDeleted { session: s },
    ];
    for ev in &meta {
        assert!(activity_sessions(ev).is_empty(), "{ev:?}");
    }
    assert_eq!(activity_sessions(&turn_started(s)), [s]);
    let (p, c) = (SessionId::new(), SessionId::new());
    let spawned = AgentEvent::SubagentSpawned {
        parent: p,
        child: c,
        name: "b".into(),
        cap: None,
        agent: None,
        model: None,
    };
    assert_eq!(activity_sessions(&spawned), [c, p]);
}

/// Review 3: `peer_changed` fills `from`/`to`/`result` for a normal message and a child's result off the actor,
/// keeps one exchange's changes in call order, and an exchange it cannot read publishes no guessed end.
#[tokio::test]
async fn peer_changed_fills_ends_in_order_off_the_actor() {
    let scratch = crate::test_dir("graph-peer");
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let store = a.store.clone();
    let (p, c) = (SessionId::new(), SessionId::new());
    store
        .create_session(p, "m", None, None, None)
        .await
        .unwrap();
    store
        .create_session(c, "m", Some(p), Some("kid"), None)
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sub = PeerSeen::spawn(PeerSeen(seen.clone()));
    rt.subscribe::<PeerSeen, PeerMessageChanged>(&sub).await;
    let (sp, sc) = (format!("session:{p}"), format!("session:{c}"));
    let (msg, res) = (Uuid::now_v7(), Uuid::now_v7());
    let t = chrono::Utc::now().to_rfc3339();
    store
        .insert_exchange_for_test(&msg.to_string(), &sp, &sc, c, "r1", "accepted", &t)
        .await;
    store
        .insert_exchange_for_test(&res.to_string(), &sc, &sp, p, "result:t1", "accepted", &t)
        .await;
    let receipt = |id, to: &str, state| crate::communication::PeerReceipt {
        id,
        to: to.into(),
        state,
        reply_to: None,
        reply: None,
        task_id: None,
        error: None,
        answered_by: None,
    };
    a.peer_changed(&receipt(msg, &sc, PeerMessageState::Accepted))
        .await;
    a.peer_changed(&receipt(msg, &sc, PeerMessageState::Consumed))
        .await;
    a.peer_changed(&receipt(res, &sp, PeerMessageState::Accepted))
        .await;
    let got = settle(&seen, 6).await;
    assert_eq!(got.len(), 6, "{got:?}");
    let m: Vec<&PeerMessageChanged> = got.iter().filter(|e| e.id == msg).collect();
    assert!(m.iter().all(|e| e.from == sp && e.to == sc && !e.result));
    for s in [p, c] {
        let states: Vec<PeerMessageState> = m
            .iter()
            .filter(|e| e.session == s)
            .map(|e| e.state)
            .collect();
        assert_eq!(
            states,
            [PeerMessageState::Accepted, PeerMessageState::Consumed],
            "both participants, in call order"
        );
    }
    let r: Vec<&PeerMessageChanged> = got.iter().filter(|e| e.id == res).collect();
    assert_eq!(r.len(), 2);
    assert!(r.iter().all(|e| e.from == sc && e.to == sp && e.result));

    let lost = Uuid::now_v7();
    a.peer_changed(&receipt(lost, &sp, PeerMessageState::Accepted))
        .await;
    let got = settle(&seen, 7).await;
    let l = got
        .iter()
        .find(|e| e.id == lost)
        .expect("still a refetch trigger");
    assert_eq!((l.session, l.from.as_str()), (p, ""));
    let mut model = model_with(&[gnode(&p.to_string(), None)]);
    assert_eq!(model.peer(l, NOW), None);
    assert!(
        model.edges.is_empty() && model.ex.is_empty(),
        "no guessed edge, nothing remembered"
    );
}

/// Review 4: a seed that never completes or panics becomes an error (the waiters get it; the next call retries).
#[tokio::test]
async fn a_seed_that_hangs_or_panics_fails() {
    let short = std::time::Duration::from_millis(50);
    let hang = guarded(std::future::pending::<anyhow::Result<u8>>(), short).await;
    assert!(format!("{:#}", hang.unwrap_err()).contains("timed out"));
    let boom = guarded(
        async {
            if std::hint::black_box(true) {
                panic!("boom");
            }
            Ok(1u8)
        },
        short,
    )
    .await;
    assert!(format!("{:#}", boom.unwrap_err()).contains("seed task failed"));
    assert_eq!(guarded(async { Ok(7u8) }, short).await.unwrap(), 7);
    assert_eq!(SEED_TIMEOUT, std::time::Duration::from_secs(20));
}

/// Review 5: past the lease, a peer change, an agent event and a mark drop the model instead of applying.
#[tokio::test]
async fn an_expired_lease_drops_the_model_on_every_entry() {
    let (_scratch, rt, store, agents) = engine("graph-lease").await;
    let me = Graph::spawn(Graph::new(rt.clone(), store.clone(), agents.clone()));
    let mut g = Graph::new(rt, store, agents);
    let (p, c) = (SessionId::new(), SessionId::new());
    let (ps, cs) = (p.to_string(), c.to_string());
    let model = || model_with(&[gnode(&ps, None), gnode(&cs, Some(&ps))]);
    let ev = |id| PeerMessageChanged {
        session: p,
        id,
        state: PeerMessageState::Accepted,
        from: format!("session:{c}"),
        to: format!("session:{p}"),
        result: false,
    };
    g.model = Some(model());
    g.lease_until_ms = NOW + 10;
    g.apply_peer(&ev(Uuid::now_v7()), &me, NOW);
    assert!(
        g.model.as_ref().is_some_and(|m| m.edges.len() == 1),
        "leased: applied"
    );
    g.apply_peer(&ev(Uuid::now_v7()), &me, NOW + 11);
    assert!(g.model.is_none(), "expired: a peer change drops the model");
    g.model = Some(model());
    g.apply_agent(turn_started(p), &me, NOW + 11);
    assert!(g.model.is_none(), "expired: an agent event drops the model");
    g.model = Some(model());
    g.mark(p, false, &me, NOW + 11);
    assert!(g.model.is_none(), "expired: a mark drops the model");
}

/// Review 6: an exchange counted by the seed is not counted again by its buffered `Accepted`, a `held` row is not
/// counted again when accepted, and a change of an exchange the seed saw closed does not decrement `open`.
#[test]
fn seed_and_live_count_each_exchange_once() {
    let parent = row(None, NOW - H);
    let child = row(Some(parent.id), NOW - H);
    let (p, c) = (parent.id, child.id);
    let (sp, sc) = (format!("session:{p}"), format!("session:{c}"));
    let (acc, held, done) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let seed = Seed {
        sessions: vec![parent, child],
        last: HashMap::new(),
        activity: HashMap::new(),
        waits: HashMap::new(),
        stops: HashMap::new(),
        rows: vec![
            ex(&acc.to_string(), &sc, &sp, "r1", "accepted", 30),
            ex(&held.to_string(), &sc, &sp, "r2", "held", 20),
            ex(&done.to_string(), &sc, &sp, "r3", "consumed", 10),
        ],
        chosen: vec![p, c],
        older: None,
    };
    let mut m = Model::build(seed, NOW, 24 * H, &[]);
    let edge = pair(&p.to_string(), &c.to_string()).0;
    let counts = |m: &Model| {
        let e = &m.edges[&edge];
        (e.ab + e.ba, e.open)
    };
    assert_eq!(counts(&m), (3, 2));
    let ev = |id, state| PeerMessageChanged {
        session: p,
        id,
        state,
        from: sc.clone(),
        to: sp.clone(),
        result: false,
    };
    m.peer(&ev(acc, PeerMessageState::Accepted), NOW);
    assert_eq!(counts(&m), (3, 2), "a seeded exchange's Accepted");
    m.peer(&ev(held, PeerMessageState::Accepted), NOW);
    assert_eq!(counts(&m), (3, 2), "a held row accepted");
    m.peer(&ev(done, PeerMessageState::Replied), NOW);
    assert_eq!(counts(&m), (3, 2), "closed in the seed: open untouched");
    m.peer(&ev(acc, PeerMessageState::Consumed), NOW);
    m.peer(&ev(acc, PeerMessageState::Replied), NOW);
    assert_eq!(counts(&m), (3, 1), "closed once");
    let fresh = Uuid::now_v7();
    m.peer(&ev(fresh, PeerMessageState::Consumed), NOW);
    assert_eq!(counts(&m), (4, 1), "first seen closing: counted, not open");
    // The prune forgets closed exchanges older than the window and keeps open ones.
    m.prune(NOW + 30 * H);
    assert!(m.ex.contains_key(&held));
    assert!(!m.ex.contains_key(&fresh) && !m.ex.contains_key(&done));
}

/// Review 7: past the node cap, children, adopted rows and boundary peers fold into `older` (once per id), and
/// the next delta carries the stub.
#[test]
fn nodes_past_the_cap_fold_into_older() {
    let p = SessionId::new();
    let ps = p.to_string();
    let mut m = model_with(&[gnode(&ps, None)]);
    m.max_nodes = 2;
    assert!(m.child(p, SessionId::new(), "a", None, None, None, NOW));
    let extra = SessionId::new();
    assert!(m.child(p, extra, "b", None, None, None, NOW));
    assert!(m.child(p, extra, "b", None, None, None, NOW + 1));
    m.adopt(&[row(None, NOW)], &HashMap::new(), &HashMap::new(), NOW);
    m.peer(
        &PeerMessageChanged {
            session: p,
            id: Uuid::now_v7(),
            state: PeerMessageState::Accepted,
            from: format!("session:{p}"),
            to: "peer:alice".into(),
            result: false,
        },
        NOW,
    );
    assert_eq!(m.nodes.len(), 2);
    let older = Some(GraphOlder {
        roots: 2,
        nodes: 3,
        newest_ms: NOW,
    });
    assert_eq!(m.older, older);
    let b = m.begin_flush(NOW);
    let d = m
        .finish_flush(b, &HashMap::new(), &HashMap::new(), &HashMap::new(), NOW)
        .unwrap();
    assert_eq!(d.older, older);
}

/// Review 8: one read in flight per unknown id, misses cached for `UNKNOWN_TTL_MS`, the cache bounded.
#[test]
fn adoptions_read_once_and_remember_misses() {
    let mut a = Adoptions::default();
    let (x, y) = (SessionId::new(), SessionId::new());
    assert_eq!(a.want(vec![x, x, y], NOW), [x, y]);
    assert!(a.want(vec![x], NOW).is_empty(), "in flight");
    a.done(&[x, y], |id| *id == y, NOW);
    assert!(a.want(vec![x], NOW + 1).is_empty(), "a miss is cached");
    assert_eq!(a.want(vec![y], NOW + 1), [y], "a found id is not cached");
    assert_eq!(
        a.want(vec![x], NOW + UNKNOWN_TTL_MS),
        [x],
        "the miss expires"
    );
    a.forget(&[x, y]);
    assert!(a.adopting.is_empty());
    let mut b = Adoptions::default();
    let many: Vec<SessionId> = (0..MAX_UNKNOWN + 10).map(|_| SessionId::new()).collect();
    let w = b.want(many, NOW);
    b.done(&w, |_| false, NOW);
    assert!(b.unknown.len() <= MAX_UNKNOWN && b.adopting.is_empty());
}

/// Review 9 (and 2 on the actor): a deleted session's clock is never written back by the next persist, a rename
/// does not touch the clock, and the cleanup removes rows without a session, `limit` at a time.
#[tokio::test]
async fn persist_skips_deleted_sessions_and_cleanup_drops_orphans() {
    let (_scratch, rt, store, agents) = engine("graph-persist").await;
    let me = Graph::spawn(Graph::new(rt.clone(), store.clone(), agents.clone()));
    let mut g = Graph::new(rt, store.clone(), agents);
    let (kept, gone, renamed) = (SessionId::new(), SessionId::new(), SessionId::new());
    store
        .create_session(kept, "m", None, None, None)
        .await
        .unwrap();
    g.on_agent(turn_started(kept), &me, NOW);
    g.on_agent(turn_started(gone), &me, NOW);
    g.on_agent(
        AgentEvent::TitleChanged {
            session: renamed,
            title: "new".into(),
            tags: vec![],
        },
        &me,
        NOW,
    );
    assert!(
        !g.last_event.contains_key(&renamed),
        "a rename is not activity"
    );
    g.on_agent(AgentEvent::SessionDeleted { session: gone }, &me, NOW + 1);
    g.touch(gone, NOW + 2); // a late event of the deleted session
    let (rows, deleted) = g.persist_batch().unwrap();
    assert_eq!(rows, [(kept, NOW)]);
    assert_eq!(deleted, [gone]);
    assert!(g.persist_batch().is_none());

    store
        .upsert_last_events(&[(kept, NOW), (gone, NOW)])
        .await
        .unwrap();
    assert_eq!(store.prune_last_events(500).await.unwrap(), 1);
    let left = store.last_events(&[kept, gone]).await.unwrap();
    assert!(left.contains_key(&kept) && !left.contains_key(&gone));
    let orphans: Vec<(SessionId, u64)> = (0..3).map(|_| (SessionId::new(), NOW)).collect();
    store.upsert_last_events(&orphans).await.unwrap();
    assert_eq!(store.prune_last_events(2).await.unwrap(), 2);
    assert_eq!(store.prune_last_events(2).await.unwrap(), 1);
}

/// Review 10: the seed's millisecond bound against rows in the writer's format (`now()` = `to_rfc3339`, more
/// fraction digits): a row just before the bound is out, just after is in, newest first.
#[tokio::test]
async fn exchanges_since_bound_matches_the_writer_format() {
    let scratch = crate::test_dir("graph-bound");
    let store = Store::open(&scratch.path().join("sessions.sqlite"), None)
        .await
        .unwrap();
    let (p, c) = (SessionId::new(), SessionId::new());
    store
        .create_session(p, "m", None, None, None)
        .await
        .unwrap();
    store
        .create_session(c, "m", Some(p), Some("kid"), None)
        .await
        .unwrap();
    let bound = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
        i64::try_from(now_ms() - H).unwrap(),
    )
    .unwrap();
    let half = chrono::Duration::microseconds(500);
    let rows = [
        ("before", bound - half),
        ("after", bound + half),
        ("later", bound + half * 4),
    ];
    let mut ids = HashMap::new();
    for (name, at) in rows {
        let id = Uuid::now_v7().to_string();
        ids.insert(id.clone(), name);
        store
            .insert_exchange_for_test(
                &id,
                &format!("session:{c}"),
                &format!("session:{p}"),
                p,
                name,
                "accepted",
                &at.to_rfc3339(),
            )
            .await;
    }
    let got = store.exchanges_since(bound, 10).await.unwrap();
    assert_eq!(
        got.iter().map(|r| ids[&r.id]).collect::<Vec<_>>(),
        ["later", "after"]
    );
}

#[test]
fn stream_kind_maps_to_stream_node() {
    let mut desk = row(None, NOW);
    desk.desk = Some("ops".into());
    desk.title = "Ops Desk".into();

    let mut stream = row(Some(desk.id), NOW);
    stream.kind = SessionKind::Stream;
    stream.name = Some("s1".into());
    stream.title = "Ops Desk · s1".into();
    stream.stream_of = Some(desk.id);
    stream.stream_fork_seq = Some(42);

    assert_eq!(node_kind(&stream), Some(GraphNodeKind::Stream));
    assert_eq!(
        serde_json::to_value(GraphNodeKind::Stream).unwrap(),
        serde_json::json!("stream")
    );
    assert_eq!(title_of(&stream), "s1");

    let node = node_of(&stream, desk.id, NOW, None, None, None).unwrap();
    assert_eq!(node.kind, GraphNodeKind::Stream);
    assert_eq!(node.parent.as_deref(), Some(desk.id.to_string().as_str()));
    assert_eq!(node.name.as_deref(), Some("s1"));
    assert_eq!(node.title, "s1");

    // Live `StreamForked` inserts a `GraphNodeKind::Stream` node under `desk`.
    let mut model = model_with(&[node_of(&desk, desk.id, NOW, None, None, None).unwrap()]);
    let s2 = SessionId::new();
    assert!(model.stream(desk.id, s2, "s2", "anthropic/claude", NOW + 10));
    let inserted = model.nodes.get(&s2.to_string()).expect("s2 inserted");
    assert_eq!(inserted.kind, GraphNodeKind::Stream);
    assert_eq!(
        inserted.parent.as_deref(),
        Some(desk.id.to_string().as_str())
    );
    assert_eq!(inserted.name.as_deref(), Some("s2"));
    assert_eq!(inserted.title, "s2");
    assert_eq!(inserted.model, "anthropic/claude");
}

#[tokio::test]
async fn stream_forked_event_inserts_stream_node_in_graph() {
    use std::sync::{Arc, Mutex};
    #[derive(kameo::Actor)]
    struct Seen(Arc<Mutex<Vec<AgentGraphChanged>>>);
    impl Message<AgentGraphChanged> for Seen {
        type Reply = ();
        async fn handle(&mut self, ev: AgentGraphChanged, _: &mut Context<Self, ()>) {
            self.0.lock().unwrap().push(ev);
        }
    }
    let dir = crate::test_dir("graph-stream-forked");
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt.clone(), None, false).await;
    let store = a.store.clone();
    let agents = Agents::spawn(a);
    let desk = SessionId::new();
    store
        .create_session(desk, "m", None, None, None)
        .await
        .unwrap();
    store.set_desk(desk, Some("ops")).await.unwrap();

    let graph = Graph::spawn_with_mailbox(
        Graph::new(rt.clone(), store.clone(), agents),
        runtime::subscriber_mailbox(),
    );
    Graph::subscribe(&rt, &graph).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sub = Seen::spawn(Seen(seen.clone()));
    rt.subscribe::<Seen, AgentGraphChanged>(&sub).await;

    let g = graph
        .ask(Snapshot {
            window_ms: None,
            include: vec![],
            cursor: None,
        })
        .await
        .unwrap();
    assert!(
        g.nodes
            .iter()
            .any(|n| n.id == desk.to_string() && n.kind == GraphNodeKind::Desk)
    );

    let stream = SessionId::new();
    rt.publish(AgentEvent::StreamForked {
        desk,
        stream,
        label: "s1".into(),
        fork_seq: Some(7),
        model: "m".into(),
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let got = seen.lock().unwrap().clone();
    let inserted = got
        .iter()
        .flat_map(|d| d.nodes.iter())
        .find(|n| n.id == stream.to_string())
        .expect("stream node emitted in delta");
    assert_eq!(inserted.kind, GraphNodeKind::Stream);
    assert_eq!(inserted.parent.as_deref(), Some(desk.to_string().as_str()));
    assert_eq!(inserted.name.as_deref(), Some("s1"));
    assert_eq!(inserted.title, "s1");
}
