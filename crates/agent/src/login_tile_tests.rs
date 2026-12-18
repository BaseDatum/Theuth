//! Provider sign-ins (`Login` on the `Agents` actor) through `oauth::begin`, against a mock IdP on
//! loopback (a test seam in `login_provider` points a made-up provider at it; no real provider is
//! touched): with `oauth_in_tile` on the authorize URL opens in the tile, off in the system
//! browser, and either way the loopback redirect completes the sign-in and the token is stored.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kameo::actor::{ActorRef, Spawn};
use runtime::Runtime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Agents, Login};

static PROVIDERS: Mutex<Option<HashMap<String, oauth::Provider>>> = Mutex::new(None);

/// The made-up provider `name` a test registered.
pub(crate) fn provider(name: &str) -> Option<oauth::Provider> {
    PROVIDERS.lock().unwrap().as_ref()?.get(name).cloned()
}

/// The host the engine would install, plus a client that follows the URL it is given.
#[derive(Default)]
struct Host {
    wanted: AtomicBool,
    tile_urls: Mutex<Vec<String>>,
    system_urls: Mutex<Vec<String>>,
    phases: Mutex<Vec<oauth::Phase>>,
}

#[async_trait::async_trait]
impl oauth::TileHost for Host {
    async fn wanted(&self) -> bool {
        self.wanted.load(Ordering::SeqCst)
    }

    async fn emit(
        &self,
        flow: &oauth::tile::FlowInfo,
        phase: oauth::Phase,
        _: Option<&str>,
    ) -> bool {
        if phase == oauth::Phase::Open {
            self.tile_urls.lock().unwrap().push(flow.url.clone());
            browse(flow.url.clone());
        }
        self.phases.lock().unwrap().push(phase);
        true
    }

    fn open_system(&self, url: &str) {
        self.system_urls.lock().unwrap().push(url.to_owned());
        browse(url.to_owned());
    }
}

/// The browser: follows the authorize URL's redirect to the loopback.
fn browse(url: String) {
    tokio::spawn(async move {
        let _ = reqwest::get(url).await;
    });
}

/// Tests here (and `login_unblock_tests`) share the process-wide host.
pub(crate) static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A mock IdP: `GET /authorize` redirects to `redirect_uri?code&state`; `POST /token` issues a
/// token pair. Returns its origin.
pub(crate) async fn idp() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 2048];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                let text = String::from_utf8_lossy(&head).into_owned();
                let line = text.lines().next().unwrap_or_default().to_owned();
                let target = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let resp = if line.starts_with("GET /authorize") {
                    let q: HashMap<String, String> = url::Url::parse(&format!("http://x{target}"))
                        .unwrap()
                        .query_pairs()
                        .into_owned()
                        .collect();
                    let to = format!("{}?code=mock-code&state={}", q["redirect_uri"], q["state"]);
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    // Drain the form body, then answer the token request.
                    let want = text
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    let have =
                        head.len() - head.windows(4).position(|w| w == b"\r\n\r\n").unwrap() - 4;
                    let mut body = vec![0u8; want.saturating_sub(have)];
                    let _ = sock.read_exact(&mut body).await;
                    let json = r#"{"access_token":"mock-access","refresh_token":"mock-refresh","expires_in":3600}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    )
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    origin
}

/// Point made-up provider `ns` at the mock IdP at `origin` (the `login_provider` test seam).
pub(crate) fn register(ns: &'static str, origin: &str) {
    PROVIDERS.lock().unwrap().get_or_insert_default().insert(
        ns.to_owned(),
        oauth::Provider {
            ns: Cow::Borrowed(ns),
            auth_url: Cow::Owned(format!("{origin}/authorize")),
            token_url: Cow::Owned(format!("{origin}/token")),
            client_id: Cow::Borrowed("cid"),
            scopes: Cow::Borrowed("openid"),
            port: 0,
            redirect_host: Cow::Borrowed("127.0.0.1"),
            redirect_path: Cow::Borrowed("/cb"),
            extra_query: &[],
            flow: oauth::Flow::Code {
                token_body: oauth::Body::Form,
                refresh_headers: &[],
            },
        },
    );
}

/// Sign in to made-up provider `ns` through the `Agents` actor; returns the host, the stored
/// tokens' access token and the URL `Login` returned.
async fn sign_in(ns: &'static str, in_tile: bool) -> (Arc<Host>, String, String) {
    let host = Arc::new(Host::default());
    host.wanted.store(in_tile, Ordering::SeqCst);
    oauth::set_host(Some(host.clone()));
    let origin = idp().await;
    register(ns, &origin);
    let scratch = crate::test_dir("login-tile");
    let rt = Runtime::new(figment::Figment::new(), scratch.path().to_path_buf());
    let a = crate::supervisor::bare_agents(rt, None, false).await;
    let store = a.oauth_store();
    let agents: ActorRef<Agents> = Agents::spawn(a);
    let url = agents
        .ask(Login {
            provider: ns.to_owned(),
        })
        .await
        .expect("sign-in starts");
    assert!(url.starts_with(&format!("{origin}/authorize")), "{url}");
    let mut token = None;
    for _ in 0..200 {
        token = store.load(ns);
        if token.is_some() && host.phases.lock().unwrap().len() >= usize::from(in_tile) * 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    oauth::set_host(None);
    (host, token.expect("the token was stored").access_token, url)
}

#[tokio::test]
async fn provider_sign_in_in_tile_completes_through_the_loopback_and_stores_the_token() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (host, access, url) = sign_in("tile-provider", true).await;
    assert_eq!(access, "mock-access");
    assert_eq!(
        *host.tile_urls.lock().unwrap(),
        vec![url],
        "the URL opened in the tile"
    );
    assert!(
        host.system_urls.lock().unwrap().is_empty(),
        "not in the system browser"
    );
    assert_eq!(
        *host.phases.lock().unwrap(),
        vec![oauth::Phase::Open, oauth::Phase::SignedIn]
    );
}

#[tokio::test]
async fn provider_sign_in_with_the_setting_off_opens_the_system_browser_unchanged() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (host, access, url) = sign_in("system-provider", false).await;
    assert_eq!(access, "mock-access");
    assert!(host.tile_urls.lock().unwrap().is_empty(), "no tile");
    assert_eq!(*host.system_urls.lock().unwrap(), vec![url]);
    assert!(
        host.phases.lock().unwrap().is_empty(),
        "no client was told anything"
    );
}
