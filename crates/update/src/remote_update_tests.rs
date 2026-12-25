//! Comprehensive isolated tests for remote node updates, install-kind detection,
//! owner authorization, interrupted installs, detached restart ordering,
//! unreachable peer status handling, and STAGE CONTRACT v2 relay reporting.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonrpsee::Extensions;
use jsonrpsee::types::{Response, ResponsePayload};
use replica::{PeerId, Transport};
use rpc_core::{Audience, GUEST_METHODS, NOT_RUNNING, RpcPeer, Server, UNAUTHORIZED};
use runtime::Runtime;
use semver::Version;
use serde_json::Value;
use serde_json::value::RawValue;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use crate::detect::{
    InstallKind, InstallProbe, MockInstallProbe, SystemInstallProbe, detect_install_kind,
    evaluate_updateability, platform_key_for,
};
use crate::installer::{CliBinaryInstaller, FakeInstaller, FakeRestarter};
use crate::node_status::{NodeUpdateState, NodeUpdateStatus, local_status, query_peer_status_via};
use crate::stage::{
    ReaderSource, Stage, StagePostBody, StageReporter, StageSink, StaticReaderSource,
    canonical_json, collect_readers, install_stage_reporter, relay_http_base, report_lifecycle,
    sign_stage_post, stage_id_for_pubkey, verify_stage_post,
};
use crate::{
    Status, UpdateActor, UpdateActorOptions, UpdateApplyResult, UpdateApplyStatus, UpdateConfig,
    UpdatePhase, UpdateProgress, apply_now, declare_wire,
};

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

/// Dispatch one raw JSON-RPC request against `methods` with caller `ext`.
async fn raw_rpc(
    methods: &jsonrpsee::Methods,
    ext: Extensions,
    method: &str,
    params: Value,
) -> Result<Value, jsonrpsee::types::ErrorObjectOwned> {
    let mut m = methods.clone();
    m.extensions_mut().extend(ext);
    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    })
    .to_string();
    let (raw, _) = m.raw_json_request(&req, 1).await.expect("jsonrpc dispatch");
    let resp: Response<&RawValue> = serde_json::from_str(raw.get()).unwrap();
    match resp.payload {
        ResponsePayload::Success(val) => Ok(serde_json::from_str(val.get()).unwrap()),
        ResponsePayload::Error(err) => Err(err.into_owned()),
    }
}

// Kind detection across macOS app, Homebrew/tap CLI, Linux headless,
// container, cloud node, sandbox VM, and Windows — never consulting hostnames.
#[test]
fn detect_install_kind_covers_all_kinds_and_ignores_hostnames() {
    // macOS .app bundle
    let mac = MockInstallProbe::macos_app("/Applications/Theuth.app", true)
        .with_env("HOSTNAME", "docker-prod-node");
    assert_eq!(detect_install_kind(&mac), InstallKind::MacosApp);
    assert_eq!(
        platform_key_for(InstallKind::MacosApp, "macos", "aarch64"),
        "darwin-aarch64"
    );

    // Homebrew / tap CLI (Cellar and prefix)
    let brew_cellar =
        MockInstallProbe::homebrew_cli("/opt/homebrew/Cellar/theuth/2.33.0/bin/t", true, true);
    assert_eq!(detect_install_kind(&brew_cellar), InstallKind::HomebrewCli);
    let brew_prefix = MockInstallProbe::homebrew_cli("/opt/homebrew/bin/t", true, true);
    assert_eq!(detect_install_kind(&brew_prefix), InstallKind::HomebrewCli);

    // Linux headless standalone binary
    let linux = MockInstallProbe::linux_headless("/usr/local/bin/t", true, true)
        .with_env("HOSTNAME", "macbook-pro");
    assert_eq!(detect_install_kind(&linux), InstallKind::LinuxHeadless);
    assert_eq!(
        platform_key_for(InstallKind::LinuxHeadless, "linux", "x86_64"),
        "cli-linux-x86_64"
    );

    // Container markers (/.dockerenv, /run/.containerenv, env vars, cgroup)
    assert_eq!(
        detect_install_kind(&MockInstallProbe::container()),
        InstallKind::Container
    );
    let podman = MockInstallProbe::linux_headless("/usr/local/bin/t", true, true)
        .with_path("/run/.containerenv");
    assert_eq!(detect_install_kind(&podman), InstallKind::Container);
    let k8s = MockInstallProbe::linux_headless("/usr/local/bin/t", true, true)
        .with_env("KUBERNETES_SERVICE_HOST", "10.0.0.1");
    assert_eq!(detect_install_kind(&k8s), InstallKind::Container);
    let cgroup = MockInstallProbe::linux_headless("/usr/local/bin/t", true, true)
        .with_file("/proc/1/cgroup", "0::/system.slice/docker-abc.scope\n");
    assert_eq!(detect_install_kind(&cgroup), InstallKind::Container);

    // Cloud node markers (cloudnodes vm-cloud-init.sh)
    let cloud = MockInstallProbe::cloud_node(true, true);
    assert_eq!(detect_install_kind(&cloud), InstallKind::CloudNode);

    // Sandbox microVM markers
    let vm = MockInstallProbe::sandbox_vm(true, true);
    assert_eq!(detect_install_kind(&vm), InstallKind::SandboxVm);

    // Windows CLI
    let win = MockInstallProbe::windows_cli(r"C:\Users\alice\bin\t.exe", true);
    assert_eq!(detect_install_kind(&win), InstallKind::Windows);
    assert_eq!(
        platform_key_for(InstallKind::Windows, "windows", "x86_64"),
        "cli-windows-x86_64"
    );
}

// Kinds that cannot self-update return `can_update = false` with a
// specific non-empty diagnostic reason (container, sudo/unwritable, snap,
// unmanaged daemon).
#[test]
fn non_updateable_kinds_return_can_update_false_with_reason() {
    let cfg = UpdateConfig::default();

    // Container: exact required message
    let u_container = evaluate_updateability(&MockInstallProbe::container(), &cfg, false);
    assert_eq!(u_container.kind, InstallKind::Container);
    assert!(!u_container.can_update);
    assert_eq!(
        u_container.reason.as_deref(),
        Some("managed by its image: redeploy the container")
    );

    // Linux headless needing sudo (binary directory not writable)
    let u_sudo = evaluate_updateability(
        &MockInstallProbe::linux_headless("/usr/local/bin/t", false, true),
        &cfg,
        false,
    );
    assert_eq!(u_sudo.kind, InstallKind::LinuxHeadless);
    assert!(!u_sudo.can_update);
    assert!(
        u_sudo
            .reason
            .as_deref()
            .is_some_and(|r| !r.is_empty() && r.contains("sudo")),
        "{u_sudo:?}"
    );

    // Snap-managed Linux package
    let u_snap = evaluate_updateability(
        &MockInstallProbe::linux_headless("/snap/theuth/current/bin/t", true, true),
        &cfg,
        false,
    );
    assert!(!u_snap.can_update);
    assert!(
        u_snap
            .reason
            .as_deref()
            .is_some_and(|r| !r.is_empty() && r.contains("package manager")),
        "{u_snap:?}"
    );

    // Unwritable macOS .app bundle
    let u_mac_ro = evaluate_updateability(
        &MockInstallProbe::macos_app("/Applications/Theuth.app", false),
        &cfg,
        false,
    );
    assert_eq!(u_mac_ro.kind, InstallKind::MacosApp);
    assert!(!u_mac_ro.can_update);
    assert!(u_mac_ro.reason.as_deref().is_some_and(|r| !r.is_empty()));

    // Writable macOS .app bundle with running desktop host IS updateable via desktop host.
    let u_mac_rw = evaluate_updateability(
        &MockInstallProbe::macos_app("/Applications/Theuth.app", true),
        &cfg,
        false,
    );
    assert_eq!(u_mac_rw.kind, InstallKind::MacosApp);
    assert!(u_mac_rw.can_update);
    assert_eq!(u_mac_rw.reason, None);

    // Writable macOS .app bundle WITHOUT running desktop host is refused with clear reason.
    let u_mac_no_host = evaluate_updateability(
        &MockInstallProbe::macos_app("/Applications/Theuth.app", true).with_desktop_host(false),
        &cfg,
        false,
    );
    assert_eq!(u_mac_no_host.kind, InstallKind::MacosApp);
    assert!(!u_mac_no_host.can_update);
    assert!(
        u_mac_no_host
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("desktop app host")),
        "{u_mac_no_host:?}"
    );

    // Read-only sandbox VM
    let u_vm_ro = evaluate_updateability(&MockInstallProbe::sandbox_vm(false, true), &cfg, false);
    assert_eq!(u_vm_ro.kind, InstallKind::SandboxVm);
    assert!(!u_vm_ro.can_update);
    assert!(u_vm_ro.reason.as_deref().is_some_and(|r| !r.is_empty()));
}

// Authorisation: contact/guest and unauthenticated/A2A callers are refused;
// owner is allowed; all update RPCs declare `Audience::Owner` and never appear
// in `GUEST_METHODS`.
#[tokio::test]
async fn auth_refuses_contact_and_a2a_peer_allows_owner() {
    // Verify descriptor audience and guest-gate exclusion for every update method.
    let descs = crate::rpc_settings::rpc_descriptors();
    for name in [
        "update_status",
        "update_apply",
        "update_settings_get",
        "update_settings_set",
        "node_update_status",
        "node_update_status_all",
    ] {
        let m = descs
            .methods
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("missing descriptor for {name}"));
        assert_eq!(m.audience, Audience::Owner, "{name} must be owner audience");
        assert!(
            !GUEST_METHODS.contains(&name),
            "{name} must never be in GUEST_METHODS"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();
    let methods: jsonrpsee::Methods = crate::rpc_module(Server::new(rt.clone())).module.into();

    // Contact / guest caller (mode-2 guest peer) must be refused with UNAUTHORIZED.
    let (guest_peer, _guest_guard) = RpcPeer::open_guest([1u8; 32], [2u8; 32]);
    let mut guest_ext = Extensions::new();
    guest_ext.insert(guest_peer);
    for (method, params) in [
        ("update_status", serde_json::json!([])),
        ("update_apply", serde_json::json!([])),
        ("node_update_status", serde_json::json!([null])),
        ("node_update_status_all", serde_json::json!([])),
    ] {
        let err = raw_rpc(&methods, guest_ext.clone(), method, params)
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            UNAUTHORIZED,
            "{method} must refuse contact/guest"
        );
        assert!(
            err.message().contains("owner only"),
            "{method}: unexpected error: {}",
            err.message()
        );
    }

    // Unauthenticated / A2A peer (no owner RpcPeer extension) must be refused with UNAUTHORIZED.
    for (method, params) in [
        ("update_status", serde_json::json!([])),
        ("update_apply", serde_json::json!([])),
        ("node_update_status", serde_json::json!([null])),
        ("node_update_status_all", serde_json::json!([])),
    ] {
        let err = raw_rpc(&methods, Extensions::new(), method, params)
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            UNAUTHORIZED,
            "{method} must refuse unauthenticated / A2A peer"
        );
    }

    // Owner caller (local UI or paired owner device) passes the auth gate!
    // (In a unit test without global UPDATE_ACTOR registered, reaching `NOT_RUNNING`
    // or succeeding on `update_settings_get` proves auth succeeded.)
    let (owner_peer, _owner_guard) = RpcPeer::open();
    let mut owner_ext = Extensions::new();
    owner_ext.insert(owner_peer);
    let settings = raw_rpc(
        &methods,
        owner_ext.clone(),
        "update_settings_get",
        serde_json::json!([]),
    )
    .await
    .expect("owner must be allowed on update_settings_get");
    assert_eq!(settings["channel"], "stable");

    let (device_peer, _device_guard) = RpcPeer::open_remote_device([9u8; 32]);
    let mut device_ext = Extensions::new();
    device_ext.insert(device_peer);
    let settings_dev = raw_rpc(
        &methods,
        device_ext,
        "update_settings_get",
        serde_json::json!([]),
    )
    .await
    .expect("paired owner device must be allowed");
    assert_eq!(settings_dev["channel"], "stable");
}

// Interrupted install (fake installer fails mid-way AND truncated/bad-sha
// download through real `CliBinaryInstaller`) leaves the old binary intact and
// the engine still answering.
#[tokio::test]
async fn interrupted_install_and_bad_sha_leave_old_binary_intact_and_engine_answering() {
    // --- Case A: fake installer fails mid-way during Installing ---
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("t");
    std::fs::write(&exe, b"old-binary-v2.1.0").unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();

    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let restarter = Arc::new(FakeRestarter::new(Arc::clone(&events), Duration::ZERO));
    let fake_installer = FakeInstaller::with_release("2.2.0")
        .write_on_install(exe.clone(), b"new-binary-v2.2.0".to_vec())
        .fail_at(UpdatePhase::Installing, "simulated mid-install I/O error");

    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(fake_installer)),
            restarter: restarter.clone(),
            current_override: Some(v("2.1.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    let err = apply_now(&actor).await.unwrap_err();
    assert!(
        err.contains("simulated mid-install I/O error"),
        "unexpected error: {err}"
    );
    // Old binary is completely untouched.
    assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary-v2.1.0");
    assert!(!restarter.executed(), "failed install must never restart");
    // Engine actor still answers status cleanly.
    assert_eq!(actor.ask(Status).await.unwrap(), None);
    let st = local_status(&actor, "node-a".into(), "node-a".into())
        .await
        .unwrap();
    assert_eq!(st.current_version.as_deref(), Some("2.1.0"));
    assert_ne!(st.state, NodeUpdateState::Updating);

    // --- Case B: real CliBinaryInstaller with truncated / bad-signature payload ---
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let manifest_url = format!("http://{addr}/latest.json");
    let payload_url = format!("http://{addr}/truncated.tar.gz");
    let key = platform_key_for(InstallKind::LinuxHeadless, "linux", "x86_64");
    let manifest_body = serde_json::json!({
        "version": "2.2.0",
        "platforms": {
            key: {
                "url": payload_url,
                // Valid Tauri-encoded minisign signature format from crate tests (wrong for truncated bytes)
                "signature": crate::tests::TEST_SIG,
            }
        }
    })
    .to_string();
    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let manifest = manifest_body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body = if path == "/latest.json" {
                    manifest.into_bytes()
                } else {
                    // Truncated/corrupted bytes whose SHA-256 & signature do not match!
                    b"\x1f\x8btruncated-corrupt-payload".to_vec()
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    });

    let dir2 = tempfile::tempdir().unwrap();
    let exe2 = dir2.path().join("t");
    std::fs::write(&exe2, b"old-binary-v2.1.0").unwrap();
    let rt2 = Runtime::new(figment::Figment::new(), dir2.path().to_path_buf());
    declare_wire(&rt2).await.unwrap();
    let restarter2 = Arc::new(FakeRestarter::new(
        Arc::new(Mutex::new(Vec::new())),
        Duration::ZERO,
    ));
    let actor2 = UpdateActor::spawn_custom(
        rt2,
        UpdateActorOptions {
            cfg: UpdateConfig {
                enabled: true,
                url: Some(manifest_url),
                ..UpdateConfig::default()
            },
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe2, true, true)),
            installer: Some(Arc::new(CliBinaryInstaller)),
            restarter: restarter2.clone(),
            current_override: Some(v("2.1.0")),
            pubkey_b64: Some(crate::tests::TEST_PUBKEY.to_owned()),
            pubkey_pq: Some(String::new()),
            attached: None,
        },
    );

    let err2 = apply_now(&actor2).await.unwrap_err();
    assert!(
        err2.to_ascii_lowercase().contains("signature"),
        "expected signature verification error, got: {err2}"
    );
    assert_eq!(std::fs::read(&exe2).unwrap(), b"old-binary-v2.1.0");
    assert!(!restarter2.executed());
    assert_eq!(actor2.ask(Status).await.unwrap(), None);
    srv.abort();
}

// Restart happens strictly AFTER the RPC acknowledgement is sent, and a
// dropped caller connection/task does not stop the detached restart.
#[tokio::test]
async fn restart_runs_after_ack_and_survives_dropped_caller() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("t");
    std::fs::write(&exe, b"old").unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();

    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let restarter = Arc::new(FakeRestarter::new(
        Arc::clone(&order),
        Duration::from_millis(60),
    ));
    let actor = UpdateActor::spawn_custom(
        rt,
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(
                FakeInstaller::with_release("2.2.0").write_on_install(exe.clone(), b"new".to_vec()),
            )),
            restarter: restarter.clone(),
            current_override: Some(v("2.1.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    // Simulate a remote caller over a connection that immediately drops once it receives ack.
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel::<UpdateApplyResult>();
    let order_caller = Arc::clone(&order);
    let actor_caller = actor.clone();
    let caller_handle = tokio::spawn(async move {
        let res = apply_now(&actor_caller).await.unwrap();
        order_caller.lock().unwrap().push("ack_sent".into());
        let _ = ack_tx.send(res);
        // Caller connection/task drops right here!
    });

    let ack = ack_rx.await.unwrap();
    assert_eq!(ack.status, UpdateApplyStatus::Applied);
    assert_eq!(ack.to.as_deref(), Some("2.2.0"));
    assert!(ack.restarting);
    // Drop/complete the caller task immediately after ack.
    caller_handle.await.unwrap();

    // At the moment ack was sent, restart had NOT executed yet.
    assert!(
        !restarter.executed(),
        "restart must not execute before RPC acknowledgement is returned"
    );

    // Detached restart still runs to completion even though caller is gone.
    assert!(
        restarter.wait_executed(Duration::from_secs(2)).await,
        "detached restart did not execute after caller dropped"
    );
    let recorded = order.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "restart_scheduled:linux_headless",
            "ack_sent",
            "restart_executed:linux_headless",
        ]
    );
}

// End-to-end on an isolated test engine: status -> start -> progress events
// -> outcome -> post-restart reported version is the new one (both in
// `node_update_status` and in mesh `engine_stats` / peer row).
#[tokio::test]
async fn e2e_status_start_progress_outcome_and_new_version_reported() {
    #[derive(kameo::Actor)]
    struct ProgressCollector {
        received: Arc<Mutex<Vec<UpdateProgress>>>,
    }
    impl kameo::message::Message<UpdateProgress> for ProgressCollector {
        type Reply = ();
        async fn handle(
            &mut self,
            ev: UpdateProgress,
            _: &mut kameo::message::Context<Self, Self::Reply>,
        ) {
            self.received.lock().unwrap().push(ev);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("t");
    std::fs::write(&exe, b"binary-2.1.0").unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();

    let received = Arc::new(Mutex::new(Vec::<UpdateProgress>::new()));
    let collector = kameo::actor::Spawn::spawn(ProgressCollector {
        received: Arc::clone(&received),
    });
    rt.subscribe::<ProgressCollector, UpdateProgress>(&collector)
        .await;

    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let restarter = Arc::new(FakeRestarter::new(
        Arc::clone(&order),
        Duration::from_millis(20),
    ));
    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(
                FakeInstaller::with_release("2.2.0")
                    .write_on_install(exe.clone(), b"binary-2.2.0".to_vec()),
            )),
            restarter: restarter.clone(),
            current_override: Some(v("2.1.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    // 1. Status before update
    let before = local_status(&actor, "node-1".into(), "node-1".into())
        .await
        .unwrap();
    assert_eq!(before.state, NodeUpdateState::Available);
    assert_eq!(before.current_version.as_deref(), Some("2.1.0"));
    assert_eq!(before.latest_version.as_deref(), Some("2.2.0"));
    assert_eq!(before.install_kind, Some(InstallKind::LinuxHeadless));
    assert!(before.can_update);
    assert_eq!(before.reason, None);

    // 2. Start update_apply
    let result = apply_now(&actor).await.unwrap();
    assert_eq!(
        result,
        UpdateApplyResult {
            status: UpdateApplyStatus::Applied,
            from: "2.1.0".into(),
            to: Some("2.2.0".into()),
            restarting: true,
        }
    );
    assert!(restarter.wait_executed(Duration::from_secs(2)).await);
    assert_eq!(std::fs::read(&exe).unwrap(), b"binary-2.2.0");

    // 3. Verify progress events arrived in exact phase order
    tokio::time::sleep(Duration::from_millis(20)).await;
    let phases: Vec<UpdatePhase> = received.lock().unwrap().iter().map(|e| e.phase).collect();
    assert_eq!(
        phases,
        vec![
            UpdatePhase::Checking,
            UpdatePhase::Downloading,
            UpdatePhase::Verifying,
            UpdatePhase::Installing,
            UpdatePhase::Restarting,
        ]
    );

    // 4. Simulate engine restart into v2.2.0: both `node_update_status` and
    // mesh `engine_stats` now report `"2.2.0"`.
    let rt_after = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt_after).await.unwrap();
    let actor_after = UpdateActor::spawn_custom(
        rt_after,
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(FakeInstaller::with_release("2.2.0"))),
            restarter: Arc::new(FakeRestarter::new(
                Arc::new(Mutex::new(Vec::new())),
                Duration::ZERO,
            )),
            current_override: Some(v("2.2.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );
    let after = local_status(&actor_after, "node-1".into(), "node-1".into())
        .await
        .unwrap();
    assert_eq!(after.state, NodeUpdateState::UpToDate);
    assert_eq!(after.current_version.as_deref(), Some("2.2.0"));
    assert_eq!(after.latest_version, None);

    // Mesh store persists and returns the running version in `engine_stats`.
    let mesh_db = dir.path().join("mesh.sqlite");
    let store = mesh::store::Store::open(&mesh_db, mesh::EngineId("node-1".into()))
        .await
        .unwrap();
    let mut stats = mesh::stats::probe(
        mesh::EngineId("node-1".into()),
        1000,
        dir.path(),
        &[],
        Some(mesh::EngineClass::Server),
    );
    stats.version = Some("2.2.0".into());
    store
        .put_stats(&stats, mesh::HubPref::Eligible, 1000, 1000)
        .await
        .unwrap();
    let persisted = store.stats().await.unwrap();
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].version.as_deref(), Some("2.2.0"));
}

// Unreachable / timed-out peer in `node_update_status` returns
// `state: "unreachable"`, `can_update: false`, `reason: "unreachable: <why>"`
// — never an RPC error.
#[tokio::test]
async fn node_update_status_unreachable_peer_returns_unreachable_state_not_error() {
    struct MockTransport {
        /// Peer behavior: `"hang"` sleeps forever, `"ok"` answers with NodeUpdateStatus,
        /// missing peer returns `Ok(None)` (offline).
        modes: HashMap<String, String>,
    }

    #[async_trait::async_trait]
    impl Transport for MockTransport {
        async fn open(
            &self,
            peer: &PeerId,
            _alpn: &str,
        ) -> anyhow::Result<Box<dyn replica::ByteStream>> {
            match self.modes.get(&peer.0).map(String::as_str) {
                Some("hang") => {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    anyhow::bail!("hung")
                }
                Some("ok") => {
                    let (client, server) = tokio::io::duplex(8192);
                    let peer_id = peer.0.clone();
                    tokio::spawn(async move {
                        let (r, mut w) = tokio::io::split(server);
                        let mut line = String::new();
                        let mut br = BufReader::new(r);
                        let _ = br.read_line(&mut line).await;
                        let reply = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": NodeUpdateStatus {
                                peer: peer_id,
                                name: Some("peer-online".into()),
                                state: NodeUpdateState::Available,
                                current_version: Some("2.1.0".into()),
                                latest_version: Some("2.2.0".into()),
                                applied: false,
                                install_kind: Some(InstallKind::LinuxHeadless),
                                can_update: true,
                                reason: None,
                            }
                        })
                        .to_string();
                        let _ = w.write_all(reply.as_bytes()).await;
                        let _ = w.write_all(b"\n").await;
                        let _ = w.shutdown().await;
                    });
                    Ok(Box::new(client))
                }
                _ => anyhow::bail!("peer not connected"),
            }
        }

        async fn accept(
            &self,
            _alpn: &str,
        ) -> anyhow::Result<(PeerId, Box<dyn replica::ByteStream>)> {
            anyhow::bail!("unused")
        }

        fn peers(&self) -> Vec<PeerId> {
            self.modes.keys().map(|k| PeerId(k.clone())).collect()
        }

        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<replica::PeerEvent> {
            tokio::sync::broadcast::channel(1).1
        }
    }

    let transport: Arc<dyn Transport> = Arc::new(MockTransport {
        modes: HashMap::from([
            ("peer-hang".into(), "hang".into()),
            ("peer-ok".into(), "ok".into()),
        ]),
    });

    let (owner_peer, _guard) = RpcPeer::open();
    let mut ext = Extensions::new();
    ext.insert(owner_peer);

    // Offline peer (not in transport) -> state: "unreachable", never an error
    let offline = query_peer_status_via(
        &ext,
        Some(Arc::clone(&transport)),
        "peer-offline",
        Some("box-offline".into()),
        Some("2.0.0".into()),
        Duration::from_millis(200),
    )
    .await;
    assert_eq!(offline.peer, "peer-offline");
    assert_eq!(offline.state, NodeUpdateState::Unreachable);
    assert!(!offline.can_update);
    assert!(
        offline
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with("unreachable: ")),
        "{offline:?}"
    );
    let json = serde_json::to_value(&offline).unwrap();
    assert_eq!(json["state"], "unreachable");

    // Hanging peer -> bounded by timeout, returns state: "unreachable" promptly
    let started = Instant::now();
    let timed_out = query_peer_status_via(
        &ext,
        Some(Arc::clone(&transport)),
        "peer-hang",
        Some("box-hang".into()),
        None,
        Duration::from_millis(150),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "timeout was not bounded: {:?}",
        started.elapsed()
    );
    assert_eq!(timed_out.peer, "peer-hang");
    assert_eq!(timed_out.state, NodeUpdateState::Unreachable);
    assert!(!timed_out.can_update);
    assert!(
        timed_out
            .reason
            .as_deref()
            .is_some_and(|r| r.starts_with("unreachable: ")),
        "{timed_out:?}"
    );

    // Online peer -> returns full NodeUpdateStatus
    let online = query_peer_status_via(
        &ext,
        Some(transport),
        "peer-ok",
        Some("box-ok".into()),
        None,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(online.peer, "peer-ok");
    assert_eq!(online.state, NodeUpdateState::Available);
    assert_eq!(online.latest_version.as_deref(), Some("2.2.0"));
    assert!(online.can_update);
}

// Stage reporter over real in-process HTTP server:
// - Exact stage order on success (`downloading`, `installing`, `restarting`)
// - ML-DSA-65 signature verifies with matching public key and `stage_id == sha256(pubkey)`
// - `readers` collected from `link.sqlite` (active devices only, revoked excluded) and `mesh.sqlite`
// - `failed` posted with error reason on install error
#[tokio::test]
async fn stage_reporter_posts_ordered_signed_records_over_http_and_reports_failure() {
    let posted: Arc<Mutex<Vec<(String, StagePostBody)>>> = Arc::new(Mutex::new(Vec::new()));
    let posted_srv = Arc::clone(&posted);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let posted_srv = Arc::clone(&posted_srv);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                // Read HTTP headers + full Content-Length body.
                let mut expected_total: Option<usize> = None;
                let mut header_end: Option<usize> = None;
                loop {
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                        let content_len = hdr_str
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + content_len);
                    }
                    if let Some(total) = expected_total
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                if let Some(hdr_end) = header_end {
                    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
                    let path = hdr_str
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    if let Some(stage_id) = path.strip_prefix("/stage/v1/")
                        && let Ok(body) = serde_json::from_slice::<StagePostBody>(&raw[hdr_end..])
                    {
                        posted_srv.lock().unwrap().push((stage_id.to_owned(), body));
                    }
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });

    // Prepare isolated data_dir with engine identity.mldsa + link.sqlite + mesh.sqlite readers.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("link")).unwrap();
    let engine_sk = pqsig::SigningKey::from_seed(&[0x42u8; pqsig::SEED_LEN]);
    let expected_stage_id = stage_id_for_pubkey(&engine_sk.verifying_key().to_bytes());
    assert_eq!(expected_stage_id.len(), 43);
    std::fs::write(
        dir.path().join("link").join("identity.mldsa"),
        *engine_sk.to_seed(),
    )
    .unwrap();

    // Seed link.sqlite with one active owner device (with mldsa_pub) and one revoked device.
    let active_dev_pk = pqsig::SigningKey::from_seed(&[0x11u8; pqsig::SEED_LEN])
        .verifying_key()
        .to_bytes();
    let revoked_dev_pk = pqsig::SigningKey::from_seed(&[0x22u8; pqsig::SEED_LEN])
        .verifying_key()
        .to_bytes();
    let mesh_peer_pk = pqsig::SigningKey::from_seed(&[0x33u8; pqsig::SEED_LEN])
        .verifying_key()
        .to_bytes();
    {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("link.sqlite"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE devices (id TEXT PRIMARY KEY, mldsa_pub TEXT, revoked_ms INTEGER)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO devices (id, mldsa_pub, revoked_ms) VALUES (?, ?, NULL)")
            .bind("dev-active")
            .bind(URL_SAFE_NO_PAD.encode(active_dev_pk))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO devices (id, mldsa_pub, revoked_ms) VALUES (?, ?, 999)")
            .bind("dev-revoked")
            .bind(URL_SAFE_NO_PAD.encode(revoked_dev_pk))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }
    {
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("mesh.sqlite"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE peer_pq_keys (id TEXT PRIMARY KEY, mldsa_pk BLOB NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO peer_pq_keys (id, mldsa_pk) VALUES (?, ?)")
            .bind("peer-owner")
            .bind(&mesh_peer_pk[..])
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    let readers = collect_readers(dir.path()).await;
    let active_hash = stage_id_for_pubkey(&active_dev_pk);
    let revoked_hash = stage_id_for_pubkey(&revoked_dev_pk);
    let peer_hash = stage_id_for_pubkey(&mesh_peer_pk);
    assert!(readers.contains(&active_hash));
    assert!(readers.contains(&peer_hash));
    assert!(
        !readers.contains(&revoked_hash),
        "revoked device must not be a reader"
    );

    // Configure Runtime with `link.enabled = true` and `link.relay = ws://{addr}`.
    let fig = figment::Figment::new().merge(figment::providers::Serialized::defaults(
        serde_json::json!({
            "link": {
                "enabled": true,
                "relay": format!("ws://{addr}"),
            }
        }),
    ));
    let rt = Runtime::new(fig, dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();
    assert_eq!(
        relay_http_base(&format!("ws://{addr}")).as_deref(),
        Some(format!("http://{addr}").as_str())
    );
    let reporter = StageReporter::from_runtime(&rt);
    assert!(reporter.is_active());
    install_stage_reporter(&rt, reporter);

    // Run update_apply with slight per-phase delay so all 3 stages post distinctly.
    let exe = dir.path().join("t");
    std::fs::write(&exe, b"old").unwrap();
    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(
                FakeInstaller::with_release("2.2.0").with_delay(Duration::from_millis(60)),
            )),
            restarter: Arc::new(FakeRestarter::new(
                Arc::new(Mutex::new(Vec::new())),
                Duration::ZERO,
            )),
            current_override: Some(v("2.1.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );
    apply_now(&actor).await.unwrap();

    // Wait for async HTTP posts to land.
    for _ in 0..40 {
        if posted.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let records = posted.lock().unwrap().clone();
    let stages: Vec<Stage> = records.iter().map(|(_, b)| b.rec.stage).collect();
    assert_eq!(
        stages,
        vec![Stage::Downloading, Stage::Installing, Stage::Restarting],
        "expected exact stage order, got: {stages:?}"
    );

    let mut prev_seq = 0u64;
    for (stage_id, body) in &records {
        assert_eq!(stage_id, &expected_stage_id);
        assert_eq!(body.v, 1);
        assert!(body.seq > prev_seq, "seq must be strictly monotonic");
        prev_seq = body.seq;
        assert_eq!(
            body.rec.error, None,
            "error must be null unless stage == failed"
        );
        assert!(body.readers.contains(&active_hash));
        assert!(body.readers.contains(&peer_hash));
        // ML-DSA-65 signature verifies against pubkey and stage_id == sha256(pubkey).
        verify_stage_post(stage_id, body).expect("ML-DSA signature must verify");
        // Tampering with rec or stage_id must fail verification.
        assert!(verify_stage_post("wrong-stage-id", body).is_err());
        let mut tampered = body.clone();
        tampered.rec.version = "9.9.9".into();
        assert!(verify_stage_post(stage_id, &tampered).is_err());
    }

    // Now test failure stage reporting (`failed` with error message).
    posted.lock().unwrap().clear();
    let actor_fail = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::linux_headless(&exe, true, true)),
            installer: Some(Arc::new(
                FakeInstaller::with_release("2.2.0")
                    .with_delay(Duration::from_millis(50))
                    .fail_at(UpdatePhase::Installing, "disk full during swap"),
            )),
            restarter: Arc::new(FakeRestarter::new(
                Arc::new(Mutex::new(Vec::new())),
                Duration::ZERO,
            )),
            current_override: Some(v("2.1.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );
    let _ = apply_now(&actor_fail).await.unwrap_err();
    for _ in 0..40 {
        if posted
            .lock()
            .unwrap()
            .iter()
            .any(|(_, b)| b.rec.stage == Stage::Failed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let fail_rec = posted
        .lock()
        .unwrap()
        .iter()
        .find(|(_, b)| b.rec.stage == Stage::Failed)
        .cloned()
        .expect("Stage::Failed must be posted on install error");
    assert!(
        fail_rec
            .1
            .rec
            .error
            .as_deref()
            .is_some_and(|e| e.contains("disk full during swap")),
        "{:?}",
        fail_rec.1.rec
    );
    verify_stage_post(&fail_rec.0, &fail_rec.1).expect("failed stage sig must verify");
    srv.abort();
}

// `starting` is posted BEFORE mesh init, `ready` after RPC init, and a
// hanging or down relay NEVER blocks or delays startup (well under 2 s).
#[tokio::test]
async fn stage_reporter_starting_before_mesh_and_hanging_relay_never_delays_startup() {
    struct RecordingSink {
        log: Arc<Mutex<Vec<String>>>,
        hang: Option<Duration>,
    }

    #[async_trait::async_trait]
    impl StageSink for RecordingSink {
        async fn post_stage(&self, _stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
            self.log
                .lock()
                .unwrap()
                .push(format!("stage:{}", body.rec.stage.as_str()));
            if let Some(d) = self.hang {
                tokio::time::sleep(d).await;
            }
            Ok(())
        }
    }

    // Part A: `starting` is posted strictly before mesh init, `ready` after RPC bind.
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let sk = pqsig::SigningKey::from_seed(&[0x55u8; pqsig::SEED_LEN]);
    let reporter = StageReporter::with_sink(
        sk.clone(),
        Arc::new(RecordingSink {
            log: Arc::clone(&log),
            hang: None,
        }),
        Arc::new(StaticReaderSource(vec![])),
        None,
        Duration::from_secs(2),
    );
    install_stage_reporter(&rt, reporter);

    // Mirrors `main.rs::start_plugins` + `bootstrap.rs::RpcPlugin::start`:
    report_lifecycle(&rt, Stage::Starting);
    tokio::time::sleep(Duration::from_millis(30)).await;
    log.lock().unwrap().push("init:mesh".into());
    log.lock().unwrap().push("init:rpc".into());
    report_lifecycle(&rt, Stage::Ready);
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert_eq!(
        *log.lock().unwrap(),
        vec!["stage:starting", "init:mesh", "init:rpc", "stage:ready"]
    );

    // Part B: Hanging relay sink (10 s) must NEVER delay startup (< 200 ms, well under 2 s).
    let hang_log = Arc::new(Mutex::new(Vec::<String>::new()));
    let rt_hang = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let hang_reporter = StageReporter::with_sink(
        sk,
        Arc::new(RecordingSink {
            log: Arc::clone(&hang_log),
            hang: Some(Duration::from_secs(10)),
        }),
        Arc::new(StaticReaderSource(vec![])),
        None,
        Duration::from_millis(200),
    );
    install_stage_reporter(&rt_hang, hang_reporter);

    let t0 = Instant::now();
    report_lifecycle(&rt_hang, Stage::Starting);
    report_lifecycle(&rt_hang, Stage::Ready);
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_millis(200),
        "hanging relay delayed startup by {elapsed:?}"
    );
}

// Canonical JSON key ordering matches RFC 8785 and `sign_stage_post` /
// `verify_stage_post` round-trips cleanly.
#[test]
fn canonical_json_sorts_nested_keys_deterministically() {
    let val = serde_json::json!({
        "rec": {
            "version": "2.1.0",
            "at_ms": 12345,
            "stage": "starting",
            "target_version": null,
            "error": null
        },
        "readers": ["r1", "r2"]
    });
    assert_eq!(
        canonical_json(&val),
        r#"{"readers":["r1","r2"],"rec":{"at_ms":12345,"error":null,"stage":"starting","target_version":null,"version":"2.1.0"}}"#
    );

    let sk = pqsig::SigningKey::from_seed(&[0x77u8; pqsig::SEED_LEN]);
    let rec = crate::stage::StageRec {
        stage: Stage::Starting,
        version: "2.1.0".into(),
        target_version: None,
        error: None,
        at_ms: 12345,
    };
    let (stage_id, body) = sign_stage_post(&sk, 1, rec, vec!["r1".into()]);
    assert_eq!(stage_id.len(), 43);
    assert_eq!(
        stage_id,
        stage_id_for_pubkey(&sk.verifying_key().to_bytes())
    );
    assert!(verify_stage_post(&stage_id, &body).is_ok());
}

// Red-proven regression test (01a27915-0736):
// Remote `update_apply` on a macOS `.app` node must hand off check/download/verify
// and install-and-restart to the running desktop Tauri host (`<data_dir>/desktop-update.json`),
// instead of swapping `/Applications/theuth.app` in the engine and exiting the sidecar alone.
#[tokio::test]
async fn macos_app_remote_update_delegates_to_desktop_host_instead_of_swapping_in_engine() {
    #[derive(kameo::Actor)]
    struct PhaseRecorder {
        phases: Arc<Mutex<Vec<UpdatePhase>>>,
    }
    impl kameo::message::Message<UpdateProgress> for PhaseRecorder {
        type Reply = ();
        async fn handle(
            &mut self,
            ev: UpdateProgress,
            _: &mut kameo::message::Context<Self, Self::Reply>,
        ) {
            self.phases.lock().unwrap().push(ev.phase);
        }
    }

    struct RecordingStageSink {
        stages: Arc<Mutex<Vec<Stage>>>,
    }
    #[async_trait::async_trait]
    impl StageSink for RecordingStageSink {
        async fn post_stage(&self, _stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
            self.stages.lock().unwrap().push(body.rec.stage);
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("theuth.app");
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
    let sidecar = bundle.join("Contents/MacOS/t");
    std::fs::write(&sidecar, b"old-sidecar-v2.45.4").unwrap();

    // Start a mock desktop host HTTP server matching the `<data_dir>/desktop-update.json` contract.
    let token = "test-desktop-host-secret-token";
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let install_done = Arc::new(tokio::sync::Notify::new());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.path().join("desktop-update.json"),
        serde_json::json!({
            "pid": std::process::id(),
            "port": port,
            "token": token,
        })
        .to_string(),
    )
    .unwrap();

    let calls_srv = Arc::clone(&calls);
    let install_done_srv = Arc::clone(&install_done);
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let calls_srv = Arc::clone(&calls_srv);
            let install_done_srv = Arc::clone(&install_done_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let auth_ok = req.lines().any(|l| {
                    l.split_once(':').is_some_and(|(k, v)| {
                        k.eq_ignore_ascii_case("authorization")
                            && v.trim() == format!("Bearer {token}")
                    })
                });
                if !auth_ok {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 24\r\nConnection: close\r\n\r\n{\"error\":\"unauthorized\"}",
                        )
                        .await;
                    return;
                }
                if first_line.starts_with("POST /update/check ") {
                    calls_srv.lock().unwrap().push("check".into());
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    for line in [
                        r#"{"phase":"checking"}"#,
                        r#"{"phase":"downloading","version":"2.46.0"}"#,
                        r#"{"phase":"verifying","version":"2.46.0"}"#,
                        r#"{"phase":"installing","version":"2.46.0"}"#,
                        r#"{"outcome":"ready","version":"2.46.0"}"#,
                    ] {
                        let chunk = format!("{:x}\r\n{line}\n\r\n", line.len() + 1);
                        let _ = stream.write_all(chunk.as_bytes()).await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                    let _ = stream.write_all(b"0\r\n\r\n").await;
                    let _ = stream.flush().await;
                } else if first_line.starts_with("POST /update/install ") {
                    calls_srv.lock().unwrap().push("install".into());
                    let body = r#"{"ok":true}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                    install_done_srv.notify_one();
                } else {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
        }
    });

    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();

    let stages = Arc::new(Mutex::new(Vec::<Stage>::new()));
    let sk = pqsig::SigningKey::from_seed(&[0x61u8; pqsig::SEED_LEN]);
    let reporter = StageReporter::with_sink(
        sk,
        Arc::new(RecordingStageSink {
            stages: Arc::clone(&stages),
        }),
        Arc::new(StaticReaderSource(vec![])),
        None,
        Duration::from_secs(2),
    );
    install_stage_reporter(&rt, reporter);

    let phases = Arc::new(Mutex::new(Vec::<UpdatePhase>::new()));
    let recorder = kameo::actor::Spawn::spawn(PhaseRecorder {
        phases: Arc::clone(&phases),
    });
    rt.subscribe::<PhaseRecorder, UpdateProgress>(&recorder)
        .await;

    // Point `cfg.url` at an unreachable dead endpoint so any divergent engine-side
    // manifest fetch fails immediately instead of hitting the network.
    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig {
                enabled: true,
                url: Some("http://127.0.0.1:1/must-not-be-called.json".into()),
                ..UpdateConfig::default()
            },
            debug_build: false,
            probe: Arc::new(MockInstallProbe::macos_app(&bundle, true)),
            installer: None,
            restarter: Arc::new(crate::installer::SystemRestarter),
            current_override: Some(v("2.45.4")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    let res = apply_now(&actor)
        .await
        .expect("remote update must succeed via desktop host");
    assert_eq!(
        res,
        UpdateApplyResult {
            status: UpdateApplyStatus::Applied,
            from: "2.45.4".into(),
            to: Some("2.46.0".into()),
            restarting: true,
        }
    );
    // At the instant RPC ack returned, `/update/install` must NOT have fired yet.
    assert_eq!(*calls.lock().unwrap(), vec!["check"]);

    // Detached restarter triggers `/update/install` on the desktop host shortly after ack.
    tokio::time::timeout(Duration::from_secs(3), install_done.notified())
        .await
        .expect("desktop host /update/install must be called after ack");

    assert_eq!(*calls.lock().unwrap(), vec!["check", "install"]);
    // Engine must never directly touch or swap the `.app` bundle on disk.
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"old-sidecar-v2.45.4");

    // Wait briefly for stage worker & wire events to settle.
    for _ in 0..20 {
        if stages.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        *phases.lock().unwrap(),
        vec![
            UpdatePhase::Checking,
            UpdatePhase::Downloading,
            UpdatePhase::Verifying,
            UpdatePhase::Installing,
            UpdatePhase::Restarting,
        ]
    );
    assert_eq!(
        *stages.lock().unwrap(),
        vec![Stage::Downloading, Stage::Installing, Stage::Restarting]
    );
    srv.abort();
}

#[tokio::test]
async fn macos_app_without_desktop_host_fails_cleanly_without_restarting() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("theuth.app");
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();

    // Missing `desktop-update.json` (even if probe says alive, installer still fails cleanly).
    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::macos_app(&bundle, true)),
            installer: None,
            restarter: Arc::new(crate::installer::SystemRestarter),
            current_override: Some(v("2.45.4")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );
    let err = apply_now(&actor).await.unwrap_err();
    assert!(
        err.contains("desktop app host is not running"),
        "expected clear missing-host error, got: {err}"
    );
    assert!(!rt.shutdown.is_cancelled());
}

#[tokio::test]
async fn macos_app_remote_update_reports_failed_stage_when_desktop_host_install_fails() {
    struct RecordingStageSink {
        records: Arc<Mutex<Vec<StagePostBody>>>,
    }
    #[async_trait::async_trait]
    impl StageSink for RecordingStageSink {
        async fn post_stage(&self, _stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
            self.records.lock().unwrap().push(body);
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("theuth.app");
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();

    let token = "fail-install-token";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.path().join("desktop-update.json"),
        serde_json::json!({
            "pid": std::process::id(),
            "port": port,
            "token": token,
        })
        .to_string(),
    )
    .unwrap();

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.starts_with("POST /update/check ") {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let line = r#"{"outcome":"ready","version":"2.46.0"}"#;
                    let chunk = format!("{:x}\r\n{line}\n\r\n0\r\n\r\n", line.len() + 1);
                    let _ = stream.write_all(chunk.as_bytes()).await;
                    let _ = stream.flush().await;
                } else if first_line.starts_with("POST /update/install ") {
                    let body = r#"{"error":"no update downloaded"}"#;
                    let resp = format!(
                        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });

    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();
    let records = Arc::new(Mutex::new(Vec::<StagePostBody>::new()));
    let sk = pqsig::SigningKey::from_seed(&[0x62u8; pqsig::SEED_LEN]);
    install_stage_reporter(
        &rt,
        StageReporter::with_sink(
            sk,
            Arc::new(RecordingStageSink {
                records: Arc::clone(&records),
            }),
            Arc::new(StaticReaderSource(vec![])),
            None,
            Duration::from_secs(2),
        ),
    );

    let actor = UpdateActor::spawn_custom(
        rt.clone(),
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::macos_app(&bundle, true)),
            installer: None,
            restarter: Arc::new(crate::installer::SystemRestarter),
            current_override: Some(v("2.45.4")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    let res = apply_now(&actor).await.unwrap();
    assert_eq!(res.status, UpdateApplyStatus::Applied);
    assert!(res.restarting);

    // Wait for detached restarter to hit `/update/install` (409) and report Stage::Failed.
    for _ in 0..40 {
        if records
            .lock()
            .unwrap()
            .iter()
            .any(|b| b.rec.stage == Stage::Failed)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let fail = records
        .lock()
        .unwrap()
        .iter()
        .find(|b| b.rec.stage == Stage::Failed)
        .cloned()
        .expect("Stage::Failed must be reported when desktop host install handoff fails");
    assert!(
        fail.rec
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no update downloaded")),
        "{:?}",
        fail.rec
    );
    // Engine must stay alive (no silent restart/exit) and actor must reset out of Updating.
    assert!(!rt.shutdown.is_cancelled());
    let st = local_status(&actor, "mac".into(), "mac".into())
        .await
        .unwrap();
    assert_ne!(st.state, NodeUpdateState::Updating);
    srv.abort();
}

#[tokio::test]
async fn macos_app_remote_update_up_to_date_does_not_call_install() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("theuth.app");
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();

    let token = "utd-token";
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.path().join("desktop-update.json"),
        serde_json::json!({
            "pid": std::process::id(),
            "port": port,
            "token": token,
        })
        .to_string(),
    )
    .unwrap();

    let calls_srv = Arc::clone(&calls);
    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let calls_srv = Arc::clone(&calls_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.starts_with("POST /update/check ") {
                    calls_srv.lock().unwrap().push("check".into());
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let line = r#"{"outcome":"up_to_date"}"#;
                    let chunk = format!("{:x}\r\n{line}\n\r\n0\r\n\r\n", line.len() + 1);
                    let _ = stream.write_all(chunk.as_bytes()).await;
                    let _ = stream.flush().await;
                } else if first_line.starts_with("POST /update/install ") {
                    calls_srv.lock().unwrap().push("install".into());
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}")
                        .await;
                }
            });
        }
    });

    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();
    let actor = UpdateActor::spawn_custom(
        rt,
        UpdateActorOptions {
            cfg: UpdateConfig::default(),
            debug_build: false,
            probe: Arc::new(MockInstallProbe::macos_app(&bundle, true)),
            installer: None,
            restarter: Arc::new(crate::installer::SystemRestarter),
            current_override: Some(v("2.46.0")),
            pubkey_b64: None,
            pubkey_pq: None,
            attached: None,
        },
    );

    let res = apply_now(&actor).await.unwrap();
    assert_eq!(
        res,
        UpdateApplyResult {
            status: UpdateApplyStatus::UpToDate,
            from: "2.46.0".into(),
            to: None,
            restarting: false,
        }
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(*calls.lock().unwrap(), vec!["check"]);
    srv.abort();
}

// Item 1: a hanging first `post_stage` times out inside `spawn_worker`, allowing
// a later coalesced `Stage::Ready` post to land with a strictly higher seq.
#[tokio::test]
async fn stage_reporter_hanging_first_post_times_out_and_coalesced_ready_lands() {
    struct HangFirstThenRecord {
        calls: AtomicUsize,
        first_entered: Arc<tokio::sync::Notify>,
        first_seq: Arc<Mutex<Option<u64>>>,
        delivered: Arc<Mutex<Vec<(String, StagePostBody)>>>,
        ready_landed: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl StageSink for HangFirstThenRecord {
        async fn post_stage(&self, stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                *self.first_seq.lock().unwrap() = Some(body.seq);
                self.first_entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!();
            }
            let is_ready = body.rec.stage == Stage::Ready;
            self.delivered
                .lock()
                .unwrap()
                .push((stage_id.to_owned(), body));
            if is_ready {
                self.ready_landed.notify_one();
            }
            Ok(())
        }
    }

    let first_entered = Arc::new(tokio::sync::Notify::new());
    let first_seq = Arc::new(Mutex::new(None));
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let ready_landed = Arc::new(tokio::sync::Notify::new());

    let sk = pqsig::SigningKey::from_seed(&[0x71u8; pqsig::SEED_LEN]);
    let reporter = StageReporter::with_sink(
        sk,
        Arc::new(HangFirstThenRecord {
            calls: AtomicUsize::new(0),
            first_entered: Arc::clone(&first_entered),
            first_seq: Arc::clone(&first_seq),
            delivered: Arc::clone(&delivered),
            ready_landed: Arc::clone(&ready_landed),
        }),
        Arc::new(StaticReaderSource(vec!["reader-a".into()])),
        None,
        Duration::from_millis(80),
    );

    reporter.report(Stage::Starting, "2.1.0", Some("2.2.0".into()), None);
    tokio::time::timeout(Duration::from_secs(1), first_entered.notified())
        .await
        .expect("worker must enter first post_stage");

    // Coalesce multiple updates while the first post is hanging; newest (`Ready`) wins.
    reporter.report(Stage::Downloading, "2.1.0", Some("2.2.0".into()), None);
    reporter.report(Stage::Installing, "2.1.0", Some("2.2.0".into()), None);
    reporter.report(Stage::Ready, "2.2.0", None, None);

    tokio::time::timeout(Duration::from_secs(2), ready_landed.notified())
        .await
        .expect("hanging first post must time out so coalesced Ready lands");

    let first_seq = first_seq
        .lock()
        .unwrap()
        .expect("first post seq must be recorded");
    let delivered = delivered.lock().unwrap();
    assert_eq!(
        delivered.len(),
        1,
        "only coalesced Ready should complete: {delivered:?}"
    );
    let (stage_id, body) = &delivered[0];
    assert_eq!(body.rec.stage, Stage::Ready);
    assert_eq!(body.rec.version, "2.2.0");
    assert_eq!(body.rec.target_version, None);
    assert_eq!(body.rec.error, None);
    assert!(
        body.seq > first_seq,
        "Ready seq ({}) must exceed timed-out seq ({first_seq})",
        body.seq
    );
    verify_stage_post(stage_id, body).expect("coalesced Ready signature must verify");
}

// Item 2: a hanging `ReaderSource::readers()` call shares the same timeout budget
// as `post_stage`, so a wedged reader lookup times out and a later coalesced `Ready` lands.
#[tokio::test]
async fn stage_reporter_hanging_reader_source_times_out_and_coalesced_ready_lands() {
    struct HangFirstReaderSource {
        calls: AtomicUsize,
        first_entered: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl ReaderSource for HangFirstReaderSource {
        async fn readers(&self) -> Vec<String> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.first_entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!();
            }
            vec!["reader-ok".into()]
        }
    }

    struct RecordingSink {
        delivered: Arc<Mutex<Vec<(String, StagePostBody)>>>,
        ready_landed: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl StageSink for RecordingSink {
        async fn post_stage(&self, stage_id: &str, body: StagePostBody) -> anyhow::Result<()> {
            let is_ready = body.rec.stage == Stage::Ready;
            self.delivered
                .lock()
                .unwrap()
                .push((stage_id.to_owned(), body));
            if is_ready {
                self.ready_landed.notify_one();
            }
            Ok(())
        }
    }

    let first_entered = Arc::new(tokio::sync::Notify::new());
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let ready_landed = Arc::new(tokio::sync::Notify::new());

    let sk = pqsig::SigningKey::from_seed(&[0x72u8; pqsig::SEED_LEN]);
    let reporter = StageReporter::with_sink(
        sk,
        Arc::new(RecordingSink {
            delivered: Arc::clone(&delivered),
            ready_landed: Arc::clone(&ready_landed),
        }),
        Arc::new(HangFirstReaderSource {
            calls: AtomicUsize::new(0),
            first_entered: Arc::clone(&first_entered),
        }),
        None,
        Duration::from_millis(80),
    );

    reporter.report(Stage::Starting, "2.1.0", Some("2.2.0".into()), None);
    tokio::time::timeout(Duration::from_secs(1), first_entered.notified())
        .await
        .expect("worker must enter first readers() call");

    reporter.report(Stage::Downloading, "2.1.0", Some("2.2.0".into()), None);
    reporter.report(Stage::Ready, "2.2.0", None, None);

    tokio::time::timeout(Duration::from_secs(1), ready_landed.notified())
        .await
        .expect("hanging readers() must time out so coalesced Ready lands");

    let delivered = delivered.lock().unwrap();
    assert_eq!(
        delivered.len(),
        1,
        "expected only Ready post: {delivered:?}"
    );
    let (stage_id, body) = &delivered[0];
    assert_eq!(body.rec.stage, Stage::Ready);
    assert_eq!(body.readers, vec!["reader-ok".to_owned()]);
    verify_stage_post(stage_id, body).expect("Ready signature must verify");
}

// Item 3: `SystemInstallProbe::dir_writable` delegates to `platform::files::writable`
// instead of creating/removing a fixed `.theuth-update-probe` file.
#[test]
fn system_install_probe_dir_writable_uses_platform_helper_without_fixed_probe_file() {
    let probe = SystemInstallProbe::default();

    // Pre-existing file named `.theuth-update-probe` must not be clobbered or removed.
    let dir_file = tempfile::tempdir().unwrap();
    let sentinel = dir_file.path().join(".theuth-update-probe");
    std::fs::write(&sentinel, b"keep-me").unwrap();
    assert!(probe.dir_writable(dir_file.path()));
    assert_eq!(
        std::fs::read(&sentinel).expect("sentinel file must not be deleted"),
        b"keep-me",
        "dir_writable must not overwrite or remove .theuth-update-probe"
    );

    // Pre-existing directory named `.theuth-update-probe` must not cause a false negative.
    let dir_subdir = tempfile::tempdir().unwrap();
    let subdir = dir_subdir.path().join(".theuth-update-probe");
    std::fs::create_dir(&subdir).unwrap();
    assert!(
        probe.dir_writable(dir_subdir.path()),
        "writable dir containing a .theuth-update-probe subdir must still probe writable"
    );
    assert!(subdir.is_dir());

    // Non-existent directory must report false.
    assert!(!probe.dir_writable(&dir_file.path().join("missing")));
}

// Item 4: `update_apply` refuses a local internal MCP/ACP agent (`RpcPeer::internal()`
// without `Forwarded`) while accepting a mesh-forwarded owner call (`RpcPeer::internal()`
// + `Forwarded`) as well as direct owner app / paired device calls.
#[tokio::test]
async fn update_apply_refuses_local_internal_agent_and_accepts_forwarded_owner() {
    let dir = tempfile::tempdir().unwrap();
    let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    declare_wire(&rt).await.unwrap();
    let methods: jsonrpsee::Methods = crate::rpc_module(Server::new(rt)).module.into();

    // 1. Local internal agent (MCP console / ACP half): refused with UNAUTHORIZED.
    let mut agent_ext = Extensions::new();
    agent_ext.insert(RpcPeer::internal());
    let err = raw_rpc(&methods, agent_ext, "update_apply", serde_json::json!([]))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        UNAUTHORIZED,
        "local internal agent must be refused on update_apply, got: {err:?}"
    );

    // 2. Mesh-forwarded owner call (`RpcPeer::internal()` + `Forwarded`): accepted by
    // the auth gate (reaches `update_actor()` -> `NOT_RUNNING` in this isolated test).
    let mut fwd_ext = Extensions::new();
    fwd_ext.insert(RpcPeer::internal());
    fwd_ext.insert(agent::rpc_forward::Forwarded(PeerId("hub-peer".into())));
    let fwd_err = raw_rpc(&methods, fwd_ext, "update_apply", serde_json::json!([]))
        .await
        .unwrap_err();
    assert_eq!(
        fwd_err.code(),
        NOT_RUNNING,
        "mesh-forwarded owner call must pass auth gate on update_apply, got: {fwd_err:?}"
    );

    // 3. Direct owner app (`RpcPeer::open()`) and paired owner device pass the auth gate.
    let (owner_peer, _g1) = RpcPeer::open();
    let mut owner_ext = Extensions::new();
    owner_ext.insert(owner_peer);
    let owner_err = raw_rpc(&methods, owner_ext, "update_apply", serde_json::json!([]))
        .await
        .unwrap_err();
    assert_eq!(owner_err.code(), NOT_RUNNING);

    let (device_peer, _g2) = RpcPeer::open_remote_device([9u8; 32]);
    let mut device_ext = Extensions::new();
    device_ext.insert(device_peer);
    let device_err = raw_rpc(&methods, device_ext, "update_apply", serde_json::json!([]))
        .await
        .unwrap_err();
    assert_eq!(device_err.code(), NOT_RUNNING);
}
