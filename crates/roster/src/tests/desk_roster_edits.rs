//! Root `theuth` desk `agent_put` policy, `reports_to` cycle/existence validation,
//! RPC round-trip persistence, UTF-8 preservation, and desk manual template tests.

use super::*;
use crate::rpc::BoardsApiServer as _;
use crate::tools::{
    AgentProposeArgs, AgentProposeTool, AgentPutArgs, AgentPutTool, AgentsListArgs, AgentsListTool,
};
use ::tools::{Retention, SessionResources, Tool as _, ToolCx};

/// Drop guard that always unregisters `ROSTER_ACTOR` (plus any spawned
/// `AGENT_ACTOR` / `SCHEDULE_ACTOR`), kills the actors, and removes the
/// temporary data directory — even if an assertion panics.
struct Harness {
    data: PathBuf,
    rt: Runtime,
    shared: Arc<Shared>,
    store: store::Store,
    actor: ActorRef<Roster>,
    agents: Option<ActorRef<agent::Agents>>,
    schedule: Option<ActorRef<schedule::Schedule>>,
}

impl Harness {
    async fn start(tag: &str, initial: &[(&str, &str)]) -> Self {
        let data = tmp(tag);
        let dir = data.join(file::DIR);
        for (name, content) in initial {
            std::fs::write(dir.join(format!("{name}.md")), content).unwrap();
        }
        let rt = Runtime::new(figment::Figment::new(), data.clone());
        let r = roster_on(rt.clone(), &data).await;
        let shared = r.shared.clone();
        let store = r.store.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();
        Self {
            data,
            rt,
            shared,
            store,
            actor,
            agents: None,
            schedule: None,
        }
    }

    async fn ensure_agents(&mut self) -> ActorRef<agent::Agents> {
        if let Some(a) = &self.agents {
            return a.clone();
        }
        let agents = agent::spawn_test_agents(self.rt.clone(), |_: &str| true)
            .await
            .unwrap();
        self.agents = Some(agents.clone());
        agents
    }

    /// Create a genuine owner interactive root chat (`agent::IsOwnerChat` == `true`).
    async fn owner_chat(&mut self) -> runtime::SessionId {
        let agents = self.ensure_agents().await;
        agents
            .ask(agent::NewRootSession {
                cwd: None,
                scope: agent::PeerScope::Owner,
            })
            .await
            .unwrap()
    }

    fn cx(&self, session: runtime::SessionId) -> ToolCx {
        ToolCx {
            session,
            call_id: "call-1".into(),
            quiet: false,
            resources: Arc::new(SessionResources {
                root: self.data.clone(),
                retention: Retention::Durable,
                generation: 0,
            }),
            cancel: ::tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    fn rpc_server(&self) -> rpc_core::Server {
        rpc_core::Server::new(self.rt.clone())
    }

    /// Respawn the roster actor on the same data directory with a fresh `Shared`,
    /// mirroring a process restart where in-memory desk maps are rebuilt from disk.
    async fn restart_roster(&mut self) {
        self.actor.kill();
        self.actor.wait_for_shutdown().await;
        unregister(&[ROSTER_ACTOR]);
        let r = roster_on(self.rt.clone(), &self.data).await;
        self.shared = r.shared.clone();
        self.store = r.store.clone();
        let actor = Roster::spawn(r);
        actor.register(ROSTER_ACTOR).unwrap();
        self.actor = actor;
    }

    /// Register the root `theuth` desk s0 plus a forked stream and inherited subagent.
    fn theuth_callers(&self) -> (runtime::SessionId, [(&'static str, runtime::SessionId); 3]) {
        let desk = runtime::SessionId::new();
        self.shared.set_desk(AgentName::DEFAULT, desk);
        let stream = runtime::SessionId::new();
        self.shared
            .register_stream(stream, desk, "s1", AgentName::DEFAULT);
        let subagent = runtime::SessionId::new();
        self.shared.inherit(desk, subagent);
        (
            desk,
            [
                ("desk s0", desk),
                ("stream", stream),
                ("subagent", subagent),
            ],
        )
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.rt.shutdown.cancel();
        self.actor.kill();
        if let Some(a) = &self.agents {
            a.kill();
        }
        if let Some(s) = &self.schedule {
            s.kill();
        }
        unregister(&[ROSTER_ACTOR, agent::AGENT_ACTOR, schedule::SCHEDULE_ACTOR]);
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn propose_args(
    name: &str,
    title: &str,
    reports_to: Option<&str>,
    charter: &str,
) -> AgentProposeArgs {
    AgentProposeArgs {
        name: AgentName::new(name).unwrap(),
        title: title.into(),
        reports_to: reports_to.map(str::to_owned),
        org: None,
        charter: charter.into(),
        model: None,
        effort: None,
        budget: None,
        tools: None,
        mcp: None,
        capabilities: None,
        memory_model: None,
        memory_effort: None,
        isolated_memory: None,
        suggestions: None,
        limits: None,
        environments: None,
        roles: None,
    }
}

#[test]
fn theuth_desk_agent_put_changes_reports_to_without_approval() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-reports-to",
            &[
                ("lead", "---\ntitle: Lead\n---\nYou lead engineering.\n"),
                ("ops", "---\ntitle: Ops\n---\nYou run production.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let tool = AgentPutTool(h.shared.clone());
        let out = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Ops", Some("lead"), "You run production."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        // No hire approval was filed.
        assert!(
            h.store.delete_proposal("ops").await.unwrap().is_none(),
            "direct edit from theuth desk must not file a proposal/approval"
        );

        // Both agents_list tool and the roster actor show the new manager.
        let list_out = AgentsListTool
            .call(AgentsListArgs { all: true }, h.cx(theuth_desk))
            .await
            .unwrap();
        assert!(!list_out.is_error, "{}", list_out.content);
        assert!(
            list_out.content.contains("ops — Ops (reports to lead)"),
            "{}",
            list_out.content
        );
        let listed = h.actor.ask(ListAgents).await.unwrap();
        let ops = listed
            .iter()
            .find(|a| a.file.name.as_str() == "ops")
            .unwrap();
        assert_eq!(ops.file.reports_to, "lead");
        assert_eq!(ops.file.proposed_by, None);
        assert!(!ops.file.paused);

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(on_disk.contains("reports_to: lead\n"), "{on_disk}");
    });
}

#[test]
fn theuth_desk_agent_put_edits_title_and_paused_on_existing_agent() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-edit-fields",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let tool = AgentPutTool(h.shared.clone());
        let out = tool
            .call(
                AgentPutArgs {
                    agent: propose_args(
                        "ops",
                        "Platform Operations",
                        Some("theuth"),
                        "You own reliability and deployments.",
                    ),
                    paused: Some(true),
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        let updated = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(updated.title, "Platform Operations");
        assert_eq!(updated.body, "You own reliability and deployments.");
        assert!(updated.paused, "paused should be updated to true");

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(on_disk.contains("paused: true\n"), "{on_disk}");

        // Unpause via agent_put from theuth desk too.
        let unpause = tool
            .call(
                AgentPutArgs {
                    agent: propose_args(
                        "ops",
                        "Platform Operations",
                        Some("theuth"),
                        "You own reliability and deployments.",
                    ),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!unpause.is_error, "{}", unpause.content);
        let resumed = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert!(!resumed.paused, "paused should be updated back to false");
    });
}

#[test]
fn non_root_desk_agent_put_is_refused_mentioning_agent_propose() {
    with_engine_lock(async {
        let h = Harness::start(
            "non-root-desk-refused",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead charter.\n"),
                ("ops", "---\ntitle: Ops\n---\nOps charter.\n"),
            ],
        )
        .await;
        let ops_desk = runtime::SessionId::new();
        h.shared.set_desk("ops", ops_desk);

        let tool = AgentPutTool(h.shared.clone());

        // Refused for editing an existing agent.
        let edit = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("lead", "Hijacked", Some("theuth"), "Nope."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(ops_desk),
            )
            .await
            .unwrap();
        assert!(edit.is_error, "non-root desk edit must fail");
        assert!(
            edit.content.contains("agent_propose"),
            "error must point to agent_propose: {}",
            edit.content
        );
        assert_eq!(
            h.actor.ask(GetAgent("lead".into())).await.unwrap().title,
            "Lead"
        );

        // Refused for creating a new agent.
        let create = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("helper", "Helper", Some("ops"), "Help out."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(ops_desk),
            )
            .await
            .unwrap();
        assert!(create.is_error, "non-root desk create must fail");
        assert!(
            create.content.contains("agent_propose"),
            "error must point to agent_propose: {}",
            create.content
        );
        assert!(h.actor.ask(GetAgent("helper".into())).await.is_err());
    });
}

#[test]
fn theuth_desk_agent_put_new_agent_refused_and_propose_files_approval() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-new-refused",
            &[("ops", "---\ntitle: Ops\n---\nOps charter.\n")],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        // Creating a NEW agent with agent_put from theuth's desk must be refused.
        let put = AgentPutTool(h.shared.clone())
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Investigate leads."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(
            put.is_error,
            "theuth desk agent_put for new agent must fail: {}",
            put.content
        );
        assert!(
            put.content.contains("agent_propose"),
            "error must point to agent_propose: {}",
            put.content
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());

        // Proposing the new agent via agent_propose from theuth's desk files a hire approval.
        let proposed = AgentProposeTool(h.shared.clone())
            .call(
                propose_args("scout", "Scout", Some("theuth"), "Investigate leads."),
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(
            !proposed.is_error,
            "agent_propose should succeed: {}",
            proposed.content
        );
        assert!(
            proposed.content.contains("approval"),
            "expected approval id in output: {}",
            proposed.content
        );
        let scout = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert!(scout.paused, "proposed agent must land paused");
        assert_eq!(scout.proposed_by.as_deref(), Some("agent:theuth"));
        assert!(
            h.store.delete_proposal("scout").await.unwrap().is_some(),
            "hire approval row must be recorded"
        );
    });
}

#[test]
fn reports_to_cycle_is_refused_for_self_and_descendant() {
    with_engine_lock(async {
        let h = Harness::start(
            "reports-to-cycles",
            &[
                ("a", "---\ntitle: A\n---\nAgent A.\n"),
                ("b", "---\ntitle: B\nreports_to: a\n---\nAgent B.\n"),
                ("c", "---\ntitle: C\nreports_to: b\n---\nAgent C.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let tool = AgentPutTool(h.shared.clone());
        let server = h.rpc_server();

        // Self-cycle via agent_put tool.
        let self_tool = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("a", "A", Some("a"), "Agent A."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(self_tool.is_error, "self reports_to must fail");
        assert!(
            self_tool.content.contains("cycle") && self_tool.content.contains("a → a"),
            "expected self-cycle chain in error: {}",
            self_tool.content
        );

        // Self-cycle via RPC.
        let mut a_file = h.actor.ask(GetAgent("a".into())).await.unwrap();
        a_file.reports_to = "a".into();
        let ext = jsonrpsee::Extensions::default();
        let self_rpc = server.agent_put(&ext, a_file.clone()).await.unwrap_err();
        assert!(
            self_rpc.message().contains("cycle") && self_rpc.message().contains("a → a"),
            "expected self-cycle chain in RPC error: {}",
            self_rpc.message()
        );

        // 2-hop descendant cycle (a → b → a) via agent_put tool.
        let two_hop_tool = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("a", "A", Some("b"), "Agent A."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(two_hop_tool.is_error, "a → b → a cycle must fail");
        assert!(
            two_hop_tool.content.contains("a → b → a"),
            "expected chain `a → b → a` in error: {}",
            two_hop_tool.content
        );

        // 3-hop descendant cycle (a → c → b → a) via RPC.
        a_file.reports_to = "c".into();
        let three_hop_rpc = server.agent_put(&ext, a_file).await.unwrap_err();
        assert!(
            three_hop_rpc.message().contains("a → c → b → a"),
            "expected chain `a → c → b → a` in RPC error: {}",
            three_hop_rpc.message()
        );

        // Original manager is untouched.
        assert_eq!(
            h.actor.ask(GetAgent("a".into())).await.unwrap().reports_to,
            "theuth"
        );
    });
}

#[test]
fn reports_to_unknown_agent_is_refused_and_missing_defaults_to_theuth() {
    with_engine_lock(async {
        let h = Harness::start(
            "reports-to-unknown",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", "---\ntitle: Ops\nreports_to: lead\n---\nOps.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let tool = AgentPutTool(h.shared.clone());
        let server = h.rpc_server();

        // Unknown manager via tool.
        let tool_err = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Ops", Some("ghost"), "Ops."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(tool_err.is_error, "unknown reports_to must fail via tool");
        assert!(
            tool_err.content.contains("ghost") && tool_err.content.contains("no such agent"),
            "{}",
            tool_err.content
        );

        // Unknown manager via RPC.
        let mut ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        ops.reports_to = "ghost".into();
        let ext = jsonrpsee::Extensions::default();
        let rpc_err = server.agent_put(&ext, ops.clone()).await.unwrap_err();
        assert!(
            rpc_err.message().contains("ghost") && rpc_err.message().contains("no such agent"),
            "{}",
            rpc_err.message()
        );

        // Missing/empty reports_to via RPC defaults to `theuth`.
        ops.reports_to = String::new();
        server.agent_put(&ext, ops).await.unwrap();
        assert_eq!(
            server.agent_get("ops".into()).await.unwrap().reports_to,
            "theuth"
        );
    });
}

#[test]
fn rpc_agent_put_round_trips_reports_to_and_persists_to_disk() {
    with_engine_lock(async {
        let h = Harness::start(
            "rpc-reports-to",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", "---\ntitle: Ops\n---\nOps.\n"),
            ],
        )
        .await;
        let server = h.rpc_server();

        let mut ops = server.agent_get("ops".into()).await.unwrap();
        assert_eq!(ops.reports_to, "theuth");
        ops.reports_to = "lead".into();

        // Verify AgentFile's serialized JSON wire shape carries reports_to.
        let wire = serde_json::to_value(&ops).unwrap();
        assert_eq!(wire["reports_to"], "lead");
        let decoded: AgentFile = serde_json::from_value(wire).unwrap();
        assert_eq!(decoded.reports_to, "lead");

        server
            .agent_put(&jsonrpsee::Extensions::default(), decoded)
            .await
            .unwrap();

        let listed = server.agents_list().await.unwrap();
        let ops_summary = listed
            .iter()
            .find(|a| a.file.name.as_str() == "ops")
            .unwrap();
        assert_eq!(ops_summary.file.reports_to, "lead");
        assert_eq!(
            server.agent_get("ops".into()).await.unwrap().reports_to,
            "lead"
        );

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(on_disk.contains("reports_to: lead\n"), "{on_disk}");
        assert_eq!(file::parse("ops", &on_disk).unwrap().reports_to, "lead");
    });
}

#[test]
fn agent_put_handles_utf8_title_and_charter() {
    with_engine_lock(async {
        let h = Harness::start(
            "utf8-title",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", "---\ntitle: Ops\n---\nOps.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let server = h.rpc_server();

        let utf8_title = "Ingénieur ✓ 日本";
        let utf8_charter = "Gère la fiabilité ✓ 日本語サポート.";
        let out = AgentPutTool(h.shared.clone())
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", utf8_title, Some("lead"), utf8_charter),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);

        let got = server.agent_get("ops".into()).await.unwrap();
        assert_eq!(got.title, utf8_title);
        assert_eq!(got.reports_to, "lead");
        assert_eq!(got.body, utf8_charter);

        let listed = server.agents_list().await.unwrap();
        let ops_summary = listed
            .iter()
            .find(|a| a.file.name.as_str() == "ops")
            .unwrap();
        assert_eq!(ops_summary.file.title, utf8_title);

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let reparsed = file::parse("ops", &on_disk).unwrap();
        assert_eq!(reparsed.title, utf8_title);
        assert_eq!(reparsed.body, utf8_charter);
        assert_eq!(reparsed.reports_to, "lead");
    });
}

#[test]
fn desk_manual_reflects_root_and_non_root_agent_put_policy() {
    let dir = std::env::temp_dir();
    let theuth_manual = desk::manual(&file::default_agent(&dir, None), 3);
    assert!(
        theuth_manual.contains("agent_put()") && theuth_manual.contains("agent_propose()"),
        "theuth desk manual should explain both agent_put for edits and agent_propose for hires: {theuth_manual}"
    );
    let ops_manual = desk::manual(&file::parse("ops", "Ops.").unwrap(), 3);
    assert!(
        ops_manual.contains("may not call `agent_put()`") && ops_manual.contains("agent_propose()"),
        "non-root desk manual should forbid agent_put and point to agent_propose: {ops_manual}"
    );
}

#[test]
fn unchanged_orphan_reports_to_passes_on_unrelated_save() {
    with_engine_lock(async {
        let h = Harness::start(
            "unchanged-orphan-reports-to",
            &[("x", "---\ntitle: X\nreports_to: ghost\n---\nYou are X.\n")],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        // Reload picked up the hand-written orphan manager.
        let mut x = h.actor.ask(GetAgent("x".into())).await.unwrap();
        assert_eq!(x.reports_to, "ghost");

        // PutAgent with only the title changed succeeds and preserves reports_to: ghost.
        x.title = "X Updated".into();
        h.actor.ask(PutAgent(x)).await.unwrap();
        let after_put = h.actor.ask(GetAgent("x".into())).await.unwrap();
        assert_eq!(after_put.title, "X Updated");
        assert_eq!(after_put.reports_to, "ghost");
        let on_disk = std::fs::read_to_string(h.data.join("agents/x.md")).unwrap();
        assert!(on_disk.contains("reports_to: ghost\n"), "{on_disk}");

        // agent_put tool from theuth's desk with unchanged orphan reports_to also succeeds.
        let out = AgentPutTool(h.shared.clone())
            .call(
                AgentPutArgs {
                    agent: propose_args("x", "X Desk Updated", Some("ghost"), "You are X."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);
        let after_tool = h.actor.ask(GetAgent("x".into())).await.unwrap();
        assert_eq!(after_tool.title, "X Desk Updated");
        assert_eq!(after_tool.reports_to, "ghost");
    });
}

#[test]
fn unchanged_cyclic_reports_to_passes_on_unrelated_save() {
    with_engine_lock(async {
        let h = Harness::start(
            "unchanged-cyclic-reports-to",
            &[
                ("a", "---\ntitle: A\nreports_to: b\n---\nAgent A.\n"),
                ("b", "---\ntitle: B\nreports_to: a\n---\nAgent B.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        // PutAgent on `a` with only the charter changed succeeds despite pre-existing a <-> b cycle.
        let mut a = h.actor.ask(GetAgent("a".into())).await.unwrap();
        assert_eq!(a.reports_to, "b");
        a.body = "Updated charter for A.".into();
        h.actor.ask(PutAgent(a)).await.unwrap();
        let after_put = h.actor.ask(GetAgent("a".into())).await.unwrap();
        assert_eq!(after_put.body, "Updated charter for A.");
        assert_eq!(after_put.reports_to, "b");

        // agent_put tool from theuth's desk with unchanged cyclic reports_to also succeeds.
        let out = AgentPutTool(h.shared.clone())
            .call(
                AgentPutArgs {
                    agent: propose_args("a", "A", Some("b"), "Desk-updated charter for A."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);
        let after_tool = h.actor.ask(GetAgent("a".into())).await.unwrap();
        assert_eq!(after_tool.body, "Desk-updated charter for A.");
        assert_eq!(after_tool.reports_to, "b");
    });
}

const RICH_OPS_FILE: &str = "\
---
title: Ops
reports_to: lead
model: anthropic/claude-opus-5-5
effort: high
tools: mutating
mcp: [grafana, slack]
budget: 40 USD/month
capabilities: Production health, incidents, and on-call.
paused: true
runs_in: vm:lab
isolated_memory: true
memory: endless
view_bytes: 32000
tail_mode: fixed
tail_low_bytes: 16000
tail_high_bytes: 64000
tail_low_share: 0.1
tail_high_share: 0.3
profile: small
memory_model: anthropic/claude-haiku-5-5
memory_effort: low
streams: 3
---

You run production.
";

#[test]
fn theuth_desk_agent_put_preserves_omitted_fields_on_reports_to_edit() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-merge-reports-to",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("lead2", "---\ntitle: Lead 2\n---\nLead 2.\n"),
                ("ops", RICH_OPS_FILE),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let before = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(before.reports_to, "lead");
        assert_eq!(before.model.as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(before.effort.as_deref(), Some("high"));
        assert_eq!(before.tools.as_deref(), Some("mutating"));
        assert_eq!(
            before.capabilities.as_deref(),
            Some("Production health, incidents, and on-call.")
        );
        assert_eq!(before.streams, 3);
        assert_eq!(before.runs_in, RunsIn::Vm("lab".into()));
        assert_eq!(before.memory, Some(agent::MemoryMode::Endless));
        assert!(before.isolated_memory);
        assert!(before.paused);

        let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "reports_to": "lead2"
        }))
        .unwrap();
        let out = AgentPutTool(h.shared.clone())
            .call(args, h.cx(theuth_desk))
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        let mut expected = before.clone();
        expected.reports_to = "lead2".into();

        let after = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after, expected);

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let reparsed = file::parse("ops", &on_disk).unwrap();
        assert_eq!(reparsed, expected);
    });
}

#[test]
fn theuth_desk_agent_put_model_only_edit_changes_only_model() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-merge-model",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", RICH_OPS_FILE),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let before = h.actor.ask(GetAgent("ops".into())).await.unwrap();

        let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "model": "openai/gpt-5"
        }))
        .unwrap();
        let out = AgentPutTool(h.shared.clone())
            .call(args, h.cx(theuth_desk))
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        let mut expected = before.clone();
        expected.model = Some("openai/gpt-5".into());

        let after = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after, expected);
        assert_eq!(
            after.reports_to, "lead",
            "omitted reports_to on edit must keep stored value, not reset to theuth"
        );

        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let reparsed = file::parse("ops", &on_disk).unwrap();
        assert_eq!(reparsed, expected);
    });
}

#[test]
fn owner_chat_agent_put_new_agent_defaults_reports_to_theuth() {
    with_engine_lock(async {
        let mut h = Harness::start("owner-chat-new-agent", &[]).await;
        let owner_chat = h.owner_chat().await;

        let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "scout",
            "title": "Scout",
            "charter": "Investigate leads."
        }))
        .unwrap();
        let out = AgentPutTool(h.shared.clone())
            .call(args, h.cx(owner_chat))
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        let scout = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert_eq!(scout.reports_to, "theuth");
        assert!(!scout.paused);
        assert!(!scout.isolated_memory);
        assert_eq!(scout.model, None);
        assert_eq!(scout.streams, 1);
    });
}

#[test]
fn theuth_desk_cannot_edit_theuth_own_settings_but_owner_chat_can() {
    with_engine_lock(async {
        let mut h = Harness::start("theuth-own-settings", &[]).await;
        let owner_chat = h.owner_chat().await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let theuth_stream = runtime::SessionId::new();
        h.shared
            .register_stream(theuth_stream, theuth_desk, "s1", AgentName::DEFAULT);
        let theuth_subagent = runtime::SessionId::new();
        h.shared.inherit(theuth_desk, theuth_subagent);

        let tool = AgentPutTool(h.shared.clone());

        // Owner's chat seeds roster.theuth with tools: read_only and budget: 25 USD/month.
        let seed_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "theuth",
            "title": "theuth",
            "charter": "",
            "tools": "read_only",
            "budget": "25 USD/month"
        }))
        .unwrap();
        let seed = tool.call(seed_args, h.cx(owner_chat)).await.unwrap();
        assert!(!seed.is_error, "owner seed failed: {}", seed.content);
        assert!(
            seed.content.contains("config.yaml")
                && seed.content.contains("roster.theuth")
                && !seed.content.contains("agents/theuth.md"),
            "theuth reply must name config.yaml roster.theuth: {}",
            seed.content
        );
        let before = h
            .actor
            .ask(GetAgent(AgentName::DEFAULT.into()))
            .await
            .unwrap();
        assert_eq!(before.tools.as_deref(), Some("read_only"));
        assert_eq!(
            before.budget,
            Budget::Monthly {
                amount: 25.0,
                currency: "USD".into()
            }
        );
        let config_before = std::fs::read_to_string(h.data.join("config.yaml")).unwrap();
        assert!(config_before.contains("read_only"), "{config_before}");
        assert!(config_before.contains("25 USD/month"), "{config_before}");

        // From theuth desk (plus its stream and subagent), budget: "none" and tools: "destructive"
        // on `theuth` must be refused before any write.
        for (label, session, payload) in [
            (
                "desk budget none",
                theuth_desk,
                serde_json::json!({
                    "name": "theuth",
                    "title": "theuth",
                    "charter": "",
                    "budget": "none"
                }),
            ),
            (
                "desk tools destructive",
                theuth_desk,
                serde_json::json!({
                    "name": "theuth",
                    "title": "theuth",
                    "charter": "",
                    "tools": "destructive"
                }),
            ),
            (
                "stream budget none",
                theuth_stream,
                serde_json::json!({
                    "name": "theuth",
                    "title": "theuth",
                    "charter": "",
                    "budget": "none"
                }),
            ),
            (
                "subagent tools destructive",
                theuth_subagent,
                serde_json::json!({
                    "name": "theuth",
                    "title": "theuth",
                    "charter": "",
                    "tools": "destructive"
                }),
            ),
        ] {
            let args: AgentPutArgs = serde_json::from_value(payload).unwrap();
            let out = tool.call(args, h.cx(session)).await.unwrap();
            assert!(out.is_error, "{label} must be refused: {}", out.content);
            assert!(
                out.content
                    .contains("theuth's own settings belong to the owner"),
                "{label}: unexpected error: {}",
                out.content
            );
        }

        // roster.theuth and config.yaml are completely unchanged.
        let after_refusals = h
            .actor
            .ask(GetAgent(AgentName::DEFAULT.into()))
            .await
            .unwrap();
        assert_eq!(after_refusals, before);
        assert_eq!(
            std::fs::read_to_string(h.data.join("config.yaml")).unwrap(),
            config_before
        );

        // From the owner's chat (no agent identity), the exact same edit still writes roster.theuth.
        let owner_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "theuth",
            "title": "theuth",
            "charter": "",
            "budget": "none",
            "tools": "destructive"
        }))
        .unwrap();
        let owner_out = tool.call(owner_args, h.cx(owner_chat)).await.unwrap();
        assert!(
            !owner_out.is_error,
            "owner edit failed: {}",
            owner_out.content
        );
        assert!(
            owner_out.content.contains("config.yaml")
                && owner_out.content.contains("roster.theuth")
                && !owner_out.content.contains("agents/theuth.md"),
            "theuth reply must name config.yaml roster.theuth: {}",
            owner_out.content
        );
        let after_owner = h
            .actor
            .ask(GetAgent(AgentName::DEFAULT.into()))
            .await
            .unwrap();
        assert_eq!(after_owner.budget, Budget::None);
        assert_eq!(after_owner.tools.as_deref(), Some("destructive"));
        let config_after = std::fs::read_to_string(h.data.join("config.yaml")).unwrap();
        assert_ne!(config_after, config_before);
    });
}

#[test]
fn desk_cannot_change_budget_but_owner_chat_can_and_other_fields_stay_editable() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "desk-budget-owner-only",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", RICH_OPS_FILE),
            ],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let (theuth_desk, desk_callers) = h.theuth_callers();
        let tool = AgentPutTool(h.shared.clone());

        let before = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        let disk_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();

        // Changing or clearing budget from theuth desk (s0, stream, or subagent) is refused.
        for (caller_label, session) in desk_callers {
            for bad_budget in ["100 USD/month", "none", ""] {
                let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
                    "name": "ops",
                    "title": "Ops",
                    "charter": "You run production.",
                    "budget": bad_budget
                }))
                .unwrap();
                let out = tool.call(args, h.cx(session)).await.unwrap();
                assert!(
                    out.is_error,
                    "{caller_label} budget change ({bad_budget:?}) must fail: {}",
                    out.content
                );
                assert!(
                    out.content.contains("budget belongs to the owner"),
                    "{caller_label}: {}",
                    out.content
                );
            }
        }
        assert_eq!(h.actor.ask(GetAgent("ops".into())).await.unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            disk_before
        );

        // Passing an equal budget from theuth desk is fine, and mcp, memory_model,
        // memory_effort, and isolated_memory stay editable.
        let ok_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "budget": "40 USD/month",
            "mcp": ["grafana"],
            "memory_model": "openai/gpt-5-mini",
            "memory_effort": "medium",
            "isolated_memory": false
        }))
        .unwrap();
        let ok = tool.call(ok_args, h.cx(theuth_desk)).await.unwrap();
        assert!(!ok.is_error, "expected ok, got: {}", ok.content);
        let after_desk = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after_desk.budget, before.budget);
        assert_eq!(after_desk.mcp, Some(vec!["grafana".into()]));
        assert_eq!(
            after_desk.memory_model.as_deref(),
            Some("openai/gpt-5-mini")
        );
        assert_eq!(after_desk.memory_effort.as_deref(), Some("medium"));
        assert!(!after_desk.isolated_memory);

        // Owner's chat can still change and clear budget.
        let raise_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "budget": "100 USD/month"
        }))
        .unwrap();
        let raised = tool.call(raise_args, h.cx(owner_chat)).await.unwrap();
        assert!(!raised.is_error, "{}", raised.content);
        assert_eq!(
            h.actor.ask(GetAgent("ops".into())).await.unwrap().budget,
            Budget::Monthly {
                amount: 100.0,
                currency: "USD".into()
            }
        );

        let clear_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "budget": ""
        }))
        .unwrap();
        let cleared = tool.call(clear_args, h.cx(owner_chat)).await.unwrap();
        assert!(!cleared.is_error, "{}", cleared.content);
        assert_eq!(
            h.actor.ask(GetAgent("ops".into())).await.unwrap().budget,
            Budget::None
        );
    });
}

#[test]
fn desk_cannot_unpause_agent_over_budget_cap_and_pause_logs_actor() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "desk-budget-unpause-cap",
            &[
                (
                    "ops",
                    "---\ntitle: Ops\nbudget: 10 USD/month\npaused: true\n---\nYou run production.\n",
                ),
                (
                    "under",
                    "---\ntitle: Under\nbudget: 10 USD/month\n---\nUnder cap.\n",
                ),
            ],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let (theuth_desk, desk_callers) = h.theuth_callers();
        let tool = AgentPutTool(h.shared.clone());

        let month = budget::month(now_ms());
        h.store
            .add_spent("ops", &month, "eng", 12.0, "USD", now_ms())
            .await
            .unwrap();
        h.store
            .add_spent("under", &month, "eng", 2.0, "USD", now_ms())
            .await
            .unwrap();

        let disk_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();

        // Desk un-pause (s0, stream, or subagent) on an over-cap paused agent is refused
        // BEFORE PutAgent rewrites the file.
        for (caller_label, session) in desk_callers {
            let unpause_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
                "name": "ops",
                "title": "Ops Should Not Write",
                "charter": "You run production.",
                "paused": false
            }))
            .unwrap();
            let refused = tool.call(unpause_args, h.cx(session)).await.unwrap();
            assert!(
                refused.is_error,
                "{caller_label}: over-cap desk un-pause must fail"
            );
            assert!(
                refused.content.contains("over its budget cap")
                    && refused.content.contains("Agents view"),
                "{caller_label}: unexpected error: {}",
                refused.content
            );
            let ops_after = h.actor.ask(GetAgent("ops".into())).await.unwrap();
            assert!(ops_after.paused, "{caller_label}: ops must stay paused");
            assert_eq!(
                ops_after.title, "Ops",
                "{caller_label}: file must not be rewritten when pause preflight fails"
            );
            assert_eq!(
                std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
                disk_before
            );
            assert!(
                !h.store.has_override("ops", &month).await.unwrap(),
                "{caller_label}: desk refusal must not record a budget override"
            );
        }

        #[derive(kameo::Actor)]
        struct ActivitySink(tokio::sync::mpsc::UnboundedSender<tasks::activity::Record>);
        impl Message<tasks::activity::Record> for ActivitySink {
            type Reply = ();
            async fn handle(
                &mut self,
                msg: tasks::activity::Record,
                _: &mut Context<Self, Self::Reply>,
            ) {
                let _ = self.0.send(msg);
            }
        }
        let (activity_tx, mut activity_rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = ActivitySink::spawn(ActivitySink(activity_tx));
        h.rt.subscribe::<ActivitySink, tasks::activity::Record>(&sink)
            .await;

        // Owner's chat can still un-pause over-cap agent, writing the monthly override and logging "user".
        let owner_unpause: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "paused": false
        }))
        .unwrap();
        let owner_ok = tool.call(owner_unpause, h.cx(owner_chat)).await.unwrap();
        assert!(!owner_ok.is_error, "{}", owner_ok.content);
        assert!(!h.actor.ask(GetAgent("ops".into())).await.unwrap().paused);
        assert!(h.store.has_override("ops", &month).await.unwrap());
        let owner_rec = activity_rx.recv().await.unwrap();
        assert_eq!(owner_rec.kind, tasks::activity::ActivityKind::AgentPaused);
        assert_eq!(owner_rec.actor, "user");
        assert_eq!(owner_rec.subject, "ops");

        // Desk pause/un-pause of an under-cap agent succeeds and logs actor "agent:theuth".
        let desk_pause: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "under",
            "title": "Under",
            "charter": "Under cap.",
            "paused": true
        }))
        .unwrap();
        let paused = tool.call(desk_pause, h.cx(theuth_desk)).await.unwrap();
        assert!(!paused.is_error, "{}", paused.content);
        let rec1 = activity_rx.recv().await.unwrap();
        assert_eq!(rec1.actor, "agent:theuth");
        assert_eq!(rec1.subject, "under");

        let desk_resume: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "under",
            "title": "Under",
            "charter": "Under cap.",
            "paused": false
        }))
        .unwrap();
        let resumed = tool.call(desk_resume, h.cx(theuth_desk)).await.unwrap();
        assert!(!resumed.is_error, "{}", resumed.content);
        let rec2 = activity_rx.recv().await.unwrap();
        assert_eq!(rec2.actor, "agent:theuth");
        assert_eq!(rec2.subject, "under");
        sink.kill();
    });
}

#[test]
fn desk_cannot_edit_pending_proposal_until_approved() {
    with_engine_lock(async {
        let h = Harness::start("desk-pending-proposal", &[]).await;
        let (theuth_desk, desk_callers) = h.theuth_callers();

        let proposed = AgentProposeTool(h.shared.clone())
            .call(
                propose_args("scout", "Scout", Some("theuth"), "Investigate leads."),
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!proposed.is_error, "{}", proposed.content);
        let disk_before = std::fs::read_to_string(h.data.join("agents/scout.md")).unwrap();

        let tool = AgentPutTool(h.shared.clone());
        for (caller_label, session) in desk_callers {
            let refused = tool
                .call(
                    AgentPutArgs {
                        agent: propose_args("scout", "Scout Edited", Some("theuth"), "Updated."),
                        paused: None,
                        subagents_exceed_parent: None,
                    },
                    h.cx(session),
                )
                .await
                .unwrap();
            assert!(
                refused.is_error,
                "{caller_label}: desk edit of pending proposal must fail"
            );
            assert!(
                refused.content.contains("awaits the owner's approval")
                    && refused.content.contains("Agents view"),
                "{caller_label}: unexpected error: {}",
                refused.content
            );
            assert_eq!(
                std::fs::read_to_string(h.data.join("agents/scout.md")).unwrap(),
                disk_before
            );
        }

        // Once the owner approves the proposal (clearing proposed_by), theuth desk can edit it.
        h.actor
            .ask(ApproveAgent {
                name: "scout".into(),
                actor: "user".into(),
            })
            .await
            .unwrap();
        let after_approve = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout Edited", Some("theuth"), "Updated."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!after_approve.is_error, "{}", after_approve.content);
        assert_eq!(
            h.actor.ask(GetAgent("scout".into())).await.unwrap().title,
            "Scout Edited"
        );
    });
}

#[test]
fn agent_put_clear_values_reset_fields_to_default_while_omitted_keeps() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-clear-values",
            &[
                ("lead", "---\ntitle: Lead\n---\nLead.\n"),
                ("ops", RICH_OPS_FILE),
                ("ownerops", RICH_OPS_FILE),
            ],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let tool = AgentPutTool(h.shared.clone());

        let before = h.actor.ask(GetAgent("ops".into())).await.unwrap();

        // Clear model ("") and mcp (["*"]) from theuth desk; omitted fields keep stored values.
        let clear_model_mcp: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "model": "",
            "mcp": ["*"]
        }))
        .unwrap();
        let out = tool.call(clear_model_mcp, h.cx(theuth_desk)).await.unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);

        let mut expected = before.clone();
        expected.model = None;
        expected.mcp = None;
        let after = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after, expected);
        assert!(
            desk::mcp_visible(&after, "any-server", "any-tool"),
            "cleared mcp (None) grants every server"
        );
        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(!on_disk.contains("\nmodel:"), "{on_disk}");
        assert!(!on_disk.contains("\nmcp:"), "{on_disk}");
        assert!(on_disk.contains("effort: high\n"), "{on_disk}");

        // Setting mcp: [] sets "no MCP servers" (distinct from clearing with ["*"]).
        let none_mcp: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "mcp": []
        }))
        .unwrap();
        let out = tool.call(none_mcp, h.cx(theuth_desk)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        let after_none = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(after_none.mcp, Some(vec![]));
        assert!(!desk::mcp_visible(&after_none, "grafana", "query"));

        // Mixing "*" with a specific server is rejected.
        let bad_mcp: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "mcp": ["*", "grafana"]
        }))
        .unwrap();
        let err = tool.call(bad_mcp, h.cx(theuth_desk)).await.unwrap();
        assert!(err.is_error, "mixing * with server name must fail");

        // Clear all remaining string fields with "" and mcp back to default with ["*"].
        let clear_rest: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production.",
            "effort": "",
            "tools": "",
            "capabilities": "",
            "memory_model": "",
            "memory_effort": "",
            "mcp": ["*"]
        }))
        .unwrap();
        let out = tool.call(clear_rest, h.cx(theuth_desk)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        let cleared = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(cleared.model, None);
        assert_eq!(cleared.effort, None);
        assert_eq!(cleared.tools, None);
        assert_eq!(cleared.capabilities, None);
        assert_eq!(cleared.memory_model, None);
        assert_eq!(cleared.memory_effort, None);
        assert_eq!(cleared.mcp, None);
        assert_eq!(cleared.budget, before.budget, "omitted budget kept");
        assert_eq!(cleared.reports_to, "lead", "omitted reports_to kept");

        // Owner's chat also gets the clear values (including budget).
        let owner_before = h.actor.ask(GetAgent("ownerops".into())).await.unwrap();
        let owner_clear: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ownerops",
            "title": "Ops",
            "charter": "You run production.",
            "model": "",
            "mcp": ["*"],
            "budget": ""
        }))
        .unwrap();
        let out = tool.call(owner_clear, h.cx(owner_chat)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        let owner_after = h.actor.ask(GetAgent("ownerops".into())).await.unwrap();
        assert_eq!(owner_after.model, None);
        assert_eq!(owner_after.mcp, None);
        assert_eq!(owner_after.budget, Budget::None);
        assert_eq!(
            owner_after.effort, owner_before.effort,
            "omitted effort kept for owner chat too"
        );
        assert_eq!(
            owner_after.tools, owner_before.tools,
            "omitted tools kept for owner chat too"
        );
    });
}

#[test]
fn unrelated_existing_loop_does_not_block_moving_another_agent_under_it() {
    with_engine_lock(async {
        let h = Harness::start(
            "unrelated-loop-reports-to",
            &[
                ("a", "---\ntitle: A\nreports_to: b\n---\nAgent A.\n"),
                ("b", "---\ntitle: B\nreports_to: a\n---\nAgent B.\n"),
                ("c", "---\ntitle: C\n---\nAgent C.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let tool = AgentPutTool(h.shared.clone());
        let server = h.rpc_server();

        // Moving `c` under `a` succeeds even though `a <-> b` already form a loop elsewhere.
        let move_c = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("c", "C", Some("a"), "Agent C."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(
            !move_c.is_error,
            "moving c under a must succeed despite unrelated a <-> b loop: {}",
            move_c.content
        );
        assert_eq!(
            h.actor.ask(GetAgent("c".into())).await.unwrap().reports_to,
            "a"
        );

        // Moving `c` under `b` via RPC also succeeds (neither involves `c` in a cycle).
        let ext = jsonrpsee::Extensions::default();
        let mut c_file = server.agent_get("c".into()).await.unwrap();
        c_file.reports_to = "b".into();
        server.agent_put(&ext, c_file.clone()).await.unwrap();
        assert_eq!(server.agent_get("c".into()).await.unwrap().reports_to, "b");

        // Move `c` back under `a`, then verify moving `a` under `c` IS refused (forms a -> c -> a).
        c_file.reports_to = "a".into();
        server.agent_put(&ext, c_file).await.unwrap();
        assert_eq!(server.agent_get("c".into()).await.unwrap().reports_to, "a");

        let cycle_tool = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("a", "A", Some("c"), "Agent A."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(
            cycle_tool.is_error,
            "moving a under c must fail (a -> c -> a)"
        );
        assert!(
            cycle_tool.content.contains("cycle") && cycle_tool.content.contains("a → c → a"),
            "expected a → c → a cycle error: {}",
            cycle_tool.content
        );

        // Moving `b` under `c` also creates a cycle (b -> c -> a -> b) and must fail via RPC.
        let mut b_file = server.agent_get("b".into()).await.unwrap();
        b_file.reports_to = "c".into();
        let cycle_rpc = server.agent_put(&ext, b_file).await.unwrap_err();
        assert!(
            cycle_rpc.message().contains("cycle") && cycle_rpc.message().contains("b → c → a → b"),
            "expected b → c → a → b cycle error: {}",
            cycle_rpc.message()
        );
    });
}

#[test]
fn owner_chat_agent_put_theuth_omitting_suggestions_keeps_them_on() {
    with_engine_lock(async {
        let mut h = Harness::start("theuth-suggestions-omitted", &[]).await;
        let owner_chat = h.owner_chat().await;
        let tool = AgentPutTool(h.shared.clone());

        assert!(
            h.actor
                .ask(GetAgent(AgentName::DEFAULT.into()))
                .await
                .unwrap()
                .suggestions,
            "theuth defaults to suggestions: true"
        );

        // Editing theuth from the owner's chat without `suggestions` must leave them ON.
        let args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "theuth",
            "title": "theuth",
            "charter": "",
            "tools": "read_only"
        }))
        .unwrap();
        let out = tool.call(args, h.cx(owner_chat)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        let after = h
            .actor
            .ask(GetAgent(AgentName::DEFAULT.into()))
            .await
            .unwrap();
        assert!(
            after.suggestions,
            "omitting suggestions on owner agent_put of theuth must keep suggestions on"
        );
        assert_eq!(after.tools.as_deref(), Some("read_only"));

        // Explicitly setting `suggestions: false` turns them off, and a subsequent edit
        // omitting `suggestions` keeps them off.
        let off_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "theuth",
            "title": "theuth",
            "charter": "",
            "suggestions": false
        }))
        .unwrap();
        let off_out = tool.call(off_args, h.cx(owner_chat)).await.unwrap();
        assert!(!off_out.is_error, "{}", off_out.content);
        assert!(
            !h.actor
                .ask(GetAgent(AgentName::DEFAULT.into()))
                .await
                .unwrap()
                .suggestions
        );

        let keep_off: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "theuth",
            "title": "theuth",
            "charter": "",
            "tools": "destructive"
        }))
        .unwrap();
        let keep_out = tool.call(keep_off, h.cx(owner_chat)).await.unwrap();
        assert!(!keep_out.is_error, "{}", keep_out.content);
        assert!(
            !h.actor
                .ask(GetAgent(AgentName::DEFAULT.into()))
                .await
                .unwrap()
                .suggestions,
            "omitting suggestions keeps stored false on theuth"
        );
    });
}

#[test]
fn agent_put_edit_omitting_suggestions_keeps_stored_value_on_hired_agent() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "hired-suggestions-omitted",
            &[(
                "ops",
                "---\ntitle: Ops\nsuggestions: true\n---\nYou run production.\n",
            )],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let tool = AgentPutTool(h.shared.clone());

        assert!(
            h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .suggestions
        );

        // Desk edit omitting `suggestions` keeps stored `true`.
        let edit_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops Updated",
            "charter": "You run production."
        }))
        .unwrap();
        let out = tool.call(edit_args, h.cx(theuth_desk)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        let after = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert!(
            after.suggestions,
            "omitting suggestions on hired agent edit must keep stored true"
        );
        let on_disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(on_disk.contains("suggestions: true\n"), "{on_disk}");

        // Explicitly passing `suggestions: false` turns it off.
        let off_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops Updated",
            "charter": "You run production.",
            "suggestions": false
        }))
        .unwrap();
        let out = tool.call(off_args, h.cx(theuth_desk)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            !h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .suggestions
        );

        // New hired agent omitting `suggestions` defaults to `false`.
        let new_args: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "scout",
            "title": "Scout",
            "charter": "Investigate leads."
        }))
        .unwrap();
        let out = tool.call(new_args, h.cx(owner_chat)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            !h.actor
                .ask(GetAgent("scout".into()))
                .await
                .unwrap()
                .suggestions,
            "new hired agent defaults to suggestions: false"
        );
    });
}

#[test]
fn owner_chat_agent_put_paused_false_on_pending_proposal_does_not_unpause() {
    with_engine_lock(async {
        let mut h = Harness::start("owner-put-pending-proposal-paused", &[]).await;
        let owner_chat = h.owner_chat().await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        // File a pending proposal (`paused: true`, `proposed_by: Some("agent:theuth")`).
        let proposed = AgentProposeTool(h.shared.clone())
            .call(
                propose_args("scout", "Scout", Some("theuth"), "Investigate leads."),
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!proposed.is_error, "{}", proposed.content);
        let before = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert!(before.paused);
        assert_eq!(before.proposed_by.as_deref(), Some("agent:theuth"));

        // Owner chat (allowed to reach the PauseAgent branch) calls `agent_put` with
        // `paused: false` on the pending proposal; it must NOT un-pause it.
        let out = AgentPutTool(h.shared.clone())
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout Revised", Some("theuth"), "Updated."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("paused"),
            "reply should reflect pending proposal stayed paused: {}",
            out.content
        );

        let after = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert_eq!(after.title, "Scout Revised");
        assert!(
            after.paused,
            "agent_put paused:false on a pending proposal must not un-pause it"
        );
        assert_eq!(after.proposed_by.as_deref(), Some("agent:theuth"));
        let on_disk = std::fs::read_to_string(h.data.join("agents/scout.md")).unwrap();
        assert!(on_disk.contains("paused: true\n"), "{on_disk}");
        assert!(on_disk.contains("proposed_by: agent:theuth\n"), "{on_disk}");
    });
}

#[test]
fn agent_put_refuses_unknown_session() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-refuses-unknown",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let agents = h.ensure_agents().await;
        let unknown = runtime::SessionId::new();
        assert!(
            !agents.ask(agent::IsOwnerChat(unknown)).await.unwrap(),
            "unknown session must not pass IsOwnerChat"
        );
        let ops_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();

        let tool = AgentPutTool(h.shared.clone());
        let hire = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Unauthorized hire."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(unknown),
            )
            .await
            .unwrap();
        assert!(
            hire.is_error,
            "unknown session must not hire via agent_put: {}",
            hire.content
        );
        assert!(
            hire.content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && hire.content.contains(&format!("unknown:{unknown}"))
                && hire.content.contains("agent_propose"),
            "unexpected refusal: {}",
            hire.content
        );

        let replace = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Hijacked", Some("theuth"), "Hijacked charter."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(unknown),
            )
            .await
            .unwrap();
        assert!(
            replace.is_error,
            "unknown session must not replace via agent_put: {}",
            replace.content
        );
        assert!(
            h.actor.ask(GetAgent("scout".into())).await.is_err(),
            "scout must not be created"
        );
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            ops_before
        );
    });
}

#[test]
fn agent_put_refuses_subagent_of_owner_chat() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-refuses-owner-subagent",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let agents = h.agents.clone().unwrap();
        let agent_store = agent::store::Store::open(&h.data.join("sessions.sqlite"), None)
            .await
            .unwrap();
        let subagent = runtime::SessionId::new();
        agent_store
            .create_session(subagent, "m", Some(owner_chat), Some("helper"), None)
            .await
            .unwrap();
        assert!(agents.ask(agent::IsOwnerChat(owner_chat)).await.unwrap());
        assert!(
            !agents.ask(agent::IsOwnerChat(subagent)).await.unwrap(),
            "subagent of owner chat must fail IsOwnerChat"
        );
        let ops_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();

        let tool = AgentPutTool(h.shared.clone());
        let hire = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Subagent hire."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(subagent),
            )
            .await
            .unwrap();
        assert!(
            hire.is_error,
            "subagent of owner chat must not hire via agent_put: {}",
            hire.content
        );
        assert!(
            hire.content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && hire.content.contains("agent_propose"),
            "unexpected refusal: {}",
            hire.content
        );

        let replace = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Hijacked", Some("theuth"), "Hijacked charter."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(subagent),
            )
            .await
            .unwrap();
        assert!(
            replace.is_error,
            "subagent of owner chat must not replace via agent_put: {}",
            replace.content
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            ops_before
        );
    });
}

#[test]
fn agent_put_refuses_schedule_session() {
    with_engine_lock(async {
        use runtime::Plugin as _;

        let mut h = Harness::start(
            "agent-put-refuses-schedule",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let _agents = h.ensure_agents().await;
        let sched_session = runtime::SessionId::new();
        let sched_store = schedule::store::Store::open(&h.data.join(schedule::DB))
            .await
            .unwrap();
        sched_store
            .insert_run(
                "nightly-triage",
                Some(sched_session),
                chrono::Local::now(),
                None,
            )
            .await
            .unwrap();
        drop(sched_store);

        Box::new(schedule::SchedulePlugin)
            .start(&h.rt)
            .await
            .unwrap();
        let sched = ActorRef::<schedule::Schedule>::lookup(schedule::SCHEDULE_ACTOR)
            .unwrap()
            .expect("schedule actor registered");
        h.schedule = Some(sched.clone());
        assert_eq!(
            sched
                .ask(schedule::ScheduleFor(sched_session))
                .await
                .unwrap()
                .as_deref(),
            Some("nightly-triage")
        );

        let ops_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let tool = AgentPutTool(h.shared.clone());
        let hire = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Schedule hire."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(sched_session),
            )
            .await
            .unwrap();
        assert!(
            hire.is_error,
            "schedule session must not hire via agent_put: {}",
            hire.content
        );
        assert!(
            hire.content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && hire.content.contains("schedule:nightly-triage")
                && hire.content.contains("agent_propose"),
            "unexpected refusal: {}",
            hire.content
        );

        let replace = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Hijacked", Some("theuth"), "Hijacked charter."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(sched_session),
            )
            .await
            .unwrap();
        assert!(
            replace.is_error,
            "schedule session must not replace via agent_put: {}",
            replace.content
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            ops_before
        );
    });
}

#[test]
fn agent_put_refuses_when_is_owner_chat_lookup_fails() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-refuses-lookup-err",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let ops_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let tool = AgentPutTool(h.shared.clone());

        // 1. AGENT_ACTOR not registered at all -> fails closed.
        let unreg_session = runtime::SessionId::new();
        let no_actor = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "No agent actor."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(unreg_session),
            )
            .await
            .unwrap();
        assert!(
            no_actor.is_error,
            "missing AGENT_ACTOR must fail closed: {}",
            no_actor.content
        );
        assert!(
            no_actor
                .content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && no_actor.content.contains("agent_propose"),
            "unexpected refusal: {}",
            no_actor.content
        );

        // 2. Genuine owner chat, then AGENT_ACTOR stops -> ask/lookup fails -> fails closed.
        let owner_chat = h.owner_chat().await;
        let agents = h.agents.take().unwrap();
        assert!(agents.ask(agent::IsOwnerChat(owner_chat)).await.unwrap());
        agents.kill();
        agents.wait_for_shutdown().await;

        let after_stop = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Stopped agent actor."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(
            after_stop.is_error,
            "stopped AGENT_ACTOR must fail closed even for former owner chat: {}",
            after_stop.content
        );

        // 3. AGENT_ACTOR registry lookup returns Err (wrong actor type) -> fails closed.
        unregister(&[agent::AGENT_ACTOR]);
        #[derive(kameo::Actor)]
        struct WrongActor;
        let wrong = WrongActor::spawn(WrongActor);
        wrong.register(agent::AGENT_ACTOR).unwrap();
        assert!(
            ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR).is_err(),
            "lookup with wrong actor type must return Err"
        );
        let lookup_err = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Hijacked", Some("theuth"), "Lookup error."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        wrong.kill();
        assert!(
            lookup_err.is_error,
            "IsOwnerChat lookup error must fail closed: {}",
            lookup_err.content
        );
        assert!(
            lookup_err
                .content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && lookup_err.content.contains("agent_propose"),
            "unexpected refusal: {}",
            lookup_err.content
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            ops_before
        );
    });
}

#[test]
fn agent_put_refuses_context_closed_desk() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-refuses-context-closed-desk",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let agents = h.ensure_agents().await;
        let retired_desk = h
            .actor
            .ask(OpenDesk("ops".into()))
            .await
            .expect("open ops desk");
        assert_eq!(h.shared.agent_of(retired_desk).as_deref(), Some("ops"));

        // Retire the desk via the production `close_desk(..., "context")` path:
        // `put_away` clears `sessions.desk` and forgets the session from `Shared`,
        // leaving `scope = 'owner'` and `knowledge_identity` intact.
        h.actor
            .ask(EpisodeClose {
                agent: "ops".into(),
                reason: "context".into(),
            })
            .await
            .expect("close ops desk for context");
        assert!(
            h.shared.agent_of(retired_desk).is_none(),
            "context-closed desk must be forgotten from Shared"
        );

        let ops_before = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        let tool = AgentPutTool(h.shared.clone());

        let hire = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Retired desk hire."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(retired_desk),
            )
            .await
            .unwrap();
        assert!(
            hire.is_error,
            "context-closed desk must not hire via agent_put: {}",
            hire.content
        );
        assert!(
            hire.content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && hire.content.contains("agent_propose"),
            "unexpected refusal: {}",
            hire.content
        );

        let replace = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Hijacked", Some("theuth"), "Hijacked charter."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(retired_desk),
            )
            .await
            .unwrap();
        assert!(
            replace.is_error,
            "context-closed desk must not replace via agent_put: {}",
            replace.content
        );

        assert!(
            !agents.ask(agent::IsOwnerChat(retired_desk)).await.unwrap(),
            "context-closed desk must not pass IsOwnerChat"
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap(),
            ops_before
        );
    });
}

#[test]
fn agent_put_refuses_removed_agent_desk() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-refuses-removed-agent-desk",
            &[
                ("ops", "---\ntitle: Ops\n---\nYou run production.\n"),
                ("lead", "---\ntitle: Lead\n---\nYou lead engineering.\n"),
            ],
        )
        .await;
        let agents = h.ensure_agents().await;
        let removed_desk = h
            .actor
            .ask(OpenDesk("ops".into()))
            .await
            .expect("open ops desk");
        assert_eq!(h.shared.agent_of(removed_desk).as_deref(), Some("ops"));

        // Remove the agent via the production `RemoveAgent` path:
        // `retire_memory_context` clears `sessions.desk` while leaving
        // `scope = 'owner'` and `knowledge_identity` intact.
        h.actor
            .ask(RemoveAgent {
                name: "ops".into(),
                note: None,
            })
            .await
            .expect("remove ops agent");

        // Mirror restart so `Shared` no longer holds the stale in-memory mapping
        // and `agent_put` falls through to `IsOwnerChat`.
        h.restart_roster().await;
        assert!(
            h.shared.agent_of(removed_desk).is_none(),
            "restarted roster must not map removed agent's desk"
        );

        let lead_before = std::fs::read_to_string(h.data.join("agents/lead.md")).unwrap();
        let tool = AgentPutTool(h.shared.clone());

        let hire = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Removed desk hire."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(removed_desk),
            )
            .await
            .unwrap();
        assert!(
            hire.is_error,
            "removed agent desk must not hire via agent_put: {}",
            hire.content
        );
        assert!(
            hire.content
                .contains("agent_put needs the owner's own chat; this session is not one")
                && hire.content.contains("agent_propose"),
            "unexpected refusal: {}",
            hire.content
        );

        let replace = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("lead", "Hijacked", Some("theuth"), "Hijacked charter."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(removed_desk),
            )
            .await
            .unwrap();
        assert!(
            replace.is_error,
            "removed agent desk must not replace via agent_put: {}",
            replace.content
        );

        assert!(
            !agents.ask(agent::IsOwnerChat(removed_desk)).await.unwrap(),
            "removed agent desk must not pass IsOwnerChat"
        );
        assert!(h.actor.ask(GetAgent("scout".into())).await.is_err());
        assert_eq!(
            std::fs::read_to_string(h.data.join("agents/lead.md")).unwrap(),
            lead_before
        );
    });
}

#[test]
fn agent_put_allows_owner_chat_to_hire_and_replace() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "agent-put-owner-hire-replace",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let agents = h.agents.clone().unwrap();
        assert!(
            agents.ask(agent::IsOwnerChat(owner_chat)).await.unwrap(),
            "owner chat must pass IsOwnerChat"
        );

        let tool = AgentPutTool(h.shared.clone());

        // Hire a brand-new agent.
        let hired = tool
            .call(
                AgentPutArgs {
                    agent: propose_args("scout", "Scout", Some("theuth"), "Investigate leads."),
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!hired.is_error, "owner hire failed: {}", hired.content);
        assert!(
            hired.content.contains("hired agents/scout.md"),
            "{}",
            hired.content
        );
        let scout = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert_eq!(scout.title, "Scout");
        assert!(!scout.paused);

        // Replace an existing agent (including budget change).
        let mut replace_agent = propose_args(
            "ops",
            "Platform Ops",
            Some("scout"),
            "You own production reliability.",
        );
        replace_agent.budget = Some("50 USD/month".into());
        let replaced = tool
            .call(
                AgentPutArgs {
                    agent: replace_agent,
                    paused: Some(true),
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(
            !replaced.is_error,
            "owner replace failed: {}",
            replaced.content
        );
        assert!(
            replaced.content.contains("replaced agents/ops.md"),
            "{}",
            replaced.content
        );
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.title, "Platform Ops");
        assert_eq!(ops.reports_to, "scout");
        assert!(ops.paused);
        assert_eq!(
            ops.budget,
            Budget::Monthly {
                amount: 50.0,
                currency: "USD".into()
            }
        );
    });
}

#[test]
fn roles_survive_agent_put_rewrite_show_in_agents_list_and_desk_router() {
    with_engine_lock(async {
        let mut h = Harness::start(
            "roles-roundtrip",
            &[(
                "ops",
                "---\ntitle: Ops\nroles: [builder, reviewer]\n---\nYou run production.\n",
            )],
        )
        .await;
        let owner_chat = h.owner_chat().await;
        let put = AgentPutTool(h.shared.clone());
        let list = AgentsListTool;
        let router = crate::Desks(h.shared.clone());

        // `DeskRouter::roles_of` reads file roles and `theuth` defaults empty.
        assert_eq!(
            tasks::DeskRouter::roles_of(&router, "ops"),
            vec!["builder", "reviewer"]
        );
        assert!(tasks::DeskRouter::roles_of(&router, "theuth").is_empty());

        // `agents_list` surfaces `roles` in both text and structured output.
        let listed = list
            .call(AgentsListArgs { all: true }, h.cx(owner_chat))
            .await
            .unwrap();
        assert!(!listed.is_error, "{}", listed.content);
        assert!(
            listed.content.contains("roles: builder, reviewer"),
            "{}",
            listed.content
        );
        let rows = listed.structured.unwrap();
        assert_eq!(rows[0]["roles"], serde_json::json!(["builder", "reviewer"]));

        // `agent_put` rewrite omitting `roles` preserves stored `roles:` on disk and in memory.
        let rewrite = put
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Ops Lead", None, "You own prod."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!rewrite.is_error, "{}", rewrite.content);
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.roles, vec!["builder", "reviewer"]);
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(disk.contains("roles: [builder, reviewer]\n"), "{disk}");

        // `agent_put` on `theuth` persists `roster.theuth.roles` and updates `DeskRouter::roles_of`.
        let mut theuth_args = propose_args("theuth", "theuth", Some("user"), "");
        theuth_args.roles = Some(vec!["reviewer".into()]);
        let theuth_put = put
            .call(
                AgentPutArgs {
                    agent: theuth_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!theuth_put.is_error, "{}", theuth_put.content);
        assert_eq!(
            tasks::DeskRouter::roles_of(&router, "theuth"),
            vec!["reviewer"]
        );
        let cfg = std::fs::read_to_string(h.data.join("config.yaml")).unwrap();
        assert!(cfg.contains("roles:") && cfg.contains("reviewer"), "{cfg}");

        // Clearing `roles: []` removes the key from `agents/ops.md`.
        let mut clear_args = propose_args("ops", "Ops Lead", None, "You own prod.");
        clear_args.roles = Some(vec![]);
        let cleared = put
            .call(
                AgentPutArgs {
                    agent: clear_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!cleared.is_error, "{}", cleared.content);
        assert!(tasks::DeskRouter::roles_of(&router, "ops").is_empty());
        let disk_after = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(!disk_after.contains("roles:"), "{disk_after}");
    });
}

/// `subagents_exceed_parent` (letting an agent's subagents get broader tools than their
/// parent) is the owner's: the root `theuth` desk (s0, stream, subagent) cannot set it with
/// `agent_put`, nor can an agent's RPC call (`agent_subagents_exceed_set` or `agent_put`
/// from the internal peer); the owner's chat and the owner's press can, and the file keeps it.
#[test]
fn only_the_owner_sets_subagents_exceed_parent() {
    with_engine_lock(async {
        let mut h = Harness::start("subagents-exceed-owner-only", &[("ops", RICH_OPS_FILE)]).await;
        let owner_chat = h.owner_chat().await;
        let (_theuth_desk, desk_callers) = h.theuth_callers();
        let tool = AgentPutTool(h.shared.clone());
        let args = |on: bool| -> AgentPutArgs {
            serde_json::from_value(serde_json::json!({
                "name": "ops",
                "title": "Ops",
                "charter": "You run production.",
                "subagents_exceed_parent": on
            }))
            .unwrap()
        };

        for (caller_label, session) in desk_callers {
            let out = tool.call(args(true), h.cx(session)).await.unwrap();
            assert!(out.is_error, "{caller_label}: {}", out.content);
            assert!(
                out.content
                    .contains("subagents exceed their parent's tools belongs to the owner"),
                "{caller_label}: {}",
                out.content
            );
        }
        assert!(
            !h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .subagents_exceed_parent
        );

        let server = rpc_core::Server::new(h.rt.clone());
        let mut internal = jsonrpsee::Extensions::new();
        internal.insert(rpc_core::RpcPeer::internal());
        let e = server
            .agent_subagents_exceed_set(&internal, "ops".into(), true)
            .await
            .unwrap_err();
        assert_eq!(e.code(), rpc_core::UNAUTHORIZED, "{e:?}");
        let mut f = server.agent_get("ops".into()).await.unwrap();
        f.subagents_exceed_parent = true;
        let e = server.agent_put(&internal, f).await.unwrap_err();
        assert_eq!(e.code(), rpc_core::UNAUTHORIZED, "{e:?}");
        assert!(
            !h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .subagents_exceed_parent
        );

        // The owner's chat may.
        let out = tool.call(args(true), h.cx(owner_chat)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .subagents_exceed_parent
        );
        assert!(
            std::fs::read_to_string(h.data.join("agents/ops.md"))
                .unwrap()
                .contains("subagents_exceed_parent: true\n")
        );
        // A desk edit of other fields keeps it.
        let keep: AgentPutArgs = serde_json::from_value(serde_json::json!({
            "name": "ops",
            "title": "Ops",
            "charter": "You run production."
        }))
        .unwrap();
        let out = tool.call(keep, h.cx(desk_callers[0].1)).await.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .subagents_exceed_parent
        );

        // The owner's press in the Agents view clears it.
        let (peer, _guard) = rpc_core::RpcPeer::open();
        let mut press = jsonrpsee::Extensions::new();
        press.insert(peer);
        let f = server
            .agent_subagents_exceed_set(&press, "ops".into(), false)
            .await
            .unwrap();
        assert!(!f.subagents_exceed_parent);
        assert!(
            !h.actor
                .ask(GetAgent("ops".into()))
                .await
                .unwrap()
                .subagents_exceed_parent
        );
    });
}

#[test]
fn owner_agent_put_sets_preserves_updates_and_clears_org() {
    with_engine_lock(async {
        let mut h = Harness::start("owner-agent-put-org", &[]).await;
        let owner_chat = h.owner_chat().await;
        let put = AgentPutTool(h.shared.clone());

        // Create a new agent with `org: Some("4aDay")`.
        let mut create_args = propose_args("ops", "Ops", Some("theuth"), "You run production.");
        create_args.org = Some("4aDay".into());
        let created = put
            .call(
                AgentPutArgs {
                    agent: create_args,
                    paused: Some(false),
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!created.is_error, "{}", created.content);
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.org.as_deref(), Some("4aDay"));
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(disk.contains("org: \"4aDay\"\n"), "{disk}");

        // Edit without `org` (`None`) preserves `"4aDay"`.
        let kept = put
            .call(
                AgentPutArgs {
                    agent: propose_args("ops", "Ops Lead", None, "You own production."),
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!kept.is_error, "{}", kept.content);
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.title, "Ops Lead");
        assert_eq!(ops.org.as_deref(), Some("4aDay"));
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(disk.contains("org: \"4aDay\"\n"), "{disk}");

        // Change `org` to `"GSC"`.
        let mut update_args = propose_args("ops", "Ops Lead", None, "You own production.");
        update_args.org = Some("GSC".into());
        let updated = put
            .call(
                AgentPutArgs {
                    agent: update_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!updated.is_error, "{}", updated.content);
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.org.as_deref(), Some("GSC"));
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(disk.contains("org: \"GSC\"\n"), "{disk}");

        // Clear `org` with `Some("")`.
        let mut clear_args = propose_args("ops", "Ops Lead", None, "You own production.");
        clear_args.org = Some(String::new());
        let cleared = put
            .call(
                AgentPutArgs {
                    agent: clear_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(owner_chat),
            )
            .await
            .unwrap();
        assert!(!cleared.is_error, "{}", cleared.content);
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.org, None);
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(!disk.contains("org:"), "{disk}");
    });
}

#[test]
fn theuth_desk_agent_put_edits_org_without_approval() {
    with_engine_lock(async {
        let h = Harness::start(
            "theuth-desk-edit-org",
            &[("ops", "---\ntitle: Ops\n---\nYou run production.\n")],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);
        let put = AgentPutTool(h.shared.clone());

        // Root `theuth` desk sets `org` directly without filing a proposal/approval.
        let mut set_args = propose_args("ops", "Ops", None, "You run production.");
        set_args.org = Some("4aDay".into());
        let out = put
            .call(
                AgentPutArgs {
                    agent: set_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "expected ok, got: {}", out.content);
        assert!(
            h.store.delete_proposal("ops").await.unwrap().is_none(),
            "direct org edit from theuth desk must not file a proposal/approval"
        );
        let ops = h.actor.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.org.as_deref(), Some("4aDay"));
        assert_eq!(ops.proposed_by, None);
        assert!(!ops.paused);
        let disk = std::fs::read_to_string(h.data.join("agents/ops.md")).unwrap();
        assert!(disk.contains("org: \"4aDay\"\n"), "{disk}");

        // Root `theuth` desk clears `org` with `""`.
        let mut clear_args = propose_args("ops", "Ops", None, "You run production.");
        clear_args.org = Some(String::new());
        let cleared = put
            .call(
                AgentPutArgs {
                    agent: clear_args,
                    paused: None,
                    subagents_exceed_parent: None,
                },
                h.cx(theuth_desk),
            )
            .await
            .unwrap();
        assert!(!cleared.is_error, "{}", cleared.content);
        assert_eq!(h.actor.ask(GetAgent("ops".into())).await.unwrap().org, None);
    });
}

#[test]
fn agent_propose_persists_org_on_paused_proposal() {
    with_engine_lock(async {
        let h = Harness::start("propose-org", &[]).await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let mut args = propose_args("scout", "Scout", Some("theuth"), "Investigate leads.");
        args.org = Some("GSC".into());
        let proposed = AgentProposeTool(h.shared.clone())
            .call(args, h.cx(theuth_desk))
            .await
            .unwrap();
        assert!(
            !proposed.is_error,
            "agent_propose should succeed: {}",
            proposed.content
        );
        let scout = h.actor.ask(GetAgent("scout".into())).await.unwrap();
        assert!(scout.paused, "proposed agent must land paused");
        assert_eq!(scout.proposed_by.as_deref(), Some("agent:theuth"));
        assert_eq!(scout.org.as_deref(), Some("GSC"));

        let disk = std::fs::read_to_string(h.data.join("agents/scout.md")).unwrap();
        assert!(disk.contains("org: \"GSC\"\n"), "{disk}");
    });
}

#[test]
fn agents_list_tool_surfaces_org_in_text_and_structured_json() {
    with_engine_lock(async {
        let h = Harness::start(
            "agents-list-org",
            &[
                (
                    "alpha",
                    "---\ntitle: Alpha\norg: \"4aDay\"\nroles: [builder]\n---\nAlpha charter.\n",
                ),
                ("beta", "---\ntitle: Beta\n---\nBeta charter.\n"),
            ],
        )
        .await;
        let theuth_desk = runtime::SessionId::new();
        h.shared.set_desk(AgentName::DEFAULT, theuth_desk);

        let out = AgentsListTool
            .call(AgentsListArgs { all: true }, h.cx(theuth_desk))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);

        // Text output includes `org: 4aDay` (before `roles:`) for tagged agents and omits it for untagged ones.
        let alpha_line = out
            .content
            .lines()
            .find(|l| l.starts_with("alpha "))
            .expect("alpha line missing");
        assert!(
            alpha_line.contains(" org: 4aDay roles: builder"),
            "{alpha_line}"
        );
        let beta_line = out
            .content
            .lines()
            .find(|l| l.starts_with("beta "))
            .expect("beta line missing");
        assert!(!beta_line.contains("org:"), "{beta_line}");

        // Structured JSON includes `"org": "4aDay"` when set and `"org": null` when absent.
        let rows = out.structured.unwrap();
        let arr = rows.as_array().unwrap();
        let alpha_row = arr
            .iter()
            .find(|r| r["name"] == "alpha")
            .expect("alpha structured row missing");
        assert_eq!(alpha_row["org"], serde_json::json!("4aDay"));
        let beta_row = arr
            .iter()
            .find(|r| r["name"] == "beta")
            .expect("beta structured row missing");
        assert_eq!(beta_row.get("org"), Some(&serde_json::Value::Null));
    });
}
