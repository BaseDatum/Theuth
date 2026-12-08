//! Round 6 / Blocking 2: with `schedule.pause_all_allow_manual_fire = true` and `pause_all`
//! ON, the agent-reachable `autoresearch_control(op="run_once")` -> `ControlOp::RunOnce` ->
//! `schedule_file::fire` -> `schedule::Fire` path must be refused with `PAUSED_ERROR`, record
//! zero schedule runs, and NEVER mark any session owner-driven, while the owner RPC
//! `RoutinesApiServer::fire_schedule` (`schedule::OwnerFire`) runs and marks its session
//! owner-driven.
//!
//! Its own binary: registers `AGENT_ACTOR`, `SCHEDULE_ACTOR`, and `AUTORESEARCH_ACTOR`,
//! which live in the process-wide kameo registry and must not collide with parallel `--lib`
//! unit tests.

use autoresearch::store::StudyRecord;
use autoresearch::{
    AUTORESEARCH_ACTOR, AutoresearchPlugin, By, Control, ControlOp, DIR, Store, Studies, StudySpec,
    StudyState,
};
use figment::providers::Serialized;
use runtime::{Plugin as _, Runtime, SessionId};
use schedule::rpc::RoutinesApiServer as _;

const MODELS: &str = r#"{"testp":{"id":"testp","name":"T","models":{
    "plain":{"id":"plain","name":"plain","limit":{"context":100000,"output":4096}}}}}"#;

#[tokio::test]
async fn round6_autoresearch_run_once_blocked_while_owner_fire_schedule_runs_when_paused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("models.json"), MODELS).unwrap();

    // Seed both the study's routine and an owner manual routine.
    let sched_dir = dir.path().join(schedule::DIR);
    std::fs::create_dir_all(&sched_dir).unwrap();
    std::fs::write(
        sched_dir.join("autoresearch-r6pause.md"),
        "---\nevery: 1h\n---\nrun one study experiment\n",
    )
    .unwrap();
    std::fs::write(
        sched_dir.join("owner-manual-r6.md"),
        "---\nevery: 1h\n---\nowner manual routine\n",
    )
    .unwrap();

    // Seed a running study in autoresearch.sqlite before starting AutoresearchPlugin.
    let study_session = SessionId::new();
    let origin_session = SessionId::new();
    {
        let root = dir.path().join(DIR);
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root).await.unwrap();
        let mut rec = StudyRecord::new(
            StudySpec {
                slug: "r6pause".into(),
                goal: "faster".into(),
                repo: dir.path().display().to_string(),
                ..StudySpec::default()
            },
            Some(origin_session),
        );
        rec.state = StudyState::Running;
        rec.base_sha = Some("base0000".into());
        rec.worktree = Some(dir.path().display().to_string());
        rec.schedule = Some("autoresearch-r6pause".into());
        rec.session = Some(study_session);
        rec.started_at = Some(chrono::Utc::now().to_rfc3339());
        store.create_study(&rec).await.unwrap();
    }

    let figment = figment::Figment::new().merge(Serialized::defaults(serde_json::json!({
        "schedule": { "pause_all_allow_manual_fire": true }
    })));
    let rt = Runtime::new(figment, dir.path().to_path_buf());

    // Engage pause_all BEFORE starting SchedulePlugin and Agents so nothing fires on boot.
    rt.pause_all_gate()
        .set(runtime::PauseAll::active(1_000, "test-engine"))
        .unwrap();

    let agents = agent::spawn_engine_agents(rt.clone(), Default::default(), None).await;
    agents.register(agent::AGENT_ACTOR).unwrap();
    Box::new(schedule::SchedulePlugin).start(&rt).await.unwrap();
    Box::new(AutoresearchPlugin).start(&rt).await.unwrap();

    let sched_ref = kameo::actor::ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
        .unwrap()
        .expect("SCHEDULE_ACTOR registered");
    let studies_ref = kameo::actor::ActorRef::<Studies>::lookup(AUTORESEARCH_ACTOR)
        .unwrap()
        .expect("AUTORESEARCH_ACTOR registered");

    // 1. Agent-reachable `ControlOp::RunOnce` (both `By::Model` and `By::User`) must be
    //    refused with `PAUSED_ERROR`, record 0 schedule runs, and NEVER mark any session
    //    owner-driven.
    for by in [By::Model, By::User] {
        let err = studies_ref
            .ask(Control {
                slug: "r6pause".into(),
                op: ControlOp::RunOnce,
                by,
            })
            .await
            .expect_err("autoresearch ControlOp::RunOnce must be refused while paused even with allow_manual_fire=true");
        assert!(
            runtime::is_paused_error(&err.to_string()),
            "expected PAUSED_ERROR from autoresearch RunOnce ({by:?}), got: {err}"
        );
    }
    assert!(
        !rt.is_owner_driven(study_session),
        "autoresearch study session must NOT be marked owner-driven"
    );
    assert!(
        !dir.path()
            .join(runtime::pause_all::PAUSE_ALL_OWNER_TREES_FILE)
            .exists(),
        "autoresearch RunOnce must NOT mint an owner-driven tree while paused"
    );
    let study_runs = sched_ref
        .ask(schedule::History {
            name: "autoresearch-r6pause".into(),
            limit: 10,
        })
        .await
        .unwrap();
    assert!(
        study_runs.is_empty(),
        "autoresearch RunOnce must record 0 schedule runs while paused, got: {study_runs:?}"
    );

    // 2. Owner RPC `fire_schedule` (`schedule::OwnerFire`) runs and marks its session
    //    owner-driven while paused.
    let rpc_server = rpc_core::Server::new(rt.clone());
    let owner_sid = rpc_server
        .fire_schedule("owner-manual-r6".into())
        .await
        .expect("owner RPC fire_schedule must succeed while paused with allow_manual_fire=true");
    assert!(
        rt.is_owner_driven(owner_sid),
        "owner RPC fire_schedule session must be marked owner-driven while paused"
    );

    studies_ref.kill();
    sched_ref.kill();
    agents.kill();
    rt.shutdown.cancel();
}
