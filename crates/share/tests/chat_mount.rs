//! Design 251 lane 5: the `Source::Chat` mount as the `share` crate's public API exposes it.
//!
//! `share::chat::install_handler` is process-global and first-wins, so every test of this binary
//! shares one [`Recorder`] ([`recorder`]). Before installing it, [`recorder`] drives one request
//! through a proxy with no handler installed and keeps the answer in [`NO_HANDLER`], which
//! `chat_mount_headers` asserts: that way the 503 check is deterministic whatever test runs first.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt as _, Empty};
use parking_lot::Mutex;
use share::chat::{ChatHandler, ReqBody, RespBody};
use share::config::Expiry;
use share::edge::Attachment as _;
use share::engine::{CallOrigin, Consent};
use share::model::{Access, ApprovedBy, CreatedBy, Share, ShareState, Source, StoppedBy};
use share::proxy::Proxy;
use share::routes::{Mount, Table};
use share::sources::{NoOwnPorts, NoProcessCheck, OwnListeners, PortGuard};
use share::store::Store;
use share::tools::{Plan, PublishArgs, SourceArg};
use share::{Engine, Hooks, ShareConfig};
use tokio_util::sync::CancellationToken;

const HOST: &str = "chat.sky.tun.zip";
const MARK: &str = "chat-handler";

/// The test `ChatHandler`: answers [`MARK`], keeps every `stop` token it was handed (as a
/// long-lived guest socket would) and records every `on_stopped`.
#[derive(Default)]
struct Recorder {
    stopped: Mutex<Vec<StoppedBy>>,
    sockets: Mutex<Vec<(String, CancellationToken)>>,
}

#[async_trait::async_trait]
impl ChatHandler for Recorder {
    async fn handle(
        &self,
        _req: Request<ReqBody>,
        rest: &str,
        _visitor: SocketAddr,
        stop: CancellationToken,
    ) -> Response<RespBody> {
        self.sockets.lock().push((rest.to_owned(), stop));
        share::proxy::text(StatusCode::OK, MARK)
    }

    fn on_stopped(&self, by: StoppedBy) {
        self.stopped.lock().push(by);
    }

    /// `true`, so a resumed chat mount stays up across `Engine::start`.
    async fn has_live(&self) -> bool {
        true
    }
}

impl Recorder {
    fn socket(&self, rest: &str) -> Option<CancellationToken> {
        self.sockets
            .lock()
            .iter()
            .find(|(r, _)| r == rest)
            .map(|(_, t)| t.clone())
    }
}

/// The answer of a chat mount while no handler was installed: status, body, `Set-Cookie` count.
static NO_HANDLER: LazyLock<(StatusCode, Bytes, usize)> = LazyLock::new(|| {
    futures::executor::block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let (p, _table) = chat_proxy(dir.path(), "probe");
        let r = p.handle(get("/c/"), visitor(), HOST).await;
        let status = r.status();
        let cookies = r.headers().get_all(header::SET_COOKIE).iter().count();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        (status, body, cookies)
    })
});

/// The process-wide handler, installed once, after the no-handler probe ran.
static RECORDER: LazyLock<Arc<Recorder>> = LazyLock::new(|| {
    LazyLock::force(&NO_HANDLER);
    let r = Arc::new(Recorder::default());
    assert!(
        share::chat::install_handler(r.clone()),
        "another chat handler was installed in this test binary"
    );
    assert!(
        !share::chat::install_handler(Arc::new(Recorder::default())),
        "install_handler is first-wins"
    );
    r
});

fn recorder() -> Arc<Recorder> {
    RECORDER.clone()
}

fn visitor() -> SocketAddr {
    "198.51.100.42:54321".parse().unwrap()
}

fn get(path: &str) -> Request<Empty<Bytes>> {
    Request::get(path)
        .header(header::HOST, HOST)
        .header(header::ACCEPT, "text/html")
        .body(Empty::new())
        .unwrap()
}

/// A visitor proxy built from the crate's public parts, routing one `Source::Chat` mount on
/// [`HOST`]. The mount is deliberately gated (password + interstitial): a chat mount must never
/// reach the gate, so neither may show.
fn chat_proxy(dir: &Path, share_id: &str) -> (Proxy, Arc<Table>) {
    let table = Arc::new(Table::default());
    table.insert(Mount {
        share: share_id.into(),
        host: HOST.into(),
        prefix: String::new(),
        source: Source::Chat,
        access: Access::Password,
        interstitial: true,
        domain: "tun.zip".into(),
        dir: None,
    });
    let key = share::gate::load_key(&dir.join("cookie.key")).unwrap();
    let proxy = Proxy {
        table: table.clone(),
        ports: PortGuard {
            own: Arc::new(NoOwnPorts),
            process: Arc::new(NoProcessCheck),
        },
        gate: Arc::new(share::gate::Gate::new(key)),
    };
    (proxy, table)
}

/// An engine on a temp data dir, no edge (no dialer, no delegation): nothing dials.
async fn engine() -> (tempfile::TempDir, Arc<Engine>) {
    let dir = tempfile::Builder::new().prefix("data").tempdir().unwrap();
    let store = Store::open(&dir.path().join("share.sqlite")).await.unwrap();
    let hooks = Hooks {
        dialer: None,
        delegation: None,
        name_keys: None,
        own_ports: Arc::new(OwnListeners),
        process: Arc::new(NoProcessCheck),
    };
    let e = Engine::new(
        ShareConfig::default(),
        store,
        dir.path().to_path_buf(),
        "me".into(),
        hooks,
        None,
    )
    .unwrap();
    (dir, e)
}

fn approved_by() -> ApprovedBy {
    ApprovedBy {
        approval_id: uuid::Uuid::now_v7().to_string(),
        surface: "owner".into(),
    }
}

/// The chat mount row `chat::ensure` writes: public, no interstitial, no expiry, live.
fn chat_row(id: &str) -> Share {
    Share {
        id: id.into(),
        engine: "me".into(),
        edge: "x".into(),
        domain: "tun.zip".into(),
        host: HOST.into(),
        path: "/".into(),
        url: format!("https://{HOST}/c/"),
        source: Source::Chat,
        access: Access::Public,
        interstitial: false,
        created_ms: 1,
        live_ms: Some(1),
        expires_ms: None,
        created_by: CreatedBy::Settings("chat_share".into()),
        approved_by: approved_by(),
        state: ShareState::Live,
        stopped_ms: None,
        stopped_by: None,
    }
}

/// An engine whose last run left the chat mount `id` up, started: the mount is routed again
/// (and kept, the handler reporting a live chat share).
async fn engine_with_chat_mount(id: &str) -> (tempfile::TempDir, Arc<Engine>) {
    let (d, e) = engine().await;
    let row = chat_row(id);
    e.store.set_enabled(true).await.unwrap();
    e.store.put(&row).await.unwrap();
    e.store.put_approval(&row, 0).await.unwrap();
    e.start().await.unwrap();
    assert!(
        e.hosts().contains(&HOST.to_owned()),
        "the chat mount is routed after start: {:?}",
        e.hosts()
    );
    (d, e)
}

/// The owner's consent, as a gated tool body sees it.
async fn consent() -> Consent {
    let approved = tools::Approved {
        id: tools::ApprovalId(uuid::Uuid::now_v7()),
        surface: "owner",
    };
    tools::approval::approved_scope(Some(approved), async { Consent::of_call() })
        .await
        .expect("an owner row is consent")
}

fn plan(source: Source, label: Option<&str>) -> Plan {
    Plan {
        source,
        label: label.map(str::to_owned),
        name: Some("sky".into()),
        path: "/".into(),
        expiry: Expiry::H8,
        access: Access::Public,
    }
}

async fn assert_cancelled(t: &CancellationToken, what: &str) {
    assert!(
        tokio::time::timeout(Duration::from_secs(1), t.cancelled())
            .await
            .is_ok(),
        "{what}: the chat socket's stop token was not cancelled within 1 s"
    );
}

/// 251 §3: neither `share_publish` (its plan), `Engine::publish`, `publish_previewed` nor
/// `publish_preview` takes `Source::Chat` or the reserved label `chat`; the random label draw
/// never yields `chat`.
#[tokio::test]
async fn share_publish_refuses_chat_label() {
    let _ = recorder();
    // share_publish's arguments: no chat source, and the label is reserved.
    let args = |v: serde_json::Value| serde_json::from_value::<PublishArgs>(v);
    assert!(
        args(serde_json::json!({"source": "chat"})).is_err(),
        "share_publish has no chat source"
    );
    let with_label = PublishArgs {
        source: SourceArg {
            port: Some(5173),
            dir: None,
        },
        label: Some("chat".into()),
        name: None,
        path: None,
        expiry: None,
        access: None,
    };
    let err =
        share::tools::plan(with_label, Expiry::H8, share::engine::random_bytes()).unwrap_err();
    assert!(err.contains("chat") && err.contains("reserved"), "{err}");

    // The random label draw never lands on `chat`, whatever the random bytes.
    for b in 0..=255u8 {
        for r in [
            [b; 6],
            [b, 0, 0, 0, 0, 0],
            [b, b.wrapping_add(1), 2, 3, 4, 5],
        ] {
            let p = share::tools::plan(
                PublishArgs {
                    source: SourceArg {
                        port: Some(5173),
                        dir: None,
                    },
                    label: None,
                    name: None,
                    path: None,
                    expiry: None,
                    access: None,
                },
                Expiry::H8,
                r,
            )
            .unwrap();
            assert_ne!(p.label.as_deref(), Some(share::chat::CHAT_LABEL), "{r:?}");
            assert!(p.label.is_some(), "a port source gets a random label");
        }
    }

    // The engine's publish paths, sharing on so a refusal is not the switch's.
    let (_d, e) = engine().await;
    e.store.set_enabled(true).await.unwrap();
    for p in [
        plan(Source::Chat, None),
        plan(Source::Chat, Some("chat")),
        plan(Source::Port(5173), Some("chat")),
    ] {
        let err = e
            .publish(p.clone(), CallOrigin::Settings, consent().await)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("chat"), "publish {p:?}: {err}");
        let preview = share::engine::PublishPreview {
            name: "sky".into(),
            url: format!("https://{HOST}/"),
            drawn: false,
        };
        let err = e
            .publish_previewed(p.clone(), CallOrigin::Settings, consent().await, preview)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("chat"), "publish_previewed {p:?}: {err}");
        let err = e.publish_preview(&p).await.unwrap_err().to_string();
        assert!(err.contains("chat"), "publish_preview {p:?}: {err}");
    }
    assert!(
        e.list().await.unwrap().is_empty(),
        "no row was written by a refused publish"
    );
}

/// 251 §6 T16: Stop all and the sharing switch going off stop the chat mount, reach
/// `ChatHandler::on_stopped` (`User` / `SwitchOff`) and take the mount out of the route table,
/// which cancels the `stop` token every open chat socket holds.
#[tokio::test]
async fn stop_all_drops_chat_sockets() {
    let rec = recorder();

    // A long-lived socket: the token `handle` got stays with the handler; the mount leaving the
    // route table (what `Engine::stop` does) must cancel it.
    let dir = tempfile::tempdir().unwrap();
    let (p, table) = chat_proxy(dir.path(), "chat-socket");
    let r = p.handle(get("/c/ws?t=stop_all"), visitor(), HOST).await;
    assert_eq!(r.status(), StatusCode::OK);
    let socket = rec
        .socket("/c/ws?t=stop_all")
        .expect("handle got the request");
    assert!(!socket.is_cancelled(), "a routed mount's socket stays open");
    assert!(table.remove("chat-socket"));
    assert_cancelled(&socket, "mount removed from the route table").await;

    // Stop all: the chat mount stops as `User`, leaves the route table, `on_stopped(User)`.
    let (_d1, e) = engine_with_chat_mount("chat-stop-all").await;
    let before = rec.stopped.lock().len();
    let out = e.stop_all().await.unwrap();
    assert!(out.stopped >= 1, "{out:?}");
    let row = e.store.get("chat-stop-all").await.unwrap().unwrap();
    assert_eq!(row.state, ShareState::Stopped);
    assert_eq!(row.stopped_by, Some(StoppedBy::User));
    assert!(
        !e.hosts().contains(&HOST.to_owned()),
        "Stop all left the chat host routed"
    );
    assert!(
        rec.stopped.lock()[before..].contains(&StoppedBy::User),
        "Stop all did not reach on_stopped(User): {:?}",
        rec.stopped.lock()
    );
    assert_eq!(
        share::chat::status().await,
        None,
        "no engine is registered globally"
    );

    // The switch going off: `SwitchOff`.
    let (_d2, e) = engine_with_chat_mount("chat-switch-off").await;
    let before = rec.stopped.lock().len();
    e.disable().await.unwrap();
    let row = e.store.get("chat-switch-off").await.unwrap().unwrap();
    assert_eq!(row.state, ShareState::Stopped);
    assert_eq!(row.stopped_by, Some(StoppedBy::SwitchOff));
    assert!(
        !e.hosts().contains(&HOST.to_owned()),
        "switch-off left the chat host routed"
    );
    assert!(
        rec.stopped.lock()[before..].contains(&StoppedBy::SwitchOff),
        "switch-off did not reach on_stopped(SwitchOff): {:?}",
        rec.stopped.lock()
    );
}

/// 251 §3 / §6 T17: a chat request reaches the handler before the share gate (no interstitial,
/// no password page, no `__Host-share-*` cookie) with `rest` carrying the query and the mount's
/// stop token; with no handler installed the answer is `503 chat sharing not ready`.
///
/// The guest app's own security headers (CSP, Referrer-Policy) come from `chatshare::http`,
/// which this crate does not depend on: they are not asserted here.
#[tokio::test]
async fn chat_mount_headers() {
    let rec = recorder();

    let (status, body, cookies) = NO_HANDLER.clone();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        String::from_utf8_lossy(&body).contains("chat sharing not ready"),
        "{body:?}"
    );
    assert_eq!(cookies, 0, "no cookie without a handler either");

    let dir = tempfile::tempdir().unwrap();
    let (p, table) = chat_proxy(dir.path(), "chat-headers");
    let r = p
        .handle(get("/c/api/open?t=headers"), visitor(), HOST)
        .await;
    assert_eq!(
        r.status(),
        StatusCode::OK,
        "the gate answered instead of the handler"
    );
    let cookies: Vec<_> = r.headers().get_all(header::SET_COOKIE).iter().collect();
    assert!(
        cookies.is_empty(),
        "the share gate set cookies on the chat host: {cookies:?}"
    );
    assert!(
        r.headers()
            .keys()
            .all(|k| !k.as_str().starts_with("x-share")),
        "{:?}",
        r.headers()
    );
    let token = rec
        .socket("/c/api/open?t=headers")
        .expect("the handler got `rest` with the query");
    assert!(!token.is_cancelled());
    let body = r.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body, MARK, "the body is the handler's, not an interstitial");

    // Another host than the SNI's name: misdirected, never the handler.
    let r = p.handle(get("/c/"), visitor(), "other.tun.zip").await;
    assert_eq!(r.status(), StatusCode::MISDIRECTED_REQUEST);

    assert!(table.remove("chat-headers"));
    assert_cancelled(&token, "chat-headers mount removed").await;
}
