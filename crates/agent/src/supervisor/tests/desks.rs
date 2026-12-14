use super::*;


    /// 148 R1 F5: a desk's model entry leaves with the desk — on a put-away
    /// (`MarkDesk { agent: None }`) and on `DeleteSession`.
    #[tokio::test]
    async fn desk_models_leave_with_the_desk() {
        let (_scratch, a) = agents().await;
        let dir = a.rt.data_dir.clone();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(dir.join("agents/ops.md"), "Ops.").unwrap();
        let agents = Agents::spawn(a);
        let open = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let s = agents
                    .ask(CreateSession {
                        options: CreateSessionOptions::default(),
                        peer: None,
                    })
                    .await
                    .unwrap()
                    .session;
                agents
                    .ask(MarkDesk {
                        session: s,
                        agent: Some("ops".into()),
                    })
                    .await
                    .unwrap();
                agents
                    .ask(SetDeskModel {
                        session: s,
                        model: Some("x/y".into()),
                        effort: None,
                    })
                    .await
                    .unwrap();
                s
            }
        };
        let put_away = open(&agents).await;
        agents
            .ask(MarkDesk {
                session: put_away,
                agent: None,
            })
            .await
            .unwrap();
        let deleted = open(&agents).await;
        agents
            .ask(DeleteSession { session: deleted })
            .await
            .unwrap();
        let kept = open(&agents).await;
        assert_eq!(agents.ask(DeskModelKeys).await.unwrap(), vec![kept]);
        std::fs::remove_dir_all(&dir).unwrap();
    }


    /// 67 §8: a root opened for a remote parent carries its `tools` ceiling
    /// and effort like a local subagent; a plain create carries neither.
    #[tokio::test]
    async fn remote_root_gets_cap_and_effort() {
        let (_scratch, mut a) = agents_with(true).await;
        let remote = RemoteParent {
            session: "parent-1".into(),
            engine: Some("Ab3dEf9h".into()),
        };
        let capped = a
            .create_durable(
                None,
                None,
                None,
                Some("high"),
                Some(Risk::ReadOnly),
                Some(remote),
            )
            .await
            .unwrap();
        assert_eq!(a.caps.get(&capped), Some(&Risk::ReadOnly));
        let row = a.store.session(capped).await.unwrap().unwrap();
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert!(row.parent.is_none(), "a remote child is a root here");
        // 67 §8 / 32 §13.1 amended: it is no longer a leaf — `parent` resolves
        // to the conn, and the directory lists that parent first.
        assert_eq!(
            a.resolve_all(capped, &["parent".to_owned()]).await,
            vec![Ok("parent".to_owned())]
        );
        let rows = a.directory(capped).await.unwrap();
        let p = &rows[0];
        assert_eq!(
            (p.address.as_str(), p.kind, p.reply),
            ("parent", PeerKind::Parent, true)
        );
        assert!(
            p.name.contains("parent-1") && p.name.contains("Ab3dEf9h"),
            "{}",
            p.name
        );
        assert!(a.peer_context(capped).contains("address it as `parent`"));
        // Its `send_message{to: "parent"}` is accepted as an uplink; a reply
        // cannot be awaited across the conn.
        let deliver = |await_reply| Deliver {
            from: capped,
            to: "parent".into(),
            text: "done".into(),
            await_reply,
            reply_to: None,
            request_id: None,
            admitted: CancellationToken::new(),
        };
        let d = a.uplink(&deliver(false), "done".into()).await.unwrap();
        assert_eq!(
            (d.receipt.to.as_str(), d.receipt.state),
            ("parent", PeerMessageState::Accepted)
        );
        assert!(d.reply.is_none());
        assert!(
            a.uplink(&deliver(true), "done".into())
                .await
                .unwrap_err()
                .contains("await_reply")
        );

        let plain = a
            .create_durable(None, None, None, None, None, None)
            .await
            .unwrap();
        assert!(!a.caps.contains_key(&plain));
        let row = a.store.session(plain).await.unwrap().unwrap();
        assert_eq!(row.effort, a.default_effort);
        assert!(a.resolve_all(plain, &["parent".to_owned()]).await[0].is_err());
        assert!(
            a.directory(plain)
                .await
                .unwrap()
                .iter()
                .all(|p| p.address != "parent")
        );
    }


    /// 0095: `create_durable` with a `RemoteParent` persists it on the root
    /// and a restarted supervisor reloads `remote_parent` from the store so
    /// peer listing (`remote_parent_row`), `parent` addressing, and
    /// `peer_context` work identically after restart.
    #[tokio::test]
    async fn remote_parent_survives_supervisor_restart() {
        let scratch = crate::test_dir("remote_parent_restart");
        let dir = scratch.path().to_path_buf();
        let mut a = agents_on(dir.clone(), Some("engine-b"), true).await;

        let remote_root = a
            .create_durable(
                None,
                None,
                None,
                None,
                None,
                Some(RemoteParent {
                    session: "parent-sid".into(),
                    engine: Some("engine-a".into()),
                }),
            )
            .await
            .unwrap();
        let local_root = a
            .create_durable(None, None, None, None, None, None)
            .await
            .unwrap();

        let row = a.store.session(remote_root).await.unwrap().unwrap();
        assert_eq!(row.remote_parent.as_deref(), Some("parent-sid"));
        assert_eq!(row.remote_parent_engine.as_deref(), Some("engine-a"));

        a.store.close().await;
        drop(a);

        let mut a2 = agents_on(dir, Some("engine-b"), true).await;
        let restored = a2
            .remote_parent
            .get(&remote_root)
            .expect("remote_parent restored at startup");
        assert_eq!(restored.session, "parent-sid");
        assert_eq!(restored.engine.as_deref(), Some("engine-a"));
        assert!(!a2.remote_parent.contains_key(&local_root));

        assert_eq!(
            a2.resolve_all(remote_root, &["parent".to_owned()]).await,
            vec![Ok("parent".to_owned())]
        );
        let dir_rows = a2.directory(remote_root).await.unwrap();
        assert_eq!(dir_rows[0].address, "parent");
        assert!(
            dir_rows[0].name.contains("parent-sid") && dir_rows[0].name.contains("engine-a"),
            "{}",
            dir_rows[0].name
        );
        assert!(a2.peer_context(remote_root).contains("parent-sid"));
        assert!(a2.peer_context(remote_root).contains("engine-a"));
        assert!(a2.resolve_all(local_root, &["parent".to_owned()]).await[0].is_err());
    }


    /// 183 §6.6: a desk's `<agent>@<engine>` alias resolves from another engine, and a scope
    /// or alias the owner changed (a replicated row) reaches this engine's policy.
    #[tokio::test]
    async fn desk_aliases_resolve_and_replicated_scope_changes_reach_the_policy() {
        let TwoEngines {
            _scratch,
            mut a,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        // Any member writes an alias: a newer root engine `c` minted as `ops@b` is not b's desk.
        // (Written and closed first: two open handles on one file keep separate log counters.)
        let as_c = Store::open(
            &_scratch.path().join("a").join("sessions.sqlite"),
            Some(mesh::EngineId("c".into())),
        )
        .await
        .unwrap();
        let c_root = SessionId::new();
        as_c.create_session(c_root, "m", None, None, None)
            .await
            .unwrap();
        as_c.set_root_scope(c_root, PeerScope::Owner, Some("ops@b"))
            .await
            .unwrap();
        as_c.close().await;
        // B named its desk; the row replicated here (written as `b`, which owns it).
        let as_b = Store::open(
            &_scratch.path().join("a").join("sessions.sqlite"),
            Some(mesh::EngineId("b".into())),
        )
        .await
        .unwrap();
        as_b.set_root_scope(b_root, PeerScope::Owner, Some("ops@b"))
            .await
            .unwrap();
        assert!(matches!(
            a.resolve(a_root, "ops@b").await,
            Ok(Target::Local(id)) if id == b_root
        ));
        assert_eq!(
            a.communication
                .0
                .read()
                .state(Some(b_root))
                .unwrap()
                .alias
                .as_deref(),
            Some("ops@b")
        );
        assert!(a.resolve(a_root, "nobody@b").await.is_err());
        // B flips its desk to isolated: once mirrored, routes from A are gone.
        as_b.set_root_scope(b_root, PeerScope::Isolated, Some("ops@b"))
            .await
            .unwrap();
        as_b.close().await;
        a.mirror(b_root).await;
        assert_eq!(
            a.communication.0.read().state(Some(b_root)).unwrap().scope,
            PeerScope::Isolated
        );
        assert!(a.communication.0.write().route(a_root, b_root).is_err());
        assert!(
            a.resolve(a_root, "ops@b").await.is_err(),
            "owner scope only"
        );
    }


    /// Part 1(b): the ROOT `theuth` desk stops a GRANDCHILD (and durable sessions
    /// across the engine), and an owner chat stops its own GRANDCHILD while still
    /// refusing sessions in an unrelated root's tree.
    #[tokio::test]
    async fn root_theuth_desk_stops_grandchild_and_owner_chat_stops_own_grandchild() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        // Build `theuth_desk -> child -> grandchild` (running) plus an unrelated durable tree.
        let (_, child, _) = agents.ask(spawn(theuth_desk, "c1", "work")).await.unwrap();
        let gc = SessionId::new();
        store
            .create_session(gc, "m", Some(child), Some("gc1"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: gc,
                pinned: false,
            })
            .await
            .unwrap();
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(gc);
            }))
            .await
            .unwrap();

        let other_root = new_root(&agents).await;
        let other_child = SessionId::new();
        store
            .create_session(other_child, "m", Some(other_root), Some("orphan"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: other_child,
                pinned: false,
            })
            .await
            .unwrap();

        // Root `theuth` desk stops its own GRANDCHILD by `session:<uuid>`.
        let r_gc = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{gc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_gc.child, format!("session:{gc}"));
        assert_eq!(r_gc.name.as_deref(), Some("gc1"));
        assert_eq!(r_gc.status, StopChildStatus::Stopped);

        // Root `theuth` desk stops an idle durable session in another tree and unloads it.
        let r_other = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{other_child}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(r_other.child, format!("session:{other_child}"));
        assert_eq!(r_other.status, StopChildStatus::AlreadyIdle);
        assert!(
            !agents.ask(HasSession(other_child)).await.unwrap(),
            "stopping an idle session must unload it from self.sessions"
        );

        // Owner chat stops its own GRANDCHILD, but is still refused for another root's tree.
        let owner_chat = new_root(&agents).await;
        let oc = SessionId::new();
        let ogc = SessionId::new();
        store
            .create_session(oc, "m", Some(owner_chat), Some("oc"), None)
            .await
            .unwrap();
        store
            .create_session(ogc, "m", Some(oc), Some("ogc"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: ogc,
                pinned: false,
            })
            .await
            .unwrap();
        let r_owner_gc = agents
            .ask(StopChild {
                caller: owner_chat,
                to: format!("session:{ogc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_owner_gc.child, format!("session:{ogc}"));
        assert_eq!(r_owner_gc.status, StopChildStatus::AlreadyIdle);
        assert!(!agents.ask(HasSession(ogc)).await.unwrap());

        let err = agents
            .ask(StopChild {
                caller: owner_chat,
                to: format!("session:{child}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, format!("session:{child} is not one of your children"));

        agents.kill();
    }


    /// Part 1(b): a desk that is NOT root `theuth` (e.g. `ops`) keeps the
    /// direct-parent rule and is refused for a grandchild with the exact same
    /// error as before; a subagent / stream under `theuth` is also refused.
    #[tokio::test]
    async fn non_root_desk_is_refused_for_grandchild() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let store = a.store.clone();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        // `ops_desk -> ops_child -> ops_gc`
        let ops_child = SessionId::new();
        let ops_gc = SessionId::new();
        store
            .create_session(ops_child, "m", Some(ops_desk), Some("ops-c"), None)
            .await
            .unwrap();
        store
            .create_session(ops_gc, "m", Some(ops_child), Some("ops-gc"), None)
            .await
            .unwrap();

        let err_id = agents
            .ask(StopChild {
                caller: ops_desk,
                to: format!("session:{ops_gc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err_id,
            format!("session:{ops_gc} is not one of your children")
        );

        let err_name = agents
            .ask(StopChild {
                caller: ops_desk,
                to: "ops-gc".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err_name, "ops-gc is not one of your children");

        // Direct child of `ops_desk` still succeeds.
        let r_direct = agents
            .ask(StopChild {
                caller: ops_desk,
                to: "ops-c".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_direct.child, format!("session:{ops_child}"));

        // A child under `theuth` desk is NOT the root `theuth` desk and is refused for its grandchild.
        let th_child = SessionId::new();
        let th_gc = SessionId::new();
        let th_ggc = SessionId::new();
        store
            .create_session(th_child, "m", Some(theuth_desk), Some("th-c"), None)
            .await
            .unwrap();
        store
            .create_session(th_gc, "m", Some(th_child), Some("th-gc"), None)
            .await
            .unwrap();
        store
            .create_session(th_ggc, "m", Some(th_gc), Some("th-ggc"), None)
            .await
            .unwrap();
        let err_sub = agents
            .ask(StopChild {
                caller: th_child,
                to: format!("session:{th_ggc}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(
            err_sub,
            format!("session:{th_ggc} is not one of your children")
        );

        agents.kill();
    }


    /// Root `theuth` desk stopping an owner chat (`parent == None`, `desk == None`,
    /// `PeerScope::Owner`) by `session:<uuid>` is refused, and the chat stays running.
    #[tokio::test]
    async fn root_theuth_desk_refuses_stopping_owner_chat_by_uuid() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let agents = Agents::spawn(a);

        let owner_chat = new_root(&agents).await;
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(owner_chat);
            }))
            .await
            .unwrap();

        let err = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{owner_chat}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .expect_err("root theuth desk must refuse stopping an owner chat")
            .to_string();
        assert!(
            err.contains("owner chat"),
            "expected clear owner-chat refusal, got: {err}"
        );
        let (still_running, marked_stopped) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.running.contains(&owner_chat),
                    a.stopped_by_parent.contains(&owner_chat),
                )
            }))
            .await
            .unwrap();
        assert!(still_running, "owner chat must still be running");
        assert!(!marked_stopped, "owner chat must not be marked stopped");
        assert!(
            agents.ask(HasSession(owner_chat)).await.unwrap(),
            "owner chat must remain loaded"
        );

        agents.kill();
    }


    /// Root `theuth` desk stopping another root agent desk (`parent == None`,
    /// `desk.is_some()`) by `session:<uuid>` is refused.
    #[tokio::test]
    async fn root_theuth_desk_refuses_stopping_other_root_desk_by_uuid() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        let agents = Agents::spawn(a);

        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(ops_desk);
            }))
            .await
            .unwrap();

        let err = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{ops_desk}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .expect_err("root theuth desk must refuse stopping another root desk")
            .to_string();
        assert!(
            err.contains("root desk") && err.contains("ops"),
            "expected clear root-desk refusal naming ops, got: {err}"
        );
        let (still_running, marked_stopped) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.running.contains(&ops_desk),
                    a.stopped_by_parent.contains(&ops_desk),
                )
            }))
            .await
            .unwrap();
        assert!(still_running, "other root desk must still be running");
        assert!(
            !marked_stopped,
            "other root desk must not be marked stopped"
        );
        assert!(
            agents.ask(HasSession(ops_desk)).await.unwrap(),
            "other root desk must remain loaded"
        );

        agents.kill();
    }


    /// Root `theuth` desk stopping an orphaned subagent (whose parent stream ended,
    /// outside root `theuth`'s tree) by `session:<uuid>` still succeeds.
    #[tokio::test]
    async fn root_theuth_desk_stops_orphaned_subagent_under_ended_stream() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (theuth_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(theuth_desk, Some("theuth")).await.unwrap();
        let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(ops_desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(ops_desk, crate::MemoryMode::Log)
            .await
            .unwrap();
        let (ended_stream, _) = store.fork_stream(ops_desk, "s1").await.unwrap();
        store.set_archived(ended_stream, true).await.unwrap();
        let agents = Agents::spawn(a);

        // Running orphaned subagent (e.g. stale pacer) under the ended stream.
        let orphan_running = SessionId::new();
        store
            .create_session(
                orphan_running,
                "m",
                Some(ended_stream),
                Some("stale-pacer"),
                None,
            )
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: orphan_running,
                pinned: false,
            })
            .await
            .unwrap();
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(orphan_running);
            }))
            .await
            .unwrap();

        let receipt = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{orphan_running}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(receipt.child, format!("session:{orphan_running}"));
        assert_eq!(receipt.name.as_deref(), Some("stale-pacer"));
        assert_eq!(receipt.status, StopChildStatus::Stopped);

        // Idle orphaned subagent under the same ended stream is also stopped and unloaded.
        let orphan_idle = SessionId::new();
        store
            .create_session(
                orphan_idle,
                "m",
                Some(ended_stream),
                Some("idle-orphan"),
                None,
            )
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: orphan_idle,
                pinned: false,
            })
            .await
            .unwrap();

        let idle_receipt = agents
            .ask(StopChild {
                caller: theuth_desk,
                to: format!("session:{orphan_idle}"),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(idle_receipt.child, format!("session:{orphan_idle}"));
        assert_eq!(idle_receipt.name.as_deref(), Some("idle-orphan"));
        assert_eq!(idle_receipt.status, StopChildStatus::AlreadyIdle);
        assert!(
            !agents.ask(HasSession(orphan_idle)).await.unwrap(),
            "stopped idle orphan must be unloaded from self.sessions"
        );

        agents.kill();
    }
