use crate::{acp, api};
use agent::rpc_forward as forward;
use rpc::{RpcConfig, accept, configured_listen, engine};
use rpc_core::ModuleFactory;
use runtime::Runtime;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpListener;

/// Install immutable forwarding hooks that keep reading the current registries.
pub(crate) fn install_forward_hooks() {
    forward::install_forward_hooks(forward::ForwardHooks {
        sessions_running: || sessionsync::actor().is_some(),
        expected: sessionsync::owner::expected,
        attachment_name: artifact::mesh::attachment_name,
        attachments_dir: artifact::mesh::attachments_dir,
        fetch_attachment: |t, dir, name, prefer| {
            Box::pin(artifact::mesh::fetch_attachment_via(t, dir, name, prefer))
        },
        fetch_contact_file: |t, data_dir, holder, id, notice| {
            Box::pin(artifact::mesh::fetch_contact_file_via(
                t, data_dir, holder, id, notice,
            ))
        },
    });
    // 221 D15: an answer to a destination request runs on the engine that asked.
    secrets::rpc::install_engine_forward(|ext, engine, method, params| {
        Box::pin(forward::to_engine(ext, Some(engine), method, params))
    });
    // 225: the sealed vault's engine-to-engine calls ride the same `theuth/rpc/1` peer call, and
    // read the caller's authenticated endpoint id from the forwarded marker.
    secrets::seal::install_peer_call(std::sync::Arc::new(VaultPeers));
    secrets::seal::install_caller(|ext| ext.get::<forward::Forwarded>().map(|f| f.0.0.clone()));
}

/// 225: `secrets::seal::PeerCall` over [`forward::to_peer`]: one call, never a second hop.
struct VaultPeers;

impl secrets::seal::PeerCall for VaultPeers {
    fn call<'a>(
        &'a self,
        peer: &'a str,
        method: &'static str,
        params: serde_json::Value,
    ) -> futures::future::BoxFuture<'a, Result<Option<serde_json::Value>, String>> {
        Box::pin(async move {
            let ext = jsonrpsee::Extensions::new();
            forward::to_peer::<serde_json::Value>(
                &ext,
                &replica::PeerId(peer.to_owned()),
                method,
                params,
            )
            .await
            .map_err(|e| e.message().to_owned())
        })
    }
}

/// Install the existing forwarding and per-runtime insight hooks.
pub fn prepare(rt: &Runtime) {
    install_forward_hooks();
    agent::rpc_document::install_insight_hooks(rt);
}

/// Construct shared RPC state after installing plugin-owned startup hooks.
pub fn new_server(rt: Runtime) -> rpc_core::Server {
    prepare(&rt);
    rpc_core::Server::new(rt)
}

/// The plugin. Reads `<data_dir>/token` (creating it) and requires it as
/// `Authorization: Bearer <token>` on the WebSocket upgrade.
pub struct RpcPlugin {
    /// 63 §6.4: the server nobody asked for — the engine behind a `t`, `-p`
    /// or `--acp` without `--serve` — so every engine is attachable. Binds
    /// `rpc.listen` when the config sets one, else an ephemeral loopback
    /// port; a busy configured port falls back to ephemeral with a warning
    /// instead of failing the start. `false` = `--serve`/`--headless`: the
    /// configured address, bind failure fatal, as before.
    pub implicit: bool,
    /// Method assembly supplied by the composition root.
    pub module: ModuleFactory,
}

/// Any loopback port.
const EPHEMERAL: &str = "127.0.0.1:0";

#[async_trait::async_trait]
impl runtime::Plugin for RpcPlugin {
    fn name(&self) -> &'static str {
        "rpc"
    }

    async fn declare_wire(&mut self, rt: &Runtime) -> anyhow::Result<()> {
        use wire::RuntimeWire as _;
        rt.register_wire_event::<api::StreamControl>().await
    }

    async fn start(self: Box<Self>, rt: &Runtime) -> anyhow::Result<()> {
        let module = self.module;
        let mut cfg: RpcConfig = rt.section("rpc").unwrap_or_default();
        if self.implicit && configured_listen(rt).is_none() {
            cfg.listen = EPHEMERAL.to_owned();
        }
        platform::startup::phase("rpc-listen", "Opening the RPC listener", None);
        let rpc_methods = methods(rt.clone(), module).await;
        let addr = match serve_with_methods(rt, cfg.clone(), rpc_methods.clone()).await {
            Err(e) if self.implicit && cfg.listen != EPHEMERAL => {
                tracing::warn!(listen = %cfg.listen, error = %e, "rpc.listen busy; binding an ephemeral port");
                cfg.listen = EPHEMERAL.to_owned();
                serve_with_methods(rt, cfg, rpc_methods.clone()).await?
            }
            r => r?,
        };
        engine::set_listen(addr.to_string());
        // 254 P2: accepting connections; the plugins go on starting (`ready` once they and the login environment are up).
        platform::startup::serving();
        // 254 P1: the desktop's daemon (`THEUTH_LAUNCH`) hears this on its pty and checks the port at once
        // instead of at its next poll.
        if std::env::var_os("THEUTH_LAUNCH").is_some() {
            println!("theuth-listening {addr}");
        }
        // 222/254: the desktop's wait ends on this port. `ready` (everything started, the login environment too) is
        // written by the engine's main once the rest is up.
        // Stage reporter: post `ready` best-effort once the whole engine is up (254 P2: the port opens first now).
        tokio::spawn({
            let rt = rt.clone();
            async move {
                while rt.plugin_progress().await {}
                if !rt.shutdown.is_cancelled() {
                    update::stage::report_lifecycle(&rt, update::stage::Stage::Ready);
                }
            }
        });
        // The link plugin dispatches decrypted device requests into our
        // methods and serves ACP over mode-1 conns (32 §4.3); it registers
        // in its own start, so hand it the dispatch once it is there.
        let link_rt = rt.clone();
        tokio::spawn(async move {
            let rt = link_rt;
            if let Some(link) = rt.lookup_when::<link::LinkActor>(link::LINK_ACTOR).await {
                let acp: link::AcpServe = Arc::new(move |rt, ch: link::RecordChannel| {
                    Box::pin(acp::serve_records(rt, ch.inbound, ch.outbound, module))
                });
                let _ = link
                    .tell(link::SetDispatch {
                        methods: rpc_methods,
                        acp,
                    })
                    .await;
            }
        });
        // 42 §5.5: feed roster alerts into `link` so registered devices receive remote pushes.
        tokio::spawn(push_feed(rt.clone()));
        // 67 §4.2: the same ACP over the mesh's `theuth/acp/1` streams, and
        // mesh engines registered with `agent` as nodes.
        tokio::spawn(acp::serve_mesh(rt.clone(), module));
        Ok(())
    }
}

/// Extract the turn identifier from an [`roster::attention::AttentionItem`], if available.
fn attention_turn(item: &roster::attention::AttentionItem) -> Option<String> {
    if let Some(turn) = item.turn {
        return Some(turn.to_string());
    }
    // `finished:<session>:<turn>` encodes the turn id in the 3rd colon-delimited segment.
    if let Some(rest) = item.id.strip_prefix("finished:")
        && let Some((_, turn)) = rest.rsplit_once(':')
        && !turn.is_empty()
    {
        return Some(turn.to_owned());
    }
    None
}

/// Build the raw body string for a push alert from an [`roster::attention::AttentionItem`].
fn attention_body(item: &roster::attention::AttentionItem, event: u8) -> Option<String> {
    match event {
        link::push::EVENT_RESPONSE_READY => item
            .context
            .as_ref()
            .and_then(|c| c.last_reply.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| item.summary.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| item.detail.clone().filter(|s| !s.trim().is_empty())),
        link::push::EVENT_NEEDS_YOU => match item.kind {
            roster::attention::AttentionKind::Ask => item
                .ask
                .as_ref()
                .and_then(|a| a.questions.first())
                .map(|q| q.question.trim().to_owned())
                .filter(|s| !s.is_empty())
                .or_else(|| item.ask_line.clone().filter(|s| !s.trim().is_empty()))
                .or_else(|| item.detail.clone().filter(|s| !s.trim().is_empty()))
                .or_else(|| Some(item.title.clone()).filter(|s| !s.trim().is_empty())),
            roster::attention::AttentionKind::Approval => {
                if let Some(line) = item
                    .ask_line
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(line.to_owned())
                } else {
                    match (
                        item.tool
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        item.detail
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                    ) {
                        (Some(tool), Some(detail)) => Some(format!("{tool}: {detail}")),
                        (Some(tool), None) => Some(format!("Approve {tool}")),
                        (None, Some(detail)) => Some(detail.to_owned()),
                        (None, None) => Some(item.title.clone()).filter(|s| !s.trim().is_empty()),
                    }
                }
            }
            _ => item
                .ask_line
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(
                    || match (item.title.trim(), item.detail.as_deref().map(str::trim)) {
                        (t, Some(d)) if !t.is_empty() && !d.is_empty() => {
                            Some(format!("{t} — {d}"))
                        }
                        (t, _) if !t.is_empty() => Some(t.to_owned()),
                        (_, Some(d)) if !d.is_empty() => Some(d.to_owned()),
                        _ => None,
                    },
                ),
        },
        link::push::EVENT_TURN_FAILED => item
            .stop
            .as_ref()
            .and_then(|s| s.error.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| item.detail.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| item.summary.clone().filter(|s| !s.trim().is_empty())),
        _ => None,
    }
}

/// Maps one alert-bearing [`roster::attention::AttentionItem`] to a [`link::AlertNote`] (42 §5.5).
pub(crate) fn alert_note_of(item: &roster::attention::AttentionItem) -> Option<link::AlertNote> {
    let alert = item.alert.as_ref()?;
    let event = match alert.class {
        roster::alert::AlertClass::NeedsYou => link::push::EVENT_NEEDS_YOU,
        roster::alert::AlertClass::Finished => match item.stop.as_ref().map(|s| s.outcome) {
            Some(
                roster::attention::StopOutcome::Failed | roster::attention::StopOutcome::TimedOut,
            ) => link::push::EVENT_TURN_FAILED,
            Some(roster::attention::StopOutcome::Cancelled) => return None,
            Some(roster::attention::StopOutcome::Finished) | None => {
                link::push::EVENT_RESPONSE_READY
            }
        },
    };
    let title_name = item
        .path
        .first()
        .cloned()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| item.agent.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            item.asker
                .as_ref()
                .map(|a| a.role.clone())
                .filter(|s| !s.trim().is_empty())
        });
    let attention = (event == link::push::EVENT_NEEDS_YOU).then(|| item.id.clone());
    Some(link::AlertNote {
        id: alert.id.clone(),
        event,
        session: item.session.clone().filter(|s| !s.trim().is_empty()),
        turn: attention_turn(item),
        attention,
        title_name,
        subtitle: item.project.clone().filter(|s| !s.trim().is_empty()),
        body: attention_body(item, event),
        suppressed: false,
    })
}

/// Map roster attention items to push alerts, suppressing `EVENT_RESPONSE_READY`
/// for the session currently in an active Talk call (if any).
pub(crate) fn alert_notes_for_push(
    items: &[roster::attention::AttentionItem],
    active_talk_session: Option<runtime::SessionId>,
) -> Vec<link::AlertNote> {
    let mut notes: Vec<link::AlertNote> = items.iter().filter_map(alert_note_of).collect();
    if let Some(active) = active_talk_session {
        for note in &mut notes {
            if note.event == link::push::EVENT_RESPONSE_READY
                && note
                    .session
                    .as_deref()
                    .and_then(|s| s.parse::<runtime::SessionId>().ok())
                    == Some(active)
            {
                note.suppressed = true;
            }
        }
    }
    notes
}

#[derive(kameo::Actor)]
struct PushFeed {
    link: kameo::actor::ActorRef<link::LinkActor>,
    roster: kameo::actor::ActorRef<roster::attention::Attention>,
    #[cfg(feature = "talk")]
    talk_live: Option<tokio::sync::watch::Receiver<Option<talk::Active>>>,
}

impl PushFeed {
    #[cfg(feature = "talk")]
    async fn active_talk_session(&mut self) -> Option<runtime::SessionId> {
        if self.talk_live.is_none()
            && let Ok(Some(talk_actor)) =
                kameo::actor::ActorRef::<talk::Talk>::lookup(talk::TALK_ACTOR)
            && let Ok(rx) = talk_actor.ask(talk::WatchLiveTalk).await
        {
            self.talk_live = Some(rx);
        }
        let live = self.talk_live.as_ref().and_then(|rx| rx.borrow().clone());
        talk::active_call_session(live.as_ref())
    }

    #[cfg(not(feature = "talk"))]
    async fn active_talk_session(&mut self) -> Option<runtime::SessionId> {
        None
    }

    async fn sync(&mut self) {
        let Ok(items) = self.roster.ask(roster::attention::ListAttention).await else {
            return;
        };
        let active_talk = self.active_talk_session().await;
        let agents = kameo::actor::ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR)
            .ok()
            .flatten();
        let mut notes = alert_notes_for_push(&items, active_talk);
        // Enrich unsuppressed `EVENT_RESPONSE_READY` with the actual final assistant reply text
        // when available so the encrypted push preview gets the real reply (markdown stripped on
        // the link side).
        if let Some(agents) = agents {
            for note in &mut notes {
                if note.event != link::push::EVENT_RESPONSE_READY || note.suppressed {
                    continue;
                }
                let Some(sid) = note
                    .session
                    .as_deref()
                    .and_then(|s| s.parse::<runtime::SessionId>().ok())
                else {
                    continue;
                };
                if let Ok(loaded) = agents
                    .ask(agent::LoadSession {
                        session: sid,
                        before: None,
                        limit: Some(12),
                        settled_only: false,
                    })
                    .await
                    && let Some((reply_text, reply_turn)) =
                        loaded.history.iter().rev().find_map(|entry| match entry {
                            agent::HistoryEntry::Assistant { text, turn, .. }
                                if !text.trim().is_empty() =>
                            {
                                Some((text.clone(), *turn))
                            }
                            _ => None,
                        })
                {
                    note.body = Some(reply_text);
                    if note.turn.is_none() {
                        note.turn = reply_turn.map(|t| t.to_string());
                    }
                }
            }
        }
        let _ = self.link.tell(link::Alerts(notes)).await;
    }
}

#[cfg(feature = "talk")]
struct AttachTalkWatch(tokio::sync::watch::Receiver<Option<talk::Active>>);

#[cfg(feature = "talk")]
impl kameo::message::Message<AttachTalkWatch> for PushFeed {
    type Reply = ();

    async fn handle(&mut self, m: AttachTalkWatch, _: &mut kameo::message::Context<Self, ()>) {
        self.talk_live = Some(m.0);
    }
}

struct PushFeedInit;

impl kameo::message::Message<PushFeedInit> for PushFeed {
    type Reply = ();

    async fn handle(&mut self, _: PushFeedInit, _: &mut kameo::message::Context<Self, ()>) {
        self.sync().await;
    }
}

impl kameo::message::Message<roster::attention::AttentionChanged> for PushFeed {
    type Reply = ();

    async fn handle(
        &mut self,
        m: roster::attention::AttentionChanged,
        _: &mut kameo::message::Context<Self, ()>,
    ) {
        if m.alerts_changed {
            self.sync().await;
        }
    }
}

/// Bridge roster alert changes to `link::LinkActor` without coupling `link` to `roster` (42 §5.5).
async fn push_feed(rt: Runtime) {
    let (link_actor, roster_actor) = tokio::join!(
        rt.lookup_when::<link::LinkActor>(link::LINK_ACTOR),
        rt.lookup_when::<roster::attention::Attention>(roster::attention::ATTENTION_ACTOR),
    );
    let (Some(link), Some(roster)) = (link_actor, roster_actor) else {
        return;
    };
    let feed = <PushFeed as kameo::actor::Spawn>::spawn_with_mailbox(
        PushFeed {
            link,
            roster,
            #[cfg(feature = "talk")]
            talk_live: None,
        },
        runtime::subscriber_mailbox(),
    );
    #[cfg(feature = "talk")]
    {
        let rt_talk = rt.clone();
        let feed_talk = feed.clone();
        tokio::spawn(async move {
            if let Some(talk_actor) = rt_talk.lookup_when::<talk::Talk>(talk::TALK_ACTOR).await
                && let Ok(rx) = talk_actor.ask(talk::WatchLiveTalk).await
            {
                let _ = feed_talk.tell(AttachTalkWatch(rx)).await;
            }
        });
    }
    rt.subscribe::<PushFeed, roster::attention::AttentionChanged>(&feed)
        .await;
    let _ = feed.tell(PushFeedInit).await;
    rt.shutdown.cancelled().await;
    feed.kill();
}

/// Assemble RPC methods over the single owner-declared wire feed.
pub async fn methods(rt: Runtime, module: ModuleFactory) -> jsonrpsee::Methods {
    use wire::RuntimeWire as _;
    rt.register_wire_event::<api::StreamControl>()
        .await
        .expect("rpc.stream contract");
    let methods: jsonrpsee::Methods = module(new_server(rt.clone())).into();
    // 254 P2: the port opens before the plugins finish; an early call waits for its area or says `starting: <phase>`.
    // Every transport (socket, link, local client, `engine_call`) dispatches into these same wrapped methods.
    rpc_core::gate::set_starting_label(platform::startup::starting_label);
    let methods = rpc_core::gate::gate(&rt, methods);
    // 227: `engine_call` for this engine dispatches into this same API.
    agent::rpc_machines::install_local_api(&rt, &methods);
    methods
}

/// Start the server; returns the bound address. The server
/// stops when `rt.shutdown` is cancelled.
pub async fn serve(
    rt: &Runtime,
    cfg: RpcConfig,
    module: ModuleFactory,
) -> anyhow::Result<SocketAddr> {
    let methods = methods(rt.clone(), module).await;
    serve_with_methods(rt, cfg, methods).await
}

async fn serve_with_methods(
    rt: &Runtime,
    cfg: RpcConfig,
    methods: jsonrpsee::Methods,
) -> anyhow::Result<SocketAddr> {
    let token_path = rt.data_dir.join("token");
    let token = load_token(&token_path)?;
    let listener = TcpListener::bind(cfg.listen.as_str()).await?;
    let addr = listener.local_addr()?;
    // 210 §5.6: a public share may never proxy to the engine's own RPC listener.
    share::sources::register_own_port(addr.port());
    tracing::info!(%addr, token = %token_path.display(), "rpc listening");
    let shutdown = rt.shutdown.clone();
    tokio::spawn(accept(listener, methods, token, async move {
        shutdown.cancelled().await;
    }));
    Ok(addr)
}

/// Read the token, or create it (64 hex chars, owner-only).
fn load_token(path: &Path) -> anyhow::Result<Arc<str>> {
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim();
        if !t.is_empty() {
            return Ok(t.into());
        }
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    platform::files::write_private(path, token.as_bytes())?;
    Ok(token.into())
}

#[cfg(test)]
mod push_feed_tests {
    use super::alert_note_of;
    use roster::alert::{Alert, AlertClass};
    use roster::attention::{AttentionItem, AttentionKind, AttentionStop, StopOutcome};

    fn item_with(
        kind: AttentionKind,
        class: AlertClass,
        outcome: Option<StopOutcome>,
    ) -> AttentionItem {
        let mut it = AttentionItem::new("id:1".into(), kind, "title".into(), None, 100);
        it.alert = Some(Alert {
            id: "id:1@100".into(),
            class,
            why: "why".into(),
            at_ms: 100,
        });
        it.stop = outcome.map(|o| AttentionStop {
            outcome: o,
            reason: String::new(),
            error: None,
        });
        it
    }

    #[test]
    fn maps_roster_alerts_to_push_events() {
        let no_alert = AttentionItem::new(
            "approval:1".into(),
            AttentionKind::Approval,
            "t".into(),
            None,
            1,
        );
        assert_eq!(alert_note_of(&no_alert), None);

        let needs = item_with(AttentionKind::Approval, AlertClass::NeedsYou, None);
        assert_eq!(
            alert_note_of(&needs),
            Some(link::AlertNote {
                id: "id:1@100".into(),
                event: link::push::EVENT_NEEDS_YOU,
                session: None,
                turn: None,
                attention: Some("id:1".into()),
                title_name: None,
                subtitle: None,
                body: Some("title".into()),
                suppressed: false,
            })
        );

        let finished_ok = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        assert_eq!(
            alert_note_of(&finished_ok).unwrap().event,
            link::push::EVENT_RESPONSE_READY
        );

        let finished_none = item_with(AttentionKind::Finished, AlertClass::Finished, None);
        assert_eq!(
            alert_note_of(&finished_none).unwrap().event,
            link::push::EVENT_RESPONSE_READY
        );

        let failed = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Failed),
        );
        assert_eq!(
            alert_note_of(&failed).unwrap().event,
            link::push::EVENT_TURN_FAILED
        );

        let timed_out = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::TimedOut),
        );
        assert_eq!(
            alert_note_of(&timed_out).unwrap().event,
            link::push::EVENT_TURN_FAILED
        );

        let cancelled = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Cancelled),
        );
        assert_eq!(
            alert_note_of(&cancelled),
            None,
            "cancelled turns never push"
        );
    }

    #[test]
    fn maps_rich_fields_for_response_ready_and_needs_you() {
        let mut resp = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp.id = "finished:sess-1:42".into();
        resp.session = Some("sess-1".into());
        resp.path = vec!["Release checklist".into()];
        resp.project = Some("theuth".into());
        resp.summary = Some("All green on main.".into());
        let note = alert_note_of(&resp).unwrap();
        assert_eq!(note.event, link::push::EVENT_RESPONSE_READY);
        assert_eq!(note.session.as_deref(), Some("sess-1"));
        assert_eq!(note.turn.as_deref(), Some("42"));
        assert_eq!(note.attention, None);
        assert_eq!(note.title_name.as_deref(), Some("Release checklist"));
        assert_eq!(note.subtitle.as_deref(), Some("theuth"));
        assert_eq!(note.body.as_deref(), Some("All green on main."));

        let mut approval = item_with(AttentionKind::Approval, AlertClass::NeedsYou, None);
        approval.id = "approval:999".into();
        approval.session = Some("sess-2".into());
        approval.agent = Some("builder".into());
        approval.project = Some("core".into());
        approval.tool = Some("bash".into());
        approval.detail = Some("cargo test -p link".into());
        let note2 = alert_note_of(&approval).unwrap();
        assert_eq!(note2.event, link::push::EVENT_NEEDS_YOU);
        assert_eq!(note2.session.as_deref(), Some("sess-2"));
        assert_eq!(note2.attention.as_deref(), Some("approval:999"));
        assert_eq!(note2.title_name.as_deref(), Some("builder"));
        assert_eq!(note2.subtitle.as_deref(), Some("core"));
        assert_eq!(note2.body.as_deref(), Some("bash: cargo test -p link"));
    }

    #[test]
    fn suppresses_response_ready_only_for_active_talk_session() {
        let s_call = runtime::SessionId::new();
        let s_other = runtime::SessionId::new();

        let mut resp_call = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp_call.id = format!("finished:{s_call}:1");
        resp_call.session = Some(s_call.to_string());

        let mut resp_other = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp_other.id = format!("finished:{s_other}:1");
        resp_other.session = Some(s_other.to_string());

        let mut failed_call = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Failed),
        );
        failed_call.id = format!("finished:{s_call}:2");
        failed_call.session = Some(s_call.to_string());

        let mut needs_call = item_with(AttentionKind::Approval, AlertClass::NeedsYou, None);
        needs_call.id = "approval:1".into();
        needs_call.session = Some(s_call.to_string());

        let items = vec![resp_call, resp_other, failed_call, needs_call];

        // Active Talk call on `s_call`: suppress ONLY `EVENT_RESPONSE_READY` for `s_call`.
        let notes = super::alert_notes_for_push(&items, Some(s_call));
        assert_eq!(notes.len(), 4);
        assert!(
            notes[0].suppressed,
            "response_ready for active call session must be suppressed"
        );
        assert!(
            !notes[1].suppressed,
            "response_ready for a different session must still push"
        );
        assert!(
            !notes[2].suppressed,
            "turn_failed must not be suppressed during an active call"
        );
        assert!(
            !notes[3].suppressed,
            "needs_you must not be suppressed during an active call"
        );

        // Call ended (or not yet connected -> None): response_ready for `s_call` IS sent.
        let after_call = super::alert_notes_for_push(&items, None);
        assert!(
            after_call.iter().all(|n| !n.suppressed),
            "when no Talk call is active, all alerts push"
        );
    }

    #[cfg(feature = "talk")]
    #[test]
    fn talk_call_starting_vs_connected_vs_ended_drives_push_suppression() {
        let s_call = runtime::SessionId::new();
        let s_other = runtime::SessionId::new();

        let mut resp_call = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp_call.id = format!("finished:{s_call}:1");
        resp_call.session = Some(s_call.to_string());

        let mut resp_other = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp_other.id = format!("finished:{s_other}:1");
        resp_other.session = Some(s_other.to_string());

        let items = vec![resp_call, resp_other];

        // 1. Starting / not yet connected: watch is None or State::Idle -> NOT active -> push IS sent.
        let idle = talk::Active {
            id: talk::TalkId::new(),
            session: s_call,
            state: talk::State::Idle,
            aec: talk::Aec::None,
        };
        let notes_not_started =
            super::alert_notes_for_push(&items, talk::active_call_session(None));
        assert!(notes_not_started.iter().all(|n| !n.suppressed));
        let notes_idle =
            super::alert_notes_for_push(&items, talk::active_call_session(Some(&idle)));
        assert!(
            notes_idle.iter().all(|n| !n.suppressed),
            "starting/idle call must not suppress pushes before audio is live"
        );

        // 2. Connected call (Listening/Thinking/Working/Speaking/Holding/Interrupted):
        //    suppress response_ready for `s_call`, keep `s_other` unsuppressed.
        for state in [
            talk::State::Listening,
            talk::State::Thinking,
            talk::State::Working,
            talk::State::Speaking,
            talk::State::Holding,
            talk::State::Interrupted,
        ] {
            let live = talk::Active {
                state,
                ..idle.clone()
            };
            let notes = super::alert_notes_for_push(&items, talk::active_call_session(Some(&live)));
            assert!(
                notes[0].suppressed,
                "active call in {state:?} must suppress response_ready on call session"
            );
            assert!(
                !notes[1].suppressed,
                "active call in {state:?} must not suppress response_ready on another session"
            );
        }

        // 3. Call ends before the reply finishes (watch transitions to None) -> push IS sent.
        let notes_ended = super::alert_notes_for_push(&items, talk::active_call_session(None));
        assert!(notes_ended.iter().all(|n| !n.suppressed));
    }

    #[cfg(feature = "talk")]
    #[tokio::test]
    async fn talk_watch_channel_reflects_live_transitions_for_push_feed() {
        let rt = runtime::Runtime::new(figment::Figment::new(), std::env::temp_dir());
        let talk_actor = <talk::Talk as kameo::actor::Spawn>::spawn(talk::Talk::new(
            rt,
            talk::TalkConfig::default(),
        ));
        let rx = talk_actor.ask(talk::WatchLiveTalk).await.unwrap();
        // Before any call connects, WatchLiveTalk yields None -> push IS sent.
        assert_eq!(talk::active_call_session(rx.borrow().as_ref()), None);

        // Simulated live watch transition: starting (None) -> active (Listening) -> ended (None).
        let s_call = runtime::SessionId::new();
        let (tx, rx_sim) = tokio::sync::watch::channel::<Option<talk::Active>>(None);
        let mut resp = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Finished),
        );
        resp.id = format!("finished:{s_call}:7");
        resp.session = Some(s_call.to_string());
        let items = vec![resp];

        assert!(
            !super::alert_notes_for_push(
                &items,
                talk::active_call_session(rx_sim.borrow().as_ref()),
            )[0]
            .suppressed
        );

        tx.send(Some(talk::Active {
            id: talk::TalkId::new(),
            session: s_call,
            state: talk::State::Speaking,
            aec: talk::Aec::None,
        }))
        .unwrap();
        assert!(
            super::alert_notes_for_push(
                &items,
                talk::active_call_session(rx_sim.borrow().as_ref()),
            )[0]
            .suppressed
        );

        tx.send(None).unwrap();
        assert!(
            !super::alert_notes_for_push(
                &items,
                talk::active_call_session(rx_sim.borrow().as_ref()),
            )[0]
            .suppressed
        );
    }

    /// Every alert-bearing kind keeps its session (the chat a push tap opens) and, for
    /// `needs_you`, its attention id (what an attention-only tap opens in the Inbox).
    #[test]
    fn keeps_session_and_attention_for_every_alerting_kind() {
        let needs_you = [
            (AttentionKind::Approval, "approval:1"),
            (AttentionKind::Ask, "ask:1"),
            (AttentionKind::Decision, "decision:t1:d1"),
            (AttentionKind::Review, "review:t1"),
            (AttentionKind::Blocked, "blocked:t1"),
            (AttentionKind::Hire, "hire:amy"),
            (AttentionKind::Handoff, "handoff:1"),
            (AttentionKind::Secret, "secret:1"),
            (AttentionKind::Resume, "resume:s:1"),
            (AttentionKind::Budget, "budget:cap"),
            (AttentionKind::Home, "node:e2"),
            (AttentionKind::ContactFirst, "contact_first:1"),
        ];
        for (kind, id) in needs_you {
            let mut it = item_with(kind, AlertClass::NeedsYou, None);
            it.id = id.into();
            it.session = Some("sess-9".into());
            let note = alert_note_of(&it).unwrap();
            assert_eq!(note.event, link::push::EVENT_NEEDS_YOU, "{id}");
            assert_eq!(note.session.as_deref(), Some("sess-9"), "{id}");
            assert_eq!(note.attention.as_deref(), Some(id), "{id}");

            // No session (a task review with no chat, a home item): attention-only.
            it.session = None;
            let bare = alert_note_of(&it).unwrap();
            assert_eq!(bare.session, None, "{id}");
            assert_eq!(bare.attention.as_deref(), Some(id), "{id}");
        }

        let mut finished = item_with(
            AttentionKind::Finished,
            AlertClass::Finished,
            Some(StopOutcome::Failed),
        );
        finished.id = "finished:sess-9:3".into();
        finished.session = Some("sess-9".into());
        let note = alert_note_of(&finished).unwrap();
        assert_eq!(note.event, link::push::EVENT_TURN_FAILED);
        assert_eq!(note.session.as_deref(), Some("sess-9"));
        assert_eq!(note.attention, None);
    }
}
