use super::*;


    // ----- R2: ACP robustness -----

    /// R2.4: a follow-up turn on an ACP child (a human message after its
    /// spawn turn ended) holds no permit but is timed like the spawn turn,
    /// so a prompt that never returns cannot keep the child running forever.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn follow_up_acp_turns_get_the_runtime_timer() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "more".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "more");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        let (timed, permit_free) = agents
            .ask(With(move |a: &mut Agents| {
                let ct = &a.child_turns[&e1];
                (ct.timer.is_some(), ct.permit.is_none())
            }))
            .await
            .unwrap();
        assert!(timed && permit_free, "timed, permit-free follow-up turn");
    }


    /// 193 B1: an ACP child's seat cwd is its own spawn cwd, its write_root the parent's.
    /// (A relative path resolving in that cwd: tools'
    /// `text::tests::an_acp_childs_relative_path_resolves_in_its_own_cwd`.)
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_child_seat_is_its_spawn_cwd_with_the_parents_write_root() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let (da, db) = (crate::test_dir("seat-a"), crate::test_dir("seat-b"));
        let (agents, p) = rooted(a).await;
        tools::seat::set_cwd(p, Some(da.path().to_path_buf()));
        tools::seat::set_write_root(p, Some(da.path().to_path_buf()));
        let (_, c, _) = agents
            .ask(SpawnChild {
                cwd: Some(db.path().to_path_buf()),
                ..spawn_on(p, "box", "seated", "go")
            })
            .await
            .unwrap();
        fake.handshake(Vec::new(), None).await;
        // `ask` returned: `acp_session` (which seats the child) ran before the spawn answered.
        let seat = tools::seat::seat_of(c);
        assert_eq!(seat.cwd, Some(db.path().to_path_buf()));
        assert_eq!(seat.write_root, Some(da.path().to_path_buf()));
    }


    /// 109 LIVE: a child whose open turn is resumed after a restart
    /// publishes `TurnResumed`, never `TurnStarted`; the roster still shows it
    /// `Running` (with a start time) until its `TurnFinished`.
    #[tokio::test]
    async fn resumed_child_turn_counts_as_running() {
        let (_scratch, mut a) = agents().await;
        let rt = a.rt.clone();
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let state = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let rows = agents.ask(ListAgents { session: root }).await.unwrap();
                let row = rows.into_iter().find(|r| r.id == child).unwrap();
                (row.state, row.started_at.is_some())
            }
        };
        assert_eq!(state(&agents).await, (AgentState::Idle, false));

        let now = Utc::now();
        rt.publish(AgentEvent::TurnResumed {
            session: child,
            turn: TurnId::new(),
            kind: crate::durability::ResumeKind::Interrupted,
            interrupted_at: now,
            resumed_at: now,
            partial_dropped: false,
            cause: crate::durability::ResumeCause::Crash,
            from: None,
        })
        .await;
        next_event(&mut rx, |e| matches!(e, AgentEvent::TurnResumed { .. })).await;
        assert_eq!(state(&agents).await, (AgentState::Running, true));

        rt.publish(finished(child)).await;
        next_event(&mut rx, |e| matches!(e, AgentEvent::TurnFinished { .. })).await;
        assert_eq!(state(&agents).await, (AgentState::Idle, false));
    }


    /// 178 W1: a native child turn is capped by the supervisor's timer; at
    /// the cap the turn is cancelled, its result reaches the parent with the
    /// `[timed out …]` prefix and the parent's `child_result` row is cleared.
    #[tokio::test]
    async fn native_spawn_turn_is_capped_and_timeout_is_prefixed() {
        let (_scratch, mut a) = agents_with(true).await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 1;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "x").await;
        child_waits::child_spawned(&mut a, p, child, "call-x", None).await;
        assert_eq!(store.child_waits(Scope::Here).await.unwrap().len(), 1);
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let ct = TurnId::new();
        agents.tell(started(child, ct)).await.unwrap();
        let (_, timed, permit, _) = child_turn_of(&agents, child).await;
        assert!(timed && !permit, "timer armed");
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let hit = agents
            .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
            .await
            .unwrap();
        assert!(hit, "the cap fired");
        // The cancel lands: the turn ends `cancelled` with what it had.
        agents
            .ask(With(move |a: &mut Agents| {
                child_turn(a, child, ct, true);
                a.turn_text.insert((child, ct), "partial".into());
            }))
            .await
            .unwrap();
        agents
            .tell(AgentEvent::TurnFinished {
                session: child,
                turn: ct,
                stop_reason: "cancelled".into(),
                usage: crate::Usage::default(),
                context: 0,
            })
            .await
            .unwrap();
        assert!(!child_turn_of(&agents, child).await.0);
        let got = store.peer_records(p, None, 1).await.unwrap().remove(0).text;
        assert_eq!(got, "[timed out after 1s, stop=cancelled]\npartial");
        assert!(store.child_waits(Scope::Here).await.unwrap().is_empty());
    }


    /// 178 W1: a native child's follow-up turn (no permit) is timed too, and
    /// each new turn gets a fresh timer.
    #[tokio::test]
    async fn native_follow_up_turn_gets_runtime_timer() {
        let (_scratch, mut a) = agents().await;
        let rt = a.rt.clone();
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, permit, _) = child_turn_of(&agents, child).await;
        assert!(present && timed && !permit, "timed, permit-free");
        agents.tell(finished(child)).await.unwrap();
        assert!(!child_turn_of(&agents, child).await.0, "gone with the turn");
        agents.tell(started(child, TurnId::new())).await.unwrap();
        assert!(
            child_turn_of(&agents, child).await.1,
            "the next turn is timed"
        );
        // A depth-0 session's turn is never a child turn.
        agents.tell(started(root, TurnId::new())).await.unwrap();
        assert!(!child_turn_of(&agents, root).await.0);
    }


    /// 178 W1: a native child turn resumed after a restart is capped with
    /// what is left of its cap — here none (it ran 3 s of a 1 s cap), so the
    /// floor applies (`RESUME_GRACE`, never above the cap) and it fires; its
    /// age counts the pre-restart run. A resumed depth-0 turn gets no timer.
    #[tokio::test]
    async fn resumed_native_child_gets_a_timer_with_remaining_time() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 1;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        journal_turn(&store, child, t, now - chrono::Duration::seconds(3), now).await;
        agents.tell(resumed(child, t, now)).await.unwrap();
        let (present, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(present && timed);
        assert!((3..=5).contains(&age), "age {age}");
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let hit = agents
            .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
            .await
            .unwrap();
        assert!(hit, "over its cap: cancelled after the floor");
        let rt0 = TurnId::new();
        journal_turn(&store, root, rt0, now - chrono::Duration::seconds(3), now).await;
        agents.tell(resumed(root, rt0, now)).await.unwrap();
        assert!(
            !child_turn_of(&agents, root).await.0,
            "depth 0 is unbounded"
        );
        assert_eq!(
            crate::durability::remaining_run(
                Duration::from_secs(90),
                chrono::Duration::seconds(40)
            ),
            crate::durability::RESUME_GRACE,
            "50 s left of 90 → the 60 s floor"
        );
        assert_eq!(
            crate::durability::remaining_run(
                Duration::from_secs(28_800),
                chrono::Duration::seconds(800)
            ),
            Duration::from_secs(28_000)
        );
    }


    /// 178 W1: the pre-restart run is the journal's first step to the
    /// interruption — the downtime after it (a laptop asleep) never counts.
    #[tokio::test]
    async fn timer_does_not_count_downtime() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let stopped = now - chrono::Duration::seconds(990);
        journal_turn(
            &store,
            child,
            t,
            now - chrono::Duration::seconds(1000),
            stopped,
        )
        .await;
        agents.tell(resumed(child, t, stopped)).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((10..=12).contains(&age), "10 s ran, not 1000: {age}");
    }


    /// 178 W1/F1 (146): an ACP child whose journal turn stayed open across
    /// two restarts — opened 50 min ago, drained at 15 s of run time, resumed,
    /// drained again at 40 s — is timed on its next `TurnStarted` from the
    /// drains' cumulative `ran_ms` (40 s), never its wall-clock age.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn twice_resumed_acp_child_counts_run_time_once() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let mut fake = node(&a, "box");
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        for _ in 0..800 {
            if store.open_turn(e1).await.unwrap().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // The prompt's journal turn, opened again as a restart leaves it (or
        // still open when the close lags under load: one `input_accepted` either way).
        let payload = serde_json::json!({"source": "input", "text": "go"});
        let jt = match store.acp_turn_open(e1, &payload).await.unwrap() {
            Some(t) => t,
            None => store.open_turn(e1).await.unwrap().expect("open").0,
        };
        for ms in [15_000, 40_000] {
            store
                .step(
                    e1,
                    jt,
                    StepKind::Suspended,
                    None,
                    &serde_json::json!({"reason": "shutdown", "ran_ms": ms}),
                )
                .await
                .unwrap();
        }
        let now = Utc::now();
        for (n, ago) in [(1, 3000), (2, 2985), (3, 10)] {
            store
                .set_step_at(e1, jt, n, now - chrono::Duration::seconds(ago))
                .await
                .unwrap();
        }
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "more".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "more");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        let (_, timed, _, age) = child_turn_of(&agents, e1).await;
        assert!(timed);
        assert!(
            (40..=42).contains(&age),
            "40 s ran before the restart: {age}"
        );
    }


    /// 178 F1: a native child turn drained at 30 s of run time, resumed,
    /// run 20 s more and drained again (`ran_ms` 50 s), then resumed after
    /// hours down: its age and budget count 50 s — each downtime never, the
    /// first run once.
    #[tokio::test]
    async fn twice_resumed_turn_counts_run_time_once() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let at = |secs| now - chrono::Duration::seconds(secs);
        let rows: [(StepKind, serde_json::Value, i64); 5] = [
            (
                StepKind::InputAccepted,
                serde_json::json!({"source": "user"}),
                9000,
            ),
            (StepKind::ModelCall, serde_json::json!({}), 8999),
            (
                StepKind::Suspended,
                serde_json::json!({"reason": "shutdown", "ran_ms": 30_000}),
                8970,
            ),
            (StepKind::ModelCall, serde_json::json!({}), 5000),
            (
                StepKind::Suspended,
                serde_json::json!({"reason": "shutdown", "ran_ms": 50_000}),
                4980,
            ),
        ];
        for (n, (kind, payload, ago)) in rows.into_iter().enumerate() {
            store.step(child, t, kind, None, &payload).await.unwrap();
            store
                .set_step_at(child, t, n as i64 + 1, at(ago))
                .await
                .unwrap();
        }
        agents.tell(resumed(child, t, at(4980))).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((50..=52).contains(&age), "50 s ran, not 9000: {age}");
        let plan = store.resume_plan(child, t).await.unwrap();
        assert_eq!(plan.ran_ms, 50_000, "the plan's bound counts the same");
    }


    /// 178: a child turn whose `suspended` row carries a corrupt `ran_ms`
    /// (`u64::MAX`: only a damaged row) resumes timed on its journal span
    /// (20 s) and the actor lives on; past the store's guard the duration
    /// falls back to zero, never a panic.
    #[tokio::test]
    async fn resume_with_corrupt_ran_ms_does_not_panic() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).subagents.max_runtime_secs = 600;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let (t, now) = (TurnId::new(), Utc::now());
        let at = |secs| now - chrono::Duration::seconds(secs);
        journal_turn(&store, child, t, at(1000), at(990)).await;
        let p = serde_json::json!({"reason": "shutdown", "ran_ms": u64::MAX});
        store
            .step(child, t, StepKind::Suspended, None, &p)
            .await
            .unwrap();
        store.set_step_at(child, t, 3, at(980)).await.unwrap();
        agents.tell(resumed(child, t, at(980))).await.unwrap();
        let (_, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(timed);
        assert!((20..=22).contains(&age), "the 20 s span: {age}");
        assert_eq!(store.resume_plan(child, t).await.unwrap().ran_ms, 20_000);
        assert!(crate::durability::ran_delta(u64::MAX).is_zero());
        assert!(crate::durability::ran_delta(i64::MAX as u64).is_zero());
    }


    /// 178 F2: a timer that fired for an earlier arm (its turn ended as it
    /// fired) never cancels the child's next turn; the current arm's does.
    #[tokio::test]
    async fn stale_runtime_fire_does_not_cancel_the_next_turn() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        let agents = Agents::spawn(a);
        let arm = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.child_turns[&child].arm))
                    .await
                    .unwrap()
            }
        };
        let hit = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.timed_out.contains(&child)))
                    .await
                    .unwrap()
            }
        };
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let first = arm(&agents).await;
        agents.tell(finished(child)).await.unwrap();
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let second = arm(&agents).await;
        assert_ne!(first, second);
        agents.tell(ChildTimedOut(child, first)).await.unwrap();
        assert!(!hit(&agents).await, "a stale fire is ignored");
        agents.tell(ChildTimedOut(child, second)).await.unwrap();
        assert!(hit(&agents).await, "the current arm's fire cancels");
    }


    /// 178 F5: unloading a child (a release, a transfer) drops its turn's
    /// timer entry with the actor, so the child's next turn — after it is
    /// loaded again — is armed instead of finding a stale entry.
    #[tokio::test]
    async fn next_turn_after_unloaded_child_is_capped() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, root, "kid").await;
        // Its turn was timed when the session was unloaded (a release).
        a.child_turns.insert(
            child,
            ChildTurn {
                permit: None,
                timer: None,
                arm: 1,
                started_at: Utc::now(),
            },
        );
        assert!(a.unload_session(child).await);
        assert!(!a.child_turns.contains_key(&child), "gone with the actor");
        // Loaded again (the lazy path a later input takes), its next turn is timed.
        a.session(Some(child), Some((root, "kid")), None, (None, None))
            .await
            .unwrap();
        let agents = Agents::spawn(a);
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, _, _) = child_turn_of(&agents, child).await;
        assert!(present && timed, "the next turn is capped");
    }
