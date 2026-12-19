use super::*;


    #[tokio::test]
    async fn reparent_child_redirects_parent_and_guards_old_parent() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                role: None,
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();

        // Wrong old_parent guard is a no-op returning Ok(false).
        let wrong = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(desk),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(!wrong);

        // Matching old_parent reparents child to s2 across store, live map, and communication policy.
        let moved = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        let resolved = agents
            .ask(Resolve {
                from: child,
                to: vec!["parent".into()],
            })
            .await
            .unwrap();
        assert_eq!(resolved, vec![Ok(format!("session:{s2}"))]);

        let store = agents.ask(DurableStore).await.unwrap();
        assert_eq!(
            store.session(child).await.unwrap().unwrap().parent,
            Some(s2)
        );
        let s2_kids = agents.ask(ListAgents { session: s2 }).await.unwrap();
        assert!(s2_kids.iter().any(|k| k.id == child));
        let s1_kids = agents.ask(ListAgents { session: s1 }).await.unwrap();
        assert!(!s1_kids.iter().any(|k| k.id == child));

        agents.kill();
    }


    /// B2 (and M5): when a child of an archived parallel stream `s1` finishes,
    /// its result is parked instead of consumed and dropped; when resume
    /// checkout reparents `child` from `s1` to `s2`, the full result arrives at
    /// `s2` as input exactly once (and `s1` is never resurrected).
    #[tokio::test]
    async fn archived_stream_child_result_reaches_resumed_parent_on_reparent() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                role: None,
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();

        // Archive `s1` before triggering a child turn whose result lands while `s1` is archived.
        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();
        assert!(
            store.session(s1).await.unwrap().unwrap().archived,
            "s1 must be archived"
        );

        // Deliver a child turn result while `s1` is archived.
        let report_body = "B2 full continuing child report payload with details";
        let ct = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        // Synchronize behind `TurnFinished` on the Agents mailbox.
        let _ = agents.ask(ListActivity).await.unwrap();

        // `s1` must not have received a peer turn for `report_body`.
        let mut s1_resurrected = false;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted { session, text, .. }
            | AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s1
                && text.contains(report_body)
            {
                s1_resurrected = true;
            }
        }
        assert!(
            !s1_resurrected,
            "archived stream s1 must not be resurrected by continuing child result"
        );

        // Resume checkout transfers `child` from `s1` to `s2`.
        let moved = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        // `report_body` must arrive at `s2` as input.
        let delivered_to_s2 = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx.recv().await {
                match ev {
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s2 && text.contains(report_body) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            delivered_to_s2,
            "parked child result from archived s1 must arrive at resumed holder s2 as input"
        );

        // Calling ReparentChild again must not deliver a duplicate.
        let _ = agents
            .ask(ReparentChild {
                child,
                old_parent: Some(s2),
                new_parent: s2,
            })
            .await;
        let _ = agents.ask(ListActivity).await.unwrap();
        let mut extra_deliveries = 0usize;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s2
                && text.contains(report_body)
            {
                extra_deliveries += 1;
            }
        }
        assert_eq!(
            extra_deliveries, 0,
            "child result must arrive at s2 exactly once"
        );

        agents.kill();
    }


    /// N3 (unclaimed fallback): when no task claims a child of an archived
    /// stream, `DeliverParkedChildResult` flushes its durably parked result
    /// once to the stream's owner desk (`desk`), NEVER reopening archived `s1`.
    #[test]
    fn archived_stream_unclaimed_child_result_delivers_on_flush() {
        crate::with_test_registry(archived_stream_unclaimed_child_result_delivers_on_flush_body());
    }

    async fn archived_stream_unclaimed_child_result_delivers_on_flush_body() {
        let (_scratch, mut a) = agents_with(true).await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        store.set_desk(desk, Some("ops")).await.unwrap();
        store
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                role: None,
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        agents
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let report_body = "unclaimed child report for archived stream";
        let ct = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let _ = agents.ask(ListActivity).await.unwrap();
        assert_eq!(
            store.parked_exchanges().await.unwrap().len(),
            1,
            "child result must be durably parked before flush"
        );
        while rx.try_recv().is_ok() {}

        // Flush because no task claimed `child`: must wake `desk`, never archived `s1`.
        agents
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();

        let mut delivered_to_desk = false;
        let mut s1_reopened = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. },
                )) if text.contains(report_body) => {
                    if session == desk {
                        delivered_to_desk = true;
                        break;
                    }
                    if session == s1 {
                        s1_reopened = true;
                    }
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        assert!(
            !s1_reopened,
            "DeliverParkedChildResult must never reopen archived stream s1"
        );
        assert!(
            delivered_to_desk,
            "unclaimed child result on archived stream must flush to owner desk"
        );
        assert!(
            store.parked_exchanges().await.unwrap().is_empty(),
            "parked row must be claimed on flush"
        );

        // Calling DeliverParkedChildResult again must not deliver a duplicate or wake s1.
        agents
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents.ask(ListActivity).await.unwrap();
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::TurnStarted {
                session, ref text, ..
            }
            | AgentEvent::MessageDelivered {
                session, ref text, ..
            } = ev
                && text.contains(report_body)
            {
                assert_ne!(session, s1, "archived stream s1 must never receive a turn");
                if matches!(ev, AgentEvent::MessageDelivered { .. }) {
                    panic!("duplicate delivery on second DeliverParkedChildResult");
                }
            }
        }

        agents.kill();
    }


    /// N1 (restart durability): a parked child result for an archived parallel
    /// stream is stored durably in `peer_exchanges` (`parked = 1`), survives
    /// engine restart + `fail_interrupted` + `deliver_spared_results` without
    /// waking archived `s1`, and is delivered exactly once to `s2` when a new
    /// `Agents` on the same store handles `ReparentChild`.
    #[test]
    fn archived_stream_parked_child_result_survives_restart_and_delivers_on_reparent() {
        crate::with_test_registry(archived_stream_parked_child_result_survives_restart_and_delivers_on_reparent_body());
    }

    async fn archived_stream_parked_child_result_survives_restart_and_delivers_on_reparent_body() {
        let scratch = crate::test_dir("agents");
        let dir = scratch.path().to_path_buf();
        let report_body = "N1 durable parked report payload surviving engine restart";
        // Simulate engine restart: the first life's runtime — its `Agents` and
        // every session actor — is gone before a fresh `Agents` opens the store.
        let (s1, s2, child) = crate::first_life(archived_stream_parked_first_life(
            dir.clone(),
            report_body,
        ));

        let mut a2 = agents_on(dir, None, true).await;
        let store2 = a2.store.clone();
        let mut rx2 = tap(&a2.rt).await;
        // Run restart accounting and boot spared-result pass on the fresh Agents.
        store2
            .fail_interrupted("interrupted_by_restart")
            .await
            .unwrap();
        a2.deliver_spared_results(&[]).await;
        assert_eq!(
            store2.parked_exchanges().await.unwrap().len(),
            1,
            "parked row must survive fail_interrupted and deliver_spared_results on boot"
        );
        while let Ok(ev) = rx2.try_recv() {
            if let AgentEvent::TurnStarted { session, text, .. }
            | AgentEvent::MessageDelivered { session, text, .. } = ev
                && session == s1
                && text.contains(report_body)
            {
                panic!("boot must not deliver parked result to archived stream s1");
            }
        }

        let agents2 = Agents::spawn(a2);
        let moved = agents2
            .ask(ReparentChild {
                child,
                old_parent: Some(s1),
                new_parent: s2,
            })
            .await
            .unwrap();
        assert!(moved);

        let delivered_to_s2 = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(ev) = rx2.recv().await {
                match ev {
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s2 && text.contains(report_body) =>
                    {
                        return true;
                    }
                    AgentEvent::TurnStarted { session, text, .. }
                    | AgentEvent::MessageDelivered { session, text, .. }
                        if session == s1 && text.contains(report_body) =>
                    {
                        panic!("archived stream s1 must never receive parked result");
                    }
                    _ => {}
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(
            delivered_to_s2,
            "parked child result must survive restart and arrive at resumed holder s2"
        );
        assert!(
            store2.parked_exchanges().await.unwrap().is_empty(),
            "parked row must be cleared once delivered to s2"
        );

        // Repeat reparent and fallback flush must deliver nothing extra.
        let _ = agents2
            .ask(ReparentChild {
                child,
                old_parent: Some(s2),
                new_parent: s2,
            })
            .await;
        agents2
            .ask(DeliverParkedChildResult {
                child,
                owner_desk: None,
            })
            .await
            .unwrap();
        let _ = agents2.ask(ListActivity).await.unwrap();
        while let Ok(ev) = rx2.try_recv() {
            if let AgentEvent::MessageDelivered { session, text, .. } = ev
                && text.contains(report_body)
            {
                panic!("parked child result delivered more than once after restart (to {session})");
            }
        }

        agents2.kill();
    }

    /// The engine life before the restart: parks `child`'s result for archived
    /// `s1` and returns `(s1, s2, child)`; its runtime dies on return.
    async fn archived_stream_parked_first_life(
        dir: PathBuf,
        report_body: &'static str,
    ) -> (SessionId, SessionId, SessionId) {
        let mut a1 = agents_on(dir, None, true).await;
        let store1 = a1.store.clone();
        let (desk, _) = a1.session(None, None, None, (None, None)).await.unwrap();
        store1.set_desk(desk, Some("ops")).await.unwrap();
        store1
            .set_session_memory(desk, MemoryMode::Log)
            .await
            .unwrap();
        let agents1 = Agents::spawn(a1);
        agents1
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();
        let s1 = agents1
            .ask(ForkStream {
                desk,
                label: "s1".into(),
            })
            .await
            .unwrap();
        let s2 = agents1
            .ask(ForkStream {
                desk,
                label: "s2".into(),
            })
            .await
            .unwrap();
        let (_, child, _) = agents1
            .ask(SpawnChild {
                parent: s1,
                name: Some("worker".into()),
                role: None,
                task: "run".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            })
            .await
            .unwrap();
        agents1
            .ask(ArchiveSession {
                session: s1,
                archived: true,
            })
            .await
            .unwrap();

        let ct = TurnId::new();
        agents1
            .ask(PeerTurnFinished {
                session: child,
                turn: ct,
                scope: None,
                text: report_body.into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents1
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let _ = agents1.ask(ListActivity).await.unwrap();

        // Probe A4: durable `peer_exchanges` row exists after park.
        let parked_before = store1.parked_exchanges().await.unwrap();
        assert_eq!(
            parked_before.len(),
            1,
            "parked child result must be durably recorded in peer_exchanges"
        );
        assert_eq!(parked_before[0].text, report_body);
        // The first engine's writers are gone before the second opens the file:
        // in-flight writes finish, later ones fail, then `first_life` drops the
        // runtime (an old store's in-process `session_log` seq would collide
        // with the second store's: UNIQUE seq).
        store1.close().await;
        (s1, s2, child)
    }
