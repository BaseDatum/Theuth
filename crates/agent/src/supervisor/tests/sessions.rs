use super::*;


    /// Regression (review #3): a deleted or unknown session must never be
    /// resurrected as a brand-new chat when a terminal idle/result wake arrives.
    #[tokio::test]
    async fn deleted_session_not_resurrected_by_terminal_wake() {
        let (_scratch, mut a) = agents_with(true).await;
        let deleted = SessionId::new();
        a.store
            .create_session(deleted, "openai/textonly", None, None, None)
            .await
            .unwrap();
        assert!(a.store.session(deleted).await.unwrap().is_some());
        a.store.delete_session(deleted).await.unwrap();
        assert!(a.store.session(deleted).await.unwrap().is_none());

        a.notice(Notice::TerminalIdle {
            session: deleted,
            event: JobEvent::Idle {
                session: deleted,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                name: Some("main".into()),
                quiet_secs: 60,
                secs: 120,
                nudge: 1,
                user_typed_secs: None,
                output: "$ \n".into(),
                why: String::new(),
            },
        })
        .await;
        a.notice(Notice::TerminalResult {
            session: deleted,
            event: JobEvent::Finished {
                session: deleted,
                id: JobId("main".into()),
                command: "/bin/zsh".into(),
                exit: JobExit::Exited(0),
                secs: 125,
                output: "done\n".into(),
                inline: false,
                pty: true,
                kind: JobKind::Pty,
                files: Vec::new(),
                structured: None,
            },
        })
        .await;

        assert!(
            !a.sessions.contains_key(&deleted),
            "deleted session must not be spawned in memory"
        );
        assert!(
            a.store.session(deleted).await.unwrap().is_none(),
            "deleted session must not be resurrected in SQLite"
        );
        assert_eq!(a.ledger.activity(deleted), None);
    }


    /// 212 §11: a harness rename (`RenameSession`) leaves the title guard alone; only a
    /// user's (`UserRenameSession`, the `rename_session` RPC) sets `user_titled`.
    #[tokio::test]
    async fn only_a_user_rename_guards_the_title() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let id = SessionId::new();
        store
            .create_session(id, "m", None, None, None)
            .await
            .unwrap();
        agents
            .ask(RenameSession {
                session: id,
                title: "Harness title".into(),
            })
            .await
            .unwrap();
        assert!(!store.title_guard(id).await.unwrap().user_titled);
        agents
            .ask(UserRenameSession {
                session: id,
                title: " Mine ".into(),
            })
            .await
            .unwrap();
        assert!(store.title_guard(id).await.unwrap().user_titled);
        assert_eq!(store.session(id).await.unwrap().unwrap().title, "Mine");
    }


    /// 235 review #7: `SessionMemoryQuery` in log mode renders persisted markers
    /// into `view` (`level > 0` for coarsened markers) and reports `generation`,
    /// `tail_bytes`, and `view_bytes`.
    #[tokio::test]
    async fn log_mode_session_memory_query_renders_markers_and_counters() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let store = a.store.clone();
        let cfg = LogConfig {
            marker_turns: 4,
            view_bytes: 12_000,
            ..LogConfig::default()
        };
        let log_index = LogIndex::open(
            dir.join("log.sqlite"),
            dir.join("sessions.sqlite"),
            cfg.clone(),
        )
        .await
        .unwrap();
        store.set_log_sink(log_index.sink());
        Arc::make_mut(&mut a.cfg).log = cfg;
        a.log_index = log_index.clone();
        let agents = Agents::spawn(a);

        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        // Append messages: seq 0..=2 (covered by markers) and seq 3 (still in tail).
        for text in ["m0", "m1", "m2", "tail message payload"] {
            store
                .append(open.session, &genai::chat::ChatMessage::user(text))
                .await
                .unwrap();
        }
        log_index
            .append_markers(
                open.session,
                vec![
                    crate::log_index::markers::Marker {
                        from_seq: 0,
                        to_seq: 1,
                        from_at: None,
                        to_at: None,
                        turns: 8, // > marker_turns (4) => coarsened (level > 0)
                        tools: vec![("read_file".into(), 2)],
                        files: vec!["a.rs".into()],
                        errors: 0,
                        error_tools: Vec::new(),
                        users: vec!["m0".into()],
                        ..Default::default()
                    },
                    crate::log_index::markers::Marker {
                        from_seq: 2,
                        to_seq: 2,
                        from_at: None,
                        to_at: None,
                        turns: 1,
                        tools: Vec::new(),
                        files: Vec::new(),
                        errors: 0,
                        error_tools: Vec::new(),
                        users: vec!["m2".into()],
                        ..Default::default()
                    },
                ],
            )
            .await
            .unwrap();

        let mem = agents
            .ask(SessionMemoryQuery {
                session: open.session,
            })
            .await
            .unwrap();
        assert_eq!(mem.mode, MemoryMode::Log);
        assert_eq!(mem.view.len(), 2);
        assert!(
            mem.view[0].text.contains("<log seq=\"0-1\""),
            "{:?}",
            mem.view
        );
        assert!(
            mem.view[0].level > 0,
            "coarsened marker must have level > 0"
        );
        assert!(
            mem.view[1].text.contains("<log seq=\"2-2\""),
            "{:?}",
            mem.view
        );
        assert_eq!(mem.view[1].level, 0);
        assert_eq!(mem.generation, 1);
        assert!(mem.tail_bytes > 0, "tail_bytes must reflect kept tail");
        assert_eq!(mem.view_bytes, 12_000);
        assert!(!mem.settling);
    }


    #[tokio::test]
    async fn fork_log_mode_session_copies_markers_within_cut() {
        let (_scratch, mut a) = agents_with(false).await;
        let dir = a.rt.data_dir.clone();
        let store = a.store.clone();
        let cfg = LogConfig {
            marker_turns: 4,
            view_bytes: 12_000,
            ..LogConfig::default()
        };
        let log_index = LogIndex::open(
            dir.join("log.sqlite"),
            dir.join("sessions.sqlite"),
            cfg.clone(),
        )
        .await
        .unwrap();
        store.set_log_sink(log_index.sink());
        Arc::make_mut(&mut a.cfg).log = cfg;
        a.log_index = log_index.clone();
        let agents = Agents::spawn(a);

        let open = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Log),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        for msg in [
            genai::chat::ChatMessage::user("u1"),
            genai::chat::ChatMessage::assistant("a1"),
            genai::chat::ChatMessage::user("u2"),
            genai::chat::ChatMessage::assistant("a2"),
        ] {
            store.append(open.session, &msg).await.unwrap();
        }
        log_index
            .set_previous_mode(open.session, "endless")
            .await
            .unwrap();
        let m1 = crate::log_index::markers::Marker {
            from_seq: 0,
            to_seq: 1,
            from_at: None,
            to_at: None,
            turns: 1,
            tools: vec![("read_file".into(), 1)],
            files: vec!["a.rs".into()],
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["u1".into()],
            ..Default::default()
        };
        let m2 = crate::log_index::markers::Marker {
            from_seq: 2,
            to_seq: 3,
            from_at: None,
            to_at: None,
            turns: 1,
            tools: Vec::new(),
            files: Vec::new(),
            errors: 0,
            error_tools: Vec::new(),
            users: vec!["u2".into()],
            ..Default::default()
        };
        log_index
            .append_markers(open.session, vec![m1.clone(), m2.clone()])
            .await
            .unwrap();

        // Whole fork keeps log mode, both markers, and previous_mode.
        let whole = agents
            .ask(ForkSession {
                session: open.session,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(store.session_memory(whole).await.unwrap(), MemoryMode::Log);
        assert_eq!(
            log_index.markers(whole).await.unwrap(),
            vec![m1.clone(), m2]
        );
        assert_eq!(
            log_index.previous_mode(whole).await.as_deref(),
            Some("endless")
        );
        let mem = agents
            .ask(SessionMemoryQuery { session: whole })
            .await
            .unwrap();
        assert_eq!(mem.mode, MemoryMode::Log);
        assert_eq!(mem.view.len(), 2);

        // Mid-history fork (through turn 1 at seq 0 => seq 0..=1) keeps m1 and drops m2.
        let cut = agents
            .ask(ForkSession {
                session: open.session,
                through: Some(0),
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(store.session_memory(cut).await.unwrap(), MemoryMode::Log);
        assert_eq!(log_index.markers(cut).await.unwrap(), vec![m1]);
        assert_eq!(
            log_index.previous_mode(cut).await.as_deref(),
            Some("endless")
        );
    }


    /// 183 §12.5 (Z live proof): a chat created in a folder that exists here
    /// works there — the tools' cwd and the prompt's "Working directory" —
    /// not in the engine's own cwd; a folder missing here keeps the default.
    #[tokio::test]
    async fn a_chat_created_in_a_folder_is_seated_there() {
        let (scratch, a) = agents_with(false).await;
        let agents = Agents::spawn(a);
        let create = |cwd: &Path| CreateSession {
            options: crate::CreateSessionOptions {
                cwd: Some(cwd.to_string_lossy().into_owned()),
                ..Default::default()
            },
            peer: None,
        };
        let here = scratch.path().join("proj");
        std::fs::create_dir_all(&here).unwrap();
        let s = agents.ask(create(&here)).await.unwrap().session;
        assert_eq!(tools::seat::cwd(s).unwrap(), here);
        let gone = agents
            .ask(create(&scratch.path().join("missing")))
            .await
            .unwrap()
            .session;
        assert_eq!(
            tools::seat::cwd(gone).unwrap(),
            std::env::current_dir().unwrap()
        );
    }


    /// The 1760 % desk: an endless session that never compacted priced its
    /// whole raw history as the frame. `load_session` and the breakdown now
    /// report the view the next turn opens with, not the transcript.
    #[tokio::test]
    async fn an_endless_session_reports_its_view_not_its_raw_history() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let endless = a.endless.clone();
        let agents = Agents::spawn(a);
        let session = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        agents
            .ask(EndlessPause {
                session,
                paused: true,
            })
            .await
            .unwrap();
        let mut raw = 0u32;
        for k in 0..60 {
            let m = ChatMessage::user(format!("row {k}: {}", "word ".repeat(4_000)));
            raw += crate::compact::est(&m);
            store.append(session, &m).await.unwrap();
        }
        // Mechanical lines for every unit, as the service's fold makes them
        // (no model; 201 P5: `/compact` in a chat is a trim now).
        endless.fold(session).await.unwrap();
        let view = endless_view_tokens(&endless, session).await.unwrap();
        assert!(view > 0 && view < raw / 2, "view {view} vs raw {raw}");
        let loaded = agents
            .ask(LoadSession {
                session,
                before: None,
                limit: None,
                settled_only: false,
            })
            .await
            .unwrap();
        assert_eq!(loaded.context_estimate, Some(view));
        let b = agents
            .ask(SessionContextBreakdown { session })
            .await
            .unwrap();
        assert_eq!(b.total_estimate, view);
    }

    #[tokio::test]
    async fn session_context_view_returns_system_sections_tools_and_history() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let session = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;
        store
            .append(
                session,
                &ChatMessage::user(
                    "Inspect context view.\n\n<knowledge>\n- arch/context: block layout\n</knowledge>",
                ),
            )
            .await
            .unwrap();
        store
            .append(session, &ChatMessage::assistant("Context view ready."))
            .await
            .unwrap();

        let view = agents
            .ask(SessionContextView { session })
            .await
            .unwrap();
        assert_eq!(view.session, session);
        assert!(view.window_tokens > 0);
        assert!(view.estimated_tokens > 0);
        assert_eq!(
            view.blocks.iter().map(|b| b.tokens).sum::<u64>(),
            view.estimated_tokens
        );
        assert_eq!(
            view.cached_tokens + view.fresh_tokens,
            view.estimated_tokens
        );
        assert!(
            view.blocks
                .iter()
                .any(|b| b.kind == crate::ContextBlockKind::SystemSection
                    && b.section_id.as_deref() == Some("core.header"))
        );
        assert!(
            view.blocks
                .iter()
                .any(|b| b.kind == crate::ContextBlockKind::User
                    && b.content.contains("Inspect context view."))
        );
        assert!(
            view.blocks
                .iter()
                .any(|b| b.kind == crate::ContextBlockKind::Knowledge
                    && b.content.contains("arch/context"))
        );
        assert!(
            view.blocks
                .iter()
                .any(|b| b.kind == crate::ContextBlockKind::Assistant
                    && b.content.contains("Context view ready."))
        );
        // Joining system prompt sections matches `raw_system_prompt`.
        let joined_sys = view
            .blocks
            .iter()
            .filter(|b| b.kind == crate::ContextBlockKind::SystemSection)
            .map(|b| b.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        assert_eq!(joined_sys, view.raw_system_prompt);
        // Unknown session returns Err.
        assert!(
            agents
                .ask(SessionContextView {
                    session: SessionId::new(),
                })
                .await
                .is_err()
        );
    }


    /// 137 §11.2 / §14: `session_memory` of an epochs session is `mode:
    /// epochs` with an empty view; `create_session.options.memory` lands in
    /// the column; `/endless` flips an idle session both ways; `view_bytes`
    /// is range-checked. The tree itself is the service's (W1).
    #[tokio::test]
    async fn memory_mode_is_created_queried_and_switched() {
        let (_scratch, a) = agents_with(false).await;
        let agents = Agents::spawn(a);
        let open = |memory| {
            agents.ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory,
                    ..Default::default()
                },
                peer: None,
            })
        };
        let plain = open(None).await.unwrap().session;
        let m = agents
            .ask(SessionMemoryQuery { session: plain })
            .await
            .unwrap();
        assert_eq!(m.mode, MemoryMode::Epochs);
        assert!(m.view.is_empty() && m.backfill.is_none());
        assert_eq!(m.stats, crate::EndlessStats::default());

        let endless = open(Some(MemoryMode::Endless)).await.unwrap().session;
        let m = agents
            .ask(SessionMemoryQuery { session: endless })
            .await
            .unwrap();
        assert_eq!(m.mode, MemoryMode::Endless);
        // Idle: `off` then `on` again, each a store write the query reflects.
        let m = agents
            .ask(SetSessionMemory {
                session: endless,
                mode: MemoryMode::Epochs,
                filter: UnitFilter::All,
                restore_previous: false,
            })
            .await
            .unwrap();
        assert_eq!(m.memory.mode, MemoryMode::Epochs);
        // R1-D6: a meeting-filtered switch is the same store write.
        let m = agents
            .ask(SetSessionMemory {
                session: plain,
                mode: MemoryMode::Endless,
                filter: UnitFilter::Meeting,
                restore_previous: false,
            })
            .await
            .unwrap();
        assert_eq!(m.memory.mode, MemoryMode::Endless);
        // RenderMemoryView: lines within the budget (an empty tree renders none).
        assert!(
            agents
                .ask(RenderMemoryView {
                    session: plain,
                    bytes: 32_000,
                })
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            agents
                .ask(SessionMemoryQuery { session: plain })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
        // R1-D2b: the view budget is range-checked.
        let e = agents
            .ask(SetSessionViewBytes {
                session: plain,
                bytes: 1_000,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("out of range"), "{e}");
        assert_eq!(
            agents
                .ask(SetSessionViewBytes {
                    session: plain,
                    bytes: 128_000,
                })
                .await
                .unwrap()
                .mode,
            MemoryMode::Endless
        );
        // An unknown session is refused, not created.
        assert!(
            agents
                .ask(SessionMemoryQuery {
                    session: SessionId::new(),
                })
                .await
                .is_err()
        );
    }


    /// 51 §4.1–§4.2: a private root needs a view and an owning peer; once
    /// open it authorizes only that peer, is absent from the durable list
    /// and present in `PrivateTrees`, and its state reads through its own store.
    #[tokio::test]
    async fn private_root_is_owned_and_unlisted() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let private = |view: Option<&str>| CreateSessionOptions {
            retention: Retention::Private,
            project: None,
            view: view.map(str::to_owned),
            ..Default::default()
        };
        let no_peer = agents
            .ask(CreateSession {
                options: private(Some("v1")),
                peer: None,
            })
            .await;
        assert_eq!(refused(no_peer), "a private session needs an RPC peer");
        let no_view = agents
            .ask(CreateSession {
                options: private(None),
                peer: Some((7, CancellationToken::new())),
            })
            .await;
        assert_eq!(refused(no_view), "a private session needs a view");

        let open = open_private(&agents, 7, CancellationToken::new()).await;
        assert_eq!(open.retention, Retention::Private);
        assert_eq!(open.session, open.root);
        assert_eq!(open.lease_secret.as_deref().map(str::len), Some(64));

        let authorize = |session, peer| agents.ask(Authorize { session, peer });
        let auth = authorize(open.root, Some(7)).await.unwrap();
        assert_eq!(
            (auth.root, auth.retention, auth.owner_peer),
            (open.root, Retention::Private, Some(7))
        );
        assert!(auth.resources.is_private());
        assert_eq!(auth.generation, 1);
        for peer in [Some(8), None] {
            assert_eq!(refused(authorize(open.root, peer).await), "unauthorized");
        }
        assert_eq!(
            refused(authorize(SessionId::new(), Some(7)).await),
            "no such session"
        );
        // A durable root: any peer, the durable capability, listed with its project.
        let durable = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("ops".into()),
                    ..CreateSessionOptions::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert!(durable.lease_secret.is_none());
        let auth = authorize(durable.root, Some(99)).await.unwrap();
        assert_eq!(
            (auth.retention, auth.generation, auth.owner_peer),
            (Retention::Durable, 0, None)
        );

        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(
            listed
                .iter()
                .any(|s| s.id == durable.root && s.project.as_deref() == Some("ops"))
        );
        assert!(
            !listed.iter().any(|s| s.id == open.root),
            "private root listed"
        );
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(open.root, open.root, 7)]
        );
        // Session-scoped reads route to the tree's store: the private row
        // answers from the in-memory store, and the subtree listing is empty.
        agents.ask(GetTodos { session: open.root }).await.unwrap();
        assert!(
            agents
                .ask(ListAgents { session: open.root })
                .await
                .unwrap()
                .is_empty()
        );
    }


    /// 51 §4.4: only the holder may leave; a left tree is revoked at once,
    /// fails `Authorize` closed, and input to its id recreates nothing durable.
    #[tokio::test]
    async fn leave_revokes_and_never_recreates() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let open = open_private(&agents, 7, CancellationToken::new()).await;
        let root = open.root;
        let leave = |peer| {
            agents.ask(LeaveSession {
                session: root,
                lease_secret: None,
                peer,
            })
        };
        assert_eq!(refused(leave(8).await), "unauthorized");
        let left = leave(7).await.unwrap();
        assert!(left.revoked);
        assert_eq!(left.cleanup, CleanupStatus::Pending);

        let e = refused(
            agents
                .ask(Authorize {
                    session: root,
                    peer: Some(7),
                })
                .await,
        );
        assert!(e.starts_with("session clos"), "{e}");
        // Still listed while closing: a subscriber seeded now must filter its
        // closing/deleted events (RPC filter map is insert-only).
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 7)]
        );
        assert_eq!(refused(leave(7).await), "session closed");
        // Input to the closed id is refused (the caller learns it), not turned
        // into a durable row.
        let e = refused(
            agents
                .ask(SendInput {
                    channel: None,
                    session: Some(root),
                    text: "hello".into(),
                    files: Vec::new(),
                    delivery: Delivery::default(),
                    id: None,
                    origin: Some(crate::InputOrigin::User),
                })
                .await,
        );
        assert!(e.contains("session closed"), "{e}");
        assert!(store.session(root).await.unwrap().is_none());
        assert!(
            !agents
                .ask(ListSessions)
                .await
                .unwrap()
                .iter()
                .any(|s| s.id == root)
        );
        // Teardown ran off-mailbox; the tree is gone for good.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(agents.ask(PrivateTrees).await.unwrap().is_empty());
    }


    /// 51 §4.3: `resume_private` needs the view and the current secret,
    /// rotates it and rebinds the owner. Rebinding cancels the old owner's
    /// watcher (its dead connection no longer closes the root); the new
    /// owner's does after the grace.
    #[tokio::test]
    async fn resume_rebinds_and_cancels_old_watcher() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let old_closed = CancellationToken::new();
        let open = open_private(&agents, 7, old_closed.clone()).await;
        let (root, secret) = (open.root, open.lease_secret.unwrap());
        let resume = |view: &str, secret: &str, peer: u64, closed: CancellationToken| {
            agents.ask(ResumePrivate {
                session: root,
                view: view.to_owned(),
                lease_secret: secret.to_owned(),
                peer: (peer, closed),
            })
        };
        let authorize = |peer| {
            agents.ask(Authorize {
                session: root,
                peer: Some(peer),
            })
        };
        assert_eq!(
            refused(resume("v1", "nope", 9, CancellationToken::new()).await),
            "unauthorized"
        );
        assert_eq!(
            refused(resume("v2", &secret, 9, CancellationToken::new()).await),
            "unauthorized"
        );
        let new_closed = CancellationToken::new();
        let rebound = resume("v1", &secret, 9, new_closed.clone()).await.unwrap();
        let rotated = rebound.lease_secret.unwrap();
        assert_ne!(rotated, secret);
        assert_eq!(
            refused(resume("v1", &secret, 9, CancellationToken::new()).await),
            "unauthorized",
            "old secret still accepted"
        );
        authorize(9).await.unwrap();
        assert_eq!(refused(authorize(7).await), "unauthorized");
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 9)]
        );

        // The old connection dies well past the (200 ms) grace: the root stays.
        old_closed.cancel();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            agents.ask(PrivateTrees).await.unwrap(),
            vec![(root, root, 9)]
        );
        // The holder's connection dies: the root closes itself after the grace.
        new_closed.cancel();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(agents.ask(PrivateTrees).await.unwrap().is_empty());
        assert!(refused(authorize(9).await).starts_with("session clos"));
    }


    /// Lane P3b: `CreateSession` with `harness` rejects unsupported options
    /// (`memory=endless`, `advisor`, `private`) before creating a session,
    /// forwards `model`, `effort`, and `skills`, attaches `notebook`, and
    /// sets `PeerScope::Owner` like `create_durable`.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn create_session_acp_harness_forwards_options_attaches_notebook_sets_owner_scope_and_rejects_unsupported()
     {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let rt = a.rt.clone();
        let data_dir = rt.data_dir.clone();
        let log = install_py_fake_harness(&data_dir);

        // Stage one skill under `<data_dir>/skills/demo-skill/SKILL.md`.
        let skill_dir = data_dir.join("skills").join("demo-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: demo\n---\nDemo body\n",
        )
        .unwrap();
        let work_dir = crate::test_dir("acp-top-cwd");

        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // 1. Unsupported options fail cleanly before creating any session row.
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("endless memory"),
            "memory=endless must error clearly"
        );
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    advisor: Some(("m".into(), None)),
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("advisor"),
            "advisor must error clearly"
        );
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    retention: Retention::Private,
                    ..Default::default()
                },
                peer: None,
            })
            .await;
        assert!(
            refused(err).contains("private"),
            "private retention must error clearly"
        );
        assert!(
            store.list_sessions().await.unwrap().is_empty(),
            "rejected creates must not leave rows behind"
        );

        // 2. Valid top-level ACP harness session forwards everything and sets Owner scope.
        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("pyfake".into()),
                    model: Some("m2".into()),
                    effort: Some("high".into()),
                    skills: vec!["demo-skill".into()],
                    notebook: Some("notes-1".into()),
                    project: Some("proj-a".into()),
                    cwd: Some(work_dir.path().display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(open.session, open.root);
        let id = open.session;

        let row = store.session(id).await.unwrap().unwrap();
        assert_eq!(row.parent, None);
        assert_eq!(row.agent.as_deref(), Some("pyfake"));
        assert_eq!(row.notebook.as_deref(), Some("notes-1"));
        assert_eq!(row.project.as_deref(), Some("proj-a"));
        assert_eq!(
            store.acp_skills(id).await.unwrap(),
            vec!["demo-skill".to_owned()]
        );
        assert_eq!(
            store.root_scope(id).await.unwrap(),
            Some((PeerScope::Owner, None))
        );
        let policy_is_owner = agents
            .ask(With(move |a: &mut Agents| {
                a.communication.0.read().state(Some(id)).unwrap().scope == PeerScope::Owner
            }))
            .await
            .unwrap();
        assert!(policy_is_owner);

        // Wait for the fake harness handshake (model + effort options applied).
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::HarnessModelChanged { session, model } if *session == id && model == "m2"),
        )
        .await;

        let logged: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let set_opts: Vec<(&str, &str)> = logged
            .iter()
            .filter(|m| m["method"] == "session/set_config_option")
            .map(|m| {
                (
                    m["params"]["configId"].as_str().unwrap(),
                    m["params"]["value"].as_str().unwrap(),
                )
            })
            .collect();
        assert!(
            set_opts.contains(&("model", "m2")),
            "model forwarded: {set_opts:?}"
        );
        assert!(
            set_opts.contains(&("effort", "high")),
            "effort forwarded: {set_opts:?}"
        );
        assert!(
            work_dir
                .path()
                .join(".agents")
                .join("skills")
                .join("demo-skill")
                .join("SKILL.md")
                .exists(),
            "requested skill materialised into cwd"
        );
    }

    /// 67 §8: a remote parent opening an external-harness root (`harness` +
    /// `parent_session`/`parent_engine`) records it like a native root's
    /// `create_durable`: on the row (restart reload) and in `remote_parent`
    /// (peer row, `parent` addressing). A harness root without a parent
    /// records none.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn create_session_acp_harness_records_remote_parent_like_native() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        install_py_fake_harness(&a.rt.data_dir);
        let work_dir = crate::test_dir("acp-remote-parent-cwd");
        let agents = Agents::spawn(a);

        let open = |parent: Option<(&str, &str)>| CreateSession {
            options: CreateSessionOptions {
                harness: Some("pyfake".into()),
                cwd: Some(work_dir.path().display().to_string()),
                parent_session: parent.map(|(s, _)| s.to_owned()),
                parent_engine: parent.map(|(_, e)| e.to_owned()),
                ..Default::default()
            },
            peer: None,
        };
        let child = agents
            .ask(open(Some(("parent-sid", "engine-a"))))
            .await
            .unwrap()
            .session;
        let lone = agents.ask(open(None)).await.unwrap().session;

        let row = store.session(child).await.unwrap().unwrap();
        assert_eq!(row.agent.as_deref(), Some("pyfake"));
        assert_eq!(row.remote_parent.as_deref(), Some("parent-sid"));
        assert_eq!(row.remote_parent_engine.as_deref(), Some("engine-a"));
        let row = store.session(lone).await.unwrap().unwrap();
        assert_eq!(row.remote_parent, None);
        assert_eq!(row.remote_parent_engine, None);

        let live = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.remote_parent
                        .get(&child)
                        .map(|p| (p.session.clone(), p.engine.clone())),
                    a.remote_parent.contains_key(&lone),
                )
            }))
            .await
            .unwrap();
        assert_eq!(
            live,
            (
                Some(("parent-sid".to_owned(), Some("engine-a".to_owned()))),
                false
            )
        );
    }


    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fork_stream_registers_sibling_communication_and_skips_handoff() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 1;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(desk, &ChatMessage::user("desk opener"))
            .await
            .unwrap();
        let agents = Agents::spawn(a);

        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .expect("fork s2");

        // 1. Peer discovery (`discover_peers` / `ListPeers`) and routing between s0, s1, s2.
        let s1_peers = agents
            .ask(ListPeers {
                session: s1,
                query: None,
                kind: None,
                limit: Some(20),
                cursor: None,
                active_only: false,
                include_archived: false,
            })
            .await
            .expect("list peers from s1");
        let p_desk = s1_peers
            .peers
            .iter()
            .find(|p| p.address == format!("session:{desk}"))
            .expect("s1 sees desk s0");
        assert_eq!(
            p_desk.relationship,
            crate::communication::PeerRelationship::Parent
        );
        assert!(p_desk.send && p_desk.reply);
        let p_s2 = s1_peers
            .peers
            .iter()
            .find(|p| p.address == format!("session:{s2}"))
            .expect("s1 sees sibling s2");
        assert_eq!(
            p_s2.relationship,
            crate::communication::PeerRelationship::Sibling
        );
        assert_eq!(p_s2.name, "s2");
        assert!(p_s2.send && p_s2.reply);

        let s0_peers = agents
            .ask(ListPeers {
                session: desk,
                query: None,
                kind: None,
                limit: Some(20),
                cursor: None,
                active_only: false,
                include_archived: false,
            })
            .await
            .expect("list peers from s0");
        for (sid, label) in [(s1, "s1"), (s2, "s2")] {
            let p = s0_peers
                .peers
                .iter()
                .find(|p| p.address == format!("session:{sid}"))
                .expect("s0 sees stream child");
            assert_eq!(
                p.relationship,
                crate::communication::PeerRelationship::Child
            );
            assert_eq!(p.name, label);
            assert!(p.send && p.reply);
        }

        // `send_message` policy routing permits s1 <-> s2 and s1 -> s0.
        agents
            .ask(With(move |a: &mut Agents| {
                assert!(a.communication.0.write().route(s1, s2).is_ok());
                assert!(a.communication.0.write().route(s2, s1).is_ok());
                assert!(a.communication.0.write().route(s1, desk).is_ok());
                assert!(a.communication.0.write().route(desk, s1).is_ok());
            }))
            .await
            .unwrap();

        // 2. `child_finished` for a `SessionKind::Stream` clears turn_text + ledger without
        //    handing off a `<message from="session:s1">` to stream 0.
        let turn = TurnId::new();
        let before_msgs = store.frame(desk).await.unwrap().2.len();
        // Materialize s1's live actor via `DeliverNote` (idle park, no turn started).
        agents
            .ask(DeliverNote {
                session: s1,
                text: "<sibling s0> heads up".into(),
            })
            .await
            .unwrap();

        let (turn_text_left, exchanges_after) = agents
            .ask(With(move |a: &mut Agents| {
                assert_eq!(
                    a.sessions.get(&s1).map(|l| l.kind),
                    Some(SessionKind::Stream)
                );
                a.turn_text.insert((s1, turn), "stream result".into());
                let rt = tokio::runtime::Handle::current();
                tokio::task::block_in_place(|| {
                    rt.block_on(async {
                        a.child_finished(s1, turn, "end_turn").await;
                        let left = a.turn_text.contains_key(&(s1, turn));
                        let ex: i64 = sqlx::query_scalar(
                            "SELECT COUNT(*) FROM peer_exchanges WHERE recipient_session = ?",
                        )
                        .bind(desk.to_string())
                        .fetch_one(a.store.pool())
                        .await
                        .unwrap();
                        (left, ex)
                    })
                })
            }))
            .await
            .unwrap();
        assert!(
            !turn_text_left,
            "child_finished must clear stream turn_text"
        );
        assert_eq!(
            exchanges_after, 0,
            "stream must NOT hand off a peer message to s0"
        );
        assert_eq!(
            store.frame(desk).await.unwrap().2.len(),
            before_msgs,
            "s0 transcript untouched by stream finish"
        );

        // 3. `SpawnChild` from `s1` (raw depth 1, max_depth = 1) is exempt from parent-depth
        //    penalty, whereas an ordinary depth-1 child of `desk` IS refused at depth 1.
        let ordinary_child = SessionId::new();
        store
            .create_session(ordinary_child, "fake/m", Some(desk), Some("helper"), None)
            .await
            .unwrap();
        let refused_helper = agents
            .ask(SpawnChild {
                parent: ordinary_child,
                name: Some("grandchild".into()),
                role: None,
                task: "work".into(),
                agent: None,
                model: None,
                effort: None,
                cwd: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await;
        assert_eq!(
            refused(refused_helper),
            "subagents are not available at depth 1"
        );

        let stream_child = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("s1-helper".into()),
                role: None,
                task: "work".into(),
                agent: None,
                model: None,
                effort: None,
                cwd: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await;
        assert!(
            stream_child.is_ok(),
            "stream at raw depth 1 must be allowed to spawn a subagent when max_depth == 1: {stream_child:?}"
        );
    }


    #[tokio::test]
    async fn stream_forked_event_emitted() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(desk, &ChatMessage::user("desk opener"))
            .await
            .unwrap();
        let reply_seq = store
            .append(desk, &ChatMessage::assistant("desk reply"))
            .await
            .unwrap();
        let desk_row = store.session(desk).await.unwrap().unwrap();
        let expected_model = view::effective_model(&desk_row, None);

        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");

        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::StreamForked { stream, .. } if *stream == s1),
        )
        .await;
        let AgentEvent::StreamForked {
            desk: ev_desk,
            stream: ev_stream,
            label,
            fork_seq,
            model,
        } = ev
        else {
            unreachable!()
        };
        assert_eq!(ev_desk, desk);
        assert_eq!(ev_stream, s1);
        assert_eq!(label, "s1");
        assert_eq!(fork_seq, Some(reply_seq));
        assert_eq!(model, expected_model);

        // Also verify `list_agents` surfaces `AgentInfo.stream_fork_seq`.
        let list = agents.ask(ListAgents { session: desk }).await.unwrap();
        let info = list.iter().find(|r| r.id == s1).expect("s1 in list_agents");
        assert_eq!(info.kind, SessionKind::Stream);
        assert_eq!(info.stream_fork_seq, Some(reply_seq));
    }

    #[tokio::test]
    async fn non_desk_log_session_fork_gets_stream_notice_sibling_note_and_end_note() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store
            .set_session_memory(chat, MemoryMode::Log)
            .await
            .unwrap();
        store
            .append(chat, &ChatMessage::user("chat opener"))
            .await
            .unwrap();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);

        // Fork a plain non-desk log-mode session (`desk == None`).
        let s1 = agents
            .ask(ForkStream {
                desk: chat,
                label: "s1".into(),
            })
            .await
            .expect("fork non-desk log chat");

        let notice = agents
            .ask(crate::StreamNoticeQuery(s1))
            .await
            .unwrap()
            .expect("registered non-desk stream must produce a <stream> notice");
        assert!(
            notice.starts_with("<stream>\nYou are parallel stream `s1` of this session"),
            "unexpected chat stream notice: {notice}"
        );
        assert!(notice.contains(&format!("s0 (session:{chat})")), "{notice}");
        assert!(notice.ends_with("\n</stream>"), "{notice}");

        // Simulate an overlapping file touch and a knowledge write during s1's turn, then end it.
        let turn = TurnId::new();
        for ev in [
            AgentEvent::ToolCallStarted {
                session: chat,
                turn,
                call_id: "c0".into(),
                name: "edit".into(),
                args: serde_json::json!({"path": "src/app.rs"}),
            },
            AgentEvent::ToolCallFinished {
                session: chat,
                turn,
                call_id: "c0".into(),
                output: "ok".into(),
                is_error: false,
                files: vec![],
                mcp_app: None,
            },
            AgentEvent::ToolCallStarted {
                session: s1,
                turn,
                call_id: "c1".into(),
                name: "edit".into(),
                args: serde_json::json!({"path": "./src/app.rs"}),
            },
            AgentEvent::ToolCallFinished {
                session: s1,
                turn,
                call_id: "c1".into(),
                output: "ok".into(),
                is_error: false,
                files: vec![],
                mcp_app: None,
            },
            AgentEvent::ToolCallStarted {
                session: s1,
                turn,
                call_id: "c2".into(),
                name: "knowledge_put".into(),
                args: serde_json::json!({"id": "facts/deploy"}),
            },
            AgentEvent::ToolCallFinished {
                session: s1,
                turn,
                call_id: "c2".into(),
                output: "ok".into(),
                is_error: false,
                files: vec![],
                mcp_app: None,
            },
        ] {
            agents.ask(ev).await.unwrap();
        }
        agents
            .ask(PeerTurnFinished {
                session: s1,
                turn,
                scope: None,
                text: "checked staging deploy".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: s1,
                turn,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();

        // Collect the two passive StreamNote events delivered to `chat` (`<sibling s1>` and `<stream s1 done>`).
        let mut sibling_note = None;
        let mut done_note = None;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while (sibling_note.is_none() || done_note.is_none())
            && tokio::time::Instant::now() < deadline
        {
            if let Ok(Some(AgentEvent::StreamNote { session, text, .. })) =
                tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await
                && session == chat
            {
                if text.starts_with("<sibling s1>") {
                    sibling_note = Some(text);
                } else if text.starts_with("<stream s1 done>") {
                    done_note = Some(text);
                }
            }
        }
        let sib = sibling_note.expect("chat stream 0 must receive <sibling s1> note");
        assert!(sib.contains("touched src/app.rs"), "{sib}");
        assert!(sib.contains("knowledge facts/deploy"), "{sib}");

        let done = done_note.expect("chat stream 0 must receive <stream s1 done> end note");
        assert!(
            done.starts_with("<stream s1 done> checked staging deploy, 1 turns, $0.00"),
            "unexpected end note: {done}"
        );

        let archived: i64 = sqlx::query_scalar("SELECT archived FROM sessions WHERE id = ?")
            .bind(s1.to_string())
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(archived, 1, "finished non-desk stream must be archived");
    }

    #[test]
    fn fork_stream_send_rpc_on_busy_log_chat_returns_stream_without_interrupting_parent() {
        use crate::rpc_turns::TurnsApiServer as _;
        crate::rpc_forward::install_forward_hooks(crate::rpc_forward::ForwardHooks {
            sessions_running: || false,
            expected: |_| None,
            attachment_name: |_| None,
            attachments_dir: |d| d.join("attachments"),
            fetch_attachment: |_, _, _, _| Box::pin(async { Err(anyhow::anyhow!("unused")) }),
            fetch_contact_file: |_, _, _, _, _| Box::pin(async { Ok(None) }),
        });
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let (rt, store) = (a.rt.clone(), a.store.clone());

            // 1. Log-mode chat (non-desk), busy with an active running turn.
            let (chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store
                .set_session_memory(chat, MemoryMode::Log)
                .await
                .unwrap();
            store
                .append(chat, &ChatMessage::user("first turn"))
                .await
                .unwrap();
            store
                .append(chat, &ChatMessage::assistant("first reply"))
                .await
                .unwrap();
            let busy_seq = store
                .append(chat, &ChatMessage::user("still running turn"))
                .await
                .unwrap();

            // 2. Non-log chats (epochs and fractal/endless) and a private chat for refusal checks.
            let (epochs_chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store
                .set_session_memory(epochs_chat, MemoryMode::Epochs)
                .await
                .unwrap();
            let (endless_chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store
                .set_session_memory(endless_chat, MemoryMode::Endless)
                .await
                .unwrap();

            // Simulate an in-flight turn on `chat` so we can prove `fork_stream_send` does not interrupt it.
            a.running.insert(chat);
            a.running_turn_seq.insert(chat, busy_seq);

            let mut rx = tap(&rt).await;
            let agents = Agents::spawn(a);
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.register(crate::AGENT_ACTOR).unwrap();

            let server = rpc_core::Server::new(rt);
            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let owner_peer_id = owner_peer.id();
            let mut owner_ext = jsonrpsee::Extensions::new();
            owner_ext.insert(owner_peer);

            let private_chat = agents
                .ask(CreateSession {
                    options: crate::CreateSessionOptions {
                        retention: Retention::Private,
                        view: Some("v1".into()),
                        ..Default::default()
                    },
                    peer: Some((owner_peer_id, CancellationToken::new())),
                })
                .await
                .unwrap()
                .session;

            // Call `fork_stream_send` on the busy Log-mode chat.
            let s1 = server
                .fork_stream_send(
                    &owner_ext,
                    chat,
                    "investigate build flake".into(),
                    None,
                )
                .await
                .expect("fork_stream_send on busy log chat must succeed");
            assert_ne!(s1, chat);

            let s1_row = store.session(s1).await.unwrap().expect("s1 row exists");
            assert_eq!(s1_row.kind, SessionKind::Stream);
            assert_eq!(s1_row.parent, Some(chat));
            assert_eq!(s1_row.stream_of, Some(chat));
            assert_eq!(s1_row.name.as_deref(), Some("s1"));

            // Verify parent's busy turn was NOT interrupted and has no queued steers.
            let (parent_still_running, parent_turn_seq, parent_queued) = agents
                .ask(With(move |a: &mut Agents| {
                    (
                        a.running.contains(&chat),
                        a.running_turn_seq.get(&chat).copied(),
                        a.last_stop.contains_key(&chat),
                    )
                }))
                .await
                .unwrap();
            assert!(
                parent_still_running,
                "parent running turn must not be interrupted"
            );
            assert_eq!(parent_turn_seq, Some(busy_seq));
            assert!(!parent_queued, "parent must not have stopped");
            assert!(
                agents.ask(ListQueued { session: chat }).await.unwrap().is_empty(),
                "fork_stream_send must not queue a steer on the parent"
            );

            // Wait for `s1`'s TurnStarted event and verify it carries the `<stream>` notice + prompt.
            let started = next_event(&mut rx, |e| {
                matches!(e, AgentEvent::TurnStarted { session, .. } if *session == s1)
            })
            .await;
            let AgentEvent::TurnStarted { text, .. } = started else {
                unreachable!()
            };
            assert!(
                text.starts_with("<stream>\nYou are parallel stream `s1` of this session"),
                "s1 opener must carry <stream> notice: {text}"
            );
            assert!(
                text.ends_with("investigate build flake"),
                "s1 opener must include user message: {text}"
            );

            // Second fork_stream_send auto-labels `s2` and lists `s1` as a live sibling.
            let s2 = server
                .fork_stream_send(&owner_ext, chat, "check metrics".into(), None)
                .await
                .expect("second fork_stream_send must succeed");
            let s2_row = store.session(s2).await.unwrap().expect("s2 row exists");
            assert_eq!(s2_row.name.as_deref(), Some("s2"));
            let s2_notice = agents
                .ask(crate::StreamNoticeQuery(s2))
                .await
                .unwrap()
                .expect("s2 notice");
            assert!(s2_notice.contains(&format!("s1 (session:{s1})")), "{s2_notice}");

            // Refusals match `fork_stream_before` / `ForkStream` verbatim.
            let err_epochs = server
                .fork_stream_send(&owner_ext, epochs_chat, "nope".into(), None)
                .await
                .unwrap_err();
            assert!(
                err_epochs.message().contains("desk streams require log memory mode"),
                "unexpected epochs refusal: {err_epochs:?}"
            );
            let err_endless = server
                .fork_stream_send(&owner_ext, endless_chat, "nope".into(), None)
                .await
                .unwrap_err();
            assert!(
                err_endless.message().contains("desk streams require log memory mode"),
                "unexpected endless refusal: {err_endless:?}"
            );
            let err_nested = server
                .fork_stream_send(&owner_ext, s1, "nope".into(), None)
                .await
                .unwrap_err();
            assert!(
                err_nested.message().contains("streams cannot fork"),
                "unexpected nested stream refusal: {err_nested:?}"
            );
            let err_private = server
                .fork_stream_send(&owner_ext, private_chat, "nope".into(), None)
                .await
                .unwrap_err();
            assert!(
                err_private
                    .message()
                    .contains("cannot fork stream from private session"),
                "unexpected private refusal: {err_private:?}"
            );
            let err_missing = server
                .fork_stream_send(&owner_ext, SessionId::new(), "nope".into(), None)
                .await
                .unwrap_err();
            assert!(
                err_missing.message().contains("no such session"),
                "unexpected missing session refusal: {err_missing:?}"
            );

            agents.kill();
        });
    }


    #[tokio::test]
    async fn archive_session_emits_metadata_changed() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        store.set_project(desk, Some("alpha")).await.unwrap();
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .expect("fork s1");

        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::SessionMetadataChanged { session, .. } if *session == s1),
        )
        .await;
        let AgentEvent::SessionMetadataChanged { session, project } = ev else {
            unreachable!()
        };
        assert_eq!(session, s1);
        assert_eq!(project.as_deref(), Some("alpha"));
        assert!(store.session(s1).await.unwrap().unwrap().archived);
    }


    #[tokio::test]
    async fn b9_restore_session_environments_fails_closed_on_missing_overlay_or_errors() {
        struct FailChangedOverlay;
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for FailChangedOverlay {
            async fn overlay(
                &self,
                _session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                Ok(None)
            }
            async fn session_changed(
                &self,
                _session: SessionId,
                _active: Vec<String>,
            ) -> anyhow::Result<()> {
                anyhow::bail!("guard init failed")
            }
        }

        struct FailOverlayFetch;
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for FailOverlayFetch {
            async fn overlay(
                &self,
                _session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                anyhow::bail!("materialize unreadable")
            }
            async fn session_changed(
                &self,
                _session: SessionId,
                _active: Vec<String>,
            ) -> anyhow::Result<()> {
                Ok(())
            }
        }

        let store = Store::open_memory().await.unwrap();

        // 1. Missing EnvOverlay runtime pauses session instead of running unguarded.
        let s1 = SessionId::new();
        store
            .create_session(s1, "s1", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s1, &["acme-prod".to_owned()])
            .await
            .unwrap();
        restore_session_environments_with(&store, s1, None, None, None).await;
        let paused1 = tools::registry::session_env_paused(s1)
            .expect("missing overlay must pause session (fail closed)");
        assert!(
            paused1.contains("environment runtime unavailable"),
            "{paused1}"
        );
        tools::registry::set_session_env_paused(s1, None);

        // 2. session_changed error pauses session.
        let s2 = SessionId::new();
        store
            .create_session(s2, "s2", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s2, &["acme-prod".to_owned()])
            .await
            .unwrap();
        let fail_changed = FailChangedOverlay;
        restore_session_environments_with(&store, s2, None, None, Some(&fail_changed)).await;
        let paused2 = tools::registry::session_env_paused(s2)
            .expect("session_changed error must pause session (fail closed)");
        assert!(paused2.contains("guard init failed"), "{paused2}");
        tools::registry::set_session_env_paused(s2, None);

        // 3. overlay() fetch error pauses session.
        let s3 = SessionId::new();
        store
            .create_session(s3, "s3", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s3, &["acme-prod".to_owned()])
            .await
            .unwrap();
        let fail_fetch = FailOverlayFetch;
        restore_session_environments_with(&store, s3, None, None, Some(&fail_fetch)).await;
        let paused3 = tools::registry::session_env_paused(s3)
            .expect("overlay fetch error must pause session (fail closed)");
        assert!(paused3.contains("materialize unreadable"), "{paused3}");
        tools::registry::set_session_env_paused(s3, None);

        // 4. CreateSession initial env application fails closed when persistence fails (non-existent session).
        let ghost = SessionId::new();
        let err = apply_initial_session_environments(
            &store,
            ghost,
            Some(&["acme-prod".to_owned()]),
            None,
            None,
        )
        .await
        .expect_err("persist failure on CreateSession must fail closed");
        assert!(err.contains("persist session environments"), "{err}");
        assert!(
            tools::registry::session_env_paused(ghost).is_some(),
            "failed CreateSession env setup must also pause session"
        );
        tools::registry::set_session_env_paused(ghost, None);
    }


    #[tokio::test]
    async fn r6_paused_session_refuses_acp_spawn_even_when_overlay_is_none() {
        let store = Store::open_memory().await.unwrap();
        let s = SessionId::new();
        store
            .create_session(s, "acp-paused", None, None, None)
            .await
            .unwrap();
        store
            .set_session_environments(s, &["acme-prod".to_owned()])
            .await
            .unwrap();

        // Simulate failed restore (no EnvOverlay runtime): marks session paused while
        // fetch_session_overlay returns Ok(None).
        restore_session_environments_with(&store, s, None, None, None).await;
        assert!(tools::registry::session_env_paused(s).is_some());

        let err = refuse_if_session_env_paused(s)
            .expect_err("paused session must refuse ACP child spawn");
        assert!(
            err.to_string().contains("session environment is paused"),
            "{err}"
        );

        tools::registry::set_session_env_paused(s, None);
        assert!(refuse_if_session_env_paused(s).is_ok());
    }


    #[tokio::test]
    async fn stream_session_keeps_its_own_environments_not_clamped_to_desk() {
        struct RecordingOverlay {
            active: parking_lot::Mutex<std::collections::HashMap<SessionId, Vec<String>>>,
        }
        #[async_trait::async_trait]
        impl tools::spawn_wrap::EnvOverlay for RecordingOverlay {
            async fn overlay(
                &self,
                session: SessionId,
            ) -> anyhow::Result<Option<tools::spawn_wrap::SessionOverlay>> {
                let names = self
                    .active
                    .lock()
                    .get(&session)
                    .cloned()
                    .unwrap_or_default();
                if names.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(tools::spawn_wrap::SessionOverlay {
                        env_names: names,
                        ..tools::spawn_wrap::SessionOverlay::default()
                    }))
                }
            }
            async fn session_changed(
                &self,
                session: SessionId,
                active: Vec<String>,
            ) -> anyhow::Result<()> {
                self.active.lock().insert(session, active);
                Ok(())
            }
        }
        let ov = Arc::new(RecordingOverlay {
            active: parking_lot::Mutex::new(std::collections::HashMap::new()),
        });
        let _overlay = crate::ENV_OVERLAY_TEST_LOCK.lock().await;
        tools::spawn_wrap::install_env_overlay(ov.clone());

        let (_scratch, mut a) = agents().await;
        let desk = SessionId::new();
        a.store
            .create_session(desk, "ops · desk", None, None, None)
            .await
            .unwrap();
        a.store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        // Desk s0 has only `env-a` active (e.g. user turned off `env-b` mid-session).
        a.store
            .set_session_environments(desk, &["env-a".to_owned()])
            .await
            .unwrap();

        // Fork parallel stream s1 and give it the agent's full `[env-a, env-b]`.
        let (stream_id, _) = a.store.fork_stream_before(desk, "s1", None).await.unwrap();
        a.store
            .set_session_environments(stream_id, &["env-a".to_owned(), "env-b".to_owned()])
            .await
            .unwrap();

        // Spawning s1's actor restores its environments — it must NOT be clamped to desk's `[env-a]`.
        a.session(Some(stream_id), None, None, (None, None))
            .await
            .unwrap();
        assert_eq!(
            a.store.session_environments(stream_id).await.unwrap(),
            vec!["env-a", "env-b"],
            "parallel desk stream must keep its own environments rather than clamping to stream 0"
        );
        assert_eq!(
            ov.active
                .lock()
                .get(&stream_id)
                .cloned()
                .unwrap_or_default(),
            vec!["env-a", "env-b"]
        );
        tools::spawn_wrap::clear_env_overlay();
    }


    /// 233 B2: `Agents::input` enforces the project archive guard so every turn
    /// entry point (`input`, `Broadcast`, `UseSkill`) refuses archived projects.
    #[tokio::test]
    async fn archived_project_blocks_input_use_skill_and_broadcast() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, mut a) = agents().await;
        let (sid, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_project(sid, Some("Frozen")).await.unwrap();
        tools::project_gate::set_archived_projects(["Frozen".to_owned()]);

        // Direct `Agents::input` rejects archived project.
        let err = a
            .input(
                sid,
                None,
                "hi".into(),
                Vec::new(),
                None,
                InputOrigin::External,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .unwrap_err();
        assert!(
            err.starts_with(tools::project_gate::PROJECT_ARCHIVED),
            "{err}"
        );

        // `Broadcast` marks the row Failed with `project_archived`.
        let receipt = a
            .broadcast(BroadcastRequest {
                targets: BroadcastTargets::Sessions { ids: vec![sid] },
                text: "ping".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                dry_run: false,
            })
            .await
            .unwrap();
        assert_eq!(receipt.rows.len(), 1);
        assert!(
            matches!(
                &receipt.rows[0].outcome,
                BroadcastOutcome::Failed { error }
                    if error.starts_with(tools::project_gate::PROJECT_ARCHIVED)
            ),
            "{:?}",
            receipt.rows[0].outcome
        );

        // `UseSkill` rejects archived project directly.
        let agents = Agents::spawn(a);
        let err = agents
            .ask(UseSkill {
                session: Some(sid),
                names: vec!["anything".into()],
                args: String::new(),
                files: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains(tools::project_gate::PROJECT_ARCHIVED),
            "{err}"
        );

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }


    /// 233 M6: forking a session whose root project is archived clears the fork's
    /// project so the fork is immediately usable; active projects stay intact.
    #[tokio::test]
    async fn fork_session_clears_archived_project_but_keeps_active() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, mut a) = agents().await;
        let (archived_src, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (active_src, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store
            .set_project(archived_src, Some("Frozen"))
            .await
            .unwrap();
        a.store
            .set_project(active_src, Some("Active"))
            .await
            .unwrap();
        a.store
            .append(archived_src, &genai::chat::ChatMessage::user("hello"))
            .await
            .unwrap();
        a.store
            .append(active_src, &genai::chat::ChatMessage::user("hello"))
            .await
            .unwrap();
        let store = a.store.clone();
        let agents = Agents::spawn(a);

        tools::project_gate::set_archived_projects(["Frozen".to_owned()]);

        let archived_fork = agents
            .ask(ForkSession {
                session: archived_src,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session(archived_fork).await.unwrap().unwrap().project,
            None,
            "fork of archived project session must clear project"
        );
        assert_eq!(
            store
                .session(archived_src)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("Frozen"),
            "source session retains its archived project"
        );

        let active_fork = agents
            .ask(ForkSession {
                session: active_src,
                through: None,
                reply: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store
                .session(active_fork)
                .await
                .unwrap()
                .unwrap()
                .project
                .as_deref(),
            Some("Active"),
            "fork of active project session keeps its project"
        );

        tools::project_gate::set_archived_projects(Vec::<String>::new());
    }


    /// Joint 232×233: `CreateSession` uses 233's single `new_item_defaults` /
    /// `resolve_environment_defaults` precedence (explicit > project default ∪ workspace default,
    /// `on` beats `available`, `available` unions), and `system: true` sessions (headless plugin
    /// sessions) are hidden from `list_sessions` / search and resolve environments by project only.
    #[tokio::test]
    async fn joint_create_session_precedence_and_hidden_system_session() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        store
            .create_project("Alpha", &crate::store::projects::ProjectPatch::default())
            .await
            .unwrap();
        store
            .create_workspace(
                "ws-joint",
                "Joint Space",
                &["Alpha".into()],
                None,
                None,
                None,
                100,
            )
            .await
            .unwrap();
        // Workspace defaults: ws-on=on, shared=available, ws-avail=available.
        store
            .set_workspace_environment("ws-joint", "ws-on", true, "on")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-joint", "shared", true, "available")
            .await
            .unwrap();
        store
            .set_workspace_environment("ws-joint", "ws-avail", true, "available")
            .await
            .unwrap();
        // Project defaults: proj-on=on, shared=on (beats workspace available), proj-avail=available.
        store
            .set_project_environment("Alpha", "proj-on", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Alpha", "shared", true, Some("on"))
            .await
            .unwrap();
        store
            .set_project_environment("Alpha", "proj-avail", true, Some("available"))
            .await
            .unwrap();

        // 1. Single resolver precedence: project on beats workspace available; available unions.
        let defaults = crate::workspaces::resolve_new_item_defaults(
            &store,
            Some("ws-joint"),
            Some("Alpha"),
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(defaults.project.as_deref(), Some("Alpha"));
        assert_eq!(defaults.environments, vec!["proj-on", "shared", "ws-on"]);
        assert_eq!(defaults.available, vec!["proj-avail", "ws-avail"]);

        // Explicit beats both project and workspace defaults; available still unions remaining.
        let explicit_defaults = crate::workspaces::resolve_new_item_defaults(
            &store,
            Some("ws-joint"),
            Some("Alpha"),
            None,
            Some(&["explicit-only".into()]),
        )
        .await
        .unwrap();
        assert_eq!(explicit_defaults.environments, vec!["explicit-only"]);
        assert_eq!(explicit_defaults.available, vec!["proj-avail", "ws-avail"]);

        let agents = Agents::spawn(a);

        // 2. Regular CreateSession in workspace + project resolves project ∪ workspace defaults.
        let normal = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(normal.session).await.unwrap(),
            vec!["proj-on", "shared", "ws-on"]
        );

        // 3. Explicit session environments beat both project and workspace defaults.
        let explicit = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    environments: Some(vec!["explicit-only".into()]),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.session_environments(explicit.session).await.unwrap(),
            vec!["explicit-only"]
        );

        // 4. Hidden system session (broker pattern) with project + workspace:
        //    - kind == System
        //    - hidden from list_sessions and search_titles
        //    - resolves environments by project ONLY (ignores workspace ws-on)
        let sys_proj = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: Some("Alpha".into()),
                    workspace: Some("ws-joint".into()),
                    system: true,
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let row = store.session(sys_proj.session).await.unwrap().unwrap();
        assert_eq!(row.kind, SessionKind::System);
        assert_eq!(
            store.session_environments(sys_proj.session).await.unwrap(),
            vec!["proj-on", "shared"],
            "system session must resolve environments by project only, ignoring workspace defaults"
        );
        assert_eq!(
            crate::env_hooks::session_created_lens(sys_proj.session),
            None,
            "system session must not record workspace lens provenance"
        );

        // 5. Hidden system session with no project (plugin broker default) resolves to Machine ([]).
        let sys_bare = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    project: None,
                    workspace: Some("ws-joint".into()),
                    system: true,
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        assert!(
            store
                .session_environments(sys_bare.session)
                .await
                .unwrap()
                .is_empty()
        );

        // System sessions must be hidden from list_sessions and search_titles (all lenses + Main).
        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(listed.iter().any(|s| s.id == normal.session));
        assert!(listed.iter().any(|s| s.id == explicit.session));
        assert!(
            !listed.iter().any(|s| s.id == sys_proj.session),
            "system session must be hidden from list_sessions"
        );
        assert!(
            !listed.iter().any(|s| s.id == sys_bare.session),
            "bare system session must be hidden from list_sessions"
        );
        let titles = store.search_titles().await.unwrap();
        assert!(!titles.iter().any(|t| t.0 == sys_proj.session));
        assert!(!titles.iter().any(|t| t.0 == sys_bare.session));
    }


    /// Regression (joint review #4): external-harness `CreateSession` must apply project and
    /// initial environments BEFORE spawning `AcpChild`, failing closed and cleaning up the DB row
    /// when environment activation pauses the session rather than leaking an unguarded child.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn external_harness_create_session_applies_envs_before_spawn_and_cleans_up_on_error() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        let _overlay = crate::ENV_OVERLAY_TEST_LOCK.lock().await;
        tools::spawn_wrap::clear_env_overlay();
        let (scratch, a) = agents().await;
        let store = a.store.clone();
        let acp_dir = scratch.path().join("acp");
        std::fs::create_dir_all(&acp_dir).unwrap();
        std::fs::write(
            acp_dir.join("agents.yaml"),
            "dummy-harness:\n  command: /usr/bin/true\n  plugin: false\n  mcp: false\n  skills: false\n",
        )
        .unwrap();

        let agents = Agents::spawn(a);
        // No `EnvOverlay` is installed in this unit test, so activating explicit environment
        // `"prod"` pauses the session during `inherit_approvals` -> `refuse_if_session_env_paused`
        // MUST reject before spawning `AcpChild` and clean up the created row.
        let err = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("dummy-harness".into()),
                    environments: Some(vec!["prod".into()]),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .expect_err("external-harness CreateSession must fail closed when env pauses session");
        assert!(
            err.to_string().contains("session environment is paused"),
            "unexpected error: {err}"
        );
        let listed = agents.ask(ListSessions).await.unwrap();
        assert!(
            listed.is_empty(),
            "failed external-harness CreateSession must not leak a DB row or live child: {listed:?}"
        );
        assert!(
            store.list_sessions().await.unwrap().is_empty(),
            "store must have no leaked session row after failed external-harness CreateSession"
        );
    }


    /// Regression (joint review #5): private sessions inherit project/workspace default
    /// environments, persist/update them via `StoreFor(session)` instead of `DurableStore`,
    /// and release env state via `notify_session_ended` on `close_private`.
    #[tokio::test]
    async fn private_session_initial_environments_store_for_and_cleanup() {
        let _g = crate::workspace_focus::ARCHIVE_TEST_LOCK.lock().await;
        tools::project_gate::set_archived_projects(Vec::<String>::new());

        let (_scratch, a) = agents().await;
        let durable = a.store.clone();
        durable
            .create_project("Alpha", &crate::store::projects::ProjectPatch::default())
            .await
            .unwrap();
        durable
            .set_project_environment("Alpha", "proj-on", true, Some("on"))
            .await
            .unwrap();
        durable
            .create_workspace(
                "ws-priv",
                "Private Space",
                &["Alpha".into()],
                None,
                None,
                None,
                1000,
            )
            .await
            .unwrap();
        durable
            .set_workspace_environment("ws-priv", "ws-on", true, "on")
            .await
            .unwrap();

        let agents = Agents::spawn(a);
        let peer_closed = CancellationToken::new();
        let opened = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    retention: Retention::Private,
                    view: Some("view-1".into()),
                    project: Some("Alpha".into()),
                    workspace: Some("ws-priv".into()),
                    ..Default::default()
                },
                peer: Some((42, peer_closed.clone())),
            })
            .await
            .unwrap();
        assert_eq!(opened.retention, Retention::Private);

        // `StoreFor` returns the private session's store containing the resolved defaults,
        // while the durable store does not contain the private session row.
        let priv_store = agents.ask(crate::StoreFor(opened.session)).await.unwrap();
        assert_eq!(
            priv_store
                .session_environments(opened.session)
                .await
                .unwrap(),
            vec!["proj-on", "ws-on"]
        );
        assert!(
            durable.session(opened.session).await.unwrap().is_none(),
            "private session must not be written to durable store"
        );
        // Updating environments on the private store succeeds (no `session not found`).
        priv_store
            .set_session_environments(opened.session, &["proj-on".into()])
            .await
            .unwrap();
        assert_eq!(
            priv_store
                .session_environments(opened.session)
                .await
                .unwrap(),
            vec!["proj-on"]
        );
        assert_eq!(
            crate::env_hooks::session_created_lens(opened.session).as_deref(),
            Some("ws-priv")
        );

        // Leaving/closing the private tree triggers `notify_session_ended`, clearing lens & pause.
        let _ = agents
            .ask(LeaveSession {
                session: opened.session,
                lease_secret: opened.lease_secret,
                peer: 42,
            })
            .await
            .unwrap();
        assert_eq!(crate::env_hooks::session_created_lens(opened.session), None);
        assert_eq!(tools::registry::session_env_paused(opened.session), None);
    }

    /// Design 248 §6.2: `SpawnChild` stores explicit `role` (capped to 3 words) or a
    /// deterministic generated fallback, plus the first sentence of the brief as `mission`.
    #[tokio::test]
    async fn spawn_child_persists_explicit_role_and_generated_fallback() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let parent = agents.ask(NewSession::default()).await.unwrap();

        // Explicit role: normalized to ≤ 3 words, mission captured from first sentence.
        let (_, explicit_id, _) = agents
            .ask(SpawnChild {
                role: Some("  Build fixer extra words  ".into()),
                ..spawn(
                    parent,
                    "w-explicit",
                    "Get the vault workspace building after the schema split. Do not change public APIs.",
                )
            })
            .await
            .unwrap();
        let explicit = store.session_identity(explicit_id).await.unwrap().unwrap();
        assert_eq!(explicit.role.as_deref(), Some("Build fixer extra"));
        assert_eq!(
            explicit.mission.as_deref(),
            Some("Get the vault workspace building after the schema split.")
        );

        // Omitted role: deterministic fallback derived from the brief, never empty.
        let (_, fallback_id, _) = agents
            .ask(SpawnChild {
                role: None,
                ..spawn(
                    parent,
                    "w-fallback",
                    "Please write the v2 export migration. Keep v1 backwards compatible.",
                )
            })
            .await
            .unwrap();
        let fallback = store.session_identity(fallback_id).await.unwrap().unwrap();
        assert_eq!(fallback.role.as_deref(), Some("Write the v2"));
        assert_eq!(
            fallback.mission.as_deref(),
            Some("Please write the v2 export migration.")
        );
    }
