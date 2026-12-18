//! `theuth-share-edge` (design doc 210): the standalone blind SNI edge. Engines dial it on `theuth/share/1`
//! with a mesh delegation, claim a name and register routes; visitors reach it on TCP 443 and are spliced, by
//! SNI and without decryption, onto a bi-stream of the engine's tunnel behind a PROXY v2 preamble.
//!
//! Depends only on `share-proto`, `platform` and external crates (D14).

pub mod acme;
pub mod admin;
pub mod certs;
pub mod config;
pub mod control;
pub mod dns;
pub mod k8s;
pub mod limits;
pub mod meter;
pub mod ops;
pub mod queue;
pub mod sni;
pub mod state;
pub mod store;

use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr as _;
use std::sync::Arc;

use anyhow::Context as _;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, RelayMap, RelayMode, RelayUrl, SecretKey};
use share_proto::{EndpointAddr, ShareEdgeTicket};
use tokio::task::JoinSet;
use zeroize::Zeroizing;

use crate::config::{Config, Secrets};
use crate::state::Edge;
use crate::store::Store;

/// Load `<data_dir>/iroh.key` or create it (32 random bytes, 0600), as the engine's mesh identity does.
pub fn load_or_create_key(path: &Path) -> anyhow::Result<SecretKey> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            key_from_bytes(path, &bytes)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let secret = SecretKey::generate();
            if let Some(dir) = path.parent() {
                platform::files::private_dir(dir)?;
            }
            let raw = Zeroizing::new(secret.to_bytes());
            platform::files::create_private(path, raw.as_slice())
                .with_context(|| format!("create {}", path.display()))?;
            Ok(secret)
        }
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Read an existing endpoint key file (32 raw bytes); never creates one.
pub fn read_key(path: &Path) -> anyhow::Result<SecretKey> {
    let bytes =
        Zeroizing::new(std::fs::read(path).with_context(|| format!("read {}", path.display()))?);
    key_from_bytes(path, &bytes)
}

fn key_from_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<SecretKey> {
    let bytes = Zeroizing::new(
        <[u8; 32]>::try_from(bytes)
            .map_err(|_| anyhow::anyhow!("{}: expected 32 bytes", path.display()))?,
    );
    Ok(SecretKey::from_bytes(&bytes))
}

/// Load `<data_dir>/iroh.mldsa.key` or create it (32-byte ML-DSA-65 seed, 0600; design 241 §3.2).
pub fn load_or_create_pq_key(path: &Path) -> anyhow::Result<pqsig::SigningKey> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            pq_key_from_bytes(path, &bytes)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let secret = pqsig::SigningKey::generate();
            if let Some(dir) = path.parent() {
                platform::files::private_dir(dir)?;
            }
            let seed = secret.to_seed();
            platform::files::create_private(path, seed.as_slice())
                .with_context(|| format!("create {}", path.display()))?;
            Ok(secret)
        }
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Read an existing ML-DSA-65 seed file (32 raw bytes); never creates one.
pub fn read_pq_key(path: &Path) -> anyhow::Result<pqsig::SigningKey> {
    let bytes =
        Zeroizing::new(std::fs::read(path).with_context(|| format!("read {}", path.display()))?);
    pq_key_from_bytes(path, &bytes)
}

fn read_pq_key_if_exists(path: &Path) -> anyhow::Result<Option<pqsig::SigningKey>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let bytes = Zeroizing::new(bytes);
            Ok(Some(pq_key_from_bytes(path, &bytes)?))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn pq_key_from_bytes(path: &Path, bytes: &[u8]) -> anyhow::Result<pqsig::SigningKey> {
    let seed =
        Zeroizing::new(<[u8; pqsig::SEED_LEN]>::try_from(bytes).map_err(|_| {
            anyhow::anyhow!("{}: expected {} bytes", path.display(), pqsig::SEED_LEN)
        })?);
    Ok(pqsig::SigningKey::from_seed(&seed))
}

/// `keygen --out <path>` (§13 "generate the standby key offline"): a new endpoint secret key file (32 raw bytes,
/// 0600, the `iroh.key` format) plus its sibling ML-DSA-65 seed (`<stem>.mldsa.key`, 0600; design 241 §3.2);
/// refuses an existing file (for either key) and removes `out` if writing the sibling fails. Needs no config.
/// Returns the Ed25519 public key, which goes into the edge's `standby_public` and the release's pinned standby.
pub fn keygen(out: &Path) -> anyhow::Result<share_proto::PublicKey> {
    let pq_path = config::pq_key_path_for(out);
    if pq_path.exists() {
        anyhow::bail!("refusing to overwrite existing {}", pq_path.display());
    }
    let secret = SecretKey::generate();
    let ed_bytes = Zeroizing::new(secret.to_bytes());
    platform::files::create_private(out, ed_bytes.as_slice())
        .with_context(|| format!("create {}", out.display()))?;
    let pq_secret = pqsig::SigningKey::generate();
    let seed = pq_secret.to_seed();
    if let Err(err) = platform::files::create_private(&pq_path, seed.as_slice())
        .with_context(|| format!("create {}", pq_path.display()))
    {
        let _ = std::fs::remove_file(out);
        return Err(err);
    }
    Ok(secret.public())
}

/// The ticket clients paste into `share.edge` (§5.5): the endpoint id, the home relay and `iroh.public_addrs`.
/// An invite is added by `admin invite new`.
pub fn ticket(cfg: &Config, id: share_proto::PublicKey) -> anyhow::Result<ShareEdgeTicket> {
    let mut addr = EndpointAddr::new(id);
    if !cfg.iroh.relay.is_empty() {
        addr = addr.with_relay_url(RelayUrl::from_str(&cfg.iroh.relay).context("iroh.relay")?);
    }
    for a in &cfg.iroh.public_addrs {
        addr = addr.with_ip_addr(*a);
    }
    Ok(ShareEdgeTicket { addr, invite: None })
}

/// The standby ticket (`ticket --standby`): the standby key with the live ticket's relay and addresses, what a
/// release pins beside the live one (§5.5, D15). `standby_public` when set (no file touched); else the
/// on-volume standby key, created when there is none (pre-launch behaviour).
pub fn standby_ticket(cfg: &Config) -> anyhow::Result<ShareEdgeTicket> {
    let standby = match cfg.standby_public {
        Some(p) => p,
        None => {
            let k = load_or_create_key(&cfg.standby_key_path())?;
            let _ = load_or_create_pq_key(&cfg.standby_pq_key_path())?;
            k.public()
        }
    };
    ticket(cfg, standby)
}

/// The standby public key an edge running on `live` announces (`status.standby`), checked at start. With
/// `standby_public`: no secret is created; a standby secret still on the volume is a warning when it matches and
/// an error when it does not. Without: the on-volume standby key (and its ML-DSA-65 sibling), created at first start.
pub fn standby_key(
    cfg: &Config,
    live: &share_proto::PublicKey,
) -> anyhow::Result<share_proto::PublicKey> {
    let path = cfg.standby_key_path();
    let Some(public) = cfg.standby_public else {
        let k = load_or_create_key(&path)?;
        let _ = load_or_create_pq_key(&cfg.standby_pq_key_path())?;
        return Ok(k.public());
    };
    if path.exists() {
        let on_disk = read_key(&path)?.public();
        anyhow::ensure!(
            on_disk == public,
            "{} holds standby key {on_disk}, but standby_public is {public}: remove the file or fix standby_public",
            path.display()
        );
        tracing::warn!(
            path = %path.display(),
            "standby_public is set but the standby secret is on the volume: keep it offline and delete this file"
        );
    }
    if public == *live {
        tracing::warn!(
            "standby_public is the live key (retired onto it?): `keygen` a new standby and set standby_public"
        );
    }
    Ok(public)
}

/// `retire` with the on-volume standby key (pre-launch behaviour, `standby_public` unset; §5.5): sign a
/// [`share_proto::Retire`] of the live key with `<data_dir>/iroh.standby.key`, write `retire.json`, promote it to
/// `iroh.key` (the old key is kept as `iroh.key.retired`) and remove the standby file. The edge must be stopped;
/// the next `run` serves on the former standby key and sends the notice in every `welcome`.
pub fn retire(cfg: &Config, now_ms: u64) -> anyhow::Result<share_proto::Signed> {
    anyhow::ensure!(
        cfg.standby_public.is_none(),
        "standby_public is set: the standby secret is offline; use `retire --standby-key <path>`"
    );
    let standby_path = cfg.standby_key_path();
    anyhow::ensure!(
        standby_path.exists(),
        "no standby key at {}",
        standby_path.display()
    );
    let standby = read_key(&standby_path)?;
    let standby_pq_path = cfg.standby_pq_key_path();
    let standby_pq = read_pq_key_if_exists(&standby_pq_path)?;
    let signed = promote(&cfg.key_path(), &standby, standby_pq.as_ref(), now_ms)?;
    std::fs::remove_file(&standby_path)
        .with_context(|| format!("remove {}", standby_path.display()))?;
    if standby_pq.is_some() {
        let _ = std::fs::remove_file(&standby_pq_path);
    }
    Ok(signed)
}

/// Offline `retire --standby-key <path> [--edge-key <path>]` (§13 launch procedure): sign a
/// [`share_proto::Retire`] of the key in `edge_key` with the operator-held standby secret (and its sibling
/// ML-DSA-65 seed if present beside `standby_key`, emitting a v2 hybrid Retire; design 241 §3.2) and write,
/// beside `edge_key`, what the edge needs at its next start: `retire.json`, the standby secret as the new
/// `edge_key` (0600) and the old key as `<edge_key>.retired`. `expect` (the config's `standby_public`, when
/// known) must be the standby secret's public key. The standby file itself is left where the operator keeps it.
pub fn retire_offline(
    standby_key: &Path,
    edge_key: &Path,
    expect: Option<share_proto::PublicKey>,
    now_ms: u64,
) -> anyhow::Result<share_proto::Signed> {
    let standby = read_key(standby_key)?;
    if let Some(p) = expect {
        anyhow::ensure!(
            standby.public() == p,
            "{} is key {}, but standby_public is {p}",
            standby_key.display(),
            standby.public()
        );
    }
    let standby_pq = read_pq_key_if_exists(&config::pq_key_path_for(standby_key))?;
    promote(edge_key, &standby, standby_pq.as_ref(), now_ms)
}

/// Sign the retire of `edge_key`'s key by `standby` (+ optional `standby_pq`) and promote `standby` to
/// `edge_key`. The new key is written before the old one moves, so a failure never leaves the data dir without
/// a key (which `run` would replace by a fresh random one).
fn promote(
    edge_key: &Path,
    standby: &SecretKey,
    standby_pq: Option<&pqsig::SigningKey>,
    now_ms: u64,
) -> anyhow::Result<share_proto::Signed> {
    let live = read_key(edge_key)?;
    anyhow::ensure!(
        live.public() != standby.public(),
        "the standby key is already the live key"
    );
    let signed = match standby_pq {
        Some(spq) => share_proto::Retire::new_v2(
            standby.public(),
            spq.verifying_key(),
            live.public(),
            now_ms,
        )
        .sign_v2(standby, spq)
        .map_err(|e| anyhow::anyhow!("{e}"))?,
        None => share_proto::Retire::new(standby.public(), live.public(), now_ms)
            .sign(standby)
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    };
    let dir = edge_key
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = edge_key
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("{}: not a file path", edge_key.display()))?
        .to_string_lossy();
    let fresh = dir.join(format!("{name}.new"));
    let _ = std::fs::remove_file(&fresh);
    platform::files::create_private(&fresh, &standby.to_bytes())
        .with_context(|| format!("write {}", fresh.display()))?;
    if let Some(spq) = standby_pq {
        let edge_pq_path = config::pq_key_path_for(edge_key);
        let pq_name = edge_pq_path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("{}: not a file path", edge_pq_path.display()))?
            .to_string_lossy();
        let fresh_pq = dir.join(format!("{pq_name}.new"));
        let _ = std::fs::remove_file(&fresh_pq);
        let seed = spq.to_seed();
        platform::files::create_private(&fresh_pq, seed.as_slice())
            .with_context(|| format!("write {}", fresh_pq.display()))?;
        if edge_pq_path.exists() {
            let retired_pq = dir.join(format!("{pq_name}.retired"));
            std::fs::rename(&edge_pq_path, &retired_pq)
                .with_context(|| format!("move {}", edge_pq_path.display()))?;
        }
        std::fs::rename(&fresh_pq, &edge_pq_path)
            .with_context(|| format!("move {}", fresh_pq.display()))?;
    }
    let retire_json = dir.join("retire.json");
    platform::files::write_private(&retire_json, &serde_json::to_vec(&signed)?)
        .with_context(|| format!("write {}", retire_json.display()))?;
    let retired = dir.join(format!("{name}.retired"));
    std::fs::rename(edge_key, &retired).with_context(|| format!("move {}", edge_key.display()))?;
    std::fs::rename(&fresh, edge_key).with_context(|| format!("move {}", fresh.display()))?;
    Ok(signed)
}

/// The retire notice in `retire.json`, when it verifies as signed by `id` (and matches `pq_vk` when v2).
fn load_retire(
    cfg: &Config,
    id: &share_proto::PublicKey,
    pq_vk: &pqsig::VerifyingKey,
) -> anyhow::Result<Option<share_proto::Signed>> {
    let path = cfg.retire_path();
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let signed: share_proto::Signed = serde_json::from_slice(&bytes).context("retire.json")?;
    match share_proto::Retire::verify(&signed, id) {
        Ok(r) if r.edge_pq.as_ref().is_none_or(|vk| vk == pq_vk) => Ok(Some(signed)),
        Ok(_) => {
            tracing::warn!("retire.json ignored: edge_pq does not match this edge's ML-DSA-65 key");
            Ok(None)
        }
        Err(e) => {
            tracing::warn!("retire.json ignored: {e}");
            Ok(None)
        }
    }
}

/// Drain (§5.3, §5.9): refuse `hello`, send `drain {secs}` to every tunnel and wait until they have left or
/// `secs` passed. Returns the tunnels still attached at the deadline.
pub async fn drain(edge: &Edge, secs: u64) -> usize {
    edge.draining
        .store(true, std::sync::atomic::Ordering::Relaxed);
    for t in edge.tunnels.iter() {
        t.send(share_proto::Event::Drain(share_proto::events::DrainEvent {
            secs,
        }));
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !edge.tunnels.is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    edge.tunnels.len()
}

/// A running edge.
pub struct Running {
    /// Shared state.
    pub edge: Arc<Edge>,
    /// The bound visitor listener's address.
    pub tcp_addr: SocketAddr,
    /// The iroh router (owns the endpoint).
    pub router: Router,
    tasks: JoinSet<()>,
}

impl Running {
    /// The endpoint's dialable address (bound sockets plus relay).
    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.router.endpoint().addr()
    }

    /// Stop accepting, close every tunnel and the store (after [`drain`] on SIGTERM, see [`run`]).
    pub async fn shutdown(mut self) {
        self.tasks.abort_all();
        let _ = self.router.shutdown().await;
        // Today's bytes and the month's egress survive the restart (§9.6).
        let tunnels: Vec<_> = self
            .edge
            .tunnels
            .iter()
            .map(|t| t.value().clone())
            .collect();
        for t in &tunnels {
            self.edge.meter.fold_tunnel(&self.edge, t);
        }
        if let Err(e) = meter::flush(&self.edge, state::now_ms()).await {
            tracing::warn!("meter flush at shutdown: {e:#}");
        }
        self.edge.store.close().await;
    }
}

/// Bind everything and start serving, with the production backends: zone-update's Porkbun client over the
/// DNS credential, the registered ACME account, and the system resolver for `require_caa`.
pub async fn start(cfg: Config, secrets: Secrets) -> anyhow::Result<Running> {
    let Some(cred) = secrets.dns.clone() else {
        anyhow::bail!(
            "no DNS credential: set `dns.credential_file` or THEUTH_SHARE_EDGE_DNS__CREDENTIAL (§8.3)"
        );
    };
    if cfg.dns.provider != "porkbun" {
        anyhow::bail!(
            "dns.provider {}: only `porkbun` is built (§6.4)",
            cfg.dns.provider
        );
    }
    let zone = Arc::new(dns::PorkbunZone::new(cfg.dns_zone(), cred)?);
    let ca = acme::load_cas(&cfg).await?.remove(0);
    let backends = certs::Backends {
        zone,
        ca,
        caa: Arc::new(acme::SystemCaa),
        probe: Arc::new(dns::AuthoritativeTxt::default()),
    };
    start_with(cfg, secrets, backends).await
}

/// `start` with the given certificate backends (tests pass fakes). With `require_caa` the edge refuses to start
/// until `D`'s CAA set names every enabled CA's account and method (§8.2).
pub async fn start_with(
    cfg: Config,
    secrets: Secrets,
    backends: certs::Backends,
) -> anyhow::Result<Running> {
    if cfg.require_caa {
        acme::require_caa(&*backends.caa, &cfg, std::slice::from_ref(&backends.ca)).await?;
    }
    // Before binding anything: a k8s section that cannot run (no feature, no in-cluster config) fails start.
    let k8s = if cfg.k8s.enabled {
        Some(k8s_manager(&cfg).await?)
    } else {
        None
    };
    platform::files::private_dir(&cfg.data_dir)
        .with_context(|| format!("data_dir {}", cfg.data_dir.display()))?;
    let key = load_or_create_key(&cfg.key_path())?;
    let pq_key = load_or_create_pq_key(&cfg.pq_key_path())?;
    let pq_binding = pqsig::IdentityBinding::create(
        key.public().as_bytes(),
        |msg| key.sign(msg).to_bytes(),
        &pq_key,
    );
    // §5.5, §13: `standby_public` (offline standby), or the on-volume standby key created once beside the live one.
    let standby = standby_key(&cfg, &key.public())?;
    let retire = load_retire(&cfg, &key.public(), &pq_key.verifying_key())?;
    let store = Store::open(&cfg.db_path(), cfg.db_journal).await?;
    let relay_mode = if cfg.iroh.relay.is_empty() {
        RelayMode::Disabled
    } else {
        RelayMode::Custom(RelayMap::from(
            RelayUrl::from_str(&cfg.iroh.relay).context("iroh.relay")?,
        ))
    };
    // §5.5: no pkarr publication; the tickets carry the relay URL and public addresses.
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(share_proto::ALPNS.iter().map(|a| a.to_vec()).collect())
        .relay_mode(relay_mode)
        .bind_addr(cfg.iroh.listen)?
        .bind()
        .await
        .context("bind iroh endpoint")?;
    let id = endpoint.id();
    let listener = tokio::net::TcpListener::bind(cfg.listen)
        .await
        .with_context(|| format!("listen {}", cfg.listen))?;
    let tcp_addr = listener.local_addr()?;
    let admin_socket = cfg.admin_socket();
    let health = cfg.admin.http.clone();
    let edge = Arc::new(Edge::new(cfg, secrets, store.clone(), id)?);
    meter::Meter::load(&edge, state::now_ms()).await?;
    // FIX4-EDGE #18: `admin pause` survives a restart.
    if edge.store.paused().await? {
        tracing::warn!("starting paused (admin pause); `admin resume` re-opens");
        edge.paused
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = edge
        .certs
        .set(certs::Certs::new(&backends, store, &edge.cfg));
    let _ = edge.standby.set(standby);
    let _ = edge.pq_binding.set(pq_binding);
    if let Some(r) = retire {
        let _ = edge.retire.set(r);
    }
    let mut rb = Router::builder(endpoint);
    for alpn in share_proto::ALPNS {
        rb = rb.accept(*alpn, control::ShareProtocol { edge: edge.clone() });
    }
    let router = rb.spawn();
    let mut tasks = JoinSet::new();
    tasks.spawn(sni::serve(edge.clone(), listener));
    tasks.spawn(certs::run(edge.clone()));
    tasks.spawn(meter::run(edge.clone()));
    tasks.spawn(ops::run_brake(edge.clone()));
    tasks.spawn(state::ConnLog::run(edge.clone()));
    tasks.spawn(state::sweep_limiters(edge.clone()));
    if edge.cfg.require_caa {
        tasks.spawn(caa_daily(edge.clone()));
    }
    if let Some(k) = k8s {
        let _ = edge.k8s.set(k.clone());
        tasks.spawn(k8s::run(edge.clone(), k));
    }
    let admin = admin::bind(&admin_socket)?;
    tasks.spawn(admin::serve(edge.clone(), admin, admin_socket));
    if !health.is_empty() {
        let l = tokio::net::TcpListener::bind(&health)
            .await
            .with_context(|| format!("admin.http {health}"))?;
        tasks.spawn(serve_health(edge.clone(), l));
    }
    tracing::info!(%id, %tcp_addr, domain = %edge.cfg.domain, "theuth-share-edge running");
    Ok(Running {
        edge,
        tcp_addr,
        router,
        tasks,
    })
}

/// §8.2: the CAA set re-checked every 24 h; a failure flips admission to `closed` (logged as an error).
async fn caa_daily(edge: Arc<Edge>) {
    let mut every = tokio::time::interval(std::time::Duration::from_secs(86_400));
    every.tick().await;
    loop {
        every.tick().await;
        match admin::caa_check(&edge, state::now_ms()).await {
            Ok(r) if !r.ok => tracing::error!(missing = ?r.missing, "daily CAA check failed"),
            Ok(_) => {}
            Err(e) => tracing::warn!("daily CAA check: {e:#}"),
        }
    }
}

/// `/healthz` and `/metrics` (appendix §8.4, §9.5 monitoring; [`ops::render`]).
async fn serve_health(edge: Arc<Edge>, listener: tokio::net::TcpListener) {
    use axum::routing::get;
    let metrics = move || {
        let e = edge.clone();
        async move { ops::render(&e, state::now_ms()).await }
    };
    let app = axum::Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/metrics", get(metrics));
    if let Err(e) = axum::serve(listener, app).await {
        tracing::warn!("admin.http: {e}");
    }
}

/// The per-name object manager over the in-cluster client (`Config::infer`); the namespace is `k8s.namespace`
/// or the inferred one (in a pod: its service-account namespace file).
#[cfg(feature = "k8s")]
async fn k8s_manager(cfg: &Config) -> anyhow::Result<Arc<k8s::K8s>> {
    let (client, inferred) = k8s::client::KubeClient::infer(&cfg.k8s.field_manager).await?;
    let ns = if cfg.k8s.namespace.is_empty() {
        inferred
    } else {
        cfg.k8s.namespace.clone()
    };
    Ok(Arc::new(k8s::K8s::new(
        cfg.k8s.clone(),
        &cfg.domain,
        &ns,
        Arc::new(client),
    )))
}

#[cfg(not(feature = "k8s"))]
async fn k8s_manager(_: &Config) -> anyhow::Result<Arc<k8s::K8s>> {
    anyhow::bail!("`k8s.enabled: true` needs a build with the cargo feature `k8s`")
}

/// `run`: start, wait for the stop signal (SIGTERM/SIGINT), drain, shut down. `config_path` is what
/// `admin reload` re-reads.
pub async fn run(
    cfg: Config,
    secrets: Secrets,
    config_path: std::path::PathBuf,
) -> anyhow::Result<()> {
    let running = start(cfg, secrets).await?;
    let _ = running.edge.config_path.set(config_path);
    platform::process::stop_signal().await?;
    let left = drain(&running.edge, running.edge.cfg.drain_secs).await;
    tracing::info!(left, "drained");
    running.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod keygen_tests {
    use super::*;

    #[test]
    fn keygen_refuses_existing_mldsa_sibling_and_leaves_no_orphan_out() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("iroh.standby.key");
        let pq = config::pq_key_path_for(&out);

        // Pre-create sibling *.mldsa.key; keygen must fail and must NOT leave `out` behind.
        std::fs::write(&pq, [0x11u8; pqsig::SEED_LEN]).unwrap();
        let err = keygen(&out).unwrap_err();
        assert!(
            err.to_string().contains("refusing to overwrite"),
            "unexpected error: {err:#}"
        );
        assert!(!out.exists(), "out must not be created when sibling exists");
        assert_eq!(std::fs::read(&pq).unwrap(), vec![0x11u8; pqsig::SEED_LEN]);

        // Clean directory: keygen creates both files, second call refuses.
        std::fs::remove_file(&pq).unwrap();
        let pub_ed = keygen(&out).unwrap();
        assert_eq!(read_key(&out).unwrap().public(), pub_ed);
        assert!(read_pq_key(&pq).is_ok());
        assert!(keygen(&out).is_err());
    }
}
