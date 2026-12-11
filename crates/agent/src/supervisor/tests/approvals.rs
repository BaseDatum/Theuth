use super::*;


    /// 219 §3.2 (M1): a subagent spawned before its ancestors (resume order)
    /// inherits their stored always-ask entries from the stored parent chain,
    /// not only from ancestors already spawned here.
    #[test]
    fn a_subagent_resumed_before_its_parents_inherits_their_always_ask() {
        crate::with_test_registry(async {
            let (_scratch, mut a) = agents_with(false).await;
            tools::registry::start(&a.rt).await.unwrap();
            let (root, parent, child) = (SessionId::new(), SessionId::new(), SessionId::new());
            let store = &a.store;
            store
                .create_session(root, "m", None, None, None)
                .await
                .unwrap();
            store
                .create_session(parent, "m", Some(root), Some("p"), None)
                .await
                .unwrap();
            store
                .create_session(child, "m", Some(parent), Some("c"), None)
                .await
                .unwrap();
            store
                .set_session_always_ask(root, &["shell".to_owned()])
                .await
                .unwrap();
            store
                .set_session_always_ask(parent, &["write_file".to_owned()])
                .await
                .unwrap();
            a.inherit_approvals(child, Some(parent)).await;
            let reg = ActorRef::<ToolRegistry>::lookup(REGISTRY_ACTOR)
                .unwrap()
                .unwrap();
            let state = reg
                .ask(tools::GetAlwaysAsk {
                    session: Some(child),
                })
                .await
                .unwrap();
            assert_eq!(state.inherited, ["shell", "write_file"]);
        });
    }


    /// 176 E5: a read never holds the mailbox for its I/O. Every
    /// `session`/`list_sessions`/`descendants` read is stalled 1 s
    /// (`Store::set_read_delay`); while `ListActivity`, `ListAgents` or
    /// `LoadSession` is in flight, `GetCompactStyle` answers in < 100 ms and
    /// before it. Shown to fail without E1: with those three handlers made
    /// to await their reads inline again (the pre-176 shape), it failed at
    /// its first case — "ListActivity: GetCompactStyle took 953.556083ms".
    #[tokio::test]
    async fn trivial_ask_answers_while_a_read_is_in_flight() {
        let (_scratch, mut a) = agents().await;
        let (root, _) = a.session(None, None, None, (None, None)).await.unwrap();
        a.session(
            Some(SessionId::new()),
            Some((root, "kid")),
            None,
            (None, None),
        )
        .await
        .unwrap();
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        store.set_read_delay(Duration::from_secs(1));
        for which in ["ListActivity", "ListAgents", "LoadSession"] {
            let reader = {
                let agents = agents.clone();
                tokio::spawn(async move {
                    match which {
                        "ListActivity" => {
                            assert!(!agents.ask(ListActivity).await.unwrap().is_empty())
                        }
                        "ListAgents" => {
                            let rows = agents.ask(ListAgents { session: root }).await.unwrap();
                            assert_eq!(rows.len(), 1);
                        }
                        _ => {
                            let load = LoadSession {
                                session: root,
                                before: None,
                                limit: None,
                                settled_only: false,
                            };
                            agents.ask(load).await.unwrap();
                        }
                    }
                    Instant::now()
                })
            };
            // The read is in the mailbox (and, inline, would be mid-stall).
            tokio::time::sleep(Duration::from_millis(50)).await;
            let asked = Instant::now();
            agents.ask(GetCompactStyle).await.unwrap();
            let answered = Instant::now();
            let read_done = reader.await.unwrap();
            assert!(
                answered - asked < Duration::from_millis(100),
                "{which}: GetCompactStyle took {:?}",
                answered - asked
            );
            assert!(answered < read_done, "{which}: answered after the read");
            assert!(
                read_done - asked >= Duration::from_millis(900),
                "{which}: the read was not stalled"
            );
        }
    }
