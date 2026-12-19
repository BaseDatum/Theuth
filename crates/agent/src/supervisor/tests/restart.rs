use super::*;

// 245: `RestartWithProfiles` on a subagent while its parent messages it by name. The
// restart is atomic for addressing: the name, and every message still bound for the old
// session, reach the new one; the old session is never woken; the new one runs on the
// profiles chosen for it.

/// `send_message(to: name)` from `from`, as the tool sends it.
fn to_name(from: SessionId, name: &str, text: &str) -> Deliver {
    Deliver {
        from,
        to: name.into(),
        text: text.into(),
        await_reply: false,
        reply_to: None,
        request_id: None,
        admitted: CancellationToken::new(),
    }
}

/// The receipt of a delivered message.
async fn sent(agents: &ActorRef<Agents>, m: Deliver) -> PeerReceipt {
    agents.ask(m).await.unwrap().receipt
}

/// `TurnStarted` texts on the bus until every one of `want` was seen in a turn of `on`;
/// panics on a turn of `never` (or after 60 s).
async fn turns_until(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    on: SessionId,
    never: SessionId,
    want: &[&str],
) {
    let mut missing: Vec<&str> = want.to_vec();
    tokio::time::timeout(Duration::from_secs(60), async {
        while !missing.is_empty() {
            if let AgentEvent::TurnStarted { session, text, .. } = rx.recv().await.expect("bus") {
                assert_ne!(session, never, "the restarted session was woken: {text}");
                if session == on {
                    missing.retain(|w| !text.contains(w));
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no turn of the new session read {missing:?}"));
}

/// (a) The parent's message lands while the owner restarts its child: one accepted just
/// before (held for the child, whose brief still waits for a slot) and one sent by name
/// just after. Both reach the new session, the old one stays archived and never runs a
/// turn, and the new one carries the profiles chosen in the restart.
#[tokio::test]
async fn restart_and_message_by_name_interleaved_reach_the_new_session() {
    let (_scratch, a) = agents_with(true).await;
    let (rt, store) = (a.rt.clone(), a.store.clone());
    let mut rx = tap(&rt).await;
    let (agents, p) = rooted(a).await;

    let (_, x, _) = agents.ask(spawn(p, "x", "first")).await.unwrap();
    assert_eq!(next_turn(&mut rx, x).await, "first");
    let (_, old, queued) = agents.ask(spawn(p, "kid", "brief")).await.unwrap();
    assert!(queued.is_some(), "kid waits behind x's slot");

    let before = sent(&agents, to_name(p, "kid", "sent before the restart")).await;
    let restarted = agents
        .ask(crate::RestartWithProfiles {
            session: old,
            profiles: vec!["coding".into()],
            tools_extra: Vec::new(),
            never: Vec::new(),
        })
        .await
        .unwrap();
    let new = restarted.new_session;
    let after = sent(&agents, to_name(p, "kid", "sent after the restart")).await;

    // Addressing is the new session's.
    assert_eq!(store.child_by_name(p, "kid").await.unwrap(), Some(new));
    assert_eq!(after.to, format!("session:{new}"));
    for id in [before.id, after.id] {
        let r = store.exchange_receipt(id).await.unwrap().unwrap();
        assert_eq!(r.to, format!("session:{new}"), "message {id}");
        assert_ne!(r.state, PeerMessageState::Failed, "message {id}: {:?}", r.error);
    }
    let row = store.session(old).await.unwrap().unwrap();
    assert!(row.archived, "the old session stays archived");
    assert_eq!(store.session(new).await.unwrap().unwrap().name.as_deref(), Some("kid"));

    // The slot frees: both messages run in the new session, none in the old one.
    agents.tell(finished(x)).await.unwrap();
    turns_until(
        &mut rx,
        new,
        old,
        &["sent before the restart", "sent after the restart"],
    )
    .await;
    assert!(store.session(old).await.unwrap().unwrap().archived);

    // The new session runs on the chosen profiles, the old one kept its own.
    let loadout = |session| agents.ask(crate::GetSessionLoadout { session });
    let new_loadout = loadout(new).await.unwrap().loadout;
    assert_eq!(new_loadout.profiles, vec!["coding".to_owned()]);
    assert!(!new_loadout.is_everything);
    assert_eq!(new_loadout, restarted.loadout);
    assert!(loadout(old).await.unwrap().loadout.is_everything);
}

/// A message the old session's turn in flight had already read when the restart cut that
/// turn is not lost with it: it goes back to `accepted` for the new session, which reads it.
#[tokio::test]
async fn message_read_by_the_cut_turn_follows_the_restart() {
    let (_scratch, a) = agents_with(true).await;
    let (rt, store) = (a.rt.clone(), a.store.clone());
    let mut rx = tap(&rt).await;
    let (agents, p) = rooted(a).await;
    let (_, old, _) = agents.ask(spawn(p, "kid", "brief")).await.unwrap();
    assert_eq!(next_turn(&mut rx, old).await, "brief");
    agents.tell(finished(old)).await.unwrap();

    // The parent's message, read as the opener of a turn still running at the restart.
    let text = "read by the cut turn";
    let r = store
        .accept_exchange(&AcceptExchange {
            sender: &format!("session:{p}"),
            recipient: &format!("session:{old}"),
            sender_session: Some(p),
            recipient_session: Some(old),
            request_id: None,
            reply_to: None,
            request_scope: None,
            generation: 1,
            body: text,
        })
        .await
        .unwrap();
    let (seq, _) = store
        .consume_exchange(r.id, old, 1, ChatMessage::user(text))
        .await
        .unwrap()
        .unwrap();
    agents
        .ask(With(move |a: &mut Agents| {
            a.running.insert(old);
            a.running_turn_seq.insert(old, seq);
        }))
        .await
        .unwrap();

    let new = agents
        .ask(crate::RestartWithProfiles {
            session: old,
            profiles: vec!["coding".into()],
            tools_extra: Vec::new(),
            never: Vec::new(),
        })
        .await
        .unwrap()
        .new_session;
    let moved = store.exchange_receipt(r.id).await.unwrap().unwrap();
    assert_eq!(moved.to, format!("session:{new}"));
    turns_until(&mut rx, new, old, &[text]).await;
}

/// A native tool for the registry: its name picks its builtin group.
struct Stub(&'static str);

impl tools::ErasedTool for Stub {
    fn spec(&self) -> tools::ToolSpec {
        tools::ToolSpec {
            name: self.0.to_owned(),
            description: format!("stub {}", self.0),
            schema: serde_json::json!({ "type": "object", "properties": {} }),
            risk: Risk::ReadOnly,
            direct: false,
            returns: "str".to_owned(),
        }
    }
    fn source(&self) -> tools::ToolSource {
        tools::ToolSource::Native {
            version: "test".to_owned(),
        }
    }
    fn origin(&self) -> String {
        "test".to_owned()
    }
    fn consumes_secrets(&self) -> bool {
        false
    }
    fn promotable(&self) -> bool {
        false
    }
    fn call(
        &self,
        _: serde_json::Value,
        _: tools::ToolCx,
    ) -> futures::future::BoxFuture<'_, anyhow::Result<tools::ToolOutput>> {
        Box::pin(async { Ok(tools::ToolOutput::ok("ran")) })
    }
}

/// (b) A subagent restarted with a profile runs on that profile: the parent's next message
/// by name opens a turn in the new session, whose tool list is the profile's (browser in,
/// sandbox out), not the old session's Everything.
#[test]
fn restarted_child_runs_with_the_chosen_profile_tools() {
    crate::with_test_registry(async {
        let (_scratch, a) = agents_with(true).await;
        let rt = a.rt.clone();
        let reg = tools::registry::start(&rt).await.unwrap();
        for name in ["browser_open", "sandbox_list"] {
            reg.ask(RegisterTool(Arc::new(Stub(name)))).await.unwrap();
        }
        tools::profiles::put_profile(
            &rt.data_dir,
            tools::Profile {
                name: "browse".into(),
                description: None,
                groups: BTreeMap::from([("browser".into(), tools::GroupState::Included)]),
                skills: vec![],
                mcp: vec![],
                tools: vec![],
            },
        )
        .unwrap();
        let mut rx = tap(&rt).await;
        let (agents, p) = rooted(a).await;
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(crate::AGENT_ACTOR);
        agents.register(crate::AGENT_ACTOR).unwrap();

        let (_, old, _) = agents.ask(spawn(p, "kid", "brief")).await.unwrap();
        assert_eq!(next_turn(&mut rx, old).await, "brief");
        agents.tell(finished(old)).await.unwrap();

        let restarted = agents
            .ask(crate::RestartWithProfiles {
                session: old,
                profiles: vec!["browse".into()],
                tools_extra: Vec::new(),
                never: Vec::new(),
            })
            .await
            .unwrap();
        let new = restarted.new_session;
        sent(&agents, to_name(p, "kid", "go on")).await;
        turns_until(&mut rx, new, old, &["go on"]).await;

        let names = |session| {
            let reg = reg.clone();
            async move {
                reg.ask(ListTools(Some(session)))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|t| t.name)
                    .collect::<Vec<_>>()
            }
        };
        let ran = names(new).await;
        assert!(ran.iter().any(|n| n == "browser_open"), "{ran:?}");
        assert!(!ran.iter().any(|n| n == "sandbox_list"), "{ran:?}");
        let was = names(old).await;
        assert!(was.iter().any(|n| n == "sandbox_list"), "{was:?}");
        agents.kill();
        // The next registry test registers its own supervisor under the name.
        kameo::registry::ACTOR_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(crate::AGENT_ACTOR);
    });
}
