use std::path::PathBuf;
use std::sync::Arc;

use agent::store::Store;
use jsonrpsee::Extensions;
use jsonrpsee::core::RpcResult;
use jsonrpsee::types::ErrorObjectOwned;
use replica::{ALPN_RPC, PeerId, Transport};
use runtime::{Runtime, SessionId};

use agent::rpc_forward::*;

#[cfg(test)]
mod tests {
    use super::*;
    use replica::{ByteStream, PeerEvent};
    use std::collections::HashMap;
    use tokio::sync::{broadcast, mpsc};

    type Inbound = (PeerId, Box<dyn ByteStream>);

    /// Two-node loopback switch, as `replica/tests/sync_loopback.rs`.
    struct Loop {
        me: PeerId,
        inboxes: Arc<parking_lot::Mutex<HashMap<PeerId, mpsc::UnboundedSender<Inbound>>>>,
        inbox: tokio::sync::Mutex<mpsc::UnboundedReceiver<Inbound>>,
        events: broadcast::Sender<PeerEvent>,
    }

    fn pair() -> (Arc<Loop>, Arc<Loop>) {
        crate::install_forward_hooks();
        let inboxes = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let mk = |name: &str| {
            let me = PeerId(name.to_owned());
            let (tx, rx) = mpsc::unbounded_channel();
            inboxes.lock().insert(me.clone(), tx);
            Arc::new(Loop {
                me,
                inboxes: inboxes.clone(),
                inbox: tokio::sync::Mutex::new(rx),
                events: broadcast::channel(8).0,
            })
        };
        (mk("a"), mk("b"))
    }

    #[async_trait::async_trait]
    impl Transport for Loop {
        fn peers(&self) -> Vec<PeerId> {
            self.inboxes
                .lock()
                .keys()
                .filter(|p| **p != self.me)
                .cloned()
                .collect()
        }

        async fn open(&self, peer: &PeerId, _alpn: &str) -> anyhow::Result<Box<dyn ByteStream>> {
            let (mine, theirs) = tokio::io::duplex(1 << 20);
            let to = self
                .inboxes
                .lock()
                .get(peer)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no such peer"))?;
            to.send((self.me.clone(), Box::new(theirs)))
                .map_err(|_| anyhow::anyhow!("peer gone"))?;
            Ok(Box::new(mine))
        }

        async fn accept(&self, _alpn: &str) -> anyhow::Result<Inbound> {
            self.inbox
                .lock()
                .await
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("closed"))
        }

        fn subscribe(&self) -> broadcast::Receiver<PeerEvent> {
            self.events.subscribe()
        }
    }

    #[tokio::test]
    async fn mesh_unary_discovery_uses_the_frozen_mesh_audience() {
        let (a, b) = pair();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        agent::declare_wire(&rt).await.unwrap();
        use wire::RuntimeWire as _;
        rt.freeze_wire().await.unwrap();
        let described = rpc_core::merge_described([
            rpc::rpc_module(rpc_core::Server::new(rt.clone())),
            agent::rpc_module(rpc_core::Server::new(rt.clone())),
        ])
        .unwrap();
        let discovery = rpc_core::Discovery {
            descriptors: described.descriptors,
            events: rt.wire_schema(),
            plugins: vec!["agent".into(), "rpc".into()],
        };
        rpc_core::freeze_discovery(&rt, &discovery, "test").unwrap();
        let shutdown = rt.shutdown.clone();
        let server = tokio::spawn(serve(rt, b.clone(), described.module.into()));
        let params = serde_json::value::to_raw_value(&Vec::<String>::new()).unwrap();
        let summary = forward(a.as_ref(), &b.me, "rpc.capabilities", &params)
            .await
            .unwrap();
        let summary: rpc_core::Capabilities = serde_json::from_str(summary.get()).unwrap();
        let document = forward(a.as_ref(), &b.me, "rpc.discover", &params)
            .await
            .unwrap();
        let document: serde_json::Value = serde_json::from_str(document.get()).unwrap();
        assert_eq!(
            summary.schema_hash,
            rpc_core::document_hash(&document).unwrap()
        );
        assert!(
            document["methods"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["name"] == "peer_deliver")
        );
        assert!(
            document["x-theuth"]["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["topic"] == "agent.events")
        );
        shutdown.cancel();
        server.await.unwrap();
    }

    /// What the fake owner records per `send_input`: text, resolved files, extensions.
    type Seen = (String, Vec<PathBuf>, Option<Extensions>);

    /// The fake owner's context: where it reports, and the transport + data
    /// dir it resolves forwarded attachments with.
    struct Owner {
        seen: mpsc::UnboundedSender<Seen>,
        t: Arc<Loop>,
        data_dir: PathBuf,
    }

    /// A fake owner: one `send_input` method that resolves `files` like the
    /// real one and records what reached it.
    fn fake_owner(
        seen: mpsc::UnboundedSender<Seen>,
        t: Arc<Loop>,
        data_dir: PathBuf,
    ) -> jsonrpsee::Methods {
        let mut m = jsonrpsee::RpcModule::new(Owner { seen, t, data_dir });
        m.register_async_method("send_input", |params, o, ext| async move {
            let mut seq = params.sequence();
            let session: Option<String> = seq.next()?;
            let text: String = seq.next()?;
            let files: Vec<PathBuf> = seq.optional_next()?.unwrap_or_default();
            let files = resolve_files_via(&ext, o.t.as_ref(), &o.data_dir, files).await?;
            let _ = o.seen.send((text, files, Some(ext)));
            RpcResult::Ok(session.unwrap_or_default())
        })
        .unwrap();
        m.register_method("rename_session", |_, _, _| -> RpcResult<()> {
            Err(ErrorObjectOwned::owned(
                -32000,
                "no such session",
                None::<()>,
            ))
        })
        .unwrap();
        m.into()
    }

    #[tokio::test]
    async fn forwarded_send_input_reaches_the_owner_dispatch_as_internal_forwarded_peer() {
        let (a, b) = pair();
        let (seen_tx, mut seen) = mpsc::unbounded_channel();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        tokio::spawn(serve(
            rt,
            b.clone(),
            fake_owner(seen_tx, b.clone(), std::env::temp_dir()),
        ));
        let params = serde_json::value::to_raw_value(&(Some("s-1"), "hello")).unwrap();
        let reply = forward(a.as_ref(), &b.me, "send_input", &params)
            .await
            .unwrap();
        assert_eq!(reply.get(), "\"s-1\"");
        let (text, files, ext) = seen.recv().await.unwrap();
        assert_eq!(text, "hello");
        assert!(files.is_empty());
        let ext = ext.unwrap();
        assert_eq!(
            ext.get::<Forwarded>().unwrap().0,
            a.me,
            "owner dispatch carries the one-hop marker naming the forwarder"
        );
        assert!(
            ext.get::<rpc_core::RpcPeer>().is_some(),
            "owner dispatch runs as the internal peer"
        );
    }

    /// A1: the forwarder sends `files` by name (`attachments/<sha16>.<ext>`);
    /// the owner fetches each from the forwarder over `theuth/artifacts/1`
    /// into its own `attachments/` before the actor sees the paths.
    #[tokio::test]
    async fn forwarded_send_input_carries_attachments_by_name_and_the_owner_resolves_them() {
        let (a, b) = pair();
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // The forwarder holds two attachments and serves the artifacts ALPN.
        let (png, pdf) = (b"\x89PNG one".to_vec(), b"%PDF two".to_vec());
        let p1 = agent::context::save_blob(&png, "png", a_dir.path()).unwrap();
        let p2 = agent::context::save_blob(&pdf, "pdf", a_dir.path()).unwrap();
        let rt_a = Runtime::new(figment::Figment::new(), a_dir.path().to_path_buf());
        let state = artifact::State::open(a_dir.path(), rt_a.clone(), vec![])
            .await
            .unwrap();
        tokio::spawn(artifact::mesh::serve_on(
            rt_a,
            a.clone(),
            Arc::new(artifact::Stores::new(Arc::new(state))),
        ));
        // The owner answers `theuth/rpc/1`.
        let (seen_tx, mut seen) = mpsc::unbounded_channel();
        let rt_b = Runtime::new(figment::Figment::new(), b_dir.path().to_path_buf());
        tokio::spawn(serve(
            rt_b,
            b.clone(),
            fake_owner(seen_tx, b.clone(), b_dir.path().to_path_buf()),
        ));

        let files = vec![p1.clone(), p2.clone(), PathBuf::from("/elsewhere/x.png")];
        let wire = serde_json::to_value(ByName(&files)).unwrap();
        let (n1, n2) = (
            p1.file_name().unwrap().to_str().unwrap(),
            p2.file_name().unwrap().to_str().unwrap(),
        );
        assert_eq!(
            wire,
            serde_json::json!([
                format!("attachments/{n1}"),
                format!("attachments/{n2}"),
                "/elsewhere/x.png"
            ]),
            "store paths travel as names, anything else verbatim"
        );
        let params = serde_json::value::to_raw_value(&(
            Some("s-1"),
            "look",
            ByName(&files[..2]),
            None::<()>,
        ))
        .unwrap();
        let reply = forward(a.as_ref(), &b.me, "send_input", &params)
            .await
            .unwrap();
        assert_eq!(reply.get(), "\"s-1\"");
        let (text, resolved, _) = seen.recv().await.unwrap();
        assert_eq!(text, "look");
        let dir = artifact::mesh::attachments_dir(b_dir.path());
        assert_eq!(
            resolved,
            vec![dir.join(n1), dir.join(n2)],
            "the owner's own attachments/ paths"
        );
        assert_eq!(std::fs::read(&resolved[0]).unwrap(), png);
        assert_eq!(std::fs::read(&resolved[1]).unwrap(), pdf);
    }

    #[tokio::test]
    async fn owner_errors_pass_through_verbatim() {
        let (a, b) = pair();
        let (seen_tx, _seen) = mpsc::unbounded_channel();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        tokio::spawn(serve(
            rt,
            b.clone(),
            fake_owner(seen_tx, b.clone(), std::env::temp_dir()),
        ));
        let params = serde_json::value::to_raw_value(&("s-1", "t")).unwrap();
        let e = forward(a.as_ref(), &b.me, "rename_session", &params)
            .await
            .unwrap_err()
            .unwrap_err();
        assert_eq!(e.code(), -32000);
        assert_eq!(e.message(), "no such session");
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_owner_is_unreachable_after_the_timeout() {
        let (a, b) = pair();
        // b accepts but never answers.
        tokio::spawn(async move {
            let (_peer, _stream) = b.accept(ALPN_RPC).await.unwrap();
            std::future::pending::<()>().await;
        });
        let params = serde_json::value::to_raw_value(&("s-1",)).unwrap();
        let why = forward(a.as_ref(), &PeerId("b".into()), "cancel", &params)
            .await
            .unwrap_err()
            .unwrap();
        assert!(why.contains("no answer within 30s"), "{why}");
    }

    /// The shape U parses: `data = {"OwnerUnreachable": {"owner", "last_seen"}}`, code -32010.
    #[tokio::test]
    async fn owner_unreachable_error_is_the_external_enum_form() {
        let e = unreachable("engine-a".into(), "not connected").await;
        assert_eq!(e.code(), OWNER_UNREACHABLE);
        let data: serde_json::Value = serde_json::from_str(e.data().unwrap().get()).unwrap();
        assert_eq!(
            data,
            serde_json::json!({ "OwnerUnreachable": { "owner": "engine-a", "last_seen": null } }),
            "no mesh in a test: never seen"
        );
        assert!(
            e.message().starts_with("owner engine-a unreachable"),
            "{}",
            e.message()
        );
    }

    /// 183 §4.1 (D1/D2): a row owned elsewhere forwards when its owner is
    /// connected and is `Offline` (→ -32010 at once) when not — user sessions
    /// and desks alike; nothing classifies as a take any more.
    #[tokio::test]
    async fn classify_forwards_to_a_connected_owner_and_is_offline_otherwise() {
        crate::install_forward_hooks();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.sqlite");
        let (user, desk, roster, mine) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        // Rows written by another engine ("them") ...
        let theirs = Store::open(&path, Some(mesh::EngineId("them".into())))
            .await
            .unwrap();
        theirs
            .create_session(user, "m", None, None, None)
            .await
            .unwrap();
        theirs
            .create_session(desk, "m", None, None, None)
            .await
            .unwrap();
        theirs.set_acp(desk, "omp", None, &[]).await.unwrap();
        // ... a roster desk: the row's `desk` mark (roster::open_desk) ...
        theirs
            .create_session(roster, "m", None, None, None)
            .await
            .unwrap();
        theirs.set_desk(roster, Some("ops")).await.unwrap();
        theirs.close().await;
        // ... seen from this engine ("me"), which also has a session of its own.
        let store = Store::open(&path, Some(mesh::EngineId("me".into())))
            .await
            .unwrap();
        store
            .create_session(mine, "m", None, None, None)
            .await
            .unwrap();
        let them = PeerId("them".into());
        let up = [them.clone()];
        assert_eq!(classify(&store, mine, &up).await.unwrap(), Route::Here);
        assert_eq!(
            classify(&store, SessionId::new(), &up).await.unwrap(),
            Route::Here,
            "unknown → local error path"
        );
        for s in [user, desk, roster] {
            assert_eq!(
                classify(&store, s, &up).await.unwrap(),
                Route::Forward(them.clone()),
                "connected owner: forward, never take"
            );
            assert_eq!(
                classify(&store, s, &[]).await.unwrap(),
                Route::Offline(them.clone()),
                "owner not connected: offline at once"
            );
        }
        // 183 §5.6: a chat "them" just created for us, its row not here yet,
        // is theirs; once a row is here (ours in this store), the row decides.
        let created = SessionId::new();
        sessionsync::owner::expect(created, them.clone());
        assert_eq!(
            classify(&store, created, &up).await.unwrap(),
            Route::Forward(them.clone())
        );
        assert_eq!(
            classify(&store, created, &[]).await.unwrap(),
            Route::Offline(them.clone())
        );
        sessionsync::owner::expect(mine, them.clone());
        assert_eq!(classify(&store, mine, &up).await.unwrap(), Route::Here);
        // Classifying never moved anything.
        assert_eq!(store.owner(user).await.unwrap().unwrap().0, "them");
        store.close().await;
    }

    /// 183 §4.8: the owner runs a forwarded call only for a row it owns; a row
    /// owned elsewhere is `-32013 NotOwner{owner}` (never relayed on).
    #[tokio::test]
    async fn a_forwarded_call_for_a_row_owned_elsewhere_is_not_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.sqlite");
        let (theirs_id, mine) = (SessionId::new(), SessionId::new());
        let theirs = Store::open(&path, Some(mesh::EngineId("them".into())))
            .await
            .unwrap();
        theirs
            .create_session(theirs_id, "m", None, None, None)
            .await
            .unwrap();
        theirs.close().await;
        let store = Store::open(&path, Some(mesh::EngineId("me".into())))
            .await
            .unwrap();
        store
            .create_session(mine, "m", None, None, None)
            .await
            .unwrap();
        admit_forwarded(&store, mine).await.unwrap();
        admit_forwarded(&store, SessionId::new()).await.unwrap();
        let e = admit_forwarded(&store, theirs_id).await.unwrap_err();
        assert_eq!(e.code(), NOT_OWNER);
        let data: FrontDoorError = serde_json::from_str(e.data().unwrap().get()).unwrap();
        assert_eq!(
            data,
            FrontDoorError::NotOwner {
                owner: "them".into()
            }
        );
        store.close().await;
    }

    /// 183 §4.8.3: a call that arrived forwarded is never sent on a second hop.
    #[tokio::test]
    async fn a_forwarded_call_is_never_forwarded_again() {
        let mut ext = Extensions::new();
        ext.insert(Forwarded(PeerId("a".into())));
        let r: Option<String> = to_peer(&ext, &PeerId("c".into()), "send_input", ("s",))
            .await
            .unwrap();
        assert_eq!(r, None, "the caller keeps its local answer");
    }

    /// 69 P: the agent crate's hand-written `peer_deliver` request line is
    /// dispatched by [`serve`] like any forwarded RPC (positional params,
    /// internal peer, `Forwarded` marker), and jsonrpsee's response line is
    /// read back as the owner's receipt; an owner-side refusal is `Refused`.
    #[tokio::test]
    async fn peer_deliver_line_round_trips_through_the_owner_serve() {
        use agent::communication::mesh::{self as pm, Failure};
        use agent::{PeerEnvelope, PeerMessageState, PeerReceipt};

        let (a, b) = pair();
        let (seen_tx, mut seen) =
            mpsc::unbounded_channel::<(SessionId, PeerEnvelope, Option<Extensions>)>();
        let mut m = jsonrpsee::RpcModule::new(seen_tx);
        m.register_async_method("peer_deliver", |params, seen, ext| async move {
            let (session, env): (SessionId, PeerEnvelope) = params.parse()?;
            if env.text == "no" {
                return Err(ErrorObjectOwned::owned(
                    -32000,
                    "send_message: communication disabled: off",
                    None::<()>,
                ));
            }
            let receipt = PeerReceipt {
                id: env.id,
                to: format!("session:{session}"),
                state: PeerMessageState::Accepted,
                reply_to: env.reply_to,
                reply: None,
                task_id: None,
                error: None,
                answered_by: None,
            };
            let _ = seen.send((session, env, Some(ext)));
            RpcResult::Ok(receipt)
        })
        .unwrap();
        let rt = Runtime::new(figment::Figment::new(), std::env::temp_dir());
        tokio::spawn(serve(rt, b.clone(), m.into()));

        let session = SessionId::new();
        let env = PeerEnvelope {
            id: uuid::Uuid::now_v7(),
            from: SessionId::new(),
            text: "hello".into(),
            reply_to: Some(uuid::Uuid::now_v7()),
            request_id: Some("r1".into()),
            chain: 0,
        };
        let receipt = pm::forward(a.as_ref(), &b.me, session, &env).await.unwrap();
        assert_eq!(
            (receipt.id, receipt.state, receipt.reply_to),
            (env.id, PeerMessageState::Accepted, env.reply_to)
        );
        assert_eq!(receipt.to, format!("session:{session}"));
        let (s, e, ext) = seen.recv().await.unwrap();
        assert_eq!((s, e), (session, env.clone()));
        let ext = ext.unwrap();
        assert_eq!(ext.get::<Forwarded>().unwrap().0, a.me);
        assert!(ext.get::<rpc_core::RpcPeer>().is_some());

        let refused = pm::forward(
            a.as_ref(),
            &b.me,
            session,
            &PeerEnvelope {
                text: "no".into(),
                ..env
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            refused,
            Failure::Refused("send_message: communication disabled: off".into())
        );
    }

    struct SpaceForwardFixture {
        _a_dir: tempfile::TempDir,
        _b_dir: tempfile::TempDir,
        rt_b: Runtime,
        server: tokio::task::JoinHandle<()>,
        a_transport: Arc<Loop>,
        agents_a: kameo::actor::ActorRef<agent::Agents>,
        store_a: Store,
        store_b: Store,
        forwarded: mpsc::UnboundedReceiver<(SessionId, Option<String>)>,
    }

    impl SpaceForwardFixture {
        async fn new<F, Fut>(seed_a_as_b: F) -> Self
        where
            F: FnOnce(Store) -> Fut,
            Fut: std::future::Future<Output = ()>,
        {
            let (a, b) = pair();
            let a_dir = tempfile::tempdir().unwrap();
            let b_dir = tempfile::tempdir().unwrap();

            // Seed node A's replica database with rows owned by node B before opening A's engine.
            let a_db = a_dir.path().join("sessions.sqlite");
            {
                let seeded = Store::open(&a_db, Some(mesh::EngineId("b".into())))
                    .await
                    .unwrap();
                seed_a_as_b(seeded.clone()).await;
                seeded.close().await;
            }

            let rt_a = Runtime::new(figment::Figment::new(), a_dir.path().to_path_buf());
            let agents_a = agent::spawn_engine_agents(
                rt_a,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                Some("a"),
            )
            .await;
            let store_a = agents_a.ask(agent::DurableStore).await.unwrap();

            let rt_b = Runtime::new(figment::Figment::new(), b_dir.path().to_path_buf());
            let agents_b = agent::spawn_engine_agents(
                rt_b.clone(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                Some("b"),
            )
            .await;
            let store_b = agents_b.ask(agent::DurableStore).await.unwrap();

            let (fwd_tx, forwarded) = mpsc::unbounded_channel();
            let mut m = jsonrpsee::RpcModule::new((agents_b, store_b.clone(), fwd_tx));
            m.register_async_method("set_session_project", |params, ctx, _| async move {
                let (session, project): (SessionId, Option<String>) = params.parse()?;
                let _ = ctx.2.send((session, project.clone()));
                admit_forwarded(&ctx.1, session).await?;
                ctx.0
                    .ask(agent::SetSessionProject { session, project })
                    .await
                    .map_err(|e| rpc_core::failed(e.to_string()))
            })
            .unwrap();
            let server = tokio::spawn(serve(rt_b.clone(), b.clone(), m.into()));

            Self {
                _a_dir: a_dir,
                _b_dir: b_dir,
                rt_b,
                server,
                a_transport: a,
                agents_a,
                store_a,
                store_b,
                forwarded,
            }
        }

        async fn shutdown(self) {
            self.rt_b.shutdown.cancel();
            let _ = self.server.await;
        }
    }

    #[tokio::test]
    async fn session_move_forwards_remote_root_to_owner() {
        let root_id = SessionId::new();
        let mut fx = SpaceForwardFixture::new(move |seeded| async move {
            seeded
                .create_session(root_id, "m", None, None, Some("OldProj"))
                .await
                .unwrap();
            seeded.set_title(root_id, "Remote Root").await.unwrap();
        })
        .await;
        fx.store_b
            .create_session(root_id, "m", None, None, Some("OldProj"))
            .await
            .unwrap();
        fx.store_b.set_title(root_id, "Remote Root").await.unwrap();

        let res = agent::space_tools::move_sessions_via(
            &fx.agents_a,
            &fx.store_a,
            Some(fx.a_transport.clone()),
            agent::space_tools::SessionMoveArgs {
                sessions: vec![root_id.to_string()],
                space: None,
                project: Some("TargetProj".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert!(res.refused.is_empty(), "{:?}", res.refused);
        assert!(res.unchanged.is_empty());
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].id, root_id.to_string());
        assert_eq!(res.moved[0].title, "Remote Root");
        assert_eq!(res.moved[0].old_project.as_deref(), Some("OldProj"));
        assert_eq!(res.moved[0].new_project.as_deref(), Some("TargetProj"));
        assert_eq!(res.moved[0].requested, None);
        assert_eq!(res.moved[0].note, None);

        assert_eq!(
            fx.forwarded.try_recv().unwrap(),
            (root_id, Some("TargetProj".to_owned()))
        );
        assert_eq!(
            fx.store_b
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("TargetProj"),
            "owner store must reflect the forwarded project change"
        );
        assert_eq!(
            fx.store_a
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("OldProj"),
            "calling replica should not mutate locally when forwarded"
        );
        fx.shutdown().await;
    }

    #[tokio::test]
    async fn session_move_forwards_remote_child_and_reports_root_with_requested() {
        let root_id = SessionId::new();
        let child_id = SessionId::new();
        let mut fx = SpaceForwardFixture::new(move |seeded| async move {
            seeded
                .create_session(root_id, "m", None, None, Some("OldProj"))
                .await
                .unwrap();
            seeded.set_title(root_id, "Owner Root").await.unwrap();
            seeded
                .create_session(child_id, "m", Some(root_id), Some("worker"), None)
                .await
                .unwrap();
            seeded.set_title(child_id, "Owner Child").await.unwrap();
        })
        .await;
        fx.store_b
            .create_session(root_id, "m", None, None, Some("OldProj"))
            .await
            .unwrap();
        fx.store_b.set_title(root_id, "Owner Root").await.unwrap();
        fx.store_b
            .create_session(child_id, "m", Some(root_id), Some("worker"), None)
            .await
            .unwrap();
        fx.store_b.set_title(child_id, "Owner Child").await.unwrap();

        let res = agent::space_tools::move_sessions_via(
            &fx.agents_a,
            &fx.store_a,
            Some(fx.a_transport.clone()),
            agent::space_tools::SessionMoveArgs {
                sessions: vec![child_id.to_string()],
                space: None,
                project: Some("TargetProj".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert!(res.refused.is_empty(), "{:?}", res.refused);
        assert!(res.unchanged.is_empty());
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].id, root_id.to_string());
        assert_eq!(res.moved[0].title, "Owner Root");
        assert_eq!(
            res.moved[0].requested.as_deref(),
            Some(child_id.to_string().as_str())
        );
        assert_eq!(res.moved[0].old_project.as_deref(), Some("OldProj"));
        assert_eq!(res.moved[0].new_project.as_deref(), Some("TargetProj"));
        assert_eq!(res.moved[0].note, None);

        assert_eq!(
            fx.forwarded.try_recv().unwrap(),
            (root_id, Some("TargetProj".to_owned()))
        );
        assert_eq!(
            fx.store_b
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("TargetProj")
        );
        assert_eq!(
            fx.store_b
                .session(child_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("TargetProj")
        );
        fx.shutdown().await;
    }

    #[tokio::test]
    async fn session_move_refuses_archived_space_before_forwarding_to_owner() {
        let root_id = SessionId::new();
        let mut fx = SpaceForwardFixture::new(move |seeded| async move {
            seeded
                .create_session(root_id, "m", None, None, Some("OldProj"))
                .await
                .unwrap();
            seeded.set_title(root_id, "Remote Root").await.unwrap();
        })
        .await;
        fx.store_b
            .create_session(root_id, "m", None, None, Some("OldProj"))
            .await
            .unwrap();
        fx.store_b.set_title(root_id, "Remote Root").await.unwrap();

        fx.store_a
            .create_workspace(
                "ws-frozen",
                "Frozen Space",
                &["TargetProj".into()],
                None,
                None,
                None,
                1,
            )
            .await
            .unwrap();
        fx.store_a.archive_workspace("ws-frozen").await.unwrap();

        for target in ["Frozen Space", "ws-frozen"] {
            let err = agent::space_tools::move_sessions_via(
                &fx.agents_a,
                &fx.store_a,
                Some(fx.a_transport.clone()),
                agent::space_tools::SessionMoveArgs {
                    sessions: vec![root_id.to_string()],
                    space: Some(target.into()),
                    project: None,
                    unfile: false,
                },
            )
            .await
            .unwrap_err();
            assert!(err.contains("archived"), "{target}: {err}");
        }

        assert!(
            fx.forwarded.try_recv().is_err(),
            "refused archived Space must never forward to owner"
        );
        assert_eq!(
            fx.store_b
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("OldProj"),
            "owner's project must remain unchanged"
        );
        fx.shutdown().await;
    }

    #[tokio::test]
    async fn session_move_refuses_archived_project_before_forwarding_to_owner() {
        static ARCHIVE_GATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        struct ClearArchivedGuard;
        impl Drop for ClearArchivedGuard {
            fn drop(&mut self) {
                tools::project_gate::set_archived_projects(Vec::<String>::new());
            }
        }

        let _lock = ARCHIVE_GATE_LOCK.lock().await;
        let _clear = ClearArchivedGuard;
        tools::project_gate::set_archived_projects(["FrozenProj".to_owned()]);

        let root_id = SessionId::new();
        let mut fx = SpaceForwardFixture::new(move |seeded| async move {
            seeded
                .create_session(root_id, "m", None, None, Some("OldProj"))
                .await
                .unwrap();
            seeded.set_title(root_id, "Remote Root").await.unwrap();
        })
        .await;
        fx.store_b
            .create_session(root_id, "m", None, None, Some("OldProj"))
            .await
            .unwrap();
        fx.store_b.set_title(root_id, "Remote Root").await.unwrap();

        let res = agent::space_tools::move_sessions_via(
            &fx.agents_a,
            &fx.store_a,
            Some(fx.a_transport.clone()),
            agent::space_tools::SessionMoveArgs {
                sessions: vec![root_id.to_string()],
                space: None,
                project: Some("FrozenProj".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert!(res.moved.is_empty(), "{:?}", res.moved);
        assert!(res.unchanged.is_empty(), "{:?}", res.unchanged);
        assert_eq!(res.refused.len(), 1, "{:?}", res.refused);
        assert_eq!(res.refused[0].id, root_id.to_string());
        assert!(
            res.refused[0]
                .reason
                .contains(tools::project_gate::PROJECT_ARCHIVED),
            "{}",
            res.refused[0].reason
        );

        assert!(
            fx.forwarded.try_recv().is_err(),
            "refused archived project must never forward to owner"
        );
        assert_eq!(
            fx.store_b
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("OldProj"),
            "owner's project must remain unchanged"
        );
        fx.shutdown().await;
    }

    #[tokio::test]
    async fn session_move_partial_replica_child_without_parent_forwards_child_id_to_owner() {
        let root_id = SessionId::new();
        let child_id = SessionId::new();
        // Calling replica holds only the child row owned by node B; parent row is absent locally.
        let mut fx = SpaceForwardFixture::new(move |seeded| async move {
            seeded
                .create_session(root_id, "m", None, None, Some("OldProj"))
                .await
                .unwrap();
            seeded
                .create_session(child_id, "m", Some(root_id), Some("worker"), None)
                .await
                .unwrap();
            seeded
                .set_title(child_id, "Orphaned Replica Child")
                .await
                .unwrap();
        })
        .await;
        agent::space_tools::drop_session_row_raw(
            &fx._a_dir.path().join("sessions.sqlite"),
            root_id,
        );
        // Owner B holds the complete tree (root + child).
        fx.store_b
            .create_session(root_id, "m", None, None, Some("OldProj"))
            .await
            .unwrap();
        fx.store_b.set_title(root_id, "Owner Root").await.unwrap();
        fx.store_b
            .create_session(child_id, "m", Some(root_id), Some("worker"), None)
            .await
            .unwrap();
        fx.store_b
            .set_title(child_id, "Orphaned Replica Child")
            .await
            .unwrap();

        assert!(fx.store_a.session(root_id).await.unwrap().is_none());

        let res = agent::space_tools::move_sessions_via(
            &fx.agents_a,
            &fx.store_a,
            Some(fx.a_transport.clone()),
            agent::space_tools::SessionMoveArgs {
                sessions: vec![child_id.to_string()],
                space: None,
                project: Some("TargetProj".into()),
                unfile: false,
            },
        )
        .await
        .unwrap();

        assert!(res.refused.is_empty(), "{:?}", res.refused);
        assert!(res.unchanged.is_empty());
        assert_eq!(res.moved.len(), 1);
        assert_eq!(res.moved[0].id, child_id.to_string());
        assert_eq!(res.moved[0].requested, None);
        assert_eq!(res.moved[0].old_project, None);
        assert_eq!(
            res.moved[0].note.as_deref(),
            Some(agent::space_tools::UNRESOLVED_ROOT_NOTE)
        );
        assert_eq!(res.moved[0].new_project.as_deref(), Some("TargetProj"));

        assert_eq!(
            fx.forwarded.try_recv().unwrap(),
            (child_id, Some("TargetProj".to_owned()))
        );
        assert_eq!(
            fx.store_b
                .session(root_id)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("TargetProj"),
            "owner must walk child -> root and update the root's project"
        );
        fx.shutdown().await;
    }
}
