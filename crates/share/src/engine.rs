//! The hosting engine's share service (210 §5.1, §5.9, §7.4, §7.6): publish, stop, Stop all,
//! the routing table and certificates, and the [`Attachment`] side of the edge state machine.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use parking_lot::Mutex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use share_proto::{
    ErrorCode, Event, Hello, Info, KillReason, NameInfo, NameKind, NameState, Welcome, names,
};
use tokio::sync::watch;

use crate::config::{EdgeChoice, NO_SHARING_EDGE, ShareConfig};
use crate::edge::{
    Attachment, Control, CsrAnswer, DelegationSource, EdgeDialer, EdgeError, Stream,
};
use crate::gate::{self, Gate, Operator};
use crate::keys::{self, NameKeyStore};
use crate::model::{
    Access, ApprovedBy, CreatedBy, EdgeState, EdgeTerms, Share, ShareChanged, ShareState,
    ShareStatus, Source, StoppedBy,
};
use crate::proxy::Proxy;
use crate::routes::{Lookup, Mount, Table};
use crate::sources::{self, DirPin, OwnPorts, PortGuard, ProcessCheck};
use crate::store::Store;
use crate::tools::Plan;
use crate::visitor::{self, Certs};

/// "Public sharing is off" (§7.1).
pub const SWITCH_OFF: &str = "Public sharing is off in Settings › Sharing";
/// A previewed publish whose shown name was claimed by someone else before the owner's
/// `Allow` landed (FIX6 N3).
pub const NAME_TAKEN_MEANWHILE: &str = "the name shown was taken meanwhile; publish again";
/// How long a publish waits for the edge.
pub const ATTACH_WAIT: Duration = Duration::from_secs(30);
/// How long a publish waits for the certificate step (vault key, CSR) before answering
/// `pending`; the step goes on in the background and the share goes live via `share.changed`
/// (E2E1 finding 9: a fresh name key settles for `REKEY_SETTLE_SECS`).
pub const PUBLISH_CERT_WAIT: Duration = Duration::from_millis(1500);
/// How long Stop all waits to attach before handing the edge stop to the lease holder.
pub const STOP_ALL_ATTACH_WAIT: Duration = Duration::from_secs(10);
/// How long a `POST /v1/names/status` answer serves `share_names_list` while detached.
pub const NAMES_STATUS_FRESH_MS: u64 = 30_000;
/// How long `share_names_list` waits for a `POST /v1/names/status` answer while detached.
pub const NAMES_STATUS_WAIT: Duration = Duration::from_secs(5);
/// The approval cards Stop all and the switch turned off withdraw.
const PUBLISH_TOOL: &str = "share_publish";
/// `approved_by.surface` of an act the owner pressed in their own client ([`Consent::of_press`]).
pub const PRESS: &str = "press";

/// Who asked for a publish.
#[derive(Clone, Debug)]
pub enum CallOrigin {
    /// A tool call.
    Call {
        /// Session.
        session: String,
        /// Call id.
        call_id: String,
    },
    /// Settings or the card.
    Settings,
}

/// Proof that the owner, in person, approved an act (§7.2): the only way to publish, switch
/// sharing on, change the edge, accept terms, reserve or transfer a name. Built from the tool
/// registry's scope ([`Consent::of_call`]), by raising the human-only row ([`Consent::ask`]), or
/// from the owner's own press in a UI ([`Consent::of_press`], TERMS-FIRST); an empty or
/// non-owner row is refused, so the ask cannot be skipped by an agent.
#[derive(Clone, Debug)]
pub struct Consent(ApprovedBy, u64);

impl Consent {
    fn from_approved(a: ::tools::Approved, asked_ms: Option<u64>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !a.id.0.is_nil() && a.surface == "owner",
            "this needs the owner's own approval"
        );
        // The row's id is a v7 UUID minted when the card was raised: its timestamp is when the
        // owner was asked, for a row the registry raised before the tool body ran.
        let asked_ms = asked_ms.unwrap_or_else(|| {
            a.id.0.get_timestamp().map_or(0, |t| {
                let (s, n) = t.to_unix();
                s * 1000 + u64::from(n) / 1_000_000
            })
        });
        Ok(Self(
            ApprovedBy {
                approval_id: a.id.0.to_string(),
                surface: a.surface.to_owned(),
            },
            asked_ms,
        ))
    }

    /// The human-only row the running tool call passed; `None` outside a gated body.
    pub fn of_call() -> Option<Self> {
        ::tools::approved().and_then(|a| Self::from_approved(a, None).ok())
    }

    /// Raise a human-only row for `what` (an RPC acting for the owner) and wait for `Allow`.
    pub async fn ask(what: &str, args: serde_json::Value) -> anyhow::Result<Self> {
        let asked_ms = platform::time::now_ms();
        let a = ::tools::ask_human_only(::tools::approval::RequestApproval {
            session: runtime::SessionId(uuid::Uuid::nil()),
            tool: what.to_owned(),
            args,
            risk: ::tools::Risk::Destructive,
            call_id: None,
            always_ask: None,
            secret_reads: Vec::new(),
            root_session: None,
        })
        .await?;
        Self::from_approved(a, Some(asked_ms))
    }

    /// The owner pressed the button in their own client (TERMS-FIRST): the call's
    /// connection is a human press in the sense of 171 §12.1 invariant 1 (as
    /// `cells_guard::press`) — an authenticated peer that is neither a share-link guest nor the
    /// internal peer. The internal peer is the MCP owner console, the ACP agent half, the TUI and
    /// every family-forwarded call, so an agent never gets here; those callers [`Consent::ask`].
    /// What remains is the owner's desktop/app socket (bearer token) or a paired device (Noise):
    /// the same set that can resolve a human-only row (`Approval`'s `Resolve`, the 210 §7.2
    /// token residual), so skipping the card for them grants nothing the card withheld.
    pub fn of_press(ext: &jsonrpsee::Extensions) -> Option<Self> {
        let p = ext.get::<rpc_core::RpcPeer>()?;
        if p.guest().is_some() || p.is_internal() || p.is_closed() {
            return None;
        }
        Some(Self(
            ApprovedBy {
                approval_id: uuid::Uuid::now_v7().to_string(),
                surface: PRESS.to_owned(),
            },
            platform::time::now_ms(),
        ))
    }

    /// `Self::of_press`, else raise the human-only row for `what`.
    pub async fn press_or_ask(
        ext: &jsonrpsee::Extensions,
        what: &str,
        args: serde_json::Value,
    ) -> anyhow::Result<Self> {
        match Self::of_press(ext) {
            Some(c) => Ok(c),
            None => Self::ask(what, args).await,
        }
    }

    /// The row, for `approved_by`.
    pub fn approved_by(&self) -> &ApprovedBy {
        &self.0
    }

    /// When the owner was asked, Unix ms: a Stop all at or after it voids the approval (§7.4).
    pub fn asked_ms(&self) -> u64 {
        self.1
    }

    #[cfg(test)]
    pub(crate) fn test() -> Self {
        Self::from_approved(
            ::tools::Approved {
                id: ::tools::ApprovalId(uuid::Uuid::now_v7()),
                surface: "owner",
            },
            None,
        )
        .unwrap()
    }

    #[cfg(test)]
    pub(crate) fn test_asked_at(asked_ms: u64) -> Self {
        let mut c = Self::test();
        c.1 = asked_ms;
        c
    }
}

/// The outcome of Stop all: local shares stopped, and whether the edge confirmed the mesh-wide
/// stop (`edge_pending` = not yet; it is sent again at the next attach).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopAllOutcome {
    /// Local shares stopped.
    pub stopped: usize,
    /// Why the edge has not confirmed the stop yet.
    pub edge_pending: Option<String>,
}

/// The `<name>.D` a share's host is under (`app.sky.D` → `sky.D`).
pub fn name_host_of(host: &str, domain: &str) -> String {
    let rest = host
        .strip_suffix(domain)
        .unwrap_or(host)
        .trim_end_matches('.');
    let name = rest.rsplit('.').next().unwrap_or(rest);
    names::host(name, None, domain)
}

/// A publish result; `password` only for `access: password`, for the owner's surfaces.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Published {
    /// The record.
    pub share: Share,
    /// The generated password.
    pub password: Option<String>,
    /// While `share.state` is `pending`: where the certificate stands, as far as known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingCert>,
}

/// A pending share's certificate: the edge's queue position and estimate when it answered in
/// time, both `None` while the certificate step still runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PendingCert {
    /// Position in the edge's certificate queue.
    pub queue_pos: Option<u32>,
    /// Estimated seconds to a certificate.
    pub eta_s: Option<u64>,
}

/// A publish's name and exact URL, computed before the owner is asked (§7.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishPreview {
    /// The `<name>` of `<label>.<name>.D`.
    pub name: String,
    /// The exact URL the share will have.
    pub url: String,
    /// The name was drawn locally and is not claimed yet: [`Engine::publish_previewed`] claims
    /// it after the owner's `Allow` (and fails if it was taken meanwhile).
    pub drawn: bool,
}

/// A random name a publish claimed at the edge: released (on its own task) when dropped before
/// [`Claim::keep`], i.e. when the publish fails or its caller goes away before the row is stored.
struct Claim {
    engine: std::sync::Weak<Engine>,
    name: Option<String>,
}

impl Claim {
    /// The share row is stored: the name stays claimed.
    fn keep(mut self) {
        self.name = None;
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let Some(name) = self.name.take() else { return };
        let (Some(me), Ok(rt)) = (self.engine.upgrade(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        rt.spawn(async move { me.release_unused(&name).await });
    }
}

/// Where [`Engine::ensure_cert`] left a name.
enum CertStep {
    Installed,
    Pending(PendingCert),
}

/// Internal publish specification: lets normal shares carry a finite `Expiry` while permanent
/// receiver shares carry `expiry_ms: None` without exposing a "never" expiry to `share_publish`.
struct PublishSpec {
    source: Source,
    label: Option<String>,
    name: Option<String>,
    path: String,
    expiry_ms: Option<u64>,
    access: Access,
    interstitial: bool,
    created_by: CreatedBy,
    require_held_name: bool,
    bypass_max_live: bool,
}

/// Seams other crates implement (see the as-built doc).
pub struct Hooks {
    /// `mesh`'s `Net::dial_alpn`.
    pub dialer: Option<Arc<dyn EdgeDialer>>,
    /// The delegation signer (M1: [`crate::edge::SelfHolder`]).
    pub delegation: Option<Arc<dyn DelegationSource>>,
    /// Name keys in the vault.
    pub name_keys: Option<Arc<dyn NameKeyStore>>,
    /// Own-listener registry.
    pub own_ports: Arc<dyn OwnPorts>,
    /// Process-tree check.
    pub process: Arc<dyn ProcessCheck>,
}

struct Link {
    control: Control,
    info: Info,
    welcome: Welcome,
}

/// The service.
pub struct Engine {
    me: std::sync::Weak<Self>,
    /// Config defaults.
    pub cfg: ShareConfig,
    /// `share.sqlite`.
    pub store: Store,
    data_dir: PathBuf,
    engine_id: String,
    pub(crate) table: Arc<Table>,
    certs: Arc<Certs>,
    gate: Arc<Gate>,
    ports: PortGuard,
    proxy: Arc<Proxy>,
    tls: tokio_rustls::TlsAcceptor,
    hooks: Hooks,
    rt: Option<runtime::Runtime>,
    need: watch::Sender<bool>,
    terms: watch::Sender<Option<String>>,
    link: Mutex<Option<Arc<Link>>>,
    attached: watch::Sender<bool>,
    /// Publishes admitted but not yet stored; read with the store under `admit` (m6).
    reserved: AtomicU32,
    admit: tokio::sync::Mutex<()>,
    /// Serializes `receiver::ensure` on this engine so concurrent calls stay idempotent.
    pub(crate) receiver_lock: tokio::sync::Mutex<()>,
    /// Serializes `mcp::enable` / `mcp::disable` so at most one MCP share exists per engine.
    pub(crate) mcp_lock: tokio::sync::Mutex<()>,
    /// Serializes `chat::ensure` / `chat::release` so at most one chat mount exists per engine.
    pub(crate) chat_lock: tokio::sync::Mutex<()>,
    /// `<name>.D` → the welcome's `(not_after, spki)` of the installed chain (B2).
    installed: Mutex<HashMap<String, NameInfo>>,
    /// Generated passwords of this run, for the owner's `share_password` (M9); never logged.
    passwords: Mutex<HashMap<String, String>>,
    /// Shares left unmounted for want of a local approval or with the switch off (FIX4 #1).
    unmounted: Mutex<std::collections::BTreeSet<String>>,
    /// Random names allocated at the edge in this run, before a welcome lists them (§7.3).
    fresh: Mutex<std::collections::BTreeSet<String>>,
    /// The edge state machine runs (set by `start` / `set_edge`): Stop all may wait for it to attach.
    client: std::sync::atomic::AtomicBool,
    /// The running `edge::Client` task; serialized across `start` and `set_edge` so an edge switch
    /// aborts the old client cleanly before respawning.
    edge_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The last `POST /v1/names/status` answer: `(at_ms, edge id, domain, names)`.
    names_status: Mutex<Option<NamesStatus>>,
}

/// A cached `POST /v1/names/status` answer: `(at_ms, edge id, domain, names)`.
type NamesStatus = (u64, String, String, Vec<NameInfo>);

/// Six random bytes (names, labels).
pub fn random_bytes() -> [u8; names::RANDOM_LEN] {
    let b = uuid::Uuid::new_v4().into_bytes();
    [b[0], b[1], b[2], b[3], b[4], b[5] ^ b[9]]
}

impl Engine {
    /// Build the service; nothing dials until a need (§5.2).
    pub fn new(
        cfg: ShareConfig,
        store: Store,
        data_dir: PathBuf,
        engine_id: String,
        hooks: Hooks,
        rt: Option<runtime::Runtime>,
    ) -> anyhow::Result<Arc<Self>> {
        let key = gate::load_key(&data_dir.join("share").join("cookie.key"))?;
        let table = Arc::new(Table::default());
        let certs = Arc::new(Certs::default());
        let gate = Arc::new(Gate::new(key));
        let ports = PortGuard {
            own: hooks.own_ports.clone(),
            process: hooks.process.clone(),
        };
        let proxy = Arc::new(Proxy {
            table: table.clone(),
            ports: ports.clone(),
            gate: gate.clone(),
        });
        let tls = visitor::acceptor(certs.clone())?;
        Ok(Arc::new_cyclic(|me| Self {
            me: me.clone(),
            cfg,
            store,
            data_dir,
            engine_id,
            table,
            certs,
            gate,
            ports,
            proxy,
            tls,
            hooks,
            rt,
            need: watch::channel(false).0,
            terms: watch::channel(None).0,
            link: Mutex::new(None),
            attached: watch::channel(false).0,
            reserved: AtomicU32::new(0),
            admit: tokio::sync::Mutex::new(()),
            receiver_lock: tokio::sync::Mutex::new(()),
            mcp_lock: tokio::sync::Mutex::new(()),
            chat_lock: tokio::sync::Mutex::new(()),
            installed: Mutex::new(HashMap::new()),
            passwords: Mutex::new(HashMap::new()),
            unmounted: Mutex::new(std::collections::BTreeSet::new()),
            fresh: Mutex::new(std::collections::BTreeSet::new()),
            client: std::sync::atomic::AtomicBool::new(false),
            edge_task: tokio::sync::Mutex::new(None),
            names_status: Mutex::new(None),
        }))
    }

    /// Start the edge state machine for the configured edge (one per edge, §5.9) and the expiry
    /// ticker. Without a dialer, a delegation source or a ticket to dial (edge `none`, or the
    /// default while its tickets are placeholders) no client runs and publishing says so.
    pub async fn start(self: &Arc<Self>) -> anyhow::Result<()> {
        self.migrate_legacy_receivers().await;
        self.stop_at_start().await;
        self.restore().await;
        let choice = self.store.edge().await?;
        self.restart_edge(&choice, false).await?;
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tick.tick().await;
                let Some(me) = me.upgrade() else { return };
                me.expire().await;
            }
        });
        Ok(())
    }

    /// Abort any running `edge::Client` task, clear cached edge connection state (`link`,
    /// `attached`, `names_status`, `fresh`), refresh `terms`/`need`, and spawn a fresh
    /// `edge::Client` for `choice` when dialer, delegation, and at least one ticket exist.
    /// When `broadcast_reset` is true, publishes a fresh `share.status@1` (`Idle`, no domain)
    /// before spawning so connected UIs immediately drop the previous edge's domain and status.
    async fn restart_edge(&self, choice: &EdgeChoice, broadcast_reset: bool) -> anyhow::Result<()> {
        let mut slot = self.edge_task.lock().await;
        if let Some(old) = slot.take() {
            old.abort();
            let _ = old.await;
        }
        if let Some(old_link) = self.link.lock().take() {
            old_link.control.close();
        }
        self.attached.send_replace(false);
        self.client.store(false, Ordering::SeqCst);
        *self.names_status.lock() = None;
        self.fresh.lock().clear();

        let tickets = choice.tickets();
        let next_edge_id = tickets.first().map(|t| t.edge_id().to_string());
        let rev = match &next_edge_id {
            Some(id) => self.store.terms_rev(id).await?,
            None => None,
        };
        self.terms.send_replace(rev);
        self.refresh_need().await;

        if broadcast_reset && let Some(rt) = &self.rt {
            rt.publish(ShareStatus {
                edge: next_edge_id.unwrap_or_default(),
                domain: None,
                state: EdgeState::Idle,
                clock_off_ms: None,
            })
            .await;
        }

        if let (Some(dialer), Some(delegation), Some(me)) = (
            &self.hooks.dialer,
            &self.hooks.delegation,
            self.me.upgrade(),
        ) && !tickets.is_empty()
        {
            let client = crate::edge::Client {
                dialer: dialer.clone(),
                delegation: delegation.clone(),
                tickets,
                terms_rev: self.terms.subscribe(),
                attachment: me,
                timing: Default::default(),
            };
            *slot = Some(tokio::spawn(client.run(self.need.subscribe())));
            self.client.store(true, Ordering::SeqCst);
        } else if tickets.is_empty() {
            tracing::info!("share: {NO_SHARING_EDGE}");
        }
        Ok(())
    }

    pub(crate) async fn emit(&self, share: &Share) {
        if let Some(rt) = &self.rt {
            rt.publish(ShareChanged {
                share: share.clone(),
            })
            .await;
        }
    }

    pub(crate) async fn mine(&self) -> anyhow::Result<Vec<Share>> {
        Ok(self
            .store
            .list(platform::time::now_ms())
            .await?
            .into_iter()
            .filter(|s| s.engine == self.engine_id && s.state != ShareState::Stopped)
            .collect())
    }

    pub(crate) async fn refresh_need(&self) {
        let busy = self.mine().await.map(|v| !v.is_empty()).unwrap_or(false);
        self.need
            .send_if_modified(|n| std::mem::replace(n, busy) != busy);
    }

    /// One `POST /v1/names/status` at the configured edge (§5.2): the mesh's names as the edge
    /// sees them, without attaching and without setting `need`; the answer is cached.
    pub async fn names_status(&self) -> anyhow::Result<(String, String, Vec<NameInfo>)> {
        let (Some(dialer), Some(delegation)) = (&self.hooks.dialer, &self.hooks.delegation) else {
            anyhow::bail!("{NO_SHARING_EDGE}");
        };
        let Some(ticket) = self.store.edge().await?.tickets().into_iter().next() else {
            anyhow::bail!("{NO_SHARING_EDGE}");
        };
        let (info, status) =
            crate::edge::names_status(dialer.as_ref(), delegation.as_ref(), &ticket).await?;
        let seen = (info.edge_id.to_string(), info.domain, status.names);
        *self.names_status.lock() = Some((
            platform::time::now_ms(),
            seen.0.clone(),
            seen.1.clone(),
            seen.2.clone(),
        ));
        Ok(seen)
    }

    /// The names' edge view while detached, for `share_names_list`: a status answer under
    /// [`NAMES_STATUS_FRESH_MS`] old, else [`Self::names_status`] within [`NAMES_STATUS_WAIT`].
    /// `None` with the switch off or on any failure (an older edge's `404` included): the states
    /// stay unknown.
    pub(crate) async fn detached_names(&self) -> Option<(String, String, Vec<NameInfo>)> {
        if !self.store.enabled().await.unwrap_or(false) {
            return None;
        }
        let cached = self.names_status.lock().clone();
        if let Some((at, edge, domain, names)) = cached
            && platform::time::now_ms().saturating_sub(at) < NAMES_STATUS_FRESH_MS
        {
            return Some((edge, domain, names));
        }
        match tokio::time::timeout(NAMES_STATUS_WAIT, self.names_status()).await {
            Ok(Ok(seen)) => Some(seen),
            Ok(Err(e)) => {
                tracing::debug!("share: names status: {e:#}");
                None
            }
            Err(_) => {
                tracing::debug!("share: names status: no answer within {NAMES_STATUS_WAIT:?}");
                None
            }
        }
    }

    /// The current link, dropping it first when its connection is gone (the edge closes the
    /// tunnel on `stop_all`, E2E1 finding 4): a control call never goes out on a dead connection.
    fn live_link(&self) -> Option<Arc<Link>> {
        let mut link = self.link.lock();
        if link.as_ref().is_some_and(|l| l.control.is_closed()) {
            *link = None;
            self.attached.send_replace(false);
        }
        link.clone()
    }

    /// Forget `stale` (if it is still the current link) and close its connection, so the state
    /// machine sees its events end and dials again.
    fn drop_link(&self, stale: &Arc<Link>) {
        let mut link = self.link.lock();
        if link.as_ref().is_some_and(|l| Arc::ptr_eq(l, stale)) {
            *link = None;
            self.attached.send_replace(false);
        }
        drop(link);
        stale.control.close();
    }

    async fn wait_attached(&self) -> anyhow::Result<Arc<Link>> {
        self.need.send_replace(true);
        if let Some(l) = self.live_link() {
            return Ok(l);
        }
        let mut rx = self.attached.subscribe();
        let _ = tokio::time::timeout(ATTACH_WAIT, rx.wait_for(|a| *a)).await;
        self.live_link()
            .ok_or_else(|| anyhow::anyhow!("Can't reach the sharing edge; see Settings › Sharing"))
    }

    /// One control call on the attached edge; a transport failure (the connection died under
    /// it) drops the link, waits for the redial and tries once more. For idempotent calls.
    pub(crate) async fn with_control<T, F, Fut>(&self, call: F) -> anyhow::Result<T>
    where
        F: Fn(Control, Info) -> Fut,
        Fut: Future<Output = Result<T, EdgeError>>,
    {
        let link = self.wait_attached().await?;
        match call(link.control.clone(), link.info.clone()).await {
            Err(EdgeError::Transport(e)) => {
                tracing::info!("share: edge connection failed ({e:#}); redialing once");
                self.drop_link(&link);
                let link = self.wait_attached().await?;
                Ok(call(link.control.clone(), link.info.clone()).await?)
            }
            r => Ok(r?),
        }
    }

    pub(crate) async fn push_routes(&self) {
        let control = self.link.lock().as_ref().map(|l| l.control.clone());
        let Some(c) = control else { return };
        if let Err(e) = c.put_routes_at(self.routes_put().await).await {
            tracing::warn!("share: PUT /v1/routes: {e}");
        }
    }

    /// This engine's routes with each host's `published_ms`: the earliest `live_ms` of a live
    /// temporary share under it, so the edge's `stopped_all` check judges every temporary host by
    /// its own publish while permanent webhook receivers (`Source::Receiver`) survive Stop all.
    async fn routes_put(&self) -> share_proto::RoutesPut {
        let hosts = self.table.hosts();
        let mut published_ms = std::collections::BTreeMap::new();
        if let Ok(mine) = self.mine().await {
            for s in mine {
                if s.source != Source::Receiver
                    && let Some(live) = s.live_ms
                    && hosts.contains(&s.host)
                {
                    let e = published_ms.entry(s.host.clone()).or_insert(live);
                    *e = (*e).min(live);
                }
            }
        }
        share_proto::RoutesPut {
            hosts,
            published_ms,
        }
    }

    /// Restore this engine's shares from the store into the route table and the password gate
    /// (M9): at start and at every `welcome`. A password share whose hash is gone can never be
    /// opened and is stopped; an expired one stops as `expiry`; one without this engine's own
    /// approval record (FIX4 #1) or while the switch is off is left unmounted.
    async fn restore(&self) {
        let Ok(mine) = self.mine().await else { return };
        let now = platform::time::now_ms();
        for s in mine
            .into_iter()
            .filter(|s| matches!(s.state, ShareState::Live | ShareState::Offline))
        {
            if s.expires_ms.is_some_and(|e| e <= now) {
                let _ = self.stop(&s.id, StoppedBy::Expiry).await;
                continue;
            }
            if !self.may_mount(&s).await {
                continue;
            }
            if s.access == Access::Password {
                match self.store.secret(&s.id).await {
                    Ok(Some(phc)) => self.gate.set_password(&s.id, Some(phc)),
                    Ok(None) => {
                        tracing::warn!("share: {} lost its password hash; stopping it", s.id);
                        let _ = self.stop(&s.id, StoppedBy::User).await;
                        continue;
                    }
                    Err(e) => {
                        tracing::warn!("share: password of {}: {e:#}", s.id);
                        continue;
                    }
                }
            }
            if let Some(m) = self.mount(&s).await {
                self.table.insert(m);
            }
        }
    }

    /// Migrate any legacy `hooks.<name>.<domain>/e` receiver share in `share.sqlite` to
    /// `events.<name>.<domain>/` on start, rather than leaving a stale `hooks.` share live.
    /// When the receiver has been explicitly turned off, legacy shares are still stopped without
    /// creating a replacement.
    async fn migrate_legacy_receivers(&self) {
        let Ok(mine) = self.mine().await else { return };
        let legacy: Vec<Share> = mine
            .iter()
            .filter(|s| {
                s.source == Source::Receiver
                    && (s.path == "/e"
                        || names::parse_host(&s.host, &s.domain)
                            .ok()
                            .and_then(|p| p.label)
                            .as_deref()
                            == Some("hooks"))
            })
            .cloned()
            .collect();
        if legacy.is_empty() {
            return;
        }
        let receiver_disabled = self.store.receiver_disabled().await.unwrap_or(false);
        let now = platform::time::now_ms();
        for old in legacy {
            let approved = self.store.locally_approved(&old).await.unwrap_or(false);
            let _ = self.stop(&old.id, StoppedBy::User).await;
            if receiver_disabled || !approved {
                continue;
            }
            let Ok(parts) = names::parse_host(&old.host, &old.domain) else {
                continue;
            };
            let new_host = names::host(
                &parts.name,
                Some(crate::receiver::RECEIVER_LABEL),
                &old.domain,
            );
            let new_url = names::share_url(&new_host, "/");
            let already = self
                .mine()
                .await
                .unwrap_or_default()
                .into_iter()
                .any(|s| s.source == Source::Receiver && s.host == new_host && s.path == "/");
            if already {
                continue;
            }
            let migrated = Share {
                id: uuid::Uuid::now_v7().to_string(),
                host: new_host,
                path: "/".into(),
                url: new_url,
                created_ms: now,
                stopped_ms: None,
                stopped_by: None,
                ..old
            };
            if migrated.state == ShareState::Pending {
                let _ = self.store.put_request(&migrated.id, None).await;
            }
            if let Err(e) = self.store.put_approval(&migrated, now).await {
                tracing::warn!("share: migrate receiver approval {}: {e:#}", migrated.id);
                continue;
            }
            if let Err(e) = self.store.put(&migrated).await {
                tracing::warn!("share: migrate receiver {}: {e:#}", migrated.id);
                let _ = self.store.delete_approval(&migrated.id).await;
                let _ = self.store.delete_request(&migrated.id).await;
                continue;
            }
            self.emit(&migrated).await;
            tracing::info!(
                "share: migrated legacy webhook receiver to {}",
                migrated.url
            );
        }
    }

    /// §7.4: "Quitting the engine stops its shares; only reserved-name shares started from
    /// Settings without expiry resume on restart." Run once at start, before [`Self::restore`]:
    /// every share of this engine not stopped is stopped unless it is a permanent webhook receiver
    /// (design 231) or was created from Settings under a reserved name the mesh still holds. The
    /// chat mount (design 251) resumes for now and stays only while a chat share is live
    /// ([`crate::chat::resume_check`]).
    async fn stop_at_start(&self) {
        let Ok(mine) = self.mine().await else { return };
        let reserved: Vec<String> = match self.store.names().await {
            Ok(n) => n
                .into_iter()
                .filter(|n| n.kind == "reserved" && n.released_ms.is_none())
                .map(|n| names::host(&n.name, None, &n.domain))
                .collect(),
            Err(e) => {
                tracing::warn!("share: names at start: {e:#}");
                Vec::new()
            }
        };
        let receiver_disabled = self.store.receiver_disabled().await.unwrap_or(false);
        for s in mine {
            if s.source == Source::Chat {
                if let Some(me) = self.me.upgrade() {
                    tokio::spawn(async move {
                        crate::chat::resume_check(
                            &me,
                            &s.id,
                            crate::chat::RESUME_WAIT,
                            crate::chat::handler,
                        )
                        .await;
                    });
                }
                continue;
            }
            let resumes = s.source != Source::Mcp
                && ((s.source == Source::Receiver && !receiver_disabled)
                    || (matches!(s.created_by, CreatedBy::Settings(_))
                        && reserved.contains(&name_host_of(&s.host, &s.domain))));
            if !resumes {
                tracing::info!("share: {} stopped with the engine's last run (§7.4)", s.id);
                let _ = self.stop(&s.id, StoppedBy::User).await;
            }
        }
    }

    /// A share of this engine may be mounted (FIX4 #1): the switch is on, this engine's own
    /// consent path recorded exactly this share, and (for webhook receivers) the receiver has not
    /// been explicitly turned off. Otherwise it is left unmounted and listed in [`Self::unmounted`].
    /// A store error decides nothing (FIX6 N2): the share is left as it is, so a routed one stays
    /// routed and an unmounted one stays unmounted.
    pub(crate) async fn may_mount(&self, s: &Share) -> bool {
        let rx_off = if s.source == Source::Receiver {
            self.store.receiver_disabled().await
        } else {
            Ok(false)
        };
        let why = match (
            self.store.enabled().await,
            self.store.locally_approved(s).await,
            rx_off,
        ) {
            (Ok(true), Ok(true), Ok(false)) => {
                self.unmounted.lock().remove(&s.id);
                return true;
            }
            (Ok(false), _, _) => "public sharing is off",
            (_, _, Ok(true)) => "webhook receiver is turned off",
            (_, Ok(false), _) => "no approval for it was given on this machine",
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                let routed = self.table.routes(&s.id);
                tracing::warn!(
                    "share: mount check of {} failed, left as is (routed: {routed}): {e:#}",
                    s.id
                );
                return routed;
            }
        };
        tracing::warn!("share: {} left unmounted: {why}", s.id);
        self.table.remove(&s.id);
        self.unmounted.lock().insert(s.id.clone());
        false
    }

    /// Shares of this engine the store lists as live or pending that were left unmounted
    /// because no local approval matches them or the switch is off (FIX4 #1).
    pub fn unmounted(&self) -> Vec<String> {
        self.unmounted.lock().iter().cloned().collect()
    }

    /// The switch is on and no Stop all happened since the owner was asked (§7.4, FIX4 #6).
    pub(crate) async fn still_approved(&self, consent: &Consent) -> anyhow::Result<()> {
        anyhow::ensure!(self.store.enabled().await?, SWITCH_OFF);
        if let Some(b) = self.store.stop_all_ms().await?
            && b >= consent.asked_ms()
        {
            anyhow::bail!("Stop all was pressed after this publish was asked for; ask again");
        }
        Ok(())
    }

    /// The mount for one of this engine's shares (M1). A `dir` share is served from the pin
    /// stored at publish, never re-pinned: when its path no longer names that directory (device
    /// and inode), now leads elsewhere, or now falls under a protected place (this engine's data
    /// dir, `$HOME`, a dot dir), or no pin was stored, the share stops as `source_gone`.
    pub(crate) async fn mount(&self, s: &Share) -> Option<Mount> {
        let Source::Dir(d) = &s.source else {
            return Some(Mount::of(s, None));
        };
        let why = match self.store.pin(&s.id).await {
            Ok(Some(pin)) => match self.recheck(&pin) {
                Ok(()) => return Some(Mount::of(s, Some(pin))),
                Err(why) => why,
            },
            Ok(None) => "no pinned folder was stored at publish".to_owned(),
            Err(e) => {
                tracing::warn!("share: pin of {}: {e:#}", s.id);
                return None;
            }
        };
        tracing::warn!("share {}: {d}: {why}; stopping it", s.id);
        let _ = self.stop(&s.id, StoppedBy::SourceGone).await;
        None
    }

    /// A stored pin still names the approved, allowed directory.
    fn recheck(&self, pin: &DirPin) -> Result<(), String> {
        let canon = sources::check_root(
            &pin.canon.to_string_lossy(),
            &self.data_dir,
            std::env::home_dir().as_deref(),
        )
        .map_err(|e| e.to_string())?;
        if canon != pin.canon {
            return Err(format!("the path now leads to {}", canon.display()));
        }
        pin.check()
            .map_err(|e| format!("not the folder approved at publish ({e})"))
    }

    /// The password generated for `id` in this run; for the owner's surfaces only.
    pub fn password(&self, id: &str) -> Option<String> {
        self.passwords.lock().get(id).cloned()
    }

    /// The refusal for a plan that would take a source or sub-label reserved for an in-process
    /// mount (webhook receiver, MCP server, shared chats): those publish only through their own
    /// owner paths, never `share_publish`.
    fn refuse_reserved(plan: &Plan) -> anyhow::Result<()> {
        anyhow::ensure!(
            plan.source != Source::Receiver,
            "receiver shares cannot be published with share_publish"
        );
        anyhow::ensure!(
            plan.source != Source::Mcp,
            "MCP shares cannot be published with share_publish"
        );
        anyhow::ensure!(
            plan.source != Source::Chat,
            "chat shares cannot be published with share_publish; use Share chat… in the chat"
        );
        Self::refuse_reserved_label(plan)
    }

    fn refuse_reserved_label(plan: &Plan) -> anyhow::Result<()> {
        anyhow::ensure!(
            plan.label.as_deref() != Some(crate::receiver::RECEIVER_LABEL),
            "label \"{}\" is reserved for webhook event endpoints",
            crate::receiver::RECEIVER_LABEL
        );
        anyhow::ensure!(
            plan.label.as_deref() != Some(crate::mcp::MCP_LABEL),
            "label \"{}\" is reserved for the public MCP server",
            crate::mcp::MCP_LABEL
        );
        anyhow::ensure!(
            plan.label.as_deref() != Some(crate::chat::CHAT_LABEL),
            "label \"{}\" is reserved for shared chats",
            crate::chat::CHAT_LABEL
        );
        Ok(())
    }

    /// Publish (§7.6) under the owner's [`Consent`].
    pub async fn publish(
        &self,
        plan: Plan,
        origin: CallOrigin,
        consent: Consent,
    ) -> anyhow::Result<Published> {
        Self::refuse_reserved(&plan)?;
        self.publish_with(plan, origin, consent, None).await
    }

    /// Publish what the approval card showed ([`Self::publish_preview`]): a held name as is; a
    /// drawn one is claimed now, after the owner's `Allow`. When the edge answers `name_taken`
    /// meanwhile the publish fails and claims nothing (FIX6 N3): the owner approved that URL.
    pub async fn publish_previewed(
        &self,
        mut plan: Plan,
        origin: CallOrigin,
        consent: Consent,
        preview: PublishPreview,
    ) -> anyhow::Result<Published> {
        Self::refuse_reserved(&plan)?;
        let candidate = if preview.drawn {
            Some(preview.name)
        } else {
            plan.name = Some(preview.name);
            None
        };
        self.publish_with(plan, origin, consent, candidate).await
    }

    /// Publish a permanent webhook receiver share (design 231 §1). Only callable from
    /// [`crate::receiver::ensure`] under an [`crate::receiver::OwnerPress`].
    pub(crate) async fn publish_receiver(
        &self,
        name: Option<String>,
        via: String,
        consent: Consent,
    ) -> anyhow::Result<Published> {
        let spec = PublishSpec {
            source: Source::Receiver,
            label: Some(crate::receiver::RECEIVER_LABEL.into()),
            name,
            path: "/".into(),
            expiry_ms: None,
            access: Access::Public,
            interstitial: false,
            created_by: CreatedBy::Settings(via),
            require_held_name: true,
            bypass_max_live: true,
        };
        let res = self.publish_spec(spec, consent, None).await;
        if res.is_err() {
            self.refresh_need().await;
        }
        res
    }

    /// Publish an edge MCP server share (design 237). Only callable from
    /// [`crate::mcp::enable`] under an [`crate::receiver::OwnerPress`].
    pub(crate) async fn publish_mcp(
        &self,
        expiry: crate::config::Expiry,
        name: Option<String>,
        via: String,
        consent: Consent,
    ) -> anyhow::Result<Published> {
        let spec = PublishSpec {
            source: Source::Mcp,
            label: Some(crate::mcp::MCP_LABEL.into()),
            name,
            path: "/".into(),
            expiry_ms: Some(expiry.duration().as_millis() as u64),
            access: Access::Public,
            interstitial: false,
            created_by: CreatedBy::Settings(via),
            require_held_name: false,
            bypass_max_live: false,
        };
        let res = self.publish_spec(spec, consent, None).await;
        if res.is_err() {
            self.refresh_need().await;
        }
        res
    }

    /// Publish this engine's chat mount (design 251 §1): `chat.<name>.<domain>`, public, no
    /// interstitial, no expiry of its own (each chat share expires inside the handler). Only
    /// callable from [`crate::chat::ensure`] under the consent of the chat share's creation.
    pub(crate) async fn publish_chat(
        &self,
        via: String,
        consent: Consent,
    ) -> anyhow::Result<Published> {
        let spec = PublishSpec {
            source: Source::Chat,
            label: Some(crate::chat::CHAT_LABEL.into()),
            name: None,
            path: "/".into(),
            expiry_ms: None,
            access: Access::Public,
            interstitial: false,
            created_by: CreatedBy::Settings(via),
            require_held_name: false,
            bypass_max_live: false,
        };
        let res = self.publish_spec(spec, consent, None).await;
        if res.is_err() {
            self.refresh_need().await;
        }
        res
    }

    async fn publish_with(
        &self,
        plan: Plan,
        origin: CallOrigin,
        consent: Consent,
        candidate: Option<String>,
    ) -> anyhow::Result<Published> {
        let spec = PublishSpec {
            source: plan.source,
            label: plan.label,
            name: plan.name,
            path: plan.path,
            expiry_ms: Some(plan.expiry.duration().as_millis() as u64),
            access: plan.access,
            interstitial: self.cfg.interstitial,
            created_by: match origin {
                CallOrigin::Call { session, call_id } => CreatedBy::Call { session, call_id },
                CallOrigin::Settings => CreatedBy::Settings("settings".into()),
            },
            require_held_name: false,
            bypass_max_live: false,
        };
        self.publish_spec(spec, consent, candidate).await
    }

    async fn publish_spec(
        &self,
        spec: PublishSpec,
        consent: Consent,
        candidate: Option<String>,
    ) -> anyhow::Result<Published> {
        anyhow::ensure!(
            !consent.0.approval_id.is_empty(),
            "this needs the owner's own approval"
        );
        self.still_approved(&consent).await?;
        anyhow::ensure!(
            !self.store.edge().await?.tickets().is_empty(),
            NO_SHARING_EDGE
        );
        let pin = match &spec.source {
            Source::Port(p) => {
                drop(self.ports.connect(*p).await?);
                None
            }
            Source::Dir(d) => Some(sources::pin_root(
                d,
                &self.data_dir,
                std::env::home_dir().as_deref(),
            )?),
            Source::Receiver | Source::Mcp | Source::Chat => None,
        };
        let bypass_max_live = spec.bypass_max_live;
        if !bypass_max_live {
            self.reserve().await?;
        }
        let r = self.publish_admitted(spec, consent, pin, candidate).await;
        if !bypass_max_live {
            let _g = self.admit.lock().await;
            self.reserved.fetch_sub(1, Ordering::SeqCst);
        }
        r
    }

    /// `share.max_live` as one step with the store (m6): the count and the reservation happen
    /// under `admit`, and a reservation is released only after its row is stored. Receiver shares
    /// do not count against `max_live` (design 231 §1).
    async fn reserve(&self) -> anyhow::Result<()> {
        let _g = self.admit.lock().await;
        let live = self
            .mine()
            .await?
            .into_iter()
            .filter(|s| s.source != Source::Receiver)
            .count() as u32
            + self.reserved.load(Ordering::SeqCst);
        anyhow::ensure!(
            live < self.cfg.max_live,
            "{live} shares are live on this machine (share.max_live): stop one first"
        );
        self.reserved.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn publish_admitted(
        &self,
        spec: PublishSpec,
        consent: Consent,
        pin: Option<DirPin>,
        candidate: Option<String>,
    ) -> anyhow::Result<Published> {
        let link = self.wait_attached().await?;
        let domain = link.info.domain.clone();
        let edge = link.info.edge_id.to_string();
        let (name, claimed) = if spec.require_held_name {
            let name = self
                .held_pick(&link, spec.name.as_deref())
                .await?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no name is held at {}; reserve or claim a name in Settings › Sharing first",
                        domain
                    )
                })?;
            (name, false)
        } else {
            self.pick_name(&link, spec.name.as_deref(), candidate.as_deref())
                .await?
        };
        // Every way out before the share row is stored (an error, the caller dropping this
        // future) gives a name claimed here back.
        let claim = Claim {
            engine: self.me.clone(),
            name: claimed.then(|| name.clone()),
        };
        let host = names::host(&name, spec.label.as_deref(), &domain);
        let url = match spec.source {
            Source::Mcp => format!("https://{host}/mcp"),
            Source::Chat => format!("https://{host}/c/"),
            _ => names::share_url(&host, &spec.path),
        };
        let prefix = if spec.path == "/" {
            ""
        } else {
            spec.path.as_str()
        };
        if let Lookup::Found(m, _) = self.table.lookup(&host, &spec.path)
            && m.prefix == prefix
        {
            anyhow::bail!("{url} is already shared ({})", m.share);
        }
        let id = uuid::Uuid::now_v7().to_string();
        // The certificate step runs on its own task: a fresh name key waits for the vault to
        // settle (about a minute), which a publish must not block on (E2E1 finding 9).
        let mut cert = {
            let me = self
                .me
                .upgrade()
                .context("the share service is shutting down")?;
            let (link, name) = (link.clone(), name.clone());
            tokio::spawn(async move { me.ensure_cert(&link, &name, false).await })
        };
        // Hash first (nothing stored), store it only once the share row is certain (m6).
        let password = match spec.access {
            Access::Password => {
                let pw = gate::generate_password();
                let phc = tokio::task::spawn_blocking({
                    let pw = pw.clone();
                    move || gate::hash_password(&pw)
                })
                .await??;
                Some((pw, phc))
            }
            Access::Public => None,
        };
        let step = match tokio::time::timeout(PUBLISH_CERT_WAIT, &mut cert).await {
            Ok(joined) => Some(joined.context("certificate step")??),
            Err(_) => None,
        };
        let have_cert = matches!(step, Some(CertStep::Installed));
        let now = platform::time::now_ms();
        let expiry_ms = spec.expiry_ms;
        // The last moment before anything is stored: the switch and Stop all may have changed
        // while the certificate step and the hash ran (§7.4).
        self.still_approved(&consent).await?;
        let share = Share {
            id,
            engine: self.engine_id.clone(),
            edge,
            domain,
            host,
            path: spec.path,
            url,
            source: spec.source,
            access: spec.access,
            interstitial: spec.interstitial,
            created_ms: now,
            live_ms: have_cert.then_some(now),
            expires_ms: have_cert.then_some(expiry_ms).flatten().map(|ms| now + ms),
            approved_by: consent.0,
            created_by: spec.created_by,
            state: if have_cert {
                ShareState::Live
            } else {
                ShareState::Pending
            },
            stopped_ms: None,
            stopped_by: None,
        };
        if let Some((_, phc)) = &password {
            self.store.put_secret(&share.id, phc).await?;
        }
        let stored = async {
            if !have_cert {
                self.store.put_request(&share.id, expiry_ms).await?;
            }
            if let Some(pin) = &pin {
                self.store.put_pin(&share.id, pin).await?;
            }
            self.store.put_approval(&share, now).await?;
            self.store.put(&share).await
        }
        .await;
        if let Err(e) = stored {
            let _ = self.store.delete_secret(&share.id).await;
            let _ = self.store.delete_request(&share.id).await;
            let _ = self.store.delete_pin(&share.id).await;
            let _ = self.store.delete_approval(&share.id).await;
            return Err(e);
        }
        claim.keep();
        if let Some((pw, phc)) = &password {
            self.gate.set_password(&share.id, Some(phc.clone()));
            self.passwords.lock().insert(share.id.clone(), pw.clone());
        }
        if have_cert {
            self.table.insert(Mount::of(&share, pin));
            self.push_routes().await;
        }
        self.emit(&share).await;
        let pending = match step {
            Some(CertStep::Installed) => None,
            Some(CertStep::Pending(p)) => Some(p),
            None => {
                self.finish_cert_later(cert, name);
                Some(PendingCert::default())
            }
        };
        Ok(Published {
            share,
            password: password.map(|(pw, _)| pw),
            pending,
        })
    }

    /// The rest of a publish's certificate step, after the share row is stored: an installed
    /// chain takes the name's pending shares live (`share.changed`); a queued one waits for
    /// the edge's `cert` event like any pending share.
    fn finish_cert_later(
        &self,
        cert: tokio::task::JoinHandle<anyhow::Result<CertStep>>,
        name: String,
    ) {
        let Some(me) = self.me.upgrade() else { return };
        tokio::spawn(async move {
            match cert.await {
                Ok(Ok(CertStep::Installed)) => me.after_cert(&name, false).await,
                Ok(Ok(CertStep::Pending(_))) => {}
                // TODO(210-M3): surface a failed background certificate step on the share
                // (it stays `pending`; the next `cert` event or welcome retries it).
                Ok(Err(e)) => tracing::warn!("share: certificate for {name}: {e:#}"),
                Err(e) => tracing::warn!("share: certificate task for {name}: {e}"),
            }
        });
    }

    /// The names a publish may use without allocating, best first: the welcome's held names
    /// (not released/banned) and this mesh's `share_names` rows at the link's edge and domain
    /// not released. The rows cover a name claimed on a link whose welcome predates the claim
    /// (a welcome is only as new as its `hello`). The primary row comes first, then reserved
    /// names, then the rest.
    async fn held_names(&self, link: &Link) -> anyhow::Result<Vec<String>> {
        let (edge, domain) = (link.info.edge_id.to_string(), &link.info.domain);
        let rows: Vec<_> = self
            .store
            .names()
            .await?
            .into_iter()
            .filter(|r| r.edge == edge && r.domain == *domain && r.released_ms.is_none())
            .collect();
        let gone = |name: &str| {
            link.welcome.names.iter().any(|n| {
                n.name == name && matches!(n.state, NameState::Released | NameState::Banned)
            })
        };
        let rank = |name: &str, reserved: bool| {
            let row = rows.iter().find(|r| r.name == name);
            if row.is_some_and(|r| r.is_primary) {
                0
            } else if reserved || row.is_some_and(|r| r.kind == "reserved") {
                1
            } else {
                2
            }
        };
        let mut held: Vec<(u8, String)> = Vec::new();
        let seen = link
            .welcome
            .names
            .iter()
            .map(|n| (n.name.as_str(), n.kind == NameKind::Reserved))
            .chain(rows.iter().map(|r| (r.name.as_str(), r.kind == "reserved")));
        for (name, reserved) in seen {
            if !gone(name) && !held.iter().any(|(_, h)| h == name) {
                held.push((rank(name, reserved), name.to_owned()));
            }
        }
        held.sort_by_key(|(r, _)| *r);
        Ok(held.into_iter().map(|(_, n)| n).collect())
    }

    /// The accepted terms revision when it is the edge's current one (`info.terms_rev`); else
    /// the refusal the owner's surfaces parse (`accept the terms of … first (<url>, revision
    /// <rev>)`). An edge without terms (empty `terms_rev`) asks nothing, as the edge's own check.
    async fn current_terms(&self, link: &Link) -> anyhow::Result<Option<String>> {
        let accepted = self.store.terms_rev(&link.info.edge_id.to_string()).await?;
        if !link.info.terms_rev.is_empty()
            && accepted.as_deref() != Some(link.info.terms_rev.as_str())
        {
            anyhow::bail!(
                "accept the terms of {} first ({}, revision {}): Settings › Sharing or the first-run card",
                link.info.domain,
                link.info.terms_url,
                link.info.terms_rev
            );
        }
        Ok(accepted)
    }

    /// TERMS-FIRST: what a name claim (reserve, a received transfer) or a CSR post is refused
    /// for before the owner is asked: no edge, the edge unreachable, or its current terms not
    /// accepted (the same refusal text as a publish). Run it before raising the approval row.
    pub async fn terms_precheck(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.store.edge().await?.tickets().is_empty(),
            NO_SHARING_EDGE
        );
        let link = self.wait_attached().await?;
        self.current_terms(&link).await.map(drop)
    }

    /// Right before a claim or CSR post: the terms accepted at the edge's current revision, and
    /// this session's `hello` carrying them (a `hello` sent before the owner accepted is sent
    /// again), else the edge answers `403 terms_required` (§7.6).
    pub(crate) async fn terms_ready(&self) -> anyhow::Result<()> {
        let link = self.wait_attached().await?;
        let accepted = self.current_terms(&link).await?;
        if !link.welcome.terms_ok {
            self.rehello(&link, accepted).await?;
        }
        Ok(())
    }

    /// After a name claim or release on the live link: `hello` again so the link's welcome
    /// lists the mesh's names as the edge now holds them (Domains' state, the held-name pick).
    pub(crate) async fn refresh_welcome(&self) -> anyhow::Result<()> {
        let link = self.wait_attached().await?;
        let accepted = self.store.terms_rev(&link.info.edge_id.to_string()).await?;
        self.rehello(&link, accepted).await.map(drop)
    }

    /// TERMS-FIRST: the configured edge's current terms and whether this mesh accepted them, for
    /// Settings › Sharing. `None` while sharing is off or no edge is configured (nothing dials
    /// for it then); otherwise attaches like a name check.
    pub async fn edge_terms(&self) -> anyhow::Result<Option<EdgeTerms>> {
        if !self.store.enabled().await? || self.store.edge().await?.tickets().is_empty() {
            return Ok(None);
        }
        let link = self.wait_attached().await?;
        let edge = link.info.edge_id.to_string();
        let accepted = self.store.terms_rev(&edge).await?;
        Ok(Some(EdgeTerms {
            accepted: link.info.terms_rev.is_empty()
                || accepted.as_deref() == Some(link.info.terms_rev.as_str()),
            edge,
            domain: link.info.domain.clone(),
            url: link.info.terms_url.clone(),
            rev: link.info.terms_rev.clone(),
        }))
    }

    /// What a publish can be refused for before the owner is asked (E2E1 finding 8): sharing
    /// off, no edge, the edge unreachable, or — when it would allocate a fresh name — terms not
    /// accepted at the edge's current revision. Run it before raising the approval row.
    pub async fn publish_precheck(&self, want: Option<&str>) -> anyhow::Result<()> {
        anyhow::ensure!(self.store.enabled().await?, SWITCH_OFF);
        anyhow::ensure!(
            !self.store.edge().await?.tickets().is_empty(),
            NO_SHARING_EDGE
        );
        let link = self.wait_attached().await?;
        if want.is_none() && self.held_names(&link).await?.is_empty() {
            self.current_terms(&link).await?;
        }
        Ok(())
    }

    /// A name the publish may use without claiming one: the requested held one, else the best
    /// held one ([`Self::held_names`]), else one claimed earlier in this run that no welcome
    /// lists yet. `None`: a fresh random name has to be claimed (§5.2, §7.6); never while the
    /// mesh holds a name here (the edge refuses a second random name, `quota`).
    async fn held_pick(&self, link: &Link, want: Option<&str>) -> anyhow::Result<Option<String>> {
        let held = self.held_names(link).await?;
        if let Some(w) = want {
            anyhow::ensure!(
                self.fresh.lock().contains(w) || held.iter().any(|n| n == w),
                "the mesh holds no name {w} at {}",
                link.info.domain
            );
            return Ok(Some(w.to_owned()));
        }
        if let Some(n) = held.into_iter().next() {
            return Ok(Some(n));
        }
        Ok(self.fresh.lock().iter().next().cloned())
    }

    /// The name for a publish (after the owner's approval): [`Self::held_pick`], else a random
    /// name claimed at the edge after the terms: `candidate` (the one the card showed) exactly,
    /// failing on `name_taken`; without one, a fresh draw whenever the edge answers
    /// `name_taken`. The flag is `true` when this call claimed the name.
    async fn pick_name(
        &self,
        link: &Arc<Link>,
        want: Option<&str>,
        candidate: Option<&str>,
    ) -> anyhow::Result<(String, bool)> {
        if let Some(n) = self.held_pick(link, want).await? {
            return Ok((n, false));
        }
        let accepted = self.current_terms(link).await?;
        if !link.welcome.terms_ok {
            self.rehello(link, accepted).await?;
        }
        for _ in 0..3 {
            let name = candidate
                .map(str::to_owned)
                .unwrap_or_else(|| names::random_name(random_bytes()));
            match link.control.allocate(&name).await {
                Ok(g) => {
                    self.fresh.lock().insert(g.name.clone());
                    return Ok((g.name, true));
                }
                Err(e) if e.code() == Some(ErrorCode::NameTaken) => {
                    anyhow::ensure!(candidate.is_none(), NAME_TAKEN_MEANWHILE);
                }
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("could not allocate a name at {}", link.info.domain)
    }

    /// What the approval card shows before the ask (§7.3): the name, host and exact URL a
    /// publish of `plan` gets. Nothing is claimed at the edge here: a first publish draws its
    /// random name locally (checked with the read-only `GET /v1/names/{name}`), and
    /// [`Self::publish_previewed`] claims it only after the owner's `Allow`.
    pub async fn publish_preview(&self, plan: &Plan) -> anyhow::Result<PublishPreview> {
        Self::refuse_reserved(plan)?;
        let link = self.wait_attached().await?;
        let (name, drawn) = match self.held_pick(&link, plan.name.as_deref()).await? {
            Some(n) => (n, false),
            None => (Self::draw_name(&link).await, true),
        };
        let host = names::host(&name, plan.label.as_deref(), &link.info.domain);
        Ok(PublishPreview {
            url: names::share_url(&host, &plan.path),
            name,
            drawn,
        })
    }

    /// A random name the edge reports free right now (a few draws); the check is advisory (the
    /// claim after the approval fails on `name_taken`), so a failed check keeps the draw.
    async fn draw_name(link: &Link) -> String {
        let mut name = names::random_name(random_bytes());
        for _ in 0..3 {
            match link.control.check_name(&name).await {
                Ok(a) if !a.available => name = names::random_name(random_bytes()),
                Ok(_) => break,
                Err(e) => {
                    tracing::debug!("share: name check of {name}: {e:#}");
                    break;
                }
            }
        }
        name
    }

    /// Give back a name this run claimed for a publish that then failed or was dropped, unless
    /// a share of the family not stopped (replicated rows included) uses it, or the store
    /// cannot tell (FIX6 N4: a name in doubt stays claimed).
    async fn release_unused(&self, name: &str) {
        let host = |d: &str| names::host(name, None, d);
        match self.store.list(platform::time::now_ms()).await {
            Ok(all) => {
                if all.iter().any(|s| {
                    s.state != ShareState::Stopped
                        && name_host_of(&s.host, &s.domain) == host(&s.domain)
                }) {
                    return;
                }
            }
            Err(e) => {
                tracing::warn!("share: name {name} kept claimed, shares unreadable: {e:#}");
                return;
            }
        }
        self.fresh.lock().remove(name);
        if let Err(e) = self
            .with_control(|c, _| async move { c.release(name).await })
            .await
        {
            tracing::warn!("share: release of unused name {name}: {e:#}");
        }
    }

    /// `hello` again on `link`; its welcome replaces the link's (while `link` is the current
    /// one), so the held names and `terms_ok` are as new as this `hello`.
    async fn rehello(
        &self,
        link: &Arc<Link>,
        terms_rev: Option<String>,
    ) -> anyhow::Result<Arc<Link>> {
        let Some(d) = &self.hooks.delegation else {
            anyhow::bail!("no delegation source");
        };
        let delegation = d
            .delegate(
                link.info.edge_id,
                &link.info.domain,
                link.info.now_ms,
                link.info.supports_pq(),
            )
            .await?;
        let welcome = link
            .control
            .hello(&Hello {
                v: share_proto::PROTOCOL_MAJOR,
                delegation,
                invite: None,
                client: share_proto::version::client_agent(platform::version::get()),
                terms_rev,
            })
            .await?;
        let renewed = Arc::new(Link {
            control: link.control.clone(),
            info: link.info.clone(),
            welcome,
        });
        let mut cur = self.link.lock();
        if cur.as_ref().is_some_and(|l| Arc::ptr_eq(l, link)) {
            *cur = Some(renewed.clone());
        }
        Ok(renewed)
    }

    /// Have `<name>.D`'s pair installed: fetch the chain, or post the CSR.
    /// `renew` (a `cert` event) fetches and installs over the current chain (B2); without it a
    /// chain is fetched again when the welcome's `not_after`/SPKI differ from the installed one.
    async fn ensure_cert(&self, link: &Link, name: &str, renew: bool) -> anyhow::Result<CertStep> {
        let domain = &link.info.domain;
        let name_host = names::host(name, None, domain);
        let seen = link.welcome.names.iter().find(|n| n.name == name);
        let current =
            self.installed.lock().get(&name_host).is_some_and(|i| {
                seen.is_none_or(|n| n.not_after == i.not_after && n.spki == i.spki)
            });
        if !renew && current && self.certs.lookup(&name_host).is_some() {
            return Ok(CertStep::Installed);
        }
        let Some(store) = &self.hooks.name_keys else {
            anyhow::bail!("name keys are not available on this engine");
        };
        let key = keys::ensure(store.as_ref(), domain, name).await?;
        let valid = link
            .welcome
            .names
            .iter()
            .any(|n| n.name == name && n.state == NameState::Valid);
        let chain = if valid || renew {
            link.control.cert(name).await.ok()
        } else {
            None
        };
        let chain = match chain {
            Some(c) => c,
            None => match link.control.csr(name, key.csr_der.clone(), false).await? {
                CsrAnswer::Issued(c) => c,
                CsrAnswer::Pending(p) => {
                    return Ok(CertStep::Pending(PendingCert {
                        queue_pos: p.queue_pos,
                        eta_s: Some(p.eta_s),
                    }));
                }
            },
        };
        self.certs
            .install(&name_host, &chain.chain_pem, &key.key_pem)?;
        if let Some(n) = seen {
            self.installed.lock().insert(name_host, n.clone());
        }
        Ok(CertStep::Installed)
    }

    /// Drop `<name>.D`'s chain when no share of this engine is left under it.
    async fn release_cert_if_unused(&self, host: &str, domain: &str) {
        let name_host = name_host_of(host, domain);
        let Ok(mine) = self.mine().await else { return };
        if !mine
            .iter()
            .any(|s| name_host_of(&s.host, &s.domain) == name_host)
        {
            self.certs.remove(&name_host);
            self.installed.lock().remove(&name_host);
        }
    }

    /// Stop a share. One of another engine is forwarded to that engine over `theuth/rpc/1`
    /// (`share_stop {id}`), which stops it and announces it; the replicated row follows.
    pub async fn stop(&self, id: &str, by: StoppedBy) -> anyhow::Result<Share> {
        let mut s = self
            .store
            .get(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no share {id}"))?;
        if s.engine != self.engine_id {
            if s.state == ShareState::Stopped {
                return Ok(s);
            }
            let _: crate::rpc_share::Stopped =
                crate::family::call(&s.engine, "share_stop", serde_json::json!({ "id": id }))
                    .await
                    .with_context(|| {
                        format!("share {id} runs on another machine, which did not answer")
                    })?;
            return Ok(self.store.get(id).await?.unwrap_or(s));
        }
        if s.state != ShareState::Stopped {
            s.state = ShareState::Stopped;
            s.stopped_ms = Some(platform::time::now_ms());
            s.stopped_by = Some(by);
            self.store.put(&s).await?;
            self.gate.set_password(id, None);
            self.passwords.lock().remove(id);
            let _ = self.store.delete_secret(id).await;
            let _ = self.store.delete_request(id).await;
            let _ = self.store.delete_pin(id).await;
            let _ = self.store.delete_approval(id).await;
            if self.table.remove(id) {
                self.push_routes().await;
            }
            match s.source {
                Source::Mcp => {
                    if let Some(h) = crate::mcp::handler() {
                        h.on_stopped();
                    }
                }
                Source::Chat => {
                    if let Some(h) = crate::chat::handler() {
                        h.on_stopped(by);
                    }
                }
                Source::Port(_) | Source::Dir(_) | Source::Receiver => {}
            }
            self.release_cert_if_unused(&s.host, &s.domain).await;
            self.emit(&s).await;
        }
        self.refresh_need().await;
        Ok(s)
    }

    /// Stop all (§7.4): every local temporary share (`source != Source::Receiver`) created before
    /// now, temporary shares of other machines (each asked over `theuth/rpc/1`), then
    /// `POST /v1/mesh/stop` with retries. Event endpoints (`Source::Receiver`) are not affected
    /// (stop them by id or via Events settings / switching sharing off). Detached or refused, the
    /// edge stop stays pending (sent again at the next `welcome`) and the outcome says so.
    /// Temporary shares created before it never go live (M7).
    pub async fn stop_all(&self) -> anyhow::Result<StopAllOutcome> {
        self.stop_all_with(true).await
    }

    /// Stop all as asked by another machine of the family: no second fan-out.
    pub async fn stop_all_forwarded(&self) -> anyhow::Result<StopAllOutcome> {
        self.stop_all_with(false).await
    }

    async fn stop_all_with(&self, fan_out: bool) -> anyhow::Result<StopAllOutcome> {
        let now = platform::time::now_ms();
        self.store.stop_all_at(now).await?;
        // Pending publish cards are withdrawn; an `Allow` already given is refused by the
        // `stop_all_ms >= asked_ms` check in `publish` (§7.4, M7).
        ::tools::approval::dismiss_tool(PUBLISH_TOOL).await;
        let stopped = self.stop_local(StoppedBy::User, Some(now), false).await;
        if fan_out {
            self.stop_all_elsewhere().await;
        }
        // §7.4: on the engine's own connection, attaching first when detached (bounded). With
        // no edge client running (no dialer, delegation source or ticket) there is nothing to
        // wait for.
        let dials = self.client.load(Ordering::SeqCst);
        let mut sent = if !dials && self.live_link().is_none() {
            Err(anyhow::anyhow!("not attached to the sharing edge"))
        } else {
            match tokio::time::timeout(STOP_ALL_ATTACH_WAIT, self.wait_attached()).await {
                Ok(Ok(_)) => self.send_stop_all().await,
                Ok(Err(e)) => Err(e),
                Err(_) => Err(anyhow::anyhow!(
                    "the sharing edge did not answer within {STOP_ALL_ATTACH_WAIT:?}"
                )),
            }
        };
        self.refresh_need().await;
        // An engine that cannot reach the edge hands Stop all to the lease holder (§7.4).
        if fan_out && let Err(e) = &sent {
            tracing::warn!(
                "share: POST /v1/mesh/stop: {e:#}; handing Stop all to the lease holder"
            );
            sent = self
                .stop_all_via_holder()
                .await
                .map_err(|h| anyhow::anyhow!("{e:#}; {h:#}"));
        }
        let edge_pending = match sent {
            Ok(()) => None,
            Err(e) => {
                tracing::warn!("share: Stop all not confirmed by the edge: {e:#}");
                Some(format!("{e:#}"))
            }
        };
        let stopped = stopped?;
        Ok(StopAllOutcome {
            stopped,
            edge_pending,
        })
    }

    /// Ask the lease holder to Stop all on its own edge connection; `Ok` when it confirmed.
    async fn stop_all_via_holder(&self) -> anyhow::Result<()> {
        let peer = match crate::family::holder().await? {
            crate::family::Holder::Me => {
                anyhow::bail!("this machine holds the lease and cannot reach the edge")
            }
            crate::family::Holder::Peer(p) => p,
        };
        let r: crate::rpc_share::Stopped =
            crate::family::call(&peer, "share_stop", serde_json::json!({ "id": "all" })).await?;
        match r.edge_pending {
            None => self.store.stop_all_sent().await,
            Some(why) => {
                anyhow::bail!("the lease holder {peer} could not reach the edge either: {why}")
            }
        }
    }

    /// `POST /v1/mesh/stop`, three tries; clears the pending mark on success.
    async fn send_stop_all(&self) -> anyhow::Result<()> {
        let mut last = anyhow::anyhow!("not attached to the sharing edge");
        for wait in [0u64, 500, 2000] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let control = self.link.lock().as_ref().map(|l| l.control.clone());
            let Some(c) = control else { continue };
            match c.stop_all().await {
                Ok(_) => return self.store.stop_all_sent().await,
                Err(e) => last = e.into(),
            }
        }
        Err(last)
    }

    /// Ask every other machine with a share not stopped to Stop all (best effort, 10 s each, in
    /// parallel); the edge's `POST /v1/mesh/stop` closes their tunnels whatever they answer.
    async fn stop_all_elsewhere(&self) {
        let Ok(all) = self.store.list(platform::time::now_ms()).await else {
            return;
        };
        let mut engines: Vec<String> = all
            .into_iter()
            .filter(|s| {
                s.engine != self.engine_id
                    && s.state != ShareState::Stopped
                    && s.source != Source::Receiver
            })
            .map(|s| s.engine)
            .collect();
        engines.sort();
        engines.dedup();
        let calls = engines.into_iter().map(|e| async move {
            let r = tokio::time::timeout(
                Duration::from_secs(10),
                crate::family::call::<crate::rpc_share::Stopped>(
                    &e,
                    "share_stop",
                    serde_json::json!({ "id": "all" }),
                ),
            )
            .await;
            if !matches!(r, Ok(Ok(_))) {
                tracing::warn!("share: Stop all on {e} did not answer; the edge stop covers it");
            }
        });
        futures::future::join_all(calls).await;
    }

    /// Stop every local share (created before `before`, when given), continuing past errors;
    /// when `include_receivers` is `false`, permanent `Source::Receiver` shares are left live.
    /// The first error is returned after the rest were tried.
    async fn stop_local(
        &self,
        by: StoppedBy,
        before: Option<u64>,
        include_receivers: bool,
    ) -> anyhow::Result<usize> {
        let mut n = 0;
        let mut first = None;
        for s in self.mine().await? {
            if !include_receivers && s.source == Source::Receiver {
                continue;
            }
            if before.is_some_and(|b| s.created_ms > b) {
                continue;
            }
            match self.stop(&s.id, by).await {
                Ok(_) => n += 1,
                Err(e) => {
                    tracing::warn!("share: stop {}: {e:#}", s.id);
                    first.get_or_insert(e);
                }
            }
        }
        first.map_or(Ok(n), Err)
    }

    /// The 30 s tick: expired shares stop; a routed share whose row no longer matches its local
    /// approval (a replicated edit of its expiry, say: R4) leaves the route table.
    async fn expire(&self) {
        let now = platform::time::now_ms();
        let Ok(mine) = self.mine().await else { return };
        let mut unrouted = false;
        for s in mine {
            if s.expires_ms.is_some_and(|e| e <= now) {
                let _ = self.stop(&s.id, StoppedBy::Expiry).await;
            } else if self.table.routes(&s.id) && !self.may_mount(&s).await {
                unrouted = true;
            }
        }
        if unrouted {
            self.push_routes().await;
        }
    }

    /// Every share of the mesh, newest first (30-day history included).
    pub async fn list(&self) -> anyhow::Result<Vec<Share>> {
        self.store.list(platform::time::now_ms()).await
    }

    /// Switch sharing on, under the owner's [`Consent`] (§7.2).
    pub async fn enable(&self, _consent: &Consent) -> anyhow::Result<()> {
        self.store.set_enabled(true).await
    }

    /// Switch sharing off and stop this machine's shares (`switch_off`). Never gated.
    pub async fn disable(&self) -> anyhow::Result<()> {
        self.store.set_enabled(false).await?;
        // A publish card still on screen must not outlive the switch (§7.4).
        ::tools::approval::dismiss_tool(PUBLISH_TOOL).await;
        self.stop_local(StoppedBy::SwitchOff, None, true).await?;
        Ok(())
    }

    /// Change the edge under the owner's [`Consent`] and restart the edge state machine live.
    pub async fn set_edge(&self, edge: &EdgeChoice, _consent: &Consent) -> anyhow::Result<()> {
        self.store.set_edge(edge).await?;
        self.restart_edge(edge, true).await
    }

    /// Record accepted terms for `edge` under the owner's [`Consent`]. `edge` is the edge's
    /// endpoint id ([`EdgeTerms::edge`]) or, as the refusal text names it, the attached edge's
    /// domain: both are stored under the endpoint id, the key [`Self::current_terms`] reads.
    pub async fn accept_terms(
        &self,
        edge: &str,
        rev: &str,
        _consent: &Consent,
    ) -> anyhow::Result<()> {
        let id = self
            .live_link()
            .filter(|l| l.info.domain == edge)
            .map_or_else(|| edge.to_owned(), |l| l.info.edge_id.to_string());
        self.store.set_terms_rev(&id, rev).await?;
        self.terms.send_replace(Some(rev.to_owned()));
        Ok(())
    }

    /// The attached edge's control client and info (attaching first, §5.2 "a name operation").
    pub(crate) async fn attached_control(&self) -> anyhow::Result<(Control, Info)> {
        let link = self.wait_attached().await?;
        Ok((link.control.clone(), link.info.clone()))
    }

    /// The `notAfter` (Unix ms) of `<name>.D`'s chain installed on this engine, as the welcome
    /// that installed it reported it (B2); `None` without an installed chain.
    pub(crate) fn installed_not_after(&self, name_host: &str) -> Option<u64> {
        self.certs.lookup(name_host)?;
        self.installed
            .lock()
            .get(name_host)
            .and_then(|i| i.not_after)
    }

    /// The last `welcome`'s names with its edge id and domain; `None` while detached.
    pub(crate) fn welcome_names(&self) -> Option<(String, String, Vec<NameInfo>)> {
        self.link.lock().as_ref().map(|l| {
            (
                l.info.edge_id.to_string(),
                l.info.domain.clone(),
                l.welcome.names.clone(),
            )
        })
    }

    /// This engine's id.
    pub fn engine_id(&self) -> &str {
        &self.engine_id
    }

    /// After a name-key rotation (§6.3): post the row's CSR with `?rotate=true` and install
    /// the chain when it is issued at once (otherwise the `cert` event installs it).
    pub(crate) async fn rotate_cert(
        &self,
        name: &str,
        key: &keys::NameKey,
    ) -> anyhow::Result<bool> {
        let link = self.wait_attached().await?;
        match link.control.csr(name, key.csr_der.clone(), true).await? {
            CsrAnswer::Issued(c) => {
                let host = names::host(name, None, &link.info.domain);
                self.certs.install(&host, &c.chain_pem, &key.key_pem)?;
                Ok(true)
            }
            CsrAnswer::Pending(_) => Ok(false),
        }
    }

    /// The `csr_mismatch` heal timer (§6.2, P0-6), one pass on the lease holder: a welcome name
    /// whose edge SPKI differs from the vault row for [`crate::holder::CSR_HEAL_MS`] gets the
    /// row's CSR posted with `?rotate=true`. `since` keeps first-seen times between passes;
    /// `posted` the SPKIs already posted, so a stale welcome does not post again.
    pub(crate) async fn csr_heal_tick(
        &self,
        since: &mut HashMap<String, u64>,
        posted: &mut HashMap<String, share_proto::SpkiHash>,
        now: u64,
    ) {
        let (Some((_, domain, seen)), Some(store)) = (self.welcome_names(), &self.hooks.name_keys)
        else {
            return;
        };
        if !matches!(crate::family::holder().await, Ok(crate::family::Holder::Me)) {
            since.clear();
            return;
        }
        since.retain(|n, _| seen.iter().any(|i| &i.name == n));
        for n in &seen {
            let Ok(Some(row)) = store.get(&domain, &n.name).await else {
                continue;
            };
            let Ok(row_spki) = crate::holder::row_spki(&row, &n.name, &domain) else {
                continue;
            };
            let edge = match n.spki {
                Some(e) if e != row_spki && posted.get(&n.name) == Some(&row_spki) => {
                    Some(row_spki)
                }
                e => e,
            };
            let at = since.get(&n.name).copied();
            match crate::holder::csr_heal(
                edge.as_ref(),
                &row_spki,
                at,
                now,
                crate::holder::CSR_HEAL_MS,
            ) {
                crate::holder::CsrHeal::InSync => {
                    since.remove(&n.name);
                    if n.spki == Some(row_spki) {
                        posted.remove(&n.name);
                    }
                }
                crate::holder::CsrHeal::Wait { since: s } => {
                    since.insert(n.name.clone(), s);
                }
                crate::holder::CsrHeal::Rotate => {
                    since.remove(&n.name);
                    match self.rotate_cert(&n.name, &row).await {
                        Ok(_) => {
                            posted.insert(n.name.clone(), row_spki);
                        }
                        Err(e) => tracing::warn!("share: csr heal of {}: {e:#}", n.name),
                    }
                }
            }
        }
    }

    /// `GET /v1/names/{name}` through the current connection.
    pub async fn check_name(&self, name: &str) -> anyhow::Result<share_proto::NameAvailability> {
        names::check_reserved::<&str>(name, &[]).map_err(|e| anyhow::anyhow!(e.reason()))?;
        self.with_control(|c, _| async move { c.check_name(name).await })
            .await
    }

    async fn after_cert(&self, name: &str, renew: bool) {
        let link = self.link.lock().clone();
        let Some(link) = link else { return };
        match self.ensure_cert(&link, name, renew).await {
            Ok(CertStep::Installed) => {}
            Ok(CertStep::Pending(_)) => return,
            Err(e) => {
                tracing::warn!("share: certificate for {name}: {e:#}");
                return;
            }
        }
        let name_host = names::host(name, None, &link.info.domain);
        let now = platform::time::now_ms();
        let stop_all = self.store.stop_all_ms().await.ok().flatten();
        let Ok(mine) = self.mine().await else { return };
        for s in mine {
            let under = name_host_of(&s.host, &s.domain) == name_host;
            if !under || s.state != ShareState::Pending {
                continue;
            }
            // M7: a temporary share asked for before a Stop all never goes live after it.
            if s.source != Source::Receiver && stop_all.is_some_and(|b| s.created_ms <= b) {
                let _ = self.stop(&s.id, StoppedBy::User).await;
                continue;
            }
            if !self.may_mount(&s).await {
                continue;
            }
            let expiry = match self.store.request_expiry(&s.id).await {
                Ok(Some(opt)) => opt,
                _ if matches!(s.source, Source::Receiver | Source::Chat) => None,
                _ => Some(self.cfg.default_expiry.duration().as_millis() as u64),
            };
            let pending = s.clone();
            let s = go_live(s, now, expiry);
            if s.access == Access::Password {
                match self.store.secret(&s.id).await {
                    Ok(Some(phc)) => self.gate.set_password(&s.id, Some(phc)),
                    _ => {
                        let _ = self.stop(&s.id, StoppedBy::User).await;
                        continue;
                    }
                }
            }
            let Some(m) = self.mount(&s).await else {
                continue;
            };
            // The local approval binds the expiry (R4): it moves with the row, else nothing.
            if !matches!(self.store.rebind_approval(&pending, &s).await, Ok(true)) {
                continue;
            }
            if self.store.put(&s).await.is_ok() {
                let _ = self.store.delete_request(&s.id).await;
                self.table.insert(m);
                self.emit(&s).await;
            } else {
                let _ = self.store.rebind_approval(&s, &pending).await;
            }
        }
        self.push_routes().await;
    }
}

/// A pending share goes live with the lifetime the owner approved (M8), or permanent when `None`.
fn go_live(mut s: Share, now: u64, expiry_ms: Option<u64>) -> Share {
    s.state = ShareState::Live;
    s.live_ms = Some(now);
    s.expires_ms = expiry_ms.map(|ms| now + ms);
    s
}

#[async_trait::async_trait]
impl Attachment for Engine {
    fn hosts(&self) -> Vec<String> {
        self.table.hosts()
    }

    async fn routes(&self) -> share_proto::RoutesPut {
        self.routes_put().await
    }

    async fn welcome(&self, control: &Control, info: &Info, welcome: &Welcome) {
        self.gate.set_operator(Operator {
            name: info.domain.clone(),
            abuse_url: info.abuse_url.clone(),
        });
        let skew = share_proto::Delegation::clock_skew_ms(platform::time::now_ms(), info.now_ms);
        let _ = self
            .store
            .attached(&info.edge_id.to_string(), platform::time::now_ms(), skew)
            .await;
        *self.link.lock() = Some(Arc::new(Link {
            control: control.clone(),
            info: info.clone(),
            welcome: welcome.clone(),
        }));
        // D22: the mesh is known at this edge; the holder's removal duties dial it.
        if let Ok(choice) = self.store.edge().await
            && let Some(t) = choice
                .tickets()
                .into_iter()
                .find(|t| t.addr.id == info.edge_id)
        {
            let row = crate::rekey::EdgeRow::new(info.edge_id, &info.domain, &t.to_string());
            if let Err(e) = self
                .store
                .put_share_edge(&row, platform::time::now_ms())
                .await
            {
                tracing::warn!("share: share_edges row: {e:#}");
            }
        }
        if let Some(stop_all) = welcome.stop_all_ms {
            // Every temporary share asked for before it, pending ones included (M7); event receivers stay live.
            let _ = self
                .stop_local(StoppedBy::User, Some(stop_all.saturating_sub(1)), false)
                .await;
        }
        if self.store.stop_all_pending().await.ok().flatten().is_some()
            && let Err(e) = control.stop_all().await
        {
            tracing::warn!("share: pending Stop all, POST /v1/mesh/stop: {e}");
        } else {
            let _ = self.store.stop_all_sent().await;
        }
        // Released or banned names lose their chain (B2).
        for n in welcome
            .names
            .iter()
            .filter(|n| matches!(n.state, NameState::Released | NameState::Banned))
        {
            let name_host = names::host(&n.name, None, &info.domain);
            self.certs.remove(&name_host);
            self.installed.lock().remove(&name_host);
        }
        self.restore().await;
        for n in welcome.names.iter().filter(|n| n.state == NameState::Valid) {
            self.after_cert(&n.name, false).await;
        }
        // Restore routes of shares that were live before a reconnect.
        if let Ok(mine) = self.mine().await {
            for mut s in mine.into_iter().filter(|s| s.state == ShareState::Offline) {
                if !self.may_mount(&s).await {
                    continue;
                }
                s.state = ShareState::Live;
                let Some(m) = self.mount(&s).await else {
                    continue;
                };
                if self.store.put(&s).await.is_ok() {
                    self.table.insert(m);
                    self.emit(&s).await;
                }
            }
        }
        self.attached.send_replace(true);
    }

    async fn event(&self, _control: &Control, event: Event) {
        match event {
            Event::Cert(c) => self.after_cert(&c.name, true).await,
            Event::Kill(k) => {
                let by = match k.reason {
                    KillReason::EdgeBan => StoppedBy::EdgeBan,
                    KillReason::Budget => StoppedBy::Budget,
                    _ => StoppedBy::User,
                };
                let Ok(mine) = self.mine().await else { return };
                for s in mine {
                    if k.reason == KillReason::StopAll && s.source == Source::Receiver {
                        continue;
                    }
                    if k.host.as_deref().is_none_or(|h| h == s.host) {
                        let _ = self.stop(&s.id, by).await;
                    }
                }
            }
            // TODO(210-M3): `queue` events feed the slot-queue UI; `stats` feed `share.traffic`;
            // `throttle` feeds the throttled badge.
            Event::Queue(_)
            | Event::Stats(_)
            | Event::Throttle(_)
            | Event::Routes(_)
            | Event::Drain(_) => {}
        }
    }

    fn visitor(&self, stream: Stream) {
        let (tls, proxy) = (self.tls.clone(), self.proxy.clone());
        tokio::spawn(async move {
            if let Err(e) = visitor::serve(stream, tls, proxy).await {
                tracing::debug!("share: visitor: {e:#}");
            }
        });
    }

    fn lost(&self) {
        *self.link.lock() = None;
        self.attached.send_replace(false);
        // TODO(210-M1): live shares turn `offline` after 10 s without a reconnect (§5.9).
    }

    async fn removed(&self) {
        let _ = self.stop_local(StoppedBy::User, None, true).await;
        // TODO(210-M2): drop the stale `mesh/share_key` and `share/*` rows. Not done: a
        // `revoked` answer alone does not prove this engine left the family, and deleting a
        // replicated vault row while still paired would delete the family's key.
    }

    fn state(&self, state: &EdgeState, clock_off_ms: Option<i64>) {
        let Some(rt) = self.rt.clone() else { return };
        let (edge, domain) = match self.link.lock().as_ref() {
            Some(l) => (l.info.edge_id.to_string(), Some(l.info.domain.clone())),
            None => (String::new(), None),
        };
        let ev = ShareStatus {
            edge,
            domain,
            state: state.clone(),
            clock_off_ms,
        };
        tokio::spawn(async move { rt.publish(ev).await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Expiry;
    use crate::sources::{NotTheuth, OwnListeners};

    async fn engine(max_live: u32) -> (tempfile::TempDir, Arc<Engine>) {
        engine_with(max_live, None).await
    }

    async fn engine_with(
        max_live: u32,
        name_keys: Option<Arc<dyn NameKeyStore>>,
    ) -> (tempfile::TempDir, Arc<Engine>) {
        engine_full(max_live, name_keys, None).await
    }

    async fn engine_full(
        max_live: u32,
        name_keys: Option<Arc<dyn NameKeyStore>>,
        delegation: Option<Arc<dyn DelegationSource>>,
    ) -> (tempfile::TempDir, Arc<Engine>) {
        // No dot in the path: a dir share inside it must fail on the data-dir rule, not the dot rule.
        let dir = tempfile::Builder::new().prefix("data").tempdir().unwrap();
        let store = Store::open(&dir.path().join("share.sqlite")).await.unwrap();
        let cfg = ShareConfig {
            max_live,
            ..ShareConfig::default()
        };
        let hooks = Hooks {
            dialer: None,
            delegation,
            name_keys,
            own_ports: Arc::new(OwnListeners),
            process: Arc::new(NotTheuth),
        };
        let e = Engine::new(
            cfg,
            store,
            dir.path().to_path_buf(),
            "me".into(),
            hooks,
            None,
        )
        .unwrap();
        (dir, e)
    }

    /// One name key in memory.
    struct MemKeys(Mutex<Option<keys::NameKey>>);

    #[async_trait::async_trait]
    impl NameKeyStore for MemKeys {
        async fn get(&self, _: &str, _: &str) -> anyhow::Result<Option<keys::NameKey>> {
            Ok(self.0.lock().clone())
        }
        async fn create(
            &self,
            _: &str,
            _: &str,
            k: keys::NameKey,
        ) -> anyhow::Result<keys::NameKey> {
            Ok(self.0.lock().get_or_insert(k).clone())
        }
    }

    /// B2: a `cert` event fetches the edge's new chain and replaces the installed certificate.
    #[tokio::test]
    async fn cert_event_replaces_the_installed_chain() {
        use axum::routing::get;

        let (key_pem, csr_der) = keys::name_key("sky", "tun.zip").unwrap();
        let leaf = |serial: u64| {
            let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
            let mut p = rcgen::CertificateParams::new(keys::sans("sky", "tun.zip")).unwrap();
            p.serial_number = Some(serial.into());
            let c = p.self_signed(&key).unwrap();
            (c.pem(), c.der().to_vec())
        };
        let ((pem1, der1), (pem2, der2)) = (leaf(1), leaf(2));
        let chain = Arc::new(Mutex::new(pem1));
        let served = chain.clone();
        let app = axum::Router::new().route(
            &share_proto::paths::name_cert("sky"),
            get(move || {
                let pem = served.lock().clone();
                async move {
                    axum::Json(share_proto::CertChain {
                        chain_pem: pem,
                        not_after: u64::MAX / 2,
                    })
                }
            }),
        );
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        let keys = MemKeys(Mutex::new(Some(keys::NameKey {
            r#gen: 1,
            key_pem: key_pem.clone(),
            csr_der,
        })));
        let (_d, e) = engine_with(8, Some(Arc::new(keys))).await;
        let edge_id = share_proto::SecretKey::from_bytes(&[7; 32]).public();
        let info = Info {
            v: 1,
            edge: "theuth-share-edge/0.1.0".into(),
            domain: "tun.zip".into(),
            edge_id,
            now_ms: platform::time::now_ms(),
            min_client: "0.0.1".into(),
            admission: share_proto::Admission::Open,
            terms_url: String::new(),
            terms_rev: "1".into(),
            abuse_url: String::new(),
            full: false,
            sig_algs: Vec::new(),
            edge_pq_binding: None,
        };
        let welcome = Welcome {
            v: 1,
            now_ms: platform::time::now_ms(),
            min_client: "0.0.1".into(),
            mesh: share_proto::SecretKey::from_bytes(&[1; 32]).public(),
            names: vec![NameInfo {
                name: "sky".into(),
                kind: NameKind::Random,
                state: NameState::Valid,
                ca: None,
                spki: None,
                not_after: Some(u64::MAX / 2),
                queue: None,
                transfer_to: None,
                transfer_until_ms: None,
            }],
            routes: vec![],
            revoked: vec![],
            stop_all_ms: None,
            domain: "tun.zip".into(),
            limits: share_proto::WelcomeLimits::default(),
            terms_url: String::new(),
            abuse_url: String::new(),
            terms_rev: "1".into(),
            terms_ok: true,
            full: false,
            retire: None,
            throttled: false,
        };
        let leaf_of = |e: &Engine| {
            e.certs
                .lookup("app.sky.tun.zip")
                .map(|ck| ck.cert[0].as_ref().to_vec())
        };

        e.welcome(&control, &info, &welcome).await;
        assert_eq!(
            leaf_of(&e),
            Some(der1),
            "welcome installs the valid name's chain"
        );
        let held = crate::names::list(&e).await.unwrap();
        let sky = held.iter().find(|h| h.name == "sky").unwrap();
        assert_eq!(sky.state.as_deref(), Some("valid"));
        assert_eq!(
            sky.cert_not_after_ms,
            Some(u64::MAX / 2),
            "the installed chain's notAfter"
        );

        *chain.lock() = pem2;
        e.event(
            &control,
            Event::Cert(share_proto::events::CertEvent { name: "sky".into() }),
        )
        .await;
        assert_eq!(
            leaf_of(&e),
            Some(der2),
            "the renewed chain replaced the old one"
        );
    }

    /// An edge answering `GET /v1/info` and `POST /v1/names/status` (one valid name) only.
    struct StatusDialer {
        edge: share_proto::SecretKey,
        dials: std::sync::atomic::AtomicU32,
    }

    #[async_trait::async_trait]
    impl EdgeDialer for StatusDialer {
        async fn dial(
            &self,
            _: share_proto::EndpointAddr,
            _: &[&[u8]],
        ) -> anyhow::Result<Arc<dyn crate::edge::EdgeConn>> {
            self.dials.fetch_add(1, Ordering::SeqCst);
            let info = Info {
                v: 1,
                edge: "theuth-share-edge/0.1.0".into(),
                domain: "tun.zip".into(),
                edge_id: self.edge.public(),
                now_ms: platform::time::now_ms(),
                min_client: "0.0.1".into(),
                admission: share_proto::Admission::Open,
                terms_url: String::new(),
                terms_rev: "1".into(),
                abuse_url: String::new(),
                full: false,
                sig_algs: Vec::new(),
                edge_pq_binding: None,
            };
            let status = share_proto::NamesStatus {
                now_ms: platform::time::now_ms(),
                mesh: share_proto::SecretKey::from_bytes(&[1; 32]).public(),
                names: vec![NameInfo {
                    name: "sky".into(),
                    kind: NameKind::Reserved,
                    state: NameState::Valid,
                    ca: None,
                    spki: None,
                    not_after: Some(1_900_000_000_000),
                    queue: None,
                    transfer_to: None,
                    transfer_until_ms: None,
                }],
            };
            let app = axum::Router::new()
                .route(
                    share_proto::paths::INFO,
                    axum::routing::get(move || std::future::ready(axum::Json(info.clone()))),
                )
                .route(
                    share_proto::paths::NAMES_STATUS,
                    axum::routing::post(move || std::future::ready(axum::Json(status.clone()))),
                );
            Ok(crate::edge::tests::FakeConn::new(app))
        }
    }

    /// CERT-STATE: a detached `share_names_list` reads the edge's view with one names status
    /// (cached), never attaches (`need` stays false), and asks nothing with the switch off.
    #[tokio::test]
    async fn detached_names_list_uses_the_names_status_and_never_attaches() {
        let dir = tempfile::Builder::new().prefix("data").tempdir().unwrap();
        let store = Store::open(&dir.path().join("share.sqlite")).await.unwrap();
        let edge = share_proto::SecretKey::from_bytes(&[7; 32]);
        let dialer = Arc::new(StatusDialer {
            edge: edge.clone(),
            dials: Default::default(),
        });
        let hooks = Hooks {
            dialer: Some(dialer.clone()),
            delegation: Some(Arc::new(crate::edge::SelfHolder {
                mesh_key: share_proto::SecretKey::from_bytes(&[1; 32]),
                mesh_pq_key: None,
                engine: share_proto::SecretKey::from_bytes(&[2; 32]).public(),
            })),
            name_keys: None,
            own_ports: Arc::new(OwnListeners),
            process: Arc::new(NotTheuth),
        };
        let e = Engine::new(
            ShareConfig::default(),
            store,
            dir.path().to_path_buf(),
            "me".into(),
            hooks,
            None,
        )
        .unwrap();
        let ticket = share_proto::ShareEdgeTicket {
            addr: share_proto::EndpointAddr::new(edge.public()),
            invite: None,
        };
        e.store
            .set_edge(&EdgeChoice::Ticket(Box::new(ticket)))
            .await
            .unwrap();

        e.store.set_enabled(false).await.unwrap();
        assert!(crate::names::list(&e).await.unwrap().is_empty());
        assert_eq!(
            dialer.dials.load(Ordering::SeqCst),
            0,
            "switch off: nothing dialled"
        );

        e.store.set_enabled(true).await.unwrap();
        let held = crate::names::list(&e).await.unwrap();
        let sky = held.iter().find(|h| h.name == "sky").unwrap();
        assert_eq!(sky.state.as_deref(), Some("valid"));
        assert_eq!(
            sky.cert_not_after_ms,
            Some(1_900_000_000_000),
            "the edge's notAfter"
        );
        assert!(!*e.need.borrow(), "a names status is no attach");
        assert!(e.welcome_names().is_none());

        crate::names::list(&e).await.unwrap();
        assert_eq!(
            dialer.dials.load(Ordering::SeqCst),
            1,
            "the answer is cached"
        );
    }

    /// A share row this engine's consent path wrote (row + local approval), switch on.
    async fn put_approved(e: &Engine, s: &Share) {
        e.store.set_enabled(true).await.unwrap();
        e.store.put(s).await.unwrap();
        e.store.put_approval(s, 0).await.unwrap();
    }

    /// Forwards every published [`ShareChanged`] to a channel.
    #[derive(kameo::Actor)]
    struct ChangedTap(tokio::sync::mpsc::UnboundedSender<crate::ShareChanged>);

    impl kameo::message::Message<crate::ShareChanged> for ChangedTap {
        type Reply = ();

        async fn handle(
            &mut self,
            m: crate::ShareChanged,
            _: &mut kameo::message::Context<Self, Self::Reply>,
        ) -> Self::Reply {
            let _ = self.0.send(m);
        }
    }

    /// 254 P5: a peer's `shares` row that parked (this engine's share tables not
    /// attached yet) is announced as `share.changed` once the deferred attach's
    /// reconciliation applies it.
    #[tokio::test]
    async fn a_parked_share_row_is_announced_once_its_tables_settle() {
        use kameo::actor::Spawn as _;
        // The peer writes a share.
        let peer = tempfile::tempdir().unwrap();
        let peer_replica = replica::Engine::open(&peer.path().join("replica.sqlite"))
            .await
            .unwrap();
        let peer_store = Store::open(&peer.path().join("share.sqlite"))
            .await
            .unwrap();
        let peer_handle = peer_replica
            .attach(peer_store.pool(), &crate::store::REPLICATED)
            .await
            .unwrap();
        peer_store
            .put(&share("s1", 1, ShareState::Live, Access::Public))
            .await
            .unwrap();
        let batch = peer_handle
            .flush()
            .await
            .unwrap()
            .expect("the peer's batch");

        // Here the batch arrives before the share tables attach: it parks.
        let dir = tempfile::Builder::new().prefix("data").tempdir().unwrap();
        let rt = runtime::Runtime::new(Default::default(), dir.path().to_path_buf());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tap = ChangedTap::spawn(ChangedTap(tx));
        rt.subscribe::<ChangedTap, crate::ShareChanged>(&tap).await;
        let here = replica::Engine::open(&dir.path().join("replica.sqlite"))
            .await
            .unwrap();
        let store = Store::open(&dir.path().join("share.sqlite")).await.unwrap();
        here.apply(&batch).await.unwrap();
        assert!(
            store.get("s1").await.unwrap().is_none(),
            "parked, not applied"
        );

        let hooks = Hooks {
            dialer: None,
            delegation: None,
            name_keys: None,
            own_ports: Arc::new(OwnListeners),
            process: Arc::new(NotTheuth),
        };
        let e = Engine::new(
            ShareConfig::default(),
            store.clone(),
            dir.path().to_path_buf(),
            "me".into(),
            hooks,
            Some(rt.clone()),
        )
        .unwrap();
        // As `SharePlugin::start` does: attach deferred, subscribe at once.
        let h = here
            .attach_deferred(store.pool(), &crate::store::REPLICATED)
            .await
            .unwrap();
        let feed = h.subscribe();
        tokio::spawn(crate::announce_replicated(e, h.clone(), feed));
        tokio::time::timeout(std::time::Duration::from_secs(10), h.settled())
            .await
            .expect("never settled");
        assert!(
            store.get("s1").await.unwrap().is_some(),
            "the parked row landed"
        );
        let changed = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
            .await
            .expect("no share.changed")
            .expect("tap closed");
        assert_eq!(changed.share.id, "s1");
    }

    fn share(id: &str, created_ms: u64, state: ShareState, access: Access) -> Share {
        Share {
            id: id.into(),
            engine: "me".into(),
            edge: "x".into(),
            domain: "tun.zip".into(),
            host: format!("{id}.sky.tun.zip"),
            path: "/".into(),
            url: format!("https://{id}.sky.tun.zip/"),
            source: Source::Port(5173),
            access,
            interstitial: true,
            created_ms,
            live_ms: (state == ShareState::Live).then_some(created_ms),
            expires_ms: (state == ShareState::Live).then_some(u64::MAX / 2),
            created_by: CreatedBy::Settings("settings".into()),
            approved_by: Consent::test().0,
            state,
            stopped_ms: None,
            stopped_by: None,
        }
    }

    /// B1: only a human-only (`owner`) row with an id is consent; a publish never runs without.
    #[test]
    fn consent_needs_an_owner_row() {
        let id = ::tools::ApprovalId(uuid::Uuid::now_v7());
        assert!(
            Consent::from_approved(
                ::tools::Approved {
                    id,
                    surface: "human"
                },
                None
            )
            .is_err()
        );
        let nil = ::tools::ApprovalId(uuid::Uuid::nil());
        assert!(
            Consent::from_approved(
                ::tools::Approved {
                    id: nil,
                    surface: "owner"
                },
                None
            )
            .is_err()
        );
        assert!(Consent::of_call().is_none(), "no row outside a gated call");
        let c = Consent::from_approved(
            ::tools::Approved {
                id,
                surface: "owner",
            },
            None,
        )
        .unwrap();
        let now = platform::time::now_ms();
        assert!(
            now.abs_diff(c.asked_ms()) < 5_000,
            "asked_ms from the row's v7 id"
        );
        assert_eq!(c.approved_by().approval_id, id.0.to_string());
    }

    /// M7: Stop all stops pending shares too, keeps going past them, and reports a detached
    /// edge stop as pending (kept for the next attach).
    #[tokio::test]
    async fn stop_all_stops_pending_and_reports_the_edge_pending() {
        let (_d, e) = engine(8).await;
        e.store
            .put(&share("p", 1, ShareState::Pending, Access::Public))
            .await
            .unwrap();
        e.store
            .put(&share("l", 2, ShareState::Live, Access::Public))
            .await
            .unwrap();
        let o = e.stop_all().await.unwrap();
        assert_eq!(o.stopped, 2);
        assert!(o.edge_pending.is_some());
        assert!(e.mine().await.unwrap().is_empty());
        assert!(e.store.stop_all_pending().await.unwrap().is_some());
    }

    /// M8: a pending share goes live with the lifetime the owner approved.
    #[tokio::test]
    async fn pending_share_keeps_the_approved_expiry() {
        let (_d, e) = engine(8).await;
        let week = Expiry::D7.duration().as_millis() as u64;
        e.store.put_request("p", Some(week)).await.unwrap();
        let ms = e.store.request_expiry("p").await.unwrap().unwrap();
        let s = go_live(share("p", 1, ShareState::Pending, Access::Public), 100, ms);
        assert_eq!(
            (s.state, s.expires_ms),
            (ShareState::Live, Some(100 + week))
        );
    }

    /// M9: after a restart live shares are routed again; a password share without its hash is
    /// stopped instead of serving 401 to everyone.
    #[tokio::test]
    async fn restore_remounts_live_shares_and_stops_hashless_password_shares() {
        let (_d, e) = engine(8).await;
        put_approved(&e, &share("a", 1, ShareState::Live, Access::Password)).await;
        e.store.put_secret("a", "$argon2id$x").await.unwrap();
        put_approved(&e, &share("b", 2, ShareState::Live, Access::Password)).await;
        e.restore().await;
        assert!(matches!(
            e.table.lookup("a.sky.tun.zip", "/"),
            Lookup::Found(m, _) if m.share == "a"
        ));
        assert!(!matches!(
            e.table.lookup("b.sky.tun.zip", "/"),
            Lookup::Found(..)
        ));
        let b = e.store.get("b").await.unwrap().unwrap();
        assert_eq!(b.state, ShareState::Stopped);
    }

    /// m6: the `max_live` count and the reservation are one step.
    #[tokio::test]
    async fn max_live_reservations_are_counted() {
        let (_d, e) = engine(2).await;
        e.store
            .put(&share("l", 1, ShareState::Live, Access::Public))
            .await
            .unwrap();
        e.reserve().await.unwrap();
        assert!(
            e.reserve()
                .await
                .unwrap_err()
                .to_string()
                .contains("max_live")
        );
    }

    /// M1 after a restart: a dir share is mounted from the pin stored at publish; a folder
    /// swapped while the engine was down, a root inside this engine's own data dir, or a share
    /// without a pin stops (`source_gone`) instead of being pinned again.
    #[tokio::test]
    async fn restore_mounts_dirs_from_the_stored_pin_and_stops_swapped_roots() {
        let (data, e) = engine(8).await;
        let tmp = tempfile::Builder::new().prefix("share").tempdir().unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        let (kept, swapped) = (tmp.path().join("kept"), tmp.path().join("swapped"));
        let inside = data.path().join("site");
        for d in [&kept, &swapped, &inside, &elsewhere] {
            std::fs::create_dir_all(d).unwrap();
        }
        let dir_share = |id: &str, root: &std::path::Path| Share {
            source: Source::Dir(root.to_str().unwrap().into()),
            ..share(id, 1, ShareState::Live, Access::Public)
        };
        for (id, root) in [("a", &kept), ("b", &swapped), ("c", &inside)] {
            put_approved(&e, &dir_share(id, root)).await;
            // `c` was pinned against another data dir (the platform default, say).
            let pin = sources::pin_root(root.to_str().unwrap(), &elsewhere, None).unwrap();
            e.store.put_pin(id, &pin).await.unwrap();
        }
        put_approved(&e, &dir_share("d", &kept)).await;
        std::fs::rename(&swapped, tmp.path().join("old")).unwrap();
        std::fs::create_dir(&swapped).unwrap();

        e.restore().await;
        let Lookup::Found(m, _) = e.table.lookup("a.sky.tun.zip", "/") else {
            panic!("a is not routed");
        };
        assert!(m.dir.is_some());
        assert_eq!(m.dir, e.store.pin("a").await.unwrap());
        for id in ["b", "c", "d"] {
            assert!(
                !matches!(
                    e.table.lookup(&format!("{id}.sky.tun.zip"), "/"),
                    Lookup::Found(..)
                ),
                "{id} is routed"
            );
            let s = e.store.get(id).await.unwrap().unwrap();
            assert_eq!(
                (s.state, s.stopped_by),
                (ShareState::Stopped, Some(StoppedBy::SourceGone)),
                "{id}"
            );
            assert!(
                e.store.pin(id).await.unwrap().is_none(),
                "{id}'s pin is forgotten"
            );
        }
    }

    fn test_info() -> Info {
        Info {
            v: 1,
            edge: "theuth-share-edge/0.1.0".into(),
            domain: "tun.zip".into(),
            edge_id: share_proto::SecretKey::from_bytes(&[7; 32]).public(),
            now_ms: platform::time::now_ms(),
            min_client: "0.0.1".into(),
            admission: share_proto::Admission::Open,
            terms_url: "https://tun.zip/terms".into(),
            terms_rev: "2026-11-23".into(),
            abuse_url: String::new(),
            full: false,
            sig_algs: Vec::new(),
            edge_pq_binding: None,
        }
    }

    fn test_welcome(names: &[(&str, NameState)]) -> Welcome {
        Welcome {
            v: 1,
            now_ms: platform::time::now_ms(),
            min_client: "0.0.1".into(),
            mesh: share_proto::SecretKey::from_bytes(&[1; 32]).public(),
            names: names
                .iter()
                .map(|(n, state)| NameInfo {
                    name: (*n).into(),
                    kind: NameKind::Random,
                    state: *state,
                    ca: None,
                    spki: None,
                    not_after: None,
                    queue: None,
                    transfer_to: None,
                    transfer_until_ms: None,
                })
                .collect(),
            routes: vec![],
            revoked: vec![],
            stop_all_ms: None,
            domain: "tun.zip".into(),
            limits: share_proto::WelcomeLimits::default(),
            terms_url: String::new(),
            abuse_url: String::new(),
            terms_rev: "2026-11-23".into(),
            terms_ok: true,
            full: false,
            retire: None,
            throttled: false,
        }
    }

    /// An edge serving `GET /v1/info`.
    fn info_edge() -> Control {
        let app = axum::Router::new().route(
            share_proto::paths::INFO,
            axum::routing::get(|| async { axum::Json(test_info()) }),
        );
        Control::new(crate::edge::tests::FakeConn::new(app))
    }

    /// E2E1 finding 4: a control call never goes out on a connection the edge closed (after
    /// Stop all); one that fails at the transport drops the link and is tried once more after
    /// the redial.
    #[tokio::test]
    async fn control_calls_redial_a_closed_connection() {
        let (_d, e) = engine(8).await;
        let (info, welcome) = (test_info(), test_welcome(&[]));
        let closed = Control::new(crate::edge::tests::FakeConn::new(axum::Router::new()));
        closed.close();
        for stale in [closed, Control::new(crate::edge::tests::FakeConn::dead())] {
            e.welcome(&stale, &info, &welcome).await;
            // The state machine's redial, here by hand.
            let redial = tokio::spawn({
                let (e, info, welcome) = (e.clone(), info.clone(), welcome.clone());
                async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    e.welcome(&info_edge(), &info, &welcome).await;
                }
            });
            let got = tokio::time::timeout(
                Duration::from_secs(5),
                e.with_control(|c, _| async move { c.info().await }),
            )
            .await
            .expect("answers after the redial")
            .unwrap();
            assert_eq!(got.domain, "tun.zip");
            assert!(!e.link.lock().as_ref().unwrap().control.is_closed());
            redial.await.unwrap();
        }
    }

    /// E2E1 finding 8: terms are checked against the edge's current revision before the owner
    /// is asked; a held name (or a requested one) needs no fresh allocation and no terms.
    #[tokio::test]
    async fn publish_precheck_refuses_unaccepted_terms_before_the_ask() {
        let (_d, e) = engine(8).await;
        let info = test_info();
        assert!(
            e.publish_precheck(None)
                .await
                .unwrap_err()
                .to_string()
                .contains("Public sharing is off")
        );
        e.store.set_enabled(true).await.unwrap();
        e.welcome(&info_edge(), &info, &test_welcome(&[])).await;
        let err = e.publish_precheck(None).await.unwrap_err().to_string();
        assert!(
            err.contains(
                "accept the terms of tun.zip first (https://tun.zip/terms, revision 2026-11-23)"
            ),
            "{err}"
        );
        e.publish_precheck(Some("sky")).await.unwrap();
        e.store
            .set_terms_rev(&info.edge_id.to_string(), "2026-01-01")
            .await
            .unwrap();
        assert!(
            e.publish_precheck(None).await.is_err(),
            "an older revision is not enough"
        );
        e.store
            .set_terms_rev(&info.edge_id.to_string(), "2026-11-23")
            .await
            .unwrap();
        e.publish_precheck(None).await.unwrap();

        let (_d2, e2) = engine(8).await;
        e2.store.set_enabled(true).await.unwrap();
        e2.welcome(
            &info_edge(),
            &info,
            &test_welcome(&[("sky", NameState::Allocated)]),
        )
        .await;
        e2.publish_precheck(None).await.unwrap();
    }

    /// TERMS-FIRST: reserving a name with the edge's terms not accepted answers the terms
    /// refusal the desktop parses and never takes the owner's consent (no card is raised);
    /// accepting under the domain the refusal names (what the desktop sends) is enough.
    #[tokio::test]
    async fn reserve_refuses_unaccepted_terms_before_the_consent() {
        let (_d, e) = engine(8).await;
        let info = test_info();
        e.store.set_enabled(true).await.unwrap();
        e.welcome(&info_edge(), &info, &test_welcome(&[])).await;
        let asked = std::sync::atomic::AtomicU32::new(0);
        let ask = || async {
            asked.fetch_add(1, Ordering::SeqCst);
            Ok(Consent::test())
        };
        let err = format!(
            "{:#}",
            crate::names::reserve(&e, "sky", ask).await.unwrap_err()
        );
        assert!(
            err.contains(
                "accept the terms of tun.zip first (https://tun.zip/terms, revision 2026-11-23)"
            ),
            "{err}"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 0, "no consent is asked for");
        assert_eq!(
            e.edge_terms().await.unwrap(),
            Some(EdgeTerms {
                edge: info.edge_id.to_string(),
                domain: "tun.zip".into(),
                url: "https://tun.zip/terms".into(),
                rev: "2026-11-23".into(),
                accepted: false,
            })
        );

        e.accept_terms("tun.zip", "2026-11-23", &Consent::test())
            .await
            .unwrap();
        assert!(e.edge_terms().await.unwrap().unwrap().accepted);
        e.terms_precheck().await.unwrap();
        // Past the terms the consent is taken, then the claim goes to the edge (this fake one
        // serves only `/v1/info`, so the claim itself fails).
        assert!(crate::names::reserve(&e, "sky", ask).await.is_err());
        assert_eq!(asked.load(Ordering::SeqCst), 1);

        e.store.set_enabled(false).await.unwrap();
        assert_eq!(
            e.edge_terms().await.unwrap(),
            None,
            "nothing dials while sharing is off"
        );
    }

    /// TERMS-FIRST: the owner's own press stands for consent only from a connection that is
    /// neither a guest nor the internal peer (MCP console, ACP half, TUI, forwarded calls).
    #[tokio::test]
    async fn only_the_owners_client_presses_without_a_card() {
        let ext = |p: Option<rpc_core::RpcPeer>| {
            let mut x = jsonrpsee::Extensions::new();
            if let Some(p) = p {
                x.insert(p);
            }
            x
        };
        let (ui, _g) = rpc_core::RpcPeer::open();
        let (device, _g2) = rpc_core::RpcPeer::open_remote();
        let (guest, _g3) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
        let c = Consent::of_press(&ext(Some(ui))).expect("the owner's desktop socket presses");
        assert_eq!(c.approved_by().surface, PRESS);
        assert!(!c.approved_by().approval_id.is_empty());
        assert!(Consent::of_press(&ext(Some(device))).is_some());
        assert!(Consent::of_press(&ext(Some(rpc_core::RpcPeer::internal()))).is_none());
        assert!(Consent::of_press(&ext(Some(guest))).is_none());
        assert!(Consent::of_press(&ext(None)).is_none());
        // Not a press: the human-only row is raised (none runs here, so the ask itself fails).
        let err = Consent::press_or_ask(
            &ext(Some(rpc_core::RpcPeer::internal())),
            "share_names_reserve",
            serde_json::json!({ "name": "sky" }),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("share_names_reserve: no approval service is running"),
            "{err}"
        );
    }

    /// TERMS-FIRST: the agent's tool path never takes a press; it acts only inside the
    /// registry's human-only approval (`HUMAN_ONLY`), and outside one it refuses.
    #[tokio::test]
    async fn the_agent_publish_tool_still_needs_the_approval_row() {
        use ::tools::Tool as _;
        const { assert!(crate::tools::SharePublishTool::HUMAN_ONLY) };
        let (d, e) = engine(8).await;
        e.store.set_enabled(true).await.unwrap();
        let tool = crate::tools::SharePublishTool::new(e.clone());
        let cx = ::tools::ToolCx {
            session: runtime::SessionId::new(),
            call_id: "c".into(),
            quiet: false,
            resources: ::tools::SessionResources::durable_arc(d.path()),
            cancel: ::tools::CancellationToken::new(),
            promote_after: None,
        };
        let args = serde_json::from_value(serde_json::json!({"source": {"port": 5173}})).unwrap();
        let out = tool.call(args, cx).await.unwrap();
        assert!(out.is_error, "{out:?}");
        assert!(e.list().await.unwrap().is_empty());
    }

    /// A name key that is minted only when `release` is notified (the vault settle).
    struct SlowKeys {
        key: keys::NameKey,
        release: tokio::sync::Notify,
        made: Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl NameKeyStore for SlowKeys {
        async fn get(&self, _: &str, _: &str) -> anyhow::Result<Option<keys::NameKey>> {
            Ok(self.made.lock().then(|| self.key.clone()))
        }
        async fn create(
            &self,
            _: &str,
            _: &str,
            _: keys::NameKey,
        ) -> anyhow::Result<keys::NameKey> {
            self.release.notified().await;
            *self.made.lock() = true;
            Ok(self.key.clone())
        }
    }

    /// E2E1 finding 9: a cold publish (the name key still settling) answers `pending` within
    /// [`PUBLISH_CERT_WAIT`], and the share goes live by itself once the certificate step ends.
    #[tokio::test]
    async fn cold_publish_answers_pending_promptly_and_goes_live_later() {
        use axum::routing::{get, post};

        let (key_pem, csr_der) = keys::name_key("sky", "tun.zip").unwrap();
        let chain = {
            let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
            let p = rcgen::CertificateParams::new(keys::sans("sky", "tun.zip")).unwrap();
            share_proto::CertChain {
                chain_pem: p.self_signed(&key).unwrap().pem(),
                not_after: u64::MAX / 2,
            }
        };
        let (c1, c2) = (chain.clone(), chain);
        let app = axum::Router::new()
            .route(
                &share_proto::paths::name_csr("sky", false),
                post(move || async move { axum::Json(c1) }),
            )
            .route(
                &share_proto::paths::name_cert("sky"),
                get(move || async move { axum::Json(c2) }),
            );
        let slow = Arc::new(SlowKeys {
            key: keys::NameKey {
                r#gen: 1,
                key_pem,
                csr_der,
            },
            release: tokio::sync::Notify::new(),
            made: Mutex::new(false),
        });
        let (_d, e) = engine_with(8, Some(slow.clone() as Arc<dyn NameKeyStore>)).await;
        e.store.set_enabled(true).await.unwrap();
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        e.welcome(
            &control,
            &test_info(),
            &test_welcome(&[("sky", NameState::Allocated)]),
        )
        .await;
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plan = Plan {
            source: Source::Port(upstream.local_addr().unwrap().port()),
            label: Some("app".into()),
            name: None,
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };
        let started = tokio::time::Instant::now();
        let p = e
            .publish(plan, CallOrigin::Settings, Consent::test())
            .await
            .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(p.share.state, ShareState::Pending);
        assert_eq!(p.pending, Some(PendingCert::default()));

        slow.release.notify_one();
        let live = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = e.store.get(&p.share.id).await.unwrap().unwrap();
                if s.state == ShareState::Live {
                    break s;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the share goes live once the certificate step ends");
        assert!(live.expires_ms.is_some());
        assert!(
            e.store.locally_approved(&live).await.unwrap(),
            "the local approval moved with the expiry"
        );
        assert!(e.certs.lookup("app.sky.tun.zip").is_some());
        assert!(matches!(
            e.table.lookup("app.sky.tun.zip", "/"),
            Lookup::Found(..)
        ));
    }

    /// FIX4 #1: a `shares` row naming this engine that arrived by replication (no local approval
    /// record), or whose approved host/source was altered elsewhere, is never mounted and is
    /// reported; with the switch off nothing mounts either.
    #[tokio::test]
    async fn replicated_rows_without_a_local_approval_stay_unmounted() {
        let (_d, e) = engine(8).await;
        e.store.set_enabled(true).await.unwrap();
        let foreign = share("r", 1, ShareState::Live, Access::Public);
        e.store.put(&foreign).await.unwrap();
        put_approved(&e, &share("a", 2, ShareState::Live, Access::Public)).await;
        let altered = share("x", 3, ShareState::Live, Access::Public);
        put_approved(&e, &altered).await;
        sqlx::query("UPDATE shares SET source = ? WHERE id = 'x'")
            .bind(serde_json::to_string(&Source::Port(22)).unwrap())
            .execute(e.store.pool())
            .await
            .unwrap();
        e.restore().await;
        let routed = |id: &str| {
            matches!(
                e.table.lookup(&format!("{id}.sky.tun.zip"), "/"),
                Lookup::Found(..)
            )
        };
        assert!(routed("a"));
        assert!(!routed("r"), "replicated row mounted");
        assert!(!routed("x"), "altered row mounted");
        assert_eq!(e.unmounted(), vec!["r".to_owned(), "x".to_owned()]);
        assert_eq!(
            e.store.get("r").await.unwrap().unwrap().state,
            ShareState::Live,
            "left as is"
        );
        // Offline → Live at a welcome goes through the same gate.
        e.store
            .put(&share("o", 4, ShareState::Offline, Access::Public))
            .await
            .unwrap();
        e.welcome(&info_edge(), &test_info(), &test_welcome(&[]))
            .await;
        assert_eq!(
            e.store.get("o").await.unwrap().unwrap().state,
            ShareState::Offline
        );
        assert!(!routed("o"));

        e.table.remove("a");
        e.store.set_enabled(false).await.unwrap();
        e.restore().await;
        assert!(!routed("a"), "mounted with the switch off");
    }

    /// FIX4 #10 (§7.4): a restart stops this engine's shares except those created from
    /// Settings under a reserved name the mesh holds; an expired one stops as `expiry`.
    #[tokio::test]
    async fn start_stops_shares_except_reserved_settings_ones() {
        let (_d, e) = engine(8).await;
        e.store
            .put_name("x", "tun.zip", "sky", NameKind::Reserved)
            .await
            .unwrap();
        let call = Share {
            created_by: CreatedBy::Call {
                session: "s".into(),
                call_id: "c".into(),
            },
            ..share("c", 1, ShareState::Live, Access::Public)
        };
        let random_name = Share {
            host: "z.other.tun.zip".into(),
            ..share("z", 2, ShareState::Live, Access::Public)
        };
        let expired = Share {
            expires_ms: Some(5),
            ..share("e", 3, ShareState::Live, Access::Public)
        };
        let kept = share("k", 4, ShareState::Live, Access::Public);
        for s in [&call, &random_name, &expired, &kept] {
            put_approved(&e, s).await;
        }
        e.start().await.unwrap();
        for (id, want) in [
            ("c", (ShareState::Stopped, Some(StoppedBy::User))),
            ("z", (ShareState::Stopped, Some(StoppedBy::User))),
            ("e", (ShareState::Stopped, Some(StoppedBy::Expiry))),
            ("k", (ShareState::Live, None)),
        ] {
            let s = e.store.get(id).await.unwrap().unwrap();
            assert_eq!((s.state, s.stopped_by), want, "{id}");
        }
        assert!(matches!(
            e.table.lookup("k.sky.tun.zip", "/"),
            Lookup::Found(..)
        ));
    }

    /// FIX4 #6: an approval given before a Stop all (or with the switch turned off since) does
    /// not publish.
    #[tokio::test]
    async fn publish_refused_after_stop_all_or_switch_off() {
        let (_d, e) = engine(8).await;
        e.store.set_enabled(true).await.unwrap();
        let plan = || Plan {
            source: Source::Port(5173),
            label: Some("app".into()),
            name: None,
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };
        let asked = platform::time::now_ms();
        e.store.stop_all_at(asked + 10).await.unwrap();
        let err = e
            .publish(plan(), CallOrigin::Settings, Consent::test_asked_at(asked))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Stop all was pressed"), "{err}");
        e.store.set_enabled(false).await.unwrap();
        let err = e
            .publish(
                plan(),
                CallOrigin::Settings,
                Consent::test_asked_at(asked + 20),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Public sharing is off"), "{err}");
    }

    /// FIX4 #3: Stop all from a detached engine whose edge client runs waits for the attach
    /// and sends `POST /v1/mesh/stop` on it.
    #[tokio::test]
    async fn stop_all_attaches_first_when_detached() {
        let (_d, e) = engine(8).await;
        e.client.store(true, Ordering::SeqCst);
        let app = axum::Router::new().route(
            share_proto::paths::MESH_STOP,
            axum::routing::post(|| async { axum::Json(share_proto::StopAll { stop_all_ms: 1 }) }),
        );
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        let redial = tokio::spawn({
            let e = e.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                e.welcome(&control, &test_info(), &test_welcome(&[])).await;
            }
        });
        let o = tokio::time::timeout(Duration::from_secs(5), e.stop_all())
            .await
            .expect("bounded")
            .unwrap();
        assert_eq!(o.edge_pending, None);
        assert!(e.store.stop_all_pending().await.unwrap().is_none());
        redial.await.unwrap();
    }

    /// A fake edge's name endpoints: every check, claim and release it saw; a claim of
    /// `taken1` answers `name_taken`.
    #[derive(Default)]
    struct NameEdge {
        checks: Mutex<Vec<String>>,
        claims: Mutex<Vec<String>>,
        released: Mutex<Vec<String>>,
    }

    fn name_edge(edge: &Arc<NameEdge>) -> Control {
        use axum::extract::Path;
        use axum::response::IntoResponse as _;
        use axum::routing::{get, post};

        let (claim, check, release) = (edge.clone(), edge.clone(), edge.clone());
        let app = axum::Router::new()
            .route(
                share_proto::paths::NAMES,
                post(
                    move |axum::Json(b): axum::Json<serde_json::Value>| async move {
                        let name = b["name"].as_str().unwrap().to_owned();
                        claim.claims.lock().push(name.clone());
                        if name == "taken1" {
                            let b = share_proto::ErrorBody::new(ErrorCode::NameTaken);
                            return (axum::http::StatusCode::CONFLICT, axum::Json(b))
                                .into_response();
                        }
                        axum::Json(share_proto::NameGranted { name }).into_response()
                    },
                ),
            )
            .route(
                share_proto::paths::NAME,
                get(move |Path(n): Path<String>| async move {
                    check.checks.lock().push(n);
                    axum::Json(share_proto::NameAvailability {
                        available: true,
                        reason: None,
                        reclaim_after_ms: None,
                    })
                })
                .delete(move |Path(n): Path<String>| async move {
                    release.released.lock().push(n.clone());
                    axum::Json(share_proto::NameReleased {
                        name: n,
                        reclaim_after_ms: 1,
                    })
                }),
            );
        Control::new(crate::edge::tests::FakeConn::new(app))
    }

    /// FIX5 R2: the card's URL is known before the ask, but nothing is claimed for it: a held
    /// name is used as is; a first publish draws its random name locally (read-only check).
    /// After the approval the publish claims exactly the shown name, fails without claiming
    /// anything when it was taken meanwhile (FIX6 N3), and gives the claimed name back when it
    /// then fails (or is dropped).
    #[tokio::test]
    async fn preview_claims_nothing_and_a_failed_publish_gives_its_claim_back() {
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plan = Plan {
            source: Source::Port(upstream.local_addr().unwrap().port()),
            label: Some("app".into()),
            name: None,
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };

        let (_d, e) = engine(8).await;
        e.welcome(
            &info_edge(),
            &test_info(),
            &test_welcome(&[("sky", NameState::Valid)]),
        )
        .await;
        let p = e.publish_preview(&plan).await.unwrap();
        assert_eq!(
            p,
            PublishPreview {
                name: "sky".into(),
                url: "https://app.sky.tun.zip/".into(),
                drawn: false
            }
        );

        let edge = Arc::new(NameEdge::default());
        let (_d2, e2) = engine(8).await;
        e2.store.set_enabled(true).await.unwrap();
        let info = test_info();
        e2.store
            .set_terms_rev(&info.edge_id.to_string(), &info.terms_rev)
            .await
            .unwrap();
        e2.welcome(&name_edge(&edge), &info, &test_welcome(&[]))
            .await;
        let p = e2.publish_preview(&plan).await.unwrap();
        assert!(p.drawn);
        assert_eq!(p.url, format!("https://app.{}.tun.zip/", p.name));
        assert_eq!(
            *edge.checks.lock(),
            vec![p.name.clone()],
            "checked read-only"
        );
        assert!(
            edge.claims.lock().is_empty(),
            "nothing claimed before the approval"
        );

        // Approved, but the shown name was taken meanwhile: the publish fails, claims nothing
        // and never publishes a URL other than the one the card showed.
        let shown = PublishPreview {
            name: "taken1".into(),
            url: "https://app.taken1.tun.zip/".into(),
            drawn: true,
        };
        let err = e2
            .publish_previewed(plan.clone(), CallOrigin::Settings, Consent::test(), shown)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), NAME_TAKEN_MEANWHILE);
        assert_eq!(
            *edge.claims.lock(),
            vec!["taken1".to_owned()],
            "no fresh draw"
        );
        assert!(e2.fresh.lock().is_empty());
        assert!(
            e2.store
                .list(platform::time::now_ms())
                .await
                .unwrap()
                .is_empty()
        );

        // The shown name claimed, the publish then fails (this engine has no name keys): the
        // claim is given back.
        let shown = PublishPreview {
            name: "free1".into(),
            url: "https://app.free1.tun.zip/".into(),
            drawn: true,
        };
        let err = e2
            .publish_previewed(plan, CallOrigin::Settings, Consent::test(), shown)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("name keys"), "{err:#}");
        assert_eq!(
            *edge.claims.lock(),
            vec!["taken1".to_owned(), "free1".to_owned()]
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while *edge.released.lock() != vec!["free1".to_owned()] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the claimed name is released");
        assert!(!e2.fresh.lock().contains("free1"));

        // A publish dropped after its claim releases it the same way.
        e2.fresh.lock().insert("dropped".into());
        drop(Claim {
            engine: Arc::downgrade(&e2),
            name: Some("dropped".into()),
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !edge.released.lock().contains(&"dropped".to_owned()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a dropped claim is released");
        assert!(!e2.fresh.lock().contains("dropped"));
    }

    /// LAUNCH-CLIENT: the tool path's card preview (`share_publish` called by the model). The
    /// preview names the URL and claims nothing; a denied card never claims; the approved call
    /// claims exactly the shown name, fails with `NAME_TAKEN_MEANWHILE` when it was taken, and
    /// refuses an expired or missing preview without claiming.
    #[tokio::test]
    async fn tool_preview_binds_the_call_to_the_shown_name() {
        use crate::tools::SharePublishTool;
        use ::tools::Tool as _;
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = upstream.local_addr().unwrap().port();
        let edge = Arc::new(NameEdge::default());
        let (d, e) = engine(8).await;
        e.store.set_enabled(true).await.unwrap();
        let info = test_info();
        e.store
            .set_terms_rev(&info.edge_id.to_string(), &info.terms_rev)
            .await
            .unwrap();
        e.welcome(&name_edge(&edge), &info, &test_welcome(&[]))
            .await;
        let tool = SharePublishTool::new(e.clone());
        let session = runtime::SessionId::new();
        let args = || -> crate::tools::PublishArgs {
            serde_json::from_value(serde_json::json!({"source": {"port": port}, "label": "app"}))
                .unwrap()
        };
        let preview = |call_id: &str| ::tools::PreviewCx {
            session,
            call_id: call_id.into(),
        };
        let cx = |call_id: &str| ::tools::ToolCx {
            session,
            call_id: call_id.into(),
            quiet: false,
            resources: ::tools::SessionResources::durable_arc(d.path()),
            cancel: ::tools::CancellationToken::new(),
            promote_after: None,
        };
        let approved = || {
            Some(::tools::Approved {
                id: ::tools::ApprovalId(uuid::Uuid::now_v7()),
                surface: "owner",
            })
        };

        // Shown, then denied: the call never runs and nothing is claimed.
        let card = tool
            .approval_preview(args(), preview("denied"))
            .await
            .unwrap()
            .unwrap();
        let name = card["name"].as_str().unwrap().to_owned();
        assert_eq!(card["url"], format!("https://app.{name}.tun.zip/"));
        assert_eq!(card["label"], "app");
        assert_eq!(*edge.checks.lock(), vec![name], "checked read-only");
        assert!(
            edge.claims.lock().is_empty(),
            "nothing claimed for the card"
        );

        // Shown, approved: the call claims exactly that name (then fails: no name keys).
        let card = tool
            .approval_preview(args(), preview("ok"))
            .await
            .unwrap()
            .unwrap();
        let shown = card["name"].as_str().unwrap().to_owned();
        let out = ::tools::approval::approved_scope(approved(), tool.call(args(), cx("ok")))
            .await
            .unwrap();
        assert!(out.content.contains("name keys"), "{out:?}");
        assert_eq!(
            *edge.claims.lock(),
            vec![shown.clone()],
            "the shown name, no other"
        );
        assert!(
            !tool.shown.lock().contains_key(&(session, "ok".into())),
            "taken once"
        );

        // The shown name was taken meanwhile: refused, no fresh draw.
        tool.approval_preview(args(), preview("taken"))
            .await
            .unwrap();
        tool.shown
            .lock()
            .get_mut(&(session, "taken".into()))
            .unwrap()
            .preview
            .name = "taken1".into();
        let out = ::tools::approval::approved_scope(approved(), tool.call(args(), cx("taken")))
            .await
            .unwrap();
        assert_eq!(
            out.content,
            format!("share_publish: {NAME_TAKEN_MEANWHILE}")
        );
        assert_eq!(*edge.claims.lock(), vec![shown.clone(), "taken1".into()]);

        // An expired preview, or none at all: refused before any claim.
        tool.approval_preview(args(), preview("old")).await.unwrap();
        tool.shown
            .lock()
            .get_mut(&(session, "old".into()))
            .unwrap()
            .until = std::time::Instant::now();
        for id in ["old", "never"] {
            let out = ::tools::approval::approved_scope(approved(), tool.call(args(), cx(id)))
                .await
                .unwrap();
            assert!(out.content.contains("expired"), "{out:?}");
        }
        assert_eq!(*edge.claims.lock(), vec![shown, "taken1".into()]);
        assert!(
            e.store
                .list(platform::time::now_ms())
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// FIX6 N4: an unused claim is released only when no share of the family that is not
    /// stopped uses the name (another engine's replicated row included), and never when the
    /// shares cannot be read.
    #[tokio::test]
    async fn release_unused_keeps_names_in_use_or_in_doubt() {
        let edge = Arc::new(NameEdge::default());
        let (_d, e) = engine(8).await;
        e.welcome(&name_edge(&edge), &test_info(), &test_welcome(&[]))
            .await;
        let other = Share {
            engine: "other".into(),
            host: "app.busy.tun.zip".into(),
            ..share("o", 1, ShareState::Live, Access::Public)
        };
        e.store.put(&other).await.unwrap();
        let stopped = Share {
            host: "gone.tun.zip".into(),
            state: ShareState::Stopped,
            stopped_ms: Some(platform::time::now_ms()),
            stopped_by: Some(StoppedBy::User),
            ..share("s", 2, ShareState::Live, Access::Public)
        };
        e.store.put(&stopped).await.unwrap();
        for n in ["busy", "gone", "doubt"] {
            e.fresh.lock().insert(n.into());
        }

        e.release_unused("busy").await;
        e.release_unused("gone").await;
        assert_eq!(*edge.released.lock(), vec!["gone".to_owned()]);
        assert!(e.fresh.lock().contains("busy"));

        sqlx::query("DROP TABLE shares")
            .execute(e.store.pool())
            .await
            .unwrap();
        e.release_unused("doubt").await;
        assert_eq!(
            *edge.released.lock(),
            vec!["gone".to_owned()],
            "released in doubt"
        );
        assert!(e.fresh.lock().contains("doubt"));
    }

    /// FIX6 N2: a store error in the mount check decides nothing: the tick keeps a routed share
    /// routed, and a restore leaves an unmounted one unmounted (and unreported).
    #[tokio::test]
    async fn a_store_error_leaves_mounts_as_they_are() {
        let (_d, e) = engine(8).await;
        put_approved(&e, &share("x", 1, ShareState::Live, Access::Public)).await;
        e.restore().await;
        assert!(e.table.routes("x"));
        put_approved(&e, &share("y", 2, ShareState::Live, Access::Public)).await;

        sqlx::query("DROP TABLE share_approvals")
            .execute(e.store.pool())
            .await
            .unwrap();
        e.expire().await;
        assert!(e.table.routes("x"), "unrouted on a store error");
        e.restore().await;
        assert!(e.table.routes("x"));
        assert!(!e.table.routes("y"), "mounted without a readable approval");
        assert!(e.unmounted().is_empty());
    }

    /// FIX5 R4: the local approval binds the expiry: a replicated edit extending it unbinds the
    /// row, and the next tick takes the routed share out of the table.
    #[tokio::test]
    async fn an_extended_expiry_unbinds_the_local_approval() {
        let (_d, e) = engine(8).await;
        let mut s = share("x", 1, ShareState::Live, Access::Public);
        s.expires_ms = Some(platform::time::now_ms() + 3_600_000);
        put_approved(&e, &s).await;
        e.restore().await;
        assert!(e.table.routes("x"));

        let mut longer = s.clone();
        longer.expires_ms = Some(s.expires_ms.unwrap() + 30 * 86_400_000);
        e.store.put(&longer).await.unwrap();
        assert!(!e.store.locally_approved(&longer).await.unwrap());
        e.expire().await;
        assert!(!e.table.routes("x"));
        assert_eq!(e.unmounted(), vec!["x".to_owned()]);
        e.restore().await;
        assert!(!e.table.routes("x"), "nor does a restore remount it");
    }

    #[test]
    fn name_host_of_strips_the_label() {
        assert_eq!(name_host_of("app.sky.tun.zip", "tun.zip"), "sky.tun.zip");
        assert_eq!(name_host_of("sky.tun.zip", "tun.zip"), "sky.tun.zip");
    }

    /// 210 live bug: a name reserved on the attached link is the publish's name, asked for or
    /// not, and no random name is claimed. The reserve's `hello` brings the link's welcome up
    /// to date; a welcome older than the claim alone is covered by the `share_names` row.
    #[tokio::test]
    async fn a_name_reserved_on_the_live_link_is_held_for_publishes() {
        use axum::extract::Path;
        use axum::routing::{post, put};

        let delegation = Arc::new(crate::edge::SelfHolder {
            mesh_key: share_proto::SecretKey::from_bytes(&[1; 32]),
            mesh_pq_key: None,
            engine: share_proto::SecretKey::from_bytes(&[2; 32]).public(),
        });
        let (_d, e) = engine_full(8, None, Some(delegation)).await;
        e.store.set_enabled(true).await.unwrap();
        let info = test_info();
        e.store
            .set_terms_rev(&info.edge_id.to_string(), &info.terms_rev)
            .await
            .unwrap();
        let held = Arc::new(Mutex::new(Vec::<String>::new()));
        let randoms = Arc::new(AtomicU32::new(0));
        let (h1, h2, r) = (held.clone(), held.clone(), randoms.clone());
        let app = axum::Router::new()
            .route(
                share_proto::paths::HELLO,
                post(move || async move {
                    let names: Vec<(String, NameState)> = h1
                        .lock()
                        .iter()
                        .map(|n| (n.clone(), NameState::Allocated))
                        .collect();
                    let names: Vec<(&str, NameState)> =
                        names.iter().map(|(n, s)| (n.as_str(), *s)).collect();
                    axum::Json(test_welcome(&names))
                }),
            )
            .route(
                share_proto::paths::NAME,
                put(move |Path(n): Path<String>| async move {
                    h2.lock().push(n.clone());
                    axum::Json(share_proto::NameGranted { name: n })
                }),
            )
            .route(
                share_proto::paths::NAMES,
                post(move || async move {
                    r.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::FORBIDDEN
                }),
            );
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        e.welcome(&control, &info, &test_welcome(&[])).await;
        crate::names::reserve(&e, "sky", || async { Ok(Consent::test()) })
            .await
            .unwrap();
        let listed = crate::names::held(&e, "sky").await.unwrap();
        assert_eq!(
            listed.state.as_deref(),
            Some("allocated"),
            "the welcome lists the claim"
        );

        let plan = |name: Option<&str>| Plan {
            source: Source::Port(1),
            label: Some("h3renow".into()),
            name: name.map(Into::into),
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };
        let sky = PublishPreview {
            name: "sky".into(),
            url: "https://h3renow.sky.tun.zip/".into(),
            drawn: false,
        };
        for stale in [false, true] {
            if stale {
                // The welcome of a session attached before the claim (what 2.26.1 kept).
                e.welcome(&control, &info, &test_welcome(&[])).await;
            }
            for want in [Some("sky"), None] {
                assert_eq!(
                    e.publish_preview(&plan(want)).await.unwrap(),
                    sky,
                    "{stale} {want:?}"
                );
                let link = e.live_link().unwrap();
                let (name, claimed) = e.pick_name(&link, want, None).await.unwrap();
                assert_eq!((name.as_str(), claimed), ("sky", false));
            }
        }
        assert_eq!(randoms.load(Ordering::SeqCst), 0, "never a random claim");

        // Another edge's row and a released row are not held here.
        e.store
            .put_name("other", "tun.zip", "abcdef", NameKind::Random)
            .await
            .unwrap();
        let sky_id = format!("{}/tun.zip/sky", info.edge_id);
        e.store.release_name(&sky_id, 1).await.unwrap();
        for want in ["abcdef", "sky"] {
            let err = e.publish_preview(&plan(Some(want))).await.unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("the mesh holds no name {want} at tun.zip")
            );
        }
    }

    /// 210-M1: switching the edge via `set_edge` aborts the old client, clears cached link/names,
    /// respawns the client with the new ticket (including invite) or stops it for `none`, and
    /// broadcasts `share.status@1` without restarting the engine.
    #[tokio::test]
    async fn set_edge_restarts_client_live_resets_caches_and_broadcasts_status() {
        use axum::response::IntoResponse;
        use axum::routing::{get, post, put};
        use std::convert::Infallible;
        use std::sync::atomic::AtomicU32;
        use tokio::sync::mpsc;

        #[derive(kameo::Actor)]
        struct StatusCollector(mpsc::UnboundedSender<ShareStatus>);
        impl kameo::message::Message<ShareStatus> for StatusCollector {
            type Reply = ();
            async fn handle(
                &mut self,
                msg: ShareStatus,
                _: &mut kameo::message::Context<Self, Self::Reply>,
            ) {
                let _ = self.0.send(msg);
            }
        }

        struct FakeEdge {
            key: share_proto::SecretKey,
            domain: &'static str,
            terms_rev: &'static str,
            expected_invite: Option<share_proto::Invite>,
            dials: AtomicU32,
            sse: Mutex<Vec<mpsc::Sender<Result<bytes::Bytes, Infallible>>>>,
        }

        struct MultiDialer {
            edges: Vec<Arc<FakeEdge>>,
        }

        #[async_trait::async_trait]
        impl EdgeDialer for MultiDialer {
            async fn dial(
                &self,
                addr: share_proto::EndpointAddr,
                _: &[&[u8]],
            ) -> anyhow::Result<Arc<dyn crate::edge::EdgeConn>> {
                let edge = self
                    .edges
                    .iter()
                    .find(|e| e.key.public() == addr.id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown edge {}", addr.id))?;
                edge.dials.fetch_add(1, Ordering::SeqCst);
                let info_edge = edge.clone();
                let hello_edge = edge.clone();
                let events_edge = edge.clone();
                let app = axum::Router::new()
                    .route(
                        share_proto::paths::INFO,
                        get(move || {
                            let edge = info_edge.clone();
                            async move {
                                axum::Json(Info {
                                    v: 1,
                                    edge: "theuth-share-edge/0.1.0".into(),
                                    domain: edge.domain.into(),
                                    edge_id: edge.key.public(),
                                    now_ms: platform::time::now_ms(),
                                    min_client: "0.0.1".into(),
                                    admission: share_proto::Admission::Open,
                                    terms_url: format!("https://{}/terms", edge.domain),
                                    terms_rev: edge.terms_rev.into(),
                                    abuse_url: String::new(),
                                    full: false,
                                    sig_algs: Vec::new(),
                                    edge_pq_binding: None,
                                })
                            }
                        }),
                    )
                    .route(
                        share_proto::paths::HELLO,
                        post(move |axum::Json(h): axum::Json<Hello>| {
                            let edge = hello_edge.clone();
                            async move {
                                assert_eq!(h.invite, edge.expected_invite);
                                let d = share_proto::Delegation::open(&h.delegation).unwrap();
                                axum::Json(Welcome {
                                    v: 1,
                                    now_ms: platform::time::now_ms(),
                                    min_client: "0.0.1".into(),
                                    mesh: d.mesh,
                                    names: vec![],
                                    routes: vec![],
                                    revoked: vec![],
                                    stop_all_ms: None,
                                    domain: edge.domain.into(),
                                    limits: share_proto::WelcomeLimits::default(),
                                    terms_url: format!("https://{}/terms", edge.domain),
                                    abuse_url: String::new(),
                                    terms_rev: edge.terms_rev.into(),
                                    terms_ok: true,
                                    full: false,
                                    retire: None,
                                    throttled: false,
                                })
                            }
                        }),
                    )
                    .route(
                        share_proto::paths::ROUTES,
                        put(|| async { http::StatusCode::NO_CONTENT }),
                    )
                    .route(
                        share_proto::paths::EVENTS,
                        get(move || {
                            let edge = events_edge.clone();
                            async move {
                                let (tx, rx) = mpsc::channel(8);
                                edge.sse.lock().push(tx);
                                let stream = futures::stream::unfold(rx, |mut rx| async move {
                                    rx.recv().await.map(|x| (x, rx))
                                });
                                (
                                    [(http::header::CONTENT_TYPE, "text/event-stream")],
                                    axum::body::Body::from_stream(stream),
                                )
                                    .into_response()
                            }
                        }),
                    );
                Ok(crate::edge::tests::FakeConn::new(app))
            }
        }

        let dir = tempfile::Builder::new().prefix("data").tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let (tx, mut status_rx) = mpsc::unbounded_channel();
        let collector = kameo::actor::Spawn::spawn(StatusCollector(tx));
        rt.subscribe::<StatusCollector, ShareStatus>(&collector)
            .await;

        let edge_a = Arc::new(FakeEdge {
            key: share_proto::SecretKey::from_bytes(&[0x11; 32]),
            domain: "alpha.example",
            terms_rev: "rev-a",
            expected_invite: None,
            dials: AtomicU32::new(0),
            sse: Mutex::new(Vec::new()),
        });
        let invite_b = share_proto::Invite([0x5a; 16]);
        let edge_b = Arc::new(FakeEdge {
            key: share_proto::SecretKey::from_bytes(&[0x22; 32]),
            domain: "beta.example",
            terms_rev: "rev-b",
            expected_invite: Some(invite_b),
            dials: AtomicU32::new(0),
            sse: Mutex::new(Vec::new()),
        });
        let ticket_a = share_proto::ShareEdgeTicket {
            addr: share_proto::EndpointAddr::new(edge_a.key.public()),
            invite: None,
        };
        let ticket_b = share_proto::ShareEdgeTicket {
            addr: share_proto::EndpointAddr::new(edge_b.key.public()),
            invite: Some(invite_b),
        };

        let store = Store::open(&dir.path().join("share.sqlite")).await.unwrap();
        store.set_enabled(true).await.unwrap();
        store
            .set_edge(&EdgeChoice::Ticket(Box::new(ticket_a.clone())))
            .await
            .unwrap();
        let hooks = Hooks {
            dialer: Some(Arc::new(MultiDialer {
                edges: vec![edge_a.clone(), edge_b.clone()],
            })),
            delegation: Some(Arc::new(crate::edge::SelfHolder {
                mesh_key: share_proto::SecretKey::from_bytes(&[1; 32]),
                mesh_pq_key: None,
                engine: share_proto::SecretKey::from_bytes(&[2; 32]).public(),
            })),
            name_keys: None,
            own_ports: Arc::new(OwnListeners),
            process: Arc::new(NotTheuth),
        };
        let e = Engine::new(
            ShareConfig::default(),
            store,
            dir.path().to_path_buf(),
            "me".into(),
            hooks,
            Some(rt),
        )
        .unwrap();
        e.start().await.unwrap();

        async fn wait_status(
            rx: &mut mpsc::UnboundedReceiver<ShareStatus>,
            pred: impl Fn(&ShareStatus) -> bool,
            what: &str,
        ) -> ShareStatus {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            while let Some(rem) = deadline.checked_duration_since(tokio::time::Instant::now()) {
                match tokio::time::timeout(rem, rx.recv()).await {
                    Ok(Some(s)) if pred(&s) => return s,
                    Ok(Some(_)) => continue,
                    Ok(None) => panic!("status channel closed while waiting for {what}"),
                    Err(_) => break,
                }
            }
            panic!("timed out waiting for share.status@1: {what}");
        }

        // 1. Attach to edge A via edge_terms, wait for Attached status, populate names_status cache.
        let terms_a = e.edge_terms().await.unwrap().unwrap();
        assert_eq!(terms_a.domain, "alpha.example");
        assert_eq!(terms_a.rev, "rev-a");
        assert!(e.client.load(Ordering::SeqCst));
        assert_eq!(edge_a.dials.load(Ordering::SeqCst), 1);
        wait_status(
            &mut status_rx,
            |s| s.state == EdgeState::Attached && s.domain.as_deref() == Some("alpha.example"),
            "Attached alpha.example",
        )
        .await;
        *e.names_status.lock() = Some((
            platform::time::now_ms(),
            edge_a.key.public().to_string(),
            "alpha.example".into(),
            vec![],
        ));

        // 2. Switch live to custom edge B (with invite).
        e.set_edge(
            &EdgeChoice::Ticket(Box::new(ticket_b.clone())),
            &Consent::test(),
        )
        .await
        .unwrap();
        assert!(e.live_link().is_none(), "old edge link cleared immediately");
        assert!(
            e.names_status.lock().is_none(),
            "names_status cache cleared"
        );
        assert!(e.client.load(Ordering::SeqCst), "new edge client spawned");

        let edge_b_id = edge_b.key.public().to_string();
        wait_status(
            &mut status_rx,
            |s| s.state == EdgeState::Idle && s.domain.is_none() && s.edge == edge_b_id,
            "Idle reset for edge B",
        )
        .await;

        // Trigger attach on edge B without restarting the Engine.
        let terms_b = e.edge_terms().await.unwrap().unwrap();
        assert_eq!(terms_b.domain, "beta.example");
        assert_eq!(terms_b.rev, "rev-b");
        assert_eq!(edge_b.dials.load(Ordering::SeqCst), 1);
        wait_status(
            &mut status_rx,
            |s| s.state == EdgeState::Attached && s.domain.as_deref() == Some("beta.example"),
            "Attached beta.example",
        )
        .await;

        // 3. Switch live to None: stops client, clears state, broadcasts Idle with empty edge.
        e.set_edge(&EdgeChoice::None, &Consent::test())
            .await
            .unwrap();
        assert!(e.live_link().is_none());
        assert!(
            !e.client.load(Ordering::SeqCst),
            "no client runs for EdgeChoice::None"
        );
        assert!(e.edge_terms().await.unwrap().is_none());
        wait_status(
            &mut status_rx,
            |s| s.state == EdgeState::Idle && s.edge.is_empty() && s.domain.is_none(),
            "Idle reset for EdgeChoice::None",
        )
        .await;

        // 4. Switch live from None back to edge A: respawns client and attaches again.
        e.set_edge(&EdgeChoice::Ticket(Box::new(ticket_a)), &Consent::test())
            .await
            .unwrap();
        assert!(e.client.load(Ordering::SeqCst));
        let terms_a2 = e.edge_terms().await.unwrap().unwrap();
        assert_eq!(terms_a2.domain, "alpha.example");
        assert_eq!(edge_a.dials.load(Ordering::SeqCst), 2);

        // Clean up spawned edge task.
        e.set_edge(&EdgeChoice::None, &Consent::test())
            .await
            .unwrap();
    }

    /// 231: a receiver share keeps `expires_ms: None` across the pending-cert path, records a
    /// local `share_approvals` row that passes `may_mount`, is not expired by the tick, and
    /// `ensure_on` is idempotent.
    #[tokio::test]
    async fn receiver_publish_keeps_no_expiry_through_pending_cert_and_is_idempotent() {
        use axum::routing::{get, post};

        let (key_pem, csr_der) = keys::name_key("sky", "tun.zip").unwrap();
        let chain = {
            let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
            let p = rcgen::CertificateParams::new(keys::sans("sky", "tun.zip")).unwrap();
            share_proto::CertChain {
                chain_pem: p.self_signed(&key).unwrap().pem(),
                not_after: u64::MAX / 2,
            }
        };
        let (c1, c2) = (chain.clone(), chain);
        let app = axum::Router::new()
            .route(
                &share_proto::paths::name_csr("sky", false),
                post(move || async move { axum::Json(c1) }),
            )
            .route(
                &share_proto::paths::name_cert("sky"),
                get(move || async move { axum::Json(c2) }),
            );
        let slow = Arc::new(SlowKeys {
            key: keys::NameKey {
                r#gen: 1,
                key_pem,
                csr_der,
            },
            release: tokio::sync::Notify::new(),
            made: Mutex::new(false),
        });
        let (_d, e) = engine_with(1, Some(slow.clone() as Arc<dyn NameKeyStore>)).await;
        e.store.set_enabled(true).await.unwrap();
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        e.welcome(
            &control,
            &test_info(),
            &test_welcome(&[("sky", NameState::Allocated)]),
        )
        .await;

        let status0 = crate::receiver::status_on(&e).await;
        assert_eq!(status0.state, "none");
        assert_eq!(status0.share_id, None);

        // Mint a real OwnerPress through OwnerPress::from_rpc (same owner check as share RPC).
        let (ui, _guard) = rpc_core::RpcPeer::open();
        let mut ext = jsonrpsee::Extensions::new();
        ext.insert(ui);
        let press = crate::receiver::OwnerPress::from_rpc(&ext, "settings").unwrap();

        let info = crate::receiver::ensure_on(&e, press.clone(), None)
            .await
            .unwrap();
        assert_eq!(info.host, "events.sky.tun.zip");
        assert_eq!(info.url_base, "https://events.sky.tun.zip");
        assert_eq!(info.engine, "me");
        assert_eq!(info.state, "pending");
        let share_id = info.share_id.clone().unwrap();

        let pending_row = e.store.get(&share_id).await.unwrap().unwrap();
        assert_eq!(pending_row.source, Source::Receiver);
        assert_eq!(pending_row.access, Access::Public);
        assert!(!pending_row.interstitial);
        assert_eq!(pending_row.expires_ms, None);
        assert_eq!(pending_row.path, "/");
        assert_eq!(e.store.request_expiry(&share_id).await.unwrap(), Some(None));

        // Idempotent while pending: second ensure returns the exact same share without duplicating.
        let again = crate::receiver::ensure_on(&e, press.clone(), None)
            .await
            .unwrap();
        assert_eq!(again, info);
        assert_eq!(e.mine().await.unwrap().len(), 1);

        // Release the slow key so the background cert finishes and promotes Pending -> Live.
        slow.release.notify_one();
        let live = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = e.store.get(&share_id).await.unwrap().unwrap();
                if s.state == ShareState::Live {
                    break s;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("receiver share goes live once cert is issued");

        assert_eq!(
            live.expires_ms, None,
            "permanent receiver keeps expires_ms None"
        );
        assert!(live.live_ms.is_some());
        assert!(!live.interstitial);
        assert_eq!(live.access, Access::Public);
        assert!(e.store.request_expiry(&share_id).await.unwrap().is_none());
        assert!(
            e.store.locally_approved(&live).await.unwrap(),
            "OwnerPress recorded a local share_approvals row"
        );
        assert!(e.may_mount(&live).await);
        assert!(matches!(
            e.table.lookup("events.sky.tun.zip", "/abc"),
            Lookup::Found(m, rest) if m.share == share_id && rest == "/abc"
        ));

        // Expiry ticker leaves permanent receiver alone.
        e.expire().await;
        assert_eq!(
            e.store.get(&share_id).await.unwrap().unwrap().state,
            ShareState::Live
        );
        assert!(e.table.routes(&share_id));

        // Idempotent while live and status reflects live.
        let live_info = crate::receiver::ensure_on(&e, press, Some("sky".into()))
            .await
            .unwrap();
        assert_eq!(live_info.state, "live");
        assert_eq!(live_info.share_id.as_deref(), Some(share_id.as_str()));
        assert_eq!(crate::receiver::status_on(&e).await, live_info);
    }

    /// 231: `receiver::ensure` fails when sharing is off or no name is held (without allocating
    /// a random name), and picks either the requested held name or the primary held name.
    #[tokio::test]
    async fn receiver_ensure_errors_when_off_or_unheld_and_picks_held_name() {
        use axum::routing::{get, post};

        let (_d, e) = engine(8).await;
        let err =
            crate::receiver::ensure_on(&e, crate::receiver::OwnerPress::test("settings"), None)
                .await
                .unwrap_err();
        assert!(err.contains("Public sharing is off"), "{err}");

        // Switch on, attach with zero held names: must fail and must NOT allocate a random name.
        e.store.set_enabled(true).await.unwrap();
        let edge = Arc::new(NameEdge::default());
        let info = test_info();
        e.store
            .set_terms_rev(&info.edge_id.to_string(), &info.terms_rev)
            .await
            .unwrap();
        e.welcome(&name_edge(&edge), &info, &test_welcome(&[]))
            .await;

        let err =
            crate::receiver::ensure_on(&e, crate::receiver::OwnerPress::test("settings"), None)
                .await
                .unwrap_err();
        assert!(err.contains("no name is held"), "{err}");
        assert!(
            edge.claims.lock().is_empty(),
            "receiver must not allocate a random name"
        );

        // Explicitly asking for an unheld name fails too.
        let err = crate::receiver::ensure_on(
            &e,
            crate::receiver::OwnerPress::test("settings"),
            Some("missing".into()),
        )
        .await
        .unwrap_err();
        assert!(err.contains("holds no name missing"), "{err}");

        // With two held names where `second` is primary, None picks `second` and Some("first")
        // picks `first`.
        let (k1, csr1) = keys::name_key("first", "tun.zip").unwrap();
        let (k2, csr2) = keys::name_key("second", "tun.zip").unwrap();
        let make_chain = |name: &str, kp: &str| {
            let key = rcgen::KeyPair::from_pem(kp).unwrap();
            let p = rcgen::CertificateParams::new(keys::sans(name, "tun.zip")).unwrap();
            share_proto::CertChain {
                chain_pem: p.self_signed(&key).unwrap().pem(),
                not_after: u64::MAX / 2,
            }
        };
        let ch1 = make_chain("first", &k1);
        let ch2 = make_chain("second", &k2);
        struct TwoKeys(HashMap<String, keys::NameKey>);
        #[async_trait::async_trait]
        impl NameKeyStore for TwoKeys {
            async fn get(&self, _: &str, name: &str) -> anyhow::Result<Option<keys::NameKey>> {
                Ok(self.0.get(name).cloned())
            }
            async fn create(
                &self,
                _: &str,
                name: &str,
                _: keys::NameKey,
            ) -> anyhow::Result<keys::NameKey> {
                Ok(self.0.get(name).cloned().unwrap())
            }
        }
        let mut map = HashMap::new();
        map.insert(
            "first".into(),
            keys::NameKey {
                r#gen: 1,
                key_pem: k1,
                csr_der: csr1,
            },
        );
        map.insert(
            "second".into(),
            keys::NameKey {
                r#gen: 1,
                key_pem: k2,
                csr_der: csr2,
            },
        );
        let (_d2, e2) = engine_with(8, Some(Arc::new(TwoKeys(map)))).await;
        e2.store.set_enabled(true).await.unwrap();
        let app = axum::Router::new()
            .route(
                &share_proto::paths::name_cert("first"),
                get({
                    let c = ch1.clone();
                    move || async move { axum::Json(c) }
                }),
            )
            .route(
                &share_proto::paths::name_csr("first", false),
                post(move || async move { axum::Json(ch1) }),
            )
            .route(
                &share_proto::paths::name_cert("second"),
                get({
                    let c = ch2.clone();
                    move || async move { axum::Json(c) }
                }),
            )
            .route(
                &share_proto::paths::name_csr("second", false),
                post(move || async move { axum::Json(ch2) }),
            );
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        let edge_id = info.edge_id.to_string();
        e2.store
            .put_name(&edge_id, "tun.zip", "first", NameKind::Reserved)
            .await
            .unwrap();
        let id2 = e2
            .store
            .put_name(&edge_id, "tun.zip", "second", NameKind::Reserved)
            .await
            .unwrap();
        e2.store.set_primary(&id2).await.unwrap();
        e2.welcome(
            &control,
            &info,
            &test_welcome(&[("first", NameState::Valid), ("second", NameState::Valid)]),
        )
        .await;

        let primary_rx =
            crate::receiver::ensure_on(&e2, crate::receiver::OwnerPress::test("settings"), None)
                .await
                .unwrap();
        assert_eq!(primary_rx.host, "events.second.tun.zip");
        assert_eq!(primary_rx.state, "live");

        let explicit_rx = crate::receiver::ensure_on(
            &e2,
            crate::receiver::OwnerPress::test("settings"),
            Some("first".into()),
        )
        .await
        .unwrap();
        assert_eq!(explicit_rx.host, "events.first.tun.zip");
        assert_eq!(explicit_rx.state, "live");
    }

    /// 231: a receiver share survives `stop_at_start` (even under a non-reserved name) and
    /// `stop_all` (which stops only temporary shares), while stopping by id or `disable` still stops it.
    #[tokio::test]
    async fn receiver_survives_stop_at_start_and_stop_all_and_stops_on_id_and_disable() {
        let (_d, e) = engine(8).await;
        // Note: no reserved name row in `share_names` — receiver must still survive stop_at_start.
        let rx = Share {
            id: "rx1".into(),
            host: "events.rand99.tun.zip".into(),
            path: "/".into(),
            url: "https://events.rand99.tun.zip/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx1", 1, ShareState::Live, Access::Public)
        };
        let normal = share("n1", 2, ShareState::Live, Access::Public);
        put_approved(&e, &rx).await;
        put_approved(&e, &normal).await;

        e.start().await.unwrap();
        assert_eq!(
            e.store.get("rx1").await.unwrap().unwrap().state,
            ShareState::Live,
            "receiver survives stop_at_start"
        );
        assert_eq!(
            e.store.get("n1").await.unwrap().unwrap().state,
            ShareState::Stopped,
            "normal non-reserved share stops at start"
        );
        assert!(matches!(
            e.table.lookup("events.rand99.tun.zip", "/ep"),
            Lookup::Found(m, rest) if m.share == "rx1" && rest == "/ep"
        ));

        // With both a live receiver and a live port share, Stop all stops only the port share
        // and leaves the receiver live and routed (and omitted from RoutesPut::published_ms so
        // the edge does not refuse it as stopped_all on reconnect).
        let port = Share {
            id: "p1".into(),
            host: "demo.sky.tun.zip".into(),
            path: "/".into(),
            url: "https://demo.sky.tun.zip/".into(),
            source: Source::Port(5173),
            ..share("p1", 3, ShareState::Live, Access::Public)
        };
        put_approved(&e, &port).await;
        e.restore().await;
        assert!(e.table.routes("p1"));
        assert!(e.table.routes("rx1"));

        let out = e.stop_all().await.unwrap();
        assert_eq!(
            out.stopped, 1,
            "only the temporary port share counts as stopped"
        );
        assert!(
            out.edge_pending.is_some(),
            "detached engine still reports edge_pending"
        );
        let stopped_port = e.store.get("p1").await.unwrap().unwrap();
        assert_eq!(
            (stopped_port.state, stopped_port.stopped_by),
            (ShareState::Stopped, Some(StoppedBy::User))
        );
        assert!(!e.table.routes("p1"));
        assert_eq!(
            e.store.get("rx1").await.unwrap().unwrap().state,
            ShareState::Live,
            "receiver stays live across Stop all"
        );
        assert!(e.table.routes("rx1"));
        assert_eq!(crate::receiver::status_on(&e).await.state, "live");

        let routes = e.routes_put().await;
        assert_eq!(routes.hosts, vec!["events.rand99.tun.zip".to_owned()]);
        assert!(
            routes.stopped_hosts(u64::MAX).is_empty(),
            "receiver host is not rejected by edge stopped_all check"
        );

        // Stopping explicitly by id still stops the receiver.
        e.stop("rx1", StoppedBy::User).await.unwrap();
        let stopped = e.store.get("rx1").await.unwrap().unwrap();
        assert_eq!(
            (stopped.state, stopped.stopped_by),
            (ShareState::Stopped, Some(StoppedBy::User))
        );
        assert!(!e.table.routes("rx1"));
        assert_eq!(crate::receiver::status_on(&e).await.state, "stopped");

        // Disable (master switch off) stops a live receiver too.
        let rx2 = Share {
            id: "rx2".into(),
            ..rx
        };
        put_approved(&e, &rx2).await;
        e.restore().await;
        assert!(e.table.routes("rx2"));
        e.disable().await.unwrap();
        let stopped2 = e.store.get("rx2").await.unwrap().unwrap();
        assert_eq!(
            (stopped2.state, stopped2.stopped_by),
            (ShareState::Stopped, Some(StoppedBy::SwitchOff))
        );
        assert!(!e.table.routes("rx2"));
    }

    /// 231: receiver shares are excluded from `share.max_live`, `Engine::publish` refuses
    /// `Source::Receiver`, and ordinary shares cannot claim the reserved `events` sub-label.
    #[tokio::test]
    async fn receiver_not_counted_in_max_live_and_publish_refuses_receiver_and_events_label() {
        let (_d, e) = engine(1).await;
        let rx = Share {
            id: "rx".into(),
            host: "events.sky.tun.zip".into(),
            path: "/".into(),
            url: "https://events.sky.tun.zip/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx", 1, ShareState::Live, Access::Public)
        };
        put_approved(&e, &rx).await;

        // max_live is 1, and 1 receiver is live: reserve() must still admit a normal share.
        e.reserve()
            .await
            .expect("receiver does not count against max_live");
        // Second normal share now hits max_live = 1.
        assert!(
            e.reserve()
                .await
                .unwrap_err()
                .to_string()
                .contains("max_live")
        );

        // Direct Engine::publish with Source::Receiver is refused.
        let plan = Plan {
            source: Source::Receiver,
            label: Some("events".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };
        let err = e
            .publish(plan, CallOrigin::Settings, Consent::test())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("share_publish"), "{err}");

        // Ordinary port/dir share with sub-label "events" is refused.
        let reserved_plan = Plan {
            source: Source::Port(5173),
            label: Some("events".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H1,
            access: Access::Public,
        };
        let err = e
            .publish(reserved_plan.clone(), CallOrigin::Settings, Consent::test())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("events") && err.contains("reserved"), "{err}");
        let preview_err = e
            .publish_preview(&reserved_plan)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            preview_err.contains("events") && preview_err.contains("reserved"),
            "{preview_err}"
        );
    }

    /// Legacy `hooks.<name>.<domain>/e` receiver rows are stopped and replaced by
    /// `events.<name>.<domain>/` on start; unapproved legacy rows are stopped without replacement.
    #[tokio::test]
    async fn start_migrates_legacy_hooks_receiver_to_events_subdomain() {
        let (_d, e) = engine(8).await;
        let legacy = Share {
            id: "rx-legacy".into(),
            host: "hooks.sky.tun.zip".into(),
            path: "/e".into(),
            url: "https://hooks.sky.tun.zip/e/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx-legacy", 1, ShareState::Live, Access::Public)
        };
        put_approved(&e, &legacy).await;

        let unapproved = Share {
            id: "rx-unapproved".into(),
            host: "hooks.other.tun.zip".into(),
            path: "/e".into(),
            url: "https://hooks.other.tun.zip/e/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx-unapproved", 2, ShareState::Live, Access::Public)
        };
        e.store.put(&unapproved).await.unwrap();

        e.start().await.unwrap();

        assert_eq!(
            e.store.get("rx-legacy").await.unwrap().unwrap().state,
            ShareState::Stopped
        );
        assert_eq!(
            e.store.get("rx-unapproved").await.unwrap().unwrap().state,
            ShareState::Stopped
        );
        assert_eq!(
            e.table.lookup("hooks.sky.tun.zip", "/e/ep"),
            Lookup::Misdirected
        );
        assert_eq!(
            e.table.lookup("events.other.tun.zip", "/ep"),
            Lookup::Misdirected
        );

        let st = crate::receiver::status_on(&e).await;
        assert_eq!(st.state, "live");
        assert_eq!(st.host, "events.sky.tun.zip");
        assert_eq!(st.url_base, "https://events.sky.tun.zip");
        let new_id = st.share_id.expect("migrated receiver share id");
        assert_ne!(new_id, "rx-legacy");
        assert!(matches!(
            e.table.lookup("events.sky.tun.zip", "/ep"),
            Lookup::Found(m, rest) if m.share == new_id && rest == "/ep"
        ));
    }

    /// `receiver::disable_on` stops a live receiver (`StoppedBy::User`) and persists an off
    /// intent that blocks `ensure_on`, engine restart (`start()`), `may_mount`, and legacy
    /// migration until an explicit `receiver::enable_on` clears it.
    #[tokio::test]
    async fn receiver_disable_stops_live_blocks_ensure_and_restart_and_enable_clears_it() {
        use axum::routing::{get, post};

        let (key_pem, csr_der) = keys::name_key("sky", "tun.zip").unwrap();
        let chain = {
            let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
            let p = rcgen::CertificateParams::new(keys::sans("sky", "tun.zip")).unwrap();
            share_proto::CertChain {
                chain_pem: p.self_signed(&key).unwrap().pem(),
                not_after: u64::MAX / 2,
            }
        };
        struct OneKey(keys::NameKey);
        #[async_trait::async_trait]
        impl NameKeyStore for OneKey {
            async fn get(&self, _: &str, _: &str) -> anyhow::Result<Option<keys::NameKey>> {
                Ok(Some(self.0.clone()))
            }
            async fn create(
                &self,
                _: &str,
                _: &str,
                _: keys::NameKey,
            ) -> anyhow::Result<keys::NameKey> {
                Ok(self.0.clone())
            }
        }
        let (_d, e) = engine_with(
            8,
            Some(Arc::new(OneKey(keys::NameKey {
                r#gen: 1,
                key_pem,
                csr_der,
            }))),
        )
        .await;
        e.store.set_enabled(true).await.unwrap();
        let (c1, c2) = (chain.clone(), chain);
        let app = axum::Router::new()
            .route(
                &share_proto::paths::name_cert("sky"),
                get(move || async move { axum::Json(c1) }),
            )
            .route(
                &share_proto::paths::name_csr("sky", false),
                post(move || async move { axum::Json(c2) }),
            );
        let control = Control::new(crate::edge::tests::FakeConn::new(app.clone()));
        let info = test_info();
        e.welcome(&control, &info, &test_welcome(&[("sky", NameState::Valid)]))
            .await;

        let press = crate::receiver::OwnerPress::test("settings");
        let live = crate::receiver::enable_on(&e, press.clone(), None)
            .await
            .unwrap();
        assert_eq!(live.state, "live");
        assert_eq!(live.host, "events.sky.tun.zip");
        let first_id = live.share_id.clone().unwrap();
        assert!(e.table.routes(&first_id));

        // Disable stops the live receiver with StoppedBy::User and persists receiver_disabled.
        let off = crate::receiver::disable_on(&e).await.unwrap();
        assert_eq!(off.state, "stopped");
        assert_eq!(off.host, "events.sky.tun.zip");
        assert_eq!(off.url_base, "https://events.sky.tun.zip");
        assert!(!e.table.routes(&first_id));
        assert!(e.store.receiver_disabled().await.unwrap());
        let stopped_row = e.store.get(&first_id).await.unwrap().unwrap();
        assert_eq!(
            (stopped_row.state, stopped_row.stopped_by),
            (ShareState::Stopped, Some(StoppedBy::User))
        );

        // Idempotent second disable.
        let off_again = crate::receiver::disable_on(&e).await.unwrap();
        assert_eq!(off_again, off);

        // Automatic ensure_on respects the off intent and does not re-enable.
        let ensured = crate::receiver::ensure_on(&e, press.clone(), None)
            .await
            .unwrap();
        assert_eq!(ensured.state, "stopped");
        assert!(e.mine().await.unwrap().is_empty());

        // Engine restart while off stops any lingering live or legacy receiver without migrating or mounting.
        let legacy = Share {
            id: "rx-legacy-off".into(),
            host: "hooks.sky.tun.zip".into(),
            path: "/e".into(),
            url: "https://hooks.sky.tun.zip/e/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx-legacy-off", 10, ShareState::Live, Access::Public)
        };
        let stray = Share {
            id: "rx-stray-off".into(),
            host: "events.sky.tun.zip".into(),
            path: "/".into(),
            url: "https://events.sky.tun.zip/".into(),
            source: Source::Receiver,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share("rx-stray-off", 11, ShareState::Live, Access::Public)
        };
        put_approved(&e, &legacy).await;
        put_approved(&e, &stray).await;
        assert!(!e.may_mount(&stray).await);

        e.start().await.unwrap();
        assert_eq!(
            e.store.get("rx-legacy-off").await.unwrap().unwrap().state,
            ShareState::Stopped
        );
        assert_eq!(
            e.store.get("rx-stray-off").await.unwrap().unwrap().state,
            ShareState::Stopped
        );
        assert!(e.mine().await.unwrap().is_empty());
        assert_eq!(crate::receiver::status_on(&e).await.state, "stopped");

        // Re-attach fresh fake edge (start() closes the old control link) and verify enable_on clears the off intent.
        let control2 = Control::new(crate::edge::tests::FakeConn::new(app));
        e.welcome(
            &control2,
            &info,
            &test_welcome(&[("sky", NameState::Valid)]),
        )
        .await;
        let back = crate::receiver::enable_on(&e, press, None).await.unwrap();
        assert_eq!(back.state, "live");
        assert!(!e.store.receiver_disabled().await.unwrap());
        let new_id = back.share_id.unwrap();
        assert!(e.table.routes(&new_id));
        // Once re-enabled, engine restart keeps the receiver live.
        e.start().await.unwrap();
        assert_eq!(
            e.store.get(&new_id).await.unwrap().unwrap().state,
            ShareState::Live
        );
        assert!(e.table.routes(&new_id));
    }

    /// 237: Source::Mcp is stopped by stop_all, switch-off, expiry, and stop_at_start
    /// (even under a held reserved name), and Engine::publish refuses Source::Mcp and label "mcp".
    #[tokio::test]
    async fn mcp_share_stopped_by_stop_all_switch_off_and_restart_and_refused_in_publish() {
        let (_d, e) = engine(8).await;
        // Hold a reserved name so we prove stop_at_start does NOT resume Source::Mcp even under it.
        e.store
            .put_name("edge", "tun.zip", "sky", NameKind::Reserved)
            .await
            .unwrap();

        let mk_mcp = |id: &str| Share {
            id: id.into(),
            host: "mcp.sky.tun.zip".into(),
            path: "/".into(),
            url: "https://mcp.sky.tun.zip/mcp".into(),
            source: Source::Mcp,
            access: Access::Public,
            interstitial: false,
            expires_ms: Some(platform::time::now_ms() + 3_600_000),
            ..share(id, 1, ShareState::Live, Access::Public)
        };

        // stop_all stops Source::Mcp (unlike Source::Receiver).
        let m1 = mk_mcp("mcp-stop-all");
        put_approved(&e, &m1).await;
        e.table.insert(Mount::of(&m1, None));
        let out = e.stop_all().await.unwrap();
        assert_eq!(out.stopped, 1);
        let row1 = e.store.get("mcp-stop-all").await.unwrap().unwrap();
        assert_eq!(row1.state, ShareState::Stopped);
        assert_eq!(row1.stopped_by, Some(StoppedBy::User));
        assert!(!e.table.routes("mcp-stop-all"));

        // Switch-off stops Source::Mcp.
        let m2 = mk_mcp("mcp-switch-off");
        put_approved(&e, &m2).await;
        e.table.insert(Mount::of(&m2, None));
        e.disable().await.unwrap();
        let row2 = e.store.get("mcp-switch-off").await.unwrap().unwrap();
        assert_eq!(row2.state, ShareState::Stopped);
        assert_eq!(row2.stopped_by, Some(StoppedBy::SwitchOff));
        assert!(!e.table.routes("mcp-switch-off"));

        // stop_at_start stops Source::Mcp even when created_by=Settings under a reserved name.
        e.store.set_enabled(true).await.unwrap();
        let m3 = mk_mcp("mcp-restart");
        put_approved(&e, &m3).await;
        e.table.insert(Mount::of(&m3, None));
        e.start().await.unwrap();
        let row3 = e.store.get("mcp-restart").await.unwrap().unwrap();
        assert_eq!(row3.state, ShareState::Stopped);
        assert!(!e.table.routes("mcp-restart"));

        // Engine::publish refuses Source::Mcp and reserved label "mcp".
        let mcp_plan = Plan {
            source: Source::Mcp,
            label: Some("mcp".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H8,
            access: Access::Public,
        };
        let err = e
            .publish(mcp_plan, CallOrigin::Settings, Consent::test())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("share_publish"), "{err}");

        let reserved_plan = Plan {
            source: Source::Port(5173),
            label: Some("mcp".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H8,
            access: Access::Public,
        };
        let err = e
            .publish(reserved_plan.clone(), CallOrigin::Settings, Consent::test())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("mcp") && err.contains("reserved"), "{err}");
        let preview_err = e
            .publish_preview(&reserved_plan)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            preview_err.contains("mcp") && preview_err.contains("reserved"),
            "{preview_err}"
        );
    }

    /// Records every `on_stopped` of the process-wide chat handler; `has_live` is always `true`
    /// so a resume check another test's `start()` spawns never stops anything.
    #[derive(Default)]
    struct ChatRecorder {
        stopped: Mutex<Vec<StoppedBy>>,
    }

    #[async_trait::async_trait]
    impl crate::chat::ChatHandler for ChatRecorder {
        async fn handle(
            &self,
            _req: http::Request<crate::chat::ReqBody>,
            _rest: &str,
            _visitor: std::net::SocketAddr,
            _stop: tokio_util::sync::CancellationToken,
        ) -> http::Response<crate::chat::RespBody> {
            crate::proxy::text(http::StatusCode::OK, "chat")
        }
        fn on_stopped(&self, by: StoppedBy) {
            self.stopped.lock().push(by);
        }
        async fn has_live(&self) -> bool {
            true
        }
    }

    struct Live(bool);

    #[async_trait::async_trait]
    impl crate::chat::ChatHandler for Live {
        async fn handle(
            &self,
            _req: http::Request<crate::chat::ReqBody>,
            _rest: &str,
            _visitor: std::net::SocketAddr,
            _stop: tokio_util::sync::CancellationToken,
        ) -> http::Response<crate::chat::RespBody> {
            crate::proxy::text(http::StatusCode::OK, "chat")
        }
        async fn has_live(&self) -> bool {
            self.0
        }
    }

    /// 251: `chat::ensure` publishes one `chat.<name>.D` mount (public, no interstitial, no
    /// expiry) and returns it again while it lives; `release`, Stop all and the switch stop it and
    /// reach `ChatHandler::on_stopped`; `share_publish` can take neither the source nor the label.
    #[tokio::test]
    async fn chat_mount_ensure_release_stop_all_switch_off_and_refusals() {
        use axum::routing::{get, post};

        let (key_pem, csr_der) = keys::name_key("sky", "tun.zip").unwrap();
        let chain = {
            let key = rcgen::KeyPair::from_pem(&key_pem).unwrap();
            let p = rcgen::CertificateParams::new(keys::sans("sky", "tun.zip")).unwrap();
            share_proto::CertChain {
                chain_pem: p.self_signed(&key).unwrap().pem(),
                not_after: u64::MAX / 2,
            }
        };
        struct OneKey(keys::NameKey);
        #[async_trait::async_trait]
        impl NameKeyStore for OneKey {
            async fn get(&self, _: &str, _: &str) -> anyhow::Result<Option<keys::NameKey>> {
                Ok(Some(self.0.clone()))
            }
            async fn create(
                &self,
                _: &str,
                _: &str,
                _: keys::NameKey,
            ) -> anyhow::Result<keys::NameKey> {
                Ok(self.0.clone())
            }
        }
        let (_d, e) = engine_with(
            8,
            Some(Arc::new(OneKey(keys::NameKey {
                r#gen: 1,
                key_pem,
                csr_der,
            }))),
        )
        .await;
        let rec = Arc::new(ChatRecorder::default());
        assert!(crate::chat::install_handler(rec.clone()));
        let last_stop = || rec.stopped.lock().last().copied();

        // Switch off: refused before anything is minted.
        let off = crate::chat::ensure_on(&e, Consent::test(), "chat_share".into())
            .await
            .unwrap_err()
            .to_string();
        assert!(off.contains(SWITCH_OFF), "{off}");

        e.store.set_enabled(true).await.unwrap();
        let (c1, c2) = (chain.clone(), chain);
        let app = axum::Router::new()
            .route(
                &share_proto::paths::name_cert("sky"),
                get(move || async move { axum::Json(c1) }),
            )
            .route(
                &share_proto::paths::name_csr("sky", false),
                post(move || async move { axum::Json(c2) }),
            );
        let control = Control::new(crate::edge::tests::FakeConn::new(app));
        e.welcome(
            &control,
            &test_info(),
            &test_welcome(&[("sky", NameState::Valid)]),
        )
        .await;

        let m = crate::chat::ensure_on(&e, Consent::test(), "chat_share".into())
            .await
            .unwrap();
        assert_eq!(m.host, "chat.sky.tun.zip");
        assert_eq!(m.state, ShareState::Live);
        assert!(e.table.routes(&m.share_id));
        let row = e.store.get(&m.share_id).await.unwrap().unwrap();
        assert_eq!(row.source, Source::Chat);
        assert_eq!(row.url, "https://chat.sky.tun.zip/c/");
        assert_eq!(row.access, Access::Public);
        assert!(!row.interstitial);
        assert_eq!(row.expires_ms, None);
        assert!(matches!(
            e.table.lookup("chat.sky.tun.zip", "/c/ws"),
            Lookup::Found(mm, rest) if mm.share == m.share_id && rest == "/c/ws"
        ));
        // Idempotent while it lives.
        let again = crate::chat::ensure_on(&e, Consent::test(), "chat_share".into())
            .await
            .unwrap();
        assert_eq!(again.share_id, m.share_id);
        assert_eq!(crate::chat::status_on(&e).await, Some(m.clone()));

        // Release: stopped, unrouted, on_stopped(User); idempotent.
        crate::chat::release_on(&e).await.unwrap();
        crate::chat::release_on(&e).await.unwrap();
        assert!(!e.table.routes(&m.share_id));
        assert_eq!(crate::chat::status_on(&e).await, None);
        assert_eq!(last_stop(), Some(StoppedBy::User));

        // Stop all stops it.
        let m2 = crate::chat::ensure_on(&e, Consent::test(), "chat_share".into())
            .await
            .unwrap();
        assert_ne!(m2.share_id, m.share_id);
        rec.stopped.lock().clear();
        e.stop_all().await.unwrap();
        let row2 = e.store.get(&m2.share_id).await.unwrap().unwrap();
        assert_eq!(row2.state, ShareState::Stopped);
        assert!(!e.table.routes(&m2.share_id));
        assert!(rec.stopped.lock().contains(&StoppedBy::User));

        // A consent asked before that Stop all is void.
        let stale = crate::chat::ensure_on(&e, Consent::test_asked_at(1), "chat_share".into())
            .await
            .unwrap_err()
            .to_string();
        assert!(stale.contains("Stop all"), "{stale}");

        // The switch going off stops it as switch_off.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let m3 = crate::chat::ensure_on(&e, Consent::test(), "chat_share".into())
            .await
            .unwrap();
        e.disable().await.unwrap();
        let row3 = e.store.get(&m3.share_id).await.unwrap().unwrap();
        assert_eq!(row3.stopped_by, Some(StoppedBy::SwitchOff));
        assert!(rec.stopped.lock().contains(&StoppedBy::SwitchOff));

        // share_publish can take neither Source::Chat nor the `chat` label.
        e.store.set_enabled(true).await.unwrap();
        let chat_plan = Plan {
            source: Source::Chat,
            label: Some("chat".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H8,
            access: Access::Public,
        };
        let err = e
            .publish(chat_plan, CallOrigin::Settings, Consent::test())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("share_publish"), "{err}");
        let label_plan = Plan {
            source: Source::Port(5173),
            label: Some("chat".into()),
            name: Some("sky".into()),
            path: "/".into(),
            expiry: Expiry::H8,
            access: Access::Public,
        };
        for err in [
            e.publish(label_plan.clone(), CallOrigin::Settings, Consent::test())
                .await
                .unwrap_err()
                .to_string(),
            e.publish_preview(&label_plan)
                .await
                .unwrap_err()
                .to_string(),
        ] {
            assert!(err.contains("chat") && err.contains("reserved"), "{err}");
        }
    }

    /// 251 §1: a chat mount the last run left up survives `start()` and then stays only while
    /// the handler reports a live chat share; with no handler installed in time it stops.
    #[tokio::test]
    async fn chat_mount_resumes_at_start_only_while_a_chat_share_is_live() {
        let (_d, e) = engine(8).await;
        let mk = |id: &str| Share {
            host: format!("chat.{id}.tun.zip"),
            url: format!("https://chat.{id}.tun.zip/c/"),
            source: Source::Chat,
            access: Access::Public,
            interstitial: false,
            expires_ms: None,
            ..share(id, 1, ShareState::Live, Access::Public)
        };
        for id in ["chat-live", "chat-idle", "chat-nohandler"] {
            put_approved(&e, &mk(id)).await;
        }
        e.start().await.unwrap();
        for id in ["chat-live", "chat-idle", "chat-nohandler"] {
            let row = e.store.get(id).await.unwrap().unwrap();
            assert_eq!(row.state, ShareState::Live, "{id} resumes for the check");
        }
        let wait = Duration::from_millis(50);
        crate::chat::resume_check(&e, "chat-live", wait, || {
            Some(Arc::new(Live(true)) as Arc<dyn crate::chat::ChatHandler>)
        })
        .await;
        crate::chat::resume_check(&e, "chat-idle", wait, || {
            Some(Arc::new(Live(false)) as Arc<dyn crate::chat::ChatHandler>)
        })
        .await;
        crate::chat::resume_check(&e, "chat-nohandler", wait, || None).await;
        let state = |id: &'static str| {
            let e = e.clone();
            async move { e.store.get(id).await.unwrap().unwrap().state }
        };
        assert_eq!(state("chat-live").await, ShareState::Live);
        assert_eq!(state("chat-idle").await, ShareState::Stopped);
        assert_eq!(state("chat-nohandler").await, ShareState::Stopped);
    }

    #[tokio::test]
    async fn share_stop_risk_is_mutating_in_registry() {
        let (dir, e) = engine(4).await;
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let reg = ::tools::registry::start(&rt).await.unwrap();
        reg.ask(::tools::RegisterTool(Arc::new(
            crate::tools::ShareStopTool { engine: e },
        )))
        .await
        .unwrap();
        let specs = reg.ask(::tools::ListTools(None)).await.unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name == "share_stop")
            .expect("share_stop registered");
        assert_eq!(spec.risk, ::tools::Risk::Mutating);
    }
}
