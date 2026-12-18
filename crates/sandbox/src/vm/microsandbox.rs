//! `impl VmRuntime for Microsandbox` over the microsandbox Rust SDK (79 §4.1).
//!
//! Measured behaviour this file is built on (S1, `79-as-built-S2.md`):
//! - mounts and ports cannot change in place and `Sandbox::restore` drops `init`; the sequence
//!   that keeps the disk *and* systemd is stop → disk snapshot → remove → recreate the full spec
//!   with `override_snapshot` ([`Microsandbox::recreate`]);
//! - `host_port: 0` is bound but never reported, so theuth picks the host port itself;
//! - full snapshots and default-flush disk snapshots are refused for `init: auto` guests.
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use microsandbox::{
    Checkpoints, Context as _, CreationProgress, LocalContext, MicrosandboxError,
    ModificationDisposition, NetworkPolicy, NetworkProfile, PlannedChange,
    ResourceConvergenceState, Sandbox, SandboxConfigPatch, Sandboxes,
    config::GlobalConfig,
    logs::LogOptions,
    protocol::fs::FsSetAttrs,
    sandbox::{RootfsSource, SandboxBuilder, SandboxSpecPatch, SandboxStatus},
    snapshot::GuestFlush,
};
use parking_lot::Mutex;
use platform::time::now_ms;

use super::{
    ImageRef, Init, LogLine, Mount, NetPolicy, Pending, Port, Preflight, ResizeOutcome,
    ResizeStatus, ResourceChange, SnapshotId, VmHandle, VmMetrics, VmRuntime, VmSnapshotInfo,
    VmSpec, VmStatus, install, preflight,
};
use crate::{Cmd, ExecOutput, Progress, types::VmConfig};

/// The label every theuth VM carries (value = its name).
pub const LABEL: &str = "io.theuth.sandbox";
const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const LIST_PAGE: u32 = 100;

/// The process-wide SDK context (one catalog and sqlite pool set per home), built for the
/// first `Microsandbox`'s home and rebuilt in place by [`reset_context`].
static CONTEXT: Mutex<Option<LocalContext>> = Mutex::new(None);
/// The `home` the context was built for, so `reset_context` rebuilds the same one.
static HOME: Mutex<String> = Mutex::new(String::new());

/// Mounts/ports recorded by `set_mounts`/`set_ports`, applied by the next `start`.
#[derive(Default)]
struct PendingSpec {
    mounts: Option<Vec<Mount>>,
    ports: Option<Vec<Port>>,
}

pub struct Microsandbox {
    cfg: VmConfig,
    sdk: GlobalConfig,
    // ponytail: process-local; after an engine restart the actor re-issues set_mounts/set_ports
    // from its record before `start` (the SDK config keeps the *old* mounts until then).
    pending: Mutex<HashMap<String, PendingSpec>>,
    /// Why the last extraction of the embedded runtime failed; preflight shows it as
    /// `runtime_extract_failed` until one succeeds.
    extract_failed: Mutex<Option<String>>,
}

/// The SDK context for `home` (`""` = the SDK default). The catalog opens lazily.
fn local_context(home: &str) -> microsandbox::MicrosandboxResult<LocalContext> {
    let mut b = LocalContext::builder();
    if !home.is_empty() {
        b = b.home(home);
    }
    b.build()
}

/// Rebuild the process-wide context for `home`; the previous one drops with its pools.
fn reset_context(home: &str) {
    match local_context(home) {
        Ok(c) => *CONTEXT.lock() = Some(c),
        Err(e) => tracing::error!("microsandbox context for {home:?} could not be rebuilt: {e}"),
    }
}

fn context() -> LocalContext {
    CONTEXT
        .lock()
        .clone()
        .expect("Microsandbox::new installs the SDK context")
}

fn sandboxes() -> Sandboxes {
    context().sandboxes()
}

fn checkpoints() -> Checkpoints {
    context().checkpoints()
}

impl Microsandbox {
    /// Installs the process-wide SDK context for `cfg.home` once.
    pub fn new(cfg: VmConfig) -> anyhow::Result<Self> {
        let sdk = install::config(&cfg.home);
        {
            let mut slot = CONTEXT.lock();
            if slot.is_none() {
                let c = local_context(&cfg.home).map_err(|e| {
                    anyhow!("microsandbox context for {}: {e}", sdk.home().display())
                })?;
                *slot = Some(c);
                *HOME.lock() = cfg.home.clone();
            }
        }
        Ok(Self {
            cfg,
            sdk,
            pending: Mutex::default(),
            extract_failed: Mutex::default(),
        })
    }

    /// Extract the embedded runtime into the home when it is not there yet (first use; seconds,
    /// no network). Remembers a failure for preflight.
    async fn setup_runtime(&self, out: &Progress) -> anyhow::Result<()> {
        match install::install(&self.sdk, out).await {
            Ok(_) => {
                *self.extract_failed.lock() = None;
                Ok(())
            }
            Err(e) => {
                *self.extract_failed.lock() = Some(format!("{e:#}"));
                Err(e)
            }
        }
    }

    async fn handle(&self, name: &str) -> anyhow::Result<Sandbox> {
        sandboxes()
            .get(name)
            .await
            .with_context(|| ctx(name, "lookup"))
    }

    /// The sandbox for guest operations, only when it already runs: SDK operations on a stopped
    /// sandbox would start it (microsandbox 0.8), which theuth leaves to `start`.
    async fn connect(&self, name: &str) -> anyhow::Result<Sandbox> {
        let sb = self.handle(name).await?;
        let status = sb.status().await.with_context(|| ctx(name, "connect"))?;
        if !matches!(status, SandboxStatus::Running | SandboxStatus::Draining) {
            bail!("{}: not running (status: {status:?})", ctx(name, "connect"));
        }
        Ok(sb)
    }

    /// Boot `builder` (detached), streaming progress; on failure remove the stopped record the
    /// SDK leaves behind. With `init: auto` the agent is ready ~1 s before `init.krun` hands PID 1
    /// to systemd; wait for that so "created" means systemd is up (79 §4.2).
    async fn boot(
        name: &str,
        builder: SandboxBuilder,
        out: &Progress,
        step: &str,
    ) -> anyhow::Result<Sandbox> {
        let (mut progress, task) = builder
            .detached(true)
            .create_with_progress()
            .with_context(|| ctx(name, "create"))?;
        while let Some(ev) = progress.recv().await {
            match ev {
                CreationProgress::Pull(p) => out.say(step, format!("pull: {p:?}")),
                CreationProgress::Startup(s) => out.say(step, format!("startup: {:?}", s.phase)),
            }
        }
        let sb = match task.await.with_context(|| ctx(name, "create task"))? {
            Ok(sb) => sb,
            Err(e) => {
                let _ = sandboxes().remove(name).await;
                // Smoke bug 2: one boot that died in the runtime child left the SDK's single write
                // connection wedged (every later `insert run` hit a FK error until the engine was
                // restarted). A fresh `LocalContext` = fresh sqlite pools; cheap, so do it on every
                // boot failure rather than only on the FK text.
                let home = HOME.lock().clone();
                reset_context(&home);
                let e = anyhow!(e);
                let e = if format!("{e:#}").contains("FOREIGN KEY constraint failed") {
                    e.context("the runtime database rejected the new sandbox row; the SDK connection was rebuilt — retry, and if it persists restart the engine to recover")
                } else {
                    e
                };
                return Err(e).with_context(|| ctx(name, "boot"));
            }
        };
        if is_systemd(&sb).await {
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                if let Ok(o) = sb.shell("cat /proc/1/comm").await
                    && o.stdout().is_ok_and(|s| s.trim() == "systemd")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        Ok(sb)
    }

    /// The whole `VmSpec` as a builder (ports with `host == 0` already resolved by the caller).
    fn builder(&self, spec: &VmSpec, ports: &[Port]) -> anyhow::Result<SandboxBuilder> {
        let image = match &spec.image {
            ImageRef::Oci { r#ref } => r#ref.clone(),
            ImageRef::Bootstrap { base, .. } => base.clone(),
        };
        let mut b = sandboxes()
            .builder(&spec.name)
            .image_with(|i| i.oci(image).root_disk(spec.root_disk_mib))
            .cpus(spec.cpus)
            .max_cpus(spec.max_cpus)
            .memory(spec.memory_mib)
            .max_memory(spec.max_memory_mib)
            .hostname(&spec.hostname)
            .label(LABEL, &spec.name)
            .ephemeral(spec.ephemeral);
        if spec.init == Init::Auto {
            b = b.init("auto");
        }
        for (k, v) in &spec.labels {
            b = b.label(k, v);
        }
        for (k, v) in &spec.env {
            b = b.env(k, v);
        }
        if let Some(s) = spec.idle_timeout_secs {
            b = b.idle_timeout(Duration::from_secs(u64::from(s)));
        }
        if let Some(s) = spec.max_duration_secs {
            b = b.max_duration(Duration::from_secs(u64::from(s)));
        }
        if !spec.files.is_empty() {
            let files = spec.files.clone();
            b = b.patch(|p| {
                files
                    .into_iter()
                    .fold(p, |p, f| p.file(f.path, f.bytes, Some(f.mode), true))
            });
        }
        b = b.network(|n| n.policy(policy(spec.network)));
        b = with_mounts(b, &spec.mounts)?;
        Ok(with_ports(b, ports))
    }

    /// Stop → disk snapshot → remove → recreate the persisted spec with `mounts`/`ports`
    /// swapped in, booted on the snapshot's disk (S1 sequence 6). Keeps `upper.ext4`, systemd
    /// and the labels; the helper snapshot stays as `auto-reconfigure-<ts>` for the actor to prune.
    async fn recreate(
        &self,
        h: &Sandbox,
        mounts: Option<Vec<Mount>>,
        ports: Option<Vec<Port>>,
        out: &Progress,
    ) -> anyhow::Result<()> {
        let name = h.name().to_owned();
        let mut spec = h
            .config()
            .await
            .with_context(|| ctx(&name, "read config"))?
            .local_spec()
            .cloned()
            .ok_or_else(|| anyhow!("{}: not a local sandbox", ctx(&name, "read config")))?;
        let status = h.status().await.with_context(|| ctx(&name, "status"))?;
        if matches!(status, SandboxStatus::Running | SandboxStatus::Paused) {
            h.stop_with_timeout(Duration::from_secs(30))
                .await
                .with_context(|| ctx(&name, "stop before reconfigure"))?;
        }
        let ts = now_ms() / 1000;
        let label = format!("auto-reconfigure-{ts}");
        // microsandbox 0.8 binds each snapshot group permanently to one sandbox instance id.
        // Put the pre-recreate helper checkpoint in its own group so recreating `name` does
        // not lock the primary group `name` to the removed instance.
        let reconf_group = format!("{name}.reconf-{ts}");
        capture_in_group(h, &reconf_group, &label, false, None)
            .await
            .with_context(|| ctx(&name, "snapshot before reconfigure"))?;
        let snap_ref = format!("{reconf_group}:{label}");
        out.say("start", format!("disk snapshot {snap_ref}"));
        sandboxes()
            .remove(&name)
            .await
            .with_context(|| ctx(&name, "remove before reconfigure"))?;
        out.say(
            "start",
            format!("removed {name}; recreating with the new shares/ports"),
        );
        // Patches were baked into the disk we keep; mounts/ports are replaced below.
        spec.patches.clear();
        if mounts.is_some() {
            spec.mounts.clear();
        }
        if ports.is_some() {
            spec.network.ports.clear();
        }
        // The persisted spec as an overlay on a builder bound to theuth's context (the SDK's
        // `SandboxBuilder::from(SandboxConfig)` binds the ambient default context instead).
        let mut b = sandboxes()
            .builder(&name)
            .overlay(SandboxConfigPatch::new().spec(SandboxSpecPatch::from(spec)))
            .override_snapshot(&snap_ref);
        if let Some(m) = &mounts {
            b = with_mounts(b, m)?;
        }
        if let Some(p) = &ports {
            b = with_ports(b, p);
        }
        // Booted detached: the returned resource owns no run, dropping it leaves the VM up.
        Self::boot(&name, b, out, "start").await.map(drop)
    }
}

/// Capture checkpoint `label` of `sb` into `group`, creating the group if needed.
async fn capture_in_group(
    sb: &Sandbox,
    group: &str,
    label: &str,
    full: bool,
    flush: Option<GuestFlush>,
) -> microsandbox::MicrosandboxResult<microsandbox::Checkpoint> {
    let vm = sb.name();
    if context().snapshots().get(group).await.is_ok() {
        let mut b = checkpoints().builder(label).group(group).from_sandbox(vm);
        if full {
            b = b.full();
        }
        if let Some(f) = flush {
            b = b.guest_flush(f);
        }
        return b.create().await;
    }
    sb.snapshot_with(group, |o| {
        let mut o = o.initial_checkpoint(label);
        if full {
            o = o.full();
        }
        if let Some(f) = flush {
            o = o.guest_flush(f);
        }
        o
    })
    .await
    .map(|r| r.checkpoint)
}

/// Remove `group` if no checkpoints remain in it so empty history directories left behind by
/// microsandbox 0.8 do not stay bound to removed sandbox instances.
async fn remove_empty_group(group: &str) {
    let prefix = format!("{group}:");
    let has_members = checkpoints().list().await.is_ok_and(|all| {
        all.iter()
            .any(|s| s.group() == Some(group) || s.name().is_some_and(|n| n.starts_with(&prefix)))
    });
    if !has_members && let Ok(g) = context().snapshots().get(group).await {
        let _ = g.remove().await;
    }
}

/// Capture checkpoint `label` of `sb` into the snapshot group named after the sandbox, falling
/// back to a per-instance group when microsandbox 0.8 reports that the primary group is bound
/// to an older recreated instance. Returns `(group_name, checkpoint)`.
async fn capture(
    sb: &Sandbox,
    label: &str,
    full: bool,
    flush: Option<GuestFlush>,
) -> microsandbox::MicrosandboxResult<(String, microsandbox::Checkpoint)> {
    let vm = sb.name();
    match capture_in_group(sb, vm, label, full, flush).await {
        Ok(cp) => Ok((vm.to_owned(), cp)),
        Err(e) if e.to_string().contains("bound to another sandbox instance") => {
            remove_empty_group(vm).await;
            if context().snapshots().get(vm).await.is_err() {
                let cp = capture_in_group(sb, vm, label, full, flush).await?;
                return Ok((vm.to_owned(), cp));
            }
            let id_slug: String = sb
                .id()
                .to_string()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            let group = format!("{vm}.i{}", id_slug.trim_end_matches('.'));
            let cp = capture_in_group(sb, &group, label, full, flush).await?;
            Ok((group, cp))
        }
        Err(e) => Err(e),
    }
}

fn is_vm_snapshot_group(vm: &str, group: &str) -> bool {
    group == vm
        || group
            .strip_prefix(vm)
            .is_some_and(|rest| rest.starts_with(".reconf-") || rest.starts_with(".i"))
}

fn ctx(name: &str, stage: &str) -> String {
    format!("sandbox {name}: {stage}")
}

fn policy(p: NetPolicy) -> NetworkPolicy {
    match p {
        NetPolicy::PublicHost => {
            NetworkPolicy::from_profiles([NetworkProfile::Public, NetworkProfile::Host])
        }
        NetPolicy::PublicHostPrivate => NetworkPolicy::from_profiles([
            NetworkProfile::Public,
            NetworkProfile::Host,
            NetworkProfile::Private,
        ]),
        NetPolicy::PublicOnly => NetworkPolicy::from_profiles([NetworkProfile::Public]),
        NetPolicy::None => NetworkPolicy::none(),
    }
}

fn with_mounts(mut b: SandboxBuilder, mounts: &[Mount]) -> anyhow::Result<SandboxBuilder> {
    for m in mounts {
        // `/tmp` is a symlink on macOS and virtiofs refuses the un-canonical path at boot.
        let host = std::fs::canonicalize(&m.host)
            .with_context(|| format!("share {}: host path", m.host.display()))?;
        let ro = m.readonly;
        b = b.volume(&m.guest, move |v| {
            let v = v.bind(host);
            if ro { v.readonly() } else { v }
        });
    }
    Ok(b)
}

fn with_ports(mut b: SandboxBuilder, ports: &[Port]) -> SandboxBuilder {
    for p in ports {
        let ip: IpAddr = p.host_ip.parse().unwrap_or(LOCALHOST);
        b = if p.udp {
            b.port_udp_bind(ip, p.host, p.guest)
        } else {
            b.port_bind(ip, p.host, p.guest)
        };
    }
    b
}

/// A free loopback port (bind-and-release). The runtime never reports the port it picks for
/// `host: 0`, so the caller picks; the race window is microseconds and `create` retries once.
pub fn free_port(udp: bool) -> anyhow::Result<u16> {
    let port = if udp {
        std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port()
    } else {
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port()
    };
    Ok(port)
}

/// Replace every `host == 0` with a free loopback port. Callers persist the result: a `0` left
/// in a record would bind a different port on every restart.
pub fn resolve_ports(ports: &[Port]) -> anyhow::Result<Vec<Port>> {
    ports
        .iter()
        .map(|p| {
            Ok(Port {
                host: if p.host == 0 {
                    free_port(p.udp)?
                } else {
                    p.host
                },
                ..p.clone()
            })
        })
        .collect()
}

fn map_status(s: SandboxStatus) -> VmStatus {
    match s {
        SandboxStatus::Running | SandboxStatus::Starting | SandboxStatus::Draining => {
            VmStatus::Running
        }
        SandboxStatus::Paused => VmStatus::Paused,
        SandboxStatus::Created | SandboxStatus::Stopped => VmStatus::Stopped,
        SandboxStatus::Crashed => VmStatus::Crashed,
    }
}

fn map_exec(o: microsandbox::ExecOutput) -> ExecOutput {
    ExecOutput {
        status: o.status().code,
        stdout: o.stdout_bytes().to_vec(),
        stderr: o.stderr_bytes().to_vec(),
    }
}

async fn is_systemd(sb: &Sandbox) -> bool {
    sb.config()
        .await
        .is_ok_and(|c| c.local_spec().is_some_and(|s| s.init.is_some()))
}

async fn status_of(sb: &Sandbox) -> anyhow::Result<SandboxStatus> {
    sb.status().await.with_context(|| ctx(sb.name(), "status"))
}

/// `nproc` and `MemTotal` (MiB) as the guest sees them.
async fn guest_size(sb: &Sandbox) -> Option<(u8, u32)> {
    let o = sb
        .shell("nproc; awk '/MemTotal/{print $2}' /proc/meminfo")
        .await
        .ok()?;
    let s = o.stdout().ok()?;
    let mut it = s.lines();
    let cpus = it.next()?.trim().parse().ok()?;
    let kib: u32 = it.next()?.trim().parse().ok()?;
    Some((cpus, kib / 1024))
}

#[async_trait::async_trait]
impl VmRuntime for Microsandbox {
    fn kind(&self) -> &'static str {
        "microsandbox"
    }

    async fn preflight(&self) -> Preflight {
        let cfg = self.cfg.clone();
        let cfg2 = cfg.clone();
        let extract_failed = self.extract_failed.lock().clone();
        let probe = move || {
            let mut facts = preflight::probe(&cfg);
            facts.extract_failed = extract_failed;
            preflight::evaluate(&facts, &cfg)
        };
        match tokio::task::spawn_blocking(probe).await {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("sandbox preflight probe panicked: {e}");
                let host = super::HostFacts {
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                    cores: 0,
                    mem_bytes: 0,
                    disk_free_bytes: 0,
                };
                Preflight {
                    runtime: super::RuntimeState::Missing,
                    virt: super::VirtState::Unsupported {
                        why: format!("preflight probe failed: {e}"),
                    },
                    defaults: super::Resources::derive(&host, &cfg2.defaults),
                    host,
                    blockers: vec![super::Blocker {
                        code: "preflight_failed".into(),
                        message: format!("the host probe failed: {e}"),
                        fix: Some("check the engine log; retry".into()),
                        installable: false,
                    }],
                    warnings: Vec::new(),
                    checked_at_ms: now_ms(),
                }
            }
        }
    }

    async fn install(&self, out: &Progress) -> anyhow::Result<()> {
        self.setup_runtime(out).await
    }

    async fn create(&self, spec: &VmSpec, out: &Progress) -> anyhow::Result<VmHandle> {
        let name = spec.name.as_str();
        if !matches!(
            install::resolve(&self.sdk),
            super::RuntimeState::Embedded {
                extracted: true,
                ..
            } | super::RuntimeState::Installed { .. }
        ) {
            self.setup_runtime(out).await?;
        }
        if let Ok(h) = sandboxes().get(name).await {
            let cfg = h.config().await.with_context(|| ctx(name, "read config"))?;
            let cfg = cfg
                .local_spec()
                .ok_or_else(|| anyhow!("sandbox {name}: not a local sandbox"))?;
            if cfg.labels.get(LABEL).is_none_or(|v| v != name) {
                bail!("sandbox {name}: the name is taken by a sandbox theuth did not create");
            }
            let same_image = match (&cfg.image, &spec.image) {
                (RootfsSource::Oci(o), ImageRef::Oci { r#ref }) => o.reference == *r#ref,
                (RootfsSource::Oci(o), ImageRef::Bootstrap { base, .. }) => o.reference == *base,
                _ => false,
            };
            if same_image {
                out.say("create", format!("adopting existing sandbox {name}"));
                if map_status(status_of(&h).await?) == VmStatus::Stopped {
                    sandboxes()
                        .start_detached(name)
                        .await
                        .map(drop)
                        .with_context(|| ctx(name, "start"))?;
                }
                return Ok(VmHandle {
                    name: name.into(),
                    runtime_id: Some(h.id().to_string()),
                });
            }
            out.say(
                "create",
                format!("replacing sandbox {name} (image changed)"),
            );
            h.destroy()
                .await
                .with_context(|| ctx(name, "destroy stale"))?;
        }
        let auto_ports = spec.ports.iter().any(|p| p.host == 0);
        let mut ports = resolve_ports(&spec.ports)?;
        let mut tries = if auto_ports { 3 } else { 1 };
        let sb = loop {
            tries -= 1;
            match Self::boot(name, self.builder(spec, &ports)?, out, "create").await {
                Ok(sb) => break sb,
                Err(e) if tries > 0 && format!("{e:#}").contains("Address already in use") => {
                    out.say("create", "published port taken; picking another");
                    ports = resolve_ports(&spec.ports)?;
                    let _ = e;
                }
                Err(e) => return Err(e),
            }
        };
        if auto_ports {
            let picked: Vec<String> = ports
                .iter()
                .map(|p| {
                    format!(
                        "{}:{}->{}/{}",
                        p.host_ip,
                        p.host,
                        p.guest,
                        if p.udp { "udp" } else { "tcp" }
                    )
                })
                .collect();
            out.say("create", format!("published {}", picked.join(", ")));
        }
        Ok(VmHandle {
            name: name.into(),
            runtime_id: Some(sb.id().to_string()),
        })
    }

    async fn status(&self, h: &VmHandle) -> anyhow::Result<VmStatus> {
        match sandboxes().get(&h.name).await {
            Ok(sh) => Ok(map_status(status_of(&sh).await?)),
            Err(MicrosandboxError::SandboxNotFound(_)) => Ok(VmStatus::Gone),
            Err(e) => Err(anyhow!(e)).with_context(|| ctx(&h.name, "status")),
        }
    }

    async fn start(&self, h: &VmHandle, out: &Progress) -> anyhow::Result<()> {
        let sh = self.handle(&h.name).await?;
        let pending = self.pending.lock().remove(&h.name);
        match pending {
            Some(p) if p.mounts.is_some() || p.ports.is_some() => {
                self.recreate(&sh, p.mounts, p.ports, out).await
            }
            _ => sandboxes()
                .start_detached(&h.name)
                .await
                .map(|_| ())
                .with_context(|| ctx(&h.name, "start")),
        }
    }

    async fn stop(&self, h: &VmHandle, grace: Duration) -> anyhow::Result<()> {
        let sh = self.handle(&h.name).await?;
        match sh.stop_with_timeout(grace).await {
            Ok(()) => Ok(()),
            Err(MicrosandboxError::StopTimeout { .. }) => sh
                .kill()
                .await
                .with_context(|| ctx(&h.name, "kill after grace")),
            Err(e) => Err(anyhow!(e)).with_context(|| ctx(&h.name, "stop")),
        }
    }

    // Host control, not the agent: `connect()` refuses a Paused sandbox.
    async fn pause(&self, h: &VmHandle) -> anyhow::Result<()> {
        self.handle(&h.name)
            .await?
            .pause()
            .await
            .with_context(|| ctx(&h.name, "pause"))
    }

    async fn resume(&self, h: &VmHandle) -> anyhow::Result<()> {
        self.handle(&h.name)
            .await?
            .resume()
            .await
            .with_context(|| ctx(&h.name, "resume"))
    }

    async fn destroy(&self, h: &VmHandle) -> anyhow::Result<()> {
        self.pending.lock().remove(&h.name);
        match sandboxes().get(&h.name).await {
            Ok(sh) => {
                // `destroy` (like `remove`) refuses a paused VM: "still running".
                if status_of(&sh).await? == SandboxStatus::Paused {
                    sh.resume()
                        .await
                        .with_context(|| ctx(&h.name, "resume before destroy"))?;
                }
                sh.destroy().await.with_context(|| ctx(&h.name, "destroy"))
            }
            Err(MicrosandboxError::SandboxNotFound(_)) => Ok(()),
            Err(e) => Err(anyhow!(e)).with_context(|| ctx(&h.name, "destroy")),
        }
    }

    async fn exec(&self, h: &VmHandle, cmd: Cmd) -> anyhow::Result<ExecOutput> {
        let sb = self.connect(&h.name).await?;
        let stdin = cmd.stdin.clone();
        sb.shell_with(cmd.line.clone(), move |o| {
            let o = o.timeout(cmd.timeout);
            match stdin {
                Some(b) => o.stdin_bytes(b.to_vec()),
                None => o.stdin_null(),
            }
        })
        .await
        .map(map_exec)
        .with_context(|| ctx(&h.name, &format!("exec `{}`", cmd.line)))
    }

    async fn put(&self, h: &VmHandle, path: &str, bytes: Bytes, mode: u32) -> anyhow::Result<()> {
        let sb = self.connect(&h.name).await?;
        let stage = |s: &str| ctx(&h.name, &format!("put {path}: {s}"));
        if let Some((dir, _)) = path.rsplit_once('/')
            && !dir.is_empty()
        {
            let o = sb
                .shell(format!("mkdir -p '{dir}'"))
                .await
                .with_context(|| stage("mkdir"))?;
            if o.status().code != 0 {
                bail!(
                    "{}",
                    stage(&format!("mkdir failed: {}", o.stderr().unwrap_or_default()))
                );
            }
        }
        let tmp = format!("{path}.theuth-tmp");
        let fs = sb.fs();
        fs.write(&tmp, &bytes)
            .await
            .with_context(|| stage("write"))?;
        fs.set_stat(
            &tmp,
            false,
            FsSetAttrs {
                mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .with_context(|| stage("chmod"))?;
        fs.rename(&tmp, path).await.with_context(|| stage("rename"))
    }

    async fn resize(&self, h: &VmHandle, change: ResourceChange) -> anyhow::Result<ResizeOutcome> {
        let sh = self.handle(&h.name).await?;
        // The SDK silently ignores a smaller root disk; design §5.5 says refuse it.
        if let Some(want) = change.root_disk_mib {
            let current = match sh
                .config()
                .await
                .ok()
                .and_then(|c| c.local_spec().map(|s| s.image.clone()))
            {
                Some(RootfsSource::Oci(o)) => match o.root_disk {
                    Some(microsandbox::sandbox::RootDisk::Managed { size_mib: Some(m) }) => Some(m),
                    _ => None,
                },
                _ => None,
            };
            // A snapshot-restored disk has no configured size: take the filesystem's, rounded
            // up to 256 MiB (ext4 metadata eats ~3 %).
            let current = match current {
                Some(m) => m,
                None => {
                    let m = sh
                        .metrics()
                        .await
                        .with_context(|| ctx(&h.name, "metrics"))?;
                    let bytes = m.upper_used_bytes.unwrap_or(0) + m.upper_free_bytes.unwrap_or(0);
                    u32::try_from(bytes.div_ceil(256 << 20) * 256).unwrap_or(u32::MAX)
                }
            };
            if want < current {
                bail!(
                    "sandbox {}: the root disk can only grow ({current} MiB now, {want} MiB asked)",
                    h.name
                );
            }
        }
        let with = |mut m: microsandbox::SandboxModificationBuilder, c: &ResourceChange| {
            if let Some(v) = c.cpus {
                m = m.cpus(v);
            }
            if let Some(v) = c.max_cpus {
                m = m.max_cpus(v);
            }
            if let Some(v) = c.memory_mib {
                m = m.memory(v);
            }
            if let Some(v) = c.max_memory_mib {
                m = m.max_memory(v);
            }
            if let Some(v) = c.root_disk_mib {
                m = m.root_disk_size(v);
            }
            m
        };
        let plan = with(sh.modify(), &change)
            .dry_run()
            .await
            .with_context(|| ctx(&h.name, "resize plan"))?;
        let mut live = ResourceChange::default();
        let mut later = ResourceChange::default();
        for c in &plan.changes {
            let PlannedChange::Config(c) = c else {
                continue;
            };
            let (dst, field) = match c.disposition {
                ModificationDisposition::Live => (&mut live, c.field.as_str()),
                ModificationDisposition::NextStart | ModificationDisposition::RequiresRestart => {
                    (&mut later, c.field.as_str())
                }
                ModificationDisposition::Unsupported => bail!(
                    "sandbox {}: resize {} {}→{} is not supported: {}",
                    h.name,
                    c.field,
                    c.before.as_deref().unwrap_or("?"),
                    c.after.as_deref().unwrap_or("?"),
                    c.reason.as_deref().unwrap_or("no reason given")
                ),
            };
            match field {
                "cpus" => dst.cpus = change.cpus,
                "max_cpus" => dst.max_cpus = change.max_cpus,
                "memory" => dst.memory_mib = change.memory_mib,
                "max_memory" => dst.max_memory_mib = change.max_memory_mib,
                "root_disk_size" | "root_disk" => dst.root_disk_mib = change.root_disk_mib,
                _ => {}
            }
        }
        let mut status = ResizeStatus::Applied;
        if live != ResourceChange::default() {
            let applied = with(sh.modify(), &live)
                .apply()
                .await
                .with_context(|| ctx(&h.name, "resize apply"))?;
            for r in &applied.resize_status {
                match r.state {
                    ResourceConvergenceState::GuestRefused | ResourceConvergenceState::Failed => {
                        status = ResizeStatus::GuestRefused {
                            why: format!("{:?} {}→{}", r.resource, r.requested, r.actual),
                        }
                    }
                    ResourceConvergenceState::Accepted | ResourceConvergenceState::Converging => {
                        if status == ResizeStatus::Applied {
                            status = ResizeStatus::Converging;
                        }
                    }
                    ResourceConvergenceState::Applied => {}
                }
            }
        }
        if later != ResourceChange::default() {
            with(sh.modify(), &later)
                .next_start()
                .apply()
                .await
                .with_context(|| ctx(&h.name, "resize next_start"))?;
        }
        // No completion event (upstream #1578): poll the guest until it reports the new size.
        if status == ResizeStatus::Converging
            && (live.cpus.is_some() || live.memory_mib.is_some())
            && let Ok(sb) = self.connect(&h.name).await
        {
            let deadline = Instant::now() + Duration::from_secs(self.cfg.resize_settle_secs);
            while Instant::now() < deadline {
                if let Some((cpus, mem)) = guest_size(&sb).await {
                    let cpu_ok = live.cpus.is_none_or(|c| c == cpus);
                    // MemTotal sits a few % under the plugged size (kernel reservations).
                    let mem_ok = live
                        .memory_mib
                        .is_none_or(|m| mem >= m * 92 / 100 && mem <= m + m / 50);
                    if cpu_ok && mem_ok {
                        status = ResizeStatus::Applied;
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        Ok(ResizeOutcome {
            applied: live,
            next_start: later,
            status,
            restart_required: later != ResourceChange::default(),
        })
    }

    async fn set_mounts(&self, h: &VmHandle, mounts: &[Mount]) -> anyhow::Result<Pending> {
        let sh = self.handle(&h.name).await?;
        self.pending
            .lock()
            .entry(h.name.clone())
            .or_default()
            .mounts = Some(mounts.to_vec());
        Ok(Pending {
            restart_required: map_status(status_of(&sh).await?) != VmStatus::Stopped,
        })
    }

    async fn set_ports(&self, h: &VmHandle, ports: &[Port]) -> anyhow::Result<Pending> {
        let sh = self.handle(&h.name).await?;
        self.pending.lock().entry(h.name.clone()).or_default().ports = Some(resolve_ports(ports)?);
        Ok(Pending {
            restart_required: map_status(status_of(&sh).await?) != VmStatus::Stopped,
        })
    }

    async fn metrics(&self, h: &VmHandle) -> anyhow::Result<VmMetrics> {
        let m = self
            .handle(&h.name)
            .await?
            .metrics()
            .await
            .with_context(|| ctx(&h.name, "metrics"))?;
        // `memory_bytes` reads 0 right after a resize; fall back to limit − available.
        let memory_bytes = if m.memory_bytes > 0 {
            m.memory_bytes
        } else {
            m.memory_limit_bytes
                .saturating_sub(m.memory_available_bytes.unwrap_or(m.memory_limit_bytes))
        };
        Ok(VmMetrics {
            cpu_percent: m.cpu_percent,
            memory_bytes,
            memory_limit_bytes: m.memory_limit_bytes,
            disk_used_bytes: m.upper_used_bytes.unwrap_or(0),
            disk_free_bytes: m.upper_free_bytes.unwrap_or(0),
            net_rx_bytes: m.net_rx_bytes,
            net_tx_bytes: m.net_tx_bytes,
            uptime_secs: m.uptime.as_secs(),
            at_ms: m.timestamp.timestamp_millis().max(0) as u64,
        })
    }

    /// The SDK's log store holds exec output and the host-side runtime log only; the guest
    /// journal comes from `journalctl` when systemd is PID 1 and the VM is running.
    async fn logs(&self, h: &VmHandle, tail: usize) -> anyhow::Result<Vec<LogLine>> {
        let sh = self.handle(&h.name).await?;
        let opts = LogOptions {
            tail: Some(tail),
            ..Default::default()
        };
        let mut lines: Vec<LogLine> = sh
            .logs(&opts)
            .await
            .with_context(|| ctx(&h.name, "logs"))?
            .into_iter()
            .map(|e| LogLine {
                at_ms: e.timestamp.timestamp_millis().max(0) as u64,
                source: format!("{:?}", e.source).to_lowercase(),
                line: String::from_utf8_lossy(&e.data).trim_end().to_owned(),
            })
            .collect();
        if is_systemd(&sh).await
            && let Ok(sb) = self.connect(&h.name).await
            && let Ok(o) = sb
                .shell(format!(
                    "journalctl -n {tail} --no-pager -o short-unix 2>/dev/null"
                ))
                .await
        {
            for l in o.stdout().unwrap_or_default().lines() {
                let (ts, rest) = l.split_once(' ').unwrap_or(("0", l));
                lines.push(LogLine {
                    at_ms: (ts.parse::<f64>().unwrap_or(0.0) * 1000.0) as u64,
                    source: "system".into(),
                    line: rest.to_owned(),
                });
            }
        }
        lines.sort_by_key(|l| l.at_ms);
        let skip = lines.len().saturating_sub(tail);
        Ok(lines.split_off(skip))
    }

    async fn snapshot(
        &self,
        h: &VmHandle,
        name: &str,
        full: bool,
        out: &Progress,
    ) -> anyhow::Result<SnapshotId> {
        let sh = self.handle(&h.name).await?;
        let systemd = is_systemd(&sh).await;
        if full && systemd {
            bail!(
                "sandbox {}: full snapshots are not available for systemd guests (init auto) in microsandbox 0.7.4 — the workload freezer is unavailable; take a disk snapshot instead",
                h.name
            );
        }
        let running = map_status(status_of(&sh).await?) == VmStatus::Running;
        let mut flush = None;
        if !full && running {
            // Default flush needs the freezer; `sync` in the guest + Skip is the working route.
            if let Ok(sb) = self.connect(&h.name).await {
                let _ = sb.shell("sync").await;
            }
            flush = Some(GuestFlush::Skip);
        }
        let t = Instant::now();
        let (group, snap) = capture(&sh, name, full, flush)
            .await
            .with_context(|| ctx(&h.name, &format!("snapshot {name}")))?;
        let id = SnapshotId(format!("{group}:{name}"));
        out.say(
            "snapshot",
            format!(
                "{} ({}, virtual {} MiB) in {} ms",
                id.0,
                if full { "full" } else { "disk" },
                snap.size_bytes().unwrap_or(0) / (1024 * 1024),
                t.elapsed().as_millis()
            ),
        );
        // The SDK indexes on create but only warns when that write fails (smoke bug 2: `msb
        // snapshot ls` empty until `reindex`); fall back to its reindex when the id is missing.
        if !self
            .snapshots(h)
            .await
            .is_ok_and(|l| l.iter().any(|s| s.id == id))
        {
            match checkpoints().reindex_default().await {
                Ok(n) => out.say(
                    "snapshot",
                    format!("{} was not indexed; reindexed {n} snapshots", id.0),
                ),
                Err(e) => tracing::warn!("snapshot {}: reindex: {e}", id.0),
            }
        }
        Ok(id)
    }

    /// `Sandbox::restore` drops `init`, cpus/memory, ports and mounts (upstream #1676); the
    /// full `spec` is booted on the snapshot's disk with `override_snapshot` instead.
    async fn restore(
        &self,
        id: &SnapshotId,
        as_name: &str,
        spec: &VmSpec,
        out: &Progress,
    ) -> anyhow::Result<VmHandle> {
        if sandboxes().get(as_name).await.is_ok() {
            bail!("sandbox {as_name}: already exists; restore needs a free name");
        }
        let mut spec = spec.clone();
        spec.name = as_name.into();
        // The disk already holds the pre-boot files; patching again would only rewrite them.
        spec.files.clear();
        let ports = resolve_ports(&spec.ports)?;
        let b = self.builder(&spec, &ports)?.override_snapshot(&id.0);
        let sb = Self::boot(as_name, b, out, "restore").await?;
        Ok(VmHandle {
            name: as_name.into(),
            runtime_id: Some(sb.id().to_string()),
        })
    }

    async fn snapshots(&self, h: &VmHandle) -> anyhow::Result<Vec<VmSnapshotInfo>> {
        let prefix = format!("{}:", h.name);
        let all = checkpoints()
            .list()
            .await
            .with_context(|| ctx(&h.name, "list snapshots"))?;
        Ok(all
            .into_iter()
            .filter_map(|s| {
                let name = s.name()?;
                let (id, label) = match (s.group(), name.strip_prefix(&prefix)) {
                    (Some(g), _) if is_vm_snapshot_group(&h.name, g) => {
                        let label = name.strip_prefix(&format!("{g}:")).unwrap_or(name);
                        (SnapshotId(format!("{g}:{label}")), label)
                    }
                    (_, Some(l)) => (SnapshotId(format!("{prefix}{l}")), l),
                    _ => return None,
                };
                Some(VmSnapshotInfo {
                    id,
                    label: label.to_owned(),
                    full: s.scope() == microsandbox::SnapshotScope::Full,
                    at_ms: s.created_at().and_utc().timestamp_millis().max(0) as u64,
                    bytes: s.size_bytes(),
                    auto: label.starts_with("auto-"),
                })
            })
            .collect())
    }

    /// The SDK refuses to remove a group's head while other members exist; move the head to
    /// another member of the same VM first, then retry.
    async fn delete_snapshot(&self, id: &SnapshotId) -> anyhow::Result<()> {
        let stage = || format!("snapshot {}: delete", id.0);
        let (group, _) = id.0.split_once(':').unwrap_or((&id.0, ""));
        match checkpoints().remove(&id.0, true).await {
            Ok(()) => {
                remove_empty_group(group).await;
                return Ok(());
            }
            Err(e) if e.to_string().contains("cannot remove current head") => {}
            Err(e) => return Err(anyhow!(e)).with_context(stage),
        }
        let vm = group
            .split_once(".reconf-")
            .or_else(|| group.split_once(".i"))
            .map_or(group, |(base, _)| base);
        let h = VmHandle {
            name: vm.into(),
            runtime_id: None,
        };
        let group_prefix = format!("{group}:");
        let other = self
            .snapshots(&h)
            .await?
            .into_iter()
            .find(|s| s.id != *id && s.id.0.starts_with(&group_prefix))
            .ok_or_else(|| {
                anyhow!(
                    "{}: it is the group head and no other member was found",
                    stage()
                )
            })?;
        let (other_group, member) = other.id.0.split_once(':').unwrap_or((group, &other.id.0));
        context()
            .snapshots()
            .get(other_group)
            .await
            .with_context(|| format!("{}: open group {other_group}", stage()))?
            .set_head(member)
            .await
            .with_context(|| format!("{}: move head to {}", stage(), other.id.0))?;
        checkpoints().remove(&id.0, true).await.with_context(stage)
    }

    async fn list(&self) -> anyhow::Result<Vec<VmHandle>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = sandboxes()
                .list_with(|l| {
                    let l = l.limit(LIST_PAGE);
                    match &cursor {
                        Some(c) => l.cursor(c),
                        None => l,
                    }
                })
                .await
                .context("sandbox list")?;
            for sh in page.sandboxes {
                let ours = sh
                    .config()
                    .await
                    .is_ok_and(|c| c.local_spec().is_some_and(|s| s.labels.contains_key(LABEL)));
                if ours {
                    out.push(VmHandle {
                        name: sh.name().to_owned(),
                        runtime_id: Some(sh.id().to_string()),
                    });
                }
            }
            match page.next_cursor {
                Some(c) => cursor = Some(c),
                None => return Ok(out),
            }
        }
    }
}
