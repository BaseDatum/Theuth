use std::sync::Mutex as StdMutex;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

type OnOpen = Box<dyn Fn(&FlowInfo) + Send + Sync>;

/// A host standing in for the engine plus a client: records what it was told and, on `Open`,
/// runs `on_open` (the "tile" navigating).
struct Mock {
    wanted: bool,
    connected: bool,
    events: StdMutex<Vec<(Phase, Option<String>)>>,
    system: StdMutex<Vec<String>>,
    on_open: StdMutex<Option<OnOpen>>,
}

impl Mock {
    fn new(wanted: bool, connected: bool) -> Arc<Self> {
        Arc::new(Self {
            wanted,
            connected,
            events: StdMutex::default(),
            system: StdMutex::default(),
            on_open: StdMutex::default(),
        })
    }

    fn on_open(&self, f: impl Fn(&FlowInfo) + Send + Sync + 'static) {
        *self.on_open.lock().unwrap() = Some(Box::new(f));
    }

    fn phases(&self) -> Vec<Phase> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }

    fn system(&self) -> Vec<String> {
        self.system.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl TileHost for Mock {
    async fn wanted(&self) -> bool {
        self.wanted
    }

    async fn emit(&self, flow: &FlowInfo, phase: Phase, note: Option<&str>) -> bool {
        if phase == Phase::Open {
            if !self.connected {
                return false;
            }
            if let Some(f) = self.on_open.lock().unwrap().as_ref() {
                f(flow);
            }
        }
        self.events
            .lock()
            .unwrap()
            .push((phase, note.map(str::to_owned)));
        true
    }

    fn open_system(&self, url: &str) {
        self.system.lock().unwrap().push(url.to_owned());
    }
}

/// `port` is free for another program.
fn free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// A mock IdP: `GET /authorize` redirects to `redirect_uri?code=…&state=…` like a signed-in user
/// pressing Allow. Returns its authorize URL for `redirect`.
async fn mock_idp(redirect: &str) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let location = format!("{redirect}?code=mock-code&state=s1");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else {
                return;
            };
            let location = location.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}/authorize")
}

/// The "tile": follows the authorize URL like a browser does.
fn browse(url: &str) {
    let url = url.to_owned();
    tokio::spawn(async move {
        let _ = reqwest::get(url).await;
    });
}

/// The callback listener of one flow and its redirect URL.
async fn listener(
    port: u16,
) -> (
    u16,
    String,
    impl Future<Output = Result<String, String>> + Send,
) {
    let (port, back) = crate::callback(port).await.unwrap();
    (port, format!("http://127.0.0.1:{port}/cb"), back)
}

#[tokio::test]
async fn off_opens_the_system_browser_only() {
    let host = Mock::new(false, true);
    let (port, redirect, back) = listener(0).await;
    let url = mock_idp(&redirect).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-off",
            url: &url,
            open: true,
        },
        back,
    )
    .await;
    assert_eq!(
        host.system(),
        vec![url.clone()],
        "the system browser got the URL"
    );
    assert!(host.phases().is_empty(), "no client was told anything");
    assert!(waiting().iter().all(|f| f.label != "p-off"));
    // The browser lands on the loopback as before.
    browse(&host.system()[0]);
    assert_eq!(
        pending.await.unwrap(),
        format!("http://127.0.0.1:{port}/cb?code=mock-code&state=s1")
    );
    assert!(host.phases().is_empty());
}

#[tokio::test]
async fn on_without_a_connected_client_falls_back_to_the_system_browser() {
    let host = Mock::new(true, false);
    let (port, redirect, back) = listener(0).await;
    let url = mock_idp(&redirect).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-nobody",
            url: &url,
            open: true,
        },
        back,
    )
    .await;
    assert_eq!(host.system(), vec![url]);
    assert!(waiting().iter().all(|f| f.label != "p-nobody"));
    browse(&host.system()[0]);
    assert!(
        pending
            .await
            .unwrap()
            .starts_with(&format!("http://127.0.0.1:{port}/cb"))
    );
}

#[tokio::test]
async fn on_opens_the_tile_completes_through_the_loopback_and_signs_in() {
    let host = Mock::new(true, true);
    host.on_open(|f| browse(&f.url));
    let (port, redirect, back) = listener(0).await;
    let url = mock_idp(&redirect).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-tile",
            url: &url,
            open: true,
        },
        back,
    )
    .await;
    let done = pending.await.unwrap();
    assert_eq!(
        done,
        format!("http://127.0.0.1:{port}/cb?code=mock-code&state=s1")
    );
    assert!(host.system().is_empty(), "the system browser stayed shut");
    assert_eq!(host.phases(), vec![Phase::Open, Phase::SignedIn]);
    assert!(free(port));
    assert!(waiting().iter().all(|f| f.label != "p-tile"));
}

#[tokio::test]
async fn a_closed_tile_and_a_cancel_free_the_port() {
    for (label, close) in [("p-closed", true), ("p-cancel", false)] {
        let host = Mock::new(true, true);
        let (port, _, back) = listener(0).await;
        let pending = begin_with(
            Some(host.clone() as Arc<dyn TileHost>),
            Start {
                label,
                url: "http://127.0.0.1:9/authorize",
                open: true,
            },
            back,
        )
        .await;
        assert!(!free(port), "{label}: the login listens");
        let flow = waiting()
            .into_iter()
            .find(|f| f.label == label)
            .unwrap()
            .flow;
        let waiter = tokio::spawn(pending);
        let hit = if close {
            closed(&flow).await
        } else {
            cancel(&flow).await
        };
        assert!(hit, "{label}: the flow was waiting");
        assert!(
            free(port),
            "{label}: the listener closed by the time the call returned"
        );
        let err = waiter.await.unwrap().unwrap_err();
        assert!(err.starts_with(CANCELLED), "{label}: {err}");
        assert_eq!(
            host.phases(),
            vec![Phase::Open, Phase::Cancelled],
            "{label}"
        );
        // The retry binds the same port. Drop the new listener so the port is not left held.
        let (_again, listener) = crate::callback(port).await.expect("rebind after cancel");
        drop(listener);
        assert!(!cancel(&flow).await, "{label}: nothing left to cancel");
    }
}

#[tokio::test]
async fn a_refusal_reopens_the_same_url_in_the_system_browser_on_the_same_listener() {
    let host = Mock::new(true, true);
    let (port, redirect, back) = listener(0).await;
    let url = mock_idp(&redirect).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-refused",
            url: &url,
            open: true,
        },
        back,
    )
    .await;
    let flow = waiting()
        .into_iter()
        .find(|f| f.label == "p-refused")
        .unwrap()
        .flow;
    let waiter = tokio::spawn(pending);
    // A page report that is no refusal changes nothing.
    assert!(
        !page(
            &flow,
            "https://accounts.google.com/o/oauth2/auth",
            "Sign in"
        )
        .await
    );
    assert!(host.system().is_empty());
    // Google's error page, by its address.
    assert!(
        page(
            &flow,
            "https://accounts.google.com/o/oauth2/auth/error?x=1&error=disallowed_useragent",
            "Error 403"
        )
        .await
    );
    assert_eq!(
        host.system(),
        vec![url],
        "the same authorize URL, in the system browser"
    );
    assert!(!refused(&flow, "again").await, "one fallback per flow");
    assert_eq!(host.system().len(), 1);
    let events = host.events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[1].0, Phase::Fallback);
    let note = events[1].1.clone().unwrap();
    assert!(
        note.starts_with("p-refused: ") && !note.contains('\n'),
        "{note}"
    );
    assert!(!free(port), "the same listener still waits");
    // The system browser finishes the flow.
    browse(&host.system()[0]);
    assert_eq!(
        waiter.await.unwrap().unwrap(),
        format!("http://127.0.0.1:{port}/cb?code=mock-code&state=s1")
    );
    assert_eq!(
        host.phases(),
        vec![Phase::Open, Phase::Fallback],
        "the tile was already gone"
    );
    assert!(free(port));
}

#[tokio::test]
async fn closing_the_tile_after_a_fallback_does_not_cancel_the_sign_in() {
    let host = Mock::new(true, true);
    let (port, redirect, back) = listener(0).await;
    let url = mock_idp(&redirect).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-close-after",
            url: &url,
            open: true,
        },
        back,
    )
    .await;
    let flow = waiting()
        .into_iter()
        .find(|f| f.label == "p-close-after")
        .unwrap()
        .flow;
    let waiter = tokio::spawn(pending);
    assert!(refused(&flow, "blocked").await);
    // The client closes the tile as the Fallback event told it to and says so.
    assert!(
        !closed(&flow).await,
        "the close of a fallen-back tile is not a cancel"
    );
    assert!(!free(port), "the sign-in still waits on its listener");
    browse(&host.system()[0]);
    assert!(waiter.await.unwrap().is_ok());
    assert!(free(port));
}

#[tokio::test]
async fn a_client_reported_refusal_works_without_a_known_pattern() {
    let host = Mock::new(true, true);
    let (_, _, back) = listener(0).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-report",
            url: "http://127.0.0.1:9/a",
            open: true,
        },
        back,
    )
    .await;
    let flow = waiting()
        .into_iter()
        .find(|f| f.label == "p-report")
        .unwrap()
        .flow;
    assert!(refused(&flow, "blocked by the IdP\nsecond line").await);
    let events = host.events.lock().unwrap().clone();
    assert_eq!(
        events[1].1.as_deref(),
        Some("p-report: blocked by the IdP; opened the sign-in in your browser instead")
    );
    assert!(cancel(&flow).await);
    drop(pending);
}

#[test]
fn the_refusal_table_matches_by_address_or_title() {
    assert!(refusal("https://accounts.google.com/signin/rejected?x", "").is_some());
    assert!(refusal("https://x/y?error=Disallowed_UserAgent", "").is_some());
    assert!(refusal("https://x/y", "Error 403: disallowed_useragent").is_some());
    assert!(refusal("https://x/y", "Couldn't sign you in").is_some());
    assert!(refusal("https://x/y", "This browser or app may not be secure").is_some());
    assert!(refusal("https://x/authorize?client_id=1", "Sign in").is_none());
    assert!(refusal("http://127.0.0.1:1455/auth/callback?code=c", "Logged in").is_none());
}

#[tokio::test]
async fn a_new_start_of_the_label_ends_the_waiting_one() {
    let host = Mock::new(true, true);
    let (port, _, first) = listener(0).await;
    let first = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-twice",
            url: "http://127.0.0.1:9/a",
            open: true,
        },
        first,
    )
    .await;
    let first = tokio::spawn(first);
    // The new flow binds the same fixed port: the old listener is ended first.
    let (again, _, second) = listener(port).await;
    assert_eq!(again, port);
    let second = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-twice",
            url: "http://127.0.0.1:9/b",
            open: true,
        },
        second,
    )
    .await;
    let err = first.await.unwrap().unwrap_err();
    assert!(err.starts_with(CANCELLED), "{err}");
    let flows: Vec<_> = waiting()
        .into_iter()
        .filter(|f| f.label == "p-twice")
        .collect();
    assert_eq!(flows.len(), 1, "{flows:?}");
    assert_eq!(flows[0].url, "http://127.0.0.1:9/b");
    assert!(cancel(&flows[0].flow).await);
    drop(second);
}

#[tokio::test]
async fn an_aborted_wait_closes_the_tile() {
    let host = Mock::new(true, true);
    let (port, _, back) = listener(0).await;
    let pending = begin_with(
        Some(host.clone() as Arc<dyn TileHost>),
        Start {
            label: "p-abort",
            url: "http://127.0.0.1:9/a",
            open: true,
        },
        back,
    )
    .await;
    let task = tokio::spawn(pending);
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    for _ in 0..50 {
        if host.phases().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.phases(), vec![Phase::Open, Phase::Cancelled]);
    assert!(free(port));
    assert!(waiting().iter().all(|f| f.label != "p-abort"));
}
