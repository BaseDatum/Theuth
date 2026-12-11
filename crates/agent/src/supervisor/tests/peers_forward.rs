use super::*;


    /// 183 §6.1 (D3, D6): with `agent.communication` absent the ceiling is on while this
    /// engine has a paired machine (source `mesh`) and off without one; an explicit value is
    /// never moved by the paired set.
    #[tokio::test]
    async fn absent_communication_is_on_with_a_paired_machine_and_explicit_false_wins() {
        let scratch = crate::test_dir("183md");
        let mut a = agents_on(scratch.path().to_path_buf(), None, false).await;
        a.communication.0.write().set_global(false, "default");
        let state = |a: &Agents| {
            let s = a.communication.0.read().state(None).unwrap();
            (s.global, s.source)
        };
        a.mesh_default(None).await;
        assert_eq!(
            state(&a),
            (false, "default".into()),
            "no mesh yet: unchanged"
        );
        a.mesh_default(Some(1)).await;
        assert_eq!(state(&a), (true, "mesh".into()));
        a.mesh_default(Some(0)).await;
        assert_eq!(
            state(&a),
            (false, "default".into()),
            "the last peer went: off"
        );
        for source in ["config", "env", "command"] {
            a.communication.0.write().set_global(false, source);
            a.mesh_default(Some(2)).await;
            assert_eq!(state(&a), (false, source.into()), "explicit false wins");
        }
    }


    /// 183 Z3-R2: with `agent.communication` absent, a lone engine (no paired machine) with
    /// a contact has messaging on; it goes off with its last contact.
    #[tokio::test]
    async fn absent_communication_counts_contacts_on_a_lone_engine() {
        let scratch = crate::test_dir("183mdc");
        let mut a = agents_on(scratch.path().to_path_buf(), None, false).await;
        a.communication.0.write().set_global(false, "default");
        let on = |a: &Agents| a.communication.0.read().state(None).unwrap().global;
        a.mesh_default(Some(0)).await;
        assert!(!on(&a), "no machine, no contact: off");
        a.network.insert_contact_for_test("bob");
        a.mesh_default(None).await;
        assert!(on(&a), "a contact turns the default on");
        a.network.clear_peers_for_test();
        a.mesh_default(None).await;
        assert!(!on(&a), "the last contact went: off");
    }


    /// 183 §6.2 (W-14), §11.4: `mesh.messaging_off` refuses both ways, naming the machines:
    /// the sender before anything is forwarded, the receiver at its intake.
    #[tokio::test]
    async fn the_per_machine_switch_refuses_both_ways_and_names_the_machine() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines_as("deny-a", "deny-b").await;
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());
        // One process holds both "engines": a lists b, b lists a.
        mesh::set_messaging_off(vec!["deny-b".into(), "deny-a".into()]);
        // This engine's own name is the process-wide mesh name another test may set meanwhile.
        let disabled = tools::communication::DISABLED;
        let e = a
            .deliver(deliver(a_root, b_root, "hi", false, None), None)
            .await
            .unwrap_err();
        assert!(
            e.starts_with(&format!(
                "denied: send_message: {disabled}: agent messaging between "
            )) && e.contains(" and deny-b is off on "),
            "{e}"
        );
        let e = b
            .lock()
            .await
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: envelope_from(a_root),
                forwarder: Some("deny-a".into()),
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.starts_with(&format!(
                "send_message: {disabled}: agent messaging between deny-a and "
            )) && e.contains(" is off on "),
            "{e}"
        );
        mesh::set_messaging_off(Vec::new());
    }


    /// 183 §6.5: a forwarded `peer_deliver` is taken only from the engine that owns its
    /// `from`; any other paired engine is refused, naming it.
    #[tokio::test]
    async fn a_forwarder_that_does_not_own_the_sender_is_refused() {
        let TwoEngines {
            _scratch,
            mut b,
            a_root,
            b_root,
            ..
        } = two_engines().await;
        let env = envelope_from(a_root);
        let e = b
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: env.clone(),
                forwarder: Some("c".into()),
            })
            .await
            .unwrap_err();
        // Typed, so the RPC layer answers `UNAUTHORIZED` without matching the text.
        assert_eq!(
            e,
            PeerDeliverError::NotOwner(MeshRefusal::NotOwner {
                engine: "c".into(),
                from: a_root,
            })
        );
        assert_eq!(
            e.to_string(),
            format!("peer_deliver: c does not own session:{a_root}")
        );
        let ok = b
            .peer_deliver(PeerDeliver {
                session: b_root,
                envelope: env,
                forwarder: Some("a".into()),
            })
            .await
            .unwrap();
        assert_eq!(ok.state, PeerMessageState::Accepted);
    }


    /// 183 §6.5: the chain count crosses the forward: a sender at the bound is refused by the
    /// owner's intake, which used to count a remote sender as 0.
    #[tokio::test]
    async fn the_chain_is_inherited_across_a_forward() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        serve_peer_deliver(net[1].clone(), Arc::new(tokio::sync::Mutex::new(b)));
        a.ledger.register(a_root, None, false);
        for _ in 0..crate::communication::DEFAULT_PEER_CHAIN_LIMIT {
            let t = a.ledger.admit(a_root, InputOrigin::Automatic, None);
            a.ledger.consumed(InputConsumed {
                session: a_root,
                id: t.id,
                turn: TurnId::new(),
            });
        }
        let d = a
            .deliver(deliver(a_root, b_root, "again", false, None), None)
            .await
            .unwrap();
        assert_eq!(d.receipt.state, PeerMessageState::Failed);
        assert!(
            d.receipt
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("chain limit")),
            "{:?}",
            d.receipt.error
        );
    }


    /// 183 §6.4 (W-15): an offline owner still fails at once; a retry with the same
    /// `request_id` once it is back forwards the same message again.
    #[tokio::test]
    async fn a_same_request_id_retry_re_forwards_an_unreachable_message() {
        let TwoEngines {
            _scratch,
            mut a,
            b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        let online = a.transport.take();
        a.transport = Some(peer_mesh::loopback::nodes(&["a"]).remove(0));
        let mut m = deliver(a_root, b_root, "are you there?", false, None);
        m.request_id = Some("r-183".into());
        let first = a.deliver(m.clone(), None).await.unwrap();
        assert_eq!(first.receipt.state, PeerMessageState::Failed);
        assert!(
            first
                .receipt
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with(peer_mesh::UNREACHABLE_PREFIX))
        );
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());
        a.transport = online;
        let again = a.deliver(m, None).await.unwrap();
        assert_eq!(
            (again.receipt.id, again.receipt.state),
            (first.receipt.id, PeerMessageState::Accepted)
        );
        let theirs = b
            .lock()
            .await
            .store
            .peer_record(b_root, first.receipt.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(theirs.text, "are you there?");
    }


    /// Mesh: an incoming envelope carries the sender's chain count, and the receiver
    /// applies its own live `agent.peer_chain_limit` — count 30 is refused at limit 20
    /// and accepted once the receiver's limit is raised to 64.
    #[tokio::test]
    async fn mesh_peer_chain_limit_enforced_by_receiver() {
        let TwoEngines {
            _scratch,
            mut a,
            mut b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        // Receiver starts with limit 20; sender stays at default 256.
        assert_eq!(b.set_peer_chain_limit(20).unwrap(), 20);
        let b = Arc::new(tokio::sync::Mutex::new(b));
        serve_peer_deliver(net[1].clone(), b.clone());

        // Advance sender's chain count to 30.
        a.ledger.register(a_root, None, false);
        for _ in 0..30 {
            let t = a.ledger.admit(a_root, InputOrigin::Automatic, None);
            a.ledger.consumed(InputConsumed {
                session: a_root,
                id: t.id,
                turn: TurnId::new(),
            });
        }
        assert_eq!(a.ledger.chain(a_root), 30);

        // Envelope with count 30 is refused when receiver's limit is 20.
        let refused = a
            .deliver(deliver(a_root, b_root, "count 30 at 20", false, None), None)
            .await
            .unwrap();
        assert_eq!(refused.receipt.state, PeerMessageState::Failed);
        let err = refused.receipt.error.as_deref().unwrap_or_default();
        assert!(
            err.contains("chain limit: 20 peer-triggered continuations"),
            "{err}"
        );
        assert!(err.contains("agent.peer_chain_limit"), "{err}");

        // Raise receiver's live limit to 64 -> same count 30 is accepted.
        assert_eq!(b.lock().await.set_peer_chain_limit(64).unwrap(), 64);
        let accepted = a
            .deliver(deliver(a_root, b_root, "count 30 at 64", false, None), None)
            .await
            .unwrap();
        assert_eq!(
            accepted.receipt.state,
            PeerMessageState::Accepted,
            "{:?}",
            accepted.receipt.error
        );
    }


    /// 183 §6.3, §13 row 25: two engines send to each other at once while B's owner side is
    /// blocked. A's forward to B waits on the network, not in A's mailbox: A's other work
    /// answers within 100 ms and B's message to A is taken in.
    #[tokio::test]
    async fn a_blocked_owner_does_not_stall_the_senders_mailbox() {
        let TwoEngines {
            _scratch,
            a,
            mut b,
            a_root,
            b_root,
            net,
        } = two_engines().await;
        // B never answers a forward: every stream to it is held open.
        let held = net[1].clone();
        tokio::spawn(async move {
            use replica::Transport;
            let mut keep = Vec::new();
            while let Ok((_, s)) = held.accept(replica::ALPN_RPC).await {
                keep.push(s);
            }
        });
        let a_ref = Agents::spawn(a);
        serve_through_mailbox(net[0].clone(), a_ref.clone());
        let to_b = {
            let a = a_ref.clone();
            tokio::spawn(async move { a.ask(deliver(a_root, b_root, "to b", true, None)).await })
        };
        // A's Deliver is in its mailbox first.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        a_ref.ask(GetCommunication { session: None }).await.unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "A's mailbox answered in {:?}",
            start.elapsed()
        );
        let back = tokio::time::timeout(
            Duration::from_secs(5),
            b.deliver(deliver(b_root, a_root, "to a", false, None), None),
        )
        .await
        .expect("B's send to A is not held behind A's forward")
        .unwrap();
        assert_eq!(back.receipt.state, PeerMessageState::Accepted);
        assert!(!to_b.is_finished(), "A's own forward still waits on B");
        to_b.abort();
    }


    /// 183 §6.3 (S5): a retry with the same `request_id` while the first network leg is in
    /// flight attaches to it — no second forward — and learns how that leg settled.
    #[tokio::test]
    async fn a_same_request_id_retry_during_the_forward_learns_its_outcome() {
        let TwoEngines {
            _scratch,
            a,
            a_root,
            b_root,
            net,
            ..
        } = two_engines().await;
        // B holds every stream open until released, then drops them: the leg fails.
        let release = Arc::new(tokio::sync::Notify::new());
        let (held, drop_them) = (net[1].clone(), release.clone());
        tokio::spawn(async move {
            use replica::Transport;
            let mut keep = Vec::new();
            loop {
                tokio::select! {
                    Ok((_, s)) = held.accept(replica::ALPN_RPC) => keep.push(s),
                    () = drop_them.notified() => break,
                }
            }
        });
        let a_ref = Agents::spawn(a);
        let mut m = deliver(a_root, b_root, "to b", false, None);
        m.request_id = Some("r-s5".into());
        let first = {
            let (a, m) = (a_ref.clone(), m.clone());
            tokio::spawn(async move { a.ask(m).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let retry = {
            let a = a_ref.clone();
            tokio::spawn(async move { a.ask(m).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !first.is_finished() && !retry.is_finished(),
            "both wait on the leg"
        );
        release.notify_one();
        let wait = Duration::from_secs(5);
        let first = tokio::time::timeout(wait, first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let retry = tokio::time::timeout(wait, retry)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first.receipt.state, PeerMessageState::Failed);
        assert_eq!(
            (retry.receipt.id, retry.receipt.state),
            (first.receipt.id, PeerMessageState::Failed)
        );
    }
