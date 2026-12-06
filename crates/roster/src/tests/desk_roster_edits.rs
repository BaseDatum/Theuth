//! Root `theuth` desk `agent_put` policy, `reports_to` cycle/existence validation,
//! RPC round-trip persistence, UTF-8 preservation, and desk manual template tests.

use super::*;
use crate::rpc::BoardsApiServer as _;
use crate::tools::{
    AgentProposeArgs, AgentProposeTool, AgentPutArgs, AgentPutTool, AgentsListArgs, AgentsListTool,
};
use ::tools::{Retention, SessionResources, Tool as _, ToolCx};

/// Drop guard that always unregisters `ROSTER_ACTOR`, kills the actor, and
/// removes the temporary data directory — even if an assertion panics.
struct Harness {
    data: PathBuf,
    rt: Runtime,
    shared: Arc<Shared>,
    store: store::Store,
    actor: ActorRef<Roster>,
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
        }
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
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.actor.kill();
        unregister(&[ROSTER_ACTOR]);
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
        charter: charter.into(),
        model: None,
        effort: None,
        budget: None,
        tools: None,
        mcp: None,
        capabilities: None,
        memory_model: None,
        memory_effort: None,
        isolated_memory: false,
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
                    paused: false,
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
                    paused: true,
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
                    paused: false,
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
                    paused: false,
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
                    paused: false,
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
                    paused: false,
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
                    paused: false,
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
        let self_rpc = server.agent_put(a_file.clone()).await.unwrap_err();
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
                    paused: false,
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
        let three_hop_rpc = server.agent_put(a_file).await.unwrap_err();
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
                    paused: false,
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
        let rpc_err = server.agent_put(ops.clone()).await.unwrap_err();
        assert!(
            rpc_err.message().contains("ghost") && rpc_err.message().contains("no such agent"),
            "{}",
            rpc_err.message()
        );

        // Missing/empty reports_to via RPC defaults to `theuth`.
        ops.reports_to = String::new();
        server.agent_put(ops).await.unwrap();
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

        server.agent_put(decoded).await.unwrap();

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
                    paused: false,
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
                    paused: false,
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
                    paused: false,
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
