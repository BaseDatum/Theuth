//! Lane 1's side of the chat host (251 §3): [`Backend`] implements lane 2's
//! [`http::ChatBackend`] over the engine, [`Handler`] is the `share::chat::ChatHandler` the
//! plugin installs, and [`EdgeMount`] is the [`engine::Mount`] over `share::chat`.

use std::io::Read as _;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, OnceLock};

use ::http::{Response, StatusCode};
use bytes::Bytes;
use futures::{SinkExt as _, StreamExt as _};
use serde::Deserialize;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_util::sync::CancellationToken;

use crate::engine::{self, Engine};
use crate::http::{self, ApiCall, ChatBackend, GuestSocket};
use crate::model::ChatShareEndedBy;
use crate::socket::{self, WsIn, WsOut};

/// The guest bundle (lane 3's single-file build, `assets/guest.html`), gzipped by `build.rs`.
pub static GUEST_HTML_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/guest.html.gz"));

/// The guest bundle, inflated from [`GUEST_HTML_GZ`] once, on first use.
pub fn guest_html() -> &'static str {
    static HTML: LazyLock<String> = LazyLock::new(|| {
        let mut html = String::new();
        flate2::read::GzDecoder::new(GUEST_HTML_GZ)
            .read_to_string(&mut html)
            .expect("build.rs gzipped the UTF-8 guest.html");
        html
    });
    &HTML
}

#[derive(Deserialize)]
struct ApiBody {
    token: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// [`ChatBackend`] over the engine.
pub struct Backend(pub Arc<Engine>);

#[async_trait::async_trait]
impl ChatBackend for Backend {
    async fn api(
        &self,
        call: ApiCall,
        body: Bytes,
        visitor: SocketAddr,
    ) -> (StatusCode, serde_json::Value) {
        let Ok(b) = serde_json::from_slice::<ApiBody>(&body) else {
            return (
                StatusCode::BAD_REQUEST,
                serde_json::json!({"error": "bad_request"}),
            );
        };
        let a = match call {
            ApiCall::Open => self.0.api_open(&b.token, visitor.ip()).await,
            ApiCall::Join => {
                self.0
                    .api_join(
                        &b.token,
                        b.key.as_deref(),
                        b.name.as_deref().unwrap_or_default(),
                        visitor.ip(),
                    )
                    .await
            }
        };
        (
            StatusCode::from_u16(a.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            a.body,
        )
    }

    async fn socket(&self, ws: GuestSocket, visitor: SocketAddr, stop: CancellationToken) {
        let (mut sink, mut stream) = ws.split();
        let (in_tx, in_rx) = tokio::sync::mpsc::channel(64);
        let (out_tx, mut out_rx) = socket::channel();
        let run = tokio::spawn(socket::run(self.0.clone(), visitor.ip(), in_rx, out_tx));
        let mut stopping = false;
        loop {
            tokio::select! {
                biased;
                out = out_rx.recv() => match out {
                    Some(WsOut::Text(t)) => {
                        if sink.send(Message::Text(t.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(WsOut::Close(code, reason)) => {
                        let _ = sink
                            .send(Message::Close(Some(CloseFrame {
                                code: CloseCode::from(code),
                                reason: reason.into(),
                            })))
                            .await;
                        break;
                    }
                    None => break,
                },
                msg = stream.next() => {
                    let frame = match msg {
                        Some(Ok(Message::Text(t))) => WsIn::Text(t.to_string()),
                        Some(Ok(Message::Binary(_))) => WsIn::Binary,
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => WsIn::Close,
                    };
                    let closing = matches!(frame, WsIn::Close);
                    if in_tx.send(frame).await.is_err() || closing {
                        break;
                    }
                }
                _ = stop.cancelled(), if !stopping => {
                    // The mount stopped: `on_stopped` ends the shares, which closes `run` with
                    // its `closed` frame; keep pumping until it does (the router's grace bounds it).
                    stopping = true;
                }
            }
        }
        drop(in_tx);
        let _ = run.await;
    }

    async fn file(&self, handle: &str, head: bool) -> Response<share::proxy::Body> {
        let not_found = || {
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(share::proxy::full(Bytes::new()))
                .expect("static response")
        };
        let Some(f) = self.0.file(handle) else {
            return not_found();
        };
        let bytes = if head {
            Bytes::new()
        } else {
            match tokio::fs::read(&f.path).await {
                Ok(b) => Bytes::from(b),
                Err(_) => return not_found(),
            }
        };
        let name: String = f
            .name
            .chars()
            .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
            .collect();
        let disposition = if f.inline {
            format!("inline; filename=\"{name}\"")
        } else {
            format!("attachment; filename=\"{name}\"")
        };
        Response::builder()
            .status(StatusCode::OK)
            .header(::http::header::CONTENT_TYPE, f.mime)
            .header(::http::header::CONTENT_DISPOSITION, disposition)
            .body(share::proxy::full(bytes))
            .unwrap_or_else(|_| not_found())
    }
}

/// The `share::chat::ChatHandler` the plugin installs.
pub struct Handler {
    engine: Arc<Engine>,
    /// Built on the first chat-host request: the page is inflated and its CSP hashed then, not
    /// at engine start.
    router: OnceLock<http::Router>,
}

impl Handler {
    /// Over `engine`, serving [`guest_html`] (and [`GUEST_HTML_GZ`] as is to browsers that take
    /// gzip).
    pub fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            router: OnceLock::new(),
        }
    }

    fn router(&self) -> &http::Router {
        self.router.get_or_init(|| {
            http::Router::new(guest_html(), Arc::new(Backend(self.engine.clone())))
                .with_gzipped(GUEST_HTML_GZ)
        })
    }
}

#[async_trait::async_trait]
impl share::chat::ChatHandler for Handler {
    async fn handle(
        &self,
        req: share::chat::Request<share::chat::ReqBody>,
        rest: &str,
        visitor: SocketAddr,
        stop: CancellationToken,
    ) -> share::chat::Response<share::chat::RespBody> {
        self.router().handle(req, rest, visitor, stop).await
    }

    fn on_stopped(&self, by: share::model::StoppedBy) {
        let ended = match by {
            share::model::StoppedBy::SwitchOff => ChatShareEndedBy::SwitchOff,
            share::model::StoppedBy::User => ChatShareEndedBy::StopAll,
            _ => ChatShareEndedBy::Edge,
        };
        let engine = self.engine.clone();
        tokio::spawn(async move { engine.end_all(ended, None).await });
    }

    async fn has_live(&self) -> bool {
        self.engine.has_live()
    }
}

/// [`engine::Mount`] over lane 2's `share::chat`.
pub struct EdgeMount;

#[async_trait::async_trait]
impl engine::Mount for EdgeMount {
    async fn precheck(&self) -> anyhow::Result<()> {
        share::chat::precheck().await
    }

    async fn ensure(
        &self,
        consent: Option<share::engine::Consent>,
        via: &str,
    ) -> anyhow::Result<String> {
        let consent =
            consent.ok_or_else(|| anyhow::anyhow!("this needs the owner's own approval"))?;
        Ok(share::chat::ensure(consent, via.to_owned()).await?.host)
    }

    async fn release(&self) -> anyhow::Result<()> {
        share::chat::release().await
    }

    async fn host(&self) -> Option<String> {
        share::chat::status().await.map(|m| m.host)
    }
}
