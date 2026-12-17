//! `WidgetsActor` (`WIDGETS_ACTOR = "widgets"`): manages widget lifecycle, Deck frame
//! subscriptions, snapshot building, rate-limited relay pushes, and `deck_action` dispatch.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use decks::{DeckRuntimeEvent, DeckSupervisor, InteractResponse};
use document::Principal;
use kameo::actor::ActorRef;
use kameo::message::{Context, Message};
use platform::time::now_ms;
use runtime::{Runtime, SessionId};
use serde_json::Value;
use sqlx::Row as _;
use sqlx::sqlite::SqliteConnectOptions;
use tokio::task::JoinHandle;

use crate::model::{
    DAILY_PUSH_BUDGET, Node, WidgetChanged, WidgetDataSource, WidgetFamily, WidgetRefresh,
    WidgetSnapshot, WidgetSpec, WidgetSummary, WidgetTap, clean_deck_id, generate_widget_id,
};
use crate::relay_client::{WidgetPushTarget, WidgetRelayClient};
use crate::render::{Appearance, Outcome, RenderRequest, WidgetPreviewResult, save_preview_png};
use crate::snapshot::{
    PushGateDecision, build_snapshot, evaluate_push_gate, snapshot_content_hash,
};
use crate::store::{LocalPushState, WidgetPushTokenRow, WidgetStore};
use crate::validate::{parse_and_validate_layout, validate_families, validate_spec};

/// Registry name of [`WidgetsActor`].
pub const WIDGETS_ACTOR: &str = "widgets";

/// Default iOS app bundle ID for WidgetKit pushes (`<app_id>.push-type.widgets`).
pub const DEFAULT_IOS_APP_ID: &str = "io.theuth.ios";

/// Resolves which paired devices should receive encrypted snapshots for a widget.
#[async_trait]
pub trait WidgetTargetProvider: Send + Sync {
    async fn targets_for(&self, widget_id: &str) -> Vec<WidgetPushTarget>;
}

/// Default target provider: combines paired non-revoked iOS/iPadOS devices from
/// `<data_dir>/link.sqlite` with any per-widget WidgetKit push tokens stored in `WidgetStore`.
pub struct LinkStoreTargetProvider {
    data_dir: PathBuf,
    store: WidgetStore,
}

impl LinkStoreTargetProvider {
    #[must_use]
    pub fn new(data_dir: PathBuf, store: WidgetStore) -> Self {
        Self { data_dir, store }
    }
}

#[async_trait]
impl WidgetTargetProvider for LinkStoreTargetProvider {
    async fn targets_for(&self, widget_id: &str) -> Vec<WidgetPushTarget> {
        let tokens = self
            .store
            .list_push_tokens_for_widget(widget_id)
            .await
            .unwrap_or_default();
        let mut token_by_device: HashMap<String, WidgetPushTokenRow> = HashMap::new();
        for tok in tokens {
            // Prefer exact widget_id match over wildcard "*".
            match token_by_device.get(&tok.device_id) {
                Some(existing) if existing.widget_id == widget_id && tok.widget_id != widget_id => {
                }
                _ => {
                    token_by_device.insert(tok.device_id.clone(), tok);
                }
            }
        }

        let link_db = self.data_dir.join(link::store::DB);
        if !link_db.exists() {
            return Vec::new();
        }
        let opts = SqliteConnectOptions::new()
            .filename(&link_db)
            .read_only(true)
            .busy_timeout(Duration::from_secs(2));
        let Ok(pool) = sqlx::SqlitePool::connect_with(opts).await else {
            return Vec::new();
        };
        let rows = sqlx::query(
            "SELECT id, platform, static_pub, push_app, push_flags
             FROM devices
             WHERE revoked_ms IS NULL AND static_pub IS NOT NULL",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default();
        pool.close().await;

        let engine_private: Option<[u8; 32]> = std::fs::read(self.data_dir.join("link/identity"))
            .ok()
            .and_then(|bytes| bytes.try_into().ok());

        let mut targets = Vec::new();
        for row in rows {
            let id: String = match row.try_get("id") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let platform: String = row.try_get("platform").unwrap_or_default();
            let plat_lower = platform.to_ascii_lowercase();
            // WidgetKit targets iOS and iPadOS devices (plus any device that registered a widget token).
            let tok = token_by_device.get(&id);
            if tok.is_none() && plat_lower != "ios" && plat_lower != "ipados" {
                continue;
            }
            let static_pub: String = match row.try_get("static_pub") {
                Ok(v) => v,
                Err(_) => continue,
            };
            let Ok(raw_key) = URL_SAFE_NO_PAD.decode(static_pub.trim()) else {
                continue;
            };
            let Ok(device_pub): Result<[u8; 32], _> = raw_key.try_into() else {
                continue;
            };
            // Compute X25519(engine_priv, device_pub) when the engine's link identity is present
            // so the derived HKDF mailbox key & Bearer auth token match `WidgetMailboxCrypto.swift`.
            let pairing_key = match &engine_private {
                Some(priv_key) => match crate::relay_client::x25519_shared_secret(priv_key, &device_pub) {
                    Ok(shared) => shared,
                    Err(e) => {
                        tracing::warn!(device = %id, "skipping widget target: {e}");
                        continue;
                    }
                },
                None => device_pub,
            };
            let fallback_app: Option<String> = row.try_get("push_app").ok().flatten();
            let fallback_flags: Option<i64> = row.try_get("push_flags").ok().flatten();
            targets.push(WidgetPushTarget {
                device_id: id,
                pairing_key,
                push_token: tok.map(|t| t.push_token.clone()),
                app_id: tok
                    .map(|t| t.app_id.clone())
                    .or(fallback_app)
                    .unwrap_or_else(|| DEFAULT_IOS_APP_ID.to_owned()),
                sandbox: tok
                    .map(|t| t.sandbox)
                    .unwrap_or_else(|| (fallback_flags.unwrap_or(0) & 0x01) != 0),
            });
        }
        targets
    }
}

/// Static/mock target provider for tests.
#[derive(Default)]
pub struct StaticTargetProvider(pub parking_lot::Mutex<Vec<WidgetPushTarget>>);

#[async_trait]
impl WidgetTargetProvider for StaticTargetProvider {
    async fn targets_for(&self, _widget_id: &str) -> Vec<WidgetPushTarget> {
        self.0.lock().clone()
    }
}

/// Actor owning the widget store, Deck frame watchers, snapshot builder, and relay handoff.
#[derive(kameo::Actor)]
pub struct WidgetsActor {
    store: WidgetStore,
    rt: Runtime,
    decks: Option<ActorRef<DeckSupervisor>>,
    relay: Arc<dyn WidgetRelayClient>,
    targets: Arc<dyn WidgetTargetProvider>,
    /// Active background watcher task per bound `deck_id`.
    watchers: HashMap<String, JoinHandle<()>>,
    /// Daily push budget per widget (defaults to `DAILY_PUSH_BUDGET = 60`; configurable in tests).
    daily_budget: u32,
}

impl WidgetsActor {
    #[must_use]
    pub fn new(
        store: WidgetStore,
        rt: Runtime,
        decks: Option<ActorRef<DeckSupervisor>>,
        relay: Arc<dyn WidgetRelayClient>,
        targets: Arc<dyn WidgetTargetProvider>,
    ) -> Self {
        Self {
            store,
            rt,
            decks,
            relay,
            targets,
            watchers: HashMap::new(),
            daily_budget: DAILY_PUSH_BUDGET,
        }
    }

    #[must_use]
    pub fn with_daily_budget(mut self, budget: u32) -> Self {
        self.daily_budget = budget.max(1);
        self
    }

    /// Resolve the active `DeckSupervisor` actor (either injected or looked up from kameo registry).
    fn decks_actor(&self) -> Option<ActorRef<DeckSupervisor>> {
        if let Some(ref d) = self.decks {
            return Some(d.clone());
        }
        ActorRef::<DeckSupervisor>::lookup(decks::DECKS_ACTOR)
            .ok()
            .flatten()
    }

    /// Fetch the latest frame JSON from a bound Deck (live_frame if newer, else last_snapshot).
    async fn fetch_deck_frame(&self, deck_id: &str) -> Option<Value> {
        let actor = self.decks_actor()?;
        let detail = actor
            .ask(decks::owner::GetDeck {
                deck_id: deck_id.to_owned(),
                by: Principal::Owner { device: None },
            })
            .send()
            .await
            .ok()?;
        match (&detail.live_frame, &detail.last_snapshot) {
            (Some(lf), Some(snap)) => {
                if (lf.run_epoch, lf.seq) >= (snap.run_epoch, snap.seq) {
                    Some(lf.data.clone())
                } else {
                    Some(snap.data.clone())
                }
            }
            (Some(lf), None) => Some(lf.data.clone()),
            (None, Some(snap)) => Some(snap.data.clone()),
            (None, None) => None,
        }
    }

    /// Ensure watcher tasks match the set of `deck_id`s currently referenced by stored widgets.
    async fn reconcile_watchers(&mut self, self_ref: ActorRef<Self>) {
        let desired: HashSet<String> = self
            .store
            .bound_deck_ids()
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();

        // Drop watchers for decks no longer referenced by any widget.
        let stale: Vec<String> = self
            .watchers
            .keys()
            .filter(|id| !desired.contains(*id))
            .cloned()
            .collect();
        for id in stale {
            if let Some(handle) = self.watchers.remove(&id) {
                handle.abort();
            }
        }

        // Spawn watchers for newly bound decks.
        let Some(decks_actor) = self.decks_actor() else {
            return;
        };
        for deck_id in desired {
            if self.watchers.contains_key(&deck_id) {
                continue;
            }
            let shutdown = self.rt.shutdown.clone();
            let d_actor = decks_actor.clone();
            let w_actor = self_ref.clone();
            let did = deck_id.clone();
            let handle = tokio::spawn(async move {
                run_deck_watcher(did, d_actor, w_actor, shutdown).await;
            });
            self.watchers.insert(deck_id, handle);
        }
    }

    /// Rebuild a widget's snapshot, persist it locally, and push to the relay if the rate gate allows.
    async fn rebuild_and_maybe_push(
        &self,
        spec: &WidgetSpec,
        deck_frame: Option<&Value>,
        now: u64,
        force: bool,
    ) -> (WidgetSnapshot, PushGateDecision) {
        let snapshot = build_snapshot(spec, deck_frame, now);
        let content_hash = snapshot_content_hash(&snapshot);

        let mut local = self
            .store
            .get_push_state(&spec.id)
            .await
            .unwrap_or_default();
        local.last_snapshot_ms = Some(now);
        local.latest_snapshot = Some(snapshot.clone());

        let decision = evaluate_push_gate(
            &local.rate,
            spec.refresh.min_interval_secs,
            self.daily_budget,
            &content_hash,
            now,
            force,
        );

        if decision == PushGateDecision::Allow {
            let targets = self.targets.targets_for(&spec.id).await;
            match self.relay.push_snapshot(&snapshot, &targets).await {
                Ok(report) => {
                    if !report.skipped_no_targets && report.delivered > 0 {
                        local.rate.record_push(now, content_hash);
                        local.last_error = report.warning;
                        self.rt
                            .publish(WidgetChanged {
                                widget_id: spec.id.clone(),
                                action: "pushed".into(),
                                rev: spec.rev,
                            })
                            .await;
                    } else {
                        local.last_error = report.warning;
                    }
                }
                Err(err) => {
                    tracing::warn!(widget = %spec.id, "relay snapshot push failed: {err}");
                    local.last_error = Some(err);
                }
            }
        }

        if let Err(e) = self.store.save_push_state(&spec.id, &local).await {
            tracing::warn!(widget = %spec.id, "failed to save widget_push_state: {e:#}");
        }
        (snapshot, decision)
    }

    async fn summarize_with_snapshot(
        &self,
        spec: WidgetSpec,
        now: u64,
    ) -> Result<WidgetSummary, String> {
        let mut summary = self
            .store
            .summarize(spec.clone(), now)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if summary.latest_snapshot.is_none() {
            let frame = match spec.data.as_ref().and_then(WidgetDataSource::deck_id) {
                Some(did) => self.fetch_deck_frame(did).await,
                None => None,
            };
            let snap = build_snapshot(&spec, frame.as_ref(), now);
            summary.latest_snapshot = Some(snap);
        }
        Ok(summary)
    }
}

/// Background subscription loop watching one bound Deck for new frames/snapshots.
async fn run_deck_watcher(
    deck_id: String,
    decks_actor: ActorRef<DeckSupervisor>,
    widgets_actor: ActorRef<WidgetsActor>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if shutdown.is_cancelled() {
            return;
        }
        match decks_actor
            .ask(decks::owner::SubscribeDeckMsg {
                deck_id: deck_id.clone(),
            })
            .send()
            .await
        {
            Ok((hub, sub_id, mut rx)) => {
                backoff = Duration::from_secs(1);
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => {
                            hub.unsubscribe(&deck_id, sub_id);
                            return;
                        }
                        ev = rx.recv() => {
                            let Some(ev) = ev else {
                                break;
                            };
                            let frame_opt = match ev {
                                DeckRuntimeEvent::LiveFrame { frame } => Some(frame.data),
                                DeckRuntimeEvent::Snapshot { snapshot } => Some(snapshot.data),
                                DeckRuntimeEvent::Sync { last_snapshot, live_frame, .. } => {
                                    match (live_frame, last_snapshot) {
                                        (Some(lf), Some(snap)) => {
                                            if (lf.run_epoch, lf.seq) >= (snap.run_epoch, snap.seq) {
                                                Some(lf.data)
                                            } else {
                                                Some(snap.data)
                                            }
                                        }
                                        (Some(lf), None) => Some(lf.data),
                                        (None, Some(snap)) => Some(snap.data),
                                        (None, None) => None,
                                    }
                                }
                                DeckRuntimeEvent::Closed { .. } => {
                                    hub.unsubscribe(&deck_id, sub_id);
                                    return;
                                }
                                _ => None,
                            };
                            if let Some(frame) = frame_opt {
                                let _ = widgets_actor
                                    .ask(DeckFrameUpdatedMsg {
                                        deck_id: deck_id.clone(),
                                        frame,
                                        now_ms_override: None,
                                    })
                                    .send()
                                    .await;
                            }
                        }
                    }
                }
                hub.unsubscribe(&deck_id, sub_id);
            }
            Err(e) => {
                tracing::debug!(deck = %deck_id, "widget deck watcher subscribe failed: {e}");
            }
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

fn normalize_data_source(data: Option<WidgetDataSource>) -> Option<WidgetDataSource> {
    data.map(|d| match d {
        WidgetDataSource::Deck { deck, key } => WidgetDataSource::Deck {
            deck: clean_deck_id(&deck),
            key: key.map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()),
        },
        WidgetDataSource::Static { value } => WidgetDataSource::Static { value },
    })
}

// ---------------------------------------------------------------------------
// Actor messages
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CreateWidgetMsg {
    pub name: String,
    pub families: Vec<WidgetFamily>,
    pub layout: Value,
    pub data: Option<WidgetDataSource>,
    pub refresh: Option<WidgetRefresh>,
    pub tap: Option<WidgetTap>,
    pub created_by: String,
}

impl Message<CreateWidgetMsg> for WidgetsActor {
    type Reply = Result<WidgetSummary, String>;

    async fn handle(
        &mut self,
        m: CreateWidgetMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let layout: Node = parse_and_validate_layout(&m.layout).map_err(|e| e.to_string())?;
        validate_families(&m.families).map_err(|e| e.to_string())?;
        let now = now_ms();
        let spec = WidgetSpec {
            id: generate_widget_id(now),
            name: m.name.trim().to_owned(),
            rev: 1,
            families: m.families,
            layout,
            data: normalize_data_source(m.data),
            refresh: m.refresh.unwrap_or_default(),
            tap: m.tap,
            created_by: m.created_by,
            updated_ms: now,
        };
        validate_spec(&spec).map_err(|e| e.to_string())?;
        self.store
            .put_spec(&spec)
            .await
            .map_err(|e| format!("store widget: {e:#}"))?;

        let deck_frame = match spec.data.as_ref().and_then(WidgetDataSource::deck_id) {
            Some(did) => self.fetch_deck_frame(did).await,
            None => None,
        };
        self.rebuild_and_maybe_push(&spec, deck_frame.as_ref(), now, true)
            .await;

        self.reconcile_watchers(ctx.actor_ref().clone()).await;

        self.rt
            .publish(WidgetChanged {
                widget_id: spec.id.clone(),
                action: "created".into(),
                rev: spec.rev,
            })
            .await;

        self.summarize_with_snapshot(spec, now).await
    }
}

#[derive(Clone, Debug)]
pub struct UpdateWidgetMsg {
    pub id: String,
    pub name: Option<String>,
    pub families: Option<Vec<WidgetFamily>>,
    pub layout: Option<Value>,
    /// `None` = keep existing; `Some(None)` = clear data source; `Some(Some(src))` = replace.
    pub data: Option<Option<WidgetDataSource>>,
    pub refresh: Option<WidgetRefresh>,
    /// `None` = keep existing; `Some(None)` = clear tap; `Some(Some(t))` = replace.
    pub tap: Option<Option<WidgetTap>>,
}

impl Message<UpdateWidgetMsg> for WidgetsActor {
    type Reply = Result<WidgetSummary, String>;

    async fn handle(
        &mut self,
        m: UpdateWidgetMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(mut spec) = self
            .store
            .get_spec(&m.id)
            .await
            .map_err(|e| format!("read widget: {e:#}"))?
        else {
            return Err(format!("widget `{}` not found", m.id));
        };

        if let Some(name) = m.name {
            spec.name = name.trim().to_owned();
        }
        if let Some(families) = m.families {
            spec.families = families;
        }
        if let Some(raw_layout) = m.layout {
            spec.layout = parse_and_validate_layout(&raw_layout).map_err(|e| e.to_string())?;
        }
        if let Some(data_patch) = m.data {
            spec.data = normalize_data_source(data_patch);
        }
        if let Some(refresh) = m.refresh {
            spec.refresh = refresh;
        }
        if let Some(tap_patch) = m.tap {
            spec.tap = tap_patch;
        }

        let now = now_ms();
        spec.rev = spec.rev.saturating_add(1);
        spec.updated_ms = now;
        validate_spec(&spec).map_err(|e| e.to_string())?;

        self.store
            .put_spec(&spec)
            .await
            .map_err(|e| format!("update widget: {e:#}"))?;

        let deck_frame = match spec.data.as_ref().and_then(WidgetDataSource::deck_id) {
            Some(did) => self.fetch_deck_frame(did).await,
            None => None,
        };
        self.rebuild_and_maybe_push(&spec, deck_frame.as_ref(), now, true)
            .await;

        self.reconcile_watchers(ctx.actor_ref().clone()).await;

        self.rt
            .publish(WidgetChanged {
                widget_id: spec.id.clone(),
                action: "updated".into(),
                rev: spec.rev,
            })
            .await;

        self.summarize_with_snapshot(spec, now).await
    }
}

#[derive(Clone, Debug)]
pub struct ListWidgetsMsg;

impl Message<ListWidgetsMsg> for WidgetsActor {
    type Reply = Result<Vec<WidgetSummary>, String>;

    async fn handle(
        &mut self,
        _: ListWidgetsMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let now = now_ms();
        let specs = self
            .store
            .list_specs()
            .await
            .map_err(|e| format!("{e:#}"))?;
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            out.push(self.summarize_with_snapshot(spec, now).await?);
        }
        Ok(out)
    }
}

#[derive(Clone, Debug)]
pub struct ListWidgetSpecsMsg;

impl Message<ListWidgetSpecsMsg> for WidgetsActor {
    type Reply = Result<Vec<WidgetSpec>, String>;

    async fn handle(
        &mut self,
        _: ListWidgetSpecsMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.store.list_specs().await.map_err(|e| format!("{e:#}"))
    }
}

#[derive(Clone, Debug)]
pub struct GetWidgetMsg {
    pub id: String,
}

impl Message<GetWidgetMsg> for WidgetsActor {
    type Reply = Result<Option<WidgetSummary>, String>;

    async fn handle(&mut self, m: GetWidgetMsg, _: &mut Context<Self, Self::Reply>) -> Self::Reply {
        let Some(spec) = self
            .store
            .get_spec(&m.id)
            .await
            .map_err(|e| format!("{e:#}"))?
        else {
            return Ok(None);
        };
        let now = now_ms();
        Ok(Some(self.summarize_with_snapshot(spec, now).await?))
    }
}

#[derive(Clone, Debug)]
pub struct BuildSnapshotMsg {
    pub id: String,
}

impl Message<BuildSnapshotMsg> for WidgetsActor {
    type Reply = Result<WidgetSnapshot, String>;

    async fn handle(
        &mut self,
        m: BuildSnapshotMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(spec) = self
            .store
            .get_spec(&m.id)
            .await
            .map_err(|e| format!("{e:#}"))?
        else {
            return Err(format!("widget `{}` not found", m.id));
        };
        let frame = match spec.data.as_ref().and_then(WidgetDataSource::deck_id) {
            Some(did) => self.fetch_deck_frame(did).await,
            None => None,
        };
        let now = now_ms();
        let snap = build_snapshot(&spec, frame.as_ref(), now);
        let mut local: LocalPushState = self
            .store
            .get_push_state(&spec.id)
            .await
            .unwrap_or_default();
        local.last_snapshot_ms = Some(now);
        local.latest_snapshot = Some(snap.clone());
        let _ = self.store.save_push_state(&spec.id, &local).await;
        Ok(snap)
    }
}

#[derive(Clone, Debug)]
pub struct DeleteWidgetMsg {
    pub id: String,
}

impl Message<DeleteWidgetMsg> for WidgetsActor {
    type Reply = Result<bool, String>;

    async fn handle(
        &mut self,
        m: DeleteWidgetMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let deleted = self
            .store
            .delete_spec(&m.id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        if deleted {
            self.reconcile_watchers(ctx.actor_ref().clone()).await;
            self.rt
                .publish(WidgetChanged {
                    widget_id: m.id,
                    action: "deleted".into(),
                    rev: 0,
                })
                .await;
        }
        Ok(deleted)
    }
}

#[derive(Clone, Debug)]
pub struct DeckFrameUpdatedMsg {
    pub deck_id: String,
    pub frame: Value,
    /// Optional clock override for deterministic unit tests.
    pub now_ms_override: Option<u64>,
}

/// Summary of how widgets bound to a deck reacted to a new frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameProcessReport {
    pub matched_widgets: usize,
    pub allowed: usize,
    pub rate_limited_interval: usize,
    pub rate_limited_budget: usize,
    pub unchanged: usize,
}

impl Message<DeckFrameUpdatedMsg> for WidgetsActor {
    type Reply = Result<FrameProcessReport, String>;

    async fn handle(
        &mut self,
        m: DeckFrameUpdatedMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let deck_id = clean_deck_id(&m.deck_id);
        let specs = self
            .store
            .list_specs_for_deck(&deck_id)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let now = m.now_ms_override.unwrap_or_else(now_ms);
        let mut report = FrameProcessReport {
            matched_widgets: specs.len(),
            ..Default::default()
        };
        for spec in &specs {
            let (_, decision) = self
                .rebuild_and_maybe_push(spec, Some(&m.frame), now, false)
                .await;
            match decision {
                PushGateDecision::Allow => report.allowed += 1,
                PushGateDecision::MinInterval { .. } => report.rate_limited_interval += 1,
                PushGateDecision::DailyBudgetExhausted { .. } => report.rate_limited_budget += 1,
                PushGateDecision::Unchanged => report.unchanged += 1,
            }
        }
        Ok(report)
    }
}

#[derive(Clone, Debug)]
pub struct PreviewWidgetMsg {
    pub id: String,
    pub family: Option<WidgetFamily>,
    pub appearance: Option<Appearance>,
    pub session: SessionId,
}

#[derive(Clone, Debug)]
pub struct PreviewOutput {
    pub result: WidgetPreviewResult,
    pub image_path: Option<PathBuf>,
    pub no_renderer: bool,
}

impl Message<PreviewWidgetMsg> for WidgetsActor {
    type Reply = Result<PreviewOutput, String>;

    async fn handle(
        &mut self,
        m: PreviewWidgetMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(spec) = self
            .store
            .get_spec(&m.id)
            .await
            .map_err(|e| format!("{e:#}"))?
        else {
            return Err(format!("widget `{}` not found", m.id));
        };
        let family = m
            .family
            .or_else(|| spec.families.first().copied())
            .unwrap_or(WidgetFamily::Medium);
        let frame = match spec.data.as_ref().and_then(WidgetDataSource::deck_id) {
            Some(did) => self.fetch_deck_frame(did).await,
            None => None,
        };
        let now = now_ms();
        let snapshot = build_snapshot(&spec, frame.as_ref(), now);
        let (default_w, default_h) = family.preview_size();

        let outcome = crate::render::render(
            &self.rt,
            RenderRequest {
                session: m.session,
                widget_id: spec.id.clone(),
                name: spec.name.clone(),
                family,
                appearance: m.appearance,
                snapshot: snapshot.clone(),
            },
        )
        .await;

        match outcome {
            Outcome::Done {
                width,
                height,
                png_base64,
                mut errors,
                client,
            } => {
                let mut saved_path: Option<PathBuf> = None;
                if let Some(b64) = png_base64 {
                    match save_preview_png(&self.rt.data_dir, &b64).await {
                        Ok(p) => saved_path = Some(p),
                        Err(e) => errors.push(e),
                    }
                }
                let result = WidgetPreviewResult {
                    widget_id: spec.id,
                    name: spec.name,
                    rev: spec.rev,
                    family,
                    width: if width > 0 { width } else { default_w },
                    height: if height > 0 { height } else { default_h },
                    client: Some(client),
                    image_path: saved_path.as_ref().map(|p| p.display().to_string()),
                    errors,
                    snapshot,
                };
                Ok(PreviewOutput {
                    result,
                    image_path: saved_path,
                    no_renderer: false,
                })
            }
            Outcome::NoRenderer => {
                let result = WidgetPreviewResult {
                    widget_id: spec.id,
                    name: spec.name,
                    rev: spec.rev,
                    family,
                    width: default_w,
                    height: default_h,
                    client: None,
                    image_path: None,
                    errors: vec![crate::render::NO_RENDERER_MSG.to_owned()],
                    snapshot,
                };
                Ok(PreviewOutput {
                    result,
                    image_path: None,
                    no_renderer: true,
                })
            }
            Outcome::Failed(reason) => Err(format!("widget_preview failed: {reason}")),
            Outcome::TimedOut => Err("widget_preview timed out waiting for renderer".into()),
            Outcome::Cancelled => Err("widget_preview cancelled".into()),
        }
    }
}

/// Dispatch a widget's `deck_action` button intent through the existing `deck_interact` path.
#[derive(Clone, Debug)]
pub struct InvokeDeckActionMsg {
    pub widget_id: String,
    pub deck_id: String,
    pub action: String,
    pub args: Option<Value>,
    pub caller_id: String,
    pub allow_mutating: bool,
}

impl Message<InvokeDeckActionMsg> for WidgetsActor {
    type Reply = Result<InteractResponse, String>;

    async fn handle(
        &mut self,
        m: InvokeDeckActionMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let Some(spec) = self
            .store
            .get_spec(&m.widget_id)
            .await
            .map_err(|e| format!("{e:#}"))?
        else {
            return Err(format!("widget `{}` not found", m.widget_id));
        };
        let deck_id = clean_deck_id(&m.deck_id);
        if !spec_declares_deck_action(&spec.layout, &deck_id, &m.action) {
            return Err(format!(
                "widget `{}` does not declare deck_action `{}` on deck `{deck_id}`",
                spec.id, m.action
            ));
        }
        let Some(decks_actor) = self.decks_actor() else {
            return Err("decks plugin is not running".into());
        };
        decks_actor
            .ask(decks::owner::InteractMsg {
                deck_id,
                request_id: format!("wact_{}", uuid::Uuid::now_v7().simple()),
                caller_id: m.caller_id,
                action: m.action,
                args: m.args.unwrap_or(Value::Object(Default::default())),
                expected_rev: None,
                timeout_ms: None,
                allow_mutating: m.allow_mutating,
            })
            .send()
            .await
            .map_err(|e| format!("{e}"))
    }
}

/// Verify that `layout` contains a `Button` whose `deck_action` matches `(deck_id, action)`
/// (either literally or via template). Prevents widgets from invoking undeclared Deck actions.
pub(crate) fn spec_declares_deck_action(node: &Node, deck_id: &str, action: &str) -> bool {
    match node {
        Node::Button {
            intent:
                crate::model::ButtonIntent::DeckAction {
                    deck,
                    action: declared_action,
                    ..
                },
            ..
        } => {
            let deck_matches = deck.contains("{{") || clean_deck_id(deck) == deck_id;
            let action_matches = declared_action.contains("{{") || declared_action == action;
            deck_matches && action_matches
        }
        Node::Stack { children, .. } => children
            .iter()
            .any(|c| spec_declares_deck_action(c, deck_id, action)),
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub struct RegisterPushTokenMsg {
    pub device_id: String,
    pub widget_id: String,
    pub push_token: String,
    pub app_id: Option<String>,
    pub sandbox: bool,
}

impl Message<RegisterPushTokenMsg> for WidgetsActor {
    type Reply = Result<(), String>;

    async fn handle(
        &mut self,
        m: RegisterPushTokenMsg,
        _: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        let token = m.push_token.trim().to_ascii_lowercase();
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("APNs widget push token must be 64 hex characters".into());
        }
        let device_id = m.device_id.trim();
        if device_id.is_empty() {
            return Err("device_id must not be empty".into());
        }
        let widget_id = m.widget_id.trim();
        if widget_id.is_empty() {
            return Err("widget_id must not be empty (use widget id or `*`)".into());
        }
        self.store
            .put_push_token(&WidgetPushTokenRow {
                device_id: device_id.to_owned(),
                widget_id: widget_id.to_owned(),
                push_token: token,
                app_id: m
                    .app_id
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| DEFAULT_IOS_APP_ID.to_owned()),
                sandbox: m.sandbox,
                updated_ms: now_ms(),
            })
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[derive(Clone, Debug)]
pub struct SyncWatchersMsg;

impl Message<SyncWatchersMsg> for WidgetsActor {
    type Reply = ();

    async fn handle(
        &mut self,
        _: SyncWatchersMsg,
        ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        self.reconcile_watchers(ctx.actor_ref().clone()).await;
    }
}
