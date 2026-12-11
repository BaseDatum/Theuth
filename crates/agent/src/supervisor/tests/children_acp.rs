use super::*;


    /// 178 W6: a child turn that ended in an error, a cancel or with nothing
    /// said reaches its parent with a line saying so; a good one does not.
    #[tokio::test]
    async fn hand_off_prefixes_error_cancelled_and_empty_results() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, _) = in_turn(&mut a).await;
        let child = kid(&mut a, p, "kid").await;
        let cases = [
            (
                "error",
                Some("provider said 503\nretry later"),
                "half",
                "[child turn ended: error — provider said 503]\nhalf",
            ),
            (
                "error",
                None,
                "",
                "[child turn ended: error — unknown error]\n",
            ),
            ("cancelled", None, "part", "[child turn cancelled]\npart"),
            (
                "end_turn",
                None,
                "  ",
                "[child turn ended with no reply]\n  ",
            ),
            ("end_turn", None, "fine", "fine"),
        ];
        for (stop, error, text, want) in cases {
            let ct = TurnId::new();
            child_turn(&mut a, child, ct, true);
            a.turn_text.insert((child, ct), text.into());
            if let Some(e) = error {
                a.child_errors.insert((child, ct), e.into());
            }
            a.child_finished(child, ct, stop).await;
            let got = a
                .store
                .peer_records(p, None, 1)
                .await
                .unwrap()
                .remove(0)
                .text;
            assert_eq!(got, want, "{stop}");
        }
        assert!(a.child_errors.is_empty(), "consumed with the result");
    }


    /// 178 W8: a queued child archived before its permit came never returns
    /// a result — the parent's `child_result` row on it goes, and the parent
    /// is told once.
    #[tokio::test]
    async fn drop_queued_clears_the_child_result_wait() {
        let (_scratch, a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let mut rx = tap(&rt).await;
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents
            .ask(SpawnChild {
                call_id: "c-x".into(),
                ..spawn(p, "x", "first")
            })
            .await
            .unwrap();
        let (_, y, queued) = agents
            .ask(SpawnChild {
                call_id: "c-y".into(),
                ..spawn(p, "y", "second")
            })
            .await
            .unwrap();
        assert!(queued.is_some(), "y waits for x's slot");
        let on_y = |rows: Vec<WaitRow>| rows.iter().any(|w| w.target == y.to_string());
        assert!(on_y(store.child_waits(Scope::Here).await.unwrap()));
        agents
            .ask(ArchiveSession {
                session: y,
                archived: true,
            })
            .await
            .unwrap();
        assert!(!on_y(store.child_waits(Scope::Here).await.unwrap()));
        let e = next_event(&mut rx, |e| {
            matches!(e, AgentEvent::MessageDelivered { session, from, .. }
                if *session == p && *from == format!("session:{y}"))
        })
        .await;
        let AgentEvent::MessageDelivered { text, .. } = e else {
            unreachable!()
        };
        assert!(
            text.contains("before it started; no result will come"),
            "{text}"
        );
    }


    /// 178 W8: deleting a child clears its parent's `child_result` row and
    /// tells the parent once.
    #[tokio::test]
    async fn deleted_child_clears_the_parent_wait() {
        let (_scratch, mut a) = agents_with(true).await;
        let (rt, store) = (a.rt.clone(), a.store.clone());
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, p, "gone").await;
        child_waits::child_spawned(&mut a, p, child, "call-g", None).await;
        let mut rx = tap(&rt).await;
        let agents = Agents::spawn(a);
        agents.ask(DeleteSession { session: child }).await.unwrap();
        assert!(store.child_waits(Scope::Here).await.unwrap().is_empty());
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::MessageDelivered { session, .. } if *session == p),
        )
        .await;
        let AgentEvent::MessageDelivered { text, .. } = e else {
            unreachable!()
        };
        assert!(text.starts_with("`gone` (session:"), "{text}");
        assert!(text.contains("was deleted; no result will come"), "{text}");
    }


    /// 109 LIVE: a respawned ACP child counts as running from the moment its
    /// handoff prompt is on the wire. `Respawn` goes through the ordinary
    /// `start` → `open` path, whose `TurnStarted` the supervisor already
    /// reads — so the child is `Running`, timed like a follow-up turn, and
    /// `Idle` again when the prompt returns. (The boot trigger's own gate is
    /// `acp_resume::tests::respawn_decision_table`; it only accepts a local
    /// harness, which no test can dial, so the actor is told directly here.)
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn respawned_acp_child_counts_as_running() {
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
        let state = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                let rows = agents.ask(ListAgents { session: p }).await.unwrap();
                let row = rows.into_iter().find(|r| r.id == e1).unwrap();
                (row.state, row.started_at.is_some())
            }
        };
        assert_eq!(state(&agents).await, (AgentState::Idle, false));

        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        actor.tell(crate::acp_child::Respawn(4000)).await.unwrap();
        let (id, text) = fake.prompt().await;
        assert!(text.starts_with("<resume_handoff>\n"), "{text}");
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnStarted { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(state(&agents).await, (AgentState::Running, true));
        let timed = agents
            .ask(With(move |a: &mut Agents| {
                a.child_turns[&e1].timer.is_some()
            }))
            .await
            .unwrap();
        assert!(timed, "timed like any follow-up ACP turn");

        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(state(&agents).await, (AgentState::Idle, false));
    }


    /// 176 A1/A2: an idle local harness child past the threshold is parked
    /// — its process gone, the parent still sees it idle — and the next
    /// input resumes it with `session/load` and is answered.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn idle_acp_child_parks_and_resumes() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp.sh");
        std::fs::write(
            &script,
            FAKE_ACP.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let answered = |c: SessionId| {
            move |e: &AgentEvent| {
                matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. }
                    if *session == c && stop_reason == "end_turn")
            }
        };
        let (_, c, _) = agents
            .ask(SpawnChild {
                agent: Some("fake".into()),
                cwd: Some(dir.clone()),
                ..spawn(p, "c", "ping")
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
        let pids = || {
            std::fs::read_to_string(dir.join("pids"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let first = pids();
        assert_eq!(first.len(), 1, "{first:?}");

        // Swept until parked: a probe may time out under a loaded suite (the
        // live sweep simply retries a minute later).
        let parked = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| {
                        (a.live(c).is_some(), a.parked.contains_key(&c))
                    }))
                    .await
                    .unwrap()
            }
        };
        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            if parked(&agents).await == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let alive = |pid: &str| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let t0 = Instant::now();
        while alive(&first[0]) {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "harness still running"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rows = agents.ask(ListAgents { session: p }).await.unwrap();
        let row = rows.into_iter().find(|r| r.id == c).unwrap();
        assert_eq!(row.state, AgentState::Idle, "parked reads idle, not failed");

        agents
            .ask(SendInput {
                channel: None,
                session: Some(c),
                text: "again".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
        assert_eq!(pids().len(), 2, "a second harness process");
        let methods = std::fs::read_to_string(dir.join("methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "initialize",
                "session/load",
                "session/prompt"
            ]
        );
        let parked = agents
            .ask(With(move |a: &mut Agents| a.parked.contains_key(&c)))
            .await
            .unwrap();
        assert!(!parked, "the resume took the park");

        // 176 R1: an input that arrives while a park round is in flight is
        // held and replayed — into the live child, or into the resume when
        // the child parked — never told into a stopping mailbox.
        agents.tell(ParkIdle(Duration::ZERO)).await.unwrap();
        agents
            .ask(SendInput {
                channel: None,
                session: Some(c),
                text: "during the round".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(&mut rx, answered(c)).await;
    }


    /// 176 R1: a park round never holds this mailbox. With the child's
    /// mailbox stuck on a `set_config_option` its harness has not answered,
    /// the round waits on the probe while `GetCompactStyle` answers at once.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn park_round_runs_off_the_mailbox() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        let options = crate::acp_child::tests::omp_options;
        fake.handshake(options("anthropic/claude-opus-4-8"), None)
            .await;
        let (id, _) = fake.prompt().await;
        fake.end_turn(&id);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        let set = tokio::spawn(async move {
            actor
                .ask(crate::acp_child::SetOption {
                    config_id: "model".into(),
                    value: "openai/gpt-5.4".into(),
                })
                .await
                .is_ok()
        });
        let (option, ..) = fake.set_option().await;
        agents.tell(ParkIdle(Duration::ZERO)).await.unwrap();
        let in_flight = |agents: &ActorRef<Agents>| {
            let agents = agents.clone();
            async move {
                agents
                    .ask(With(move |a: &mut Agents| a.parking.contains_key(&e1)))
                    .await
                    .unwrap()
            }
        };
        // The child stays stuck for over a second; the supervisor answers
        // throughout.
        for _ in 0..3 {
            let t0 = Instant::now();
            agents.ask(GetCompactStyle).await.unwrap();
            let took = t0.elapsed();
            assert!(took < Duration::from_millis(100), "{took:?}");
            assert!(in_flight(&agents).await, "the round waits on the probe");
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        fake.respond(
            &option,
            agent_client_protocol::v1::schema::SetSessionConfigOptionResponse::new(options(
                "openai/gpt-5.4",
            )),
        );
        assert!(set.await.unwrap());
        let t0 = Instant::now();
        while in_flight(&agents).await {
            assert!(t0.elapsed() < Duration::from_secs(10), "round never ended");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let live = agents
            .ask(With(move |a: &mut Agents| a.live(e1).is_some()))
            .await
            .unwrap();
        assert!(live, "a dialled node child is never parked");
    }


    /// After a turn ends and an external-harness root session is parked idle,
    /// `HarnessOptions` returns the cached options (including `model`) and
    /// `SetHarnessOption` records the pick cleanly instead of failing with
    /// `harness process not running`. A never-connected external-harness
    /// session returns an empty option list rather than an error.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn parked_harness_options_read_and_set_succeed() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp-opts.sh");
        std::fs::write(
            &script,
            FAKE_ACP_OPTIONS.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        // A never-connected external-harness session row returns an empty list, not an error.
        let cold = SessionId::new();
        store
            .create_session(cold, "fake", None, None, None)
            .await
            .unwrap();
        store.set_acp(cold, "fake", Some(&dir), &[]).await.unwrap();
        let cold_opts = agents
            .ask(HarnessOptions { session: cold })
            .await
            .expect("never-connected harness_options must not error");
        assert!(cold_opts.is_empty(), "{cold_opts:?}");

        // Open a root external-harness session, complete one turn, then park it.
        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("fake".into()),
                    cwd: Some(dir.display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let s = open.session;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "ping".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            let state = agents
                .ask(With(move |a: &mut Agents| {
                    (a.live(s).is_some(), a.parked.contains_key(&s))
                }))
                .await
                .unwrap();
            if state == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Reading options on the parked session succeeds and includes `model`.
        let opts = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("harness_options on parked session must succeed");
        let model_opt = opts
            .iter()
            .find(|o| o.id == "model" || o.category.as_deref() == Some("model"))
            .expect("cached options must include model");
        assert_eq!(model_opt.current, "model-a");
        assert_eq!(
            model_opt
                .options
                .iter()
                .map(|v| v.value.as_str())
                .collect::<Vec<_>>(),
            ["model-a", "model-b"]
        );

        // Unlisted values are still refused with the cached list.
        assert!(
            agents
                .ask(SetHarnessOption {
                    session: s,
                    config_id: "model".into(),
                    value: "nope".into(),
                })
                .await
                .is_err()
        );

        // Setting model to `model-b` while parked succeeds, persists, and updates cached view.
        let res = agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "model".into(),
                value: "model-b".into(),
            })
            .await
            .expect("set_harness_option on parked session must succeed");
        assert!(!res.pending);
        let updated_model = res
            .options
            .iter()
            .find(|o| o.id == "model")
            .expect("returned options include model");
        assert_eq!(updated_model.current, "model-b");
        assert_eq!(
            store
                .session(s)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("model-b")
        );

        let after = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("harness_options after parked set must succeed");
        assert_eq!(
            after.iter().find(|o| o.id == "model").unwrap().current,
            "model-b"
        );
    }


    /// A model/effort option recorded while a root external-harness session is
    /// parked is applied via `session/set_config_option` on the resumed
    /// harness BEFORE the next `session/prompt` runs.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn parked_harness_option_applied_before_next_prompt_on_resume() {
        let (scratch, a) = agents().await;
        let dir = scratch.path().to_path_buf();
        let script = dir.join("fake-acp-opts.sh");
        std::fs::write(
            &script,
            FAKE_ACP_OPTIONS.replace("$DIR", &dir.display().to_string()),
        )
        .unwrap();
        let yaml = format!(
            "fake:\n  command: /bin/sh\n  args: [\"{}\"]\n  mcp: false\n  skills: false\n",
            script.display()
        );
        acp::save(&a.rt.data_dir, &serde_yaml::from_str(&yaml).unwrap()).unwrap();
        let rt = a.rt.clone();
        let agents = Agents::spawn(a);
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        let open = agents
            .ask(CreateSession {
                options: CreateSessionOptions {
                    harness: Some("fake".into()),
                    cwd: Some(dir.display().to_string()),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap();
        let s = open.session;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "first".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let t0 = Instant::now();
        loop {
            agents.ask(ParkIdle(Duration::ZERO)).await.unwrap();
            let state = agents
                .ask(With(move |a: &mut Agents| {
                    (a.live(s).is_some(), a.parked.contains_key(&s))
                }))
                .await
                .unwrap();
            if state == (false, true) {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(30), "never parked");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Record effort first, then model, while parked; model must still be
        // applied before effort and both before the next prompt.
        agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "effort".into(),
                value: "high".into(),
            })
            .await
            .expect("parked effort set must succeed");
        agents
            .ask(SetHarnessOption {
                session: s,
                config_id: "model".into(),
                value: "model-b".into(),
            })
            .await
            .expect("parked model set must succeed");

        // Next turn resumes the parked harness via `session/load`.
        agents
            .ask(SendInput {
                channel: None,
                session: Some(s),
                text: "second".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, stop_reason, .. } if *session == s && stop_reason == "end_turn"),
        )
        .await;

        let methods = std::fs::read_to_string(dir.join("methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            [
                "initialize",
                "session/new",
                "session/prompt",
                "initialize",
                "session/load",
                "session/set_config_option:model=model-b",
                "session/set_config_option:thinking=high",
                "session/prompt",
            ]
        );
        let live_opts = agents
            .ask(HarnessOptions { session: s })
            .await
            .expect("live harness_options after resume");
        assert_eq!(
            live_opts.iter().find(|o| o.id == "model").unwrap().current,
            "model-b"
        );
        assert_eq!(
            live_opts
                .iter()
                .find(|o| o.id == "thinking")
                .unwrap()
                .current,
            "high"
        );
    }
