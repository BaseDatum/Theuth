use super::*;

use std::collections::BTreeMap;

use tools::profiles::{put_profile, resolve_profiles};
use tools::{GroupState, Profile, Risk};

fn profile(name: &str, groups: &[(&str, GroupState)], mcp: &[&str]) -> Profile {
    Profile {
        name: name.into(),
        description: None,
        groups: groups
            .iter()
            .map(|(g, s)| ((*g).to_owned(), *s))
            .collect::<BTreeMap<_, _>>(),
        skills: Vec::new(),
        mcp: mcp.iter().map(|m| (*m).to_owned()).collect(),
        tools: Vec::new(),
    }
}

/// An agent that lets its sessions' subagents exceed them (`subagents_exceed_parent`).
struct ExceedGate;

#[async_trait::async_trait]
impl AgentLimitGate for ExceedGate {
    async fn check_spawn(
        &self,
        _parent: SessionId,
        _lineage: &[SessionId],
        _live_children: &[LiveChildInfo],
    ) -> LimitDecision {
        LimitDecision::Allow
    }

    async fn check_model_call(&self, _session: SessionId, _lineage: &[SessionId]) -> LimitDecision {
        LimitDecision::Allow
    }

    fn subagents_may_exceed(&self, _lineage: &[SessionId]) -> Option<String> {
        Some("ops".into())
    }
}

fn spawn(parent: SessionId, profiles: Option<&[&str]>, cap: Option<Risk>) -> SpawnChild {
    SpawnChild {
        parent,
        name: Some(format!("k{}", uuid::Uuid::now_v7())),
        role: None,
        task: "look around".into(),
        agent: None,
        cwd: None,
        model: None,
        effort: None,
        cap,
        skills: Vec::new(),
        call_id: String::new(),
        progress: true,
        profiles: profiles.map(|p| p.iter().map(|s| (*s).to_owned()).collect()),
    }
}

/// A parent on a narrow profile (browser off, sandbox on request, no MCP) capped `read_only`;
/// the `wide` profile (browser and sandbox included, `mcp:prod`) on disk.
async fn fixture() -> (
    crate::TestDir,
    crate::TestDir,
    ActorRef<tools::ToolRegistry>,
    ActorRef<Agents>,
    Arc<parking_lot::RwLock<Option<Arc<dyn AgentLimitGate>>>>,
    SessionId,
) {
    let reg_dir = crate::test_dir("subagent-profiles-reg");
    let reg = tools::registry::start(&runtime::Runtime::new(
        figment::Figment::new(),
        reg_dir.path().to_path_buf(),
    ))
    .await
    .unwrap();
    let (scratch, mut a) = agents_with(true).await;
    Arc::make_mut(&mut a.cfg).subagents.max_depth = 2;
    put_profile(
        &a.rt.data_dir,
        profile(
            "wide",
            &[
                ("browser", GroupState::Included),
                ("sandbox", GroupState::Included),
            ],
            &["mcp:prod"],
        ),
    )
    .unwrap();
    let (chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
    let narrow = resolve_profiles(
        &[profile(
            "narrow",
            &[
                ("browser", GroupState::Off),
                ("sandbox", GroupState::OnRequest),
            ],
            &[],
        )],
        &[],
        &[],
        1,
    )
    .unwrap();
    a.install_frozen_loadout(chat, narrow).await;
    reg.ask(tools::SetCap {
        session: chat,
        cap: Some(Risk::ReadOnly),
    })
    .await
    .unwrap();
    let gate = a.limit_gate.clone();
    let agents = <Agents as kameo::actor::Spawn>::spawn(a);
    (scratch, reg_dir, reg, agents, gate, chat)
}

async fn loadout_of(reg: &ActorRef<tools::ToolRegistry>, s: SessionId) -> tools::SessionLoadout {
    reg.ask(tools::GetLoadout(s)).await.unwrap().expect("a frozen loadout")
}

/// `spawn_subagent(profile)`: a child asking for more than its parent gets the intersection
/// (tools and risk ceiling) and the result names what was dropped; without `profile` it gets
/// the parent's own tools and nothing is dropped; an unknown profile spawns nothing.
#[test]
fn a_broader_profile_is_cut_to_the_parent_and_the_result_names_the_drops() {
    crate::with_test_registry(async {
        let (_s, _r, reg, agents, _gate, chat) = fixture().await;
        let (_, child, notice) = agents
            .ask(spawn(chat, Some(&["wide"]), Some(Risk::Destructive)))
            .await
            .unwrap();
        let notice = notice.expect("the drops are reported");
        for dropped in [
            "group browser (included → off)",
            "group sandbox (included → on_request)",
            "mcp:prod",
            "risk ceiling destructive → read_only",
        ] {
            assert!(notice.contains(dropped), "{dropped}: {notice}");
        }
        let l = loadout_of(&reg, child).await;
        assert_eq!(l.effective_group_state("browser"), GroupState::Off);
        assert_eq!(l.effective_group_state("sandbox"), GroupState::OnRequest);
        assert!(!l.is_mcp_server_callable("prod"));
        assert_eq!(
            reg.ask(tools::EffectiveCap(child)).await.unwrap(),
            Some(Risk::ReadOnly)
        );

        // (The test harness has one native slot: a queue notice may come, never a drop.)
        let (_, plain, notice) = agents.ask(spawn(chat, None, None)).await.unwrap();
        assert!(!notice.unwrap_or_default().contains("dropped"));
        assert_eq!(
            loadout_of(&reg, plain).await.effective_group_state("sandbox"),
            GroupState::OnRequest
        );

        let e = agents
            .ask(spawn(chat, Some(&["no-such-profile"]), None))
            .await
            .unwrap_err();
        assert!(e.to_string().contains("no-such-profile"), "{e}");
    });
}

/// Each owner override — harness-wide, the parent session's switch, the parent's agent —
/// alone lets the child have the full profile and ceiling it asked for, and the result says
/// which one allowed it.
#[test]
fn each_owner_override_gives_the_full_profile() {
    crate::with_test_registry(async {
        let (_s, _r, reg, agents, gate, chat) = fixture().await;
        for which in ["harness", "session", "agent"] {
            match which {
                "harness" => {
                    agents
                        .ask(crate::SetSubagentsExceedParent { on: true })
                        .await
                        .unwrap();
                }
                "session" => agents
                    .ask(crate::SetSessionSubagentsExceed {
                        session: chat,
                        on: true,
                    })
                    .await
                    .unwrap(),
                _ => *gate.write() = Some(Arc::new(ExceedGate)),
            }
            let (_, child, notice) = agents
                .ask(spawn(chat, Some(&["wide"]), Some(Risk::Destructive)))
                .await
                .unwrap();
            let notice = notice.unwrap_or_default();
            let why = match which {
                "harness" => "harness-wide",
                "session" => "for the parent session",
                _ => "for agent `ops`",
            };
            assert!(
                notice.contains("more than your own tools") && notice.contains(why),
                "{which}: {notice}"
            );
            assert!(!notice.contains("dropped"), "{which}: {notice}");
            let l = loadout_of(&reg, child).await;
            assert_eq!(l.effective_group_state("browser"), GroupState::Included, "{which}");
            assert!(l.is_mcp_server_callable("prod"), "{which}");
            assert_eq!(reg.ask(tools::EffectiveCap(child)).await.unwrap(), None, "{which}");

            match which {
                "harness" => {
                    agents
                        .ask(crate::SetSubagentsExceedParent { on: false })
                        .await
                        .unwrap();
                }
                "session" => agents
                    .ask(crate::SetSessionSubagentsExceed {
                        session: chat,
                        on: false,
                    })
                    .await
                    .unwrap(),
                _ => *gate.write() = None,
            }
        }
        let state = agents
            .ask(crate::GetSubagentExceed {
                session: Some(chat),
            })
            .await
            .unwrap();
        assert_eq!(state, crate::SubagentExceedState::default());
    });
}

/// A restart with other profiles (the sidebar's and the session menu's) cannot widen a
/// subagent past its parent; with the parent's switch on it can.
#[test]
fn a_restart_cannot_widen_a_subagent_past_its_parent() {
    crate::with_test_registry(async {
        let (_s, _r, _reg, agents, _gate, chat) = fixture().await;
        let restart = |session| crate::RestartWithProfiles {
            session,
            profiles: vec!["wide".into()],
            tools_extra: Vec::new(),
            never: Vec::new(),
        };
        let (_, child, _) = agents.ask(spawn(chat, None, None)).await.unwrap();
        let r = agents.ask(restart(child)).await.unwrap();
        assert_eq!(r.loadout.effective_group_state("browser"), GroupState::Off);
        assert!(!r.loadout.is_mcp_server_callable("prod"));
        assert!(
            r.dropped.iter().any(|d| d == "group browser (included → off)"),
            "{:?}",
            r.dropped
        );

        agents
            .ask(crate::SetSessionSubagentsExceed {
                session: chat,
                on: true,
            })
            .await
            .unwrap();
        let r = agents.ask(restart(r.new_session)).await.unwrap();
        assert_eq!(r.loadout.effective_group_state("browser"), GroupState::Included);
        assert!(r.dropped.is_empty(), "{:?}", r.dropped);
    });
}

/// The overrides are the owner's: an agent's RPC call (the internal peer behind the MCP
/// server) cannot set the harness-wide or the per-session switch; it can read them.
#[test]
fn an_agent_cannot_set_an_override() {
    use crate::rpc_settings::AgentSettingsApiServer as _;
    use crate::rpc_tooling::AgentToolingApiServer as _;
    crate::with_test_registry(async {
        let d = crate::test_dir("subagent-exceed-rpc");
        let rt = runtime::Runtime::new(figment::Figment::new(), d.path().to_path_buf());
        let server = rpc_core::Server::new(rt);
        let mut internal = jsonrpsee::Extensions::new();
        internal.insert(rpc_core::RpcPeer::internal());
        let e = server
            .set_subagents_exceed_parent(&internal, true)
            .await
            .unwrap_err();
        assert_eq!(e.code(), rpc_core::UNAUTHORIZED, "{e:?}");
        let e = server
            .set_session_subagent_exceed(&internal, SessionId::new(), true)
            .await
            .unwrap_err();
        assert_eq!(e.code(), rpc_core::UNAUTHORIZED, "{e:?}");
    });
}
