use super::*;


    #[tokio::test]
    async fn limit_gate_enforces_spawn_child_and_tracks_live_children() {
        struct CapTwoGate {
            seen_live: parking_lot::Mutex<Vec<usize>>,
            recorded: parking_lot::Mutex<Vec<SessionId>>,
        }
        #[async_trait::async_trait]
        impl AgentLimitGate for CapTwoGate {
            async fn check_spawn(
                &self,
                _parent: SessionId,
                lineage: &[SessionId],
                live_children: &[LiveChildInfo],
            ) -> LimitDecision {
                assert!(!lineage.is_empty());
                self.seen_live.lock().push(live_children.len());
                if live_children.len() >= 2 {
                    LimitDecision::Refuse(format!(
                        "limit: max_live_children 2 reached ({} live)",
                        live_children.len()
                    ))
                } else {
                    LimitDecision::Allow
                }
            }

            fn record_spawned_child(&self, _lineage: &[SessionId], child: SessionId) {
                self.recorded.lock().push(child);
            }

            async fn check_model_call(
                &self,
                _session: SessionId,
                _lineage: &[SessionId],
            ) -> LimitDecision {
                LimitDecision::Allow
            }
        }

        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let gate = Arc::new(CapTwoGate {
            seen_live: parking_lot::Mutex::new(Vec::new()),
            recorded: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let parent = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let spawn_req = |name: &str, call_id: &str| SpawnChild {
            parent,
            name: Some(name.into()),
            role: None,
            task: "work".into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: call_id.into(),
            progress: true,
            profiles: None,
        };

        let (_, c1, _) = agents.ask(spawn_req("c1", "call-1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn_req("c2", "call-2")).await.unwrap();
        let err = agents
            .ask(spawn_req("c3", "call-3"))
            .await
            .expect_err("3rd live child must be refused by limit gate");
        assert!(err.to_string().contains("max_live_children 2"), "{err}");
        assert_eq!(*gate.seen_live.lock(), vec![0, 1, 2]);
        assert_eq!(*gate.recorded.lock(), vec![c1, c2]);
        agents.kill();
    }


    #[tokio::test]
    async fn limit_live_children_drops_on_turn_finished_and_stop_child() {
        let (_scratch, a) = agents().await;
        let agents = Agents::spawn(a);
        let gate = Arc::new(CapGate {
            max: 2,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();

        let parent = agents
            .ask(CreateSession {
                options: CreateSessionOptions::default(),
                peer: None,
            })
            .await
            .unwrap()
            .session;

        let spawn_req = |name: &str, call_id: &str| SpawnChild {
            parent,
            name: Some(name.into()),
            role: None,
            task: "work".into(),
            agent: None,
            cwd: None,
            model: None,
            effort: None,
            cap: None,
            skills: Vec::new(),
            call_id: call_id.into(),
            progress: true,
            profiles: None,
        };

        let (_, c1, _) = agents.ask(spawn_req("c1", "call-1")).await.unwrap();
        let (_, c2, _) = agents.ask(spawn_req("c2", "call-2")).await.unwrap();
        let err = agents
            .ask(spawn_req("c3", "call-3"))
            .await
            .expect_err("3rd live child must be refused while c1 and c2 are live");
        assert!(err.to_string().contains("max_live_children 2"), "{err}");

        // Finish c1 normally (TurnFinished) while keeping its warm session in `self.sessions`.
        let t1 = TurnId::new();
        agents
            .ask(PeerTurnFinished {
                session: c1,
                turn: t1,
                scope: None,
                text: "done".into(),
                stop_reason: "end_turn".into(),
                tools: Vec::new(),
            })
            .await
            .unwrap();
        agents
            .ask(AgentEvent::TurnFinished {
                session: c1,
                turn: t1,
                stop_reason: "end_turn".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(
            agents.ask(HasSession(c1)).await.unwrap(),
            "c1 must remain loaded in self.sessions after normal TurnFinished"
        );

        // Stop c2 via StopChild + its cancelled TurnFinished while keeping its session loaded.
        agents
            .ask(StopChild {
                caller: parent,
                to: "c2".into(),
                force: false,
                kill_jobs: false,
            })
            .await
            .unwrap();
        let t2 = TurnId::new();
        agents
            .ask(AgentEvent::TurnFinished {
                session: c2,
                turn: t2,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(
            agents.ask(HasSession(c2)).await.unwrap(),
            "c2 must remain loaded in self.sessions after StopChild"
        );

        // Both c1 and c2 are idle/stopped; next spawns must see 0 then 1 live and succeed.
        agents
            .ask(spawn_req("c3", "call-3b"))
            .await
            .expect("spawn after finishing c1 and stopping c2 must succeed");
        agents
            .ask(spawn_req("c4", "call-4"))
            .await
            .expect("second fresh spawn under cap 2 must succeed");
        assert_eq!(*gate.seen_live.lock(), vec![0, 1, 2, 0, 1]);
        agents.kill();
    }


    #[tokio::test]
    async fn limit_live_children_ignores_orphan_op_and_unknown_or_dead_child() {
        let (_scratch, mut a) = agents().await;
        let (parent, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let c1 = SessionId::new();
        a.session(Some(c1), Some((parent, "c1")), None, (None, None))
            .await
            .unwrap();
        assert!(a.sessions.contains_key(&c1));
        assert!(a.all_live_children(parent).await.is_empty());

        // (1) Orphan op whose owner the ledger has never seen makes `ledger.activity(c1)`
        // return `Some(...)` for every session, but must NOT count warm idle child `c1`.
        let unknown_owner = SessionId::new();
        let orphan = tools::Operation {
            id: tools::Activity::untracked(unknown_owner, tools::Kind::Command("orphan")).id(),
            owner: unknown_owner,
            kind: tools::Kind::Command("orphan"),
        };
        a.ledger.admit_op(&orphan);
        assert!(!a.ledger.knows(unknown_owner));
        assert!(
            a.ledger.activity(c1).is_some(),
            "orphan op must poison ledger.activity(c1)"
        );
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "orphan op must not cause warm idle children to count as live"
        );
        a.ledger.retire_op(orphan.id);

        // (2) Child marked unknown via `session_unknown` (e.g. `AcpChild::lose`) stays sticky
        // in `ledger.activity(c1)`, but must NOT count when idle or dead.
        a.ledger.session_unknown(SessionUnknown {
            session: c1,
            failure: "c1: remote harness lost".into(),
        });
        assert!(
            a.ledger.activity(c1).is_some(),
            "session_unknown must make ledger.activity(c1) sticky"
        );
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "idle child marked unknown must not count as live"
        );

        // (3) Dead actor entry left in `self.sessions` (even with stale running state) must NOT count.
        a.sessions[&c1].actor.kill().await;
        for _ in 0..50 {
            if !a.sessions[&c1].actor.is_alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(a.sessions.contains_key(&c1));
        assert!(!a.sessions[&c1].actor.is_alive());
        a.running.insert(c1);
        assert!(
            a.all_live_children(parent).await.is_empty(),
            "dead actor left in self.sessions must not count as live"
        );
    }


    #[test]
    fn limit_live_children_ignores_stale_wait_after_restart_resume_off() {
        crate::with_test_registry(limit_live_children_ignores_stale_wait_after_restart_resume_off_body());
    }

    async fn limit_live_children_ignores_stale_wait_after_restart_resume_off_body() {
        let scratch = crate::test_dir("limit-stale-resume-off");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_off = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            a.store
                .create_session(c_off, "m", Some(parent), Some("c-off"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_off, "call-off", None).await;
            assert_eq!(
                a.store
                    .child_waits(crate::store::Scope::Here)
                    .await
                    .unwrap()
                    .len(),
                1
            );
            a.store.close().await;
        }

        // Simulated restart with `durability.resume = Off`: boot skips resuming, leaving the wait row.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Off;
        let open = b.open_here().await;
        b.resume_scan(&open).await;
        #[cfg(not(target_os = "ios"))]
        b.respawn_acp_children(0, Vec::new()).await;
        b.deliver_spared_results(&open).await;

        assert_eq!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .len(),
            1,
            "stale child_waits row remains persisted under resume=Off"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "stale child_waits row under resume=Off must not count as a live child"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                role: None,
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
                profiles: None,
            })
            .await
            .expect("spawn must succeed when only a stale resume=Off wait row exists");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }


    #[test]
    fn limit_live_children_ignores_stale_wait_after_restart_skipped_queued_child() {
        crate::with_test_registry(limit_live_children_ignores_stale_wait_after_restart_skipped_queued_child_body());
    }

    async fn limit_live_children_ignores_stale_wait_after_restart_skipped_queued_child_body() {
        let scratch = crate::test_dir("limit-stale-skipped-queued");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_queued = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            // Native child (agent = None) queued before starting a turn: no `open_turns` row,
            // only a `child_result` wait row.
            a.store
                .create_session(c_queued, "m", Some(parent), Some("c-queued"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_queued, "call-q", None).await;
            a.store.close().await;
        }

        // Simulated restart with `durability.resume = Auto`: `respawn_acp_child` returns
        // `Outcome::Skipped` for the native child without clearing its wait row.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let open = b.open_here().await;
        #[cfg(not(target_os = "ios"))]
        let (acp_open, native) = b.split_acp_turns(&open).await;
        #[cfg(target_os = "ios")]
        let native = open.clone();
        b.resume_scan(&native).await;
        #[cfg(not(target_os = "ios"))]
        b.respawn_acp_children(native.len() as u32, acp_open).await;
        b.deliver_spared_results(&open).await;

        assert_eq!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .len(),
            1,
            "skipped queued native child leaves its wait row in store"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "stale wait row of a skipped queued native child must not count as live"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                role: None,
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
                profiles: None,
            })
            .await
            .expect("spawn must succeed when only a skipped queued wait row exists");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }


    #[test]
    fn limit_live_children_clears_and_ignores_stale_wait_after_spared_delivery() {
        crate::with_test_registry(limit_live_children_clears_and_ignores_stale_wait_after_spared_delivery_body());
    }

    async fn limit_live_children_clears_and_ignores_stale_wait_after_spared_delivery_body() {
        use crate::store::communication::AcceptExchange;

        let scratch = crate::test_dir("limit-stale-spared");
        let dir = scratch.path().to_path_buf();
        let parent = SessionId::new();
        let c_spared = SessionId::new();
        {
            let mut a = agents_on(dir.clone(), None, true).await;
            a.store
                .create_session(parent, "m", None, None, None)
                .await
                .unwrap();
            a.store
                .create_session(c_spared, "m", Some(parent), Some("c-spared"), None)
                .await
                .unwrap();
            child_waits::child_spawned(&mut a, parent, c_spared, "call-spared", None).await;
            let turn = TurnId::new();
            let from = format!("session:{c_spared}");
            let to = format!("session:{parent}");
            let rid = format!("result:{turn}");
            a.mirror(c_spared).await;
            let g = a.communication.0.write().route(c_spared, parent).unwrap();
            a.store
                .accept_exchange(&AcceptExchange {
                    sender: &from,
                    recipient: &to,
                    sender_session: Some(c_spared),
                    recipient_session: Some(parent),
                    request_id: Some(&rid),
                    reply_to: None,
                    request_scope: None,
                    generation: g.revision() as i64,
                    body: "spared child result",
                })
                .await
                .unwrap();
            a.store.close().await;
        }

        // Simulated restart: `deliver_spared_results` delivers the spared result and clears the wait.
        let mut b = agents_on(dir, None, true).await;
        Arc::make_mut(&mut b.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let open = b.open_here().await;
        b.deliver_spared_results(&open).await;

        assert!(
            b.store
                .child_waits(crate::store::Scope::Here)
                .await
                .unwrap()
                .is_empty(),
            "deliver_spared must clear the delivered child_result wait row"
        );
        assert!(
            b.all_live_children(parent).await.is_empty(),
            "child whose spared result was delivered must not count as live"
        );

        let gate = Arc::new(CapGate {
            max: 1,
            seen_live: parking_lot::Mutex::new(Vec::new()),
        });
        let agents = Agents::spawn(b);
        agents.ask(InstallLimitGate(gate.clone())).await.unwrap();
        agents
            .ask(SpawnChild {
                parent,
                name: Some("fresh".into()),
                role: None,
                task: "work".into(),
                agent: None,
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: "call-fresh".into(),
                progress: true,
                profiles: None,
            })
            .await
            .expect("spawn must succeed after spared child result delivery");
        assert_eq!(*gate.seen_live.lock(), vec![0]);
        agents.kill();
    }
