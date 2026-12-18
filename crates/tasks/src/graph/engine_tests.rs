//! 243 (C) Engine unit & integration tests:
//! - all 12 D4 predicates + compound `when` + `no transition matched`
//! - every built-in graph (`simple`, `software-fix`, `software-feature`, `release`, `research`,
//!   `content`, `errand`) driven end-to-end AND every back edge driven to its D5 limit → `over`
//! - D8 derived states, D10 single targeted wake + `<stage>` block, D13 `task_events`
//! - D9 refusals (`review{reviewer}`, out-of-role `task_reassign`), `returned` ×2 → user,
//!   `no_continuation` → `@manager`, `task_route` stage re-entry & graph switch (clears `rounds`)
//! - D11 action runner: real git `worktree` + `run` (`cwd: tree`, shell-quoted params) + `cleanup`,
//!   restart recovery (`action_start` without `action_end`), `lock: cargo` mutual exclusion
//! - D12 missing tree → `@manager` (`tree gone: <path>`)
//! - D16 profile meet (`holder ∩ stage`, never widens)
//! - Wire backward-compat: old `Task` / `TaskCreate` JSON without graph columns parses unchanged

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::config::TasksConfig;
use crate::graph::engine::{
    PrevStage, STAGE_END, STAGE_MANAGER, TransitionInput, TransitionOutcome, eval_predicate,
    evaluate_transitions, extract_stage_tools_profile, meet_stage_profile, render_action_command,
    render_stage_block,
};
use crate::graph::file::{ActionCwd, Predicate, SetField, StageAction, parse_and_validate};
use crate::graph::runner::{ActionResult, ActionRunner, PendingAction, execute_action};
use crate::graph::store::GraphStore;
use crate::ledger::{Ledger, stage_decision_key};
use crate::packet::{Check, PacketKind};
use crate::store::Store;
use crate::thread::Thread;
use crate::types::{
    Owner, StageTree, StageVerdict, Task, TaskCreate, TaskId, TaskPatch, TaskState, UserDecision,
    Wake, WakeReason,
};
use crate::{DeskRouter, ReviewPacket};

struct NoopThread;

#[async_trait::async_trait]
impl Thread for NoopThread {
    async fn create(&self, _: &str, _: &str, _: &str, _: Option<&str>) -> Option<String> {
        None
    }
    async fn set_home(&self, _: &str, _: &str) {}
    async fn append(&self, _: &str, _: &str) {}
    async fn read(&self, _: &str) -> Option<String> {
        None
    }
    async fn headings(&self, _: &str) -> Result<Option<document::DocHeadings>, String> {
        Ok(None)
    }
}

/// Test router with org tree and graph roles:
/// ```text
/// user
///   └── lead (roles: [lead])
///         ├── dev-1 (roles: [builder, doer, releaser, researcher])
///         ├── dev-2 (roles: [builder, doer])
///         ├── rev-1 (roles: [reviewer, editor])
///         ├── writer-1 (roles: [writer])
///         └── merger-1 (roles: [merger])
/// ```
struct TeamRouter {
    managers: HashMap<String, Option<String>>,
    roles: HashMap<String, Vec<String>>,
}

impl TeamRouter {
    fn sample() -> Arc<Self> {
        let mut managers = HashMap::new();
        let mut roles = HashMap::new();
        for (name, mgr, rs) in [
            ("lead", None, vec!["lead"]),
            (
                "dev-1",
                Some("lead"),
                vec!["builder", "doer", "releaser", "researcher"],
            ),
            ("dev-2", Some("lead"), vec!["builder", "doer"]),
            ("rev-1", Some("lead"), vec!["reviewer", "editor"]),
            ("writer-1", Some("lead"), vec!["writer"]),
            ("merger-1", Some("lead"), vec!["merger"]),
        ] {
            managers.insert(name.to_owned(), mgr.map(str::to_owned));
            roles.insert(name.to_owned(), rs.into_iter().map(str::to_owned).collect());
        }
        Arc::new(Self { managers, roles })
    }
}

#[async_trait::async_trait]
impl DeskRouter for TeamRouter {
    fn desk_for(&self, _: &str) -> Option<String> {
        None
    }
    async fn deliver(&self, _: &str, _: &Wake, _: Option<&Task>) -> anyhow::Result<()> {
        Ok(())
    }
    fn manager_of(&self, agent: &str) -> Option<String> {
        self.managers.get(agent).cloned().flatten()
    }
    fn agents(&self) -> Vec<String> {
        self.managers.keys().cloned().collect()
    }
    fn roles_of(&self, agent: &str) -> Vec<String> {
        self.roles.get(agent).cloned().unwrap_or_default()
    }
    fn has_agent(&self, agent: &str) -> Option<bool> {
        Some(self.managers.contains_key(agent))
    }
}

struct GraphRig {
    _dir: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    ledger: Ledger,
    _clock: Arc<AtomicU64>,
}

impl GraphRig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().to_path_buf();
        let store = Store::open(&data_dir.join("tasks.sqlite")).await.unwrap();
        let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
        let c = clock.clone();
        let mut ledger = Ledger::new(
            store,
            TasksConfig::default(),
            Arc::new(NoopThread),
            Arc::new(move || c.fetch_add(1_000, Ordering::SeqCst)),
            "engine-1".into(),
        );
        ledger.router = Some(TeamRouter::sample());
        ledger.lease = Arc::new(|| true);
        ledger.synced = Arc::new(|| true);
        Self {
            _dir: dir,
            data_dir,
            ledger,
            _clock: clock,
        }
    }

    async fn create_graph_task(
        &self,
        graph: &str,
        params: BTreeMap<String, String>,
        done_when: Option<&str>,
        created_by: &str,
    ) -> Task {
        self.ledger
            .create(
                TaskCreate {
                    state: TaskState::Todo,
                    title: format!("Task on {graph}"),
                    brief: "Do the work".into(),
                    owner: Owner::Agent("lead".into()),
                    reviewer: None,
                    parent: None,
                    project: Some("proj".into()),
                    where_: None,
                    harness: None,
                    external: vec![],
                    done_when: done_when.map(str::to_owned),
                    attachments: vec![],
                    priority: None,
                    blockers: vec![],
                    accent: None,
                    why: None,
                    item: None,
                    graph: Some(graph.to_owned()),
                    params,
                    assign: BTreeMap::new(),
                },
                created_by,
                None,
                WakeReason::Assigned,
            )
            .await
            .unwrap()
    }

    async fn wakes_for_task(&self, id: &TaskId) -> Vec<Wake> {
        self.ledger
            .wakes()
            .await
            .unwrap()
            .into_iter()
            .filter(|w| w.task.as_ref() == Some(id))
            .collect()
    }

    async fn clear_wakes(&mut self) {
        for w in self.ledger.wakes().await.unwrap() {
            let _ = self.ledger.finish_wake(&w).await;
        }
    }

    fn fake_tree(&self, name: &str) -> StageTree {
        let p = self.data_dir.join("trees").join(name);
        std::fs::create_dir_all(&p).unwrap();
        StageTree {
            engine: "engine-1".into(),
            path: p.to_string_lossy().into_owned(),
            branch: Some("main".into()),
            head: Some("deadbeef".into()),
        }
    }
}

fn ok_action(tree: Option<StageTree>) -> ActionResult {
    ActionResult {
        exit_code: Some(0),
        failed: false,
        output_tail: "ok".into(),
        tree,
        cleared_tree: false,
    }
}

fn fail_action(code: i32) -> ActionResult {
    ActionResult {
        exit_code: Some(code),
        failed: true,
        output_tail: format!("failed with {code}"),
        tree: None,
        cleared_tree: false,
    }
}

fn sample_task_for_predicates() -> Task {
    Task {
        id: TaskId("t-pred".into()),
        key: None,
        title: "Pred test".into(),
        brief: "b".into(),
        owner: Owner::Agent("dev-1".into()),
        state: TaskState::Doing,
        reviewer: Some(Owner::Agent("rev-1".into())),
        blockers: vec![],
        blocks: vec![],
        resolved_blockers: vec![],
        parent: None,
        project: None,
        where_: None,
        harness: None,
        external: vec!["https://example.com/1".into()],
        thread: None,
        checkout: None,
        schedule: None,
        created_by: "user".into(),
        created_ms: 0,
        updated_ms: 0,
        no_progress_count: 0,
        next_wake_after_ms: None,
        done_when: Some("tests pass".into()),
        attachments: vec![],
        priority: Default::default(),
        home: Some("engine-1".into()),
        cost: None,
        cost_flag: None,
        item: None,
        accent: None,
        graph: Some("simple@0".into()),
        stage: Some("do".into()),
        params: BTreeMap::from([("repo".into(), "/tmp/repo".into())]),
        assign: BTreeMap::new(),
        rounds: BTreeMap::new(),
        tree: Some(StageTree {
            engine: "engine-1".into(),
            path: "/tmp/wt".into(),
            branch: Some("feat".into()),
            head: Some("abc123".into()),
        }),
    }
}

#[test]
fn d4_all_predicates_and_shell_quoting() {
    let t = sample_task_for_predicates();
    let ok_in = TransitionInput {
        exit_code: Some(0),
        action_failed: false,
        disposed_done: true,
        verdict: Some(StageVerdict::Accept),
        user_decision: Some(UserDecision::Approve),
        checks_done: true,
        stage_entries: 1,
    };
    assert!(eval_predicate(&Predicate::ExitOk, &t, &ok_in));
    assert!(!eval_predicate(&Predicate::ExitFail, &t, &ok_in));
    assert!(eval_predicate(
        &Predicate::Exit { codes: vec![0, 2] },
        &t,
        &ok_in
    ));
    assert!(!eval_predicate(
        &Predicate::Exit { codes: vec![1, 2] },
        &t,
        &ok_in
    ));
    assert!(eval_predicate(&Predicate::Done, &t, &ok_in));
    assert!(eval_predicate(&Predicate::Accept, &t, &ok_in));
    assert!(!eval_predicate(&Predicate::SendBack, &t, &ok_in));
    assert!(eval_predicate(&Predicate::ChecksDone, &t, &ok_in));
    assert!(eval_predicate(
        &Predicate::Set {
            field: SetField::DoneWhen
        },
        &t,
        &ok_in
    ));
    assert!(eval_predicate(
        &Predicate::Set {
            field: SetField::External
        },
        &t,
        &ok_in
    ));
    assert!(!eval_predicate(
        &Predicate::Set {
            field: SetField::Attachments
        },
        &t,
        &ok_in
    ));
    assert!(eval_predicate(
        &Predicate::Set {
            field: SetField::Tree
        },
        &t,
        &ok_in
    ));
    assert!(eval_predicate(&Predicate::RoundBelow { n: 2 }, &t, &ok_in));
    assert!(!eval_predicate(&Predicate::RoundBelow { n: 1 }, &t, &ok_in));
    assert!(eval_predicate(&Predicate::Approve, &t, &ok_in));
    assert!(!eval_predicate(&Predicate::Refuse, &t, &ok_in));
    assert!(eval_predicate(&Predicate::Always, &t, &ok_in));

    // Timeout / spawn failure with exit_code None is `exit_fail` and never `exit_ok` or `exit`.
    let timeout_in = TransitionInput {
        exit_code: None,
        action_failed: true,
        verdict: Some(StageVerdict::SendBack),
        user_decision: Some(UserDecision::Refuse),
        ..Default::default()
    };
    assert!(!eval_predicate(&Predicate::ExitOk, &t, &timeout_in));
    assert!(eval_predicate(&Predicate::ExitFail, &t, &timeout_in));
    assert!(!eval_predicate(
        &Predicate::Exit { codes: vec![0] },
        &t,
        &timeout_in
    ));
    assert!(eval_predicate(&Predicate::SendBack, &t, &timeout_in));
    assert!(eval_predicate(&Predicate::Refuse, &t, &timeout_in));

    // D11 shell-quoted params only (no other template interpolation).
    let params = BTreeMap::from([("arg".into(), "hello'world; rm -rf /".into())]);
    let cmd = render_action_command("echo {{params.arg}} {{task.title}}", &params);
    assert_eq!(cmd, "echo 'hello'\\''world; rm -rf /' {{task.title}}");
}

#[test]
fn d4_no_transition_matched_and_d5_limit() {
    let md = r#"---
title: Custom
status: approved
requires: [done_when]
start: step
stages:
  step:
    role: builder
    next:
      - { when: [done, checks_done], to: end }
      - { when: done, to: step, limit: 2, over: user }
---
"#;
    let spec = parse_and_validate("custom", md).unwrap();
    let stage = spec.stage("step").unwrap();
    let mut t = sample_task_for_predicates();

    // No match when disposed_done = false.
    assert_eq!(
        evaluate_transitions(stage, &t, &TransitionInput::default()),
        TransitionOutcome::NoMatch
    );

    // First two retries stay on `step`.
    let retry_in = TransitionInput {
        disposed_done: true,
        checks_done: false,
        stage_entries: 1,
        ..Default::default()
    };
    let o1 = evaluate_transitions(stage, &t, &retry_in);
    assert!(matches!(
        o1,
        TransitionOutcome::Matched {
            ref target,
            round: Some((1, 2)),
            exceeded_limit: false,
            ..
        } if target == "step"
    ));
    t.rounds.insert("step>step".into(), 1);
    let o2 = evaluate_transitions(stage, &t, &retry_in);
    assert!(matches!(
        o2,
        TransitionOutcome::Matched {
            ref target,
            round: Some((2, 2)),
            exceeded_limit: false,
            ..
        } if target == "step"
    ));
    t.rounds.insert("step>step".into(), 2);
    // 3rd traversal exceeds limit 2 → `over: user`.
    let o3 = evaluate_transitions(stage, &t, &retry_in);
    assert!(matches!(
        o3,
        TransitionOutcome::Matched {
            ref target,
            exceeded_limit: true,
            ..
        } if target == "user"
    ));
}

#[tokio::test]
async fn builtin_simple_full_path_and_back_edge_limit() {
    let mut r = GraphRig::new().await;
    let t = r
        .create_graph_task("simple", BTreeMap::new(), None, "agent:lead")
        .await;
    assert_eq!(t.graph.as_deref(), Some("simple@0"));
    assert_eq!(t.stage.as_deref(), Some("do"));
    assert_eq!(t.state, TaskState::Todo);
    assert_eq!(t.owner, Owner::Agent("dev-1".into()));
    assert_eq!(t.reviewer, Some(Owner::Agent("rev-1".into())));

    // Exactly one wake to dev-1 (`assigned`) carrying `<stage>`.
    let wakes = r.wakes_for_task(&t.id).await;
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].agent, "dev-1");
    assert_eq!(wakes[0].reason, WakeReason::Assigned);
    assert!(
        wakes[0]
            .body
            .as_deref()
            .is_some_and(|b| b.starts_with("<stage graph=\"simple@0\" stage=\"do\""))
    );

    // Drive send_back back-edge 1 and 2 (returns to dev-1 with `resumed`), then 3rd hits limit → @manager.
    for round in 1..=2 {
        r.clear_wakes().await;
        let t = r
            .ledger
            .complete_stage_done(&t.id, None, "agent:dev-1", None)
            .await
            .unwrap();
        assert_eq!(t.stage.as_deref(), Some("check"));
        assert_eq!(t.state, TaskState::Review);
        assert_eq!(t.reviewer, Some(Owner::Agent("rev-1".into())));
        let w = r.wakes_for_task(&t.id).await;
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].agent, "rev-1");
        assert_eq!(w[0].reason, WakeReason::Review);

        r.clear_wakes().await;
        let t = r
            .ledger
            .submit_verdict(
                &t.id,
                StageVerdict::SendBack,
                Some(&format!("fix round {round}")),
                "agent:rev-1",
                None,
            )
            .await
            .unwrap();
        assert_eq!(t.stage.as_deref(), Some("do"));
        assert_eq!(t.state, TaskState::Todo);
        assert_eq!(t.owner, Owner::Agent("dev-1".into()));
        assert_eq!(t.rounds.get("check>do"), Some(&round));
        let w = r.wakes_for_task(&t.id).await;
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].agent, "dev-1");
        assert_eq!(w[0].reason, WakeReason::Resumed);
    }

    // 3rd time into check, then send_back → limit 2 exceeded → `@manager` (lead).
    r.clear_wakes().await;
    r.ledger
        .complete_stage_done(&t.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    r.clear_wakes().await;
    let escalated = r
        .ledger
        .submit_verdict(
            &t.id,
            StageVerdict::SendBack,
            Some("still broken"),
            "agent:rev-1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(escalated.stage.as_deref(), Some(STAGE_MANAGER));
    assert_eq!(escalated.owner, Owner::Agent("lead".into()));
    assert_eq!(escalated.state, TaskState::Todo);
    let w = r.wakes_for_task(&t.id).await;
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].agent, "lead");
    assert_eq!(w[0].reason, WakeReason::Reassigned);

    // Manager routes back to `check`, rev-1 accepts → `end` / `done`.
    r.clear_wakes().await;
    let routed = r
        .ledger
        .route_task(
            &t.id,
            "check",
            None,
            "ready to re-check",
            "agent:lead",
            None,
        )
        .await
        .unwrap();
    assert_eq!(routed.stage.as_deref(), Some("check"));
    assert_eq!(routed.state, TaskState::Review);

    // `task_move review → done` maps to `accept` (D9).
    let done = r
        .ledger
        .move_to(
            &t.id,
            TaskState::Done,
            Some("lgtm"),
            None,
            None,
            "agent:rev-1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.stage.as_deref(), Some(STAGE_END));
    assert_eq!(done.state, TaskState::Done);

    // Verify D13 events (`stage`, `holder`, `transition`).
    let events = r.ledger.events(&t.id).await.unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.field == "stage" && e.after.as_deref() == Some("do"))
    );
    assert!(events.iter().any(|e| e.field == "holder"));
    assert!(events.iter().any(|e| e.field == "transition"));
}

#[tokio::test]
async fn builtin_software_fix_and_software_feature_paths_and_limits() {
    // 1. software-fix (requires done_when; gate exit_fail → build ≤ 2 → manager; ok → merge → end)
    let mut r = GraphRig::new().await;
    let params = BTreeMap::from([("repo".into(), "/tmp/repo".into())]);
    let t = r
        .create_graph_task(
            "software-fix",
            params.clone(),
            Some("fix verified"),
            "agent:lead",
        )
        .await;
    assert_eq!(t.stage.as_deref(), Some("prepare"));
    assert_eq!(t.state, TaskState::Doing);
    assert!(t.checkout.is_none());
    assert_eq!(r.ledger.take_pending_actions().len(), 1);

    let tree = r.fake_tree("fix-1");
    let t = r
        .ledger
        .complete_action(&t.id, "prepare", ok_action(Some(tree.clone())))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.stage.as_deref(), Some("build"));
    assert_eq!(t.state, TaskState::Todo);
    assert_eq!(t.where_.as_deref(), Some("engine-1"));
    assert_eq!(
        t.tree.as_ref().map(|x| x.path.as_str()),
        Some(tree.path.as_str())
    );

    // Drive gate exit_fail to limit 2 → 3rd fail goes to `@manager`.
    for round in 1..=2 {
        let t = r
            .ledger
            .complete_stage_done(&t.id, None, "agent:dev-1", None)
            .await
            .unwrap();
        assert_eq!(t.stage.as_deref(), Some("gate"));
        assert_eq!(t.state, TaskState::Doing);
        let _ = r.ledger.take_pending_actions();
        let t = r
            .ledger
            .complete_action(&t.id, "gate", fail_action(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(t.stage.as_deref(), Some("build"));
        assert_eq!(t.rounds.get("gate>build"), Some(&round));
    }
    r.ledger
        .complete_stage_done(&t.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    let _ = r.ledger.take_pending_actions();
    let esc = r
        .ledger
        .complete_action(&t.id, "gate", fail_action(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(esc.stage.as_deref(), Some(STAGE_MANAGER));

    // Route to gate, pass gate, merge → end (triggers cleanup queue).
    r.ledger
        .route_task(&t.id, "gate", None, "re-run gate", "agent:lead", None)
        .await
        .unwrap();
    let _ = r.ledger.take_pending_actions();
    let t = r
        .ledger
        .complete_action(&t.id, "gate", ok_action(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(t.stage.as_deref(), Some("merge"));
    assert_eq!(t.owner, Owner::Agent("merger-1".into()));
    let done = r
        .ledger
        .complete_stage_done(&t.id, None, "agent:merger-1", None)
        .await
        .unwrap();
    assert_eq!(done.stage.as_deref(), Some(STAGE_END));
    assert_eq!(done.state, TaskState::Done);
    assert_eq!(r.ledger.take_pending_cleanups().len(), 1);

    // 2. software-feature full path: prepare → build → gate → review → merge → release_check → end
    let f = r
        .create_graph_task(
            "software-feature",
            params,
            Some("feature complete"),
            "agent:lead",
        )
        .await;
    let _ = r.ledger.take_pending_actions();
    let ftree = r.fake_tree("feat-1");
    r.ledger
        .complete_action(&f.id, "prepare", ok_action(Some(ftree)))
        .await
        .unwrap();
    r.ledger
        .complete_stage_done(&f.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    let _ = r.ledger.take_pending_actions();
    let f = r
        .ledger
        .complete_action(&f.id, "gate", ok_action(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.stage.as_deref(), Some("review"));
    assert_eq!(f.state, TaskState::Review);
    assert_eq!(f.reviewer, Some(Owner::Agent("rev-1".into())));

    // One send_back from review → build, then forward to merge → release_check → end.
    let f = r
        .ledger
        .submit_verdict(
            &f.id,
            StageVerdict::SendBack,
            Some("nit"),
            "agent:rev-1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(f.stage.as_deref(), Some("build"));
    assert_eq!(f.rounds.get("review>build"), Some(&1));
    r.ledger
        .complete_stage_done(&f.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    let _ = r.ledger.take_pending_actions();
    r.ledger
        .complete_action(&f.id, "gate", ok_action(None))
        .await
        .unwrap();
    let f = r
        .ledger
        .submit_verdict(
            &f.id,
            StageVerdict::Accept,
            Some("ship"),
            "agent:rev-1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(f.stage.as_deref(), Some("merge"));
    let f = r
        .ledger
        .complete_stage_done(&f.id, None, "agent:merger-1", None)
        .await
        .unwrap();
    assert_eq!(f.stage.as_deref(), Some("release_check"));
    assert_eq!(f.state, TaskState::Doing);
    let _ = r.ledger.take_pending_actions();
    let f = r
        .ledger
        .complete_action(&f.id, "release_check", ok_action(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f.stage.as_deref(), Some(STAGE_END));
    assert_eq!(f.state, TaskState::Done);
}

#[tokio::test]
async fn builtins_release_research_content_errand_full_paths() {
    let mut r = GraphRig::new().await;

    // 1. release: prepare → cut → verify (fail→cut) → approve (user, unlimited send_back) → publish → end
    let params = BTreeMap::from([("repo".into(), "/tmp/repo".into())]);
    let rel = r
        .create_graph_task("release", params, None, "agent:lead")
        .await;
    let _ = r.ledger.take_pending_actions();
    let rtree = r.fake_tree("rel-1");
    r.ledger
        .complete_action(&rel.id, "prepare", ok_action(Some(rtree)))
        .await
        .unwrap();
    r.ledger
        .complete_stage_done(&rel.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    let _ = r.ledger.take_pending_actions();
    let rel = r
        .ledger
        .complete_action(&rel.id, "verify", ok_action(None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rel.stage.as_deref(), Some("approve"));
    assert_eq!(rel.state, TaskState::Review);
    assert_eq!(rel.reviewer, Some(Owner::User));
    // User can send back > 2 times (D5: role user has no default limit).
    for _ in 0..3 {
        let rel = r
            .ledger
            .submit_verdict(&rel.id, StageVerdict::SendBack, Some("tweak"), "user", None)
            .await
            .unwrap();
        assert_eq!(rel.stage.as_deref(), Some("cut"));
        r.ledger
            .complete_stage_done(&rel.id, None, "agent:dev-1", None)
            .await
            .unwrap();
        let _ = r.ledger.take_pending_actions();
        r.ledger
            .complete_action(&rel.id, "verify", ok_action(None))
            .await
            .unwrap();
    }
    let rel = r
        .ledger
        .submit_verdict(&rel.id, StageVerdict::Accept, Some("go"), "user", None)
        .await
        .unwrap();
    assert_eq!(rel.stage.as_deref(), Some("publish"));
    let rel = r
        .ledger
        .complete_stage_done(&rel.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    assert_eq!(rel.stage.as_deref(), Some(STAGE_END));
    assert_eq!(rel.state, TaskState::Done);

    // 2. research: research → write_up → read (user) → end
    let res = r
        .create_graph_task("research", BTreeMap::new(), None, "agent:lead")
        .await;
    assert_eq!(res.stage.as_deref(), Some("research"));
    let res = r
        .ledger
        .complete_stage_done(&res.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    assert_eq!(res.stage.as_deref(), Some("write_up"));
    assert_eq!(res.owner, Owner::Agent("writer-1".into()));
    let res = r
        .ledger
        .complete_stage_done(&res.id, None, "agent:writer-1", None)
        .await
        .unwrap();
    assert_eq!(res.stage.as_deref(), Some("read"));
    assert_eq!(res.reviewer, Some(Owner::User));
    let res = r
        .ledger
        .submit_verdict(&res.id, StageVerdict::Accept, None, "user", None)
        .await
        .unwrap();
    assert_eq!(res.state, TaskState::Done);

    // 3. content: draft → edit (send_back limit 2 → manager) → approve (user) → end
    let cnt = r
        .create_graph_task("content", BTreeMap::new(), None, "agent:lead")
        .await;
    assert_eq!(cnt.stage.as_deref(), Some("draft"));
    r.ledger
        .complete_stage_done(&cnt.id, None, "agent:writer-1", None)
        .await
        .unwrap();
    let cnt = r
        .ledger
        .submit_verdict(&cnt.id, StageVerdict::Accept, None, "agent:rev-1", None)
        .await
        .unwrap();
    assert_eq!(cnt.stage.as_deref(), Some("approve"));
    assert_eq!(cnt.reviewer, Some(Owner::User));
    let cnt = r
        .ledger
        .submit_verdict(&cnt.id, StageVerdict::Accept, None, "user", None)
        .await
        .unwrap();
    assert_eq!(cnt.state, TaskState::Done);

    // 4. errand: do → confirm (user) → end
    let err = r
        .create_graph_task("errand", BTreeMap::new(), None, "agent:lead")
        .await;
    assert_eq!(err.stage.as_deref(), Some("do"));
    let err = r
        .ledger
        .complete_stage_done(&err.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    assert_eq!(err.stage.as_deref(), Some("confirm"));
    assert_eq!(err.reviewer, Some(Owner::User));
    let err = r
        .ledger
        .submit_verdict(&err.id, StageVerdict::Accept, None, "user", None)
        .await
        .unwrap();
    assert_eq!(err.state, TaskState::Done);
}

#[tokio::test]
async fn d9_refusals_returned_twice_reaches_user_and_no_continuation() {
    let mut r = GraphRig::new().await;
    let t = r
        .create_graph_task("simple", BTreeMap::new(), None, "agent:lead")
        .await;

    // 1. Direct move to `review` is refused with D9 text.
    let err = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                state: Some(TaskState::Review),
                reviewer: Some(Owner::Agent("rev-1".into())),
                ..Default::default()
            },
            "agent:dev-1",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("this task runs graph simple@0; finish the stage with disposition done"),
        "unexpected refusal: {err}"
    );

    // 2. Out-of-role `task_reassign` is refused with D9 text.
    let err = r
        .ledger
        .reassign(
            &t.id,
            Owner::Agent("rev-1".into()),
            "wrong role",
            "agent:dev-1",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("send it back to your manager (disposition returned)"),
        "unexpected reassign refusal: {err}"
    );

    // 3. In-role `task_reassign` (dev-1 → dev-2, both hold `doer`) succeeds in same stage.
    let reassigned = r
        .ledger
        .reassign(
            &t.id,
            Owner::Agent("dev-2".into()),
            "dev-2 has bandwidth",
            "agent:dev-1",
            None,
        )
        .await
        .unwrap();
    assert_eq!(reassigned.stage.as_deref(), Some("do"));
    assert_eq!(reassigned.owner, Owner::Agent("dev-2".into()));

    // 4. `returned` twice reaches the user (dev-2 → lead → user).
    let r1 = r
        .ledger
        .return_to_manager(&t.id, "blocked on scope", "agent:dev-2", None)
        .await
        .unwrap();
    assert_eq!(r1.stage.as_deref(), Some(STAGE_MANAGER));
    assert_eq!(r1.owner, Owner::Agent("lead".into()));

    let r2 = r
        .ledger
        .return_to_manager(&t.id, "needs owner call", "agent:lead", None)
        .await
        .unwrap();
    assert_eq!(r2.stage.as_deref(), Some(STAGE_MANAGER));
    assert_eq!(r2.owner, Owner::User);

    // 5. `task_route` switches graph and clears rounds.
    let switched = r
        .ledger
        .route_task(
            &t.id,
            "do",
            Some("errand"),
            "switch to errand",
            "user",
            None,
        )
        .await
        .unwrap();
    assert_eq!(switched.graph.as_deref(), Some("errand@0"));
    assert_eq!(switched.stage.as_deref(), Some("do"));
    assert!(switched.rounds.is_empty());

    // 6. `no_continuation` on a graph task acts as `returned` → `@manager` (lead), wake `reassigned`.
    let mut cur = r.ledger.get(&t.id).await.unwrap();
    r.clear_wakes().await;
    r.ledger
        .no_continuation(&mut cur, "dev-1", "turn ended without disposition")
        .await
        .unwrap();
    let after = r.ledger.get(&t.id).await.unwrap();
    assert_eq!(after.stage.as_deref(), Some(STAGE_MANAGER));
    assert_eq!(after.owner, Owner::Agent("lead".into()));
    assert_eq!(after.state, TaskState::Todo);
    let wakes = r.wakes_for_task(&t.id).await;
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].agent, "lead");
    assert_eq!(wakes[0].reason, WakeReason::Reassigned);
}

#[tokio::test]
async fn d4_checks_done_and_user_approve_refuse_decision_packet() {
    let mut r = GraphRig::new().await;
    let custom_md = r#"---
title: Approval flow
status: approved
requires: [done_when]
start: work
stages:
  work:
    role: doer
    next:
      - { when: [done, checks_done], to: gate_user }
      - { when: done, to: manager }
  gate_user:
    role: user
    next:
      - { when: approve, to: end }
      - { when: refuse, to: work }
---
"#;
    let gstore = GraphStore::new(r.ledger.store.clone());
    let sha = crate::graph::file::sha256_hex(custom_md);
    gstore
        .record_approval("approval-flow", &sha, custom_md, "user", 1_000)
        .await
        .unwrap();

    let t = r
        .create_graph_task(
            "approval-flow",
            BTreeMap::new(),
            Some("all green"),
            "agent:lead",
        )
        .await;
    assert_eq!(t.graph.as_deref(), Some("approval-flow@1"));

    // Attach review packet with all checks done = true.
    r.ledger
        .review_packet(ReviewPacket {
            id: t.id.clone(),
            summary: "ready".into(),
            board: None,
            pointers: vec![],
            checks: vec![Check {
                text: "all green".into(),
                done: true,
                note: Some("verified".into()),
            }],
            options: vec![],
            recommended: None,
            if_wrong: None,
            actor: "agent:dev-1".into(),
        })
        .await
        .unwrap();

    let t = r
        .ledger
        .complete_stage_done(&t.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    assert_eq!(t.stage.as_deref(), Some("gate_user"));
    assert_eq!(t.owner, Owner::User);
    assert_eq!(t.state, TaskState::Todo);

    // Decision packet exists for the user stage.
    let key = stage_decision_key(&t.id, "gate_user");
    let pkt = r.ledger.packet(&key).await.unwrap().unwrap();
    assert_eq!(pkt.kind, PacketKind::Decision);

    // Refuse via answer_decision → back to `work`, then re-complete and approve → `end`.
    r.ledger
        .answer_decision(&key, "refuse", "user", None)
        .await
        .unwrap();
    let back = r.ledger.get(&t.id).await.unwrap();
    assert_eq!(back.stage.as_deref(), Some("work"));

    r.ledger
        .complete_stage_done(&t.id, None, "agent:dev-1", None)
        .await
        .unwrap();
    r.ledger
        .answer_decision(&key, "approve", "user", None)
        .await
        .unwrap();
    let done = r.ledger.get(&t.id).await.unwrap();
    assert_eq!(done.stage.as_deref(), Some(STAGE_END));
    assert_eq!(done.state, TaskState::Done);
}

#[tokio::test]
async fn d12_missing_tree_escalates_to_manager() {
    let mut r = GraphRig::new().await;
    let params = BTreeMap::from([("repo".into(), "/tmp/repo".into())]);
    let t = r
        .create_graph_task("software-fix", params, Some("criteria"), "agent:lead")
        .await;
    let _ = r.ledger.take_pending_actions();

    // Point `tree` at a path that does NOT exist on disk.
    let missing_path = r.data_dir.join("trees").join("does-not-exist");
    let missing_tree = StageTree {
        engine: "engine-1".into(),
        path: missing_path.to_string_lossy().into_owned(),
        branch: None,
        head: None,
    };
    let after = r
        .ledger
        .complete_action(&t.id, "prepare", ok_action(Some(missing_tree)))
        .await
        .unwrap()
        .unwrap();
    // Entering `build` (`tree: { same_as: prepare }`) detects missing path → `@manager`
    // (for a task owned by root `lead`, `lead`'s manager is `User`).
    assert_eq!(after.stage.as_deref(), Some(STAGE_MANAGER));
    assert_eq!(after.owner, Owner::User);
}

#[tokio::test]
async fn d11_real_worktree_run_cleanup_recovery_and_lock_exclusion() {
    let r = GraphRig::new().await;
    // Create a real temporary git repo with one commit.
    let repo_dir = r.data_dir.join("sample-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
        vec!["config", "commit.gpgsign", "false"],
    ] {
        let st = std::process::Command::new("git")
            .current_dir(&repo_dir)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    }
    std::fs::write(repo_dir.join("hello.txt"), "hello world\n").unwrap();
    for args in [
        vec!["add", "."],
        vec!["commit", "--no-verify", "-m", "init"],
    ] {
        let st = std::process::Command::new("git")
            .current_dir(&repo_dir)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    }

    let tid = TaskId::new();
    let params = BTreeMap::from([
        ("repo".into(), repo_dir.to_string_lossy().into_owned()),
        ("base".into(), "main".into()),
        ("word".into(), "hello world".into()),
    ]);

    // 1. Worktree action creates detached worktree under <data_dir>/trees/<task-id>.
    let wt_res = execute_action(
        &StageAction::Worktree {
            repo: "{{params.repo}}".into(),
            git_ref: "{{params.base}}".into(),
        },
        &params,
        None,
        &tid,
        &r.data_dir,
        "engine-1",
    )
    .await;
    assert_eq!(wt_res.exit_code, Some(0));
    assert!(!wt_res.failed);
    let tree = wt_res.tree.expect("worktree sets StageTree");
    assert!(std::path::Path::new(&tree.path).join("hello.txt").exists());
    assert!(tree.head.is_some());

    // 2. Run action with `cwd: tree` and shell-quoted `{{params.word}}`.
    let run_res = execute_action(
        &StageAction::Run {
            run: "grep -F {{params.word}} hello.txt".into(),
            cwd: Some(ActionCwd::Tree),
            timeout_secs: 30,
            environments: vec![],
        },
        &params,
        Some(&tree),
        &tid,
        &r.data_dir,
        "engine-1",
    )
    .await;
    assert_eq!(run_res.exit_code, Some(0));
    assert!(run_res.output_tail.contains("hello world"));

    // 3. Cleanup action removes the worktree cleanly (idempotent).
    let cl_res = execute_action(
        &StageAction::Cleanup,
        &params,
        Some(&tree),
        &tid,
        &r.data_dir,
        "engine-1",
    )
    .await;
    assert_eq!(cl_res.exit_code, Some(0));
    assert!(cl_res.cleared_tree);
    assert!(!std::path::Path::new(&tree.path).exists());

    // 4. Restart recovery: an action killed mid-run (`action_start` with no `action_end`) is
    //    re-queued once on restart by `recover_actions()`.
    let t = r
        .create_graph_task(
            "software-fix",
            BTreeMap::from([("repo".into(), repo_dir.to_string_lossy().into_owned())]),
            Some("ok"),
            "agent:lead",
        )
        .await;
    // Drain initial queue and simulate crash right after `action_start`.
    let _ = r.ledger.take_pending_actions();
    r.ledger
        .record_action_start(&t.id, "prepare")
        .await
        .unwrap();
    let recovered = r.ledger.recover_actions().await.unwrap();
    assert_eq!(recovered, 1);
    let queued = r.ledger.take_pending_actions();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].task_id, t.id);
    assert_eq!(queued[0].stage_id, "prepare");

    // 5. Lock mutual exclusion: two tasks sharing `lock: cargo` never run actions concurrently.
    let runner = Arc::new(ActionRunner::new(r.data_dir.clone(), "engine-1".into(), 4));
    let marker_dir = r.data_dir.join("lock-test");
    std::fs::create_dir_all(&marker_dir).unwrap();
    let lock_file = marker_dir.join("active");
    let overlap_file = marker_dir.join("overlap");
    // Each command creates `active`, sleeps 150ms, checks if someone else removed/touched it,
    // or uses mkdir atomic lock check: if mkdir fails, writes `overlap` and exits 1.
    let script = format!(
        "if ! mkdir '{0}'; then echo overlap > '{1}'; exit 9; fi; sleep 0.15; rmdir '{0}'",
        lock_file.display(),
        overlap_file.display()
    );
    let p1 = PendingAction {
        task_id: TaskId::new(),
        stage_id: "gate".into(),
        action: StageAction::Run {
            run: script.clone(),
            cwd: None,
            timeout_secs: 30,
            environments: vec![],
        },
        params: BTreeMap::new(),
        tree: None,
        lock: Some("cargo".into()),
    };
    let p2 = PendingAction {
        task_id: TaskId::new(),
        ..p1.clone()
    };
    let active_counter = Arc::new(AtomicUsize::new(0));
    let r1 = runner.clone();
    let r2 = runner.clone();
    let c1 = active_counter.clone();
    let c2 = active_counter.clone();
    let (res1, res2) = tokio::join!(
        async move {
            c1.fetch_add(1, Ordering::SeqCst);
            let res = r1.execute(&p1).await;
            c1.fetch_sub(1, Ordering::SeqCst);
            res
        },
        async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c2.fetch_add(1, Ordering::SeqCst);
            let res = r2.execute(&p2).await;
            c2.fetch_sub(1, Ordering::SeqCst);
            res
        }
    );
    assert_eq!(res1.exit_code, Some(0), "res1: {res1:?}");
    assert_eq!(res2.exit_code, Some(0), "res2: {res2:?}");
    assert!(
        !overlap_file.exists(),
        "tasks sharing lock: cargo overlapped!"
    );
}

#[test]
fn d16_profile_meet_narrows_and_stage_block_renders_tools_profile() {
    let dir = tempfile::tempdir().unwrap();
    let profiles_dir = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles_dir).unwrap();
    // Create a narrow `review` stage profile: files included, shell off, tasks on_request.
    std::fs::write(
        profiles_dir.join("review.yaml"),
        "name: review\ngroups:\n  files: included\n  shell: off\n  tasks: on_request\n",
    )
    .unwrap();
    // Holder has a wider loadout: files on_request, shell included, tasks included, never: [browser].
    std::fs::write(
        profiles_dir.join("holder.yaml"),
        "name: holder\ngroups:\n  files: on_request\n  shell: included\n  tasks: included\n",
    )
    .unwrap();
    let holder_prof = tools::profiles::load_profile(dir.path(), "holder").unwrap();
    let holder_loadout =
        tools::profiles::resolve_profiles(&[holder_prof], &[], &["browser".into()], 1_000).unwrap();

    let met = meet_stage_profile(dir.path(), &holder_loadout, "review", 2_000).unwrap();
    // files: min(OnRequest, Included) = OnRequest (stage cannot widen holder!)
    assert_eq!(
        met.effective_group_state("files"),
        tools::profiles::GroupState::OnRequest
    );
    // shell: min(Included, Off) = Off (stage narrows holder!)
    assert_eq!(
        met.effective_group_state("shell"),
        tools::profiles::GroupState::Off
    );
    // tasks: min(Included, OnRequest) = OnRequest
    assert_eq!(
        met.effective_group_state("tasks"),
        tools::profiles::GroupState::OnRequest
    );
    assert!(met.never_groups.contains("browser"));

    // Verify `<stage>` block includes `tools_profile` and `extract_stage_tools_profile` parses it.
    let md = r#"---
title: Profiled
status: approved
requires: [done_when]
start: rev
stages:
  rev:
    role: reviewer
    verdict: true
    tools_profile: review
    brief: "Review {{task.title}} in {{tree.path}}. {{#prev}}From {{prev.stage}}: {{prev.note}}{{/prev}}"
    next:
      - { when: accept, to: end }
---
"#;
    let spec = parse_and_validate("profiled", md).unwrap();
    let t = sample_task_for_predicates();
    let block = render_stage_block(
        &t,
        &spec,
        spec.stage("rev").unwrap(),
        &Owner::Agent("rev-1".into()),
        Some(&PrevStage {
            stage: "gate".into(),
            note: Some("green".into()),
            output: None,
        }),
        Some((1, 2)),
    );
    assert!(block.contains("tools_profile=\"review\""));
    assert!(block.contains("verdict=\"true\""));
    assert!(block.contains("round=\"1/2\""));
    assert!(block.contains("Review Pred test in /tmp/wt. From gate: green"));
    assert_eq!(
        extract_stage_tools_profile(&block).as_deref(),
        Some("review")
    );
}

#[test]
fn wire_old_task_and_task_create_json_parse_unchanged() {
    let old_create = serde_json::json!({
        "title": "Legacy task",
        "brief": "no graph fields",
        "owner": { "type": "user" }
    });
    let parsed_create: TaskCreate = serde_json::from_value(old_create).unwrap();
    assert!(parsed_create.graph.is_none());
    assert!(parsed_create.params.is_empty());
    assert!(parsed_create.assign.is_empty());

    let mut t = sample_task_for_predicates();
    t.graph = None;
    t.stage = None;
    t.params.clear();
    t.assign.clear();
    t.rounds.clear();
    t.tree = None;
    let mut v = serde_json::to_value(&t).unwrap();
    let obj = v.as_object_mut().unwrap();
    for k in ["graph", "stage", "params", "assign", "rounds", "tree"] {
        obj.remove(k);
    }
    let parsed_task: Task = serde_json::from_value(v).unwrap();
    assert!(parsed_task.graph.is_none());
    assert!(parsed_task.stage.is_none());
    assert!(parsed_task.params.is_empty());
    assert!(parsed_task.rounds.is_empty());
    assert!(parsed_task.tree.is_none());
}

// ---------------------------------------------------------------------------
// 243 (D) Filing validation, task_update graph/params/assign, D9 off-graph refusals
// ---------------------------------------------------------------------------

#[tokio::test]
async fn d_filing_refuses_missing_required_param_and_unknown_graph_before_any_write() {
    let r = GraphRig::new().await;

    // 1. Built-in `software-feature` requires `repo`: missing param refused BEFORE anything is written.
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Missing repo".into(),
                brief: "Should fail before write".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: Some("done".into()),
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("software-feature".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::new(),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("missing required param 'repo'"),
        "expected missing required param error, got: {err}"
    );
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty(),
        "no task may be written on refused graph filing"
    );
    assert!(
        r.ledger
            .list_items(&crate::types::ItemFilter::default())
            .await
            .unwrap()
            .is_empty(),
        "no Upkeep item may be auto-created on refused graph filing"
    );
    assert!(
        r.ledger.wakes().await.unwrap().is_empty(),
        "no wake may be raised on refused graph filing"
    );

    // 2. Approved `research` override with required param `question`: `task_create(graph: "research")`
    //    without `question` is refused BEFORE anything is written (§3 D check).
    let gstore = GraphStore::new(r.ledger.store.clone());
    let custom_research = r#"---
title: Research (scoped)
description: Research graph requiring an explicit question param.
for: [research]
status: approved
params:
  question: { required: true }
start: research
stages:
  research:
    role: researcher
    brief: "Investigate {{params.question}} for {{task.title}}."
    next:
      - { when: done, to: write_up }
  write_up:
    role: writer
    brief: "Write up {{params.question}}."
    next:
      - { when: done, to: read }
  read:
    role: user
    verdict: true
    brief: "Review write-up for {{params.question}}."
    next:
      - { when: accept, to: end }
      - { when: send_back, to: write_up }
---
Scoped research graph.
"#;
    gstore
        .record_approval(
            "research",
            &crate::graph::file::sha256_hex(custom_research),
            custom_research,
            "user",
            1_700_000_000_000,
        )
        .await
        .unwrap();

    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Investigate latency".into(),
                brief: "Check p99".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: Some("report written".into()),
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("research".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::new(),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("missing required param 'question'"),
        "expected missing required param error for research, got: {err}"
    );
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty(),
        "no task written when research required param is missing"
    );
    assert!(
        r.ledger
            .list_items(&crate::types::ItemFilter::default())
            .await
            .unwrap()
            .is_empty(),
        "no item written when research required param is missing"
    );

    // 3. Unknown graph is refused before anything is written.
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Backlog,
                title: "Bad graph".into(),
                brief: "b".into(),
                owner: Owner::User,
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: None,
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("does-not-exist".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::new(),
            },
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("unknown graph 'does-not-exist'"),
        "expected unknown graph refusal, got: {err}"
    );
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty()
    );

    // 4. Passing `params` or `assign` on a freeform task is refused before anything is written.
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Backlog,
                title: "Freeform with params".into(),
                brief: "b".into(),
                owner: Owner::User,
                reviewer: None,
                parent: None,
                project: None,
                where_: None,
                harness: None,
                external: vec![],
                done_when: None,
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: None,
                params: BTreeMap::from([("repo".into(), "/tmp/r".into())]),
                assign: BTreeMap::new(),
            },
            "user",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(err.contains("freeform"), "got: {err}");
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn d_filing_validates_explicit_assign_end_to_end() {
    let r = GraphRig::new().await;

    // 1. Agent does not hold the assigned role → refused before anything is written.
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Bad role assign".into(),
                brief: "b".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: None,
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("simple".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::from([("reviewer".into(), Owner::Agent("dev-1".into()))]),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("does not hold role reviewer"),
        "expected role check failure, got: {err}"
    );
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty()
    );

    // 2. Out-of-line assign: dev-1 tries to assign dev-2 (peer, not in dev-1's reporting line).
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Out of line".into(),
                brief: "b".into(),
                owner: Owner::Agent("dev-1".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: None,
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("simple".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::from([("doer".into(), Owner::Agent("dev-2".into()))]),
            },
            "agent:dev-1",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("not in dev-1's reporting line"),
        "expected reporting line refusal, got: {err}"
    );
    assert!(
        r.ledger
            .list(&crate::types::TaskFilter::default())
            .await
            .unwrap()
            .is_empty()
    );

    // 3. Unknown role name for graph → refused before write.
    let err = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Unknown role".into(),
                brief: "b".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: None,
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("simple".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::from([("wizard".into(), Owner::Agent("dev-1".into()))]),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("assign names unknown role 'wizard'"),
        "got: {err}"
    );

    // 4. Valid explicit assign in line (`lead` assigns `dev-2` as `doer`, `rev-1` as `reviewer`)
    //    succeeds and routes stage `do` straight to `dev-2`.
    let t = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Todo,
                title: "Explicit assign ok".into(),
                brief: "b".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: Some("done".into()),
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: Some("simple".into()),
                params: BTreeMap::new(),
                assign: BTreeMap::from([
                    ("doer".into(), Owner::Agent("dev-2".into())),
                    ("reviewer".into(), Owner::Agent("rev-1".into())),
                ]),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();
    assert_eq!(t.graph.as_deref(), Some("simple@0"));
    assert_eq!(t.stage.as_deref(), Some("do"));
    assert_eq!(t.owner, Owner::Agent("dev-2".into()));
    assert_eq!(t.assign.get("doer"), Some(&Owner::Agent("dev-2".into())));
    assert_eq!(
        t.assign.get("reviewer"),
        Some(&Owner::Agent("rev-1".into()))
    );
}

#[tokio::test]
async fn d_task_update_accepts_and_validates_graph_params_assign() {
    let mut r = GraphRig::new().await;

    // Create a backlog freeform task, then attach `software-feature` with params + assign.
    let t = r
        .ledger
        .create(
            TaskCreate {
                state: TaskState::Backlog,
                title: "Attach graph on backlog".into(),
                brief: "b".into(),
                owner: Owner::Agent("lead".into()),
                reviewer: None,
                parent: None,
                project: Some("proj".into()),
                where_: None,
                harness: None,
                external: vec![],
                done_when: Some("tests pass".into()),
                attachments: vec![],
                priority: None,
                blockers: vec![],
                accent: None,
                why: None,
                item: None,
                graph: None,
                params: BTreeMap::new(),
                assign: BTreeMap::new(),
            },
            "agent:lead",
            None,
            WakeReason::Assigned,
        )
        .await
        .unwrap();

    // Missing required param `repo` is refused without mutating the task.
    let err = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                graph: Some("software-feature".into()),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap_err();
    assert!(err.contains("missing required param 'repo'"), "got: {err}");
    assert!(r.ledger.get(&t.id).await.unwrap().graph.is_none());

    // Valid attach pins graph, fills default `base`/`check`, and validates `assign`.
    let attached = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                graph: Some("software-feature".into()),
                params: Some(BTreeMap::from([("repo".into(), "/tmp/repo".into())])),
                assign: Some(BTreeMap::from([(
                    "reviewer".into(),
                    Owner::Agent("rev-1".into()),
                )])),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap();
    assert_eq!(attached.graph.as_deref(), Some("software-feature@0"));
    assert_eq!(
        attached.params.get("base").map(String::as_str),
        Some("main")
    );
    assert_eq!(
        attached.params.get("repo").map(String::as_str),
        Some("/tmp/repo")
    );
    assert_eq!(
        attached.assign.get("reviewer"),
        Some(&Owner::Agent("rev-1".into()))
    );

    // Updating a single param merges onto existing params and validates patterns/unknown keys.
    let bad_param = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                params: Some(BTreeMap::from([("bogus".into(), "x".into())])),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        bad_param.contains("unknown param 'bogus'"),
        "got: {bad_param}"
    );

    let updated = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                params: Some(BTreeMap::from([("check".into(), "cargo test".into())])),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        updated.params.get("repo").map(String::as_str),
        Some("/tmp/repo")
    );
    assert_eq!(
        updated.params.get("check").map(String::as_str),
        Some("cargo test")
    );

    // Invalid assign via task_update is refused without mutating.
    let bad_assign = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                assign: Some(BTreeMap::from([(
                    "reviewer".into(),
                    Owner::Agent("dev-1".into()),
                )])),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        bad_assign.contains("does not hold role reviewer"),
        "got: {bad_assign}"
    );

    // Start the task (backlog -> todo): switching graph via task_update is now refused (use task_route).
    let started = r
        .ledger
        .move_to(&t.id, TaskState::Todo, None, None, None, "agent:lead", None)
        .await
        .unwrap();
    assert_eq!(started.stage.as_deref(), Some("prepare"));
    let switch_err = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                graph: Some("simple".into()),
                ..Default::default()
            },
            "agent:lead",
            None,
        )
        .await
        .unwrap_err();
    assert!(switch_err.contains("task_route"), "got: {switch_err}");
}

#[tokio::test]
async fn d_off_graph_move_refusals_per_d9() {
    let mut r = GraphRig::new().await;
    let t = r
        .create_graph_task("simple", BTreeMap::new(), Some("criteria"), "agent:lead")
        .await;
    assert_eq!(t.stage.as_deref(), Some("do"));
    assert_eq!(t.owner, Owner::Agent("dev-1".into()));

    // Check out so dev-1 is in `doing`.
    r.ledger.checkout(&t.id, "s1", "agent:dev-1").await.unwrap();

    // 1. `task_move doing → review` refused with D9 text (not generic freeform move list).
    let err = r
        .ledger
        .move_to(
            &t.id,
            TaskState::Review,
            None,
            None,
            None,
            "agent:dev-1",
            Some("s1"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("this task runs graph simple@0; finish the stage with disposition done"),
        "expected D9 review refusal, got: {err}"
    );

    // 2. `task_move doing → done` refused with D9 off-graph text.
    let err = r
        .ledger
        .move_to(
            &t.id,
            TaskState::Done,
            None,
            Some(crate::types::DoneBecause::CriteriaMet),
            None,
            "agent:dev-1",
            Some("s1"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("this task runs graph simple@0")
            && err.contains("disposition done")
            && err.contains("disposition returned"),
        "expected D9 off-graph refusal for doing -> done, got: {err}"
    );

    // 3. Direct owner/reviewer patch on a started graph task is refused for non-user agents.
    let err = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                owner: Some(Owner::Agent("dev-2".into())),
                ..Default::default()
            },
            "agent:dev-1",
            Some("s1"),
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("task_reassign") && err.contains("disposition returned"),
        "expected D9 owner-patch refusal, got: {err}"
    );

    // Advance cleanly to `check` (verdict stage, state = review, reviewer = rev-1).
    let in_check = r
        .ledger
        .complete_stage_done(&t.id, None, "agent:dev-1", Some("s1"))
        .await
        .unwrap();
    assert_eq!(in_check.stage.as_deref(), Some("check"));
    assert_eq!(in_check.state, TaskState::Review);

    // 4. Reviewer trying raw `task_update(state: doing)` to skip the verdict transition is refused!
    let err = r
        .ledger
        .update(
            &t.id,
            TaskPatch {
                state: Some(TaskState::Doing),
                ..Default::default()
            },
            "agent:rev-1",
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("this task runs graph simple@0")
            && err.contains("verdict accept or send_back")
            && err.contains("skips the graph's transitions"),
        "expected D9 off-graph refusal for review -> doing via task_update, got: {err}"
    );

    // 5. User can still move a graph task directly (D8).
    let closed_by_user = r
        .ledger
        .move_to(&t.id, TaskState::Done, None, None, None, "user", None)
        .await
        .unwrap();
    assert_eq!(closed_by_user.state, TaskState::Done);
    assert_eq!(closed_by_user.stage.as_deref(), Some(STAGE_END));
}
