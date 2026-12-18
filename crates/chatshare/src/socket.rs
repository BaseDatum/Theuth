//! The guest socket (251 §3): five client frames, checked on every frame against the share. The
//! transport (lane 2's `http.rs`) adapts the upgraded WebSocket to [`WsIn`] / [`WsOut`] channels
//! and calls [`run`]; nothing here knows about HTTP.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::auth;
use crate::engine::{CloseReason, Engine, GuestMessage, Live, Signal};
use crate::model::ChatShareMode;
use crate::project::{self, Scrubber};

/// The first frame must arrive within this.
pub const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// Silence after which the socket closes (clients ping every ≤ 25 s).
pub const IDLE: Duration = Duration::from_secs(60);
/// Largest inbound frame.
pub const MAX_IN: usize = 64 * 1024;
/// Largest outbound frame.
pub const MAX_OUT: usize = 1024 * 1024;
/// Outbound queue; a consumer this far behind is closed with 4409.
pub const OUT_QUEUE: usize = 256;
/// Refused frames before the socket closes with 4400.
pub const MAX_REFUSALS: u32 = 3;
/// History page size cap.
pub const PAGE_MAX: u32 = 50;
/// `send` text size.
pub const TEXT_MAX: usize = 16 * 1024;
/// A guest's queued sends.
pub const GUEST_QUEUE: usize = 3;

/// A frame from the guest.
#[derive(Debug)]
pub enum WsIn {
    /// Text frame.
    Text(String),
    /// Binary frame (refused with 1003).
    Binary,
    /// The guest closed.
    Close,
}

/// A frame to the guest.
#[derive(Debug, PartialEq, Eq)]
pub enum WsOut {
    /// Text frame.
    Text(String),
    /// Close with code and reason, then stop.
    Close(u16, &'static str),
}

/// The client frames (§3). Every variant is a struct variant: `deny_unknown_fields` holds for
/// struct variants only, so a unit `Ping` would answer `{"t":"ping","method":"…"}`.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Hello {
        grant: String,
        /// The last event seq the page saw (resume); anything but a number is a fresh hello.
        #[serde(default)]
        after: Option<Value>,
    },
    History {
        #[serde(default)]
        before: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    Send {
        id: uuid::Uuid,
        text: String,
    },
    Name {
        name: String,
    },
    Ping {},
}

/// Token bucket.
struct Bucket {
    tokens: f64,
    rate: f64,
    burst: f64,
    at: Instant,
}

impl Bucket {
    fn new(rate: f64, burst: f64) -> Self {
        Self {
            tokens: burst,
            rate,
            burst,
            at: Instant::now(),
        }
    }

    fn take(&mut self, now: Instant) -> bool {
        self.tokens =
            (self.tokens + now.duration_since(self.at).as_secs_f64() * self.rate).min(self.burst);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct Out(mpsc::Sender<WsOut>);

impl Out {
    /// Queue a frame; `false` when the consumer is too slow or gone.
    fn frame(&self, v: Value) -> bool {
        let mut s = v.to_string();
        if s.len() > MAX_OUT {
            s = json!({"t": "error", "code": "too_large", "msg": "an event was too large to show"})
                .to_string();
        }
        self.0.try_send(WsOut::Text(s)).is_ok()
    }

    async fn close(&self, code: u16, reason: &'static str) {
        let _ = self.0.send(WsOut::Close(code, reason)).await;
    }

    async fn closed(&self, why: CloseReason) {
        if why == CloseReason::Rejoin {
            return self.close(why.code(), "re-join").await;
        }
        let _ = self
            .0
            .send(WsOut::Text(
                json!({"t": "closed", "reason": why.as_str()}).to_string(),
            ))
            .await;
        self.close(why.code(), why.as_str()).await;
    }

    fn error(&self, code: &str, msg: &str) -> bool {
        self.frame(json!({"t": "error", "code": code, "msg": msg}))
    }
}

/// Make the out channel a guest socket writes to.
pub fn channel() -> (mpsc::Sender<WsOut>, mpsc::Receiver<WsOut>) {
    mpsc::channel(OUT_QUEUE)
}

/// Serve one guest socket until it closes. `rx` yields the guest's frames; `tx` takes frames to
/// write (create it with [`channel`]).
pub async fn run(
    engine: Arc<Engine>,
    visitor: IpAddr,
    mut rx: mpsc::Receiver<WsIn>,
    tx: mpsc::Sender<WsOut>,
) {
    let out = Out(tx);
    // 1. hello within 5 s.
    let first = tokio::time::timeout(HELLO_WITHIN, rx.recv()).await;
    let (grant, after) = match first {
        Ok(Some(WsIn::Text(t))) if t.len() <= MAX_IN => match serde_json::from_str::<Frame>(&t) {
            Ok(Frame::Hello { grant, after }) => (grant, after.as_ref().and_then(Value::as_u64)),
            _ => return out.close(4401, "hello first").await,
        },
        Ok(Some(WsIn::Binary)) => return out.close(1003, "text only").await,
        _ => return out.close(4401, "hello first").await,
    };
    // An unknown grant (restart, rotated key, ended share) closes like a missing hello: the page
    // re-joins (§3).
    let Some(g) = engine.grants.get(&grant) else {
        return out.close(4401, "unknown grant").await;
    };
    let Some(live) = engine.live(&g.share) else {
        return out.closed(CloseReason::Revoked).await;
    };
    let cancel = live.cancel_token();
    if cancel.is_cancelled() {
        return out.closed(live.reason()).await;
    }
    let bucket = auth::ip_bucket(visitor);
    let _slot = match engine.admit_socket(&live.id, &bucket) {
        Ok(s) => s,
        Err(code) => return out.close(code, "too many viewers").await,
    };
    let mut name = g.name.clone();
    engine.presence.join(
        &live.id,
        &live.session.to_string(),
        &g.guest,
        &name,
        platform::time::now_ms(),
    );
    engine.emit_presence(&live.id).await;
    let row = engine.store.get(&live.id).await.ok().flatten();
    let (title, running) = match &row {
        Some(r) => {
            let page = engine.sessions.page(live.session, None, 1).await.ok();
            (engine.title(r).await, page.is_some_and(|p| p.running))
        }
        None => ("Shared chat".to_owned(), false),
    };
    // Resume (§3): `welcome.seq` is where this socket's events continue — the page's `after`
    // when the share still numbers past it, else the share's newest — and every kept event
    // after it is replayed before anything new.
    let (mut seq, replay, mut signals) = live.attach(after);
    out.frame(json!({
        "t": "welcome", "guest": g.guest, "mode": live.mode.as_str(), "title": title,
        "expires_ms": live.expires_ms, "running": running, "seq": seq,
        "viewers": engine.presence.viewers(&live.id),
    }));
    for (s, ev) in replay {
        if !out.frame(json!({"t": "event", "seq": s, "ev": *ev})) {
            break;
        }
        seq = s;
    }

    let mut strip = vec![grant.clone()];
    strip.extend(live.token());
    let mut s = Session {
        engine: &engine,
        live: &live,
        out: &out,
        grant: &grant,
        guest: g.guest.clone(),
        name: &mut name,
        sc: Scrubber {
            session: live.session,
            strip,
        },
        frames: Bucket::new(20.0, 40.0),
        sends: Bucket::new(0.5, 3.0),
        refusals: 0,
        mine: HashSet::new(),
    };
    let mut last_in = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let why: Option<(u16, &'static str)> = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                engine.presence.leave(&live.id, &g.guest);
                engine.emit_presence(&live.id).await;
                return out.closed(live.reason()).await;
            }
            frame = rx.recv() => {
                last_in = Instant::now();
                match frame {
                    None | Some(WsIn::Close) => break None,
                    Some(WsIn::Binary) => break Some((1003, "text only")),
                    Some(WsIn::Text(t)) => {
                        if let Some(close) = s.frame(&t).await {
                            break Some(close);
                        }
                    }
                }
            }
            sig = signals.recv() => match sig {
                Ok(sig) => {
                    if let Some(close) = s.signal(sig, &mut seq) {
                        break Some(close);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => break Some((4409, "too slow")),
                Err(broadcast::error::RecvError::Closed) => break Some((4004, "stopped")),
            },
            _ = tick.tick() => {
                if last_in.elapsed() >= IDLE {
                    break Some((4408, "idle"));
                }
            }
        }
    };
    engine.presence.leave(&live.id, &g.guest);
    engine.emit_presence(&live.id).await;
    if let Some((code, reason)) = why {
        if code == 4001 {
            out.closed(live.reason()).await;
        } else {
            out.close(code, reason).await;
        }
    }
}

struct Session<'a> {
    engine: &'a Arc<Engine>,
    live: &'a Arc<Live>,
    out: &'a Out,
    grant: &'a str,
    guest: String,
    name: &'a mut String,
    /// History pages: the share's redaction plus this socket's grant.
    sc: Scrubber,
    frames: Bucket,
    sends: Bucket,
    refusals: u32,
    /// This socket's sends not started yet, by the id the guest gave them.
    mine: HashSet<uuid::Uuid>,
}

impl Session<'_> {
    fn refuse(&mut self, code: &str, msg: &str) -> Option<(u16, &'static str)> {
        self.refusals += 1;
        if !self.out.error(code, msg) {
            return Some((4409, "too slow"));
        }
        (self.refusals >= MAX_REFUSALS).then_some((4400, "refused"))
    }

    /// One client frame; `Some` closes the socket.
    async fn frame(&mut self, text: &str) -> Option<(u16, &'static str)> {
        if !self.frames.take(Instant::now()) {
            return Some((4429, "too many frames"));
        }
        if text.len() > MAX_IN {
            return self.refuse("too_large", "frame too large");
        }
        // Per-frame: the grant still exists and the share is still live.
        if self.live.cancel_token().is_cancelled() {
            return Some((4001, "revoked"));
        }
        if self.engine.grants.get(self.grant).is_none() {
            return Some((4401, "re-join"));
        }
        let Ok(frame) = serde_json::from_str::<Frame>(text) else {
            return self.refuse("bad_frame", "unknown frame");
        };
        match frame {
            Frame::Hello { .. } => self.refuse("bad_frame", "already said hello"),
            Frame::Ping {} => (!self.out.frame(json!({"t": "pong"}))).then_some((4409, "too slow")),
            Frame::Name { name } => match auth::clean_name(&name) {
                Some(n) => {
                    self.engine.grants.rename(self.grant, &n);
                    self.engine.presence.rename(&self.live.id, &self.guest, &n);
                    *self.name = n;
                    self.engine.emit_presence(&self.live.id).await;
                    None
                }
                None => self.refuse("bad_frame", "name must be 1-40 characters"),
            },
            Frame::History { before, limit } => {
                let before = match before.as_deref().map(str::parse::<i64>) {
                    None => None,
                    Some(Ok(b)) => Some(b),
                    Some(Err(_)) => return self.refuse("bad_frame", "bad cursor"),
                };
                let limit = limit.unwrap_or(PAGE_MAX).clamp(1, PAGE_MAX);
                let Ok(page) = self
                    .engine
                    .sessions
                    .page(self.live.session, before, limit)
                    .await
                else {
                    return (!self.out.error("busy", "history is not available"))
                        .then_some((4409, "too slow"));
                };
                let base = page.first_seq.unwrap_or(0);
                let id = self.live.id.clone();
                let mut entries = Vec::new();
                for (i, e) in page.history.iter().enumerate() {
                    let mut expose = |p: &std::path::Path| {
                        let images = matches!(e, agent::HistoryEntry::Assistant { .. });
                        self.engine.expose(&id, p, images)
                    };
                    if let Some(g) = project::entry(&self.sc, base as usize + i, e, &mut expose) {
                        entries.push(g);
                    }
                }
                let before = page.more.then(|| base.to_string());
                (!self
                    .out
                    .frame(json!({"t": "history", "entries": entries, "before": before})))
                .then_some((4409, "too slow"))
            }
            Frame::Send { id, text } => {
                if self.live.mode != ChatShareMode::Interact {
                    return self.refuse("not_allowed", "this share is view-only");
                }
                if text.trim().is_empty() || text.len() > TEXT_MAX {
                    return self.refuse("too_large", "messages are 1 to 16384 bytes");
                }
                if !self.sends.take(Instant::now()) {
                    return (!self.out.error("rate_limited", "slow down"))
                        .then_some((4409, "too slow"));
                }
                if self.mine.len() >= GUEST_QUEUE {
                    let ok = self.out.frame(
                        json!({"t": "sent", "id": id, "state": "rejected", "reason": "busy"}),
                    );
                    return (!ok).then_some((4409, "too slow"));
                }
                let msg = GuestMessage {
                    session: self.live.session,
                    share: self.live.id.clone(),
                    guest: self.guest.clone(),
                    name: self.name.clone(),
                    text,
                    ceiling: self.live.ceiling.unwrap_or(tools::Risk::ReadOnly),
                    client_id: id,
                    input: uuid::Uuid::now_v7(),
                };
                // Before the agent may start it: its `started` ack can race the answer.
                self.mine.insert(id);
                let (state, reason) = match self.engine.send_guest(msg).await {
                    Ok(()) => ("queued", Value::Null),
                    Err(e) => {
                        tracing::debug!("chatshare: guest send refused: {e:#}");
                        self.mine.remove(&id);
                        ("rejected", Value::String("busy".into()))
                    }
                };
                let ok = self
                    .out
                    .frame(json!({"t": "sent", "id": id, "state": state, "reason": reason}));
                (!ok).then_some((4409, "too slow"))
            }
        }
    }

    /// One share signal; `Some` closes the socket. `seq` is the last event this socket sent.
    fn signal(&mut self, sig: Signal, seq: &mut u64) -> Option<(u16, &'static str)> {
        match sig {
            Signal::Event(s, ev) => {
                // Already sent (replayed on resume) or from before this socket's `welcome`.
                if s <= *seq {
                    return None;
                }
                *seq = s;
                (!self.out.frame(json!({"t": "event", "seq": s, "ev": *ev})))
                    .then_some((4409, "too slow"))
            }
            Signal::Sent {
                guest,
                client,
                state,
            } => {
                // `queued` was acked with the send itself.
                if guest != self.guest || state == "queued" || !self.mine.remove(&client) {
                    return None;
                }
                (!self
                    .out
                    .frame(json!({"t": "sent", "id": client, "state": state, "reason": null})))
                .then_some((4409, "too slow"))
            }
            Signal::Presence => {
                let snap = self
                    .engine
                    .presence
                    .snapshot(&self.live.id, &self.live.session.to_string());
                let viewers: Vec<Value> = snap
                    .viewers
                    .iter()
                    .map(|v| json!({"guest": v.guest, "name": v.name, "me": v.guest == self.guest}))
                    .collect();
                (!self
                    .out
                    .frame(json!({"t": "presence", "count": snap.count, "viewers": viewers})))
                .then_some((4409, "too slow"))
            }
            Signal::GrantsDropped => self
                .engine
                .grants
                .get(self.grant)
                .is_none()
                .then_some((4401, "re-join")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{CreateReq, Mount, Page, Sessions};
    use crate::model::ChatShareCreatedBy;
    use std::net::Ipv4Addr;

    struct FakeMount;
    #[async_trait::async_trait]
    impl Mount for FakeMount {
        async fn precheck(&self) -> anyhow::Result<()> {
            Ok(())
        }
        async fn ensure(
            &self,
            _: Option<share::engine::Consent>,
            _: &str,
        ) -> anyhow::Result<String> {
            Ok("chat.test.example".into())
        }
        async fn release(&self) -> anyhow::Result<()> {
            Ok(())
        }
        async fn host(&self) -> Option<String> {
            None
        }
    }

    struct FakeSessions;
    #[async_trait::async_trait]
    impl Sessions for FakeSessions {
        async fn page(
            &self,
            _: runtime::SessionId,
            _: Option<i64>,
            _: u32,
        ) -> anyhow::Result<Page> {
            Ok(Page {
                history: vec![agent::HistoryEntry::Assistant {
                    text: "hello {{secret:K}}".into(),
                    turn: None,
                    context: None,
                }],
                first_seq: Some(1),
                more: false,
                running: false,
                title: Some("Trip".into()),
            })
        }
        async fn send(&self, _: GuestMessage) -> anyhow::Result<()> {
            Ok(())
        }
    }

    async fn engine(
        mode: ChatShareMode,
        key: bool,
    ) -> (tempfile::TempDir, Arc<Engine>, String, Option<String>) {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(&dir.path().join("c.sqlite"))
            .await
            .unwrap();
        let e = Engine::new(None, store, Arc::new(FakeMount), Arc::new(FakeSessions));
        let c = e
            .create(
                CreateReq {
                    session: runtime::SessionId::new(),
                    mode,
                    expiry: None,
                    key: Some(key),
                    ceiling: None,
                    label: None,
                    created_by: ChatShareCreatedBy::Ui,
                    call_id: None,
                },
                None,
                "approval".into(),
            )
            .await
            .unwrap();
        assert!(c.url.starts_with("https://chat.test.example/c/#"));
        let token = c.url.rsplit('#').next().unwrap().to_owned();
        (dir, e, token, c.key)
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    async fn join(e: &Engine, token: &str, key: Option<&str>) -> String {
        let a = e.api_join(token, key, "Ana", ip(1)).await;
        assert_eq!(a.status, 200, "{:?}", a.body);
        a.body["grant"].as_str().unwrap().to_owned()
    }

    struct Client {
        tx: mpsc::Sender<WsIn>,
        rx: mpsc::Receiver<WsOut>,
    }

    impl Client {
        fn start(e: &Arc<Engine>) -> Self {
            let (in_tx, in_rx) = mpsc::channel(16);
            let (out_tx, out_rx) = channel();
            tokio::spawn(run(e.clone(), ip(1), in_rx, out_tx));
            Self {
                tx: in_tx,
                rx: out_rx,
            }
        }
        async fn say(&self, v: Value) {
            self.tx.send(WsIn::Text(v.to_string())).await.unwrap();
        }
        async fn next(&mut self) -> WsOut {
            tokio::time::timeout(Duration::from_secs(2), self.rx.recv())
                .await
                .expect("frame within 2 s")
                .expect("open")
        }
        async fn next_json(&mut self) -> Value {
            loop {
                match self.next().await {
                    WsOut::Text(t) => {
                        let v: Value = serde_json::from_str(&t).unwrap();
                        if v["t"] != "presence" {
                            return v;
                        }
                    }
                    WsOut::Close(c, r) => panic!("closed {c} {r}"),
                }
            }
        }
        async fn close_code(&mut self) -> u16 {
            loop {
                if let WsOut::Close(c, _) = self.next().await {
                    return c;
                }
            }
        }
    }

    #[tokio::test]
    async fn open_unknown_ended_and_expired_answer_alike() {
        let (_d, e, token, _) = engine(ChatShareMode::Observe, false).await;
        let ok = e.api_open(&token, ip(1)).await;
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body["title"], "Trip");
        let unknown = e.api_open(&crate::auth::new_token().0, ip(2)).await;
        let id = ok.body["share"].as_str().unwrap().to_owned();
        e.revoke(&id).await.unwrap();
        let ended = e.api_open(&token, ip(3)).await;
        assert_eq!(unknown, ended);
        assert_eq!(ended.status, 404);
    }

    #[tokio::test]
    async fn wrong_key_five_times_locks_ip_and_right_key_joins() {
        let (_d, e, token, key) = engine(ChatShareMode::Interact, true).await;
        let key = key.unwrap();
        for left in (1..5).rev() {
            let a = e.api_join(&token, Some("ZZZZ-ZZZZ"), "Eve", ip(9)).await;
            assert_eq!((a.status, a.body["left"].as_u64()), (401, Some(left)));
        }
        let a = e.api_join(&token, Some("ZZZZ-ZZZZ"), "Eve", ip(9)).await;
        assert_eq!((a.status, a.body["error"].as_str()), (429, Some("locked")));
        let a = e.api_join(&token, Some(&key), "Eve", ip(9)).await;
        assert_eq!(
            a.status, 429,
            "the bucket stays locked even with the right key"
        );
        let g = join(&e, &token, Some(&key.to_lowercase())).await;
        assert_eq!(g.len(), 43);
    }

    #[tokio::test]
    async fn hello_first_and_allowlist_refusals_close() {
        let (_d, e, token, _) = engine(ChatShareMode::Observe, false).await;
        let mut c = Client::start(&e);
        c.say(json!({"t": "ping"})).await;
        assert_eq!(c.close_code().await, 4401);

        let grant = join(&e, &token, None).await;
        let mut c = Client::start(&e);
        c.say(json!({"t": "hello", "grant": grant, "after": null}))
            .await;
        let w = c.next_json().await;
        assert_eq!(
            (w["t"].as_str(), w["mode"].as_str()),
            (Some("welcome"), Some("observe"))
        );
        c.say(json!({"t": "history", "before": null, "limit": 50}))
            .await;
        let h = c.next_json().await;
        assert_eq!(
            h["entries"][0]["text"],
            format!("hello {}", project::HIDDEN)
        );
        c.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "hi"}))
            .await;
        assert_eq!(c.next_json().await["code"], "not_allowed");
        c.say(json!({"t": "share_list"})).await;
        assert_eq!(c.next_json().await["code"], "bad_frame");
        c.say(json!({"t": "hello", "grant": "again"})).await;
        assert_eq!(c.next_json().await["code"], "bad_frame");
        assert_eq!(c.close_code().await, 4400);
    }

    #[tokio::test]
    async fn revoke_closes_socket_within_1s() {
        let (_d, e, token, _) = engine(ChatShareMode::Interact, false).await;
        let grant = join(&e, &token, None).await;
        let mut c = Client::start(&e);
        c.say(json!({"t": "hello", "grant": grant, "after": null}))
            .await;
        let w = c.next_json().await;
        assert_eq!(w["t"], "welcome");
        c.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "hi"}))
            .await;
        assert_eq!(c.next_json().await["state"], "queued");
        let id = e.list(None, false).await.unwrap()[0].id.clone();
        let t0 = Instant::now();
        e.revoke(&id).await.unwrap();
        let closed = c.next_json().await;
        assert_eq!(closed, json!({"t": "closed", "reason": "revoked"}));
        assert_eq!(c.close_code().await, 4001);
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        // The grant no longer opens anything: closed like a missing hello, so the page re-joins.
        let mut c2 = Client::start(&e);
        c2.say(json!({"t": "hello", "grant": grant})).await;
        assert_eq!(c2.close_code().await, 4401);
    }

    #[tokio::test]
    async fn rotate_drops_grants_and_closes_their_sockets() {
        let (_d, e, token, key) = engine(ChatShareMode::Observe, true).await;
        let grant = join(&e, &token, key.as_deref()).await;
        let mut c = Client::start(&e);
        c.say(json!({"t": "hello", "grant": grant})).await;
        assert_eq!(c.next_json().await["t"], "welcome");
        let id = e.list(None, false).await.unwrap()[0].id.clone();
        let r = e.rotate_key(&id, true).await.unwrap();
        assert_ne!(r.key, key);
        assert_eq!(c.close_code().await, 4401, "rotated: the page re-joins");
        assert!(e.grants.get(&grant).is_none());
        let a = e.api_join(&token, key.as_deref(), "Ana", ip(1)).await;
        assert_eq!(a.status, 401, "the old key no longer works");
    }

    fn ev(v: Value) -> agent::AgentEvent {
        serde_json::from_value(v).unwrap()
    }

    async fn shared_session(e: &Engine) -> runtime::SessionId {
        let s = e.list(None, false).await.unwrap()[0].session.clone();
        runtime::SessionId(s.parse().unwrap())
    }

    /// §3 resume: event seqs are the share's (one numbering for every socket), a socket that
    /// says hello with `after` gets exactly the events after it, and a fresh one none.
    #[tokio::test]
    async fn resume_replays_the_events_after_the_seq_the_page_saw() {
        let (_d, e, token, _) = engine(ChatShareMode::Observe, false).await;
        let session = shared_session(&e).await;
        let grant = join(&e, &token, None).await;
        let mut a = Client::start(&e);
        a.say(json!({"t": "hello", "grant": grant, "after": null}))
            .await;
        let start = a.next_json().await["seq"].as_u64().unwrap();
        let turn = runtime::TurnId::new();
        e.on_agent(ev(
            json!({"type": "TurnStarted", "session": session, "turn": turn,
            "text": "go", "model": "m", "turn_seq": 1}),
        ))
        .await;
        let seen: Vec<u64> = [a.next_json().await, a.next_json().await]
            .iter()
            .map(|f| f["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(
            seen,
            vec![start + 1, start + 2],
            "user row, then turn_started"
        );
        drop(a);
        // While the page is away: the title changes and the turn ends.
        e.on_agent(ev(
            json!({"type": "TitleChanged", "session": session, "title": "Porto", "tags": []}),
        ))
        .await;
        e.on_agent(ev(json!({"type": "TurnFinished", "session": session, "turn": turn,
            "stop_reason": "stop", "usage": {"prompt": 1, "completion": 1, "cached": 0}, "context": 2})))
            .await;
        let mut b = Client::start(&e);
        b.say(json!({"t": "hello", "grant": grant, "after": start + 1}))
            .await;
        let w = b.next_json().await;
        assert_eq!(
            (w["t"].as_str(), w["seq"].as_u64()),
            (Some("welcome"), Some(start + 1))
        );
        let mut got = Vec::new();
        for _ in 0..3 {
            let f = b.next_json().await;
            got.push((
                f["seq"].as_u64().unwrap(),
                f["ev"]["kind"].as_str().unwrap().to_owned(),
            ));
        }
        assert_eq!(
            got,
            vec![
                (start + 2, "turn_started".to_owned()),
                (start + 3, "title".to_owned()),
                (start + 4, "turn_finished".to_owned()),
            ]
        );
        // A fresh page starts at the newest seq and replays nothing.
        let mut c = Client::start(&e);
        c.say(json!({"t": "hello", "grant": grant, "after": null}))
            .await;
        assert_eq!(c.next_json().await["seq"].as_u64(), Some(start + 4));
        c.say(json!({"t": "ping"})).await;
        assert_eq!(
            c.next_json().await,
            json!({"t": "pong"}),
            "no replay before the pong"
        );
    }

    /// Finding 1: `ping` with any other key is not the allowlisted frame.
    #[tokio::test]
    async fn ping_with_extra_fields_is_refused() {
        let (_d, e, token, _) = engine(ChatShareMode::Observe, false).await;
        let grant = join(&e, &token, None).await;
        let mut c = Client::start(&e);
        c.say(json!({"t": "hello", "grant": grant})).await;
        assert_eq!(c.next_json().await["t"], "welcome");
        c.say(json!({"t": "ping"})).await;
        assert_eq!(c.next_json().await, json!({"t": "pong"}));
        c.say(json!({"t": "ping", "method": "secret_show"})).await;
        assert_eq!(c.next_json().await["code"], "bad_frame");
    }
}
