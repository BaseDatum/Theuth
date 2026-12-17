//! Shared harness for the lane-5 chat-share security tests (design 251 §7 lane 5): an in-process
//! `chatshare::engine::Engine` over a temp store, a fake edge mount, a fake agent and a fake
//! vault redactor, and a guest socket client speaking the `socket::run` seam (the exact
//! `WsIn`/`WsOut` pair `http.rs` pumps tungstenite frames through).
#![allow(dead_code)]

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Once};
use std::time::Duration;

use chatshare::engine::{CreateReq, Engine, GuestMessage, Mount, Page, Sessions};
use chatshare::socket::{self, WsIn, WsOut};
use chatshare::{ChatShareCreatedBy, ChatShareMode};
use parking_lot::Mutex;
use runtime::SessionId;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// A vault value the fake redactor knows (as a real vault secret would be).
pub const SECRET: &str = "sk-live-PLANTED-9f8e7d6c5b4a3210";
/// Its vault name; guests must not learn it either.
pub const SECRET_NAME: &str = "OPENAI_API_KEY";
/// The chat host the fake mount answers.
pub const HOST: &str = "chat.test.example";

/// Stand-in for the vault redactor (`secrets::Vault` as `tools::secrets::Secrets`).
struct FakeVault;

impl tools::secrets::Secrets for FakeVault {
    fn expand(&self, _: &mut Value) -> Result<usize, String> {
        Ok(0)
    }

    fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if text.contains(SECRET) {
            Cow::Owned(text.replace(SECRET, &format!("{{{{secret:{SECRET_NAME}}}}}")))
        } else {
            Cow::Borrowed(text)
        }
    }

    fn redact_value(&self, v: &mut Value) {
        match v {
            Value::String(s) => {
                if let Cow::Owned(o) = self.redact(s) {
                    *s = o;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|x| self.redact_value(x)),
            Value::Object(o) => o.values_mut().for_each(|x| self.redact_value(x)),
            _ => {}
        }
    }

    fn redact_spans(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        text.match_indices(SECRET)
            .map(|(i, m)| i..i + m.len())
            .collect()
    }

    fn max_literal_len(&self) -> usize {
        SECRET.len()
    }
}

/// Install the fake vault redactor for this test binary (once per process).
pub fn install_vault() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| tools::secrets::install(Arc::new(FakeVault)));
}

/// The share edge's chat mount, without an edge.
pub struct FakeMount {
    /// Answer of `precheck` (the sharing switch).
    pub switched_on: Mutex<bool>,
    /// `release` calls.
    pub released: Mutex<u32>,
}

#[async_trait::async_trait]
impl Mount for FakeMount {
    async fn precheck(&self) -> anyhow::Result<()> {
        if *self.switched_on.lock() {
            Ok(())
        } else {
            anyhow::bail!("public sharing is off")
        }
    }
    async fn ensure(&self, _: Option<share::engine::Consent>, _: &str) -> anyhow::Result<String> {
        self.precheck().await?;
        Ok(HOST.into())
    }
    async fn release(&self) -> anyhow::Result<()> {
        *self.released.lock() += 1;
        Ok(())
    }
    async fn host(&self) -> Option<String> {
        Some(HOST.into())
    }
}

/// The agent: a fixed history per session and a record of every guest message handed to it.
#[derive(Default)]
pub struct FakeAgent {
    /// History by session.
    pub history: Mutex<Vec<(SessionId, Vec<agent::HistoryEntry>)>>,
    /// Session titles.
    pub titles: Mutex<Vec<(SessionId, String)>>,
    /// Guest messages the engine handed to the agent.
    pub sent: Mutex<Vec<GuestMessage>>,
}

#[async_trait::async_trait]
impl Sessions for FakeAgent {
    async fn page(&self, session: SessionId, _: Option<i64>, limit: u32) -> anyhow::Result<Page> {
        let all = self
            .history
            .lock()
            .iter()
            .find(|(s, _)| *s == session)
            .map(|(_, h)| h.clone())
            .unwrap_or_default();
        let n = (limit as usize).min(all.len());
        let start = all.len() - n;
        Ok(Page {
            history: all[start..].to_vec(),
            first_seq: Some(start as i64),
            more: start > 0,
            running: false,
            title: self
                .titles
                .lock()
                .iter()
                .find(|(s, _)| *s == session)
                .map(|(_, t)| t.clone()),
        })
    }

    async fn send(&self, msg: GuestMessage) -> anyhow::Result<()> {
        self.sent.lock().push(msg);
        Ok(())
    }
}

/// History entry from its stored JSON shape (robust to additive `#[serde(default)]` fields).
pub fn entry(v: Value) -> agent::HistoryEntry {
    serde_json::from_value(v).expect("history entry json")
}

/// Agent event from its wire JSON shape.
pub fn event(v: Value) -> agent::AgentEvent {
    serde_json::from_value(v).expect("agent event json")
}

/// An approval request for `session` (wire JSON, robust to additive fields).
pub fn approval_requested(id: uuid::Uuid, session: SessionId, tool: &str, args: Value) -> tools::approval::ApprovalRequested {
    serde_json::from_value(json!({
        "type": "ApprovalRequested",
        "id": id, "session": session, "tool": tool, "args": args, "risk": "mutating",
        "human_only": false,
        "secret_reads": [],
    }))
    .expect("approval requested json")
}

/// The owner's answer to an approval.
pub fn approval_resolved(id: uuid::Uuid, allow: bool) -> tools::approval::ApprovalResolved {
    serde_json::from_value(json!({
        "type": "ApprovalResolved",
        "id": id, "decision": if allow { "allow" } else { "deny" }, "timed_out": false,
    }))
    .expect("approval resolved json")
}

/// One test world.
pub struct World {
    pub _dir: tempfile::TempDir,
    pub engine: Arc<Engine>,
    pub agent: Arc<FakeAgent>,
    pub mount: Arc<FakeMount>,
}

/// One created share.
pub struct Shared {
    pub id: String,
    pub session: SessionId,
    pub token: String,
    pub key: Option<String>,
    pub url: String,
}

impl World {
    pub async fn new() -> Self {
        install_vault();
        let dir = tempfile::tempdir().unwrap();
        let store = chatshare::store::Store::open(&dir.path().join("chatshare.sqlite"))
            .await
            .unwrap();
        let agent = Arc::new(FakeAgent::default());
        let mount = Arc::new(FakeMount {
            switched_on: Mutex::new(true),
            released: Mutex::new(0),
        });
        let engine = Engine::new(None, store, mount.clone(), agent.clone());
        engine.start().await.unwrap();
        Self {
            _dir: dir,
            engine,
            agent,
            mount,
        }
    }

    /// Seed `session`'s history and title.
    pub fn seed(&self, session: SessionId, title: &str, history: Vec<agent::HistoryEntry>) {
        self.agent.history.lock().push((session, history));
        self.agent.titles.lock().push((session, title.into()));
    }

    pub async fn share(&self, session: SessionId, mode: ChatShareMode, key: bool, ceiling: Option<tools::Risk>) -> Shared {
        let c = self
            .engine
            .create(
                CreateReq {
                    session,
                    mode,
                    expiry: None,
                    key: Some(key),
                    ceiling,
                    label: None,
                    created_by: ChatShareCreatedBy::Ui,
                    call_id: None,
                },
                None,
                "approval-test".into(),
            )
            .await
            .unwrap();
        let token = c.url.rsplit_once('#').unwrap().1.to_owned();
        Shared {
            id: c.share.id.clone(),
            session,
            token,
            key: c.key,
            url: c.url,
        }
    }

    /// `/c/api/join` from `ip`, expecting 200; answers the grant.
    pub async fn join(&self, s: &Shared, name: &str, ip: IpAddr) -> String {
        let a = self.engine.api_join(&s.token, s.key.as_deref(), name, ip).await;
        assert_eq!(a.status, 200, "join: {:?}", a.body);
        a.body["grant"].as_str().unwrap().to_owned()
    }

    /// A guest socket from `ip` that has said hello and read `welcome`.
    pub async fn guest(&self, grant: &str, ip: IpAddr) -> (Guest, Value) {
        let mut g = Guest::connect(&self.engine, ip);
        g.say(json!({"t": "hello", "grant": grant, "after": null})).await;
        let w = g.next_json().await;
        assert_eq!(w["t"], "welcome", "{w}");
        (g, w)
    }
}

pub fn ip(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(203, 0, 113, n))
}

/// A guest socket on the `socket::run` seam. Every text frame the engine wrote is kept in
/// `seen` so tests can assert what never reached the guest.
pub struct Guest {
    pub tx: mpsc::Sender<WsIn>,
    pub rx: mpsc::Receiver<WsOut>,
    pub seen: Vec<String>,
    pub closed: Option<(u16, &'static str)>,
    pub task: tokio::task::JoinHandle<()>,
}

impl Guest {
    pub fn connect(engine: &Arc<Engine>, ip: IpAddr) -> Self {
        let (in_tx, in_rx) = mpsc::channel(64);
        let (out_tx, out_rx) = socket::channel();
        let task = tokio::spawn(socket::run(engine.clone(), ip, in_rx, out_tx));
        Self {
            tx: in_tx,
            rx: out_rx,
            seen: Vec::new(),
            closed: None,
            task,
        }
    }

    pub async fn say(&self, v: Value) {
        let _ = self.tx.send(WsIn::Text(v.to_string())).await;
    }

    pub async fn raw(&self, f: WsIn) {
        let _ = self.tx.send(f).await;
    }

    /// The next engine frame within 2 s; `None` once the socket closed.
    pub async fn next(&mut self) -> Option<WsOut> {
        if self.closed.is_some() {
            return None;
        }
        let f = tokio::time::timeout(Duration::from_secs(2), self.rx.recv())
            .await
            .expect("an engine frame within 2 s")?;
        match &f {
            WsOut::Text(t) => self.seen.push(t.clone()),
            WsOut::Close(c, r) => self.closed = Some((*c, r)),
        }
        Some(f)
    }

    /// The next JSON frame that is not `presence`; panics on close.
    pub async fn next_json(&mut self) -> Value {
        loop {
            match self.next().await {
                Some(WsOut::Text(t)) => {
                    let v: Value = serde_json::from_str(&t).expect("engine frames are JSON");
                    if v["t"] != "presence" {
                        return v;
                    }
                }
                Some(WsOut::Close(c, r)) => panic!("socket closed {c} {r}"),
                None => panic!("socket already closed"),
            }
        }
    }

    /// Read until the socket closes; answers the close code.
    pub async fn close_code(&mut self) -> u16 {
        loop {
            match self.next().await {
                Some(WsOut::Close(c, _)) => return c,
                Some(_) => {}
                None => return self.closed.map_or(0, |c| c.0),
            }
        }
    }

    /// Read every frame that arrives within `d` (stops at close).
    pub async fn drain(&mut self, d: Duration) {
        let until = tokio::time::Instant::now() + d;
        while self.closed.is_none() {
            match tokio::time::timeout_at(until, self.rx.recv()).await {
                Ok(Some(f)) => match f {
                    WsOut::Text(t) => self.seen.push(t),
                    WsOut::Close(c, r) => self.closed = Some((c, r)),
                },
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// Every frame seen so far, joined (for "never reached the guest" assertions).
    pub fn transcript(&self) -> String {
        self.seen.join("\n")
    }

    /// The `event` frames seen so far, as their `ev` objects.
    pub fn events(&self) -> Vec<Value> {
        self.seen
            .iter()
            .filter_map(|t| serde_json::from_str::<Value>(t).ok())
            .filter(|v| v["t"] == "event")
            .map(|v| v["ev"].clone())
            .collect()
    }
}
