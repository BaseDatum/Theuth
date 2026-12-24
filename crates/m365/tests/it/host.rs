//! `EngineTokenSource`: caching by JWT `exp`, single flight, claim/answer timing, failure
//! mapping, invalidation, the sign-in latch (fix plan F5/F6) and cancellation (F8) — against a
//! scripted desktop, and end to end through the real event bus and the `m365_token_answer` RPC
//! dispatch.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use kameo::message::{Context, Message};
use m365::host::{EngineTokenSource, TokenHost};
use m365::wire::{
    M365TokenAnswer, M365TokenCancel, M365TokenFailure, M365TokenInvalidate, M365TokenRequest,
    M365TokenRequestId,
};
use m365::{Resource, TokenError, TokenSource};
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedReceiver;

fn jwt_with(claims: serde_json::Value) -> String {
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!(
        "{}.{}.sig",
        e.encode(br#"{"alg":"RS256"}"#),
        e.encode(claims.to_string())
    )
}

/// A token whose audience is not one we know (fits any resource).
fn jwt(exp_s: u64) -> String {
    jwt_with(serde_json::json!({"exp": exp_s, "aud": "api://unknown"}))
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// What the scripted desktop does with each request.
type Script = Box<dyn Fn(&M365TokenRequest) -> Vec<M365TokenAnswer> + Send + Sync>;

struct FakeHost {
    script: Script,
    requests: Mutex<Vec<M365TokenRequest>>,
    done: AtomicUsize,
    invalidated: Mutex<Vec<Resource>>,
    /// Hold answers this long (to exercise concurrency).
    delay: Duration,
}

impl FakeHost {
    fn new(script: Script) -> Arc<Self> {
        Self::slow(script, Duration::ZERO)
    }

    fn slow(script: Script, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            script,
            requests: Mutex::new(Vec::new()),
            done: AtomicUsize::new(0),
            invalidated: Mutex::new(Vec::new()),
            delay,
        })
    }
}

#[async_trait::async_trait]
impl TokenHost for FakeHost {
    async fn request(&self, req: M365TokenRequest) -> UnboundedReceiver<M365TokenAnswer> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let answers = (self.script)(&req);
        self.requests.lock().push(req);
        let delay = self.delay;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            for a in answers {
                let _ = tx.send(a);
            }
            // Keep the channel open like a real pending entry would be.
            tokio::time::sleep(Duration::from_secs(3600)).await;
            drop(tx);
        });
        rx
    }

    fn done(&self, _: M365TokenRequestId) {
        self.done.fetch_add(1, Ordering::SeqCst);
    }

    fn invalidated(&self, resource: Resource) {
        self.invalidated.lock().push(resource);
    }
}

fn token(t: String) -> M365TokenAnswer {
    M365TokenAnswer::Token {
        token: t,
        expires_at_ms: 0,
        origin: Some("https://graph.microsoft.com".into()),
        account: None,
    }
}

fn source(host: Arc<FakeHost>) -> EngineTokenSource {
    EngineTokenSource::with_host(host, Duration::from_secs(3), Duration::from_secs(180))
}

#[tokio::test]
async fn caches_until_two_minutes_before_exp_and_single_flights() {
    let fresh = jwt(now_s() + 3600);
    let f = fresh.clone();
    let host = FakeHost::slow(
        Box::new(move |_| vec![token(f.clone())]),
        Duration::from_millis(50),
    );
    let src = Arc::new(source(host.clone()));
    let (a, b) = tokio::join!(src.token(Resource::Graph), src.token(Resource::Graph));
    assert_eq!(a.unwrap(), fresh);
    assert_eq!(b.unwrap(), fresh);
    assert_eq!(src.token(Resource::Graph).await.unwrap(), fresh);
    assert_eq!(
        host.requests.lock().len(),
        1,
        "one request for three callers"
    );
    assert_eq!(host.done.load(Ordering::SeqCst), 1);

    // A token inside the 2-minute refresh window is fetched again every time.
    let near = jwt(now_s() + 60);
    let n = near.clone();
    let host = FakeHost::new(Box::new(move |_| vec![token(n.clone())]));
    let src = source(host.clone());
    src.token(Resource::Outlook).await.unwrap();
    src.token(Resource::Outlook).await.unwrap();
    assert_eq!(host.requests.lock().len(), 2);
}

#[tokio::test]
async fn invalidate_drops_the_cache_and_flags_the_next_request() {
    let host = FakeHost::new(Box::new(|_| vec![token(jwt(now_s() + 3600))]));
    let src = source(host.clone());
    src.token(Resource::Graph).await.unwrap();
    src.invalidate(Resource::Graph);
    src.token(Resource::Graph).await.unwrap();
    let reqs = host.requests.lock();
    assert_eq!(reqs.len(), 2);
    assert!(!reqs[0].after_rejection);
    assert!(reqs[1].after_rejection);
    assert_eq!(reqs[1].resource, Resource::Graph);
    assert_eq!(*host.invalidated.lock(), vec![Resource::Graph]);
}

#[tokio::test(start_paused = true)]
async fn no_answer_is_no_host_and_a_silent_claim_is_not_signed_in() {
    let host = FakeHost::new(Box::new(|_| vec![]));
    let err = source(host).token(Resource::Graph).await.unwrap_err();
    assert!(matches!(err, TokenError::NoHost), "{err:?}");

    let host = FakeHost::new(Box::new(|_| {
        vec![M365TokenAnswer::Claimed {
            client: "mac".into(),
        }]
    }));
    let err = source(host.clone())
        .token(Resource::Graph)
        .await
        .unwrap_err();
    // A claimed request that times out is a failed sign-in: latched, final (F5/F6).
    assert!(matches!(err, TokenError::SigninFailed { .. }), "{err:?}");
    assert_eq!(host.done.load(Ordering::SeqCst), 1);
}

/// `retry_after_s` of a `SigninFailed`.
fn retry_after(e: &TokenError) -> Option<u64> {
    match e {
        TokenError::SigninFailed { retry_after_s, .. } => *retry_after_s,
        other => panic!("not SigninFailed: {other:?}"),
    }
}

fn not_signed_in(message: &str) -> M365TokenAnswer {
    M365TokenAnswer::Failed {
        error: M365TokenFailure::NotSignedIn,
        message: message.into(),
    }
}

#[tokio::test]
async fn a_failed_signin_latches_and_the_next_call_makes_no_request() {
    let host = FakeHost::new(Box::new(|_| vec![not_signed_in("closed")]));
    let src = source(host.clone());
    let err = src.token(Resource::Outlook).await.unwrap_err();
    assert!(
        matches!(&err, TokenError::SigninFailed { reason, retry_after_s: Some(60) } if reason == "closed"),
        "{err:?}"
    );
    // Any resource: the latch is per sign-in, not per resource.
    let err = src.token(Resource::Graph).await.unwrap_err();
    assert!(matches!(err, TokenError::SigninFailed { .. }), "{err:?}");
    assert_eq!(
        host.requests.lock().len(),
        1,
        "nothing published while latched"
    );
    let info = src.latch_info().expect("latched");
    assert_eq!(info.reason, "closed");
    assert!(info.retry_after_ms.is_some_and(|r| r > info.since_ms));
}

#[tokio::test(start_paused = true)]
async fn the_latch_cools_down_and_doubles() {
    let host = FakeHost::new(Box::new(|_| vec![not_signed_in("closed")]));
    let src = source(host.clone());
    let err = src.token(Resource::Graph).await.unwrap_err();
    assert_eq!(retry_after(&err), Some(60));
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(src.token(Resource::Graph).await.is_err());
    assert_eq!(host.requests.lock().len(), 1);

    tokio::time::advance(Duration::from_secs(1)).await;
    let err = src.token(Resource::Graph).await.unwrap_err();
    assert_eq!(
        host.requests.lock().len(),
        2,
        "one attempt after the cooldown"
    );
    assert_eq!(retry_after(&err), Some(120), "the second failure doubles");

    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(src.token(Resource::Graph).await.is_err());
    assert_eq!(host.requests.lock().len(), 2, "still cooling down");
    tokio::time::advance(Duration::from_secs(60)).await;
    let err = src.token(Resource::Graph).await.unwrap_err();
    assert_eq!(host.requests.lock().len(), 3);
    assert_eq!(retry_after(&err), Some(240));
}

#[tokio::test]
async fn an_explicit_signin_clears_the_latch() {
    let ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let o = ok.clone();
    let t = jwt(now_s() + 3600);
    let tt = t.clone();
    let host = FakeHost::new(Box::new(move |_| {
        if o.load(Ordering::SeqCst) {
            vec![token(tt.clone())]
        } else {
            vec![not_signed_in("closed")]
        }
    }));
    let src = source(host.clone());
    assert!(src.token(Resource::Graph).await.is_err());
    assert!(src.token(Resource::Graph).await.is_err());
    assert_eq!(host.requests.lock().len(), 1);
    ok.store(true, Ordering::SeqCst);
    src.clear_latch();
    assert_eq!(src.token(Resource::Graph).await.unwrap(), t);
    assert_eq!(host.requests.lock().len(), 2);
    assert!(src.latch_info().is_none(), "a success forgets the failure");

    // The RPC path: `signin_reset` lifts the engine-wide latch and the timed-out item.
    let dir = std::env::temp_dir().join(format!("m365-reset-{}", uuid::Uuid::now_v7()));
    let rt = runtime::Runtime::new(figment::Figment::new(), dir);
    let latch = m365::latch::shared(&rt);
    let _ = latch.fail("closed");
    assert!(latch.check().is_err());
    m365::host::signin_reset(&rt).await;
    assert!(latch.check().is_ok());
    assert!(latch.info().is_none());
}

#[tokio::test]
async fn concurrent_calls_for_graph_and_outlook_make_one_interactive_request() {
    let host = FakeHost::slow(
        Box::new(|_| vec![not_signed_in("closed")]),
        Duration::from_millis(50),
    );
    let src = Arc::new(source(host.clone()));
    let (a, b) = tokio::join!(src.token(Resource::Graph), src.token(Resource::Outlook));
    assert!(matches!(a, Err(TokenError::SigninFailed { .. })), "{a:?}");
    assert!(matches!(b, Err(TokenError::SigninFailed { .. })), "{b:?}");
    assert_eq!(
        host.requests.lock().len(),
        1,
        "the second call queued behind the first and saw its latch"
    );
}

#[tokio::test(start_paused = true)]
async fn unavailable_and_no_host_do_not_latch() {
    let host = FakeHost::new(Box::new(|_| {
        vec![M365TokenAnswer::Failed {
            error: M365TokenFailure::Unavailable,
            message: "no presence token".into(),
        }]
    }));
    let src = source(host.clone());
    for _ in 0..2 {
        let err = src.token(Resource::Presence).await.unwrap_err();
        assert!(
            matches!(err, TokenError::Unavailable(Resource::Presence)),
            "{err:?}"
        );
    }
    assert_eq!(host.requests.lock().len(), 2);
    assert!(src.latch_info().is_none());

    let host = FakeHost::new(Box::new(|_| vec![]));
    let src = source(host.clone());
    for _ in 0..2 {
        let err = src.token(Resource::Graph).await.unwrap_err();
        assert!(matches!(err, TokenError::NoHost), "{err:?}");
    }
    assert_eq!(host.requests.lock().len(), 2);
    assert!(src.latch_info().is_none());
}

/// Claims at once, answers the token after 60 s (the user signing in).
struct Late(String);

#[async_trait::async_trait]
impl TokenHost for Late {
    async fn request(&self, _: M365TokenRequest) -> UnboundedReceiver<M365TokenAnswer> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let t = self.0.clone();
        tokio::spawn(async move {
            let _ = tx.send(M365TokenAnswer::Claimed {
                client: "mac".into(),
            });
            tokio::time::sleep(Duration::from_secs(60)).await;
            let _ = tx.send(token(t));
            tokio::time::sleep(Duration::from_secs(3600)).await;
        });
        rx
    }

    fn done(&self, _: M365TokenRequestId) {}

    fn invalidated(&self, _: Resource) {}
}

#[tokio::test(start_paused = true)]
async fn a_claim_extends_the_wait_past_the_claim_window() {
    let t = jwt(now_s() + 3600);
    let src = EngineTokenSource::with_host(
        Arc::new(Late(t.clone())),
        Duration::from_secs(3),
        Duration::from_secs(180),
    );
    assert_eq!(src.token(Resource::Presence).await.unwrap(), t);
}

#[tokio::test]
async fn failures_map_to_token_errors_and_expired_tokens_are_refused() {
    for (failure, check) in [
        // `not_signed_in` and `other` are failed sign-ins: latched, reason kept (F5/F6).
        (
            M365TokenFailure::NotSignedIn,
            (|e: &TokenError| matches!(e, TokenError::SigninFailed { reason, .. } if reason == "closed"))
                as fn(&TokenError) -> bool,
        ),
        (M365TokenFailure::Unavailable, |e| {
            matches!(e, TokenError::Unavailable(Resource::Outlook))
        }),
        (
            M365TokenFailure::Other,
            |e| matches!(e, TokenError::SigninFailed { reason, .. } if reason == "closed"),
        ),
    ] {
        let host = FakeHost::new(Box::new(move |_| {
            vec![M365TokenAnswer::Failed {
                error: failure,
                message: "closed".into(),
            }]
        }));
        let err = source(host).token(Resource::Outlook).await.unwrap_err();
        assert!(check(&err), "{failure:?} → {err:?}");
    }

    let host = FakeHost::new(Box::new(|_| vec![token(jwt(now_s() - 10))]));
    assert!(source(host).token(Resource::Graph).await.is_err());

    // An opaque (non-JWT) token is a personal account's: refused with that reason.
    let host = FakeHost::new(Box::new(|_| {
        vec![M365TokenAnswer::Token {
            token: "EwBopaque".into(),
            expires_at_ms: (now_s() + 3600) * 1000,
            origin: None,
            account: None,
        }]
    }));
    let err = source(host).token(Resource::Graph).await.unwrap_err();
    assert!(
        err.to_string().contains("personal Microsoft account"),
        "{err}"
    );

    // A Graph token handed over as the Outlook token is refused; an unknown audience is not.
    let graph =
        jwt_with(serde_json::json!({"exp": now_s() + 3600, "aud": "https://graph.microsoft.com"}));
    let host = FakeHost::new(Box::new(move |_| vec![token(graph.clone())]));
    assert!(source(host).token(Resource::Outlook).await.is_err());
    let unknown = jwt_with(
        serde_json::json!({"exp": now_s() + 3600, "aud": "a1b2c3d4-0000-0000-0000-000000000000"}),
    );
    let u = unknown.clone();
    let host = FakeHost::new(Box::new(move |_| vec![token(u.clone())]));
    assert_eq!(
        source(host).token(Resource::Outlook).await.unwrap(),
        unknown
    );
    let guid = jwt_with(
        serde_json::json!({"exp": now_s() + 3600, "aud": "00000003-0000-0000-c000-000000000000"}),
    );
    let g = guid.clone();
    let host = FakeHost::new(Box::new(move |_| vec![token(g.clone())]));
    assert_eq!(
        source(host).token(Resource::Graph).await.unwrap(),
        guid,
        "Graph's app-id audience"
    );
}

#[tokio::test]
async fn an_account_change_drops_every_cached_token() {
    let exp = now_s() + 3600;
    let a_graph = jwt_with(
        serde_json::json!({"exp": exp, "aud": "https://graph.microsoft.com", "tid": "t", "oid": "alice"}),
    );
    let a_outlook = jwt_with(
        serde_json::json!({"exp": exp, "aud": "https://outlook.office.com", "tid": "t", "oid": "alice"}),
    );
    let b_graph = jwt_with(
        serde_json::json!({"exp": exp, "aud": "https://graph.microsoft.com", "tid": "t", "oid": "bob"}),
    );
    let b_outlook = jwt_with(
        serde_json::json!({"exp": exp, "aud": "https://outlook.office.com", "tid": "t", "oid": "bob"}),
    );
    let seq = Arc::new(Mutex::new(vec![
        b_outlook.clone(),
        b_graph.clone(),
        a_outlook.clone(),
        a_graph.clone(),
    ]));
    let host = FakeHost::new(Box::new(move |_| vec![token(seq.lock().pop().unwrap())]));
    let src = source(host.clone());
    assert_eq!(src.token(Resource::Graph).await.unwrap(), a_graph);
    assert_eq!(src.token(Resource::Outlook).await.unwrap(), a_outlook);
    src.invalidate(Resource::Graph);
    assert_eq!(src.token(Resource::Graph).await.unwrap(), b_graph);
    // Bob's Graph token arrived: Alice's cached Outlook token must not be served any more.
    assert_eq!(src.token(Resource::Outlook).await.unwrap(), b_outlook);
    assert_eq!(host.requests.lock().len(), 4);
}

#[tokio::test]
async fn a_claims_challenge_rides_on_the_next_request() {
    let host = FakeHost::new(Box::new(|_| vec![token(jwt(now_s() + 3600))]));
    let src = source(host.clone());
    src.token(Resource::Graph).await.unwrap();
    src.invalidate_after_rejection(Resource::Graph, true);
    src.token(Resource::Graph).await.unwrap();
    let reqs = host.requests.lock();
    assert!(reqs[1].after_rejection && reqs[1].claims_challenge);
}

#[test]
fn an_answer_never_debug_prints_its_token() {
    let a = token("secret-token-value".into());
    assert!(!format!("{a:?}").contains("secret-token-value"));
}

/// The fake desktop: answers each `M365TokenRequest` over the real RPC dispatch.
#[derive(kameo::Actor)]
struct Desktop {
    rpc: jsonrpsee::Methods,
    stranger: jsonrpsee::Methods,
    token: String,
    invalidations: Arc<Mutex<Vec<Resource>>>,
}

async fn answer(rpc: &jsonrpsee::Methods, id: M365TokenRequestId, a: M365TokenAnswer) -> bool {
    rpc.call("m365_token_answer", (id, a))
        .await
        .expect("m365_token_answer")
}

impl Message<M365TokenRequest> for Desktop {
    type Reply = ();

    async fn handle(&mut self, r: M365TokenRequest, _: &mut Context<Self, ()>) {
        let (rpc, stranger, t) = (self.rpc.clone(), self.stranger.clone(), self.token.clone());
        tokio::spawn(async move {
            let claim = |c: &str| M365TokenAnswer::Claimed { client: c.into() };
            assert!(answer(&rpc, r.id, claim("mac")).await, "claim refused");
            assert!(
                !answer(&stranger, r.id, claim("other")).await,
                "second claim taken"
            );
            assert!(
                !answer(&stranger, r.id, token("not-yours".into())).await,
                "a non-claimer's token was taken"
            );
            assert!(
                answer(&rpc, r.id, token(t)).await,
                "claimer's token refused"
            );
            assert!(
                !answer(&rpc, r.id, token("again".into())).await,
                "a resolved request took another answer"
            );
        });
    }
}

impl Message<M365TokenInvalidate> for Desktop {
    type Reply = ();

    async fn handle(&mut self, r: M365TokenInvalidate, _: &mut Context<Self, ()>) {
        self.invalidations.lock().push(r.resource);
    }
}

#[tokio::test]
async fn round_trip_over_the_bus_and_rpc() {
    use kameo::actor::Spawn as _;
    let dir = std::env::temp_dir().join(format!("m365-host-{}", uuid::Uuid::now_v7()));
    let rt = runtime::Runtime::new(figment::Figment::new(), dir);
    m365::declare_wire(&rt).await.expect("declare wire");
    let app = || {
        let m = m365::rpc_module(rpc_core::Server::new(rt.clone())).module;
        let mut m: jsonrpsee::Methods = m.into();
        let (peer, conn) = rpc_core::RpcPeer::open();
        m.extensions_mut().insert(peer);
        (m, conn)
    };
    let (rpc, _c1) = app();
    let (stranger, _c2) = app();
    let t = jwt(now_s() + 3600);
    let invalidations = Arc::new(Mutex::new(Vec::new()));
    let desktop = Desktop::spawn(Desktop {
        rpc,
        stranger,
        token: t.clone(),
        invalidations: invalidations.clone(),
    });
    rt.subscribe::<Desktop, M365TokenRequest>(&desktop).await;
    rt.subscribe::<Desktop, M365TokenInvalidate>(&desktop).await;

    let src = EngineTokenSource::new(rt.clone());
    assert_eq!(src.token(Resource::Graph).await.expect("token"), t);
    src.invalidate(Resource::Graph);
    for _ in 0..100 {
        if !invalidations.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*invalidations.lock(), vec![Resource::Graph]);
}

/// Claims each request, says it shows the sign-in window, never answers; records cancels.
#[derive(kameo::Actor)]
struct Canceller {
    rpc: jsonrpsee::Methods,
    seen: Arc<Mutex<Vec<M365TokenRequestId>>>,
    cancelled: Arc<Mutex<Vec<M365TokenCancel>>>,
}

impl Message<M365TokenRequest> for Canceller {
    type Reply = ();

    async fn handle(&mut self, r: M365TokenRequest, _: &mut Context<Self, ()>) {
        self.seen.lock().push(r.id);
        let rpc = self.rpc.clone();
        tokio::spawn(async move {
            let claim = M365TokenAnswer::Claimed {
                client: "mac".into(),
            };
            assert!(answer(&rpc, r.id, claim).await);
            assert!(answer(&rpc, r.id, signin("mac")).await);
        });
    }
}

impl Message<M365TokenCancel> for Canceller {
    type Reply = ();

    async fn handle(&mut self, c: M365TokenCancel, _: &mut Context<Self, ()>) {
        self.cancelled.lock().push(c);
    }
}

#[tokio::test]
async fn a_dropped_call_publishes_cancel_and_clears_its_pending_entry() {
    use kameo::actor::Spawn as _;
    let dir = std::env::temp_dir().join(format!("m365-cancel-{}", uuid::Uuid::now_v7()));
    let rt = runtime::Runtime::new(figment::Figment::new(), dir);
    m365::declare_wire(&rt).await.expect("declare wire");
    let mut rpc: jsonrpsee::Methods = m365::rpc_module(rpc_core::Server::new(rt.clone()))
        .module
        .into();
    let (peer, _conn) = rpc_core::RpcPeer::open();
    rpc.extensions_mut().insert(peer);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let desktop = Canceller::spawn(Canceller {
        rpc: rpc.clone(),
        seen: seen.clone(),
        cancelled: cancelled.clone(),
    });
    rt.subscribe::<Canceller, M365TokenRequest>(&desktop).await;
    rt.subscribe::<Canceller, M365TokenCancel>(&desktop).await;

    let src = Arc::new(EngineTokenSource::new(rt.clone()));
    let s = src.clone();
    let call = tokio::spawn(async move { s.token(Resource::Graph).await });
    for _ in 0..400 {
        if !src.alert().items().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(src.alert().items().len(), 1, "the sign-in item is up");

    // The agent's cell is cancelled: the tool call's future is dropped.
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    for _ in 0..400 {
        if !cancelled.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let id = seen.lock()[0];
    assert_eq!(
        *cancelled.lock(),
        vec![M365TokenCancel {
            id,
            resource: Resource::Graph
        }]
    );
    assert!(
        !answer(&rpc, id, token(jwt(now_s() + 3600))).await,
        "the pending entry is gone: a late token is refused"
    );
    assert!(
        src.alert().items().is_empty(),
        "the item went with the call"
    );
    assert!(
        src.latch_info().is_none(),
        "a cancel is not a failed sign-in"
    );
}

/// A desktop the test drives by hand: each request's answer channel is kept for the test.
#[derive(Default)]
struct Manual {
    open: Mutex<
        Vec<(
            M365TokenRequest,
            tokio::sync::mpsc::UnboundedSender<M365TokenAnswer>,
        )>,
    >,
}

impl Manual {
    async fn wait_requests(&self, n: usize) {
        for _ in 0..1000 {
            if self.open.lock().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{n} requests never arrived");
    }

    fn send(&self, i: usize, a: M365TokenAnswer) {
        let _ = self.open.lock()[i].1.send(a);
    }
}

#[async_trait::async_trait]
impl TokenHost for Manual {
    async fn request(&self, req: M365TokenRequest) -> UnboundedReceiver<M365TokenAnswer> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.open.lock().push((req, tx));
        rx
    }

    fn done(&self, _: M365TokenRequestId) {}

    fn invalidated(&self, _: Resource) {}
}

fn signin(machine: &str) -> M365TokenAnswer {
    M365TokenAnswer::SigninRequired {
        machine: machine.into(),
    }
}

fn waiter(tool: &str) -> m365::alert::Waiter {
    m365::alert::Waiter {
        session: Some("01900000-0000-7000-8000-000000000001".into()),
        tool: tool.into(),
    }
}

/// Two tools wait at once (Graph and Outlook): one sign-in request at a time reaches the desktop
/// (F5), one item names the machine and a waiting tool, and it clears with the token.
#[tokio::test]
async fn signin_required_raises_one_item_cleared_by_the_token() {
    let host = Arc::new(Manual::default());
    let src = Arc::new(EngineTokenSource::with_host(
        host.clone(),
        Duration::from_secs(3),
        Duration::from_secs(600),
    ));
    let alert = src.alert();
    let notified = Arc::new(AtomicUsize::new(0));
    let n = notified.clone();
    alert.set_notify(move || {
        n.fetch_add(1, Ordering::SeqCst);
    });
    let (s1, s2) = (src.clone(), src.clone());
    let graph = tokio::spawn(
        m365::alert::WAITER.scope(waiter("m365_calendar_view"), async move {
            s1.token(Resource::Graph).await
        }),
    );
    let outlook = tokio::spawn(
        m365::alert::WAITER.scope(waiter("m365_mail_search"), async move {
            s2.token(Resource::Outlook).await
        }),
    );
    host.wait_requests(1).await;
    host.send(0, signin("Sky's MacBook"));
    for _ in 0..200 {
        if !alert.items().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        host.open.lock().len(),
        1,
        "the second call waits behind the sign-in, unpublished"
    );
    let items = alert.items();
    assert_eq!(items.len(), 1, "one item for two waiting calls");
    let item = &items[0];
    assert_eq!(item.id, m365::alert::ITEM_ID);
    assert_eq!(item.title, "Sign in to Microsoft 365");
    let detail = item.detail.as_deref().unwrap();
    assert!(detail.contains("Sky's MacBook"), "{detail}");
    assert!(detail.contains("m365_"), "{detail}");
    assert_eq!(
        item.session.as_deref(),
        Some("01900000-0000-7000-8000-000000000001")
    );
    assert_eq!(item.actions.len(), 1);
    assert_eq!(item.actions[0].method, "m365_signin_show");
    assert_eq!(
        item.actions[0].params.get("machine").map(String::as_str),
        Some("Sky's MacBook")
    );
    assert_eq!(notified.load(Ordering::SeqCst), 1, "raised once");

    // The signed-in desktop answers the first request, then the second at once.
    let t = jwt(now_s() + 3600);
    host.send(0, token(t.clone()));
    host.wait_requests(2).await;
    assert!(
        alert.items().is_empty(),
        "cleared once the waiting request has its token"
    );
    host.send(1, token(t.clone()));
    assert_eq!(graph.await.unwrap().unwrap(), t);
    assert_eq!(outlook.await.unwrap().unwrap(), t);
    assert!(alert.items().is_empty());
    assert_eq!(
        notified.load(Ordering::SeqCst),
        2,
        "raised once, cleared once"
    );
}

#[tokio::test]
async fn closing_the_window_clears_the_item() {
    let host = Arc::new(Manual::default());
    let src = Arc::new(EngineTokenSource::with_host(
        host.clone(),
        Duration::from_secs(3),
        Duration::from_secs(600),
    ));
    let s = src.clone();
    let call = tokio::spawn(async move { s.token(Resource::Graph).await });
    host.wait_requests(1).await;
    host.send(0, signin("mac"));
    for _ in 0..200 {
        if !src.alert().items().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(src.alert().items().len(), 1);
    host.send(
        0,
        M365TokenAnswer::Failed {
            error: M365TokenFailure::NotSignedIn,
            message: "the sign-in window was closed".into(),
        },
    );
    let err = call.await.unwrap().unwrap_err();
    assert!(
        matches!(&err, TokenError::SigninFailed { reason, .. } if reason == "the sign-in window was closed"),
        "{err:?}"
    );
    assert!(src.alert().items().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_sign_in_timeout_marks_the_item_failed_with_the_retry_hint() {
    let host = Arc::new(Manual::default());
    let src = Arc::new(EngineTokenSource::with_host(
        host.clone(),
        Duration::from_secs(3),
        Duration::from_secs(600),
    ));
    let s = src.clone();
    let call = tokio::spawn(
        m365::alert::WAITER.scope(waiter("m365_calendar_view"), async move {
            s.token(Resource::Graph).await
        }),
    );
    host.wait_requests(1).await;
    // The claim window (3 s) passes: a `signin_required` alone keeps the request alive.
    host.send(0, signin("mac"));
    let started = tokio::time::Instant::now();
    let err = call.await.unwrap().unwrap_err();
    assert!(matches!(err, TokenError::SigninFailed { .. }), "{err:?}");
    assert!(
        started.elapsed() >= Duration::from_secs(599),
        "{:?}",
        started.elapsed()
    );
    let items = src.alert().items();
    assert_eq!(items.len(), 1);
    assert!(items[0].id.starts_with(m365::alert::FAILED_PREFIX));
    assert_eq!(items[0].title, "Microsoft 365 sign-in timed out");
    let detail = items[0].detail.as_deref().unwrap();
    assert!(
        detail.contains("10 minutes") && detail.contains("retry"),
        "{detail}"
    );
    assert!(items[0].actions.is_empty());
    assert!(items[0].expires_ms.is_some());
}

/// Claims every request and never answers.
#[derive(kameo::Actor)]
struct Claimer {
    rpc: jsonrpsee::Methods,
    seen: Arc<Mutex<Vec<u64>>>,
}

impl Message<M365TokenRequest> for Claimer {
    type Reply = ();

    async fn handle(&mut self, r: M365TokenRequest, _: &mut Context<Self, ()>) {
        self.seen.lock().push(r.timeout_ms);
        let rpc = self.rpc.clone();
        tokio::spawn(async move {
            assert!(
                answer(
                    &rpc,
                    r.id,
                    M365TokenAnswer::Claimed {
                        client: "mac".into()
                    }
                )
                .await
            );
        });
    }
}

#[tokio::test]
async fn the_wait_after_a_claim_comes_from_config() {
    use kameo::actor::Spawn as _;
    let default = runtime::Runtime::new(figment::Figment::new(), std::env::temp_dir());
    assert_eq!(
        EngineTokenSource::new(default).signin_wait(),
        Duration::from_secs(600)
    );

    let cfg = figment::Figment::from(figment::providers::Serialized::default(
        "m365",
        serde_json::json!({ "signin_wait_secs": 1 }),
    ));
    let dir = std::env::temp_dir().join(format!("m365-wait-{}", uuid::Uuid::now_v7()));
    let rt = runtime::Runtime::new(cfg, dir);
    m365::declare_wire(&rt).await.expect("declare wire");
    let mut rpc: jsonrpsee::Methods = m365::rpc_module(rpc_core::Server::new(rt.clone()))
        .module
        .into();
    let (peer, _conn) = rpc_core::RpcPeer::open();
    rpc.extensions_mut().insert(peer);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let claimer = Claimer::spawn(Claimer {
        rpc,
        seen: seen.clone(),
    });
    rt.subscribe::<Claimer, M365TokenRequest>(&claimer).await;
    let src = EngineTokenSource::new(rt);
    assert_eq!(src.signin_wait(), Duration::from_secs(1));
    let started = std::time::Instant::now();
    let err = src.token(Resource::Graph).await.unwrap_err();
    assert!(matches!(err, TokenError::SigninFailed { .. }), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(*seen.lock(), vec![1000]);
}
