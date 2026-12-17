//! `EngineTokenSource`: caching by JWT `exp`, single flight, claim/answer timing, failure
//! mapping, invalidation — against a scripted desktop, and once end to end through the real
//! event bus and the `m365_token_answer` RPC dispatch.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use kameo::message::{Context, Message};
use m365::host::{EngineTokenSource, TokenHost};
use m365::wire::{
    M365TokenAnswer, M365TokenFailure, M365TokenInvalidate, M365TokenRequest, M365TokenRequestId,
};
use m365::{Resource, TokenError, TokenSource};
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedReceiver;

fn jwt(exp_s: u64) -> String {
    let e = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    format!(
        "{}.{}.sig",
        e.encode(br#"{"alg":"RS256"}"#),
        e.encode(serde_json::json!({"exp": exp_s, "aud": "https://graph.microsoft.com"}).to_string())
    )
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
    assert_eq!(host.requests.lock().len(), 1, "one request for three callers");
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
    let err = source(host.clone()).token(Resource::Graph).await.unwrap_err();
    assert!(matches!(err, TokenError::NotSignedIn(_)), "{err:?}");
    assert_eq!(host.done.load(Ordering::SeqCst), 1);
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
        (
            M365TokenFailure::NotSignedIn,
            (|e: &TokenError| matches!(e, TokenError::NotSignedIn(m) if m == "closed")) as fn(&TokenError) -> bool,
        ),
        (M365TokenFailure::Unavailable, |e| {
            matches!(e, TokenError::Unavailable(Resource::Outlook))
        }),
        (M365TokenFailure::Other, |e| matches!(e, TokenError::Other(_))),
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

    // An opaque (non-JWT) token falls back to `expires_at_ms`.
    let host = FakeHost::new(Box::new(|_| {
        vec![M365TokenAnswer::Token {
            token: "opaque".into(),
            expires_at_ms: (now_s() + 3600) * 1000,
            origin: None,
        }]
    }));
    let src = source(host.clone());
    assert_eq!(src.token(Resource::Graph).await.unwrap(), "opaque");
    src.token(Resource::Graph).await.unwrap();
    assert_eq!(host.requests.lock().len(), 1);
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
            assert!(!answer(&stranger, r.id, claim("other")).await, "second claim taken");
            assert!(
                !answer(&stranger, r.id, token("not-yours".into())).await,
                "a non-claimer's token was taken"
            );
            assert!(answer(&rpc, r.id, token(t)).await, "claimer's token refused");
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
