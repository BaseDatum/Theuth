//! 183 §4.5 / §12.2, two engines in one process: the composer's approvals control on a client
//! of the front door "b" changes the mode of a session owned by "a". The change is forwarded
//! to a and applied there (a's tool registry gates the session's calls by it), and every client
//! learns the new mode from the owner: a's own clients on its event stream, b's clients through
//! the session's `Watch` stream — the clients keep no copy of their own. A change made on the
//! owner reaches b's clients the same way. Own binary (see `remote_approvals.rs`).

mod mesh_pair;

use jsonrpsee::types::ErrorObjectOwned;
use mesh_pair::{Pair, client, until};
use runtime::SessionId;
use serde_json::{Value, json};
use tools::{ApprovalsState, GetApprovals, SetApprovals, ToolRegistry};

fn registry() -> kameo::actor::ActorRef<ToolRegistry> {
    kameo::actor::ActorRef::<ToolRegistry>::lookup(tools::REGISTRY_ACTOR)
        .unwrap()
        .expect("a's tool registry")
}

fn failed(e: impl std::fmt::Display) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32000, e.to_string(), None::<()>)
}

/// a's dispatch of the forwarded approvals calls, as its own `set_approvals` / `get_approvals`
/// run them once admitted (the agent actor of this process is b's, so a's real handler would
/// read b's replica row and refuse the call as not its own).
fn owner(_: &runtime::Runtime) -> jsonrpsee::Methods {
    let mut m = jsonrpsee::RpcModule::new(());
    m.register_async_method("set_approvals", |params, _, _| async move {
        let mut seq = params.sequence();
        let session: Option<SessionId> = seq.next()?;
        let enabled: bool = seq.next()?;
        let clear: Option<bool> = seq.optional_next()?;
        registry()
            .ask(SetApprovals {
                session,
                enabled,
                clear: clear.unwrap_or(false),
            })
            .await
            .map_err(failed)
    })
    .unwrap();
    m.register_async_method("get_approvals", |params, _, _| async move {
        let mut seq = params.sequence();
        let session: Option<SessionId> = seq.next()?;
        registry()
            .ask(GetApprovals { session })
            .await
            .map_err(failed)
    })
    .unwrap();
    let mut methods: jsonrpsee::Methods = m.into();
    methods
        .extensions_mut()
        .insert(rpc_core::RpcPeer::internal());
    methods
}

async fn subscribe(api: &jsonrpsee::Methods) -> jsonrpsee::core::server::Subscription {
    let mut sub = api
        .subscribe_unbounded(
            "subscribe_topics",
            jsonrpsee::rpc_params![Value::Null, Value::Null, Value::Null],
        )
        .await
        .expect("subscribe_topics");
    until(&mut sub, "PendingPrompts", |_| true).await;
    sub
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_change_from_the_front_door_applies_on_the_owner_and_every_client_sees_it() {
    let pair = Pair::start(owner).await;
    let session = pair.session;
    let sid = json!(session.to_string());
    let (api_a, _conn_a) = client(&pair.rt_a);
    let (api_b, _conn_b) = client(&pair.rt_b);
    let mut on_a = subscribe(&api_a).await;
    let mut on_b = subscribe(&api_b).await;

    // b's client turns approvals off for the session (the composer's shield, `set_approvals`).
    let state: ApprovalsState = api_b
        .call("set_approvals", (Some(session), false))
        .await
        .expect("set_approvals on b");
    assert_eq!(state.pin, Some(false), "the owner's answer");

    // Applied on the owner: a's registry gates the session's calls by the new pin.
    let owned = registry()
        .ask(GetApprovals {
            session: Some(session),
        })
        .await
        .unwrap();
    assert_eq!(owned.pin, Some(false));
    assert!(!owned.session);

    // Both clients see the new mode, from the owner.
    let is_off = |v: &Value| v["session"] == sid && v["state"]["pin"] == json!(false);
    until(&mut on_a, "ApprovalsChanged", is_off).await;
    until(&mut on_b, "ApprovalsChanged", is_off).await;
    let read: ApprovalsState = api_b
        .call("get_approvals", (Some(session),))
        .await
        .expect("get_approvals on b");
    assert_eq!(read.pin, Some(false));

    // A change made on the owner (its own UI) reaches b's client the same way.
    registry()
        .ask(SetApprovals {
            session: Some(session),
            enabled: true,
            clear: false,
        })
        .await
        .unwrap();
    until(&mut on_b, "ApprovalsChanged", |v| {
        v["session"] == sid && v["state"]["pin"] == json!(true)
    })
    .await;
    pair.close().await;
}
