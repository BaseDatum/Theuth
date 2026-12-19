//! The whole guest journey of a keyed interact share (design 251), over the wire: the real
//! router with the committed guest page and the real `backend::Backend` over a real HTTP/1.1
//! connection and WebSocket, and the real approval actor for the owner's card. The agent side is
//! the harness's fake (the agent's own guest turn is `agent` `loop_` tests). With
//! `CHATSHARE_PROOF_DIR` set, the transcript is also written there as `journey.txt`.

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use chatshare::ChatShareMode;
use chatshare::backend::{Backend, GUEST_HTML_GZ, guest_html};
use chatshare::http::Router;
use common::wire::{self, SAME, WIRE_HOST};
use common::*;
use futures::{SinkExt as _, StreamExt as _};
use http::Method;
use runtime::{SessionId, TurnId};
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

const TITLE: &str = "Payroll Q3 plans";

type Ws = WebSocketStream<DuplexStream>;

#[derive(Default)]
struct Transcript(Vec<String>);

impl Transcript {
    fn line(&mut self, s: impl Into<String>) {
        self.0.push(s.into());
    }
    fn text(&self) -> String {
        self.0.join("\n")
    }
}

fn visitor(n: u8) -> std::net::SocketAddr {
    std::net::SocketAddr::new(ip(n), 41000 + u16::from(n))
}

/// Every text frame within `d`, or until `done` holds for one.
async fn frames(
    ws: &mut Ws,
    d: Duration,
    done: impl Fn(&Value) -> bool,
    t: &mut Transcript,
) -> Vec<Value> {
    let mut out = Vec::new();
    let until = tokio::time::Instant::now() + d;
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(until, ws.next()).await {
        if let Message::Text(s) = m {
            t.line(format!("  guest <- {}", s.as_str()));
            let v: Value = serde_json::from_str(s.as_str()).unwrap();
            let stop = done(&v);
            out.push(v);
            if stop {
                break;
            }
        }
    }
    out
}

async fn say(ws: &mut Ws, v: Value, t: &mut Transcript) {
    t.line(format!("  guest -> {v}"));
    ws.send(Message::Text(v.to_string().into())).await.unwrap();
}

async fn connect(r: &Arc<Router>, n: u8, stop: &CancellationToken) -> Ws {
    tokio_tungstenite::client_async(
        wire::ws_request(Some(&format!("https://{WIRE_HOST}"))),
        wire::serve(r.clone(), visitor(n), stop.clone()),
    )
    .await
    .expect("same-origin upgrade")
    .0
}

fn events(frames: &[Value]) -> Vec<&Value> {
    frames.iter().filter(|f| f["t"] == "event").collect()
}

#[tokio::test]
async fn keyed_interact_guest_journey() {
    let w = World::new().await;
    let mut t = Transcript::default();
    let session = SessionId::new();
    w.seed(
        session,
        TITLE,
        vec![
            entry(json!({"role": "user", "text": "draft the Q3 plan"})),
            entry(json!({"role": "assistant", "text": "Draft ready."})),
        ],
    );
    let s = w
        .share(
            session,
            ChatShareMode::Interact,
            true,
            Some(tools::Risk::Mutating),
        )
        .await;
    let key = s.key.clone().expect("a key");
    t.line(format!(
        "owner: chat_share_create(mode=interact, key=on, ceiling=mutating) -> share {} url https://{HOST}/c/#<{}-char token> key <{} chars>",
        s.id,
        s.token.len(),
        key.len()
    ));
    let r = Arc::new(
        Router::new(guest_html(), Arc::new(Backend(w.engine.clone()))).with_gzipped(GUEST_HTML_GZ),
    );
    let committed = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/guest.html"))
        .expect("assets/guest.html");

    // 1. The page and the keyed open: nothing about the chat before the key. `t` carries the page
    // gzipped: as is it is the committed page, and so is the gzip a browser that takes it gets.
    let (page, body) = wire::call(&r, wire::req(Method::GET, "/c/", &[], ""), visitor(1)).await;
    assert_eq!(page.status(), 200);
    assert_eq!(body.as_ref(), &committed[..], "the committed guest page");
    let (gz_page, gz) = wire::call(
        &r,
        wire::req(Method::GET, "/c/", &[("accept-encoding", "gzip")], ""),
        visitor(1),
    )
    .await;
    assert_eq!(gz_page.status(), 200);
    assert_eq!(gz_page.headers()[http::header::CONTENT_ENCODING], "gzip");
    let mut inflated = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut inflated)
        .expect("valid gzip");
    assert_eq!(
        inflated, committed,
        "the gzipped page inflates to the committed page"
    );
    assert!(!String::from_utf8_lossy(&body).contains(TITLE));
    t.line(format!(
        "guest: GET /c/ -> {} ({} bytes, the committed guest.html)",
        page.status(),
        body.len()
    ));
    let open = json!({"token": s.token}).to_string();
    let (rs, body) = wire::call(
        &r,
        wire::req(Method::POST, "/c/api/open", SAME, open),
        visitor(1),
    )
    .await;
    let opened: Value = serde_json::from_slice(&body).unwrap();
    t.line(format!(
        "guest: POST /c/api/open -> {} {opened}",
        rs.status()
    ));
    assert_eq!(rs.status(), 200);
    assert_eq!(
        opened,
        json!({"key": true, "mode": "interact"}),
        "no title, id or expiry before the key"
    );

    // 2. The key: a grant, then `welcome` carries the title.
    let join = json!({"token": s.token, "key": key, "name": "Ana"}).to_string();
    let (rs, body) = wire::call(
        &r,
        wire::req(Method::POST, "/c/api/join", SAME, join),
        visitor(1),
    )
    .await;
    assert_eq!(rs.status(), 200);
    let grant = serde_json::from_slice::<Value>(&body).unwrap()["grant"]
        .as_str()
        .unwrap()
        .to_owned();
    t.line(format!(
        "guest: POST /c/api/join (key, name Ana) -> {} grant <{} chars>",
        rs.status(),
        grant.len()
    ));
    let stop = CancellationToken::new();
    let mut ws = connect(&r, 1, &stop).await;
    say(
        &mut ws,
        json!({"t": "hello", "grant": grant, "after": null}),
        &mut t,
    )
    .await;
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["t"] == "welcome",
        &mut t,
    )
    .await;
    let welcome = got
        .iter()
        .find(|f| f["t"] == "welcome")
        .expect("welcome")
        .clone();
    assert_eq!(welcome["title"], TITLE);
    assert_eq!(welcome["mode"], "interact");
    let guest = welcome["guest"].as_str().unwrap().to_owned();

    // 3. The guest writes: the agent gets it with the guest's name and the share's ceiling.
    let client = uuid::Uuid::new_v4();
    say(
        &mut ws,
        json!({"t": "send", "id": client, "text": "what about the bonus pool?"}),
        &mut t,
    )
    .await;
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["t"] == "sent",
        &mut t,
    )
    .await;
    assert_eq!(got.last().unwrap()["state"], "queued");
    let msg = w.agent.sent.lock()[0].clone();
    t.line(format!(
        "agent: GuestInput session={} share={} guest={} name={} ceiling={:?} text={:?}",
        msg.session, msg.share, msg.guest, msg.name, msg.ceiling, msg.text
    ));
    assert_eq!(
        (msg.session, msg.guest.as_str(), msg.name.as_str()),
        (session, guest.as_str(), "Ana")
    );
    assert_eq!(msg.ceiling, tools::Risk::Mutating);

    // The agent opens the guest's turn (`InputInjected`, then `TurnStarted` with its wrapper).
    let turn = TurnId(uuid::Uuid::new_v4());
    let wrapped = format!(
        "<message from=\"Ana · chat-guest:{guest}\" via=\"shared chat link\" at=\"2026-12-17T22:00:00+00:00\">\nwhat about the bonus pool?\n</message>"
    );
    w.engine
        .on_agent(event(
            json!({"type": "InputInjected", "session": session, "id": msg.input, "turn": turn}),
        ))
        .await;
    w.engine
        .on_agent(event(
            json!({"type": "TurnStarted", "session": session, "turn": turn,
            "text": wrapped, "model": "m", "turn_seq": 3}),
        ))
        .await;
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["ev"]["kind"] == "turn_started",
        &mut t,
    )
    .await;
    let started = events(&got)
        .into_iter()
        .find(|e| e["ev"]["kind"] == "turn_started")
        .expect("turn_started");
    let ana = json!({"kind": "guest", "guest": guest, "name": "Ana"});
    assert_eq!(started["ev"]["author"], ana);
    let user = events(&got)
        .into_iter()
        .find(|e| e["ev"]["kind"] == "user")
        .expect("the guest's row");
    assert_eq!(
        (&user["ev"]["author"], &user["ev"]["text"]),
        (&ana, &json!("what about the bonus pool?"))
    );
    assert!(
        got.iter()
            .any(|f| f["t"] == "sent" && f["state"] == "started")
    );

    // 4. A tool call in the guest's turn asks the owner: the real approval actor names the guest
    // on the owner's card and refuses the double; the guest sees only a wait.
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
    let approvals = <tools::Approval as kameo::actor::Spawn>::spawn(tools::Approval::new(
        rt,
        Duration::from_secs(30),
    ));
    let ana_guest = tools::ChatGuest {
        share: msg.share.clone(),
        guest: msg.guest.clone(),
        name: msg.name.clone(),
    };
    approvals
        .ask(tools::SetTurnGuest {
            session,
            guest: Some(ana_guest.clone()),
        })
        .await
        .unwrap();
    let asked = tokio::spawn({
        let approvals = approvals.clone();
        async move {
            let resolved: tools::ApprovalResolved = approvals
                .ask(tools::approval::RequestApproval {
                    session,
                    tool: "write_file".into(),
                    args: json!({"path": "/srv/payroll/bonus.csv", "content": "PRIVATE-ROWS"}),
                    risk: tools::Risk::Mutating,
                    call_id: Some("call_1".into()),
                    always_ask: None,
                    secret_reads: Vec::new(),
                    root_session: None,
                })
                .await
                .unwrap();
            resolved
        }
    });
    let card = loop {
        let pending: Vec<tools::approval::ApprovalRequested> =
            approvals.ask(tools::PendingApprovals).await.unwrap();
        if let Some(c) = pending.first() {
            break c.clone();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    t.line(format!(
        "owner: ApprovalRequested {}",
        serde_json::to_string(&card).unwrap()
    ));
    assert_eq!(
        card.requested_by.as_ref(),
        Some(&ana_guest),
        "the owner's card names the guest"
    );
    w.engine.on_approval_requested(card.clone());
    let double: bool = approvals
        .ask(tools::ResolveBy {
            id: card.id,
            decision: tools::Decision::Allow,
            by: tools::journal::Answerer::Double,
        })
        .await
        .unwrap();
    t.line(format!("double: ResolveBy(allow) -> accepted={double}"));
    assert!(!double, "the double never answers a guest turn's card");
    let _: bool = approvals
        .ask(tools::Resolve {
            id: card.id,
            decision: tools::Decision::Deny,
        })
        .await
        .unwrap();
    let resolved = asked.await.unwrap();
    t.line(format!(
        "owner: Resolve(deny) -> {}",
        serde_json::to_string(&resolved).unwrap()
    ));
    w.engine.on_approval_resolved(resolved);
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["ev"]["kind"] == "approval_done",
        &mut t,
    )
    .await;
    let wait = events(&got)
        .into_iter()
        .find(|e| e["ev"]["kind"] == "approval_wait")
        .expect("approval_wait");
    assert_eq!(wait["ev"]["tool"], "write_file");
    assert!(
        got.iter().all(
            |f| !f.to_string().contains("PRIVATE-ROWS") && !f.to_string().contains("bonus.csv")
        )
    );

    // 5. A vault value split across two deltas never streams, not even its first half.
    w.engine
        .on_agent(event(json!({"type": "TextDelta", "session": session, "turn": turn, "text": "The key is sk-live-PLANTED-"})))
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    w.engine
        .on_agent(event(json!({"type": "TextDelta", "session": session, "turn": turn, "text": "9f8e7d6c5b4a3210, done."})))
        .await;
    w.engine
        .on_agent(event(json!({"type": "TurnFinished", "session": session, "turn": turn,
            "stop_reason": "stop", "usage": {"prompt": 1, "completion": 1, "cached": 0}, "context": 2})))
        .await;
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["ev"]["kind"] == "turn_finished",
        &mut t,
    )
    .await;
    let all = got
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !all.contains("sk-live") && !all.contains("PLANTED"),
        "{all}"
    );
    let text = events(&got)
        .into_iter()
        .rev()
        .find(|e| e["ev"]["kind"] == "assistant_text")
        .expect("streamed text");
    assert!(
        text["ev"]["text"].as_str().unwrap().ends_with(", done."),
        "{text}"
    );
    let last = events(&got).last().unwrap()["seq"].as_u64().unwrap();

    // 6. The guest drops; the owner's next turn runs meanwhile; `hello.after` replays only that.
    ws.close(None).await.unwrap();
    t.line(format!("guest: socket closed after seq {last}"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let owner_turn = TurnId(uuid::Uuid::new_v4());
    w.engine
        .on_agent(event(
            json!({"type": "TurnStarted", "session": session, "turn": owner_turn,
            "text": "and the hiring plan?", "model": "m", "turn_seq": 7}),
        ))
        .await;
    w.engine
        .on_agent(event(json!({"type": "TextDelta", "session": session, "turn": owner_turn, "text": "Two hires in Q3."})))
        .await;
    w.engine
        .on_agent(event(json!({"type": "TurnFinished", "session": session, "turn": owner_turn,
            "stop_reason": "stop", "usage": {"prompt": 1, "completion": 1, "cached": 0}, "context": 2})))
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut ws = connect(&r, 1, &stop).await;
    say(
        &mut ws,
        json!({"t": "hello", "grant": grant, "after": last}),
        &mut t,
    )
    .await;
    let got = frames(
        &mut ws,
        Duration::from_secs(2),
        |f| f["ev"]["kind"] == "turn_finished",
        &mut t,
    )
    .await;
    let welcome = got.iter().find(|f| f["t"] == "welcome").expect("welcome");
    assert_eq!(
        welcome["seq"].as_u64(),
        Some(last),
        "events continue after `after`"
    );
    let replay = events(&got);
    assert!(!replay.is_empty());
    assert!(
        replay.iter().all(|e| e["seq"].as_u64().unwrap() > last),
        "only missed events"
    );
    let seqs: Vec<u64> = replay.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|p| p[1] == p[0] + 1), "{seqs:?}");
    assert_eq!(replay[0]["ev"]["text"], "and the hiring plan?");
    assert!(replay.iter().any(|e| e["ev"]["text"] == "Two hires in Q3."));
    assert!(
        replay
            .iter()
            .all(|e| e["ev"]["text"] != "what about the bonus pool?"),
        "nothing before `after`"
    );
    t.line(format!(
        "guest: resumed after {last}: replayed seqs {seqs:?}"
    ));

    if let Ok(dir) = std::env::var("CHATSHARE_PROOF_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(std::path::Path::new(&dir).join("journey.txt"), t.text()).unwrap();
    }
}
