//! Unit tests for 243 piece (A): file format, D2 validation refusals, built-in
//! round-trips, D3 hashes/pending/pinning, broken-file survival, live-reload
//! watcher, D14 draft/approve/discard + task lifecycle, replicated
//! `graph_versions`, and D15 RPC + tools.

use std::collections::HashSet;
use std::time::Duration;

use kameo::actor::Spawn as _;
use tempfile::TempDir;
use tokio::sync::mpsc;

use crate::graph::builtins::BUILTINS;
use crate::graph::file::{
    FileStatus, GraphSpec, Predicate, graph_path, parse, parse_and_validate,
    parse_and_validate_builtin, render, sha256_hex, to_mermaid,
};
use crate::graph::rpc::GraphsApiServer as _;
use crate::graph::store::GraphStore;
use crate::graph::{
    ApproveGraph, DiscardGraph, DraftGraph, GetGraph, GraphChanged, GraphStatus, Graphs,
    ListGraphs, ResolveGraphForFiling, ResolvePinnedGraph, spawn_watcher,
};
use crate::store::Store;
use crate::types::{Owner, TaskId, TaskState};
use crate::{GetTask, Tasks};

const D1_EXAMPLE: &str = r#"---
title: Software feature
description: Build, gate, review on the same tree, merge, release check.
for: [software, code-change]
status: approved
proposed_by: agent:eng-lead
params:
  repo:  { required: true, pattern: "^/[^\\s]+$" }
  base:  { default: "main", pattern: "^[A-Za-z0-9._/-]+$" }
  check: { default: "just check" }
lock: cargo
cleanup: true
start: prepare
stages:
  prepare:
    action: { worktree: { repo: "{{params.repo}}", ref: "{{params.base}}" } }
    tree: new
    next:
      - { when: exit_ok, to: build }
      - { when: exit_fail, to: manager }
  build:
    role: builder
    tree: { same_as: prepare }
    tools_profile: build
    brief: |
      Build {{task.title}} in {{tree.path}} (branch {{tree.branch}}).
      Done when: {{task.done_when}}. Commit; do not merge. Finish with disposition done.
      {{#prev}}Sent back from {{prev.stage}} (round {{round}}/{{limit}}): {{prev.note}}{{/prev}}
    next:
      - { when: done, to: gate }
  gate:
    action: { run: "{{params.check}}", cwd: tree, timeout: 30m }
    next:
      - { when: exit_ok, to: review }
      - { when: exit_fail, to: build, limit: 2, over: manager }
  review:
    role: reviewer
    verdict: true
    tree: { same_as: prepare }
    tools_profile: review
    brief: |
      Review {{tree.head}} in {{tree.path}} against: {{task.done_when}}.
      The gate passed; its output tail: {{prev.output}}. Do not rebuild.
      Answer with verdict accept or send_back and one note.
    next:
      - { when: accept, to: merge }
      - { when: send_back, to: build, limit: 2, over: manager }
  merge: { role: merger, tree: { same_as: prepare }, brief: "Land the branch.", next: [ { when: done, to: release_check } ] }
  release_check:
    action: { run: "just release-check", cwd: tree, timeout: 20m }
    next:
      - { when: exit_ok, to: end }
      - { when: exit_fail, to: manager }
---
Pick this for a change that adds behaviour and needs a second pair of eyes.
"#;

const SIMPLE_CUSTOM: &str = r#"---
title: Custom flow
description: Do work and review.
for: [custom, ops]
status: draft
start: work
stages:
  work:
    role: doer
    brief: "Do {{task.title}}"
    next:
      - { when: done, to: check }
  check:
    role: reviewer
    verdict: true
    brief: "Check {{task.title}}"
    next:
      - { when: accept, to: end }
      - { when: send_back, to: work }
---
Use for custom ops work.
"#;

async fn test_store(dir: &TempDir) -> Store {
    Store::open(&dir.path().join("tasks.sqlite")).await.unwrap()
}

// ---------------------------------------------------------------------------
// 1. Built-ins & D1 parse / render round trip
// ---------------------------------------------------------------------------

#[test]
fn all_eight_builtins_validate_and_round_trip() {
    assert_eq!(BUILTINS.len(), 8);
    let expected: HashSet<&str> = [
        "freeform",
        "simple",
        "software-fix",
        "software-feature",
        "release",
        "research",
        "content",
        "errand",
    ]
    .into_iter()
    .collect();
    let actual: HashSet<&str> = BUILTINS.iter().map(|b| b.name).collect();
    assert_eq!(actual, expected);

    for b in BUILTINS {
        let parsed = parse_and_validate_builtin(b.name, b.text)
            .unwrap_or_else(|e| panic!("builtin '{}' failed: {e}", b.name));
        let rendered = render(&parsed);
        let reparsed = parse_and_validate_builtin(b.name, &rendered)
            .unwrap_or_else(|e| panic!("builtin '{}' round-trip failed: {e}\n{rendered}", b.name));
        assert_eq!(
            parsed, reparsed,
            "builtin '{}' did not round-trip identically",
            b.name
        );
        assert!(
            !parsed.description.trim().is_empty(),
            "builtin '{}' must have a description",
            b.name
        );
        assert!(
            !parsed.body.trim().is_empty(),
            "builtin '{}' must have body prose explaining when to pick it",
            b.name
        );
        for st in &parsed.stages {
            if st.role.is_some() {
                assert!(
                    st.brief.as_deref().is_some_and(|s| !s.trim().is_empty()),
                    "builtin '{}' role stage '{}' must have a non-empty brief (243 D17)",
                    b.name,
                    st.id
                );
            }
        }
        let mermaid = to_mermaid(&parsed);
        assert!(mermaid.starts_with("stateDiagram-v2\n"));
    }
}

#[test]
fn d1_example_parses_validates_and_round_trips() {
    let spec = parse_and_validate("software-feature", D1_EXAMPLE).unwrap();
    assert_eq!(spec.title, "Software feature");
    assert_eq!(spec.lock.as_deref(), Some("cargo"));
    assert_eq!(spec.stages.len(), 6);
    assert_eq!(
        spec.stage("build").unwrap().tools_profile.as_deref(),
        Some("build")
    );
    assert_eq!(
        spec.stage("review").unwrap().tools_profile.as_deref(),
        Some("review")
    );
    assert!(spec.stage("review").unwrap().verdict);

    let rendered = render(&spec);
    let reparsed = parse_and_validate("software-feature", &rendered).unwrap();
    assert_eq!(spec, reparsed);
}

// ---------------------------------------------------------------------------
// 2. D2 validation refusals (every bullet tested with exact reason)
// ---------------------------------------------------------------------------

#[test]
fn d2_refuses_unknown_front_matter_key() {
    let text = "---\ntitle: Bad\nbogus_key: 1\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    let err = parse_and_validate("bad", text).unwrap_err();
    assert!(
        err.contains("front matter:") && err.contains("bogus_key"),
        "got: {err}"
    );
}

#[test]
fn d2_refuses_profile_instead_of_tools_profile() {
    let text = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, profile: coding, next: [{ when: done, to: end }] }\n---\n";
    let err = parse_and_validate("bad", text).unwrap_err();
    assert!(
        err.contains("front matter:") && err.contains("profile"),
        "got: {err}"
    );
}

#[test]
fn d2_refuses_overriding_freeform() {
    let err = parse_and_validate("freeform", SIMPLE_CUSTOM).unwrap_err();
    assert_eq!(err, "freeform is built-in and cannot be overridden");
}

#[test]
fn d2_refuses_unknown_start_stage() {
    let text = "---\ntitle: Bad\nrequires: [done_when]\nstart: missing\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    let err = parse_and_validate("bad", text).unwrap_err();
    assert_eq!(err, "start: unknown stage 'missing'");
}

#[test]
fn d2_refuses_unknown_transition_target() {
    let text = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: nowhere }] }\n---\n";
    let err = parse_and_validate("bad", text).unwrap_err();
    assert_eq!(
        err,
        "stage 'a': transition target 'nowhere' is not a stage, 'end' or 'manager'"
    );
}

#[test]
fn d2_refuses_unknown_over_target() {
    let text = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }, { when: checks_done, to: a, limit: 2, over: alien }] }\n---\n";
    let err = parse_and_validate("bad", text).unwrap_err();
    assert_eq!(
        err,
        "stage 'a': over target 'alien' is not a stage, 'manager' or 'user'"
    );
}

#[test]
fn d2_refuses_unreachable_stage_from_start() {
    let text = r#"---
title: Bad
requires: [done_when]
start: a
stages:
  a: { role: doer, next: [{ when: done, to: end }] }
  orphan: { role: doer, next: [{ when: done, to: end }] }
---
"#;
    let err = parse_and_validate("bad", text).unwrap_err();
    assert_eq!(err, "stage 'orphan': unreachable from start");
}

#[test]
fn d2_refuses_stage_that_cannot_reach_end() {
    let text = r#"---
title: Bad
requires: [done_when]
start: a
stages:
  a:
    role: doer
    next:
      - { when: done, to: end }
      - { when: checks_done, to: trap }
  trap:
    role: doer
    next:
      - { when: done, to: manager }
---
"#;
    let err = parse_and_validate("bad", text).unwrap_err();
    assert_eq!(err, "stage 'trap': cannot reach 'end'");
}

#[test]
fn d2_refuses_stage_with_both_or_neither_role_and_action() {
    let neither = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { next: [{ when: always, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", neither).unwrap_err(),
        "stage 'a': must specify exactly one of role or action"
    );

    let both = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, action: cleanup, next: [{ when: always, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", both).unwrap_err(),
        "stage 'a': cannot specify both role and action"
    );
}

#[test]
fn d2_refuses_verdict_without_role() {
    let text = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { action: cleanup, verdict: true, next: [{ when: exit_ok, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", text).unwrap_err(),
        "stage 'a': verdict requires a role"
    );
}

#[test]
fn d2_refuses_illegal_when_predicates_for_stage_kind() {
    let exit_on_role = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, next: [{ when: exit_ok, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", exit_on_role).unwrap_err(),
        "stage 'a': predicate 'exit_ok' is only valid on action stages"
    );

    let done_on_action = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { action: cleanup, next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", done_on_action).unwrap_err(),
        "stage 'a': predicate 'done' is only valid on non-verdict role stages"
    );

    let done_on_verdict = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: reviewer, verdict: true, next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", done_on_verdict).unwrap_err(),
        "stage 'a': predicate 'done' is only valid on non-verdict role stages"
    );

    let accept_without_verdict = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, next: [{ when: accept, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", accept_without_verdict).unwrap_err(),
        "stage 'a': predicate 'accept' is only valid on verdict role stages"
    );

    let checks_on_action = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { action: cleanup, next: [{ when: checks_done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", checks_on_action).unwrap_err(),
        "stage 'a': predicate 'checks_done' is only valid on role stages"
    );

    let approve_on_non_user = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: reviewer, verdict: true, next: [{ when: approve, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", approve_on_non_user).unwrap_err(),
        "stage 'a': predicate 'approve' is only valid on role 'user' stages"
    );
}

#[test]
fn d2_refuses_unknown_template_variables() {
    let bad_var = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, brief: 'Run {{secret.token}}', next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", bad_var).unwrap_err(),
        "stage 'a': unknown template variable '{{secret.token}}'"
    );

    let undeclared_param = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, brief: 'Use {{params.missing}}', next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", undeclared_param).unwrap_err(),
        "stage 'a': unknown template variable '{{params.missing}}'"
    );

    let bad_action_var = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { action: { run: 'echo {{task.title}}' }, next: [{ when: exit_ok, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", bad_action_var).unwrap_err(),
        "stage 'a': unknown template variable '{{task.title}}' in action (only params.<name> allowed)"
    );
}

#[test]
fn d2_refuses_tree_same_as_not_dominating() {
    // `merge` can be reached via `start -> fast -> merge` bypassing `prep`.
    let text = r#"---
title: Bad
requires: [done_when]
start: decide
stages:
  decide:
    role: doer
    next:
      - { when: { set: done_when }, to: prep }
      - { when: done, to: merge }
  prep:
    role: doer
    tree: new
    next:
      - { when: done, to: merge }
  merge:
    role: merger
    tree: { same_as: prep }
    next:
      - { when: done, to: end }
---
"#;
    assert_eq!(
        parse_and_validate("bad", text).unwrap_err(),
        "stage 'merge': tree.same_as stage 'prep' does not precede it on every path"
    );
}

#[test]
fn d2_defaults_back_edge_limit_to_two_and_exempts_user_role() {
    let spec: GraphSpec = parse_and_validate("custom", SIMPLE_CUSTOM).unwrap();
    let check = spec.stage("check").unwrap();
    let back = check
        .next
        .iter()
        .find(|t| t.when == vec![Predicate::SendBack])
        .unwrap();
    assert_eq!(back.limit, Some(2));
    assert_eq!(back.over.as_deref(), Some("manager"));

    // User stage back-edge has no default limit (D5).
    let research =
        parse_and_validate_builtin("research", crate::graph::builtins::RESEARCH_MD).unwrap();
    let read = research.stage("read").unwrap();
    let user_back = read
        .next
        .iter()
        .find(|t| t.when == vec![Predicate::SendBack])
        .unwrap();
    assert_eq!(user_back.limit, None);
}

#[test]
fn d2_refuses_bad_role_param_names_and_invalid_regex() {
    let bad_role = "---\ntitle: Bad\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: Bad_Role, next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", bad_role).unwrap_err(),
        "stage 'a': invalid role name 'Bad_Role' (expected [a-z][a-z0-9-]{0,31})"
    );

    let bad_param = "---\ntitle: Bad\nrequires: [done_when]\nparams:\n  bad_param: { default: x }\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    assert_eq!(
        parse_and_validate("bad", bad_param).unwrap_err(),
        "param 'bad_param': invalid param name (expected [a-z][a-z0-9-]{0,31})"
    );

    let bad_regex = "---\ntitle: Bad\nrequires: [done_when]\nparams:\n  repo: { pattern: '[unclosed' }\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    let err = parse_and_validate("bad", bad_regex).unwrap_err();
    assert!(
        err.starts_with("param 'repo': invalid pattern:"),
        "got: {err}"
    );
}

#[test]
fn d2_enforces_closing_rule() {
    // No verdict stage and no `requires: [done_when]` → refused.
    let no_verdict = "---\ntitle: Bad\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    let err = parse_and_validate("bad", no_verdict).unwrap_err();
    assert!(err.starts_with("closing rule:"), "got: {err}");

    // Verdict stage with SAME role as first role stage → refused (self-review rule).
    let self_verdict = r#"---
title: Bad
start: a
stages:
  a: { role: builder, next: [{ when: done, to: b }] }
  b: { role: builder, verdict: true, next: [{ when: accept, to: end }] }
---
"#;
    let err = parse_and_validate("bad", self_verdict).unwrap_err();
    assert!(err.starts_with("closing rule:"), "got: {err}");

    // Adding `requires: [done_when]` satisfies the closing rule.
    let with_req = "---\ntitle: Ok\nrequires: [done_when]\nstart: a\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n";
    assert!(parse_and_validate("ok", with_req).is_ok());
}

// ---------------------------------------------------------------------------
// 3. Live-reload watcher sees edit within 1 s (§3 Checks)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_reload_watcher_sees_edit_within_one_second() {
    let tmp = TempDir::new().unwrap();
    let store = test_store(&tmp).await;
    let (tx, mut rx) = mpsc::unbounded_channel::<GraphChanged>();
    let state = Graphs::load(
        tmp.path().to_path_buf(),
        GraphStore::new(store),
        Some(tx),
        None,
    )
    .await
    .unwrap();
    let actor = Graphs::spawn(state);
    let _watcher = spawn_watcher(tmp.path(), actor.clone()).unwrap();

    // Give the OS watcher a brief moment to settle, then write a new graph file.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let path = graph_path(tmp.path(), "live-test");
    std::fs::write(&path, SIMPLE_CUSTOM).unwrap();

    let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("watcher should fire within 1 second")
        .expect("channel open");
    assert_eq!(ev.name, "live-test");

    let detail = actor
        .ask(GetGraph {
            name: "live-test".into(),
            version: None,
        })
        .await
        .unwrap();
    assert_eq!(detail.summary.status, GraphStatus::Draft);
}

// ---------------------------------------------------------------------------
// 4. D3 hand-edited `status: approved` is pending; filing pins previous version
// 5. D2 broken file refuses new filings while pinned tasks keep running
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hand_edited_approved_is_pending_and_broken_keeps_pinned_version() {
    let tmp = TempDir::new().unwrap();
    let store = test_store(&tmp).await;
    let mut g = Graphs::load(tmp.path().to_path_buf(), GraphStore::new(store), None, None)
        .await
        .unwrap();

    // Draft + approve v1.
    let res = g
        .draft("ops-flow", SIMPLE_CUSTOM, false, "agent:lead")
        .await
        .unwrap();
    assert_eq!(res.status, GraphStatus::Draft);
    assert!(g.resolve_for_filing("ops-flow").is_err());

    let approved = g.approve("ops-flow", "user").await.unwrap();
    assert_eq!(approved.summary.status, GraphStatus::Approved);
    assert_eq!(approved.summary.latest_version, Some(1));
    assert_eq!(approved.version, Some(1));
    assert!(!approved.summary.pending_edit);
    assert!(approved.summary.proposed_by.is_none());
    let parsed_on_disk = parse("ops-flow", &approved.text).unwrap();
    assert_eq!(parsed_on_disk.status, FileStatus::Approved);
    assert!(parsed_on_disk.proposed_by.is_none());

    // Filing now pins ops-flow@1.
    let pinned_v1 = g.resolve_for_filing("ops-flow").unwrap();
    assert_eq!(pinned_v1.pin, "ops-flow@1");
    assert_eq!(pinned_v1.version, Some(1));

    // Hand-edit the file while keeping `status: approved`! Hash differs -> Pending.
    let edited = approved
        .text
        .replace("Do work and review.", "Hand-edited description.");
    assert!(edited.contains("status: approved"));
    assert_ne!(sha256_hex(&edited), approved.sha256);
    std::fs::write(graph_path(tmp.path(), "ops-flow"), &edited).unwrap();
    g.reconcile(false).await.unwrap();

    let after_edit = g.get("ops-flow", None).await.unwrap();
    assert_eq!(after_edit.summary.status, GraphStatus::Pending);
    assert!(after_edit.summary.pending_edit);
    assert_eq!(after_edit.summary.latest_version, Some(1));
    assert!(
        after_edit
            .pending_diff
            .as_deref()
            .unwrap()
            .contains("Hand-edited description.")
    );

    // A task filed meanwhile STILL pins the previous approved version v1 (D3, §3 Checks).
    let filed_while_pending = g.resolve_for_filing("ops-flow").unwrap();
    assert_eq!(filed_while_pending.pin, "ops-flow@1");
    assert_eq!(filed_while_pending.spec.description, "Do work and review.");

    // Break the file on disk -> status Broken; new filings refused with exact reason;
    // existing tasks pinned to `ops-flow@1` still resolve cleanly!
    std::fs::write(
        graph_path(tmp.path(), "ops-flow"),
        "---\ntitle: Broken\nstart: missing\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n",
    )
    .unwrap();
    g.reconcile(false).await.unwrap();

    let broken = g.get("ops-flow", None).await.unwrap();
    assert_eq!(broken.summary.status, GraphStatus::Broken);
    assert_eq!(
        broken.summary.error.as_deref(),
        Some("start: unknown stage 'missing'")
    );
    let filing_err = g.resolve_for_filing("ops-flow").unwrap_err();
    assert!(
        filing_err.contains("start: unknown stage 'missing'"),
        "got: {filing_err}"
    );
    let still_running = g.resolve_pinned("ops-flow@1").await.unwrap();
    assert_eq!(still_running.pin, "ops-flow@1");
    assert_eq!(still_running.spec.description, "Do work and review.");

    // Brand-new file written by hand with `status: approved` and no DB row is Pending, not Approved.
    let hand_new = SIMPLE_CUSTOM.replace("status: draft", "status: approved");
    std::fs::write(graph_path(tmp.path(), "sneaky"), &hand_new).unwrap();
    g.reconcile(false).await.unwrap();
    let sneaky = g.get("sneaky", None).await.unwrap();
    assert_eq!(sneaky.summary.status, GraphStatus::Pending);
    assert!(g.resolve_for_filing("sneaky").is_err());
}

// ---------------------------------------------------------------------------
// 6. D14 draft / approve / discard + approval task lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn draft_approve_and_discard_drive_approval_task_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let r = crate::ledger::tests::rig().await;
    let store = r.ledger.store.clone();
    let tasks_actor = Tasks::spawn(Tasks {
        ledger: r.ledger,
        escalations: Default::default(),
        action_runner: Default::default(),
    });
    let mut g = Graphs::load(
        tmp.path().to_path_buf(),
        GraphStore::new(store),
        None,
        Some(tasks_actor.clone()),
    )
    .await
    .unwrap();

    // Invalid draft writes NOTHING and returns the error.
    let bad = g
        .draft(
            "bad-one",
            "---\ntitle: Bad\nstart: nope\nstages:\n  a: { role: doer, next: [{ when: done, to: end }] }\n---\n",
            false,
            "agent:eng-lead",
        )
        .await;
    assert!(bad.is_err());
    assert!(!graph_path(tmp.path(), "bad-one").exists());

    // Valid draft writes file + creates `Approve graph ...` task owned by user.
    let drafted = g
        .draft("deploy", SIMPLE_CUSTOM, false, "agent:eng-lead")
        .await
        .unwrap();
    assert_eq!(drafted.status, GraphStatus::Draft);
    let tid = drafted.task_id.clone().expect("approval task created");
    let task = tasks_actor.ask(GetTask(TaskId(tid.clone()))).await.unwrap();
    assert_eq!(task.owner, Owner::User);
    assert_eq!(task.state, TaskState::Todo);
    assert!(task.title.starts_with("Approve graph deploy"));
    assert!(task.brief.contains("```mermaid"));

    // Approve closes the task `done` and creates v1.
    let approved = g.approve("deploy", "user").await.unwrap();
    assert_eq!(approved.version, Some(1));
    let task_after = tasks_actor.ask(GetTask(TaskId(tid))).await.unwrap();
    assert_eq!(task_after.state, TaskState::Done);

    // Re-drafting without `replace: true` is refused.
    let dup = g
        .draft("deploy", SIMPLE_CUSTOM, false, "agent:eng-lead")
        .await;
    assert!(dup.is_err());

    // Re-drafting with `replace: true` writes a pending edit + new approval task;
    // discarding reverts to v1 and cancels the new approval task.
    let edited_text = SIMPLE_CUSTOM.replace("Do work and review.", "Updated flow.");
    let drafted2 = g
        .draft("deploy", &edited_text, true, "agent:eng-lead")
        .await
        .unwrap();
    assert_eq!(drafted2.status, GraphStatus::Pending);
    let tid2 = drafted2.task_id.clone().expect("second approval task");

    let discarded = g.discard("deploy").await.unwrap();
    assert_eq!(discarded.action, "reverted");
    assert_eq!(discarded.cancelled_task_id.as_deref(), Some(tid2.as_str()));
    let task2 = tasks_actor.ask(GetTask(TaskId(tid2))).await.unwrap();
    assert_eq!(task2.state, TaskState::Cancelled);
    let after_revert = g.get("deploy", None).await.unwrap();
    assert_eq!(after_revert.summary.status, GraphStatus::Approved);
    assert!(!after_revert.summary.pending_edit);

    // Drafting a brand-new graph and discarding it deletes the file and cancels the task.
    let d3 = g
        .draft("ephemeral", SIMPLE_CUSTOM, false, "agent:eng-lead")
        .await
        .unwrap();
    let tid3 = d3.task_id.clone().unwrap();
    let disc3 = g.discard("ephemeral").await.unwrap();
    assert_eq!(disc3.action, "deleted");
    assert!(!graph_path(tmp.path(), "ephemeral").exists());
    let task3 = tasks_actor.ask(GetTask(TaskId(tid3))).await.unwrap();
    assert_eq!(task3.state, TaskState::Cancelled);
}

// ---------------------------------------------------------------------------
// 7. Replicated `graph_versions` satisfies `replica::attach` and syncs across nodes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn graph_versions_replicates_via_replica_attach() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let store_a = Store::open(&dir_a.path().join("tasks.sqlite"))
        .await
        .unwrap()
        .with_hlc_origin("node-a");
    let store_b = Store::open(&dir_b.path().join("tasks.sqlite"))
        .await
        .unwrap()
        .with_hlc_origin("node-b");

    let eng_a = replica::Engine::open(&dir_a.path().join("replica.sqlite"))
        .await
        .unwrap();
    let eng_b = replica::Engine::open(&dir_b.path().join("replica.sqlite"))
        .await
        .unwrap();

    let handle_a = crate::attach_replica(&eng_a, &store_a).await.unwrap();
    let _handle_b = crate::attach_replica(&eng_b, &store_b).await.unwrap();

    let mut feed_a = handle_a.subscribe();

    let mut ga = Graphs::load(
        dir_a.path().to_path_buf(),
        GraphStore::new(store_a.clone()),
        None,
        None,
    )
    .await
    .unwrap();
    ga.draft("sync-flow", SIMPLE_CUSTOM, false, "agent:lead")
        .await
        .unwrap();
    ga.approve("sync-flow", "user").await.unwrap();

    handle_a.flush().await.unwrap();
    let batch = tokio::time::timeout(Duration::from_secs(2), feed_a.recv())
        .await
        .expect("replica batch emitted")
        .unwrap();
    assert!(
        batch.changes.iter().any(|c| c.table == "graph_versions"),
        "expected graph_versions change in batch: {:?}",
        batch.changes
    );

    eng_b.apply(&batch).await.unwrap();

    let gb = Graphs::load(
        dir_b.path().to_path_buf(),
        GraphStore::new(store_b.clone()),
        None,
        None,
    )
    .await
    .unwrap();
    let pinned = gb.resolve_pinned("sync-flow@1").await.unwrap();
    assert_eq!(pinned.pin, "sync-flow@1");
    assert_eq!(pinned.spec.title, "Custom flow");
}

// ---------------------------------------------------------------------------
// 8. GraphsApi RPC owner-only enforcement & round-trip
// ---------------------------------------------------------------------------

#[tokio::test]
async fn graphs_api_rpc_list_get_and_owner_only_approve_discard() {
    let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
    let tmp = TempDir::new().unwrap();
    let store = test_store(&tmp).await;
    let state = Graphs::load(tmp.path().to_path_buf(), GraphStore::new(store), None, None)
        .await
        .unwrap();
    let actor = Graphs::spawn(state);
    actor.register(crate::graph::GRAPHS_ACTOR).unwrap();

    let rt = runtime::Runtime::new(figment::Figment::new(), tmp.path().to_path_buf());
    let server = rpc_core::Server::new(rt);

    // List all built-ins & filter by `for: software`.
    let all = server.graphs_list(None).await.unwrap();
    assert_eq!(all.len(), 8);
    let sw = server.graphs_list(Some("software".into())).await.unwrap();
    assert_eq!(sw.len(), 3);
    assert!(sw.iter().any(|g| g.name == "software-fix"));
    assert!(sw.iter().any(|g| g.name == "software-feature"));
    assert!(sw.iter().any(|g| g.name == "release"));

    // Get built-in with mermaid picture.
    let sf = server
        .graphs_get("software-feature".into(), None)
        .await
        .unwrap();
    assert_eq!(sf.summary.status, GraphStatus::Builtin);
    assert_eq!(sf.stages.len(), 6);
    assert!(sf.mermaid.as_deref().unwrap().contains("prepare --> build"));

    // Draft a graph, verify non-owner/no-peer extension is refused on approve & discard.
    actor
        .ask(DraftGraph {
            name: "rpc-flow".into(),
            text: SIMPLE_CUSTOM.into(),
            replace: false,
            proposed_by: "agent:lead".into(),
        })
        .await
        .unwrap();

    let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
    let mut guest_ext = jsonrpsee::Extensions::new();
    guest_ext.insert(guest_peer);
    let err = server
        .graphs_approve(&guest_ext, "rpc-flow".into())
        .await
        .unwrap_err();
    assert_eq!(err.code(), rpc_core::UNAUTHORIZED);

    let err_d = server
        .graphs_discard(&guest_ext, "rpc-flow".into())
        .await
        .unwrap_err();
    assert_eq!(err_d.code(), rpc_core::UNAUTHORIZED);

    // Internal peer (not direct owner press, no approval service) is also refused.
    let mut internal_ext = jsonrpsee::Extensions::new();
    internal_ext.insert(rpc_core::RpcPeer::internal());
    let err_int = server
        .graphs_approve(&internal_ext, "rpc-flow".into())
        .await
        .unwrap_err();
    assert_eq!(err_int.code(), rpc_core::UNAUTHORIZED);

    // Direct owner press (`RpcPeer::open()`) succeeds.
    let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
    let mut owner_ext = jsonrpsee::Extensions::new();
    owner_ext.insert(owner_peer);
    let approved = server
        .graphs_approve(&owner_ext, "rpc-flow".into())
        .await
        .unwrap();
    assert_eq!(approved.summary.status, GraphStatus::Approved);
    assert_eq!(approved.version, Some(1));

    // Actor messages work cleanly too.
    let listed = actor
        .ask(ListGraphs {
            for_tag: Some("ops".into()),
        })
        .await
        .unwrap();
    assert!(listed.iter().any(|g| g.name == "rpc-flow"));
    let _ = actor
        .ask(ResolveGraphForFiling {
            name: "rpc-flow".into(),
        })
        .await
        .unwrap();
    let _ = actor
        .ask(ResolvePinnedGraph {
            pin: "rpc-flow@1".into(),
        })
        .await
        .unwrap();

    // Propose an edit and discard via owner RPC.
    actor
        .ask(DraftGraph {
            name: "rpc-flow".into(),
            text: SIMPLE_CUSTOM.replace("Do work and review.", "Edit 2."),
            replace: true,
            proposed_by: "agent:lead".into(),
        })
        .await
        .unwrap();
    let disc = server
        .graphs_discard(&owner_ext, "rpc-flow".into())
        .await
        .unwrap();
    assert_eq!(disc.action, "reverted");

    // Clean up actor registration for any other test in the binary.
    let _ = actor
        .ask(ApproveGraph {
            name: "nonexistent".into(),
            approved_by: "user".into(),
        })
        .await;
    let _ = actor
        .ask(DiscardGraph {
            name: "nonexistent".into(),
        })
        .await;
    actor.kill();
    kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(crate::graph::GRAPHS_ACTOR);
}

#[tokio::test]
async fn graph_tools_list_get_and_draft_round_trip() {
    use crate::graph::tools::{
        GraphDraftArgs, GraphDraftTool, GraphGetArgs, GraphGetTool, GraphListArgs, GraphListTool,
    };
    use ::tools::{Tool as _, ToolCx};

    let _lock = crate::tests::GLOBAL_ACTOR_LOCK.lock().await;
    let tmp = TempDir::new().unwrap();
    let r = crate::ledger::tests::rig().await;
    let store = r.ledger.store.clone();
    let tasks_actor = Tasks::spawn(Tasks {
        ledger: r.ledger,
        escalations: Default::default(),
        action_runner: Default::default(),
    });
    tasks_actor.register(crate::TASKS_ACTOR).unwrap();

    let state = Graphs::load(
        tmp.path().to_path_buf(),
        GraphStore::new(store),
        None,
        Some(tasks_actor.clone()),
    )
    .await
    .unwrap();
    let graphs_actor = Graphs::spawn(state);
    graphs_actor.register(crate::graph::GRAPHS_ACTOR).unwrap();

    let cx = ToolCx {
        session: runtime::SessionId::new(),
        call_id: "c1".into(),
        quiet: false,
        resources: ::tools::SessionResources::durable_arc(tmp.path()),
        cancel: ::tools::CancellationToken::new(),
        promote_after: None,
    };

    // graph_list
    let list_out = GraphListTool
        .call(
            GraphListArgs {
                for_tag: Some("research".into()),
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!list_out.is_error, "{}", list_out.content);
    assert!(list_out.content.contains("research"));

    // graph_get
    let get_out = GraphGetTool
        .call(
            GraphGetArgs {
                name: "simple".into(),
                version: None,
            },
            cx.clone(),
        )
        .await
        .unwrap();
    assert!(!get_out.is_error, "{}", get_out.content);
    assert!(get_out.content.contains("stateDiagram-v2"));

    // graph_draft with unknown session fails closed.
    let draft_unknown = GraphDraftTool
        .call(
            GraphDraftArgs {
                name: "tool-flow".into(),
                text: SIMPLE_CUSTOM.into(),
                replace: false,
            },
            cx,
        )
        .await
        .unwrap();
    assert!(draft_unknown.is_error);

    graphs_actor.kill();
    tasks_actor.kill();
    let mut reg = kameo::registry::ACTOR_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    reg.remove(crate::graph::GRAPHS_ACTOR);
    reg.remove(crate::TASKS_ACTOR);
}
