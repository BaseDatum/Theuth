use super::*;


    /// Ownership and private-tree resolution for `stop_subagent`:
    /// rejects unknown IDs, siblings, parents, and unrelated roots with an
    /// opaque error; accepts direct children by name or `session:<uuid>`,
    /// including children inside a private tree (`store_for`).
    #[tokio::test]
    async fn stop_subagent_ownership_and_private_tree() {
        let (_scratch, a) = agents_with(true).await;
        let agents = Agents::spawn(a);
        let root_a = new_root(&agents).await;
        let root_b = new_root(&agents).await;

        let (_, c1, _) = agents.ask(spawn(root_a, "worker1", "t1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn(root_a, "worker2", "t2")).await.unwrap();
        let (_, other, _) = agents.ask(spawn(root_b, "other", "t3")).await.unwrap();

        let stop = |caller, to: String| {
            agents.ask(StopChild {
                caller,
                to,
                force: false,
                kill_jobs: false,
            })
        };

        // Fail closed on unknown, sibling, parent, and unrelated root/child.
        assert_eq!(
            refused(stop(root_a, "nobody".into()).await),
            "nobody is not one of your children"
        );
        assert_eq!(
            refused(stop(c1, "worker2".into()).await),
            "worker2 is not one of your children"
        );
        assert_eq!(
            refused(stop(c1, format!("session:{root_a}")).await),
            format!("session:{root_a} is not one of your children")
        );
        assert_eq!(
            refused(stop(root_a, format!("session:{other}")).await),
            format!("session:{other} is not one of your children")
        );
        assert_eq!(
            refused(stop(root_a, format!("session:{root_b}")).await),
            format!("session:{root_b} is not one of your children")
        );

        // Direct child resolves by name and by canonical session:<uuid>.
        let r1 = stop(root_a, "worker1".into()).await.unwrap();
        assert_eq!(r1.child, format!("session:{c1}"));
        assert_eq!(r1.name.as_deref(), Some("worker1"));
        let r2 = stop(root_a, format!("session:{c2}")).await.unwrap();
        assert_eq!(r2.child, format!("session:{c2}"));
        assert_eq!(r2.name.as_deref(), Some("worker2"));

        // Private tree: resolved through `store_for(caller)`, not durable store.
        let priv_open = open_private(&agents, 42, CancellationToken::new()).await;
        let priv_child = SessionId::new();
        let priv_store = agents
            .ask(With(move |a: &mut Agents| {
                a.store_for(priv_open.root).clone()
            }))
            .await
            .unwrap();
        priv_store
            .create_session(
                priv_child,
                "m",
                Some(priv_open.root),
                Some("priv-kid"),
                None,
            )
            .await
            .unwrap();
        let rp = stop(priv_open.root, "priv-kid".into()).await.unwrap();
        assert_eq!(rp.child, format!("session:{priv_child}"));
        assert_eq!(rp.name.as_deref(), Some("priv-kid"));
        assert_eq!(rp.status, StopChildStatus::AlreadyIdle);
        let rp_id = stop(priv_open.root, format!("session:{priv_child}"))
            .await
            .unwrap();
        assert_eq!(rp_id.child, format!("session:{priv_child}"));
    }


    /// Stopping a queued spawn drops it cleanly (`queued_dropped`) without
    /// injecting a redundant wake into the parent; stopping an already-idle
    /// child is idempotent (`already_idle`) and never leaks `stopped_by_parent`.
    #[tokio::test]
    async fn stop_subagent_queued_dropped_and_already_idle() {
        let (_scratch, a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;

        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some(), "y should wait behind x's single permit");

        let r_queued = agents
            .ask(StopChild {
                caller: p,
                to: "y".into(),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(r_queued.status, StopChildStatus::QueuedDropped);
        assert_eq!(r_queued.child, format!("session:{y}"));
        assert_eq!(r_queued.name.as_deref(), Some("y"));
        assert_eq!(r_queued.descendants_stopped, 0);
        assert!(r_queued.jobs_killed);

        let (still_queued, leaked) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued.contains_key(&y), a.stopped_by_parent.contains(&y))
            }))
            .await
            .unwrap();
        assert!(!still_queued);
        assert!(
            !leaked,
            "dropped queued spawn must not linger in stopped_by_parent"
        );

        // Let x finish normally so it becomes idle, then stop it.
        agents.tell(finished(x)).await.unwrap();
        // Wait for x's underlying Session actor to finish winding down its
        // async turn so `stop_child` deterministically observes it as idle.
        let mut x_idle = false;
        for _ in 0..200 {
            let (tracked, actor) = agents
                .ask(With(move |a: &mut Agents| {
                    (
                        a.running.contains(&x) || a.child_turns.contains_key(&x),
                        a.live(x).cloned(),
                    )
                }))
                .await
                .unwrap();
            let actor_running = match actor {
                Some(actor) => actor.is_running().await,
                None => false,
            };
            if !tracked && !actor_running {
                x_idle = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(x_idle, "x did not become idle within 2s");
        let r_idle = agents
            .ask(StopChild {
                caller: p,
                to: "x".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_idle.status, StopChildStatus::AlreadyIdle);
        assert!(!r_idle.jobs_killed);

        let leaked_x = agents
            .ask(With(move |a: &mut Agents| a.stopped_by_parent.contains(&x)))
            .await
            .unwrap();
        assert!(
            !leaked_x,
            "already-idle child must not be left in stopped_by_parent"
        );
    }


    /// Stopping a running native child cancels it, cascades to its grandchild,
    /// drains queued follow-up input, suppresses the redundant
    /// `<subagent_result stop="cancelled">` echo back to the parent, and clears
    /// any registered `wait_peer`.
    #[tokio::test]
    async fn stop_subagent_running_native_suppresses_echo_drains_queue_and_cascades() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 2;
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;

        let (_, x, _) = agents.ask(spawn(p, "x", "work")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "work");

        // Spawn a queued grandchild under x and queue a follow-up input onto x.
        let (_, g, g_queued) = agents.ask(spawn(x, "g", "grandwork")).await.unwrap();
        assert!(
            g_queued.is_some(),
            "grandchild waits on tree's single permit"
        );

        agents
            .ask(Deliver {
                from: p,
                to: "x".into(),
                text: "follow-up that must be drained".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();

        // Register a wait_peer from p on x (while x is running).
        agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(x);
            }))
            .await
            .unwrap();
        agents
            .ask(crate::activity::WaitPeer {
                session: p,
                call_id: "wp-1".into(),
                to: "x".into(),
                until: vec![crate::activity::PeerStateWord::Idle],
                timeout_secs: None,
            })
            .await
            .unwrap();

        let receipt = agents
            .ask(StopChild {
                caller: p,
                to: "x".into(),
                force: false,
                kill_jobs: true,
            })
            .await
            .unwrap();
        assert_eq!(receipt.status, StopChildStatus::Stopped);
        assert_eq!(receipt.descendants_stopped, 1);
        assert!(receipt.jobs_killed);

        // Grandchild queued spawn dropped, wait_peer cleared, x tracked in stopped_by_parent.
        let (g_queued_now, has_wait, x_marked) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.queued.contains_key(&g),
                    a.activity.waits.contains_key(&(p, x)),
                    a.stopped_by_parent.contains(&x),
                )
            }))
            .await
            .unwrap();
        assert!(!g_queued_now, "grandchild should have been dropped");
        assert!(
            !has_wait,
            "parent's wait_peer on stopped child should be cleared"
        );
        assert!(x_marked, "active child must be marked in stopped_by_parent");

        // Queued follow-up on x is drained (0 queued inputs on x's actor).
        let x_queued = agents.ask(ListQueued { session: x }).await.unwrap();
        assert!(
            x_queued.is_empty(),
            "queued follow-up input on x must be drained: {x_queued:?}"
        );

        // Simulate x's cancelled TurnFinished reaching hand_off: no result
        // exchange is created for the parent, and stopped_by_parent is cleared.
        let turn_id = TurnId::new();
        let before_pending = store.pending_exchanges(p, 10).await.unwrap().len();
        let before_consumed = store.consumed_exchanges(p).await.unwrap().len();
        agents
            .ask(With(move |a: &mut Agents| {
                a.turn_text
                    .insert((x, turn_id), "partial cancelled output".into());
            }))
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: x,
                turn: turn_id,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        // Sync mailbox: wait until Agents processes TurnFinished.
        let still_marked = agents
            .ask(With(move |a: &mut Agents| a.stopped_by_parent.contains(&x)))
            .await
            .unwrap();
        assert!(
            !still_marked,
            "stopped_by_parent entry must be removed when TurnFinished arrives"
        );
        assert_eq!(
            store.pending_exchanges(p, 10).await.unwrap().len(),
            before_pending,
            "cancelled child stopped by parent must not queue <subagent_result>"
        );
        assert_eq!(
            store.consumed_exchanges(p).await.unwrap().len(),
            before_consumed,
            "cancelled child stopped by parent must not deliver <subagent_result>"
        );
    }


    /// `kill_jobs: false` preserves a child's reminders/jobs; `kill_jobs: true`
    /// cancels reminders and kills jobs for the stopped subtree.
    #[test]
    fn stop_subagent_kill_jobs_flag() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let jobs = jobs_on(&a.rt);
            let parent = a
                .new_root(None, PeerScope::Owner, None, None)
                .await
                .unwrap();
            let child = SessionId::new();
            a.store
                .create_session(child, "m", Some(parent), Some("worker"), None)
                .await
                .unwrap();
            let far = Utc::now().timestamp() + 600;
            a.store
                .insert_reminder(&crate::store::ReminderRow {
                    id: "rem-stop".into(),
                    session: child,
                    message: "ping".into(),
                    set_at: far - 600,
                    fires_at: far,
                    seconds: 600,
                })
                .await
                .unwrap();
            a.rearm_reminders_for(Some(child)).await;
            for _ in 0..50 {
                if !armed_of(&jobs, child).await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(armed_of(&jobs, child).await.len(), 1);

            let agents = Agents::spawn(a);
            let r_keep = agents
                .ask(StopChild {
                    caller: parent,
                    to: "worker".into(),
                    force: false,
                    kill_jobs: false,
                })
                .await
                .unwrap();
            assert!(!r_keep.jobs_killed);
            assert_eq!(
                armed_of(&jobs, child).await.len(),
                1,
                "kill_jobs: false must preserve child reminders"
            );

            let r_kill = agents
                .ask(StopChild {
                    caller: parent,
                    to: "worker".into(),
                    force: false,
                    kill_jobs: true,
                })
                .await
                .unwrap();
            assert!(r_kill.jobs_killed);
            for _ in 0..50 {
                if armed_of(&jobs, child).await.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                armed_of(&jobs, child).await.is_empty(),
                "kill_jobs: true must cancel child reminders"
            );
        });
    }


    /// `force: true` immediately shuts down a local `AcpChild` (even when idle/warm);
    /// a running remote `AcpChild` returns `stop_requested_remote`; a watch-only
    /// observed child with `can_cancel == false` returns `observed_unsupported`.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn stop_subagent_force_acp_remote_and_observed_unsupported() {
        let (_scratch, a) = agents_with(true).await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // 1. Local AcpChild (warm/idle): `force: true` sends Shutdown immediately.
        let local_id = SessionId::new();
        store
            .create_session(local_id, "omp", Some(p), Some("local-acp"), None)
            .await
            .unwrap();
        let entries: std::collections::BTreeMap<String, acp::Entry> =
            serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap();
        let local_actor = AcpChild::spawn(AcpChild::new(
            local_id,
            "omp".into(),
            acp::Transport::Process(entries["omp"].config()),
            dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            store.clone(),
            rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        let local_ref = local_actor.clone();
        agents
            .ask(With(move |a: &mut Agents| {
                a.sessions.insert(
                    local_id,
                    Live {
                        actor: LiveActor::Acp(local_ref),
                        parent: Some((p, "local-acp".into())),
                        kind: SessionKind::Chat,
                        direct_owner_turn: None,
                    },
                );
            }))
            .await
            .unwrap();
        let r_force = agents
            .ask(StopChild {
                caller: p,
                to: "local-acp".into(),
                force: true,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_force.status, StopChildStatus::Stopped);
        assert!(r_force.force);
        tokio::time::timeout(Duration::from_secs(5), local_actor.wait_for_shutdown())
            .await
            .expect("force: true should shut down local AcpChild immediately");

        // 2. Remote AcpChild (running): returns `stop_requested_remote` and sends session/cancel.
        let (_, remote_id, _) = agents.ask(spawn_on(p, "box", "rem", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (_prompt_id, _) = fake.prompt().await;
        let r_remote = agents
            .ask(StopChild {
                caller: p,
                to: "rem".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_remote.status, StopChildStatus::StopRequestedRemote);
        let cancel_msg = fake.next().await;
        assert_eq!(cancel_msg["method"], "session/cancel", "{cancel_msg}");

        // 3. Watch-only observed child with `can_cancel == false`: `observed_unsupported`.
        let remote_actor = agents
            .ask(With(move |a: &mut Agents| {
                match &a.sessions[&remote_id].actor {
                    LiveActor::Acp(a) => a.clone(),
                    LiveActor::Native(_) => unreachable!(),
                }
            }))
            .await
            .unwrap();
        let mut ann = acp::ChildAnnounce::new(acp::ChildSource::Rfd, "sess_obs_nocancel");
        ann.title = Some("Watcher".into());
        ann.can_cancel = Some(false);
        ann.state = Some(acp::ChildState::Running);
        remote_actor.tell(acp::Update::Subagent(ann)).await.unwrap();
        let ev = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { parent, .. } if *parent == remote_id),
        )
        .await;
        let AgentEvent::ObservedChildChanged { child: obs_id, .. } = ev else {
            unreachable!()
        };
        let r_obs = agents
            .ask(StopChild {
                caller: remote_id,
                to: format!("session:{obs_id}"),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        assert_eq!(r_obs.status, StopChildStatus::ObservedUnsupported);
        assert!(!r_obs.jobs_killed);
    }


    /// Part 1(a): ending a parent (archive or unload) reaps its IDLE children
    /// (and their idle descendants) while sparing busy children (running turn,
    /// pending approval, or live wait). Documented policy: busy children are
    /// left alone even when they later go idle.
    #[tokio::test]
    async fn ended_parent_reaps_idle_children_and_spares_busy_child() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_depth = 3;
        let rt = a.rt.clone();
        let (agents, parent) = rooted(a).await;

        // Create an idle child with an idle grandchild, plus three busy children
        // (running turn, pending approval, live wait).
        let (idle_child, idle_gc, busy_child, approval_child, waiting_child) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );

        // Enable communication so we can obtain a real `Generation` for the live wait.
        agents
            .ask(SetCommunication {
                session: None,
                enabled: true,
            })
            .await
            .unwrap();

        // Populate live sessions directly on the isolated supervisor so their
        // initial state is deterministic (no provider calls needed).
        for (id, p, name) in [
            (idle_child, parent, "idle-child"),
            (idle_gc, idle_child, "idle-gc"),
            (busy_child, parent, "busy-child"),
            (approval_child, parent, "approval-child"),
            (waiting_child, parent, "waiting-child"),
        ] {
            let store = agents
                .ask(With(move |a: &mut Agents| a.store.clone()))
                .await
                .unwrap();
            store
                .create_session(id, "m", Some(p), Some(name), None)
                .await
                .unwrap();
        }
        // Load all 5 children as live actors in `self.sessions` first.
        for id in [
            idle_child,
            idle_gc,
            busy_child,
            approval_child,
            waiting_child,
        ] {
            agents
                .ask(PinTitle {
                    session: id,
                    pinned: false,
                })
                .await
                .unwrap();
        }
        // Mark the three busy states (running turn, pending approval, live wait).
        let (idle_epoch_before, busy_epoch_before) = agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(busy_child);
                a.approvals.insert(
                    approval_child,
                    (ApprovalId(Uuid::new_v4()), "shell".into(), 0),
                );
                let wait_id = Uuid::new_v4();
                let (tx, _rx) = oneshot::channel();
                {
                    let mut policy = a.communication.0.write();
                    let _ = policy.record_root(parent, PeerScope::Owner);
                    let _ = policy.record_child(waiting_child, parent);
                }
                let generation = a
                    .communication
                    .0
                    .write()
                    .route(waiting_child, parent)
                    .unwrap();
                a.waits.insert(
                    wait_id,
                    Wait {
                        session: waiting_child,
                        to: format!("session:{parent}"),
                        tx,
                        generation,
                        since_ms: Utc::now().timestamp_millis().max(0) as u64,
                    },
                );
                (a.ledger.epoch(idle_child), a.ledger.epoch(busy_child))
            }))
            .await
            .unwrap();
        let all_loaded = agents
            .ask(With(move |a: &mut Agents| {
                [
                    idle_child,
                    idle_gc,
                    busy_child,
                    approval_child,
                    waiting_child,
                ]
                .into_iter()
                .all(|id| a.sessions.contains_key(&id))
            }))
            .await
            .unwrap();
        assert!(
            all_loaded,
            "all 5 children must start loaded in self.sessions"
        );

        // End the parent via ArchiveSession { archived: true }.
        agents
            .ask(ArchiveSession {
                session: parent,
                archived: true,
            })
            .await
            .unwrap();

        let (
            idle_loaded,
            idle_gc_loaded,
            busy_loaded,
            approval_loaded,
            waiting_loaded,
            idle_epoch_after,
            busy_epoch_after,
        ) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&idle_child),
                    a.sessions.contains_key(&idle_gc),
                    a.sessions.contains_key(&busy_child),
                    a.sessions.contains_key(&approval_child),
                    a.sessions.contains_key(&waiting_child),
                    a.ledger.epoch(idle_child),
                    a.ledger.epoch(busy_child),
                )
            }))
            .await
            .unwrap();
        assert!(
            !idle_loaded && !idle_gc_loaded,
            "ended parent must reap idle child and its idle grandchild"
        );
        assert!(
            idle_epoch_after > idle_epoch_before,
            "reaping must stop the idle child via stop_child semantics (bumping ledger)"
        );
        assert!(
            busy_loaded,
            "busy child with running turn must NOT be reaped"
        );
        assert_eq!(
            busy_epoch_after, busy_epoch_before,
            "busy child's ledger must be untouched"
        );
        assert!(
            approval_loaded,
            "child with pending approval must NOT be reaped"
        );
        assert!(waiting_loaded, "child with live wait must NOT be reaped");

        // Documented busy-child policy: when `busy_child` later finishes its turn
        // and goes idle, it is left alone (not auto-reaped).
        let bt = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: busy_child,
                turn: bt,
                scope: None,
                text: "finished later".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: busy_child,
                turn: bt,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        let busy_still_loaded = agents
            .ask(With(move |a: &mut Agents| {
                a.sessions.contains_key(&busy_child)
            }))
            .await
            .unwrap();
        assert!(
            busy_still_loaded,
            "busy child left alone when parent ended must remain unloaded-untouched when it later goes idle"
        );

        // Also verify UnloadSession reaps an idle child when a session is torn down.
        let p2 = new_root(&agents).await;
        let idle2 = SessionId::new();
        let store = agents
            .ask(With(move |a: &mut Agents| a.store.clone()))
            .await
            .unwrap();
        store
            .create_session(idle2, "m", Some(p2), Some("idle2"), None)
            .await
            .unwrap();
        agents
            .ask(PinTitle {
                session: idle2,
                pinned: false,
            })
            .await
            .unwrap();
        assert!(agents.ask(HasSession(idle2)).await.unwrap());
        assert!(agents.ask(UnloadSession { session: p2 }).await.unwrap());
        assert!(
            !agents.ask(HasSession(idle2)).await.unwrap(),
            "UnloadSession must reap idle children of the unloaded parent"
        );

        drop(rt);
        agents.kill();
    }


    /// Part 1(b): the owner-only `subagent_stop` RPC stops ANY session (including
    /// a grandchild of a non-root desk and an idle orphan pacer under an ended
    /// session), cascades to descendants, and rejects guest peers.
    #[test]
    fn owner_subagent_stop_rpc_stops_any_session_and_rejects_guest() {
        use crate::rpc_sessions::AgentSessionsApiServer as _;
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(true).await;
            let rt = a.rt.clone();
            let store = a.store.clone();
            let (ops_desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            store.set_desk(ops_desk, Some("ops")).await.unwrap();
            let agents = Agents::spawn(a);
            // Evict any dead stale AGENT_ACTOR before registering our isolated test actor.
            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.register(crate::AGENT_ACTOR).unwrap();

            let child = SessionId::new();
            let gc = SessionId::new();
            let gc_child = SessionId::new();
            store
                .create_session(child, "m", Some(ops_desk), Some("child"), None)
                .await
                .unwrap();
            store
                .create_session(gc, "m", Some(child), Some("pacer-gc"), None)
                .await
                .unwrap();
            store
                .create_session(gc_child, "m", Some(gc), Some("gc-child"), None)
                .await
                .unwrap();
            for id in [gc, gc_child] {
                agents
                    .ask(PinTitle {
                        session: id,
                        pinned: false,
                    })
                    .await
                    .unwrap();
            }

            let server = rpc_core::Server::new(rt);
            let (guest_peer, _guest_guard) = rpc_core::RpcPeer::open_guest([1; 32], [2; 32]);
            let mut guest_ext = jsonrpsee::Extensions::new();
            guest_ext.insert(guest_peer);
            let guest_err = server
                .subagent_stop(&guest_ext, gc, None, None)
                .await
                .expect_err("guest must be refused on owner-only subagent_stop RPC");
            assert!(
                guest_err.message().contains("owner only"),
                "unexpected guest error: {guest_err:?}"
            );

            let (owner_peer, _owner_guard) = rpc_core::RpcPeer::open();
            let mut owner_ext = jsonrpsee::Extensions::new();
            owner_ext.insert(owner_peer);

            // Owner RPC stops an idle grandchild under a non-root desk and unloads both
            // the grandchild and its idle descendant.
            let receipt = server
                .subagent_stop(&owner_ext, gc, None, None)
                .await
                .unwrap();
            assert_eq!(receipt.child, format!("session:{gc}"));
            assert_eq!(receipt.name.as_deref(), Some("pacer-gc"));
            assert_eq!(receipt.status, StopChildStatus::AlreadyIdle);
            assert!(receipt.jobs_killed);
            assert!(
                !agents.ask(HasSession(gc)).await.unwrap(),
                "stopped idle grandchild must be unloaded from self.sessions"
            );
            assert!(
                !agents.ask(HasSession(gc_child)).await.unwrap(),
                "stopped idle descendant must also be unloaded from self.sessions"
            );

            // Owner RPC also stops a running session and its running descendant.
            let active = SessionId::new();
            let active_kid = SessionId::new();
            store
                .create_session(active, "m", Some(ops_desk), Some("active"), None)
                .await
                .unwrap();
            store
                .create_session(active_kid, "m", Some(active), Some("active-kid"), None)
                .await
                .unwrap();
            for id in [active, active_kid] {
                agents
                    .ask(PinTitle {
                        session: id,
                        pinned: false,
                    })
                    .await
                    .unwrap();
            }
            agents
                .ask(With(move |a: &mut Agents| {
                    a.running.insert(active);
                    a.running.insert(active_kid);
                }))
                .await
                .unwrap();
            let r_active = server
                .subagent_stop(&owner_ext, active, Some(false), Some(true))
                .await
                .unwrap();
            assert_eq!(r_active.status, StopChildStatus::Stopped);
            assert_eq!(r_active.descendants_stopped, 1);

            kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(crate::AGENT_ACTOR);
            agents.kill();
        });
    }


    /// Part 2 wiring: `Agents` forwards `SpawnChild.task` to `AgentLimitGate::record_spawn_brief`
    /// and completed subagent `PeerTurnFinished` (with tools + reply) to
    /// `AgentLimitGate::record_completed_turn`, while ignoring cancelled turns and root turns.
    #[tokio::test]
    async fn guardrail_hooks_receive_spawn_brief_and_completed_subagent_turn() {
        struct RecordingGate {
            briefs: parking_lot::Mutex<Vec<(SessionId, String)>>,
            turns: parking_lot::Mutex<Vec<(SessionId, bool, usize, String)>>,
        }
        #[async_trait::async_trait]
        impl AgentLimitGate for RecordingGate {
            async fn check_spawn(
                &self,
                _parent: SessionId,
                _lineage: &[SessionId],
                _live_children: &[LiveChildInfo],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
            async fn check_model_call(
                &self,
                _session: SessionId,
                _lineage: &[SessionId],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
            fn record_spawn_brief(&self, parent: SessionId, _lineage: &[SessionId], brief: &str) {
                self.briefs.lock().push((parent, brief.to_owned()));
            }
            fn record_completed_turn(
                &self,
                session: SessionId,
                _lineage: &[SessionId],
                is_subagent: bool,
                tools: &[crate::TurnToolCall],
                reply: &str,
            ) {
                self.turns
                    .lock()
                    .push((session, is_subagent, tools.len(), reply.to_owned()));
            }
        }

        let (_scratch, a) = agents_with(true).await;
        let (agents, parent) = rooted(a).await;
        let gate = Arc::new(RecordingGate {
            briefs: parking_lot::Mutex::new(Vec::new()),
            turns: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let (_, child, _) = agents
            .ask(spawn(parent, "pacer", "sleep 30s and reply ok"))
            .await
            .unwrap();
        assert_eq!(
            *gate.briefs.lock(),
            vec![(parent, "sleep 30s and reply ok".to_owned())]
        );

        // Completed subagent turn is forwarded with its tool summary and reply.
        let tool = crate::TurnToolCall {
            name: "python".into(),
            code: Some("await asyncio.sleep(30)".into()),
            inner_calls: Vec::new(),
        };
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "end_turn".into(),
                tools: vec![tool.clone()],
            })
            .await
            .unwrap();
        // Cancelled subagent turn and root turn must NOT be forwarded to pacer detector.
        agents
            .ask(PeerTurnFinished {
                session: child,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "cancelled".into(),
                tools: vec![tool],
            })
            .await
            .unwrap();
        agents
            .ask(PeerTurnFinished {
                session: parent,
                turn: TurnId::new(),
                scope: None,
                text: "ok".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();

        assert_eq!(*gate.turns.lock(), vec![(child, true, 1, "ok".to_owned())]);
        agents.kill();
    }
