use super::*;


    /// T4: the pools are separate — with the one native slot taken, a node
    /// child starts at once from the external pool; with the one external
    /// slot taken, a second node child queues while a native spawn still
    /// starts.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn native_and_external_pools_are_separate() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let (agents, p) = rooted(a).await;
        let (_, _x, _) = agents.ask(spawn(p, "x", "native")).await.unwrap();
        let (_, _, queued) = agents
            .ask(spawn_on(p, "box", "e1", "remote one"))
            .await
            .unwrap();
        assert!(queued.is_none(), "the native pool being full is irrelevant");
        fake.handshake(Vec::new(), None).await;
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "remote one", "the brief reached the harness");
        let (_, e2, queued) = agents
            .ask(spawn_on(p, "box", "e2", "remote two"))
            .await
            .unwrap();
        let notice = queued.expect("the one external slot is held");
        assert!(notice.starts_with("Queued: all 1 external child slots of this orchestrator are busy (running: e1 since "), "{notice}");
        let (ext_free, nat_free, e2_queued) = agents
            .ask(With(move |a: &mut Agents| {
                let pools = &a.pools[&p];
                (
                    pools.external.available_permits(),
                    pools.native.available_permits(),
                    a.queued.contains_key(&e2),
                )
            }))
            .await
            .unwrap();
        assert_eq!((ext_free, nat_free, e2_queued), (0, 0, true));
        // The native pool frees: a native spawn starts although external is full.
        agents.tell(finished(_x)).await.unwrap();
        let (_, _, queued) = agents.ask(spawn(p, "z", "native two")).await.unwrap();
        assert!(
            queued.is_none(),
            "native spawns never wait on the external pool"
        );
    }


    /// T6 (D6): a node harness that drops mid-prompt ends the spawn turn as
    /// `error`, and the supervisor — bus-subscribed here, as in production —
    /// releases the external permit with the turn.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn harness_exit_releases_the_external_permit() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        // Subscribed first: the bus tells subscribers in registration order,
        // so the supervisor has handled an event before the tap sees it.
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;
        let (_, e1, queued) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        assert!(queued.is_none());
        fake.handshake(Vec::new(), None).await;
        let (_, text) = fake.prompt().await;
        assert_eq!(text, "go");
        let held = agents
            .ask(With(move |a: &mut Agents| {
                a.pools[&p].external.available_permits()
            }))
            .await
            .unwrap();
        assert_eq!(held, 0, "the spawn turn holds the external permit");
        // The harness goes away with the prompt in flight.
        drop(fake);
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert!(
            matches!(e, AgentEvent::TurnFinished { stop_reason, .. } if stop_reason == "error")
        );
        // The bus delivered the same event to the supervisor before this ask.
        let (free, turn) = agents
            .ask(With(move |a: &mut Agents| {
                (
                    a.pools[&p].external.available_permits(),
                    a.child_turns.contains_key(&e1),
                )
            }))
            .await
            .unwrap();
        assert_eq!((free, turn), (1, false), "permit released with the turn");
    }


    /// A node child's `agent` and `model` columns hold the node's name (the harness convention), and a native
    /// node reports no model select — so without the spawn's own `model` recorded as the child's `harness_model`
    /// nothing names the model it runs, and every surface falls back to the node name. The spawn's model lands
    /// in the row and as `HarnessModelChanged`; the node name stays in `agent` only.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn node_child_without_a_reported_model_records_the_requested_one() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;
        let mut m = spawn_on(p, "box", "e1", "go");
        m.model = Some("anthropic/claude-opus-5-5".into());
        let (_, e1, _) = agents.ask(m).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::HarnessModelChanged { session, .. } if *session == e1),
        )
        .await;
        assert!(
            matches!(&e, AgentEvent::HarnessModelChanged { model, .. } if model == "anthropic/claude-opus-5-5"),
            "{e:?}"
        );
        let row = store.session(e1).await.unwrap().unwrap();
        assert_eq!(
            row.harness_model.as_deref(),
            Some("anthropic/claude-opus-5-5")
        );
        assert_eq!(row.agent.as_deref(), Some("box"));
    }


    /// A node's native session advertises its model as a `model` select; picking another model on the
    /// child is a `session/set_config_option` to the node (it owns the session), not a refusal here. The
    /// node's answer is what the row records (`harness_model`, `HarnessModelChanged`), and the reply names
    /// the new model even when only the node's catalog knows it.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn set_model_on_a_node_child_is_sent_to_the_node_and_recorded() {
        fn model_select(
            current: &str,
        ) -> Vec<agent_client_protocol::v1::schema::SessionConfigOption> {
            serde_json::from_value(serde_json::json!([{
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": current,
                "options": [
                    {"value": "anthropic/claude-opus-5-5", "name": "Opus 5.5"},
                    {"value": "anthropic/claude-sonnet-5-5", "name": "Sonnet 5.5"},
                    {"value": "node-only/model-x", "name": "Model X"},
                ],
            }]))
            .unwrap()
        }
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let store = a.store.clone();
        let (agents, p) = rooted(a).await;
        let mut rx = tap(&rt).await;
        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "go")).await.unwrap();
        fake.handshake(model_select("anthropic/claude-opus-5-5"), None)
            .await;
        // The brief's turn ends first: a switch mid-turn would only be queued.
        let (turn, _) = fake.prompt().await;
        fake.end_turn(&turn);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        assert_eq!(
            store
                .session(e1)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("anthropic/claude-opus-5-5"),
            "the node's own model select is the child's model"
        );

        for new in ["anthropic/claude-sonnet-5-5", "node-only/model-x"] {
            let ask = tokio::spawn({
                let agents = agents.clone();
                async move {
                    agents
                        .ask(SetModel {
                            session: Some(e1),
                            model: new.into(),
                            manual: true,
                        })
                        .await
                }
            });
            let (id, key, value) = fake.set_option().await;
            assert_eq!(
                (key.as_str(), value.as_str()),
                ("model", new),
                "what the node received"
            );
            fake.respond(
                &id,
                agent_client_protocol::v1::schema::SetSessionConfigOptionResponse::new(
                    model_select(new),
                ),
            );
            let info = ask.await.unwrap().expect("the node accepted it");
            assert_eq!(info.id, new);
            let e = next_event(
                &mut rx,
                |e| matches!(e, AgentEvent::HarnessModelChanged { session, .. } if *session == e1),
            )
            .await;
            assert!(
                matches!(&e, AgentEvent::HarnessModelChanged { model, .. } if model == new),
                "{e:?}"
            );
            let row = store.session(e1).await.unwrap().unwrap();
            assert_eq!(row.harness_model.as_deref(), Some(new));
            assert_eq!(
                row.agent.as_deref(),
                Some("box"),
                "the node name stays in `agent`"
            );
        }

        // A node that refuses is not pretended to have switched.
        let ask = tokio::spawn({
            let agents = agents.clone();
            async move {
                agents
                    .ask(SetModel {
                        session: Some(e1),
                        model: "anthropic/claude-opus-5-5".into(),
                        manual: true,
                    })
                    .await
            }
        });
        let (id, _, _) = fake.set_option().await;
        fake.send(serde_json::json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "no key for anthropic on box"}}));
        let err = ask.await.unwrap().expect_err("the refusal comes back");
        assert!(
            format!("{err:?}").contains("no key for anthropic on box"),
            "{err:?}"
        );
        assert_eq!(
            store
                .session(e1)
                .await
                .unwrap()
                .unwrap()
                .harness_model
                .as_deref(),
            Some("node-only/model-x"),
            "a refused switch leaves the row as it was"
        );
    }


    /// 141 §5.4: a watch-only row is never driven — `session()` (the one
    /// choke point behind send_input/steer/undo/compact/resume) refuses it
    /// with [`OBSERVED`]; it is not a peer (`resolve`, `enqueue_peer`); the
    /// directory lists it `send: false`; the roster state follows the
    /// harness's state; a repeat announce is the same row.
    #[tokio::test]
    async fn observed_rows_are_refused_as_targets_and_listed_watch_only() {
        let (_scratch, mut a) = agents_with(true).await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let acp = SessionId::new();
        a.store
            .create_session(acp, "omp", Some(root), Some("omp"), None)
            .await
            .unwrap();
        let mut up =
            crate::store::ObservedUpsert::new(acp, crate::ObservedSource::OmpTask, "ReadA");
        up.name = Some("ReadA");
        up.state = Some(ObservedState::Running);
        let (child, created) = a.store.upsert_observed(up).await.unwrap();
        assert!(created);
        let err = match a.session(Some(child), None, None, (None, None)).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("watch-only rows are never driven"),
        };
        assert_eq!(err, OBSERVED);
        assert!(!a.sessions.contains_key(&child), "no actor was spawned");
        let err = match a.resolve(root, &format!("session:{child}")).await {
            Err(e) => e,
            Ok(_) => panic!("not a peer"),
        };
        assert!(err.ends_with(OBSERVED_PEER), "{err}");
        let rows = a.directory(root).await.unwrap();
        let row = rows
            .iter()
            .find(|r| r.address == format!("session:{child}"))
            .expect("listed");
        assert!(!row.send && !row.reply, "{row:?}");
        let infos = a.view().agents(root).await;
        let info = infos.iter().find(|i| i.id == child).expect("in the tree");
        assert_eq!(info.state, AgentState::Running, "{info:?}");
        assert_eq!(info.kind, SessionKind::Observed);
        assert_eq!(
            info.observed.as_ref().map(|o| o.external.as_str()),
            Some("ReadA")
        );
        assert_eq!(info.parent, acp);
        // Engine restart with the harness gone: lost contact, published.
        let rt = a.rt.clone();
        let mut rx = tap(&rt).await;
        a.mark_observed_lost().await;
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { child: c, .. } if *c == child),
        )
        .await;
        let AgentEvent::ObservedChildChanged { observed, .. } = e else {
            unreachable!()
        };
        assert_eq!(observed.state, ObservedState::Unknown);
        assert_eq!(observed.stop.as_deref(), Some("lost contact"));
        let infos = a.view().agents(root).await;
        let info = infos.iter().find(|i| i.id == child).unwrap();
        assert_eq!(
            info.state,
            AgentState::Idle,
            "unknown shows idle, labelled by the UI"
        );
    }


    /// 141 §7.7: `Cancel` on a watch-only child (no actor of its own) is
    /// forwarded to the harness actor that runs it; with
    /// `capabilities.cancel` that is a `session/cancel` on the child's own
    /// id. The parent's turn is untouched.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn cancel_of_an_observed_child_is_forwarded_to_its_harness() {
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
        let actor = agents
            .ask(With(move |a: &mut Agents| match &a.sessions[&e1].actor {
                LiveActor::Acp(a) => a.clone(),
                LiveActor::Native(_) => unreachable!(),
            }))
            .await
            .unwrap();
        let mut ann = acp::ChildAnnounce::new(acp::ChildSource::Rfd, "sess_child_1");
        ann.title = Some("Reader".into());
        ann.can_cancel = Some(true);
        ann.state = Some(acp::ChildState::Running);
        actor.tell(acp::Update::Subagent(ann)).await.unwrap();
        let e = next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::ObservedChildChanged { parent, .. } if *parent == e1),
        )
        .await;
        let AgentEvent::ObservedChildChanged { child, .. } = e else {
            unreachable!()
        };
        agents
            .tell(Cancel {
                session: child,
                scope: CancelScope::Root,
                keep: None,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        assert_eq!(m["params"]["sessionId"], "sess_child_1", "{m}");
        // `Tree` on the harness session reaches the cancellable child too.
        agents
            .tell(Cancel {
                session: e1,
                scope: CancelScope::Tree,
                keep: None,
                reason: crate::CancelReason::Stop,
                hold_queue: false,
            })
            .await
            .unwrap();
        let m = fake.next().await;
        assert_eq!(m["method"], "session/cancel", "{m}");
        assert_eq!(m["params"]["sessionId"], "sess_child_1", "{m}");
    }


    /// T7: pools are per orchestrator tree — a queued child in tree A does
    /// not delay a spawn in tree B, and a session in tree B draws its
    /// bounded turns' permits from B's native pool, never A's.
    #[tokio::test]
    async fn pools_are_per_orchestrator_tree() {
        let (_scratch, mut a) = agents().await;
        let (p1, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let (p2, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        let (_, _a1, _) = agents.ask(spawn(p1, "a1", "one")).await.unwrap();
        let (_, a2, queued) = agents.ask(spawn(p1, "a2", "two")).await.unwrap();
        assert!(queued.is_some(), "tree A is full");
        let (_, b1, queued) = agents.ask(spawn(p2, "b1", "three")).await.unwrap();
        assert!(queued.is_none(), "tree B has its own slot");
        let (a_free, a2_queued, b_free, b1_permits) = agents
            .ask(With(move |a: &mut Agents| {
                let b1_actor = a.sessions[&b1].actor.native().unwrap().clone();
                (
                    a.pools[&p1].native.available_permits(),
                    a.queued.contains_key(&a2),
                    a.pools[&p2].native.available_permits(),
                    (
                        Arc::as_ptr(&a.pools[&p1].native) as usize,
                        Arc::as_ptr(&a.pools[&p2].native) as usize,
                        b1_actor,
                    ),
                )
            }))
            .await
            .unwrap();
        assert_eq!((a_free, a2_queued, b_free), (0, true, 0));
        let (pool_a, pool_b, b1_actor) = b1_permits;
        let draws_from = b1_actor.ask(crate::loop_::PermitsOf).await.unwrap();
        assert_eq!(draws_from, pool_b, "b1's bounded turns take B's permit");
        assert_ne!(draws_from, pool_a, "never A's");
    }


    /// 179 SHOULD-FIX 8: a child's brief held by a pause starts no cap; the
    /// cap runs from the turn's real start after the un-pause.
    #[tokio::test]
    async fn held_child_cap_excludes_paused_time() {
        let (_scratch, mut a) = agents().await;
        let (desk, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let child = kid(&mut a, desk, "kid").await;
        a.paused.insert(desk, Vec::new());
        let ticket = a.ledger.admit(child, InputOrigin::Automatic, None);
        a.start_child_turn(child, None, "brief".into(), ticket, None)
            .await;
        assert_eq!(a.paused[&desk].len(), 1, "the brief is held");
        assert!(
            a.child_turns.get(&child).is_none_or(|c| c.timer.is_none()),
            "no cap while held"
        );
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let agents = Agents::spawn(a);
        // The brief's turn starts after the un-pause.
        agents.tell(started(child, TurnId::new())).await.unwrap();
        let (present, timed, _, age) = child_turn_of(&agents, child).await;
        assert!(present && timed, "capped from its real start");
        assert!(age < 2, "the paused time is not counted: {age}");
    }
