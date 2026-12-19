use super::*;


    /// 50 §6.3, §8: cancelling a request scope reaches the children it
    /// spawned — a running one is marked and its wait expires, and when its
    /// turn later ends the result is recorded `failed` instead of waking
    /// the parent — while a sibling the scope does not own keeps its wait
    /// and still delivers. A child still queued behind the cap never
    /// starts: its ticket is released, nothing is routed.
    #[tokio::test]
    async fn scope_cancel_stops_owned_children_and_drops_their_results() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let scope = Uuid::now_v7();
        let owned = kid(&mut a, p, "owned").await;
        // Spawned by a private turn: nobody's scope owns it.
        let other = kid(&mut a, p, "other").await;
        a.owned_children.insert(
            owned,
            OwnedChild {
                scope,
                cancelled: false,
            },
        );
        let ct = TurnId::new();
        child_turn(&mut a, owned, ct, false);
        let (_, owned_rx) = awaited(&mut a, owned, other).await;
        let (_, other_rx) = awaited(&mut a, other, owned).await;

        a.cancel_peer_scope(p, scope).await.unwrap();
        assert!(a.owned_children[&owned].cancelled);
        assert!(
            !a.owned_children.contains_key(&other),
            "unrelated child untouched"
        );
        let expired = owned_rx.await.unwrap();
        assert_eq!(expired.state, PeerMessageState::Failed);
        assert_eq!(expired.error.as_deref(), Some("cancelled"));
        assert_eq!(a.waits.len(), 1, "the sibling's wait stands");
        drop(other_rx);

        // The cancelled child's turn ends: nothing reaches the parent.
        a.ledger.returned(TurnReturned {
            session: owned,
            turn: Some(ct),
        });
        a.turn_text.insert((owned, ct), "late result".into());
        a.child_finished(owned, ct, "cancelled").await;
        assert!(!a.owned_children.contains_key(&owned));
        assert_eq!(a.ledger.activity(p), None, "no continuation on the parent");
        assert!(a.store.pending_exchanges(p, 10).await.unwrap().is_empty());
        assert!(a.enqueued.is_empty());
        // The same finish again is a durable no-op.
        a.turn_text.insert((owned, ct), "late result".into());
        a.child_finished(owned, ct, "cancelled").await;
        assert_eq!(a.ledger.activity(p), None);

        // The unrelated child still delivers to the parent as before.
        let ot = TurnId::new();
        child_turn(&mut a, other, ot, true);
        a.turn_text.insert((other, ot), "done".into());
        a.child_finished(other, ot, "end_turn").await;
        assert!(
            a.ledger
                .activity(p)
                .is_some_and(|w| w.ends_with(&format!("pending on {p}"))),
            "{:?}",
            a.ledger.activity(p)
        );

        // Queued behind the cap when the scope is cancelled: never starts.
        let queued = kid(&mut a, p, "queued").await;
        a.owned_children.insert(
            queued,
            OwnedChild {
                scope,
                cancelled: false,
            },
        );
        let ticket = a.ledger.admit(queued, InputOrigin::External, None);
        assert!(a.ledger.activity(queued).is_some());
        a.cancel_peer_scope(p, scope).await.unwrap();
        assert!(a.claim_child_turn(queued, ticket).await.is_err());
        assert_eq!(a.ledger.activity(queued), None, "ticket released");
        assert!(!a.owned_children.contains_key(&queued));
        // An unowned child claims a plain, unscoped first turn.
        let plain = kid(&mut a, p, "plain").await;
        let ticket = a.ledger.admit(plain, InputOrigin::External, None);
        assert_eq!(a.claim_child_turn(plain, ticket).await, Ok(None));
    }


    /// 75 §10: `resume_child` is refused with a clear error for a native
    /// session, for an ACP row whose harness is not in `agents.yaml` (a
    /// node's session), for one with no stored harness session id, and (141
    /// §5.4) for a watch-only row with the watch-only text.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_refuses_native_node_and_unstored() {
        let (_scratch, a) = agents().await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let native = SessionId::new();
        store
            .create_session(native, "m", None, None, None)
            .await
            .unwrap();
        assert_eq!(
            refused(agents.ask(ResumeChild { session: native }).await),
            "not an external harness; only an ACP child can be resumed"
        );
        let remote = SessionId::new();
        store
            .create_session(remote, "omp@box", None, None, None)
            .await
            .unwrap();
        store.set_acp(remote, "omp@box", None, &[]).await.unwrap();
        assert!(
            refused(agents.ask(ResumeChild { session: remote }).await)
                .contains("cannot be resumed here")
        );
        let local = SessionId::new();
        store
            .create_session(local, "omp", None, None, None)
            .await
            .unwrap();
        store.set_acp(local, "omp", None, &[]).await.unwrap();
        assert!(
            refused(agents.ask(ResumeChild { session: local }).await)
                .contains("cannot be resumed here"),
            "no agents.yaml entry"
        );
        let mut up = crate::store::ObservedUpsert::new(local, crate::ObservedSource::OmpTask, "A");
        up.state = Some(ObservedState::Running);
        let (watched, _) = store.upsert_observed(up).await.unwrap();
        assert_eq!(
            refused(agents.ask(ResumeChild { session: watched }).await),
            OBSERVED
        );
    }


    /// 75 §10: a resumed child gets exactly one actor — the live one (a
    /// harness that stayed up after its cancel, 06 §8.3) is stopped before
    /// the respawn from the row, and a row without a stored ACP session id
    /// is refused before anything is stopped. A stored skill name that no
    /// longer exists does not block the resume (75 §4).
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_replaces_the_live_actor() {
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        acp::save(
            &dir,
            &serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap(),
        )
        .unwrap();
        let child = SessionId::new();
        store
            .create_session(child, "omp", None, None, None)
            .await
            .unwrap();
        store
            .set_acp(child, "omp", Some(&dir), &["nope".into()])
            .await
            .unwrap();
        let old = AcpChild::spawn(AcpChild::new(
            child,
            "omp".into(),
            acp::Transport::Dial(Arc::new(Offline)),
            dir.clone(),
            None,
            None,
            None,
            None,
            None,
            Duration::from_secs(60),
            store.clone(),
            a.rt.clone(),
            Default::default(),
            Vec::new(),
        ));
        a.sessions.insert(
            child,
            Live {
                actor: LiveActor::Acp(old.clone()),
                parent: None,
                kind: SessionKind::Chat,
                direct_owner_turn: None,
            },
        );
        let agents = Agents::spawn(a);

        assert_eq!(
            refused(agents.ask(ResumeChild { session: child }).await),
            "omp: no harness session id stored; nothing to resume"
        );
        assert!(old.is_alive(), "refused before the live actor is touched");

        store.set_acp_session(child, "s1").await.unwrap();
        // The stored skill `nope` is unknown here: dropped with a warning
        // and a note to the child; the respawn proceeds.
        agents.ask(ResumeChild { session: child }).await.unwrap();
        assert!(!old.is_alive(), "the previous actor is stopped");
        assert!(
            agents.ask(UnloadSession { session: child }).await.unwrap(),
            "exactly one new live entry for the session"
        );
    }


    /// 146 D8: `resume_child` on a child that died mid-prompt (last row a
    /// prompt / dangling `ToolCall`) takes the boot respawn's path — the new
    /// actor is told `Respawn`, so its first turn is the continue prompt (here
    /// the harness binary is missing, so that turn is the `fail` turn whose
    /// `TurnStarted` text is the respawn marker) — and answers `Prompted`; an
    /// idle child (last row assistant text) is only reconnected (`Idle`, no
    /// turn); a child whose last turn was cancelled is `Idle` too, whatever
    /// its last row.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn resume_child_prompts_a_midprompt_child() {
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let dir = a.rt.data_dir.clone();
        acp::save(
            &dir,
            &serde_yaml::from_str("omp:\n  command: /nonexistent/theuth-test-harness\n").unwrap(),
        )
        .unwrap();
        let (mid, idle, cancelled) = (SessionId::new(), SessionId::new(), SessionId::new());
        for id in [mid, idle, cancelled] {
            store
                .create_session(id, "omp", None, None, None)
                .await
                .unwrap();
            store.set_acp(id, "omp", Some(&dir), &[]).await.unwrap();
            store.set_acp_session(id, "s1").await.unwrap();
            store
                .append(id, &genai::chat::ChatMessage::user("go"))
                .await
                .unwrap();
        }
        store
            .append(idle, &genai::chat::ChatMessage::assistant("done"))
            .await
            .unwrap();
        a.last_stop
            .insert(cancelled, ("cancelled".into(), chrono::Utc::now()));
        let mut events = tap(&a.rt).await;
        let agents = Agents::spawn(a);

        assert_eq!(
            agents.ask(ResumeChild { session: mid }).await.unwrap(),
            ChildResumed::Prompted
        );
        let started = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(AgentEvent::TurnStarted { session, text, .. }) = events.recv().await
                    && session == mid
                {
                    break text;
                }
            }
        })
        .await
        .expect("the respawn prompt opens a turn on the child");
        assert_eq!(started, "<runtime>respawn after a theuth restart</runtime>");

        assert_eq!(
            agents.ask(ResumeChild { session: idle }).await.unwrap(),
            ChildResumed::Idle
        );
        assert_eq!(
            agents
                .ask(ResumeChild { session: cancelled })
                .await
                .unwrap(),
            ChildResumed::Idle
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(e) = events.try_recv() {
            assert!(
                !matches!(e, AgentEvent::TurnStarted { session, .. } if session == idle || session == cancelled),
                "an idle or cancelled child is not prompted: {e:?}"
            );
        }
    }


    /// T1: with one native slot, the first spawn starts and the second is
    /// queued — the parent's reply says so and names the running child —
    /// with nothing routed into the queued child and no permit left.
    #[tokio::test]
    async fn second_spawn_queues_and_tells_the_parent() {
        let (_scratch, a) = agents().await;
        let (agents, p) = rooted(a).await;
        let (_, x, queued) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert!(queued.is_none(), "a free slot: started");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        let notice = queued.expect("no slot: queued");
        assert!(
            notice.starts_with(
                "Queued: all 1 native child slots of this orchestrator are busy (running: x since "
            ),
            "{notice}"
        );
        assert!(
            notice.ends_with("Messages you send it are delivered after its brief."),
            "{notice}"
        );
        let (routed_x, routed_y) = agents
            .ask(With(move |a: &mut Agents| {
                (a.last_input.contains_key(&x), a.last_input.contains_key(&y))
            }))
            .await
            .unwrap();
        assert!(routed_x && !routed_y, "the brief waits with the permit");
        assert_eq!(pool_state(&agents, p, y).await, (0, true));
    }


    /// T2: a peer message to a queued child is held, not routed; when the
    /// running child's turn ends the queued child's first input is its
    /// brief and the held message comes second, under exactly one permit,
    /// which the supervisor lets go of when its turn ends. The semaphore
    /// count is not read after that: the held message is a peer input, and
    /// when y's actor has already opened it as a bounded turn its 50 §8 gate
    /// takes the permit the instant it frees (a race the test must not pin).
    #[tokio::test]
    async fn held_message_follows_the_brief() {
        let (_scratch, a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some());
        agents
            .ask(Deliver {
                from: p,
                to: format!("session:{y}"),
                text: "hello y".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();
        let (held, routed) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued[&y].held.len(), a.last_input.contains_key(&y))
            }))
            .await
            .unwrap();
        assert_eq!((held, routed), (1, false), "held, nothing routed");

        agents.tell(finished(x)).await.unwrap();
        assert_eq!(next_turn(&mut rx, y).await, "second", "the brief is first");
        let second = next_turn(&mut rx, y).await;
        assert!(
            second.contains("hello y"),
            "the held message follows: {second}"
        );
        assert_eq!(
            pool_state(&agents, p, y).await,
            (0, false),
            "y holds the one permit"
        );
        agents.tell(finished(y)).await.unwrap();
        let released = agents
            .ask(With(move |a: &mut Agents| {
                a.child_turns.get(&y).is_none_or(|ct| ct.permit.is_none())
            }))
            .await
            .unwrap();
        assert!(released, "the spawn permit goes when y's turn ends");
    }


    /// T3: a queued child stopped by the user never gets its brief: the
    /// wait is aborted, its ticket released, the error published; when the
    /// slot frees it stays free.
    #[tokio::test]
    async fn stopped_queued_child_never_starts() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        let (_, y, _) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        agents
            .ask(Cancel {
                session: y,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::Error { session, .. } if *session == y),
        )
        .await;
        assert!(
            matches!(e, AgentEvent::Error { message, .. } if message == "spawn cancelled before it started")
        );
        let (queued, counted) = agents
            .ask(With(move |a: &mut Agents| {
                (a.queued.contains_key(&y), a.ledger.activity(y).is_some())
            }))
            .await
            .unwrap();
        assert!(!queued && !counted, "dropped and its ticket released");
        agents.tell(finished(x)).await.unwrap();
        // Anything y would have started is ordered before this round trip.
        let (free, routed_y) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].native.available_permits(),
                    a.last_input.contains_key(&y),
                )
            }))
            .await
            .unwrap();
        assert_eq!((free, routed_y), (1, false), "the stale brief never ran");
    }


    /// 133 §2: a `Root` cancel of the parent leaves its running child alone
    /// (ledger untouched, still running, actor alive); `Tree` stops both.
    #[tokio::test]
    async fn root_cancel_spares_running_children_tree_cancel_does_not() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        assert_eq!(next_turn(&mut rx, x).await, "first");
        // No model here: the child's turn ends at once; wait for that, then mark it running by hand.
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == x),
        )
        .await;
        let (ep, ex) = agents
            .ask(With(move |a: &mut Agents| {
                a.running.insert(x);
                (a.ledger.epoch(p), a.ledger.epoch(x))
            }))
            .await
            .unwrap();
        agents
            .ask(Cancel {
                session: p,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let (ep2, ex2, running, alive) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.ledger.epoch(p),
                    a.ledger.epoch(x),
                    a.running.contains(&x),
                    a.sessions[&x].actor.is_alive(),
                )
            }))
            .await
            .unwrap();
        assert!(ep2 > ep, "the parent is cancelled");
        assert_eq!(ex2, ex, "the child's ledger is untouched");
        assert!(running && alive, "the child keeps working");
        agents
            .ask(Cancel {
                session: p,
                keep: None,
                scope: CancelScope::Tree,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let (ep3, ex3) = agents
            .ask(With(move |a: &mut Agents| {
                (a.ledger.epoch(p), a.ledger.epoch(x))
            }))
            .await
            .unwrap();
        assert!(ep3 > ep2 && ex3 > ex2, "tree: both cancelled");
    }


    /// T5: a human input into a queued child promotes it: the brief runs at
    /// once, then the human text, with no permit taken and the running
    /// sibling untouched.
    #[tokio::test]
    async fn human_input_promotes_a_queued_child() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
        let (_, y, queued) = agents.ask(spawn(p, "y", "second")).await.unwrap();
        assert!(queued.is_some());
        agents
            .ask(SendInput {
                channel: None,
                session: Some(y),
                text: "hurry".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert_eq!(next_turn(&mut rx, y).await, "second", "the brief first");
        assert_eq!(next_turn(&mut rx, y).await, "hurry", "then the human");
        let (free, queued, permit_free) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].native.available_permits(),
                    a.queued.contains_key(&y),
                    a.child_turns[&y].permit.is_none(),
                )
            }))
            .await
            .unwrap();
        assert_eq!(
            (free, queued, permit_free),
            (0, false, true),
            "promoted permit-free"
        );
    }

    /// 251 §5: a subagent spawned in a chat-share guest's turn keeps the turn's ceiling, its
    /// guest deny set and its card rules (cards and questions name the guest; the double
    /// cannot answer them) after the turn ends, and so does a child it spawns; a guest's turn
    /// spawns no external agent; the owner's own turn spawns an unlimited child again.
    #[test]
    fn a_guest_turns_subagent_keeps_the_ceiling_deny_set_and_card_rules() {
        crate::with_test_registry(async {
            let reg_dir = crate::test_dir("guest-spawn-reg");
            let reg = tools::registry::start(&runtime::Runtime::new(
                figment::Figment::new(),
                reg_dir.path().to_path_buf(),
            ))
            .await
            .unwrap();
            let (_scratch, mut a) = crate::supervisor::tests::agents_with(true).await;
            std::sync::Arc::make_mut(&mut a.cfg).subagents.max_depth = 2;
            let (chat, _) = a.session(None, None, None, (None, None)).await.unwrap();
            let agents = <Agents as kameo::actor::Spawn>::spawn(a);
            let spawn = |parent, agent: Option<&str>| crate::supervisor::SpawnChild {
                parent,
                name: Some(format!("x{}", uuid::Uuid::now_v7())),
                role: None,
                task: "look around".into(),
                agent: agent.map(str::to_owned),
                cwd: None,
                model: None,
                effort: None,
                cap: None,
                skills: Vec::new(),
                call_id: String::new(),
                progress: true,
                profiles: None,
            };
            let ana = tools::ChatGuest {
                share: "cs_1".into(),
                guest: "g_0a1b2c3d".into(),
                name: "Ana".into(),
            };
            // The guest's turn, as `set_guest_limits` installs it.
            tools::set_turn_guest(chat, Some(ana.clone())).await.unwrap();
            reg.ask(tools::SetTurnCap {
                session: chat,
                cap: Some(tools::Risk::ReadOnly),
            })
            .await
            .unwrap();
            reg.ask(tools::SetTurnDeny {
                session: chat,
                tools: Some(tools::guest_turn_deny()),
            })
            .await
            .unwrap();
            let e = agents.ask(spawn(chat, Some("claude"))).await.unwrap_err();
            assert!(e.to_string().contains("spawns only theuth subagents"), "{e}");
            let (_, child, _) = agents.ask(spawn(chat, None)).await.unwrap();
            // The turn ends: its own limits go, the child's stay.
            tools::set_turn_guest(chat, None).await.unwrap();
            reg.ask(tools::SetTurnCap {
                session: chat,
                cap: None,
            })
            .await
            .unwrap();
            reg.ask(tools::SetTurnDeny {
                session: chat,
                tools: None,
            })
            .await
            .unwrap();
            let (_, grandchild, _) = agents.ask(spawn(child, None)).await.unwrap();
            let probe = vec!["secret_show".to_owned(), "vault_list".into(), "chat_share".into(), "read_file".into()];
            for s in [child, grandchild] {
                assert_eq!(
                    reg.ask(tools::EffectiveCap(s)).await.unwrap(),
                    Some(tools::Risk::ReadOnly),
                    "the guest's ceiling"
                );
                assert_eq!(
                    reg.ask(tools::Allowlisted(s, probe.clone())).await.unwrap(),
                    ["read_file"],
                    "the guest's deny set"
                );
                assert_eq!(tools::guest_of(s).await.unwrap(), Some(ana.clone()), "card rules");
            }
            // The owner's chat is the owner's again, and so is its next child.
            assert_eq!(tools::guest_of(chat).await.unwrap(), None);
            let (_, owners, _) = agents.ask(spawn(chat, None)).await.unwrap();
            assert_eq!(reg.ask(tools::EffectiveCap(owners)).await.unwrap(), None);
            assert_eq!(reg.ask(tools::Allowlisted(owners, probe.clone())).await.unwrap(), probe);
            assert_eq!(tools::guest_of(owners).await.unwrap(), None);
        });
    }
