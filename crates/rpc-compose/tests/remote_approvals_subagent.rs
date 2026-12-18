//! 183 §5.1 (W-19) with subagents, two engines in one process: the parent chat shows its
//! subagents' approval cards (grouped by `root_session`), so a client of the front door "b"
//! watching a parent owned by "a" gets a subagent's card too — live, and replayed when it
//! refocuses the chat — answers it through b, and the answer settles the subagent's call on
//! a. Own binary (see `remote_approvals.rs`).

mod mesh_pair;

use std::time::Duration;

use mesh_pair::{Pair, client, until};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ApprovalId, Decision};

#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_card_reaches_the_remote_watcher_of_its_parent() {
    let mut pair = Pair::start(|rt| client(rt).0).await;
    let root = pair.session;
    let child = SessionId::new();
    let (api_b, _conn_b) = client(&pair.rt_b);
    let mut sub = api_b
        .subscribe_unbounded(
            "subscribe_topics",
            jsonrpsee::rpc_params![Value::Null, Value::Null, Value::Null],
        )
        .await
        .expect("subscribe_topics on b");
    until(&mut sub, "PendingPrompts", |_| true).await;

    let approval = kameo::actor::ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
        .unwrap()
        .expect("a's approval actor");
    let ask = |call: &'static str| {
        let approval = approval.clone();
        tokio::spawn(async move {
            approval
                .ask(tools::approval::RequestApproval {
                    session: child,
                    tool: "shell".into(),
                    args: json!({ "command": "rm -rf target" }),
                    risk: tools::Risk::Destructive,
                    call_id: Some(call.into()),
                    always_ask: None,
                    secret_reads: Vec::new(),
                    root_session: Some(root),
                })
                .await
                .unwrap()
        })
    };
    let of_child = |v: &Value| v["session"] == json!(child.to_string());
    let answer = |id: Value, decision: Decision| {
        let api_b = &api_b;
        async move {
            let id: ApprovalId = serde_json::from_value(id).unwrap();
            let answered: bool = api_b
                .call("resolve_approval", (id, decision))
                .await
                .expect("resolve_approval on b");
            answered
        }
    };

    // Live: the subagent's card reaches b's client watching the parent; b's answer settles it.
    let first = ask("c1");
    let card = until(&mut sub, "ApprovalRequested", of_child).await;
    assert_eq!(card["root_session"], json!(root.to_string()), "{card}");
    assert!(answer(card["id"].clone(), Decision::Allow).await);
    let outcome = tokio::time::timeout(Duration::from_secs(5), first)
        .await
        .expect("the subagent's call settles on a")
        .unwrap();
    assert_eq!(outcome.decision, Decision::Allow);
    until(&mut sub, "ApprovalResolved", |v| v["id"] == card["id"]).await;

    // Replayed: a card still pending when b's client refocuses the parent comes back.
    let second = ask("c2");
    let live = until(&mut sub, "ApprovalRequested", of_child).await;
    pair.refollow().await;
    let again = until(&mut sub, "ApprovalRequested", |v| v["id"] == live["id"]).await;
    assert!(answer(again["id"].clone(), Decision::Deny).await);
    let outcome = tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .expect("the replayed card's answer settles on a")
        .unwrap();
    assert_eq!(outcome.decision, Decision::Deny);
    pair.close().await;
}
