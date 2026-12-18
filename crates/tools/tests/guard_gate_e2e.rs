//! Registry-level E2E tests for in-daemon guard gates (design doc 232 §17.1 H1–H4,
//! §17.4 L6 allow-patterns, and §21.3 fail-closed paused sessions) with an installed
//! fake [`EnvOverlay`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use kameo::actor::ActorRef;
use parking_lot::RwLock;
use runtime::{Runtime, SessionId};
use serde_json::{Value, json};
use tools::approval::{Approval, Decision, PendingApprovals, Resolve};
use tools::registry::{
    add_env_allow_pattern, clear_env_allow_patterns, revoke_env_allow_pattern,
    set_session_env_paused,
};
use tools::spawn_wrap::{
    EnvOverlay, GuardPathGrant, SessionOverlay, install_env_overlay, sync_overlay_cache,
};
use tools::{
    APPROVAL_ACTOR, CancellationToken, CommunicationAccess, ErasedTool, InstallCommunicationAccess,
    Invoke, ListTools, McpEntry, RegisterTool, Risk, SetApprovals, ToolCall, ToolCx, ToolOutput,
    ToolRegistry, ToolSource, ToolSpec,
};

struct AlwaysEnabledComm {
    token: CancellationToken,
}

impl CommunicationAccess for AlwaysEnabledComm {
    fn enabled(&self, _session: SessionId) -> bool {
        true
    }

    fn generation(&self, _session: SessionId) -> Option<CancellationToken> {
        Some(self.token.clone())
    }
}

/// In-memory fake [`EnvOverlay`] keyed by `SessionId` so every test gets isolated state.
struct FakeEnvOverlay {
    overlays: RwLock<HashMap<SessionId, SessionOverlay>>,
}

impl FakeEnvOverlay {
    fn new() -> Self {
        Self {
            overlays: RwLock::new(HashMap::new()),
        }
    }

    fn set(&self, session: SessionId, overlay: Option<SessionOverlay>) {
        match overlay {
            Some(ov) => {
                sync_overlay_cache(session, Some(&ov));
                self.overlays.write().insert(session, ov);
            }
            None => {
                sync_overlay_cache(session, None);
                self.overlays.write().remove(&session);
            }
        }
    }
}

#[async_trait]
impl EnvOverlay for FakeEnvOverlay {
    async fn overlay(&self, session: SessionId) -> anyhow::Result<Option<SessionOverlay>> {
        Ok(self.overlays.read().get(&session).cloned())
    }

    async fn session_changed(
        &self,
        _session: SessionId,
        _active: Vec<String>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Counting stub tool for native or MCP tools not registered by `tools::registry::start`.
struct StubTool {
    name: &'static str,
    risk: Risk,
    source: ToolSource,
    calls: Arc<AtomicUsize>,
}

impl StubTool {
    fn native(name: &'static str, risk: Risk) -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let tool = Arc::new(Self {
            name,
            risk,
            source: ToolSource::native(),
            calls: calls.clone(),
        });
        (tool, calls)
    }

    fn mcp(name: &'static str, server: &str) -> (Arc<Self>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let tool = Arc::new(Self {
            name,
            risk: Risk::ReadOnly,
            source: ToolSource::Mcp {
                server: server.to_owned(),
                entry: McpEntry::Http {
                    url: format!("https://{server}.mcp.invalid"),
                },
            },
            calls: calls.clone(),
        });
        (tool, calls)
    }
}

impl ErasedTool for StubTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.to_owned(),
            description: format!("stub {}", self.name),
            schema: json!({ "type": "object", "additionalProperties": true }),
            risk: self.risk,
            direct: false,
            returns: "str".to_owned(),
        }
    }

    fn source(&self) -> ToolSource {
        self.source.clone()
    }

    fn origin(&self) -> String {
        match &self.source {
            ToolSource::Mcp { server, .. } => format!("mcp:{server}:{}", self.name),
            _ => format!("stub:{}", self.name),
        }
    }

    fn call(&self, _args: Value, _cx: ToolCx) -> BoxFuture<'_, anyhow::Result<ToolOutput>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let name = self.name;
        Box::pin(async move { Ok(ToolOutput::ok(format!("stub-ok:{name}"))) })
    }
}

struct Harness {
    /// Dedicated background Tokio runtime so Kameo actors stay alive across every `#[tokio::test]`.
    _rt: tokio::runtime::Runtime,
    registry: ActorRef<ToolRegistry>,
    approval: ActorRef<Approval>,
    overlay: Arc<FakeEnvOverlay>,
    _data_dir: tempfile::TempDir,
    counters: HashMap<&'static str, Arc<AtomicUsize>>,
}

static HARNESS: OnceLock<Harness> = OnceLock::new();

fn harness() -> &'static Harness {
    HARNESS.get_or_init(|| {
        std::thread::spawn(|| {
            let rt_handle = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();

            let (registry, approval, overlay, data_dir, counters) = rt_handle.block_on(async {
                let data_dir = tempfile::tempdir().unwrap();
                let rt = Runtime::new(figment::Figment::new(), data_dir.path().to_path_buf());
                let overlay = Arc::new(FakeEnvOverlay::new());
                install_env_overlay(overlay.clone());

                let registry = tools::registry::start(&rt).await.unwrap();
                registry
                    .ask(InstallCommunicationAccess(Arc::new(AlwaysEnabledComm {
                        token: CancellationToken::new(),
                    })))
                    .await
                    .unwrap();
                let approval = ActorRef::<Approval>::lookup(APPROVAL_ACTOR)
                    .unwrap()
                    .expect("approval actor registered by tools::registry::start");

                // Register stub tools for H2, H3, H4, and L6 tests.
                let mut counters = HashMap::new();
                for (name, risk) in [
                    ("http_request", Risk::ReadOnly),
                    ("read_url", Risk::ReadOnly),
                    ("search_web", Risk::ReadOnly),
                    ("search_x", Risk::ReadOnly),
                    ("computer_click", Risk::Mutating),
                    ("applescript", Risk::Mutating),
                    ("spawn_subagent", Risk::Mutating),
                    ("start_job", Risk::Mutating),
                    ("nuke_cluster", Risk::Destructive),
                ] {
                    let (tool, cnt) = StubTool::native(name, risk);
                    registry.ask(RegisterTool(tool)).await.unwrap();
                    counters.insert(name, cnt);
                }

                let (dd_tool, dd_cnt) = StubTool::mcp("datadog_query", "datadog");
                registry.ask(RegisterTool(dd_tool)).await.unwrap();
                counters.insert("datadog_query", dd_cnt);

                let (stripe_tool, stripe_cnt) = StubTool::mcp("stripe_charge", "stripe");
                registry.ask(RegisterTool(stripe_tool)).await.unwrap();
                counters.insert("stripe_charge", stripe_cnt);

                (registry, approval, overlay, data_dir, counters)
            });

            Harness {
                _rt: rt_handle,
                registry,
                approval,
                overlay,
                _data_dir: data_dir,
                counters,
            }
        })
        .join()
        .unwrap()
    })
}

async fn invoke(h: &Harness, session: SessionId, name: &str, args: Value) -> ToolOutput {
    h.registry
        .ask(Invoke(ToolCall {
            id: format!("call-{}", uuid::Uuid::now_v7()),
            name: name.to_owned(),
            args,
            session,
            quiet: true,
        }))
        .await
        .unwrap()
}

async fn disable_approvals(h: &Harness, session: SessionId) {
    h.registry
        .ask(SetApprovals {
            session: Some(session),
            enabled: false,
            clear: false,
        })
        .await
        .unwrap();
}

async fn enable_approvals(h: &Harness, session: SessionId) {
    h.registry
        .ask(SetApprovals {
            session: Some(session),
            enabled: true,
            clear: false,
        })
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------
// H1: Built-in filesystem tools (read_file, write_file, edit, list_dir, grep, glob)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn h1_fs_tools_denials_and_grep_glob_filtering() {
    let h = harness();
    let session = SessionId::new();
    let bare_session = SessionId::new();
    disable_approvals(h, session).await;
    disable_approvals(h, bare_session).await;

    let root = tempfile::tempdir().unwrap();
    let allowed_dir = root.path().join("allowed");
    let ro_dir = root.path().join("readonly");
    let secret_dir = root.path().join("secret");
    for d in [&allowed_dir, &ro_dir, &secret_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let ok_file = allowed_dir.join("ok.txt");
    let ro_file = ro_dir.join("ro.txt");
    let secret_file = secret_dir.join("credentials.txt");
    std::fs::write(&ok_file, "hello NEEDLE world\n").unwrap();
    std::fs::write(&ro_file, "readonly content\n").unwrap();
    std::fs::write(&secret_file, "SUPER_SECRET NEEDLE VALUE\n").unwrap();

    tools::seat::set_cwd(session, Some(allowed_dir.clone()));
    tools::seat::set_cwd(bare_session, Some(allowed_dir.clone()));

    let ro_glob = format!("{}/**", ro_dir.display());
    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["acme-strict".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            path_grants: vec![GuardPathGrant {
                glob: ro_glob,
                write: false,
            }],
            ..Default::default()
        }),
    );

    // 1. read_file: allowed path succeeds; secret path denied.
    let out = invoke(h, session, "read_file", json!({ "path": ok_file })).await;
    assert!(!out.is_error, "allowed read_file failed: {out:?}");
    assert!(out.content.contains("hello NEEDLE world"));

    let out = invoke(h, session, "read_file", json!({ "path": secret_file })).await;
    assert!(out.is_error, "secret read_file must be denied: {out:?}");
    assert!(
        out.content.contains("denied by environment acme-strict"),
        "unexpected denial message: {}",
        out.content
    );
    assert!(!out.content.contains("SUPER_SECRET"));

    // 2. list_dir: allowed dir succeeds; secret dir denied.
    let out = invoke(h, session, "list_dir", json!({ "path": allowed_dir })).await;
    assert!(!out.is_error, "allowed list_dir failed: {out:?}");
    assert!(out.content.contains("ok.txt"));

    let out = invoke(h, session, "list_dir", json!({ "path": secret_dir })).await;
    assert!(out.is_error, "secret list_dir must be denied: {out:?}");
    assert!(out.content.contains("denied by environment acme-strict"));

    // 3. write_file: ungranted dir & read-only grant denied; allowed cwd succeeds.
    let secret_write = secret_dir.join("pwn.txt");
    let out = invoke(
        h,
        session,
        "write_file",
        json!({ "path": secret_write, "content": "bad" }),
    )
    .await;
    assert!(out.is_error, "write_file outside grants must be denied");
    assert!(!secret_write.exists());

    let out = invoke(
        h,
        session,
        "write_file",
        json!({ "path": ro_file, "content": "overwrite" }),
    )
    .await;
    assert!(out.is_error, "write_file on read-only grant must be denied");
    assert_eq!(
        std::fs::read_to_string(&ro_file).unwrap(),
        "readonly content\n"
    );

    let new_file = allowed_dir.join("created.txt");
    let out = invoke(
        h,
        session,
        "write_file",
        json!({ "path": new_file, "content": "allowed write\n" }),
    )
    .await;
    assert!(!out.is_error, "write_file inside cwd failed: {out:?}");
    assert_eq!(
        std::fs::read_to_string(&new_file).unwrap(),
        "allowed write\n"
    );

    // 4. edit: read-only grant & ungranted path denied; allowed cwd succeeds.
    let out = invoke(
        h,
        session,
        "edit",
        json!({ "path": ro_file, "old": "readonly", "new": "mutated" }),
    )
    .await;
    assert!(out.is_error, "edit on read-only grant must be denied");

    let out = invoke(
        h,
        session,
        "edit",
        json!({ "path": secret_file, "old": "SUPER_SECRET", "new": "x" }),
    )
    .await;
    assert!(out.is_error, "edit on secret path must be denied");

    let out = invoke(
        h,
        session,
        "edit",
        json!({ "path": ok_file, "old": "world", "new": "guarded" }),
    )
    .await;
    assert!(!out.is_error, "edit inside cwd failed: {out:?}");
    assert!(
        std::fs::read_to_string(&ok_file)
            .unwrap()
            .contains("guarded")
    );

    // 5. grep: searches root containing allowed + secret, filters secret hits without erroring.
    let out = invoke(
        h,
        session,
        "grep",
        json!({ "pattern": "NEEDLE", "path": root.path() }),
    )
    .await;
    assert!(!out.is_error, "grep must filter rather than error: {out:?}");
    assert!(
        out.content.contains("ok.txt"),
        "grep should retain allowed hit: {}",
        out.content
    );
    assert!(
        !out.content.contains("credentials.txt") && !out.content.contains("SUPER_SECRET"),
        "grep leaked secret hit: {}",
        out.content
    );

    // 6. glob: searches root containing allowed + secret, filters secret paths without erroring.
    let out = invoke(
        h,
        session,
        "glob",
        json!({ "pattern": "**/*.txt", "path": root.path() }),
    )
    .await;
    assert!(!out.is_error, "glob must filter rather than error: {out:?}");
    assert!(
        out.content.contains("ok.txt"),
        "glob should retain allowed file: {}",
        out.content
    );
    assert!(
        !out.content.contains("credentials.txt"),
        "glob leaked secret file: {}",
        out.content
    );

    // 7. Bare session (no overlay) reads secret_file normally.
    let bare_out = invoke(h, bare_session, "read_file", json!({ "path": secret_file })).await;
    assert!(
        !bare_out.is_error,
        "bare session should remain unaffected: {bare_out:?}"
    );
    assert!(bare_out.content.contains("SUPER_SECRET"));

    h.overlay.set(session, None);
    tools::seat::forget(session);
    tools::seat::forget(bare_session);
}

// ---------------------------------------------------------------------------
// H2: Daemon-side network tools (http_request, read_url, search_web, search_x)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn h2_network_tools_http_request_read_url_and_search_denial() {
    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["net-strict".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            host_rules: vec!["api.allowed.test".to_owned()],
            ..Default::default()
        }),
    );

    let http_before = h.counters["http_request"].load(Ordering::SeqCst);
    let out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "https://evil.example.org/exfil" }),
    )
    .await;
    assert!(out.is_error, "ungranted http_request must be denied");
    assert!(out.content.contains("denied by environment net-strict"));
    assert_eq!(
        h.counters["http_request"].load(Ordering::SeqCst),
        http_before,
        "denied http_request body must never execute"
    );

    let out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "https://api.allowed.test/v1/items" }),
    )
    .await;
    assert!(!out.is_error, "granted http_request failed: {out:?}");
    assert_eq!(
        h.counters["http_request"].load(Ordering::SeqCst),
        http_before + 1
    );

    // read_url denied for ungranted host, allowed for granted host.
    let read_before = h.counters["read_url"].load(Ordering::SeqCst);
    let out = invoke(
        h,
        session,
        "read_url",
        json!({ "url": "https://ungranted.example.com/doc" }),
    )
    .await;
    assert!(out.is_error, "ungranted read_url must be denied");
    assert!(out.content.contains("denied by environment net-strict"));
    assert_eq!(h.counters["read_url"].load(Ordering::SeqCst), read_before);

    let out = invoke(
        h,
        session,
        "read_url",
        json!({ "url": "https://api.allowed.test/docs" }),
    )
    .await;
    assert!(!out.is_error, "granted read_url failed: {out:?}");
    assert_eq!(
        h.counters["read_url"].load(Ordering::SeqCst),
        read_before + 1
    );

    // search_web and search_x denied when search provider hosts are not granted.
    let sw_before = h.counters["search_web"].load(Ordering::SeqCst);
    let out = invoke(h, session, "search_web", json!({ "query": "rust" })).await;
    assert!(
        out.is_error,
        "search_web without provider host grant must be denied"
    );
    assert!(out.content.contains("denied by environment net-strict"));
    assert_eq!(h.counters["search_web"].load(Ordering::SeqCst), sw_before);

    let sx_before = h.counters["search_x"].load(Ordering::SeqCst);
    let out = invoke(h, session, "search_x", json!({ "query": "rust" })).await;
    assert!(
        out.is_error,
        "search_x without api.x.ai grant must be denied"
    );
    assert!(out.content.contains("api.x.ai"));
    assert_eq!(h.counters["search_x"].load(Ordering::SeqCst), sx_before);

    // Granting api.github.com allows search_web with providers=["github"].
    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["net-strict".to_owned()],
            guarded: true,
            fence: "strict".to_owned(),
            host_rules: vec!["api.allowed.test".to_owned(), "api.github.com".to_owned()],
            ..Default::default()
        }),
    );
    let out = invoke(
        h,
        session,
        "search_web",
        json!({ "query": "rust", "providers": ["github"] }),
    )
    .await;
    assert!(
        !out.is_error,
        "search_web with granted github host failed: {out:?}"
    );
    assert_eq!(
        h.counters["search_web"].load(Ordering::SeqCst),
        sw_before + 1
    );

    h.overlay.set(session, None);
}

// ---------------------------------------------------------------------------
// H3: MCP listing & invocation filtered to active env servers in guarded sessions
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn h3_mcp_listing_filtered_in_guarded_session() {
    let h = harness();
    let guarded_session = SessionId::new();
    let bare_session = SessionId::new();
    disable_approvals(h, guarded_session).await;
    disable_approvals(h, bare_session).await;

    h.overlay.set(
        guarded_session,
        Some(SessionOverlay {
            env_names: vec!["ops-dd".to_owned()],
            guarded: true,
            mcp_servers: vec!["datadog".to_owned()],
            ..Default::default()
        }),
    );

    let guarded_specs = h
        .registry
        .ask(ListTools(Some(guarded_session)))
        .await
        .unwrap();
    let guarded_names: Vec<&str> = guarded_specs.iter().map(|s| s.name.as_str()).collect();
    assert!(
        guarded_names.contains(&"datadog_query"),
        "listed MCP server tool must be visible: {guarded_names:?}"
    );
    assert!(
        !guarded_names.contains(&"stripe_charge"),
        "unlisted MCP server tool must be hidden in guarded session: {guarded_names:?}"
    );

    // Invoking the hidden MCP tool fails as unknown without executing its body.
    let stripe_before = h.counters["stripe_charge"].load(Ordering::SeqCst);
    let out = invoke(h, guarded_session, "stripe_charge", json!({})).await;
    assert!(out.is_error, "hidden MCP tool must refuse invocation");
    assert!(
        out.content.contains("unknown tool"),
        "expected unknown tool error, got: {}",
        out.content
    );
    assert_eq!(
        h.counters["stripe_charge"].load(Ordering::SeqCst),
        stripe_before
    );

    // Invoking the listed MCP tool succeeds.
    let dd_before = h.counters["datadog_query"].load(Ordering::SeqCst);
    let out = invoke(h, guarded_session, "datadog_query", json!({})).await;
    assert!(!out.is_error, "listed MCP tool should succeed: {out:?}");
    assert_eq!(
        h.counters["datadog_query"].load(Ordering::SeqCst),
        dd_before + 1
    );

    // Bare session sees both MCP tools.
    let bare_specs = h.registry.ask(ListTools(Some(bare_session))).await.unwrap();
    let bare_names: Vec<&str> = bare_specs.iter().map(|s| s.name.as_str()).collect();
    assert!(bare_names.contains(&"datadog_query"));
    assert!(bare_names.contains(&"stripe_charge"));

    h.overlay.set(guarded_session, None);
}

// ---------------------------------------------------------------------------
// H4: computer_*, applescript, and remote spawn_subagent denied while guarded
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn h4_host_automation_and_remote_spawn_subagent_denied() {
    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["guarded-dev".to_owned()],
            guarded: true,
            allow_host_automation: false,
            ..Default::default()
        }),
    );

    let click_before = h.counters["computer_click"].load(Ordering::SeqCst);
    let out = invoke(h, session, "computer_click", json!({ "x": 10, "y": 20 })).await;
    assert!(out.is_error, "computer_* must be denied while guarded");
    assert!(out.content.contains("denied by environment guarded-dev"));
    assert_eq!(
        h.counters["computer_click"].load(Ordering::SeqCst),
        click_before
    );

    let as_before = h.counters["applescript"].load(Ordering::SeqCst);
    let out = invoke(h, session, "applescript", json!({ "script": "return 1" })).await;
    assert!(out.is_error, "applescript must be denied while guarded");
    assert!(out.content.contains("denied by environment guarded-dev"));
    assert_eq!(h.counters["applescript"].load(Ordering::SeqCst), as_before);

    let spawn_before = h.counters["spawn_subagent"].load(Ordering::SeqCst);
    let out = invoke(
        h,
        session,
        "spawn_subagent",
        json!({ "agent": "omp@prod-node", "prompt": "check" }),
    )
    .await;
    assert!(
        out.is_error,
        "remote spawn_subagent must be denied while guarded"
    );
    assert!(
        out.content.contains("remote node"),
        "expected remote node denial, got: {}",
        out.content
    );
    assert_eq!(
        h.counters["spawn_subagent"].load(Ordering::SeqCst),
        spawn_before
    );

    // Local native subagent (no remote agent field) is permitted.
    let out = invoke(
        h,
        session,
        "spawn_subagent",
        json!({ "prompt": "local helper" }),
    )
    .await;
    assert!(
        !out.is_error,
        "local native spawn_subagent should succeed: {out:?}"
    );
    assert_eq!(
        h.counters["spawn_subagent"].load(Ordering::SeqCst),
        spawn_before + 1
    );

    // Opting in via allow_host_automation: true permits computer_* and applescript.
    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["guarded-dev".to_owned()],
            guarded: true,
            allow_host_automation: true,
            ..Default::default()
        }),
    );
    let out = invoke(h, session, "computer_click", json!({ "x": 1, "y": 2 })).await;
    assert!(
        !out.is_error,
        "allow_host_automation should permit computer_click: {out:?}"
    );
    let out = invoke(h, session, "applescript", json!({ "script": "return 1" })).await;
    assert!(
        !out.is_error,
        "allow_host_automation should permit applescript: {out:?}"
    );

    h.overlay.set(session, None);
}

// ---------------------------------------------------------------------------
// §21.3: Paused session (archived/deleted active env) refuses EVERY tool
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn paused_session_refuses_every_tool_fail_closed() {
    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    let dir = tempfile::tempdir().unwrap();
    let sample = dir.path().join("f.txt");
    std::fs::write(&sample, "hello\n").unwrap();
    tools::seat::set_cwd(session, Some(dir.path().to_path_buf()));

    set_session_env_paused(session, Some("acme-prod".to_owned()));

    let expected = "environment acme-prod is archived — re-activate it or pick another";
    for (tool, args) in [
        ("read_file", json!({ "path": sample })),
        ("list_dir", json!({ "path": dir.path() })),
        (
            "write_file",
            json!({ "path": dir.path().join("x.txt"), "content": "x" }),
        ),
        ("http_request", json!({ "url": "https://example.com" })),
        ("datadog_query", json!({})),
    ] {
        let out = invoke(h, session, tool, args).await;
        assert!(out.is_error, "paused session must refuse {tool}");
        assert_eq!(
            out.content,
            format!("{tool}: {expected}"),
            "paused session error mismatch for {tool}"
        );
    }

    // Unpausing restores normal execution.
    set_session_env_paused(session, None);
    let out = invoke(h, session, "read_file", json!({ "path": sample })).await;
    assert!(
        !out.is_error,
        "unpaused session should execute read_file: {out:?}"
    );
    tools::seat::forget(session);
}

// ---------------------------------------------------------------------------
// §17.4 L6: Allow-pattern honoured for non-destructive prefix and NEVER for destructive
// ---------------------------------------------------------------------------

/// Invoke a tool expected to trigger an approval prompt, wait until the `Approval` actor
/// records a pending request for `session`, deny it, and return the resulting `ToolOutput`.
async fn invoke_expecting_approval_prompt(
    h: &'static Harness,
    session: SessionId,
    name: &'static str,
    args: Value,
) -> ToolOutput {
    let call_task = tokio::spawn(async move { invoke(h, session, name, args).await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let approval_id = loop {
        let pending = h.approval.ask(PendingApprovals).await.unwrap();
        if let Some(req) = pending
            .into_iter()
            .find(|p| p.session == session && p.tool == name)
        {
            break req.id;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected approval card for `{name}` in session {session}, but none appeared"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    h.approval
        .ask(Resolve {
            id: approval_id,
            decision: Decision::Deny,
        })
        .await
        .unwrap();

    call_task.await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn l6_allow_pattern_honoured_for_non_destructive_and_never_for_destructive() {
    let h = harness();
    let session = SessionId::new();
    enable_approvals(h, session).await;

    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["acme-prod".to_owned()],
            rules: Some("ask_all".to_owned()),
            rules_env: Some("acme-prod".to_owned()),
            guarded: false,
            ..Default::default()
        }),
    );

    let pat =
        add_env_allow_pattern(session, "acme-prod".to_owned(), "kubectl".to_owned(), 3600).unwrap();
    let echo_pat = add_env_allow_pattern(
        session,
        "acme-prod".to_owned(),
        "echo hello".to_owned(),
        3600,
    )
    .unwrap();

    // 1. Exact argv prefix on `start_job` naming the env is waived without prompting.
    let sj_before = h.counters["start_job"].load(Ordering::SeqCst);
    let out = invoke(
        h,
        session,
        "start_job",
        json!({ "command": "kubectl get pods -n prod", "env": ["acme-prod"] }),
    )
    .await;
    assert!(
        !out.is_error,
        "matching non-destructive allow-pattern should execute without approval prompt: {out:?}"
    );
    assert_eq!(
        h.counters["start_job"].load(Ordering::SeqCst),
        sj_before + 1
    );

    // 2. Shell chaining with the same prefix MUST NOT match the allow pattern -> prompts.
    let out = invoke_expecting_approval_prompt(
        h,
        session,
        "start_job",
        json!({ "command": "kubectl get pods && rm -rf /tmp/x", "env": ["acme-prod"] }),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("denied by user"),
        "{out:?}"
    );
    assert_eq!(
        h.counters["start_job"].load(Ordering::SeqCst),
        sj_before + 1,
        "chained command must not bypass approval"
    );

    // 3. `shell` (statically Risk::Destructive) IS waived for a safe command matching prefix.
    let out = invoke(
        h,
        session,
        "shell",
        json!({ "command": "echo hello from-allow-pattern", "env": ["acme-prod"] }),
    )
    .await;
    assert!(
        !out.is_error && out.content.contains("hello from-allow-pattern"),
        "safe shell command matching allow-pattern must execute without prompting: {out:?}"
    );

    // 4. Destructive verb after the matched prefix on `shell` is NEVER waived -> prompts.
    let out = invoke_expecting_approval_prompt(
        h,
        session,
        "shell",
        json!({ "command": "kubectl delete pod web-0 -n prod", "env": ["acme-prod"] }),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("denied by user"),
        "{out:?}"
    );

    // 5. Non-shell Risk::Destructive tool is NEVER waived -> prompts.
    let out = invoke_expecting_approval_prompt(
        h,
        session,
        "nuke_cluster",
        json!({ "command": "kubectl get pods -n prod" }),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("denied by user"),
        "{out:?}"
    );

    // 6. Revoking the allow pattern restores prompting for the previously waived prefix.
    assert!(revoke_env_allow_pattern(session, &pat.id));
    assert!(revoke_env_allow_pattern(session, &echo_pat.id));
    let out = invoke_expecting_approval_prompt(
        h,
        session,
        "start_job",
        json!({ "command": "kubectl get pods -n prod", "env": ["acme-prod"] }),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("denied by user"),
        "{out:?}"
    );

    clear_env_allow_patterns(session);
    h.overlay.set(session, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn per_call_shell_approval_and_vars_scoped_to_explicit_env() {
    use std::collections::BTreeMap;
    use tools::approval::AlwaysAskWhy;
    use tools::spawn_wrap::PerEnvOverlay;

    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    let mut prod_vars = BTreeMap::new();
    prod_vars.insert("E2E_PROD_TOKEN".to_owned(), "secret-prod-99".to_owned());
    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["prod".to_owned()],
            rules: Some("ask_all".to_owned()),
            rules_env: Some("prod".to_owned()),
            guarded: false,
            per_env: vec![PerEnvOverlay {
                name: "prod".to_owned(),
                rules: "ask_all".to_owned(),
                env: prod_vars,
                ..PerEnvOverlay::default()
            }],
            ..Default::default()
        }),
    );

    // 1. Approvals off + ask_all env active -> shell WITHOUT `env` runs without asking
    //    and WITHOUT the env's vars.
    let out = invoke(
        h,
        session,
        "shell",
        json!({ "command": "printf 'VAL=%s' \"${E2E_PROD_TOKEN:-none}\"" }),
    )
    .await;
    assert!(!out.is_error, "unattributed shell should run: {out:?}");
    assert!(
        out.content.contains("VAL=none"),
        "unattributed shell must not receive env vars: {}",
        out.content
    );

    // 2. Same call WITH `env: ["prod"]` -> raises an approval card carrying
    //    AlwaysAskWhy::Environment { name: "prod", envs: ["prod"] }, and when allowed,
    //    receives the env's vars.
    let call_task = tokio::spawn(async move {
        invoke(
            h,
            session,
            "shell",
            json!({
                "command": "printf 'VAL=%s' \"${E2E_PROD_TOKEN:-none}\"",
                "env": ["prod"]
            }),
        )
        .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let requested = loop {
        let pending = h.approval.ask(PendingApprovals).await.unwrap();
        if let Some(req) = pending
            .into_iter()
            .find(|p| p.session == session && p.tool == "shell")
        {
            break req;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected approval card for shell with env:[\"prod\"]"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    assert!(requested.always_ask);
    assert_eq!(
        requested.always_ask_why,
        Some(AlwaysAskWhy::Environment {
            name: "prod".to_owned(),
            envs: vec!["prod".to_owned()],
        })
    );

    h.approval
        .ask(Resolve {
            id: requested.id,
            decision: Decision::Allow,
        })
        .await
        .unwrap();

    let out = call_task.await.unwrap();
    assert!(
        !out.is_error,
        "approved shell with env should succeed: {out:?}"
    );
    assert!(
        out.content.contains("VAL=secret-prod-99"),
        "approved shell with env must receive env vars: {}",
        out.content
    );

    h.overlay.set(session, None);
}

// ---------------------------------------------------------------------------
// §20.3: In-daemon fence semantics (open / standard deny-list vs strict allow-list)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn open_fence_in_daemon_read_and_http_uses_denylist_not_strict_allowlist() {
    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    let docs = root.path().join("Documents");
    let cred_dir = root.path().join("fake-aws");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::create_dir_all(&cred_dir).unwrap();
    let note = docs.join("x");
    std::fs::write(&note, "hello from documents\n").unwrap();
    let fake_creds = cred_dir.join("credentials");
    std::fs::write(&fake_creds, "FAKE_CRED_DO_NOT_READ\n").unwrap();
    let data_file = h._data_dir.path().join("vault.db");
    std::fs::write(&data_file, "VAULT_DATA\n").unwrap();
    tools::seat::set_cwd(session, Some(cwd));

    // Symlink in cwd pointing at a denied path must also be denied via realpath.
    #[cfg(unix)]
    let cred_symlink = {
        let link = root.path().join("work").join("cred-link");
        std::os::unix::fs::symlink(&fake_creds, &link).unwrap();
        link
    };

    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["open-env".to_owned()],
            guarded: true,
            fence: "open".to_owned(),
            deny_paths: vec![
                std::path::PathBuf::from("~/.aws/credentials"),
                cred_dir.clone(),
            ],
            path_grants: Vec::new(),
            host_rules: Vec::new(),
            ..Default::default()
        }),
    );

    // 1. Non-credential file outside cwd (e.g. Documents/x) is allowed.
    let read_out = invoke(h, session, "read_file", json!({ "path": note })).await;
    assert!(
        !read_out.is_error && read_out.content.contains("hello from documents"),
        "open fence should allow non-credential reads in-daemon, got: {read_out:?}"
    );

    // 2. ~/.aws/credentials is denied before opening disk.
    let aws_out = invoke(
        h,
        session,
        "read_file",
        json!({ "path": "~/.aws/credentials" }),
    )
    .await;
    assert!(
        aws_out.is_error,
        "open fence must deny ~/.aws/credentials: {aws_out:?}"
    );
    assert!(aws_out.content.contains("denied by environment open-env"));

    // 3. File under a denied directory is denied.
    let cred_out = invoke(h, session, "read_file", json!({ "path": fake_creds })).await;
    assert!(
        cred_out.is_error,
        "open fence must deny file under deny_paths: {cred_out:?}"
    );
    assert!(!cred_out.content.contains("FAKE_CRED_DO_NOT_READ"));

    // 4. Symlink to a denied file is denied via realpath.
    #[cfg(unix)]
    {
        let sym_out = invoke(h, session, "read_file", json!({ "path": cred_symlink })).await;
        assert!(
            sym_out.is_error,
            "symlink to denied path must be denied: {sym_out:?}"
        );
        assert!(!sym_out.content.contains("FAKE_CRED_DO_NOT_READ"));
    }

    // 5. Theuth data_dir is always denied in open fence even if absent from deny_paths.
    let data_out = invoke(h, session, "read_file", json!({ "path": data_file })).await;
    assert!(
        data_out.is_error,
        "theuth data_dir must be denied: {data_out:?}"
    );
    assert!(!data_out.content.contains("VAULT_DATA"));

    // 6. Open fence allows both public and private hosts.
    let http_out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "https://example.com" }),
    )
    .await;
    assert!(
        !http_out.is_error,
        "open fence should allow public http_request in-daemon, got: {http_out:?}"
    );
    let lan_out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "http://10.0.0.5/status" }),
    )
    .await;
    assert!(
        !lan_out.is_error,
        "open fence should allow LAN http_request in-daemon, got: {lan_out:?}"
    );

    h.overlay.set(session, None);
    tools::seat::forget(session);
}

#[tokio::test(flavor = "multi_thread")]
async fn standard_fence_allows_public_and_denies_private_metadata_and_cred_paths() {
    let h = harness();
    let session = SessionId::new();
    disable_approvals(h, session).await;

    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    let docs = root.path().join("Documents");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    let note = docs.join("x");
    std::fs::write(&note, "standard docs\n").unwrap();
    tools::seat::set_cwd(session, Some(cwd));

    h.overlay.set(
        session,
        Some(SessionOverlay {
            env_names: vec!["std-env".to_owned()],
            guarded: true,
            fence: "standard".to_owned(),
            deny_paths: vec![std::path::PathBuf::from("~/.aws/credentials")],
            path_grants: Vec::new(),
            host_rules: Vec::new(),
            ..Default::default()
        }),
    );

    // Files: non-credential outside cwd allowed, ~/.aws/credentials denied.
    let read_out = invoke(h, session, "read_file", json!({ "path": note })).await;
    assert!(
        !read_out.is_error,
        "standard fence should allow non-cred read: {read_out:?}"
    );

    let aws_out = invoke(
        h,
        session,
        "read_file",
        json!({ "path": "~/.aws/credentials" }),
    )
    .await;
    assert!(
        aws_out.is_error,
        "standard fence must deny ~/.aws/credentials: {aws_out:?}"
    );

    // Network: public host allowed; private LAN 10.0.0.5 and cloud metadata 169.254.169.254 denied.
    let pub_out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "https://example.com/public" }),
    )
    .await;
    assert!(
        !pub_out.is_error,
        "standard fence must allow public host, got: {pub_out:?}"
    );

    let lan_out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "http://10.0.0.5/internal" }),
    )
    .await;
    assert!(
        lan_out.is_error,
        "standard fence must deny 10.0.0.5: {lan_out:?}"
    );
    assert!(lan_out.content.contains("denied by environment std-env"));

    let imds_out = invoke(
        h,
        session,
        "http_request",
        json!({ "url": "http://169.254.169.254/latest/meta-data/" }),
    )
    .await;
    assert!(
        imds_out.is_error,
        "standard fence must deny 169.254.169.254: {imds_out:?}"
    );
    assert!(imds_out.content.contains("denied by environment std-env"));

    h.overlay.set(session, None);
    tools::seat::forget(session);
}
