//! 183 §5.1 (W-18, W-19), two engines in one process: a tool call of a session owned by "a"
//! asks for approval; a client of the front door "b" watching that session gets the card on
//! its event stream, answers it through b's `resolve_approval`, the answer is forwarded to a
//! and settles the waiting call there, and b's client sees the card resolved. Own binary: it
//! registers the tool registry and approval actors (a's) and the agent, replica and sessions
//! actors (b's), which the process-wide kameo registry allows once.

mod mesh_pair;

use std::time::Duration;

use mesh_pair::{Pair, client, until};
use serde_json::{Value, json};
use tools::Decision;

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_watcher_gets_the_approval_and_its_answer_settles_it_on_the_owner() {
    // a answers forwarded calls with the same API b's clients use.
    let pair = Pair::start(|rt| client(rt).0).await;
    let session = pair.session;
    let (api_b, _conn_b) = client(&pair.rt_b);
    let mut sub = api_b
        .subscribe_unbounded(
            "subscribe_topics",
            jsonrpsee::rpc_params![Value::Null, Value::Null, Value::Null],
        )
        .await
        .expect("subscribe_topics on b");
    until(&mut sub, "PendingPrompts", |_| true).await;

    // A tool call on a waits for approval.
    let approval = kameo::actor::ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
        .unwrap()
        .expect("a's approval actor");
    let waiting = tokio::spawn(async move {
        approval
            .ask(tools::approval::RequestApproval {
                session,
                tool: "shell".into(),
                args: json!({ "command": "cargo test -p replica" }),
                risk: tools::Risk::Mutating,
                call_id: Some("c1".into()),
                always_ask: None,
                secret_reads: Vec::new(),
                root_session: None,
            })
            .await
            .unwrap()
    });

    // b's client gets the card for that session.
    let card = until(&mut sub, "ApprovalRequested", |v| {
        v["session"] == json!(session.to_string())
    })
    .await;
    assert_eq!(card["tool"], "shell", "{card}");
    let id: tools::ApprovalId = serde_json::from_value(card["id"].clone()).unwrap();

    // b's client answers; the answer goes to a and settles the call there.
    let answered: bool = api_b
        .call("resolve_approval", (id, Decision::Allow))
        .await
        .expect("resolve_approval on b");
    assert!(answered, "the owner held the pending approval");
    let outcome = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the call on a settles within 5 s")
        .unwrap();
    assert_eq!(outcome.decision, Decision::Allow);

    // And b's client drops the card.
    until(&mut sub, "ApprovalResolved", |v| v["id"] == card["id"]).await;
    pair.close().await;
}
