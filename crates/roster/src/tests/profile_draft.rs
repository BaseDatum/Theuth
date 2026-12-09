use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agent::profiles::assemble_profile_request;
use agent::rpc_profiles::ProfilesApiServer as _;
use jsonrpsee::Extensions;
use kameo::actor::{ActorRef, Spawn as _};
use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::Deserialize;
use tools::builtins::CATEGORIES;
use tools::profiles::{
    GroupState, Profile, profile_path, profiles_dir, put_profile, resolve_profiles,
};
use tools::{
    Invoke, ListPrompts, ListToolCatalog, ListTools, RegisterTool, Risk, SetLoadout, Tool,
    ToolCall, ToolCx, ToolOutput, ToolRegistry,
};

use super::{RegistryGuard, file, roster_on, tmp, with_engine_lock};
use crate::profile_draft::{
    ProfileDraftArgs, ProfileDraftCard, ProfileDraftChoice, ProfileDraftStore, ProfileDraftTool,
};
use crate::rpc::BoardsApiServer as _;
use crate::{GetAgent, PutAgent, ROSTER_ACTOR, Roster, SetAgentProfiles};

#[derive(Deserialize, JsonSchema)]
struct EmptyArgs {}

macro_rules! stub_tool {
    ($struct_name:ident, $tool_name:literal, $desc:literal) => {
        struct $struct_name;

        #[async_trait::async_trait]
        impl Tool for $struct_name {
            const NAME: &'static str = $tool_name;
            const RISK: Risk = Risk::ReadOnly;
            const RETURNS: &'static str = "str";
            const CONSUMES_SECRETS: bool = false;
            type Args = EmptyArgs;

            fn description(&self) -> String {
                $desc.to_owned()
            }

            async fn call(&self, _: EmptyArgs, _: ToolCx) -> anyhow::Result<ToolOutput> {
                Ok(ToolOutput::ok(concat!("ran:", $tool_name)))
            }
        }
    };
}

stub_tool!(
    StubModelEval,
    "model_eval",
    "Evaluate a parametric 3D model script and return mesh statistics."
);
stub_tool!(
    StubModelExport,
    "model_export",
    "Export a 3D mesh to STL, GLB, or OBJ format for 3D printing."
);
stub_tool!(
    StubBrowserOpen,
    "browser_open",
    "Open a URL in a headless browser session and inspect DOM elements."
);
stub_tool!(
    StubCodeFind,
    "code_find",
    "Search symbols and call sites across a software repository index."
);

struct Harness {
    _guard: RegistryGuard,
    _peer_guard: rpc_core::RpcPeerGuard,
    data: PathBuf,
    rt: Runtime,
    reg: ActorRef<ToolRegistry>,
    agents: ActorRef<agent::Agents>,
    roster: ActorRef<Roster>,
    server: rpc_core::Server,
    owner_ext: Extensions,
    tool: ProfileDraftTool,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.rt.shutdown.cancel();
        self.roster.kill();
        self.agents.kill();
        self.reg.kill();
    }
}

async fn setup_harness(tag: &str) -> Harness {
    let guard = RegistryGuard::new(&[
        ROSTER_ACTOR,
        agent::AGENT_ACTOR,
        ::tools::REGISTRY_ACTOR,
        ::tools::APPROVAL_ACTOR,
        ::tools::ASK_ACTOR,
        ::tools::JOBS_ACTOR,
    ]);
    let data = tmp(tag);
    // Install a skill so skills validation has a live skill to check against.
    let skills_dir = agent::skills::dir(&data);
    std::fs::create_dir_all(&skills_dir).unwrap();
    std::fs::write(
        skills_dir.join("forma.md"),
        "---\nname: forma\ndescription: Parametric 3D modeling\n---\n# Forma\n",
    )
    .unwrap();

    let cfg = figment::Figment::new()
        .merge(("tools.approvals", false))
        .merge(("tools.login_path", false));
    let rt = Runtime::new(cfg, data.clone());
    let reg = ::tools::registry::start(&rt).await.unwrap();
    for t in [
        Arc::new(StubModelEval) as ::tools::DynTool,
        Arc::new(StubModelExport) as ::tools::DynTool,
        Arc::new(StubBrowserOpen) as ::tools::DynTool,
        Arc::new(StubCodeFind) as ::tools::DynTool,
    ] {
        reg.ask(RegisterTool(t)).await.unwrap();
    }
    let tool = ProfileDraftTool::new(rt.clone());
    reg.ask(RegisterTool(Arc::new(ProfileDraftTool::new(rt.clone()))))
        .await
        .unwrap();

    let agents = agent::spawn_test_agents(rt.clone(), |_: &str| true)
        .await
        .unwrap();
    let r = roster_on(rt.clone(), &data).await;
    let roster = Roster::spawn(r);
    roster.register(ROSTER_ACTOR).unwrap();

    // Seed a roster agent `ops` that tests can target with `assign_to`.
    let ops = file::parse("ops", "Ops specialist.").unwrap();
    roster.ask(PutAgent(ops)).await.unwrap();

    let (peer, peer_guard) = rpc_core::RpcPeer::open();
    let mut owner_ext = Extensions::new();
    owner_ext.insert(peer);
    let server = rpc_core::Server::new(rt.clone());

    Harness {
        _guard: guard,
        _peer_guard: peer_guard,
        data,
        rt,
        reg,
        agents,
        roster,
        server,
        owner_ext,
        tool,
    }
}

/// Built-ins are always listed; a draft must not write a user YAML under `profiles/`.
fn assert_no_user_profile_files(data: &std::path::Path) {
    let dir = profiles_dir(data);
    let files: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".yaml") || n.ends_with(".yml"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        files.is_empty(),
        "profile_draft must not write a user profile file: {files:?}"
    );
}

fn tool_cx(h: &Harness) -> ToolCx {
    ToolCx {
        session: SessionId::new(),
        call_id: format!("call-{}", uuid::Uuid::new_v4().simple()),
        quiet: true,
        resources: ::tools::SessionResources::durable_arc(&h.data),
        cancel: h.rt.shutdown.child_token(),
        promote_after: None,
    }
}

fn edited_named(name: &str) -> Profile {
    Profile {
        name: name.into(),
        description: Some("Parametric 3D modeling and export".into()),
        groups: BTreeMap::from([
            ("3d".into(), GroupState::Included),
            ("files".into(), GroupState::Included),
            ("shell".into(), GroupState::OnRequest),
        ]),
        skills: vec!["forma".into()],
        mcp: vec![],
        tools: vec![],
    }
}

fn sample_3d_args(assign_to: Option<&str>) -> ProfileDraftArgs {
    ProfileDraftArgs {
        name: "3d-printing".into(),
        description: Some("Parametric 3D modeling and export".into()),
        groups: BTreeMap::from([
            ("3d".into(), GroupState::Included),
            ("files".into(), GroupState::Included),
            ("shell".into(), GroupState::OnRequest),
        ]),
        skills: vec!["forma".into()],
        mcp: vec![],
        tools: vec![],
        assign_to: assign_to.map(str::to_owned),
    }
}

/// Test 1: `profile_draft` writes no profile file and makes no agent change.
#[test]
fn profile_draft_writes_no_profile_file_and_no_agent_change() {
    with_engine_lock(async {
        let h = setup_harness("pd-no-write").await;
        let out = h
            .tool
            .call(sample_3d_args(Some("ops")), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "expected draft ok, got: {}", out.content);

        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();
        assert_eq!(card.name, "3d-printing");
        assert_eq!(
            card.description.as_deref(),
            Some("Parametric 3D modeling and export")
        );
        assert_eq!(card.groups.get("3d"), Some(&GroupState::Included));
        assert_eq!(card.groups.get("files"), Some(&GroupState::Included));
        assert_eq!(card.groups.get("shell"), Some(&GroupState::OnRequest));
        assert_eq!(card.groups.get("browser"), Some(&GroupState::Off));
        assert_eq!(card.skills, vec!["forma".to_owned()]);
        assert_eq!(card.assign_to.as_deref(), Some("ops"));
        assert!(card.token_size > 0);
        assert!(card.everything_token_size >= card.token_size);
        assert!(ProfileDraftStore::for_runtime(&h.rt).contains(&card.draft_id));

        // Nothing written on disk and no agent change.
        assert!(
            !profile_path(&h.data, "3d-printing").exists(),
            "profile_draft must not write a profile YAML file"
        );
        assert_no_user_profile_files(&h.data);
        let ops = h.roster.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(
            ops.profiles, None,
            "profile_draft must not modify target agent's profiles"
        );
    });
}

/// Test 2: `profile_draft_decide` with `save` writes the profile so `profiles_list` shows it.
#[test]
fn profile_draft_decide_save_writes_profile_visible_in_profiles_list() {
    with_engine_lock(async {
        let h = setup_harness("pd-decide-save").await;
        let out = h
            .tool
            .call(sample_3d_args(None), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();

        // Non-owner (guest) connection is refused (audience = owner).
        let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1u8; 32], [2u8; 32]);
        let mut guest_ext = Extensions::new();
        guest_ext.insert(guest_peer);
        let guest_err = h
            .server
            .profile_draft_decide(
                &guest_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            guest_err.message().contains("owner only"),
            "guest must be refused: {guest_err}"
        );

        let res = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.choice, ProfileDraftChoice::Save);
        assert_eq!(res.saved_profile.as_deref(), Some("3d-printing"));
        assert_eq!(res.assigned_to, None);
        assert!(profile_path(&h.data, "3d-printing").exists());

        let listed = h.server.profiles_list(&h.owner_ext).await.unwrap();
        assert!(
            listed.iter().any(|p| p.name == "3d-printing"),
            "profiles_list must include saved profile: {listed:?}"
        );

        // Already-decided draft_id is rejected on second call.
        let again = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                None,
            )
            .await;
        assert!(again.is_err(), "re-deciding a saved draft must error");

        // `edited` replaces the draft before acting.
        let out2 = h
            .tool
            .call(sample_3d_args(None), tool_cx(&h))
            .await
            .unwrap();
        let card2: ProfileDraftCard =
            serde_json::from_value(out2.structured.expect("card payload")).unwrap();
        let edited = Profile {
            name: "3d-edited".into(),
            description: Some("Edited in card".into()),
            groups: BTreeMap::from([("3d".into(), GroupState::Included)]),
            skills: vec!["forma".into()],
            mcp: vec![],
            tools: vec![],
        };
        let res2 = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card2.draft_id,
                ProfileDraftChoice::Save,
                None,
                Some(edited),
            )
            .await
            .unwrap();
        assert_eq!(res2.saved_profile.as_deref(), Some("3d-edited"));
        assert!(profile_path(&h.data, "3d-edited").exists());
    });
}

/// Test 3: `profile_draft_decide` with `save_and_assign` saves the profile and adds it to the
/// agent's existing profiles (keeping all existing profiles).
#[test]
fn profile_draft_decide_save_and_assign_keeps_existing_profiles() {
    with_engine_lock(async {
        let h = setup_harness("pd-save-assign").await;

        // Pre-seed an existing profile and assign it to `ops`.
        put_profile(
            &h.data,
            Profile {
                name: "existing-dev".into(),
                description: Some("Existing profile".into()),
                groups: BTreeMap::from([("code".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            },
        )
        .unwrap();
        h.roster
            .ask(SetAgentProfiles {
                name: "ops".into(),
                profiles: Some(vec!["existing-dev".into()]),
                tools_extra: vec!["model_eval".into()],
                never: vec!["browser".into()],
            })
            .await
            .unwrap();

        let out = h
            .tool
            .call(sample_3d_args(Some("ops")), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();

        let res = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id,
                ProfileDraftChoice::SaveAndAssign,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.saved_profile.as_deref(), Some("3d-printing"));
        assert_eq!(res.assigned_to.as_deref(), Some("ops"));
        assert_eq!(
            res.agent_profiles,
            Some(vec!["existing-dev".to_owned(), "3d-printing".to_owned()])
        );

        let ops = h.roster.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(
            ops.profiles,
            Some(vec!["existing-dev".to_owned(), "3d-printing".to_owned()]),
            "existing profiles must be kept when adding the new profile"
        );
        assert_eq!(ops.tools_extra, vec!["model_eval".to_owned()]);
        assert_eq!(ops.never, vec!["browser".to_owned()]);
        assert!(profile_path(&h.data, "3d-printing").exists());
    });
}

/// Save and save_and_assign refuse a built-in or existing user name, write nothing,
/// leave the draft pending, and still save once `edited` renames it.
#[test]
fn profile_draft_decide_refuses_builtin_and_user_name_clash() {
    with_engine_lock(async {
        let h = setup_harness("pd-name-clash").await;

        put_profile(
            &h.data,
            Profile {
                name: "kept-user".into(),
                description: Some("do not overwrite".into()),
                groups: BTreeMap::from([("files".into(), GroupState::Included)]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            },
        )
        .unwrap();
        let user_path = profile_path(&h.data, "kept-user");
        let original = std::fs::read(&user_path).unwrap();

        h.roster
            .ask(SetAgentProfiles {
                name: "ops".into(),
                profiles: Some(vec!["kept-user".into()]),
                tools_extra: vec!["model_eval".into()],
                never: vec!["browser".into()],
            })
            .await
            .unwrap();
        let before = h.roster.ask(GetAgent("ops".into())).await.unwrap();

        let out = h
            .tool
            .call(sample_3d_args(Some("ops")), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();

        let builtin_err = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                Some(edited_named("coding")),
            )
            .await
            .unwrap_err();
        assert!(
            builtin_err.message().contains("built-in") && builtin_err.message().contains("coding"),
            "{builtin_err}"
        );
        assert!(!profile_path(&h.data, "coding").exists());
        assert!(ProfileDraftStore::for_runtime(&h.rt).contains(&card.draft_id));

        let user_err = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                Some(edited_named("kept-user")),
            )
            .await
            .unwrap_err();
        assert!(
            user_err.message().contains("already exists")
                && user_err.message().contains("kept-user"),
            "{user_err}"
        );
        assert_eq!(std::fs::read(&user_path).unwrap(), original);

        let assign_err = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::SaveAndAssign,
                Some("ops".into()),
                Some(edited_named("coding")),
            )
            .await
            .unwrap_err();
        assert!(assign_err.message().contains("built-in"), "{assign_err}");
        let ops = h.roster.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(
            ops.profiles, before.profiles,
            "agent profiles must be unchanged"
        );
        assert_eq!(ops.tools_extra, before.tools_extra);
        assert_eq!(ops.never, before.never);
        assert!(!profile_path(&h.data, "coding").exists());
        assert_eq!(std::fs::read(&user_path).unwrap(), original);
        assert!(ProfileDraftStore::for_runtime(&h.rt).contains(&card.draft_id));

        let res = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                Some(edited_named("3d-fresh")),
            )
            .await
            .unwrap();
        assert_eq!(res.saved_profile.as_deref(), Some("3d-fresh"));
        assert!(profile_path(&h.data, "3d-fresh").exists());
        assert!(!ProfileDraftStore::for_runtime(&h.rt).contains(&card.draft_id));
        assert_eq!(std::fs::read(&user_path).unwrap(), original);
    });
}

/// Test 4: `profile_draft_decide` with `discard` changes nothing and drops the draft.
#[test]
fn profile_draft_decide_discard_changes_nothing_and_drops_draft() {
    with_engine_lock(async {
        let h = setup_harness("pd-discard").await;
        let out = h
            .tool
            .call(sample_3d_args(Some("ops")), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();

        let res = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Discard,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.choice, ProfileDraftChoice::Discard);
        assert_eq!(res.saved_profile, None);
        assert_eq!(res.assigned_to, None);

        // Nothing written, agent untouched, draft gone.
        assert!(!profile_path(&h.data, "3d-printing").exists());
        assert_no_user_profile_files(&h.data);
        let ops = h.roster.ask(GetAgent("ops".into())).await.unwrap();
        assert_eq!(ops.profiles, None);
        assert!(!ProfileDraftStore::for_runtime(&h.rt).contains(&card.draft_id));

        // Second decide on discarded draft errors.
        let again = h
            .server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id,
                ProfileDraftChoice::Save,
                None,
                None,
            )
            .await;
        assert!(again.is_err(), "deciding a discarded draft must error");
    });
}

/// Test 5: an invalid group is refused with a tool error that lists the valid group ids.
#[test]
fn profile_draft_invalid_group_refused_listing_valid_ids() {
    with_engine_lock(async {
        let h = setup_harness("pd-invalid-group").await;
        let bad = ProfileDraftArgs {
            name: "bad-groups".into(),
            description: None,
            groups: BTreeMap::from([("not-a-real-group".into(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
            assign_to: None,
        };
        let out = h.tool.call(bad, tool_cx(&h)).await.unwrap();
        assert!(out.is_error, "invalid group must be refused");
        assert!(
            out.content.contains("not-a-real-group"),
            "error must name the invalid group: {}",
            out.content
        );
        for cat in CATEGORIES {
            assert!(
                out.content.contains(cat.id),
                "error must list valid group `{}`: {}",
                cat.id,
                out.content
            );
        }
        assert_no_user_profile_files(&h.data);

        // Also check unknown tool, unknown skill, and unknown MCP server list valid ids.
        let bad_tool = ProfileDraftArgs {
            tools: vec!["totally_fake_tool".into()],
            ..sample_3d_args(None)
        };
        let out_t = h.tool.call(bad_tool, tool_cx(&h)).await.unwrap();
        assert!(out_t.is_error);
        assert!(
            out_t.content.contains("model_eval") && out_t.content.contains("valid builtins"),
            "invalid builtin tool error must list valid builtins: {}",
            out_t.content
        );

        let bad_skill = ProfileDraftArgs {
            skills: vec!["no-such-skill".into()],
            ..sample_3d_args(None)
        };
        let out_s = h.tool.call(bad_skill, tool_cx(&h)).await.unwrap();
        assert!(out_s.is_error);
        assert!(
            out_s.content.contains("forma") && out_s.content.contains("valid skills"),
            "invalid skill error must list valid skills: {}",
            out_s.content
        );

        let bad_mcp = ProfileDraftArgs {
            mcp: vec!["mcp:ghost-server".into()],
            ..sample_3d_args(None)
        };
        let out_m = h.tool.call(bad_mcp, tool_cx(&h)).await.unwrap();
        assert!(out_m.is_error);
        assert!(
            out_m.content.contains("valid MCP servers"),
            "invalid MCP error must list valid MCP servers: {}",
            out_m.content
        );
    });
}

/// Test 6: the card's `token_size` equals `profiles_list`'s measured `token_size` for the saved profile.
#[test]
fn profile_draft_card_token_size_equals_profiles_list_measured_token_size() {
    with_engine_lock(async {
        let h = setup_harness("pd-token-size").await;
        let out = h
            .tool
            .call(sample_3d_args(None), tool_cx(&h))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let card: ProfileDraftCard =
            serde_json::from_value(out.structured.expect("card payload")).unwrap();
        assert!(card.token_size > 0);
        assert!(
            card.token_size < card.everything_token_size,
            "narrow draft ({}) should measure smaller than Everything ({})",
            card.token_size,
            card.everything_token_size
        );

        h.server
            .profile_draft_decide(
                &h.owner_ext,
                card.draft_id.clone(),
                ProfileDraftChoice::Save,
                None,
                None,
            )
            .await
            .unwrap();

        let listed = h.server.profiles_list(&h.owner_ext).await.unwrap();
        let saved = listed
            .iter()
            .find(|p| p.name == "3d-printing")
            .expect("saved profile in profiles_list");
        assert_eq!(
            card.token_size, saved.token_size,
            "card token_size must equal profiles_list's measured token_size"
        );
        assert_eq!(card.measured_bytes, saved.measured_bytes);
        assert_eq!(card.token_model, saved.token_model);
    });
}

/// Test 7: an agent with `roster` group Off has `profile_draft` absent from its tools and
/// refused at dispatch.
#[test]
fn agent_with_roster_group_off_cannot_see_or_call_profile_draft() {
    with_engine_lock(async {
        let h = setup_harness("pd-gating").await;
        let session = SessionId::new();
        let files_only = Profile {
            name: "files-only".into(),
            description: None,
            groups: BTreeMap::from([("files".into(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };
        let loadout = resolve_profiles(&[files_only], &[], &[], 1_000).unwrap();
        assert_eq!(loadout.effective_group_state("roster"), GroupState::Off);
        h.reg
            .ask(SetLoadout {
                session,
                loadout: Some(loadout.clone()),
            })
            .await
            .unwrap();

        // 1. Absent from ListTools and from assembled request prompt + tools[].
        let specs = h.reg.ask(ListTools(Some(session))).await.unwrap();
        assert!(
            !specs.iter().any(|s| s.name == "profile_draft"),
            "profile_draft must be absent from ListTools when roster group is off"
        );
        let catalog = h.reg.ask(ListToolCatalog).await.unwrap();
        let prompts = h.reg.ask(ListPrompts).await.unwrap();
        let assembled = assemble_profile_request(
            &h.data,
            &loadout,
            &catalog,
            prompts,
            true,
            true,
            true,
            "anthropic/claude-sonnet-4-6",
        );
        let sys = assembled.request.system.as_deref().unwrap_or("");
        let tools_json = serde_json::to_string(&assembled.request.tools).unwrap();
        assert!(
            !sys.contains("profile_draft"),
            "profile_draft leaked into system prompt when roster is off"
        );
        assert!(
            !tools_json.contains("profile_draft"),
            "profile_draft leaked into direct tools[] when roster is off"
        );

        // 2. Refused at dispatch by ToolRegistry::Invoke.
        let out = h
            .reg
            .ask(Invoke(ToolCall {
                id: "call-gated-pd".into(),
                name: "profile_draft".into(),
                args: serde_json::to_value(sample_3d_args(None)).unwrap(),
                session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            out.is_error,
            "profile_draft must be refused at dispatch when roster group is off"
        );
        assert!(
            out.content.contains("disabled by this session's profile")
                && out.content.contains("roster"),
            "expected roster profile refusal, got: {}",
            out.content
        );

        // Contrast: a session with `roster: included` CAN see and invoke `profile_draft`.
        let allowed_session = SessionId::new();
        let with_roster = Profile {
            name: "with-roster".into(),
            description: None,
            groups: BTreeMap::from([("roster".into(), GroupState::Included)]),
            skills: vec![],
            mcp: vec![],
            tools: vec![],
        };
        let allowed_loadout = resolve_profiles(&[with_roster], &[], &[], 1_000).unwrap();
        h.reg
            .ask(SetLoadout {
                session: allowed_session,
                loadout: Some(allowed_loadout),
            })
            .await
            .unwrap();
        let allowed_specs = h.reg.ask(ListTools(Some(allowed_session))).await.unwrap();
        assert!(
            allowed_specs.iter().any(|s| s.name == "profile_draft"),
            "profile_draft must be present when roster group is included"
        );
        let ok_out = h
            .reg
            .ask(Invoke(ToolCall {
                id: "call-allowed-pd".into(),
                name: "profile_draft".into(),
                args: serde_json::to_value(sample_3d_args(None)).unwrap(),
                session: allowed_session,
                quiet: true,
            }))
            .await
            .unwrap();
        assert!(
            !ok_out.is_error,
            "profile_draft must succeed when roster group is included: {}",
            ok_out.content
        );
    });
}

/// Scope addition test: `profile_measure(P)` on an unsaved profile matches `profiles_list`'s
/// measured `token_size` after `profile_put(P)`, and `everything_size` equals Everything's
/// measured size from the assembled request.
#[test]
fn profile_measure_matches_profiles_list_and_everything_size() {
    with_engine_lock(async {
        let h = setup_harness("pd-measure-rpc").await;

        let unsaved = Profile {
            name: "3d-printing".into(),
            description: Some("Parametric 3D modeling and export".into()),
            groups: BTreeMap::from([
                ("3d".into(), GroupState::Included),
                ("files".into(), GroupState::Included),
                ("shell".into(), GroupState::OnRequest),
            ]),
            skills: vec!["forma".into()],
            mcp: vec![],
            tools: vec![],
        };

        // Guest connection is refused (same owner audience as `profiles_list`).
        let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1u8; 32], [2u8; 32]);
        let mut guest_ext = Extensions::new();
        guest_ext.insert(guest_peer);
        let guest_err = h
            .server
            .profile_measure(&guest_ext, unsaved.clone())
            .await
            .unwrap_err();
        assert!(
            guest_err.message().contains("owner only"),
            "guest must be refused by profile_measure: {guest_err}"
        );

        // Measure BEFORE saving: writes nothing to disk.
        let measured = h
            .server
            .profile_measure(&h.owner_ext, unsaved.clone())
            .await
            .unwrap();
        assert!(
            !profile_path(&h.data, "3d-printing").exists(),
            "profile_measure must not write any profile file"
        );
        assert!(measured.token_size > 0);
        assert!(
            measured.token_size < measured.everything_size,
            "narrow profile ({}) must measure smaller than Everything ({})",
            measured.token_size,
            measured.everything_size
        );

        // Independent Everything measurement from assembled request must match `everything_size`.
        let catalog = h.reg.ask(ListToolCatalog).await.unwrap();
        let prompts = h.reg.ask(ListPrompts).await.unwrap();
        let cfg = h.agents.ask(agent::GetProfileMeasureConfig).await.unwrap();
        let everything = assemble_profile_request(
            &h.data,
            &tools::profiles::SessionLoadout::everything(0),
            &catalog,
            prompts,
            cfg.runtime_only,
            cfg.status_tool,
            cfg.has_pool,
            &cfg.model,
        );
        assert_eq!(
            measured.everything_size, everything.token_size,
            "profile_measure everything_size must equal Everything's measured assembled token size"
        );
        assert_eq!(
            measured.everything_measured_bytes,
            everything.measured_bytes
        );

        // Also matches `profile_draft`'s card measurement (shared path).
        let draft_out = h
            .tool
            .call(sample_3d_args(None), tool_cx(&h))
            .await
            .unwrap();
        let card: ProfileDraftCard =
            serde_json::from_value(draft_out.structured.expect("card payload")).unwrap();
        assert_eq!(measured.token_size, card.token_size);
        assert_eq!(measured.everything_size, card.everything_token_size);

        // Save via `profile_put` and compare against `profiles_list`.
        h.server.profile_put(&h.owner_ext, unsaved).await.unwrap();
        let listed = h.server.profiles_list(&h.owner_ext).await.unwrap();
        let saved = listed
            .iter()
            .find(|p| p.name == "3d-printing")
            .expect("saved profile in profiles_list");
        assert_eq!(
            measured.token_size, saved.token_size,
            "profile_measure(P).token_size must equal profiles_list's token_size after profile_put(P)"
        );
        assert_eq!(measured.measured_bytes, saved.measured_bytes);
        assert_eq!(measured.token_model, saved.token_model);
    });
}
