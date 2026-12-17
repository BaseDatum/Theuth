use super::*;


    /// 179 D1: a pause suspends the desk's turn and its child's as a
    /// graceful quit does — `suspended{paused, ran_ms}` first, the actors
    /// stopped — and holds the tree for the un-pause.
    #[tokio::test]
    async fn pause_suspends_the_desk_tree() {
        let (_scratch, mut a) = agents().await;
        Arc::make_mut(&mut a.cfg).durability.drain_secs = 1;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        let now = Utc::now();
        let turns = [(desk, TurnId::new(), 4_000), (child, TurnId::new(), 9_000)];
        for (s, t, ran) in turns {
            // Started a minute ago (a `ran_ms` beyond the journal's span reads as corrupt, 178).
            let ago = now - chrono::Duration::seconds(60);
            journal_turn(&store, s, t, ago, ago).await;
            crate::durability::run_clock::start(s, t, ran);
        }
        let agents = Agents::spawn(a);
        let report = agents.ask(PauseTree { desk }).await.unwrap();
        assert_eq!(
            report.suspended,
            turns.iter().map(|(s, t, _)| (*s, *t)).collect::<Vec<_>>(),
            "desk first"
        );
        for (s, t, ran) in turns {
            let rows = store.suspended_rows(s, t).await.unwrap();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].0, pause::PAUSED);
            assert!(rows[0].1.is_some_and(|ms| ms >= ran), "ran_ms: {rows:?}");
            let plan = store.resume_plan(s, t).await.unwrap();
            assert_eq!(plan.kind, crate::durability::ResumeKind::Suspended);
            assert!(plan.ran_ms >= ran, "the resume continues the run clock");
        }
        let (live, held) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.live(desk).is_some() || a.live(child).is_some(),
                    a.paused.contains_key(&desk),
                )
            }))
            .await
            .unwrap();
        assert!(!live, "no actor left running");
        assert!(held, "the tree is held");
    }


    /// 179 D8: at boot the open turns of a tree whose agent file says
    /// `paused: true` are held — held from the file at construction, not
    /// resumed by the scan, not by a Resume press, not offered as a Resume
    /// item — while another agent's resume.
    #[test]
    fn resume_scan_skips_a_paused_agents_sessions() {
        crate::with_test_registry(resume_scan_skips_a_paused_agents_sessions_body());
    }

    async fn resume_scan_skips_a_paused_agents_sessions_body() {
        let scratch = crate::test_dir("179-scan");
        let dir = scratch.path().to_path_buf();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("nap.md"),
            "---\npaused: true\n---\nNap.\n",
        )
        .unwrap();
        std::fs::write(dir.join("agents").join("ops.md"), "Ops.\n").unwrap();
        let seed = agents_on(dir.clone(), None, false).await;
        let store = seed.store.clone();
        let mut open = Vec::new();
        for agent in ["nap", "ops"] {
            let (desk, child) = (SessionId::new(), SessionId::new());
            store
                .create_session(desk, "m", None, None, None)
                .await
                .unwrap();
            store.set_desk(desk, Some(agent)).await.unwrap();
            store
                .create_session(child, "m", Some(desk), Some("kid"), None)
                .await
                .unwrap();
            for s in [desk, child] {
                let t = TurnId::new();
                journal_turn(&store, s, t, Utc::now(), Utc::now()).await;
                open.push((agent, s, t));
            }
        }
        drop(seed);
        store.close().await;
        // The next boot over the same data dir.
        let mut a = agents_on(dir, None, false).await;
        Arc::make_mut(&mut a.cfg).durability.resume = crate::durability::ResumeMode::Auto;
        let rows = a.open_here().await;
        let (_, native) = a.unpaused_turns(Vec::new(), rows).await;
        a.resume_scan(&native).await;
        for (agent, s, _) in &open {
            assert_eq!(a.sessions.contains_key(s), *agent == "ops", "{agent} {s}");
        }
        let (_, nap, t) = open[0];
        a.resume_turn(nap, t, None, None, None).await;
        assert!(!a.sessions.contains_key(&nap), "a Resume press waits too");
        let agents = Agents::spawn(a);
        let items = agents.ask(OpenTurns(Scope::Here)).await.unwrap();
        assert!(
            items
                .iter()
                .all(|(s, _, _)| open.iter().any(|(ag, o, _)| o == s && *ag == "ops")),
            "no Resume item for a paused agent: {items:?}"
        );
    }


    /// 182 M2a: with paired mesh peers a desk tree's open turn is held at
    /// boot — not resumed by the scan — until the roster lifts the hold after
    /// the first sync; without peers it resumes as before.
    #[test]
    fn boot_resume_waits_for_first_sync() {
        crate::with_test_registry(boot_resume_waits_for_first_sync_body());
    }

    async fn boot_resume_waits_for_first_sync_body() {
        for peers in [true, false] {
            let scratch = crate::test_dir("182-sync-hold");
            let dir = scratch.path().to_path_buf();
            std::fs::create_dir_all(dir.join("agents")).unwrap();
            std::fs::write(dir.join("agents").join("ops.md"), "Ops.\n").unwrap();
            if peers {
                let pool = sqlx::sqlite::SqlitePoolOptions::new()
                    .connect_with(
                        sqlx::sqlite::SqliteConnectOptions::new()
                            .filename(dir.join(mesh::DB))
                            .create_if_missing(true),
                    )
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE peers (id TEXT PRIMARY KEY)")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO peers (id) VALUES ('peer-b')")
                    .execute(&pool)
                    .await
                    .unwrap();
                pool.close().await;
            }
            let seed = agents_on(dir.clone(), None, false).await;
            let store = seed.store.clone();
            let desk = SessionId::new();
            store
                .create_session(desk, "m", None, None, None)
                .await
                .unwrap();
            store.set_desk(desk, Some("ops")).await.unwrap();
            let t = TurnId::new();
            journal_turn(&store, desk, t, Utc::now(), Utc::now()).await;
            drop(seed);
            store.close().await;
            let mut a = agents_on(dir, None, false).await;
            Arc::make_mut(&mut a.cfg).durability.resume = crate::durability::ResumeMode::Auto;
            assert_eq!(
                a.paused.contains_key(&desk),
                peers,
                "held at boot iff the mesh has peers"
            );
            let rows = a.open_here().await;
            let (_, native) = a.unpaused_turns(Vec::new(), rows).await;
            a.resume_scan(&native).await;
            assert_eq!(
                a.sessions.contains_key(&desk),
                !peers,
                "peers={peers}: resumed by the scan"
            );
            if peers {
                let agents = Agents::spawn(a);
                let report = agents.ask(ResumeTree { desk }).await.unwrap();
                assert_eq!(
                    report.resumed,
                    vec![(desk, t)],
                    "the roster's lift after the first sync resumes it"
                );
            }
        }
    }


    /// 179 D2: un-pausing resumes every open turn of the tree, desk first,
    /// through the normal resume path; each plan carries the run time the
    /// pause measured (178: a child's cap continues, it does not restart).
    #[tokio::test]
    async fn unpause_resumes_the_tree_with_remaining_caps() {
        use crate::durability::StepKind;
        let (_scratch, mut a) = agents().await;
        let store = a.store.clone();
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        let now = Utc::now();
        let turns = [(desk, TurnId::new()), (child, TurnId::new())];
        for (s, t) in turns {
            journal_turn(
                &store,
                s,
                t,
                now - chrono::Duration::seconds(3600),
                now - chrono::Duration::seconds(3570),
            )
            .await;
            let p = serde_json::json!({"reason": "paused", "ran_ms": 30_000});
            store
                .step(s, t, StepKind::Suspended, None, &p)
                .await
                .unwrap();
            store
                .set_step_at(s, t, 3, now - chrono::Duration::seconds(3540))
                .await
                .unwrap();
            // The plan the resume runs on: the pause's run time, never the hour paused.
            assert_eq!(store.resume_plan(s, t).await.unwrap().ran_ms, 30_000);
        }
        // As the pause left it: no actors, the tree held.
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        let mut rx = tap(&a.rt).await;
        let agents = Agents::spawn(a);
        let report = agents.ask(ResumeTree { desk }).await.unwrap();
        assert_eq!(report.resumed, turns.to_vec(), "desk first");
        // Both turns run again from their journal (in whatever order they publish).
        let mut seen = std::collections::HashSet::new();
        while seen.len() < turns.len() {
            if let AgentEvent::TurnResumed { session, turn, .. } = next_event(&mut rx, |e| {
                matches!(e, AgentEvent::TurnResumed { session, turn, .. } if turns.contains(&(*session, *turn)))
            })
            .await
            {
                seen.insert((session, turn));
            }
        }
        let (loaded, held) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&desk) && a.sessions.contains_key(&child),
                    a.paused.contains_key(&desk),
                )
            }))
            .await
            .unwrap();
        assert!(loaded && !held, "resumed, hold lifted");
    }


    /// 179 D6: a harness input to a paused tree (a child's result, a
    /// reminder, a notice) starts no turn and gets no actor; it is held in
    /// order and routed once the tree resumes.
    #[tokio::test]
    async fn input_to_a_suspended_session_is_held_until_resume() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        for (to, text) in [(desk, "notice"), (child, "result")] {
            a.inject(
                to,
                "session:x",
                text.into(),
                format!("<message from=\"session:x\">{text}</message>"),
                None,
            )
            .await;
        }
        assert!(
            !a.sessions.contains_key(&desk) && !a.sessions.contains_key(&child),
            "no actor, no turn"
        );
        let held: Vec<SessionId> = a.paused[&desk].iter().map(|(s, _)| *s).collect();
        assert_eq!(held, [desk, child], "arrival order");
        let agents = Agents::spawn(a);
        let report = agents.ask(ResumeTree { desk }).await.unwrap();
        assert_eq!(report.replayed, 2);
        let loaded = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.sessions.contains_key(&desk),
                    a.sessions.contains_key(&child),
                    a.paused.is_empty(),
                )
            }))
            .await
            .unwrap();
        assert_eq!(loaded, (true, true, true), "routed after the resume");
    }


    /// 179 D6: a person's text to a paused agent's session is refused with
    /// words the UI shows — never held where a restart would lose it.
    #[tokio::test]
    async fn human_input_to_a_paused_agent_is_refused() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.store.set_desk(desk, Some("nap")).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.unload_session(desk).await;
        a.unload_session(child).await;
        a.paused.insert(desk, Vec::new());
        for s in [desk, child] {
            let e = a
                .human_input(
                    Some(s),
                    None,
                    "hello".into(),
                    Vec::new(),
                    None,
                    Delivery::Steer,
                    Some(crate::InputOrigin::User),
                )
                .await
                .unwrap_err();
            assert_eq!(e, "nap is paused — un-pause it to send");
        }
        assert!(a.paused[&desk].is_empty(), "nothing held");
        assert!(!a.sessions.contains_key(&desk), "no actor");
        a.paused.remove(&desk);
        assert!(
            a.human_input(
                Some(desk),
                None,
                "hello".into(),
                Vec::new(),
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await
            .is_ok(),
            "un-paused: accepted"
        );
    }


    /// 179 MUST-FIX 2: a pause stops the tree's reminder timers (the rows
    /// stay) and the un-pause arms them again.
    #[test]
    fn unpause_rearms_the_trees_reminders() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents().await;
            let jobs = jobs_on(&a.rt);
            let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
            let far = Utc::now().timestamp() + 600;
            a.store
                .insert_reminder(&crate::store::ReminderRow {
                    id: "r1".into(),
                    session: desk,
                    message: "x".into(),
                    set_at: far - 600,
                    fires_at: far,
                    seconds: 600,
                })
                .await
                .unwrap();
            a.rearm_reminders_for(Some(desk)).await;
            let wait_for = |want: usize| {
                let jobs = jobs.clone();
                async move {
                    for _ in 0..100 {
                        if armed_of(&jobs, desk).await.len() == want {
                            return true;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    false
                }
            };
            assert!(wait_for(1).await, "armed before the pause");
            let agents = Agents::spawn(a);
            agents.ask(PauseTree { desk }).await.unwrap();
            assert!(wait_for(0).await, "the pause stops the timer");
            agents.ask(ResumeTree { desk }).await.unwrap();
            assert!(wait_for(1).await, "the un-pause arms it again");
            assert_eq!(armed_of(&jobs, desk).await, ["r1"]);
        });
    }


    /// 179 SHOULD-FIX 7: an ACP child cut by the pause keeps its journal
    /// turn open (its cancel hands the paused parent nothing) and is
    /// re-prompted on the un-pause.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn paused_acp_child_resumes_on_unpause() {
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(1).await;
        let report = agents.ask(PauseTree { desk: p }).await.unwrap();
        assert!(report.suspended.iter().any(|(s, _)| *s == c), "{report:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            store.open_turn(c).await.unwrap().is_some(),
            "journal left open"
        );
        assert!(
            store.peer_records(p, None, 10).await.unwrap().is_empty(),
            "no `[child turn cancelled]` for the paused parent"
        );
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "end_turn")
        })
        .await;
        assert_eq!(prompts(&scratch), 2, "re-prompted once");
    }


    /// 179 MUST-FIX 1: an un-pause sent while the pause still drains waits
    /// for the stop, then resumes the suspended turn — never skipping the
    /// draining actor as live and leaving the turn unheld.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn unpause_during_the_pause_drain_resumes_after_the_stop() {
        let _flag = drain::DRAIN_FLAG.lock().await;
        drain::reset_draining();
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(1).await;
        let t0 = Instant::now();
        agents.tell(PauseTree { desk: p }).await.unwrap();
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(
            t0.elapsed() >= Duration::from_millis(1500),
            "answered after the drain: {:?}",
            t0.elapsed()
        );
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "end_turn")
        })
        .await;
        assert_eq!(prompts(&scratch), 2);
        // The supervisor closes the ACP journal turn off the same event.
        assert!(journal_closes(&store, c).await, "the turn ended");
        let (live, held) = agents
            .ask(With(move |a: &mut Agents| {
                (a.live(c).is_some(), a.paused.contains_key(&p))
            }))
            .await
            .unwrap();
        assert!(live && !held, "the resumed actor is kept, the hold lifted");
    }


    /// 179 PAUSE3: the cut marker of a child the pause stopped (whose own
    /// `cancelled` end never came) goes with its re-prompt; the next real
    /// cancel is a turn end — journal closed, parent told, cap released.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_cancel_after_unpause_is_not_swallowed() {
        let _flag = drain::DRAIN_FLAG.lock().await;
        drain::reset_draining();
        let (scratch, agents, store, p, c, mut rx) = acp_mid_turn(2).await;
        agents.ask(PauseTree { desk: p }).await.unwrap();
        let report = agents.ask(ResumeTree { desk: p }).await.unwrap();
        assert!(report.resumed.iter().any(|(s, _)| *s == c), "{report:?}");
        let AgentEvent::TurnStarted { turn, .. } = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == c),
        )
        .await
        else {
            unreachable!()
        };
        // The child's `PeerTurnFinished` goes to the registered supervisor
        // (none in a unit test); its text is seeded as the native tests do.
        agents
            .ask(With(move |a: &mut Agents| {
                a.turn_text.insert((c, turn), "partial".into());
            }))
            .await
            .unwrap();
        for _ in 0..200 {
            if prompts(&scratch) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(prompts(&scratch), 2, "re-prompted, hanging");
        agents
            .ask(Cancel {
                session: c,
                keep: None,
                scope: CancelScope::Root,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        next_event(&mut rx, |e| {
            matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                if *session == c && stop_reason == "cancelled")
        })
        .await;
        assert!(journal_closes(&store, c).await, "the journal turn closed");
        // Recorded for the parent as a cancelled result (an idle parent with
        // no tool registry never consumes it).
        let mut told = Vec::new();
        for _ in 0..200 {
            told = store.peer_records(p, None, 10).await.unwrap();
            if !told.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            told.iter()
                .any(|r| r.from == format!("session:{c}")
                    && r.text.contains("[child turn cancelled]")),
            "the parent is told: {told:?}"
        );
        let (present, timed, permit, _) = child_turn_of(&agents, c).await;
        assert!(
            !present && !timed && !permit,
            "cap timer and permit released"
        );
    }
