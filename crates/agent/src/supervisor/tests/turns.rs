use super::*;


    /// 190 (D5): the owner's input (interject, flush) cancels a turn that took a contact's
    /// message exactly like the owner's own turn: no refusal, whatever the journal says.
    #[tokio::test]
    async fn an_interject_cancels_a_contact_turn_like_any_turn() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, t) = in_turn(&mut a).await;
        let cancel = |reason| Cancel {
            session: p,
            keep: None,
            scope: CancelScope::Root,
            reason,
            hold_queue: false,
        };
        let before = a.ledger.epoch(p);
        a.cancel(cancel(crate::CancelReason::Input)).await;
        assert!(a.ledger.epoch(p) > before, "the owner's own turn");
        for source in ["peer", "contact_full", "contact", "contact_inbox"] {
            a.store
                .input_accepted(p, t, Some("contact"), source)
                .await
                .unwrap();
            let before = a.ledger.epoch(p);
            a.cancel(cancel(crate::CancelReason::Input)).await;
            assert!(a.ledger.epoch(p) > before, "{source}: cancelled");
        }
    }


    /// 47 §3.2: a child's result and a detached job's result each become the
    /// parent's pending input *before* the source stops counting, so no
    /// decision between the two sees zero work; an inline job result is
    /// retired without a second delivery.
    #[tokio::test]
    async fn results_are_pending_input_before_their_source_is_released() {
        let (_scratch, mut a) = agents_with(true).await;
        let (p, t) = in_turn(&mut a).await;
        let child = SessionId::new();
        a.session(Some(child), Some((p, "kid")), None, (None, None))
            .await
            .unwrap();
        let ct = TurnId::new();
        a.ledger.entered(TurnEntered {
            session: child,
            turn: Some(ct),
        });
        a.ledger.returned(TurnReturned {
            session: child,
            turn: Some(ct),
        });
        assert!(a.ledger.activity(p).is_some_and(|w| w.contains("busy")));
        a.turn_text.insert((child, ct), "result".into());
        a.child_finished(child, ct, "end_turn").await;
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "child released with the handoff"
        );

        let finished = |op: &tools::Operation, inline: bool| Settle::FinishedWithResult {
            op: op.id,
            result: JobEvent::Finished {
                session: p,
                id: JobId("j".into()),
                command: "echo".into(),
                exit: JobExit::Exited(0),
                secs: 1,
                output: "out".into(),
                inline,
                pty: false,
                kind: JobKind::Shell,
                files: Vec::new(),
                structured: None,
            },
        };
        let op = |owner: SessionId| tools::Operation {
            id: tools::Activity::untracked(owner, tools::Kind::Command("t")).id(),
            owner,
            kind: tools::Kind::Command("t"),
        };
        let inline = op(p);
        a.ledger.admit_op(&inline);
        a.settle(finished(&inline, true)).await;
        assert_eq!(
            a.ledger.activity(p),
            None,
            "inline: retired, nothing injected"
        );
        let detached = op(p);
        a.ledger.admit_op(&detached);
        a.settle(finished(&detached, false)).await;
        let why = a.ledger.activity(p).unwrap();
        assert!(why.ends_with(&format!("pending on {p}")), "{why}");
        a.ledger.consumed(InputConsumed {
            session: p,
            id: pending_ticket(&why),
            turn: t,
        });
        assert_eq!(
            a.ledger.activity(p),
            None,
            "operation retired under the ticket"
        );
    }


    /// An input no runner ever held (rejected attachment) leaves nothing pending.
    #[tokio::test]
    async fn routing_failure_releases_the_ticket() {
        let (_scratch, mut a) = agents().await;
        let (p, _) = in_turn(&mut a).await;
        let r = a
            .input(
                p,
                None,
                "x".into(),
                vec![PathBuf::from("/nonexistent/theuth.png")],
                None,
                InputOrigin::External,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert!(r.is_err(), "the caller learns the drop too (62 §3.3)");
        assert_eq!(a.ledger.activity(p), None);
    }


    /// A retried `SendInput` id routes once and answers with the same session;
    /// a fresh id routes again.
    #[tokio::test]
    async fn retried_input_id_routes_once() {
        let (_scratch, mut a) = agents().await;
        let (p, _) = in_turn(&mut a).await;
        let id = InputId::new();
        let sid = a
            .human_input(
                Some(p),
                Some(id),
                "x".into(),
                vec![],
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert_eq!(sid.unwrap(), p);
        a.last_input.clear();
        let sid = a
            .human_input(
                Some(p),
                Some(id),
                "x".into(),
                vec![],
                None,
                Delivery::Steer,
                Some(crate::InputOrigin::User),
            )
            .await;
        assert_eq!(sid.unwrap(), p);
        assert!(a.last_input.is_empty(), "the retry routed nothing");
        let fresh = Some(InputId::new());
        a.human_input(
            Some(p),
            fresh,
            "x".into(),
            vec![],
            None,
            Delivery::Steer,
            Some(crate::InputOrigin::User),
        )
        .await
        .unwrap();
        assert!(a.last_input.contains_key(&p), "a fresh id routes");
    }


    /// 183 F11: a contact's first message waiting for the owner never blocks the chat it
    /// asks for: the owner's own turn runs, another session's peer message is delivered, an
    /// allowed message into the same chat is admitted and started (on v2.19.0 it queued
    /// behind the held one), and Allow once then queues the held one as any admitted message.
    #[tokio::test]
    async fn a_waiting_first_message_leaves_the_chat_working() {
        use crate::communication::network::{A2aPrincipal, ContactsHeld, contact_endpoint};
        let (_scratch, mut a) = agents_with(true).await;
        let mut rx = tap(&a.rt).await;
        // Two owner roots: they may message each other (as two chats of the owner do).
        let owner = crate::communication::PeerScope::Owner;
        let chat = a.new_root(None, owner, None, None).await.unwrap();
        let other = a.new_root(None, owner, None, None).await.unwrap();
        let binding = a
            .store
            .bind_peer("bob", &contact_endpoint("bob-endpoint"))
            .await
            .unwrap();
        let principal = A2aPrincipal {
            binding: binding.id,
            export: "hi-there".into(),
            session: chat,
            route: CancellationToken::new(),
            contact: Some(crate::communication::ContactOrigin {
                contact: "bob".into(),
                machine: "b".into(),
                export: "hi-there".into(),
                mode: crate::communication::ShareMode::Cautious,
            }),
            ask_first: true,
        };
        let mut m = a2a_types::Message::new(
            a2a_types::Role::User,
            vec![a2a_types::Part::text("hello owner")],
        );
        m.message_id = "m-1".into();
        let req = a2a_types::SendMessageRequest {
            message: m,
            configuration: None,
            metadata: None,
            tenant: None,
        };
        let held = a.admit_send(&principal, &req).await.unwrap().task;
        assert_eq!(
            held.status,
            crate::store::communication::A2aTaskStatus::AuthRequired
        );
        let agents = Agents::spawn(a);
        agents
            .ask(SendInput {
                session: Some(chat),
                text: "the owner's own turn".into(),
                files: Vec::new(),
                delivery: Default::default(),
                id: None,
                channel: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert!(
            next_turn(&mut rx, chat)
                .await
                .contains("the owner's own turn")
        );
        agents.tell(finished(chat)).await.unwrap();
        agents
            .ask(Deliver {
                from: other,
                to: format!("session:{chat}"),
                text: "a peer's message".into(),
                await_reply: false,
                reply_to: None,
                request_id: None,
                admitted: CancellationToken::new(),
            })
            .await
            .unwrap();
        assert!(next_turn(&mut rx, chat).await.contains("a peer's message"));
        let waiting = agents.ask(ContactsHeld).await.unwrap();
        assert_eq!(
            waiting.len(),
            1,
            "the first message still waits for the owner"
        );
        assert_eq!(waiting[0].preview, "hello owner");
        agents.tell(finished(chat)).await.unwrap();

        let mut m = a2a_types::Message::new(
            a2a_types::Role::User,
            vec![a2a_types::Part::text("an allowed message")],
        );
        m.message_id = "m-2".into();
        let allowed = agents
            .ask(crate::communication::network::A2aSend {
                principal: A2aPrincipal {
                    ask_first: false,
                    ..principal
                },
                request: a2a_types::SendMessageRequest {
                    message: m,
                    configuration: Some(a2a_types::SendMessageConfiguration {
                        accepted_output_modes: Some(vec!["text/plain".into()]),
                        task_push_notification_config: None,
                        history_length: Some(0),
                        return_immediately: Some(true),
                    }),
                    metadata: None,
                    tenant: None,
                },
            })
            .await
            .unwrap();
        let a2a_types::SendMessageResponse::Task(allowed) = allowed else {
            panic!("a task")
        };
        assert_ne!(
            allowed.status.state,
            a2a_types::TaskState::Submitted,
            "admitted and started though one waits for the owner"
        );
        let released = agents
            .ask(crate::communication::network::ContactRelease {
                contact: "bob".into(),
                export: Some("hi-there".into()),
                allow: true,
            })
            .await
            .unwrap();
        assert_eq!(released, 1);
        assert!(agents.ask(ContactsHeld).await.unwrap().is_empty());
    }


    /// 145 A1: a closed window parks harness inputs for an idle talk session
    /// (`InputsParked` counts them, nothing is routed); opening it starts one
    /// turn whose text holds both envelopes in arrival order.
    #[tokio::test]
    async fn closed_window_parks_and_opening_coalesces() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        job_done(&agents, p, "j2", "two").await;
        let mut seen = Vec::new();
        for _ in 0..2 {
            if let AgentEvent::InputsParked { count, .. } =
                next_event(&mut rx, |e| matches!(e, AgentEvent::InputsParked { .. })).await
            {
                seen.push(count);
            }
        }
        assert_eq!(seen, [1, 2]);
        assert_eq!(parked(&agents, p).await, 2);
        assert!(no_turn_within(&mut rx, p, 300).await, "nothing routed");
        set_talk(&agents, p, true).await;
        let text = next_turn(&mut rx, p).await;
        let (one, two) = (
            text.find("id=\"j1\"").unwrap(),
            text.find("id=\"j2\"").unwrap(),
        );
        assert!(one < two, "{text}");
        assert!(text.contains("</job_result>\n\n<job_result"), "{text}");
        assert_eq!(parked(&agents, p).await, 0);
    }


    /// 145 A2: on an open window two harness inputs 50 ms apart share one
    /// turn; 500 ms apart they get one each.
    #[tokio::test]
    async fn open_window_coalesces_within_the_window_only() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, true).await;
        job_done(&agents, p, "j1", "one").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        job_done(&agents, p, "j2", "two").await;
        let text = next_turn(&mut rx, p).await;
        assert!(
            text.contains("id=\"j1\"") && text.contains("id=\"j2\""),
            "{text}"
        );
        // The test model fails at once, but under load not instantly: the
        // second pair starts from an idle actor, so a queued pair cannot be
        // mistaken for a coalesced one.
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == p),
        )
        .await;
        job_done(&agents, p, "j3", "three").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        job_done(&agents, p, "j4", "four").await;
        let third = next_turn(&mut rx, p).await;
        assert!(
            third.contains("id=\"j3\"") && !third.contains("id=\"j4\""),
            "{third}"
        );
        let fourth = next_turn(&mut rx, p).await;
        assert!(fourth.contains("id=\"j4\""), "{fourth}");
    }


    /// 145 A3: the cap releases a parked input with the window still closed.
    #[tokio::test]
    async fn cap_releases_parked_input_while_closed() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        assert_eq!(parked(&agents, p).await, 1);
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(TALK_PARK_CAP_MS + 1)).await;
        tokio::time::resume();
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
        assert_eq!(parked(&agents, p).await, 0);
    }


    /// 145 A4: a human input on a session with parked items starts its own
    /// turn first; the parked items follow it as steers (here: the next turn,
    /// since the test model fails at once).
    #[tokio::test]
    async fn human_input_releases_parked_items_as_steers() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        agents
            .ask(SendInput {
                channel: None,
                session: Some(p),
                text: "hurry".into(),
                files: Vec::new(),
                delivery: Delivery::Steer,
                id: None,
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        assert_eq!(next_turn(&mut rx, p).await, "hurry", "the human first");
        assert_eq!(parked(&agents, p).await, 0);
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
    }


    /// 145 A6: the talk ending releases parked items and forgets the session.
    #[tokio::test]
    async fn talk_ending_releases_parked_items() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        set_talk(&agents, p, false).await;
        job_done(&agents, p, "j1", "one").await;
        assert_eq!(parked(&agents, p).await, 1);
        agents
            .ask(SetTalk {
                session: p,
                live: None,
            })
            .await
            .unwrap();
        let text = next_turn(&mut rx, p).await;
        assert!(text.contains("id=\"j1\""), "{text}");
        let gone = agents
            .ask(With(move |a: &mut Agents| !a.talk.contains_key(&p)))
            .await
            .unwrap();
        assert!(gone);
        // Without a talk the next result routes at once, as before.
        job_done(&agents, p, "j2", "two").await;
        assert!(next_turn(&mut rx, p).await.contains("id=\"j2\""));
    }


    /// 171 §9.3: a quiet result starts no turn; the next turn — the human's — carries it,
    /// ahead of the human's text. Parked items live in memory only (the cells actor
    /// re-parks undelivered runs at engine start).
    #[tokio::test]
    async fn parked_cell_result_joins_the_next_turn_and_starts_none() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", false).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "parked, no turn");
        human(&agents, p, "what now?").await;
        let text = next_turn(&mut rx, p).await;
        let (cell, asked) = (
            text.find("run=\"r_1\"").unwrap(),
            text.find("what now?").unwrap(),
        );
        assert!(cell < asked, "{text}");
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }


    /// 171 §9.3: a waking result on an idle session starts exactly one turn.
    #[tokio::test]
    async fn waking_cell_result_starts_one_turn() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", true).await;
        assert!(next_turn(&mut rx, p).await.contains("run=\"r_1\""));
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }


    /// 171 §9.3: two parked results (one through the 139 outbox marker) and a waking one
    /// share the turn the waking one opens, in arrival order.
    #[tokio::test]
    async fn parked_and_waking_results_keep_arrival_order() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_1", false).await;
        cell_done(&agents, p, &format!("{QUIET_KIND}cell "), "r_2", true).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "both parked");
        cell_done(&agents, p, "cell ", "r_3", true).await;
        let text = next_turn(&mut rx, p).await;
        let at = |run: &str| text.find(&format!("run=\"{run}\"")).unwrap();
        assert!(at("r_1") < at("r_2") && at("r_2") < at("r_3"), "{text}");
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }


    /// 171F B22: Ask theuth on a parked run (the same run again, with a wake) opens one turn
    /// that carries the run once.
    #[tokio::test]
    async fn asking_about_a_parked_run_delivers_it_once() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        cell_done(&agents, p, "cell ", "r_x", false).await;
        assert!(no_turn_within(&mut rx, p, 300).await, "parked");
        cell_done(&agents, p, "cell ", "r_x", true).await;
        let text = next_turn(&mut rx, p).await;
        assert_eq!(
            text.matches("<cell_result run=\"r_x\"").count(),
            1,
            "{text}"
        );
        assert!(no_turn_within(&mut rx, p, 300).await, "one turn only");
    }


    /// 171F4 T2-5: five parked runs of one cell, then one of another, reach the next turn as
    /// two results — the first is the cell's newest with `runs="5"` and the earlier exits that
    /// differ from its own.
    #[tokio::test]
    async fn a_cells_repeats_fold_into_its_newest_result() {
        let (_scratch, a) = agents().await;
        let mut rx = tap(&a.rt).await;
        let (agents, p) = rooted(a).await;
        let runs = [("r_1", "1", "1"), ("r_2", "1", "0"), ("r_3", "1", "1")];
        let more = [("r_4", "1", "0"), ("r_5", "1", "0"), ("r_o", "2", "0")];
        for (run, cell, exit) in runs.into_iter().chain(more) {
            agents
                .ask(HarnessDeliver {
                    session: p,
                    kind: format!("cell {cell}"),
                    text: run.into(),
                    wrapped: format!(
                        "<cell_result run=\"{run}\" cell=\"{cell}\" message=\"4\" exit=\"{exit}\">\nok\n</cell_result>"
                    ),
                    wake: false,
                })
                .await
                .unwrap();
        }
        assert!(no_turn_within(&mut rx, p, 300).await, "all parked");
        human(&agents, p, "what now?").await;
        let text = next_turn(&mut rx, p).await;
        assert_eq!(text.matches("<cell_result ").count(), 2, "{text}");
        assert!(
            text.contains("<cell_result run=\"r_5\" cell=\"1\" message=\"4\" exit=\"0\" runs=\"5\" earlier=\"2 failed\">"),
            "{text}"
        );
        assert!(text.find("run=\"r_5\"").unwrap() < text.find("run=\"r_o\"").unwrap());
        assert!(
            text.contains("run=\"r_o\" cell=\"2\" message=\"4\" exit=\"0\">"),
            "{text}"
        );
    }


    /// 171 HANDOFF-Z-1: work admitted under an owner with no `sessions` row (a note cell
    /// kernel's session id) blocks only that owner, never an unrelated session.
    #[tokio::test]
    async fn rowless_owner_blocks_no_other_session() {
        let (_scratch, mut a) = agents().await;
        a.ledger.certify();
        let (p, _) = a.session(None, None, None, (None, None)).await.unwrap();
        let agents = Agents::spawn(a);
        let ghost = SessionId::new();
        let kind = tools::Kind::Pty(JobId("k1".into()));
        let op = tools::Operation {
            id: tools::Activity::untracked(ghost, kind.clone()).id(),
            owner: ghost,
            kind,
        };
        agents.ask(Admit(op)).await.unwrap();
        let (other, own) = agents
            .ask(With(move |a: &mut Agents| {
                (a.ledger.activity(p), a.ledger.activity(ghost))
            }))
            .await
            .unwrap();
        assert_eq!(other, None, "an unrelated session is not blocked");
        assert!(own.is_some(), "the owner's own work still counts");
    }


    /// Lane P3b: supervisor `ListQueued` and `Withdraw` work on live ACP
    /// sessions over the `AcpChild` queue and release the ledger entry.
    #[cfg(not(target_os = "ios"))]
    #[tokio::test]
    async fn acp_supervisor_withdraw_and_list_queued() {
        let (_scratch, a) = agents().await;
        let mut fake = node(&a, "box");
        let rt = a.rt.clone();
        let (agents, p) = rooted(a).await;
        rt.subscribe::<Agents, AgentEvent>(&agents).await;
        let mut rx = tap(&rt).await;

        let (_, e1, _) = agents.ask(spawn_on(p, "box", "e1", "first")).await.unwrap();
        fake.handshake(Vec::new(), None).await;
        let (p1, _) = fake.prompt().await;

        let qid = InputId::new();
        agents
            .ask(SendInput {
                channel: None,
                session: Some(e1),
                text: "never send this".into(),
                files: Vec::new(),
                delivery: Delivery::NextTurn,
                id: Some(qid),
                origin: Some(crate::InputOrigin::User),
            })
            .await
            .unwrap();
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::InputQueued { session, id, .. } if *session == e1 && *id == qid),
        )
        .await;

        let listed = agents.ask(ListQueued { session: e1 }).await.unwrap();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].id, qid);
        assert_eq!(listed[0].text, "never send this");

        let withdrawn = agents
            .ask(Withdraw {
                session: e1,
                id: qid,
            })
            .await
            .unwrap();
        assert_eq!(withdrawn, "never send this");

        let after = agents.ask(ListQueued { session: e1 }).await.unwrap();
        assert!(after.is_empty(), "{after:?}");

        fake.end_turn(&p1);
        next_event(
            &mut rx,
            |e| matches!(e, AgentEvent::TurnFinished { session, .. } if *session == e1),
        )
        .await;
        // No second prompt arrives for the withdrawn input.
        assert!(
            tokio::time::timeout(Duration::from_millis(150), fake.next())
                .await
                .is_err(),
            "withdrawn input must not be prompted"
        );
    }
