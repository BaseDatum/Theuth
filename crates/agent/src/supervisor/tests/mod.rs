mod approvals;
mod catalog_live;
mod children_acp;
mod children_limits;
mod children_pools;
mod children_reparent;
mod children_spawn;
mod children_stop;
mod children_timers;
mod compact;
mod core;
mod delivery;
mod desks;
mod jobs;
mod peers;
mod peers_forward;
mod providers;
mod restart;
include!("quiet_children_tests.rs");
mod role_models;
mod roster;
mod sessions;
mod settings;
mod skill_ops;
mod startup;
mod subagent_profiles;
include!("subagent_waiting_activity_tests.rs");
mod turns;

    use super::*;

    use crate::CreateSessionOptions;

    use crate::ObservedState;

    use crate::context::ContextAttachment;


    /// Whether a Google key env var is set (process-global, not exercised).
    fn google_env() -> bool {
        [
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_GENERATIVE_AI_API_KEY",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    }


    /// A fixed local wall clock for wrapper `at` attributes.
    fn at() -> chrono::DateTime<chrono::Local> {
        use chrono::TimeZone as _;
        chrono::Local
            .with_ymd_and_hms(2026, 9, 28, 14, 3, 0)
            .unwrap()
    }


    /// An `Agents` value (no actor, no tool registry) over a temp store: the
    /// supervisor's own sequencing runs inline and its ledger is readable.
    /// Session actors it spawns are real; with no registry their turns end
    /// as `error` before any model is called.
    async fn agents() -> (crate::TestDir, Agents) {
        agents_with(false).await
    }


    /// [`agents`] with `agent.communication` preset. Shared with the network
    /// module's tests, which drive the same value through its hooks.
    pub(crate) async fn agents_with(communication: bool) -> (crate::TestDir, Agents) {
        let scratch = crate::test_dir("agents");
        let a = agents_on(scratch.path().to_path_buf(), None, communication).await;
        (scratch, a)
    }


    /// [`agents_with`] over `dir`'s store opened as mesh engine `engine`
    /// (69 P: two of these, each holding the other's rows, are two engines).
    /// [`agents_on`] whose providers named `ns` hold credentials (a fake gateway's).
    pub(crate) async fn agents_with_keys(dir: PathBuf, ns: &'static str) -> Agents {
        let mut a = agents_on(dir, None, false).await;
        a.configured = Arc::new(move |n: &str| n == ns);
        a
    }


    pub(crate) async fn agents_on(
        dir: PathBuf,
        engine: Option<&str>,
        communication: bool,
    ) -> Agents {
        std::fs::create_dir_all(&dir).unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir);
        bare_agents(rt, engine, communication).await
    }


    /// A catalog with an image-capable `testvis/eyes`, a text-only
    /// `testvis/blind`, and a second provider also offering `eyes`.
    fn vision_catalog(dir: &Path) -> Catalog {
        let model = |id: &str, image: bool| {
            serde_json::json!({
                "id": id, "name": id,
                "limit": { "context": 100_000, "output": 4_096 },
                "image": image
            })
        };
        let user = serde_json::json!({
            "testvis": {
                "id": "testvis", "name": "Test Vision",
                "models": { "eyes": model("eyes", true), "blind": model("blind", false) }
            },
            "othervis": {
                "id": "othervis", "name": "Other",
                "models": { "eyes": model("eyes", true) }
            }
        });
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        Catalog::load(dir)
    }


    /// 194: `testfx/think` (takes off|low|high) and `testfx/plain` (no
    /// effort) as `a`'s catalog, `testfx` configured.
    fn role_effort_models(a: &mut Agents) {
        let dir = a.rt.data_dir.clone();
        let model = |id: &str, efforts: Option<&[&str]>| {
            let mut m = serde_json::json!({
                "id": id, "name": id, "image": true,
                "limit": { "context": 100_000, "output": 4_096 }
            });
            if let Some(v) = efforts {
                m["reasoning"] = true.into();
                m["reasoning_options"] = serde_json::json!([{"type": "effort", "values": v}]);
            }
            m
        };
        let user = serde_json::json!({ "testfx": { "id": "testfx", "name": "FX", "models": {
            "think": model("think", Some(&["low", "high"])),
            "plain": model("plain", None),
        }}});
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        a.catalog = Arc::new(Catalog::load(&dir));
        a.configured = Arc::new(|ns: &str| ns == "testfx");
    }


    /// 194: `testvis/think` takes `off|low|high`, `testvis/blind` no effort.
    fn effort_catalog(dir: &Path) -> Catalog {
        let model = |id: &str, efforts: bool| {
            let mut m = serde_json::json!({
                "id": id, "name": id,
                "limit": { "context": 100_000, "output": 4_096 }
            });
            if efforts {
                m["reasoning_options"] =
                    serde_json::json!([{ "type": "effort", "values": ["low", "high"] }]);
            }
            m
        };
        let user = serde_json::json!({
            "testvis": {
                "id": "testvis", "name": "Test",
                "models": { "think": model("think", true), "blind": model("blind", false) }
            }
        });
        std::fs::write(dir.join("models.json"), user.to_string()).unwrap();
        Catalog::load(dir)
    }


    /// `ask` → the effort stored on a new native child of the parent (test-only spawn
    /// through the live actor, as `spawn_subagent` without `model`/`effort`).
    #[derive(Clone, Copy, Debug)]
    struct SpawnKid(SessionId);


    impl Message<SpawnKid> for Agents {
        type Reply = Option<String>;

        async fn handle(
            &mut self,
            m: SpawnKid,
            _: &mut Context<Self, Self::Reply>,
        ) -> Option<String> {
            let kid = SessionId::new();
            self.session(Some(kid), Some((m.0, "kid")), None, (None, None))
                .await
                .unwrap();
            self.store.session(kid).await.unwrap().unwrap().effort
        }
    }


    /// The effort stored on `id`'s row.
    async fn row_effort_of(store: &Store, id: SessionId) -> Option<String> {
        store.session(id).await.unwrap().unwrap().effort
    }


    /// A new root through the live actor.
    async fn new_root(agents: &ActorRef<Agents>) -> SessionId {
        agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session
    }


    /// `ask` → the desk sessions with a model entry (test-only inspection).
    #[derive(Clone, Copy, Debug)]
    struct DeskModelKeys;


    impl Message<DeskModelKeys> for Agents {
        type Reply = Vec<SessionId>;

        async fn handle(
            &mut self,
            _: DeskModelKeys,
            _: &mut Context<Self, Self::Reply>,
        ) -> Vec<SessionId> {
            self.desk_models.keys().copied().collect()
        }
    }


    /// The `agent:` section of a written config.yaml, as the engine would load it.
    fn agent_section(yaml: &str) -> AgentConfig {
        let file: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        serde_yaml::from_value(file["agent"].clone()).unwrap()
    }


    /// A contact of three machines for [`PeerPlan::finish`]: each answers its own ids (as
    /// sort keys) below `after`, up to `limit`; a machine in `down` answers nothing.
    struct Members {
        rows: Vec<(&'static str, Vec<u128>)>,
        down: parking_lot::Mutex<Vec<&'static str>>,
    }


    #[async_trait::async_trait]
    impl crate::communication::network::PeerSender for Members {
        async fn send(
            &self,
            _: crate::communication::network::OutboundPeerMessage,
        ) -> Result<
            crate::communication::network::RemoteReply,
            crate::communication::network::RemoteSendError,
        > {
            Err(crate::communication::network::RemoteSendError::Refused(
                "no".into(),
            ))
        }

        async fn list_sessions(
            &self,
            req: crate::communication::network::access::ListRequest,
        ) -> Result<crate::communication::network::access::ContactListing, String> {
            use crate::communication::network::access::{
                ContactListing, ListedRow, ListedSession, member_page,
            };
            let down = self.down.lock().clone();
            let limit = usize::from(req.limit);
            let (mut rows, mut partial, mut full) = (Vec::new(), Vec::new(), false);
            for (m, ids) in &self.rows {
                if down.contains(m) {
                    partial.push((*m).to_owned());
                    continue;
                }
                let mine = ids
                    .iter()
                    .map(|n| ListedSession {
                        session: SessionId(Uuid::from_u128(*n)),
                        title: Some(format!("s{n}")),
                        kind: PeerKind::Native,
                        state: PeerState::Idle,
                        send: true,
                        reply: true,
                        activity: None,
                    })
                    .collect();
                let page = member_page(mine, req.after, req.limit);
                full |= page.len() >= limit;
                rows.extend(page.into_iter().map(|s| ListedRow {
                    machine: (*m).to_owned(),
                    session: s,
                }));
            }
            rows.sort_by_key(|r| std::cmp::Reverse(r.session.session.0));
            rows.dedup_by_key(|r| r.session.session);
            let trimmed = rows.len() > limit;
            rows.truncate(limit);
            let cursor = (full || trimmed)
                .then(|| rows.last().map(|r| r.session.session))
                .flatten();
            Ok(ContactListing {
                rows,
                partial,
                cursor,
            })
        }
    }


    /// A subagent of `p` named `name`, registered as a session.
    async fn kid(a: &mut Agents, p: SessionId, name: &str) -> SessionId {
        let id = SessionId::new();
        a.session(Some(id), Some((p, name)), None, (None, None))
            .await
            .unwrap();
        id
    }


    /// `child`'s turn `ct` entered and returned in the ledger.
    fn child_turn(a: &mut Agents, child: SessionId, ct: TurnId, returned: bool) {
        a.ledger.entered(TurnEntered {
            session: child,
            turn: Some(ct),
        });
        if returned {
            a.ledger.returned(TurnReturned {
                session: child,
                turn: Some(ct),
            });
        }
    }


    /// An accepted request `from → to` with a live waiter on it.
    async fn awaited(
        a: &mut Agents,
        from: SessionId,
        to: SessionId,
    ) -> (Uuid, oneshot::Receiver<PeerReceipt>) {
        let generation = a.communication.0.write().route(from, to).unwrap();
        let receipt = a
            .store
            .accept_exchange(&AcceptExchange {
                sender: &format!("session:{from}"),
                recipient: &format!("session:{to}"),
                sender_session: Some(from),
                recipient_session: Some(to),
                request_id: None,
                reply_to: None,
                request_scope: None,
                generation: generation.revision() as i64,
                body: "question",
            })
            .await
            .unwrap();
        let rx = a
            .wait(from, format!("session:{to}"), receipt.id, generation)
            .unwrap();
        (receipt.id, rx)
    }


    /// Ticket id named by a `Ledger::activity` pending-input reason.
    fn pending_ticket(why: &str) -> u64 {
        let mut words = why.split(' ');
        assert_eq!(words.next(), Some("input"), "{why}");
        words.next().unwrap().parse().unwrap()
    }


    /// A certified root in turn `t` with its opener consumed.
    pub(crate) async fn in_turn(a: &mut Agents) -> (SessionId, TurnId) {
        a.ledger.certify();
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let t = TurnId::new();
        let opener = a.ledger.admit(p, InputOrigin::External, None);
        a.ledger.entered(TurnEntered {
            session: p,
            turn: Some(t),
        });
        a.ledger.consumed(InputConsumed {
            session: p,
            id: opener.id,
            turn: t,
        });
        assert_eq!(a.ledger.activity(p), None);
        (p, t)
    }


    /// Every `AgentEvent` on a fixture's bus, in order.
    #[derive(kameo::Actor)]
    struct Sink(Arc<parking_lot::Mutex<Vec<AgentEvent>>>);


    impl Message<AgentEvent> for Sink {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, Self::Reply>) {
            self.0.lock().push(e);
        }
    }


    /// The handler's `Err(String)` of an `ask` (kameo lifts it into
    /// `SendError::HandlerError`); panics on `Ok` or a transport failure.
    fn refused<T: std::fmt::Debug, M>(r: Result<T, SendError<M, String>>) -> String {
        match r {
            Err(SendError::HandlerError(e)) => e,
            Ok(v) => panic!("expected a refusal, got {v:?}"),
            Err(e) => panic!("send failed: {e}"),
        }
    }


    /// `CreateSession` for a private root through a spawned supervisor. No
    /// tool registry runs in these tests, so the participant barrier is
    /// bypassed (`Agents::registry` → `Ok(None)` under `cfg(test)`); the
    /// barrier itself is covered by the tools crate.
    async fn open_private(
        agents: &ActorRef<Agents>,
        peer: u64,
        closed: CancellationToken,
    ) -> SessionOpen {
        agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    retention: Retention::Private,
                    project: Some("ops".into()),
                    view: Some("v1".into()),
                    ..Default::default()
                },
                peer: Some((peer, closed)),
            })
            .await
            .unwrap()
    }


    // ---- 69 P: peer messages follow the owner --------------------------------

    /// Two engines `a` and `b` over one loopback switch, each holding both
    /// rows: `a_root` owned by `a`, `b_root` owned by `b`, both `owner`
    /// scope (the rows are seeded through a store opened as the owning
    /// engine, then re-opened as this one — the shape a replica holds).
    struct TwoEngines {
        a: Agents,
        b: Agents,
        a_root: SessionId,
        b_root: SessionId,
        net: Vec<Arc<peer_mesh::loopback::Loop>>,
        _scratch: crate::TestDir,
    }


    async fn seed(dir: &Path, as_engine: &str, id: SessionId) {
        let s = Store::open(
            &dir.join("sessions.sqlite"),
            Some(mesh::EngineId(as_engine.into())),
        )
        .await
        .unwrap();
        s.create_session(id, "m", None, None, None).await.unwrap();
        s.set_root_scope(id, PeerScope::Owner, None).await.unwrap();
        s.close().await;
    }


    async fn two_engines() -> TwoEngines {
        two_engines_as("a", "b").await
    }


    /// [`two_engines`] under other engine ids (a test that sets the process-wide
    /// `mesh.messaging_off` must not touch the others' `a` and `b`).
    async fn two_engines_as(na: &str, nb: &str) -> TwoEngines {
        let scratch = crate::test_dir("69p");
        let (dir_a, dir_b) = (scratch.path().join("a"), scratch.path().join("b"));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let (a_root, b_root) = (SessionId::new(), SessionId::new());
        for dir in [&dir_a, &dir_b] {
            seed(dir, na, a_root).await;
            seed(dir, nb, b_root).await;
        }
        let net = peer_mesh::loopback::nodes(&[na, nb]);
        let mut a = agents_on(dir_a, Some(na), true).await;
        let mut b = agents_on(dir_b, Some(nb), true).await;
        a.transport = Some(net[0].clone());
        b.transport = Some(net[1].clone());
        for x in [&mut a, &mut b] {
            x.mirror(a_root).await;
            x.mirror(b_root).await;
        }
        TwoEngines {
            a,
            b,
            a_root,
            b_root,
            net,
            _scratch: scratch,
        }
    }


    /// The owner side of `theuth/rpc/1` for one engine, as `rpc::forward::serve`
    /// and `api::peer_deliver` do it: one request line per stream, dispatched
    /// into the supervisor's [`Agents::peer_deliver`], one response line.
    fn serve_peer_deliver(
        t: Arc<peer_mesh::loopback::Loop>,
        agents: Arc<tokio::sync::Mutex<Agents>>,
    ) {
        use replica::Transport;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::spawn(async move {
            while let Ok((_, stream)) = t.accept(replica::ALPN_RPC).await {
                let agents = agents.clone();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(stream);
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(req["method"], peer_mesh::METHOD);
                    let session: SessionId =
                        serde_json::from_value(req["params"][0].clone()).unwrap();
                    let envelope: PeerEnvelope =
                        serde_json::from_value(req["params"][1].clone()).unwrap();
                    let rp = match agents
                        .lock()
                        .await
                        .peer_deliver(PeerDeliver {
                            session,
                            envelope,
                            forwarder: None,
                        })
                        .await
                    {
                        Ok(r) => serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": r}),
                        Err(e) => {
                            serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": e.to_string()}})
                        }
                    };
                    write.write_all(format!("{rp}\n").as_bytes()).await.unwrap();
                    write.flush().await.unwrap();
                });
            }
        });
    }


    fn deliver(
        from: SessionId,
        to: SessionId,
        text: &str,
        await_reply: bool,
        reply_to: Option<Uuid>,
    ) -> Deliver {
        Deliver {
            from,
            to: format!("session:{to}"),
            text: text.into(),
            await_reply,
            reply_to,
            request_id: None,
            admitted: CancellationToken::new(),
        }
    }


    fn envelope_from(from: SessionId) -> PeerEnvelope {
        PeerEnvelope {
            id: Uuid::now_v7(),
            from,
            text: "hi".into(),
            reply_to: None,
            request_id: None,
            chain: 0,
        }
    }


    /// The owner side of `theuth/rpc/1` through the supervisor actor's mailbox, as
    /// `api::peer_deliver` asks it.
    fn serve_through_mailbox(t: Arc<peer_mesh::loopback::Loop>, agents: ActorRef<Agents>) {
        use replica::Transport;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::spawn(async move {
            while let Ok((_, stream)) = t.accept(replica::ALPN_RPC).await {
                let agents = agents.clone();
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(stream);
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let deliver = PeerDeliver {
                        session: serde_json::from_value(req["params"][0].clone()).unwrap(),
                        envelope: serde_json::from_value(req["params"][1].clone()).unwrap(),
                        forwarder: None,
                    };
                    let rp = match agents.ask(deliver).await {
                        Ok(r) => serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": r}),
                        Err(e) => {
                            serde_json::json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": e.to_string()}})
                        }
                    };
                    write.write_all(format!("{rp}\n").as_bytes()).await.unwrap();
                    write.flush().await.unwrap();
                });
            }
        });
    }


    /// A dialer that never connects: the actor it backs stays alive with
    /// `dead` set, the shape of a child whose harness is gone.
    #[cfg(not(target_os = "ios"))]
    #[derive(Debug)]
    struct Offline;


    #[cfg(not(target_os = "ios"))]
    #[async_trait::async_trait]
    impl acp::Dialer for Offline {
        async fn dial(&self) -> Result<acp::LineDuplex, String> {
            Err("offline".to_owned())
        }
    }


    // ----- spawn permit queue (01 §2.6, spawnstall 2026-10-07) -----
    //
    // The `Agents` actor is deliberately NOT bus-subscribed in these tests:
    // a native child's turn ends as `error` at once (no registry), so the
    // test ends a spawn turn itself by telling `TurnFinished`, exactly as
    // the bus would. Real time, no sleeps: every wait is on a channel.

    /// `ask`: run `f` on the actor's state — test-only inspection.
    pub(super) struct With<F>(pub(super) F);


    impl<F, R> Message<With<F>> for Agents
    where
        F: FnOnce(&mut Agents) -> R + Send + 'static,
        R: kameo::reply::Reply + Send + 'static,
    {
        type Reply = R;

        async fn handle(&mut self, m: With<F>, _: &mut Context<Self, Self::Reply>) -> R {
            (m.0)(self)
        }
    }


    /// Every `AgentEvent` on the bus, as a stream.
    #[derive(kameo::Actor)]
    struct Tap(tokio::sync::mpsc::UnboundedSender<AgentEvent>);


    impl Message<AgentEvent> for Tap {
        type Reply = ();
        async fn handle(&mut self, e: AgentEvent, _: &mut Context<Self, Self::Reply>) {
            let _ = self.0.send(e);
        }
    }


    /// A bus tap on `rt`.
    pub(super) async fn tap(rt: &Runtime) -> tokio::sync::mpsc::UnboundedReceiver<AgentEvent> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let tap = Tap::spawn_with_mailbox(Tap(tx), runtime::subscriber_mailbox());
        rt.subscribe::<Tap, AgentEvent>(&tap).await;
        rx
    }


    /// The text of the next `TurnStarted` on `session`, within 60 s (the
    /// failing test model is not instant under load; a logic error still fails).
    async fn next_turn(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        session: SessionId,
    ) -> String {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match rx.recv().await.expect("bus open") {
                    AgentEvent::TurnStarted {
                        session: s, text, ..
                    } if s == session => {
                        return text;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("a turn starts")
    }


    /// The next event on `session` matching `pick`, within 60 s (see `next_turn`).
    async fn next_event(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        pick: impl Fn(&AgentEvent) -> bool,
    ) -> AgentEvent {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let e = rx.recv().await.expect("bus open");
                if pick(&e) {
                    return e;
                }
            }
        })
        .await
        .expect("the event arrives")
    }


    /// A spawn of a child of `parent` named `name`, briefed `task`.
    fn spawn(parent: SessionId, name: &str, task: &str) -> SpawnChild {
        SpawnChild {
            parent,
            name: Some(name.into()),
            role: None,
            task: task.into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: String::new(),
            progress: true,
            profiles: None,
        }
    }


    /// `session`'s turn ended, as the bus reports it.
    fn finished(session: SessionId) -> AgentEvent {
        AgentEvent::TurnFinished {
            session,
            turn: TurnId::new(),
            stop_reason: "end_turn".into(),
            usage: crate::Usage::default(),
            context: 0,
        }
    }


    /// A root session and the actor over `a`.
    pub(super) async fn rooted(mut a: Agents) -> (ActorRef<Agents>, SessionId) {
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        (Agents::spawn(a), p)
    }


    /// Native permits free in `root`'s tree, and whether `child` is queued.
    async fn pool_state(
        agents: &ActorRef<Agents>,
        root: SessionId,
        child: SessionId,
    ) -> (usize, bool) {
        agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&root].native.available_permits(),
                    a.queued.contains_key(&child),
                )
            }))
            .await
            .unwrap()
    }


    /// 145: a finished job's result for `p` — the `Settle` path `inject`s as
    /// a `<job_result>` harness input (`Automatic`).
    async fn job_done(agents: &ActorRef<Agents>, p: SessionId, id: &str, out: &str) {
        let op = tools::Activity::untracked(p, tools::Kind::Command("t")).id();
        agents
            .ask(Settle::FinishedWithResult {
                op,
                result: JobEvent::Finished {
                    session: p,
                    id: JobId(id.into()),
                    command: "echo".into(),
                    exit: JobExit::Exited(0),
                    secs: 1,
                    output: out.into(),
                    inline: false,
                    pty: false,
                    kind: JobKind::Shell,
                    files: Vec::new(),
                    structured: None,
                },
            })
            .await
            .unwrap();
    }


    async fn set_talk(agents: &ActorRef<Agents>, p: SessionId, open: bool) {
        agents
            .ask(SetTalk {
                session: p,
                live: Some(TalkLive {
                    open,
                    promote_after_ms: None,
                }),
            })
            .await
            .unwrap();
    }


    /// `true` when no `TurnStarted` for `session` arrives within `ms`.
    async fn no_turn_within(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        session: SessionId,
        ms: u64,
    ) -> bool {
        tokio::time::timeout(Duration::from_millis(ms), async {
            loop {
                if let AgentEvent::TurnStarted { session: s, .. } = rx.recv().await.expect("bus")
                    && s == session
                {
                    return;
                }
            }
        })
        .await
        .is_err()
    }


    /// Parked count on `p`.
    async fn parked(agents: &ActorRef<Agents>, p: SessionId) -> usize {
        agents
            .ask(With(move |a: &mut Agents| {
                a.talk.get(&p).map_or(0, |t| t.parked.len())
            }))
            .await
            .unwrap()
    }


    /// A `<cell_result>` for `p` as the cells actor delivers it (171 L3); `kind` may carry
    /// [`QUIET_KIND`] the way a 139 `harness_outbox` row does.
    async fn cell_done(agents: &ActorRef<Agents>, p: SessionId, kind: &str, run: &str, wake: bool) {
        agents
            .ask(HarnessDeliver {
                session: p,
                kind: format!("{kind}{run}"),
                text: run.into(),
                wrapped: format!("<cell_result run=\"{run}\" exit=\"0\">\nok\n</cell_result>"),
                wake,
            })
            .await
            .unwrap();
    }


    async fn human(agents: &ActorRef<Agents>, p: SessionId, text: &str) {
        agents
            .ask(SendInput {
                channel: None,
                session: Some(p),
                text: text.into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
    }


    /// A fake node `box` on `a`: the harness side of its one connection.
    #[cfg(not(target_os = "ios"))]
    fn node(a: &Agents, name: &str) -> crate::acp_child::tests::Fake {
        let (fake, dialer) = crate::acp_child::tests::Fake::new();
        a.nodes
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(name.into(), ("fake".into(), dialer));
        fake
    }


    /// A spawn of a child of `parent` on node `node`.
    #[cfg(not(target_os = "ios"))]
    fn spawn_on(parent: SessionId, node: &str, name: &str, task: &str) -> SpawnChild {
        SpawnChild {
            agent: Some(node.into()),
            ..spawn(parent, name, task)
        }
    }


    // ----- 178: every child turn is capped; failed children say so -----

    use crate::store::Scope;

    use tools::WaitRow;


    /// `child`'s `ChildTurn`: (present, timer armed, permit held, age in s).
    async fn child_turn_of(agents: &ActorRef<Agents>, child: SessionId) -> (bool, bool, bool, i64) {
        agents
            .ask(With(move |a: &mut Agents| {
                match a.child_turns.get(&child) {
                    Some(ct) => (
                        true,
                        ct.timer.is_some(),
                        ct.permit.is_some(),
                        (Utc::now() - ct.started_at).num_seconds(),
                    ),
                    None => (false, false, false, 0),
                }
            }))
            .await
            .unwrap()
    }


    fn started(session: SessionId, turn: TurnId) -> AgentEvent {
        AgentEvent::TurnStarted {
            session,
            turn,
            text: "go".into(),
            model: "m".into(),
            turn_seq: 1,
            channel: None,
        }
    }


    fn resumed(session: SessionId, turn: TurnId, interrupted_at: DateTime<Utc>) -> AgentEvent {
        AgentEvent::TurnResumed {
            session,
            turn,
            kind: crate::durability::ResumeKind::Interrupted,
            interrupted_at,
            resumed_at: Utc::now(),
            partial_dropped: false,
            cause: crate::durability::ResumeCause::Crash,
            from: None,
        }
    }


    /// A journaled turn `turn` of `session`: two steps, at `first` and `last`.
    async fn journal_turn(
        store: &Store,
        session: SessionId,
        turn: TurnId,
        first: DateTime<Utc>,
        last: DateTime<Utc>,
    ) {
        use crate::durability::StepKind;
        let p = serde_json::json!({"source": "user"});
        store
            .step(session, turn, StepKind::InputAccepted, None, &p)
            .await
            .unwrap();
        store
            .step(
                session,
                turn,
                StepKind::ModelCall,
                Some("c1"),
                &serde_json::json!({}),
            )
            .await
            .unwrap();
        store.set_step_at(session, turn, 1, first).await.unwrap();
        store.set_step_at(session, turn, 2, last).await.unwrap();
    }


    /// An accepted exchange `from` → `to` (`request_id`), as the intake writes it.
    async fn accepted(a: &Agents, from: SessionId, to: SessionId, request_id: &str) -> Uuid {
        let generation = a.communication.0.write().route(from, to).unwrap();
        a.store
            .accept_exchange(&crate::store::communication::AcceptExchange {
                sender: &format!("session:{from}"),
                recipient: &format!("session:{to}"),
                sender_session: Some(from),
                recipient_session: Some(to),
                request_id: Some(request_id),
                reply_to: None,
                request_scope: None,
                generation: generation.revision() as i64,
                body: "hello desk",
            })
            .await
            .unwrap()
            .id
    }


    /// A desk `nap` (paused on disk) with a child, over `dir`'s store.
    async fn paused_desk(dir: &Path) -> (Agents, SessionId, SessionId) {
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("nap.md"),
            "---\npaused: true\n---\nNap.\n",
        )
        .unwrap();
        let mut a = agents_on(dir.to_path_buf(), None, true).await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("nap")).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        (a, desk, child)
    }


    /// Every `ReminderEvent` published on the runtime.
    #[derive(kameo::Actor)]
    struct ReminderTap(tokio::sync::mpsc::UnboundedSender<tools::ReminderEvent>);


    impl Message<tools::ReminderEvent> for ReminderTap {
        type Reply = ();
        async fn handle(&mut self, e: tools::ReminderEvent, _: &mut Context<Self, ()>) {
            let _ = self.0.send(e);
        }
    }


    /// A jobs actor on `rt` (evicting a dead one a previous body left registered).
    fn jobs_on(rt: &Runtime) -> ActorRef<Jobs> {
        if ActorRef::<Jobs>::lookup(JOBS_ACTOR)
            .ok()
            .flatten()
            .is_some_and(|j| !j.is_alive())
        {
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(JOBS_ACTOR);
        }
        tools::jobs::start(rt, Duration::ZERO, Duration::from_secs(30)).unwrap()
    }


    /// `session`'s armed reminder ids.
    async fn armed_of(jobs: &ActorRef<Jobs>, session: SessionId) -> Vec<String> {
        jobs.ask(tools::jobs::LiveCounts)
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.session == session)
            .flat_map(|r| r.reminders)
            .collect()
    }


    /// A local ACP harness whose first `$HANG` prompts never answer on their
    /// own (a turn mid-way when the pause lands); a later prompt answers
    /// `pong`. A cancel after the first prompt ends the pending one
    /// `cancelled`; the first prompt's (the pause's) is never answered.
    #[cfg(not(target_os = "ios"))]
    const HANGING_ACP: &str = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  [ -n "$method" ] && echo "$method" >> "$DIR/methods"
  prompts=$(grep -c '^session/prompt$' "$DIR/methods")
  case "$method" in
    initialize) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-1"}}' ;;
    session/load) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{}}' ;;
    session/prompt)
      if [ "$prompts" -gt $HANG ]; then
        echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
        echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}'
      else
        echo "$id" > "$DIR/pending"
      fi ;;
    session/cancel)
      if [ "$prompts" -gt 1 ]; then
        echo '{"jsonrpc":"2.0","id":'"$(cat "$DIR/pending")"',"result":{"stopReason":"cancelled"}}'
      fi ;;
  esac
done
"#;


    /// A root `p` with an ACP child `c` mid-turn on [`HANGING_ACP`] with
    /// `hang` hanging prompts; the pause drains for 2 s.
    #[cfg(not(target_os = "ios"))]
    async fn acp_mid_turn(
        hang: usize,
    ) -> (
        crate::TestDir,
        ActorRef<Agents>,
        Store,
        SessionId,
        SessionId,
        tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    ) {
        let (scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).durability.drain_secs = 2;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("hang-acp.sh");
        std::fs::write(
            &script,
            HANGING_ACP
                .replace("$DIR", &dir.display().to_string())
                .replace("$HANG", &hang.to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        // Results reach the parent (a cancelled one says so).
        a.communication.0.write().set_global(true, "command");
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, c, _) = agents
            .ask(SpawnChild {
                agent: Some("fake".into()),
                cwd: Some(dir.clone()),
                ..spawn(p, "c", "ping")
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == c),
        )
        .await;
        let methods = dir.join("methods");
        for _ in 0..200 {
            if std::fs::read_to_string(&methods).is_ok_and(|m| m.contains("session/prompt")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        (scratch, agents, store, p, c, rx)
    }


    /// How many prompts the harness of [`acp_mid_turn`] has read.
    #[cfg(not(target_os = "ios"))]
    fn prompts(scratch: &crate::TestDir) -> usize {
        std::fs::read_to_string(scratch.path().join("methods"))
            .unwrap_or_default()
            .lines()
            .filter(|l| *l == "session/prompt")
            .count()
    }


    /// The roster rows of `p` as `(name, agent, model)`, by name.
    async fn model_rows(a: &Agents, p: SessionId) -> Vec<(String, Option<String>, String)> {
        let mut rows: Vec<_> = a
            .view()
            .agents(p)
            .await
            .into_iter()
            .map(|r| (r.name, r.agent, r.model))
            .collect();
        rows.sort();
        rows
    }


    /// Whether `session`'s open journal turn closes within 5 s.
    #[cfg(not(target_os = "ios"))]
    async fn journal_closes(store: &Store, session: SessionId) -> bool {
        for _ in 0..200 {
            if store.open_turn(session).await.unwrap().is_none() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }


    /// 176: a local harness — the `Fake` dials and runs no process — as a
    /// shell loop: one session, every prompt answered `pong`; each process
    /// appends its pid to `pids` and every method it reads to `methods`.
    #[cfg(not(target_os = "ios"))]
    const FAKE_ACP: &str = r#"echo $$ >> "$DIR/pids"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  [ -n "$method" ] && echo "$method" >> "$DIR/methods"
  case "$method" in
    initialize) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-1"}}' ;;
    session/load) echo '{"jsonrpc":"2.0","id":'"$id"',"result":{}}' ;;
    session/prompt)
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
"#;


    /// Fake local ACP harness with `model` and `thinking` (`thought_level`)
    /// config options that logs every JSON-RPC method (and `configId=value`
    /// for `session/set_config_option`) to `$DIR/methods`.
    #[cfg(not(target_os = "ios"))]
    const FAKE_ACP_OPTIONS: &str = r#"echo $$ >> "$DIR/pids"
cur_model="model-a"
cur_effort="medium"
opts() {
  printf '[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"%s","options":[{"value":"model-a","name":"Model A"},{"value":"model-b","name":"Model B"}]},{"id":"thinking","name":"Thinking","category":"thought_level","type":"select","currentValue":"%s","options":[{"value":"low","name":"Low"},{"value":"medium","name":"Medium"},{"value":"high","name":"High"}]}]' "$cur_model" "$cur_effort"
}
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[^,}]*' | head -n1 | cut -d: -f2-)
  method=$(printf '%s' "$line" | grep -o '"method":"[^"]*"' | head -n1 | cut -d'"' -f4)
  case "$method" in
    initialize)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}' ;;
    session/new)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"sessionId":"fake-opt-1","configOptions":'"$(opts)"'}}' ;;
    session/load)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"configOptions":'"$(opts)"'}}' ;;
    session/set_config_option)
      cfg=$(printf '%s' "$line" | grep -o '"configId":"[^"]*"' | head -n1 | cut -d'"' -f4)
      val=$(printf '%s' "$line" | grep -o '"value":"[^"]*"' | head -n1 | cut -d'"' -f4)
      echo "session/set_config_option:${cfg}=${val}" >> "$DIR/methods"
      [ "$cfg" = "model" ] && cur_model="$val"
      [ "$cfg" = "thinking" ] && cur_effort="$val"
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"configOptions":'"$(opts)"'}}' ;;
    session/prompt)
      echo "$method" >> "$DIR/methods"
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"fake-opt-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"pong"}}}}'
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
"#;


    /// Write a tiny stdio Python3 fake ACP harness and register it in
    /// `<data_dir>/acp/agents.yaml` as `pyfake`. Returns the JSONL log path
    /// where every received JSON-RPC frame is appended.
    #[cfg(not(target_os = "ios"))]
    pub(super) fn install_py_fake_harness(data_dir: &Path) -> PathBuf {
        let script = data_dir.join("pyfake_acp.py");
        let log = data_dir.join("pyfake_acp.jsonl");
        std::fs::write(
            &script,
            r#"import json, sys

log_path = sys.argv[1]
options = [
    {
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "m1",
        "options": [
            {"value": "m1", "name": "m1"},
            {"value": "m2", "name": "m2"},
        ],
    },
    {
        "id": "effort",
        "name": "Effort",
        "category": "thought_level",
        "type": "select",
        "currentValue": "low",
        "options": [
            {"value": "low", "name": "Low"},
            {"value": "high", "name": "High"},
        ],
    },
]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    with open(log_path, "a", encoding="utf-8") as lf:
        lf.write(json.dumps(msg) + "\n")
        lf.flush()
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "promptCapabilities": {"image": True, "embeddedContext": True}
                },
            },
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {"sessionId": "s-pyfake", "configOptions": options},
        })
    elif method == "session/set_config_option":
        cid = msg["params"]["configId"]
        val = msg["params"]["value"]
        for opt in options:
            if opt["id"] == cid:
                opt["currentValue"] = val
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": options}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-pyfake",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "ack"},
                },
            },
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
        )
        .unwrap();
        let yaml = format!(
            "pyfake:\n  command: python3\n  args:\n    - \"-u\"\n    - {:?}\n    - {:?}\n  mcp: false\n",
            script.display().to_string(),
            log.display().to_string(),
        );
        acp::save(data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        log
    }


    struct HasSession(SessionId);


    impl Message<HasSession> for Agents {
        type Reply = bool;

        async fn handle(&mut self, m: HasSession, _: &mut Context<Self, Self::Reply>) -> bool {
            self.sessions.contains_key(&m.0)
        }
    }


    struct CapGate {
        max: usize,
        seen_live: parking_lot::Mutex<Vec<usize>>,
    }


    #[async_trait::async_trait]
    impl AgentLimitGate for CapGate {
        async fn check_spawn(
            &self,
            _parent: SessionId,
            lineage: &[SessionId],
            live_children: &[LiveChildInfo],
        ) -> LimitDecision {
            assert!(!lineage.is_empty());
            self.seen_live.lock().push(live_children.len());
            if live_children.len() >= self.max {
                LimitDecision::Refuse(format!(
                    "limit: max_live_children {} reached ({} live)",
                    self.max,
                    live_children.len()
                ))
            } else {
                LimitDecision::Allow
            }
        }

        fn record_spawned_child(&self, _lineage: &[SessionId], _child: SessionId) {}

        async fn check_model_call(
            &self,
            _session: SessionId,
            _lineage: &[SessionId],
        ) -> LimitDecision {
            LimitDecision::Allow
        }
    }


    struct NoTestKeychain;


    impl secrets::envelope::Keychain for NoTestKeychain {
        fn read(&self, _: &Path) -> anyhow::Result<Option<[u8; 32]>> {
            Ok(None)
        }
        fn write(&self, _: &Path, _: &[u8; 32]) -> anyhow::Result<()> {
            anyhow::bail!("no keychain in tests")
        }
    }


    /// A poll-counting wrapper proving a waiting task is genuinely parked (never polled again
    /// while time advances).
    struct PollCounted<F> {
        inner: std::pin::Pin<Box<F>>,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    }


    impl<F: Future> Future for PollCounted<F> {
        type Output = F::Output;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.as_mut().poll(cx)
        }
    }
