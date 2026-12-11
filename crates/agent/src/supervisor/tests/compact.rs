use super::*;


    /// 137G G9 → 201 P5: `/compact` in an endless chat is "take a trim now";
    /// with no tail to cut it answers one plain line, the epoch stays, and
    /// no summariser or compactor runs (settling is paused).
    #[tokio::test]
    async fn compact_in_an_endless_session_trims_without_a_model_call() {
        let (_scratch, a) = agents_with(false).await;
        let store = a.store.clone();
        let agents = Agents::spawn(a);
        let session = agents
            .ask(CreateSession {
                options: crate::CreateSessionOptions {
                    memory: Some(MemoryMode::Endless),
                    ..Default::default()
                },
                peer: None,
            })
            .await
            .unwrap()
            .session;
        let m = agents
            .ask(EndlessPause {
                session,
                paused: true,
            })
            .await
            .unwrap();
        assert_eq!(m.backlog.and_then(|b| b.paused_by).as_deref(), Some("user"));
        for k in 0..3 {
            store
                .append(
                    session,
                    // 201 P3: talk units (a long user message needs no model).
                    &ChatMessage::assistant(format!("long message {k}: {}", "x ".repeat(400))),
                )
                .await
                .unwrap();
        }
        let err = agents
            .ask(Compact {
                session,
                style: None,
                head: None,
            })
            .await
            .expect_err("nothing to cut")
            .to_string();
        assert!(err.contains("Nothing to cut"), "{err}");
        let (epoch, _, _) = store.frame(session).await.unwrap();
        assert_eq!(epoch, 0, "no epoch: nothing was summarised");
        let nodes = store.endless_nodes(session).await.unwrap();
        assert!(
            nodes.iter().all(|n| n.model.is_none()),
            "no model built a line"
        );
    }
