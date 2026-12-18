//! The MESH identity's uplink (69 §2): a second relay registration at
//! `/h/<mesh device id>` that only the hub runs. [`crate::follow`] starts it
//! on lease gain and stops it on loss; the loop here mirrors
//! [`crate::uplink`] for the mesh identity, its conns run by
//! [`conn::run_mesh`] so they handshake against the replicated rows.
//!
//! Lease semantics (69 decision 2, recon constraint): on lease loss the
//! reconcile calls [`MeshUplink::stop`] — the token is cancelled **and**
//! `serve` flips to `false`, and [`supervise`] does NOT redial while `serve`
//! is false. The relay's `register` replaces the previous holder, so a loser
//! that kept redialing would steal the registration back from the new hub
//! and the two would flap. Device conns are closed with
//! [`crate::uplink::CLOSE_HUB_MOVED`] on such a graceful handover; on a
//! socket loss the relay tells them `HARNESS_GONE` itself.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
#[cfg(test)]
use snow::Builder;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;

use crate::conn;
use crate::identity::Identity;
#[cfg(test)]
use crate::identity::{PROTOCOL, params};
use crate::state::{ConnHandle, Ctx, UplinkHandle};
use crate::types::LinkEvent;
#[cfg(test)]
use crate::uplink::OP_HELLO;
use crate::uplink::{
    CLOSE_HUB_MOVED, CLOSE_QUEUE_FULL, OP_CLOSE, OP_DATA, OP_OPEN, OP_PUSH_GONE, frame,
    hello_handshake, offered_subprotocol, parse, selected_v2,
};

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// A registration that lived this long resets the backoff.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// Uplink outbound queue (31 §4.5).
const OUT_QUEUE: usize = 4096;
/// Per-conn inbound queue (31 §4.5).
const CONN_QUEUE: usize = 256;
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// Harness-side keepalive, as the engine uplink's: a silent relay must be noticed.
const PING_EVERY: Duration = Duration::from_secs(20);
const PONG_TIMEOUT: Duration = Duration::from_secs(10);

/// A running mesh uplink: its token, serve gate, and monotonic generation id.
pub struct MeshUplink {
    cancel: CancellationToken,
    serve: watch::Sender<bool>,
    has_mlkem: bool,
    has_mldsa: bool,
    generation: u64,
}

impl MeshUplink {
    /// Spawn [`supervise`] for `identity` (the vault's `mesh/device_key`) at
    /// `relay`; `token` is the caller's (a child of the plugin's shutdown).
    pub fn start(
        ctx: Arc<Ctx>,
        identity: Identity,
        relay: String,
        token: CancellationToken,
    ) -> Self {
        let has_mlkem = identity.mlkem.is_some();
        let has_mldsa = identity.mldsa.is_some();
        let (generation, stale_tokens) = {
            let mut st = ctx.lock();
            st.mesh_uplink_gen = st.mesh_uplink_gen.wrapping_add(1);
            st.mesh_uplink = None;
            if let Some(m) = st.mesh.as_mut() {
                m.connected = false;
            }
            let tokens: Vec<_> = st.mesh_conns.drain().map(|(_, h)| h.cancel).collect();
            (st.mesh_uplink_gen, tokens)
        };
        for tok in stale_tokens {
            tok.cancel();
        }
        let (serve, rx) = watch::channel(true);
        tokio::spawn(supervise(
            ctx,
            identity,
            relay,
            token.clone(),
            rx,
            generation,
        ));
        Self {
            cancel: token,
            serve,
            has_mlkem,
            has_mldsa,
            generation,
        }
    }

    /// Whether this uplink was started with an ML-KEM-768 identity.
    pub(crate) fn has_mlkem(&self) -> bool {
        self.has_mlkem
    }

    /// Whether this uplink was started with an ML-DSA-65 identity.
    pub(crate) fn has_mldsa(&self) -> bool {
        self.has_mldsa
    }

    /// Lease lost or shutdown: stop serving and never redial. The supervisor
    /// closes device conns with `CLOSE_HUB_MOVED` and ends.
    pub fn stop(&self) {
        let _ = self.serve.send(false);
        self.cancel.cancel();
    }

    /// Still meant to serve (the gate, for tests and status).
    pub fn serving(&self) -> bool {
        *self.serve.borrow()
    }

    /// Monotonic generation id assigned when this uplink started.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Dial, register `identity` at `<relay>/h/<identity.id>?role=harness` and
/// serve device conns until `cancel` or the socket drops; then back off and
/// redial — **only while `serve` is true**.
pub async fn supervise(
    ctx: Arc<Ctx>,
    identity: Identity,
    relay: String,
    cancel: CancellationToken,
    serve: watch::Receiver<bool>,
    generation: u64,
) {
    let mut backoff = BACKOFF_MIN;
    while !cancel.is_cancelled() && *serve.borrow() {
        let started = tokio::time::Instant::now();
        match run_once(&ctx, &identity, &relay, &cancel, &serve, generation).await {
            Ok(()) => {}
            Err(e) => tracing::info!("mesh uplink: {e:#}"),
        }
        set_connected(&ctx, generation, false, None, None).await;
        if cancel.is_cancelled() || !*serve.borrow() {
            break;
        }
        if started.elapsed() >= STABLE_AFTER {
            backoff = BACKOFF_MIN;
        }
        let jitter = backoff.mul_f64(rand::random_range(0.8..1.2));
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(jitter) => {}
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// `State::mesh.connected` + `MeshRelay` on change. Going down drops every
/// mesh conn: `hub_moved` tells each device `CLOSE 5` through `out` first (a
/// graceful handover, 69 decision 6); otherwise the dead socket already cost
/// them and the relay says `HARNESS_GONE`.
///
/// No-op unless `generation` still owns `State::mesh_uplink_gen` (prevents a
/// stopping uplink from clobbering a replacement uplink's state or draining
/// its conns). Returns `true` when `generation` still owns the uplink.
async fn set_connected(
    ctx: &Ctx,
    generation: u64,
    connected: bool,
    hub_moved: Option<&mpsc::Sender<Message>>,
    handle: Option<UplinkHandle>,
) -> bool {
    let (owned, changed, moved, tokens) = {
        let mut st = ctx.lock();
        if st.mesh_uplink_gen != generation {
            return false;
        }
        let changed = st.mesh.as_ref().is_some_and(|m| m.connected != connected);
        if let Some(m) = st.mesh.as_mut() {
            m.connected = connected;
        }
        let mut moved = Vec::new();
        let mut tokens = Vec::new();
        if connected {
            st.mesh_uplink = handle;
        } else {
            st.mesh_uplink = None;
            // Drain handles so inbound senders drop; on a non-handover disconnect we cancel
            // every conn token immediately so tasks blocked in handshake/dispatch cannot leak.
            // On a handover (`hub_moved.is_some()`), we send CLOSE_HUB_MOVED first and let
            // `run_once` cancel the conn root token once the writer flushes/stops so no
            // `CLOSE_NORMAL` races `CLOSE_HUB_MOVED`.
            for (id, handle) in st.mesh_conns.drain() {
                if hub_moved.is_some() {
                    moved.push(id);
                } else {
                    tokens.push(handle.cancel);
                }
            }
        }
        (true, changed, moved, tokens)
    };
    for tok in tokens {
        tok.cancel();
    }
    if let Some(out) = hub_moved {
        for id in moved {
            let _ = out.try_send(frame(OP_CLOSE, id, &[CLOSE_HUB_MOVED]));
        }
    }
    if changed {
        ctx.rt.publish(LinkEvent::MeshRelay { connected }).await;
    }
    owned
}

/// One registration lifetime: [`crate::uplink::run_once`] against the mesh
/// identity. Device conns run as [`conn::run_mesh`] (the
/// replicated `devices`/`pending` rows). Each conn gets its own token — not a
/// child of `cancel` — so a handover can tell the device `CLOSE 5` before its
/// task ends instead of racing it for `CLOSE 0`.
async fn run_once(
    ctx: &Arc<Ctx>,
    identity: &Identity,
    relay: &str,
    cancel: &CancellationToken,
    serve: &watch::Receiver<bool>,
    generation: u64,
) -> anyhow::Result<()> {
    let url = format!(
        "{}/h/{}?role=harness",
        relay.trim_end_matches('/'),
        identity.id
    );
    let mut req = url.as_str().into_client_request()?;
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        offered_subprotocol(identity).parse()?,
    );
    let (ws, resp) = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        r = tokio::time::timeout(DIAL_TIMEOUT, tokio_tungstenite::connect_async(req)) => r??,
    };
    let use_v2 = selected_v2(&resp)?;
    let (mut sink, mut stream) = ws.split();
    let (out, mut out_rx) = mpsc::channel::<Message>(OUT_QUEUE);
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let relay_caps = match hello_handshake(identity, use_v2, relay, &out, &mut stream, cancel).await
    {
        Ok(caps) => caps,
        Err(e) => {
            writer.abort();
            return Err(e);
        }
    };
    tracing::info!(id = %identity.id, relay_caps, v2 = use_v2, "mesh uplink registered: serving paired devices");
    let handle = UplinkHandle {
        out: out.clone(),
        caps: relay_caps,
        relay_url: relay.to_owned(),
        warned_no_push: Arc::new(AtomicBool::new(false)),
    };
    if !set_connected(ctx, generation, true, None, Some(handle)).await {
        writer.abort();
        return Ok(());
    }

    struct CancelOnDrop(CancellationToken);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    // Root token for every conn spawned on this socket. Cancelled unconditionally when
    // `run_once` returns (after handover CLOSE_HUB_MOVED flushes) or is dropped, so no conn
    // token can stay detached.
    let conn_root = CancelOnDrop(CancellationToken::new());

    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let pong = tokio::time::sleep(PONG_TIMEOUT);
    tokio::pin!(pong);
    let mut awaiting_pong = false;
    let result = loop {
        let msg = tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            m = stream.next() => m,
            _ = ping.tick() => {
                match out.try_send(Message::Ping(Bytes::new())) {
                    Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {
                        if !awaiting_pong {
                            awaiting_pong = true;
                            pong.as_mut().reset(tokio::time::Instant::now() + PONG_TIMEOUT);
                        }
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        break Err(anyhow::anyhow!("writer gone"));
                    }
                }
                continue;
            }
            _ = &mut pong, if awaiting_pong => {
                break Err(anyhow::anyhow!("relay silent for {PONG_TIMEOUT:?} after a ping; redialing"));
            }
        };
        awaiting_pong = false;
        let b = match msg {
            Some(Ok(Message::Binary(b))) => b,
            Some(Ok(Message::Close(_))) | None => break Ok(()),
            Some(Ok(_)) => continue,
            Some(Err(e)) => break Err(e.into()),
        };
        let Some((op, id, payload)) = parse(&b) else {
            break Err(anyhow::anyhow!("short frame"));
        };
        match op {
            OP_OPEN => {
                let (tx, rx) = mpsc::channel(CONN_QUEUE);
                let token = conn_root.0.child_token();
                {
                    let mut st = ctx.lock();
                    if st.mesh_uplink_gen != generation {
                        break Ok(());
                    }
                    st.mesh_conns.insert(
                        id,
                        ConnHandle {
                            device: None,
                            pending_key: None,
                            inbound: tx,
                            cancel: token.clone(),
                        },
                    );
                }
                tokio::spawn(conn::run_mesh(conn::Conn {
                    ctx: ctx.clone(),
                    id,
                    inbound: rx,
                    out: out.clone(),
                    cancel: token,
                }));
            }
            OP_DATA => {
                let full = {
                    let st = ctx.lock();
                    if st.mesh_uplink_gen != generation {
                        break Ok(());
                    }
                    match st.mesh_conns.get(&id) {
                        Some(c) => c.inbound.try_send(payload).is_err(),
                        None => continue,
                    }
                };
                if full {
                    let mut st = ctx.lock();
                    if st.mesh_uplink_gen == generation {
                        st.mesh_conns.remove(&id);
                    }
                    drop(st);
                    let _ = out.try_send(frame(OP_CLOSE, id, &[CLOSE_QUEUE_FULL]));
                }
            }
            OP_CLOSE => {
                let mut st = ctx.lock();
                if st.mesh_uplink_gen != generation {
                    break Ok(());
                }
                st.mesh_conns.remove(&id);
            }
            OP_PUSH_GONE => {
                if id == 0 && payload.len() == 9 {
                    let mut tag = [0u8; 8];
                    tag.copy_from_slice(&payload[..8]);
                    let reason = payload[8];
                    ctx.notify_push_gone(tag, reason);
                } else {
                    tracing::debug!(
                        conn = id,
                        len = payload.len(),
                        "mesh uplink: ignoring malformed PUSH_GONE"
                    );
                }
            }
            other => break Err(anyhow::anyhow!("unknown op {other}")),
        }
    };
    // A handover (`serve` down) says goodbye to every device before the socket goes.
    let moved = !*serve.borrow();
    set_connected(ctx, generation, false, moved.then_some(&out), None).await;
    drop(out);
    let mut writer = writer;
    if !moved
        || tokio::time::timeout(Duration::from_secs(2), &mut writer)
            .await
            .is_err()
    {
        // Nothing to flush — or the CLOSE 5 frames had their chance (the writer
        // ends once every conn task dropped its sender clone).
        writer.abort();
    }
    drop(conn_root);
    if !*serve.borrow() {
        tracing::info!(id = %identity.id, "mesh uplink stopped: the hub lease is held elsewhere");
    }
    result
}

/// Test doubles shared by the mesh uplink, `follow` and `conn` tests.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::state::State;
    use crate::types::{LinkConfig, MeshLink};

    /// A `State` for a test: `relay`, the engine identity, the mesh identity
    /// (with its `MeshLink`), link enabled.
    pub fn state(relay: &str, engine: Option<Identity>, mesh: Option<Identity>) -> State {
        State {
            cfg: LinkConfig {
                enabled: true,
                relay: relay.to_owned(),
                ..LinkConfig::default()
            },
            hostname: "hub".into(),
            identity: engine,
            devices: crate::devices::Devices::empty(),
            pairing: None,
            pending: crate::devices::Pending::new(None, None),
            mesh_identity: mesh.clone(),
            mesh: mesh.map(|m| MeshLink {
                device_id: m.id,
                connected: false,
            }),
            connected: false,
            conns: Default::default(),
            mesh_conns: Default::default(),
            uplink: None,
            mesh_uplink: None,
            mesh_uplink_gen: 0,
            guests: Default::default(),
        }
    }

    /// A `Ctx` over [`state`] with a throwaway runtime.
    pub fn ctx(relay: &str, engine: Option<Identity>, mesh: Option<Identity>) -> Arc<Ctx> {
        let dir = std::env::temp_dir().join(format!("theuth-link-test-{}", rand::random::<u64>()));
        Ctx::new(
            runtime::Runtime::new(Default::default(), dir),
            state(relay, engine, mesh),
        )
    }

    /// A fresh X25519 identity.
    pub fn identity() -> Identity {
        let kp = Builder::new(params("NK").unwrap())
            .generate_keypair()
            .unwrap();
        Identity::from_private(kp.private.as_slice().try_into().unwrap())
    }

    /// Poll `f` until true (5 s).
    pub async fn until(mut f: impl FnMut() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    /// What the fake relay saw, tagged with the harness id of the socket.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Event {
        /// `NK` completed on `/h/<id>?role=harness`.
        Registered(String),
        /// An uplink frame `(id, op, conn, payload)` from the harness.
        Frame(String, u8, u32, Bytes),
        /// The harness socket ended.
        Closed(String),
    }

    /// An in-process relay for the harness side of 31 §4.2: completes `NK`
    /// as the initiator against the identity the path names, then opens conn
    /// 1 at once (a device arrived) and reports every frame. No devices, no
    /// forwarding — the assertions are about what the harness sends.
    pub struct FakeRelay {
        /// `ws://127.0.0.1:<port>`.
        pub url: String,
        events: mpsc::UnboundedReceiver<Event>,
    }

    impl FakeRelay {
        pub async fn start(identities: Vec<Identity>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let (tx, events) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                loop {
                    let Ok((tcp, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(serve(tcp, identities.clone(), tx.clone()));
                }
            });
            Self { url, events }
        }

        /// The next event within 5 s.
        pub async fn next(&mut self) -> Event {
            tokio::time::timeout(Duration::from_secs(5), self.events.recv())
                .await
                .expect("relay event")
                .expect("relay alive")
        }

        /// Drain until `want` matches (5 s), returning the events skipped.
        pub async fn expect(&mut self, mut want: impl FnMut(&Event) -> bool) -> Vec<Event> {
            let mut skipped = Vec::new();
            loop {
                let e = self.next().await;
                if want(&e) {
                    return skipped;
                }
                skipped.push(e);
            }
        }

        /// Everything that arrives within `d`.
        pub async fn drain(&mut self, d: Duration) -> Vec<Event> {
            let mut out = Vec::new();
            let end = tokio::time::Instant::now() + d;
            while let Ok(Some(e)) = tokio::time::timeout_at(end, self.events.recv()).await {
                out.push(e);
            }
            out
        }
    }

    // The header callback's `Err` is tungstenite's `ErrorResponse`, fixed by its `Callback` trait.
    #[allow(clippy::result_large_err)]
    async fn serve(
        tcp: tokio::net::TcpStream,
        identities: Vec<Identity>,
        tx: mpsc::UnboundedSender<Event>,
    ) {
        let mut path = String::new();
        let mut ws = tokio_tungstenite::accept_hdr_async(
            tcp,
            |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
             mut res: tokio_tungstenite::tungstenite::handshake::server::Response| {
                path = req.uri().to_string();
                res.headers_mut()
                    .insert("Sec-WebSocket-Protocol", PROTOCOL.parse().unwrap());
                Ok(res)
            },
        )
        .await
        .unwrap();
        let id = path
            .trim_start_matches("/h/")
            .split('?')
            .next()
            .unwrap_or_default()
            .to_owned();
        let Some(identity) = identities.iter().find(|i| i.id == id) else {
            panic!("unknown harness id {id} on {path}");
        };
        let mut hs = Builder::new(params("NK").unwrap())
            .remote_public_key(&identity.public)
            .unwrap()
            .prologue(&identity.prologue())
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut buf = vec![0u8; conn::MAX_MSG];
        let n = hs.write_message(&[], &mut buf).unwrap();
        ws.send(frame(OP_HELLO, 0, &buf[..n])).await.unwrap();
        let Some(Ok(Message::Binary(b))) = ws.next().await else {
            panic!("expected HELLO msg2");
        };
        let (OP_HELLO, 0, msg2) = parse(&b).unwrap() else {
            panic!("expected HELLO msg2");
        };
        hs.read_message(&msg2, &mut buf).unwrap();
        let _ = tx.send(Event::Registered(id.clone()));
        ws.send(frame(OP_OPEN, 1, &[])).await.unwrap();
        while let Some(Ok(m)) = ws.next().await {
            match m {
                Message::Binary(b) => {
                    let (op, c, p) = parse(&b).unwrap();
                    let _ = tx.send(Event::Frame(id.clone(), op, c, p));
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = tx.send(Event::Closed(id));
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Event, FakeRelay, ctx, identity, until};
    use super::*;

    /// The supervisor is gated: `stop` flips `serve` and cancels, and a
    /// cancelled token alone also ends the loop instead of redialing.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_the_supervisor_without_redial() {
        let (serve, rx) = watch::channel(true);
        let cancel = CancellationToken::new();
        let up = MeshUplink {
            cancel: cancel.clone(),
            serve,
            has_mlkem: false,
            has_mldsa: false,
            generation: 1,
        };
        assert!(up.serving());
        up.stop();
        assert!(!up.serving());
        assert!(cancel.is_cancelled());
        assert!(!*rx.borrow());
        // A fresh supervisor with the gate already down returns at once.
        let ctx = ctx("ws://x", None, None);
        let id = Identity::from_private([1u8; 32]);
        tokio::time::timeout(
            Duration::from_secs(1),
            supervise(ctx, id, "ws://x".into(), cancel, rx, 1),
        )
        .await
        .expect("no redial once stopped");
    }

    /// 241 review fix 2: stopping an old uplink and immediately starting a replacement must not
    /// let the old uplink's teardown (`set_connected(false)`) clobber the new uplink's
    /// `mesh.connected`, `mesh_uplink`, or `mesh_conns`.
    #[tokio::test]
    async fn restart_race_old_teardown_does_not_clobber_new_uplink() {
        let mesh = identity();
        let mut relay = FakeRelay::start(vec![mesh.clone()]).await;
        let ctx = ctx(&relay.url, None, Some(mesh.clone()));
        let up1 = MeshUplink::start(
            ctx.clone(),
            mesh.clone(),
            relay.url.clone(),
            CancellationToken::new(),
        );
        assert_eq!(relay.next().await, Event::Registered(mesh.id.clone()));
        until(|| ctx.lock().mesh.as_ref().is_some_and(|m| m.connected)).await;
        until(|| ctx.lock().mesh_conns.contains_key(&1)).await;

        // Immediately stop the old uplink and start the replacement (same sequence as `follow::sync_mesh`).
        up1.stop();
        let up2 = MeshUplink::start(
            ctx.clone(),
            mesh.clone(),
            relay.url.clone(),
            CancellationToken::new(),
        );
        assert!(up2.generation > up1.generation);

        // Wait for the replacement uplink to register and receive its own conn 1.
        relay
            .expect(|e| matches!(e, Event::Registered(id) if id == &mesh.id))
            .await;
        until(|| {
            let st = ctx.lock();
            st.mesh.as_ref().is_some_and(|m| m.connected)
                && st.mesh_uplink.is_some()
                && st.mesh_conns.contains_key(&1)
        })
        .await;

        // Even if the old uplink's teardown runs after the new uplink is live, it is a no-op.
        assert!(!set_connected(&ctx, up1.generation, false, None, None).await);
        {
            let st = ctx.lock();
            assert!(st.mesh.as_ref().unwrap().connected);
            assert!(st.mesh_uplink.is_some());
            assert!(st.mesh_conns.contains_key(&1));
            assert!(!st.mesh_conns[&1].cancel.is_cancelled());
        }

        // Stopping the active generation cleans up normally.
        up2.stop();
        until(|| {
            let st = ctx.lock();
            !st.mesh.as_ref().unwrap().connected
                && st.mesh_uplink.is_none()
                && st.mesh_conns.is_empty()
        })
        .await;
    }

    /// A registered mesh uplink with a device conn open: `stop` (the lease
    /// went elsewhere) tells the device `CLOSE 5`, ends the socket, marks
    /// `mesh.connected = false` — and never dials the relay again, so the
    /// new hub's registration is not stolen back (69 decision 2).
    #[tokio::test]
    async fn stop_says_hub_moved_and_never_redials() {
        let mesh = identity();
        let mut relay = FakeRelay::start(vec![mesh.clone()]).await;
        let ctx = ctx(&relay.url, None, Some(mesh.clone()));
        let up = MeshUplink::start(
            ctx.clone(),
            mesh.clone(),
            relay.url.clone(),
            CancellationToken::new(),
        );

        assert_eq!(relay.next().await, Event::Registered(mesh.id.clone()));
        until(|| ctx.lock().mesh.as_ref().is_some_and(|m| m.connected)).await;
        until(|| ctx.lock().mesh_conns.contains_key(&1)).await;

        up.stop();
        let skipped = relay
            .expect(
                |e| matches!(e, Event::Frame(_, OP_CLOSE, 1, p) if p.as_ref() == [CLOSE_HUB_MOVED]),
            )
            .await;
        assert!(
            skipped.is_empty(),
            "CLOSE 5 is the only goodbye: {skipped:?}"
        );
        assert_eq!(relay.next().await, Event::Closed(mesh.id.clone()));
        assert!(ctx.lock().mesh_conns.is_empty());
        assert!(!ctx.lock().mesh.as_ref().unwrap().connected);

        // Backoff is 1 s (×1.2 at most): a loser that redialed would have by now.
        let later = relay.drain(Duration::from_millis(2500)).await;
        assert!(later.is_empty(), "no redial after stop: {later:?}");
    }
}
