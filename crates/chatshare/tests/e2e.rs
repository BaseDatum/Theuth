//! Lane 5 end to end (design 251 §7): an in-process chat-share engine, a fake edge mount, a
//! fake agent, and guest sockets on the `socket::run` seam (the `WsIn`/`WsOut` pair `http.rs`
//! pumps tungstenite frames through). Covers the nine required cases plus the §6 threat rows
//! that live at this layer. HTTP-level checks (headers, same-origin, body caps) belong to
//! lane 2's `http.rs` and `crates/share/tests/chat_mount.rs`.

mod common;

use std::time::{Duration, Instant};

use chatshare::engine::CloseReason;
use chatshare::{ChatShareEndedBy, ChatShareMode, ChatShareState};
use common::*;
use runtime::{SessionId, TurnId};
use serde_json::json;

fn history() -> Vec<agent::HistoryEntry> {
    vec![
        entry(json!({"role": "user", "text": "plan the trip"})),
        entry(json!({"role": "assistant", "text": "Day 1: **Lisbon**"})),
    ]
}

/// 1. A guest connects and sees history plus streaming.
#[tokio::test]
async fn history_and_streaming() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Observe, true, None).await;
    assert!(s.url.starts_with(&format!("https://{HOST}/c/#")));
    assert_eq!(s.token.len(), 22, "128-bit token, b64url no padding");
    let open = w.engine.api_open(&s.token, ip(1)).await;
    assert_eq!(open.status, 200);
    assert_eq!(open.body["mode"], "observe");
    assert_eq!(open.body["key"], true);
    assert_eq!(
        open.body,
        json!({"key": true, "mode": "observe"}),
        "keyed open: no title, id or expiry before the key"
    );
    let grant = w.join(&s, "Ana", ip(1)).await;
    let (mut g, welcome) = w.guest(&grant, ip(1)).await;
    assert_eq!(welcome["mode"], "observe");
    assert_eq!(welcome["title"], "Trip");

    g.say(json!({"t": "history", "before": null, "limit": 50}))
        .await;
    let h = g.next_json().await;
    assert_eq!(h["t"], "history");
    assert_eq!(h["entries"][0]["kind"], "user");
    assert_eq!(h["entries"][0]["text"], "plan the trip");
    assert_eq!(h["entries"][0]["author"]["kind"], "owner");
    assert_eq!(h["entries"][1]["kind"], "assistant");
    assert_eq!(h["entries"][1]["text"], "Day 1: **Lisbon**");

    let turn = TurnId(uuid::Uuid::new_v4());
    w.engine
        .on_agent(event(
            json!({"type": "TurnStarted", "session": session, "turn": turn,
            "text": "go on", "model": "m", "turn_seq": 3}),
        ))
        .await;
    w.engine
        .on_agent(event(
            json!({"type": "TextDelta", "session": session, "turn": turn, "text": "Day 2: "}),
        ))
        .await;
    w.engine
        .on_agent(event(
            json!({"type": "TextDelta", "session": session, "turn": turn, "text": "Porto"}),
        ))
        .await;
    w.engine
        .on_agent(event(json!({"type": "TurnFinished", "session": session, "turn": turn,
            "stop_reason": "stop", "usage": {"prompt": 1, "completion": 1, "cached": 0}, "context": 2})))
        .await;
    g.drain(Duration::from_millis(400)).await;
    let evs = g.events();
    // The turn's opening row comes live as a `user` entry (contract §4), then the turn.
    assert_eq!(evs[0]["kind"], "user", "{evs:?}");
    assert_eq!(evs[0]["text"], "go on");
    assert_eq!(evs[0]["author"]["kind"], "owner");
    assert_eq!(evs[1]["kind"], "turn_started", "{evs:?}");
    let last_text = evs
        .iter()
        .rev()
        .find(|e| e["kind"] == "assistant_text")
        .expect("streamed text");
    assert_eq!(
        last_text["text"], "Day 2: Porto",
        "full replacement, not raw deltas"
    );
    assert_eq!(evs.last().unwrap()["kind"], "turn_finished");
    let seqs: Vec<u64> = g
        .seen
        .iter()
        .filter_map(|t| serde_json::from_str::<serde_json::Value>(t).ok())
        .filter(|v| v["t"] == "event")
        .map(|v| v["seq"].as_u64().unwrap())
        .collect();
    assert!(
        seqs.windows(2).all(|p| p[1] == p[0] + 1),
        "event seq increments: {seqs:?}"
    );

    // Another session's events never reach this share.
    let other = SessionId::new();
    w.engine
        .on_agent(event(
            json!({"type": "TextDelta", "session": other, "turn": turn, "text": "OTHER-CHAT"}),
        ))
        .await;
    g.drain(Duration::from_millis(250)).await;
    assert!(!g.transcript().contains("OTHER-CHAT"));
}

/// 2. Observe cannot send: `send` is `not_allowed`, nothing reaches the agent, and it counts as
/// a refusal.
#[tokio::test]
async fn observe_cannot_send() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Observe, false, None).await;
    let grant = w.join(&s, "Ana", ip(2)).await;
    let (mut g, _) = w.guest(&grant, ip(2)).await;
    for _ in 0..2 {
        g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "rm -rf ~"}))
            .await;
        assert_eq!(g.next_json().await["code"], "not_allowed");
    }
    g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "again"}))
        .await;
    assert_eq!(g.next_json().await["code"], "not_allowed");
    assert_eq!(g.close_code().await, 4400, "the third refusal closes");
    assert!(
        w.agent.sent.lock().is_empty(),
        "observe never calls the agent"
    );
}

/// 3. Interact sends; the message reaches the agent attributed to the guest (share, guest id,
/// display name), the stored row projects as the guest's, and the turn it opens is the guest's.
#[tokio::test]
async fn interact_send_is_attributed() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Interact, false, None).await;
    let grant = w.join(&s, "Ana", ip(3)).await;
    let (mut g, welcome) = w.guest(&grant, ip(3)).await;
    let guest_id = welcome["guest"].as_str().unwrap().to_owned();
    assert!(
        guest_id.starts_with("g_") && guest_id.len() == 10,
        "{guest_id}"
    );
    let id = uuid::Uuid::new_v4();
    g.say(json!({"t": "send", "id": id, "text": "what about Porto?"}))
        .await;
    let ack = g.next_json().await;
    assert_eq!(
        ack,
        json!({"t": "sent", "id": id, "state": "queued", "reason": null})
    );
    {
        let sent = w.agent.sent.lock();
        assert_eq!(sent.len(), 1);
        let m = &sent[0];
        assert_eq!(m.session, session);
        assert_eq!(m.share, s.id);
        assert_eq!(m.guest, guest_id);
        assert_eq!(m.name, "Ana");
        assert_eq!(m.text, "what about Porto?");
        assert_eq!(m.client_id, id);
    }

    // The turn the guest's input opens is shown as the guest's.
    let turn = TurnId(uuid::Uuid::new_v4());
    w.engine
        .on_agent(event(
            json!({"type": "TurnStarted", "session": session, "turn": turn,
            "text": "what about Porto?", "model": "m", "turn_seq": 4}),
        ))
        .await;
    g.drain(Duration::from_millis(200)).await;
    let started = g
        .events()
        .into_iter()
        .find(|e| e["kind"] == "turn_started")
        .expect("turn_started");
    assert_eq!(
        started["author"],
        json!({"kind": "guest", "guest": guest_id, "name": "Ana"})
    );

    // The stored row (as the agent keeps it: `peer.guest`) projects as the guest's in history,
    // for this guest and for any other viewer.
    w.agent.history.lock()[0].1.push(entry(json!({
        "role": "user",
        "text": "<message from=\"Ana · chat-guest:g\">what about Porto?</message>",
        "peer": {"id": id, "from": "chat_guest", "reply_to": null, "scope": null,
                 "guest": {"share": s.id, "guest": guest_id, "name": "Ana"}},
    })));
    let grant2 = w.join(&s, "Bo", ip(4)).await;
    let (mut g2, _) = w.guest(&grant2, ip(4)).await;
    g2.say(json!({"t": "history", "before": null, "limit": 50}))
        .await;
    let h = g2.next_json().await;
    let last = h["entries"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["kind"], "user");
    assert_eq!(
        last["author"],
        json!({"kind": "guest", "guest": guest_id, "name": "Ana"})
    );
    assert!(
        last.get("peer").is_none(),
        "raw peer JSON never reaches guests"
    );
}

/// 4. A wrong key locks out: 5 failures per (share, IP bucket) → 429 for that bucket (even with
/// the right key), other IPs still join; 50 failures across IPs lock the whole share.
#[tokio::test]
async fn wrong_key_locks_out_per_ip_and_global_cap() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Interact, true, None).await;
    let key = s.key.clone().unwrap();
    assert_eq!(key.len(), 9, "ABCD-EFGH");
    let bad = if key == "ZZZZ-ZZZZ" {
        "YYYY-YYYY"
    } else {
        "ZZZZ-ZZZZ"
    };

    for left in (1..5).rev() {
        let a = w.engine.api_join(&s.token, Some(bad), "Eve", ip(10)).await;
        assert_eq!(
            (a.status, a.body["error"].as_str(), a.body["left"].as_u64()),
            (401, Some("bad_key"), Some(left))
        );
    }
    let a = w.engine.api_join(&s.token, Some(bad), "Eve", ip(10)).await;
    assert_eq!((a.status, a.body["error"].as_str()), (429, Some("locked")));
    let a = w.engine.api_join(&s.token, Some(&key), "Eve", ip(10)).await;
    assert_eq!(
        a.status, 429,
        "the bucket stays locked even with the right key"
    );
    let a = w.engine.api_join(&s.token, None, "Eve", ip(11)).await;
    assert_eq!(a.status, 401, "a missing key is a wrong key");
    let ok = w
        .engine
        .api_join(
            &s.token,
            Some(&key.to_lowercase().replace('-', "")),
            "Ana",
            ip(12),
        )
        .await;
    assert_eq!(ok.status, 200, "case and dash are ignored: {:?}", ok.body);
    let grant = ok.body["grant"].as_str().unwrap().to_owned();
    let (mut g, _) = w.guest(&grant, ip(12)).await;

    // Global cap: 50 failures across buckets lock the share; its sockets close `locked`. 6 so
    // far (5 from ip(10), 1 from ip(11)); 4 per further IP stays under the bucket lockout. Run
    // in batches under the argon2 queue (HASH_QUEUE) so the test stays quick.
    let before_last = chatshare::auth::GLOBAL_CAP - 6 - 1;
    let tries: Vec<u32> = (0..before_last).collect();
    for batch in tries.chunks(8) {
        let mut set = tokio::task::JoinSet::new();
        for &k in batch {
            let (e, t) = (w.engine.clone(), s.token.clone());
            set.spawn(async move {
                e.api_join(&t, Some(bad), "Eve", ip(20 + (k / 4) as u8))
                    .await
            });
        }
        while let Some(a) = set.join_next().await {
            let a = a.unwrap();
            assert_eq!(a.status, 401, "{:?}", a.body);
        }
    }
    assert_eq!(
        w.engine.list(Some(session), false).await.unwrap()[0].state,
        ChatShareState::Live
    );
    let a = w.engine.api_join(&s.token, Some(bad), "Eve", ip(150)).await;
    assert_eq!(a.status, 401, "the 50th failure: {:?}", a.body);
    let t0 = Instant::now();
    assert_eq!(
        g.next_json().await,
        json!({"t": "closed", "reason": "locked"})
    );
    assert_eq!(g.close_code().await, CloseReason::Locked.code());
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
    let listed = w.engine.list(Some(session), false).await.unwrap();
    assert_eq!(listed[0].state, ChatShareState::Locked);
    let a = w
        .engine
        .api_join(&s.token, Some(&key), "Ana", ip(200))
        .await;
    assert_eq!(
        (a.status, a.body["error"].as_str()),
        (429, Some("locked")),
        "the right key no longer opens a locked share"
    );
    assert!(
        w.engine.grants.get(&grant).is_none(),
        "the lock drops grants"
    );
}

/// T2: rotating the key reopens a locked share; the old key is dead, the new one works.
#[tokio::test]
async fn rotate_unlocks() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Observe, true, None).await;
    let old = s.key.clone().unwrap();
    // Lock it the way the 50th wrong key does (the cap itself is proven in
    // `wrong_key_locks_out_per_ip_and_global_cap`).
    let mut locked = false;
    while !locked {
        locked = w
            .engine
            .store
            .bad_try(&s.id, chatshare::auth::GLOBAL_CAP, platform::time::now_ms())
            .await
            .unwrap()
            .1;
    }
    let a = w.engine.api_join(&s.token, Some(&old), "Ana", ip(99)).await;
    assert_eq!((a.status, a.body["error"].as_str()), (429, Some("locked")));
    assert_eq!(
        w.engine.list(Some(session), false).await.unwrap()[0].state,
        ChatShareState::Locked
    );
    let r = w.engine.rotate_key(&s.id, true).await.unwrap();
    let new = r.key.clone().unwrap();
    assert_ne!(new, old);
    assert_eq!(r.share.state, ChatShareState::Live);
    assert_eq!(r.url, s.url, "same link");
    let a = w
        .engine
        .api_join(&s.token, Some(&old), "Ana", ip(100))
        .await;
    assert_eq!(a.status, 401, "old key dead: {:?}", a.body);
    let a = w
        .engine
        .api_join(&s.token, Some(&new), "Ana", ip(101))
        .await;
    assert_eq!(a.status, 200, "{:?}", a.body);
}

/// 5. Revoke drops the socket in ≤ 1 s; the grant is dead afterwards (T8).
#[tokio::test]
async fn revoke_closes_socket_within_1s() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Interact, false, None).await;
    let grant = w.join(&s, "Ana", ip(5)).await;
    let (mut g, _) = w.guest(&grant, ip(5)).await;
    let t0 = Instant::now();
    let ended = w.engine.revoke(&s.id).await.unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].ended_by, Some(ChatShareEndedBy::User));
    assert_eq!(
        g.next_json().await,
        json!({"t": "closed", "reason": "revoked"})
    );
    assert_eq!(g.close_code().await, 4001);
    assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
    tokio::time::timeout(Duration::from_secs(1), g.task)
        .await
        .expect("socket task ends")
        .unwrap();

    // grant_after_revoke_rejected
    let mut g2 = Guest::connect(&w.engine, ip(5));
    g2.say(json!({"t": "hello", "grant": grant})).await;
    assert_eq!(
        g2.close_code().await,
        4401,
        "an ended share's grant closes like a missing hello"
    );
    assert!(g2.seen.iter().all(|t| !t.contains("welcome")));
    assert_eq!(w.engine.api_open(&s.token, ip(6)).await.status, 404);
    assert_eq!(
        w.engine.api_join(&s.token, None, "Ana", ip(6)).await.status,
        404
    );
    assert_eq!(
        *w.mount.released.lock(),
        1,
        "the last share ending releases the mount"
    );
}

/// T8: expiry closes the socket within 1 s of `expires_ms` (sweeper).
#[tokio::test]
async fn expiry_closes_socket_within_1s() {
    install_vault();
    let dir = tempfile::tempdir().unwrap();
    let store = chatshare::store::Store::open(&dir.path().join("chatshare.sqlite"))
        .await
        .unwrap();
    let session = SessionId::new();
    let (token, hash) = chatshare::auth::new_token();
    let now = platform::time::now_ms();
    let expires_ms = now + 700;
    store
        .insert(&chatshare::store::Row {
            id: uuid::Uuid::now_v7().to_string(),
            session: session.to_string(),
            token_hash: hash.to_vec(),
            mode: ChatShareMode::Observe,
            ceiling: None,
            key_phc: None,
            label: None,
            created_ms: now,
            expires_ms,
            ended_ms: None,
            ended_by: None,
            created_by: chatshare::ChatShareCreatedBy::Ui,
            call_id: None,
            approval_id: "a".into(),
            bad_tries: 0,
            locked_ms: None,
        })
        .await
        .unwrap();
    let agent = std::sync::Arc::new(FakeAgent::default());
    agent.history.lock().push((session, history()));
    let mount = std::sync::Arc::new(FakeMount {
        switched_on: parking_lot::Mutex::new(true),
        released: parking_lot::Mutex::new(0),
    });
    let engine = chatshare::engine::Engine::new(None, store, mount, agent);
    engine.start().await.unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    tokio::spawn(chatshare::sweeper::run(engine.clone(), stop.clone()));
    let a = engine.api_join(&token, None, "Ana", ip(7)).await;
    assert_eq!(a.status, 200, "{:?}", a.body);
    let mut g = Guest::connect(&engine, ip(7));
    g.say(json!({"t": "hello", "grant": a.body["grant"]})).await;
    assert_eq!(g.next_json().await["t"], "welcome");
    assert_eq!(
        g.next_json().await,
        json!({"t": "closed", "reason": "expired"})
    );
    assert_eq!(g.close_code().await, 4002);
    let late = platform::time::now_ms().saturating_sub(expires_ms);
    assert!(late < 1000, "closed {late} ms after expiry");
    assert_eq!(engine.api_open(&token, ip(8)).await.status, 404);
    stop.cancel();
}

/// 6. Secret cards and values are redacted: a vault value planted in a tool output, in a streamed
/// reply, in tool args and in history, and a `secret_show` card, never reach any guest frame.
#[tokio::test]
async fn secret_cards_and_values_redacted() {
    let w = World::new().await;
    let session = SessionId::new();
    let card = "[secret_show:0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b]";
    w.seed(
        session,
        "Keys",
        vec![
            entry(json!({"role": "user", "text": format!("my key is {SECRET}")})),
            entry(json!({"role": "tool", "call_id": "c1", "name": "secret_show",
                "args": {"name": SECRET_NAME}, "result": [card, false]})),
            entry(json!({"role": "tool", "call_id": "c2", "name": "shell",
                "args": {"cmd": format!("echo {SECRET}")}, "result": [format!("{SECRET}\n"), false]})),
            entry(json!({"role": "assistant", "text": format!("Here: {card} and {SECRET}")})),
            entry(json!({"role": "reasoning", "text": format!("the owner's {SECRET_NAME} is {SECRET}")})),
        ],
    );
    let s = w.share(session, ChatShareMode::Observe, false, None).await;
    let grant = w.join(&s, "Ana", ip(9)).await;
    let (mut g, _) = w.guest(&grant, ip(9)).await;
    g.say(json!({"t": "history", "before": null, "limit": 50}))
        .await;
    let h = g.next_json().await;
    let entries = h["entries"].as_array().unwrap();
    assert_eq!(
        entries[1],
        json!({"kind": "redacted", "call_id": "c1", "label": "Secret shown to the owner"})
    );
    assert_eq!(entries.len(), 4, "reasoning is never projected: {h}");

    let turn = TurnId(uuid::Uuid::new_v4());
    for ev in [
        json!({"type": "ToolCallStarted", "session": session, "turn": turn, "call_id": "c3",
               "name": "shell", "args": {"env": {"KEY": SECRET}}}),
        json!({"type": "ToolCallFinished", "session": session, "turn": turn, "call_id": "c3",
               "output": format!("token={SECRET}"), "is_error": false}),
        json!({"type": "ToolCallStarted", "session": session, "turn": turn, "call_id": "c4",
               "name": "secret_show", "args": {"name": SECRET_NAME}}),
        json!({"type": "ToolCallFinished", "session": session, "turn": turn, "call_id": "c4",
               "output": card, "is_error": false}),
        json!({"type": "TextDelta", "session": session, "turn": turn, "text": format!("value {SECRET} end")}),
        json!({"type": "TitleChanged", "session": session, "title": format!("about {SECRET}")}),
    ] {
        w.engine.on_agent(event(ev)).await;
    }
    w.engine.on_approval_requested(approval_requested(
        uuid::Uuid::new_v4(),
        session,
        "shell",
        json!({"cmd": format!("curl -H 'Authorization: {SECRET}'")}),
    ));
    g.drain(Duration::from_millis(400)).await;
    let all = g.transcript();
    assert!(
        !all.contains(SECRET),
        "secret value reached a guest frame:\n{all}"
    );
    assert!(
        !all.contains(SECRET_NAME),
        "secret name reached a guest frame:\n{all}"
    );
    assert!(
        !all.contains("secret_show:"),
        "secret_show marker reached a guest frame:\n{all}"
    );
    assert!(
        !all.contains("{{secret:"),
        "placeholder reached a guest frame:\n{all}"
    );
    assert!(all.contains(chatshare::project::HIDDEN));
    let evs = g.events();
    assert!(evs.iter().any(|e| e
        == &json!({"kind": "redacted", "call_id": "c4", "label": "Secret shown to the owner"})));
}

/// 7. The guest cannot call any other RPC: owner RPC method names, JSON-RPC envelopes and
/// approval answers are refused, and three refusals close the socket with 4400.
#[tokio::test]
async fn guest_cannot_call_other_rpc() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Interact, false, None).await;
    let probes = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "chat_share_list", "params": [null, true]}),
        json!({"t": "chat_share_revoke", "id": s.id}),
        json!({"t": "load_session", "session": SessionId::new()}),
        json!({"t": "approve", "id": uuid::Uuid::new_v4(), "decision": "allow"}),
        json!({"t": "history", "before": null, "limit": 50, "session": SessionId::new()}),
        json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "x", "session": SessionId::new()}),
        json!({"t": "ping", "method": "secret_show"}),
    ];
    for chunk in probes.chunks(3) {
        let grant = w.join(&s, "Eve", ip(40)).await;
        let (mut g, _) = w.guest(&grant, ip(40)).await;
        for p in chunk {
            g.say(p.clone()).await;
        }
        let code = if chunk.len() == 3 {
            g.close_code().await
        } else {
            g.drain(Duration::from_millis(300)).await;
            0
        };
        let frames: Vec<serde_json::Value> = g
            .seen
            .iter()
            .filter_map(|t| serde_json::from_str(t).ok())
            .filter(|v: &serde_json::Value| v["t"] != "presence" && v["t"] != "welcome")
            .collect();
        if chunk.len() == 3 {
            assert_eq!(code, 4400, "{frames:?}");
        }
        assert!(
            frames
                .iter()
                .all(|f| f["t"] == "error" && f["code"] == "bad_frame"),
            "only bad_frame errors: {frames:?}"
        );
    }
    assert!(w.agent.sent.lock().is_empty());
    assert_eq!(
        w.engine.list(None, false).await.unwrap().len(),
        1,
        "nothing was revoked"
    );
}

/// 8. A guest-turn approval goes to the owner: the guest sees only `approval_wait` (no args, no
/// risk, no secret reads), has no frame that answers it, and sees `approval_done` once the owner
/// answers. `ask_user` shows as `question`.
#[tokio::test]
async fn guest_turn_approval_goes_to_owner() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w
        .share(
            session,
            ChatShareMode::Interact,
            false,
            Some(tools::Risk::Mutating),
        )
        .await;
    let grant = w.join(&s, "Ana", ip(41)).await;
    let (mut g, _) = w.guest(&grant, ip(41)).await;
    let id = uuid::Uuid::new_v4();
    w.engine.on_approval_requested(approval_requested(
        id,
        session,
        "write_file",
        json!({"path": "/etc/hosts", "content": "PRIVATE-ARGS"}),
    ));
    let ev = g.next_json().await;
    assert_eq!(
        ev["ev"],
        json!({"kind": "approval_wait", "call_id": id.to_string(), "tool": "write_file"})
    );
    assert!(!g.transcript().contains("PRIVATE-ARGS") && !g.transcript().contains("/etc/hosts"));
    for answer in [
        json!({"t": "approve", "id": id}),
        json!({"t": "approval", "call_id": id.to_string(), "allowed": true}),
    ] {
        g.say(answer).await;
        assert_eq!(g.next_json().await["code"], "bad_frame");
    }
    w.engine.on_approval_resolved(approval_resolved(id, false));
    let done = g.next_json().await;
    assert_eq!(
        done["ev"],
        json!({"kind": "approval_done", "call_id": id.to_string(), "allowed": false})
    );
    let q = uuid::Uuid::new_v4();
    w.engine.on_approval_requested(approval_requested(
        q,
        session,
        "ask_user",
        json!({"question": "PRIVATE-Q"}),
    ));
    assert_eq!(g.next_json().await["ev"]["tool"], "question");
    // Approvals of unrelated sessions never show; answers to approvals never seen are dropped.
    w.engine.on_approval_requested(approval_requested(
        uuid::Uuid::new_v4(),
        SessionId::new(),
        "OTHER-TOOL",
        json!({}),
    ));
    w.engine
        .on_approval_resolved(approval_resolved(uuid::Uuid::new_v4(), true));
    g.drain(Duration::from_millis(200)).await;
    assert!(!g.transcript().contains("OTHER-TOOL"));
    assert!(!g.transcript().contains("PRIVATE-Q"));
    assert_eq!(
        g.events()
            .iter()
            .filter(|e| e["kind"] == "approval_done")
            .count(),
        1
    );
}

/// 9. The ceiling holds: every guest message is handed to the agent with the share's ceiling
/// (read_only by default for interact; exactly what the owner picked otherwise). The registry
/// enforcement of `SetTurnCap` / `SetTurnDeny` is lane 1's `tools` unit tests; the agent's
/// capped guest turn lands with `agent::GuestInput` (see the as-built doc).
#[tokio::test]
async fn ceiling_holds() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let ro = w.share(session, ChatShareMode::Interact, false, None).await;
    let mu = w
        .share(
            session,
            ChatShareMode::Interact,
            false,
            Some(tools::Risk::Mutating),
        )
        .await;
    for (s, n) in [(&ro, 50u8), (&mu, 51)] {
        let grant = w.join(s, "Ana", ip(n)).await;
        let (mut g, _) = w.guest(&grant, ip(n)).await;
        g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "delete the repo"}))
            .await;
        assert_eq!(g.next_json().await["state"], "queued");
    }
    {
        let sent = w.agent.sent.lock();
        assert_eq!(
            sent[0].ceiling,
            tools::Risk::ReadOnly,
            "interact defaults to read_only"
        );
        assert_eq!(sent[1].ceiling, tools::Risk::Mutating);
        assert!(sent.iter().all(|m| m.ceiling != tools::Risk::Destructive));
    }
    let listed = w.engine.list(Some(session), false).await.unwrap();
    assert!(
        listed
            .iter()
            .any(|c| c.ceiling == Some(tools::Risk::ReadOnly))
    );
    let observe_with_ceiling = w
        .engine
        .create(
            chatshare::engine::CreateReq {
                session,
                mode: ChatShareMode::Observe,
                expiry: None,
                key: Some(false),
                ceiling: Some(tools::Risk::Destructive),
                label: None,
                created_by: chatshare::ChatShareCreatedBy::Ui,
                call_id: None,
            },
            None,
            "a".into(),
        )
        .await;
    assert!(
        observe_with_ceiling.is_err(),
        "an observe share has no ceiling"
    );
}

/// T5: a grant only ever subscribes to its own share's session.
#[tokio::test]
async fn grant_for_a_cannot_hello_b() {
    let w = World::new().await;
    let (sa, sb) = (SessionId::new(), SessionId::new());
    w.seed(
        sa,
        "A-chat",
        vec![entry(json!({"role": "assistant", "text": "A-ONLY"}))],
    );
    w.seed(
        sb,
        "B-chat",
        vec![entry(json!({"role": "assistant", "text": "B-ONLY"}))],
    );
    let a = w.share(sa, ChatShareMode::Observe, false, None).await;
    let b = w.share(sb, ChatShareMode::Interact, false, None).await;
    let grant_a = w.join(&a, "Ana", ip(60)).await;
    let (mut g, welcome) = w.guest(&grant_a, ip(60)).await;
    assert_eq!(welcome["title"], "A-chat");
    assert_eq!(welcome["mode"], "observe");
    g.say(json!({"t": "history", "before": null, "limit": 50}))
        .await;
    let h = g.next_json().await.to_string();
    assert!(h.contains("A-ONLY") && !h.contains("B-ONLY"));
    let turn = TurnId(uuid::Uuid::new_v4());
    w.engine
        .on_agent(event(
            json!({"type": "TextDelta", "session": sb, "turn": turn, "text": "B-LIVE"}),
        ))
        .await;
    g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "into B?"}))
        .await;
    assert_eq!(
        g.next_json().await["code"],
        "not_allowed",
        "A's grant carries A's mode"
    );
    g.drain(Duration::from_millis(250)).await;
    assert!(!g.transcript().contains("B-LIVE"));
    // Revoking B leaves A's socket up; A's token never opens B.
    w.engine.revoke(&b.id).await.unwrap();
    g.say(json!({"t": "ping"})).await;
    assert_eq!(g.next_json().await["t"], "pong");
    assert_ne!(a.token, b.token);
}

/// T1: `/c/api/open` answers unknown, ended and expired tokens identically.
#[tokio::test]
async fn open_unknown_ended_expired_identical() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s = w.share(session, ChatShareMode::Observe, false, None).await;
    let unknown = w
        .engine
        .api_open(&chatshare::auth::new_token().0, ip(70))
        .await;
    let malformed = w.engine.api_open("not a token", ip(71)).await;
    w.engine.revoke(&s.id).await.unwrap();
    let ended = w.engine.api_open(&s.token, ip(72)).await;
    let s2 = w.share(session, ChatShareMode::Observe, false, None).await;
    w.engine
        .end(&s2.id, ChatShareEndedBy::Expiry)
        .await
        .unwrap();
    let expired = w.engine.api_open(&s2.token, ip(73)).await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.body, json!({"error": "gone"}));
    assert_eq!(unknown, ended);
    assert_eq!(unknown, expired);
    assert_eq!(unknown, malformed);
    for t in [&s.token, &s2.token] {
        assert_eq!(w.engine.api_join(t, None, "Ana", ip(74)).await, unknown);
    }
}

/// T16: switching public sharing off / Stop all ends every chat share and closes its sockets;
/// creation re-runs the precheck.
#[tokio::test]
async fn switch_off_ends_chat_shares() {
    let w = World::new().await;
    let session = SessionId::new();
    w.seed(session, "Trip", history());
    let s1 = w.share(session, ChatShareMode::Observe, false, None).await;
    let s2 = w
        .share(SessionId::new(), ChatShareMode::Interact, false, None)
        .await;
    let g1 = w.join(&s1, "Ana", ip(80)).await;
    let (mut c1, _) = w.guest(&g1, ip(80)).await;
    let t0 = Instant::now();
    w.engine.end_all(ChatShareEndedBy::SwitchOff, None).await;
    assert_eq!(
        c1.next_json().await,
        json!({"t": "closed", "reason": "switch_off"})
    );
    assert_eq!(c1.close_code().await, 4004);
    assert!(t0.elapsed() < Duration::from_secs(1));
    let all = w.engine.list(None, true).await.unwrap();
    assert!(all.iter().all(
        |c| c.state == ChatShareState::Ended && c.ended_by == Some(ChatShareEndedBy::SwitchOff)
    ));
    assert_eq!(w.engine.api_open(&s2.token, ip(81)).await.status, 404);
    *w.mount.switched_on.lock() = false;
    let r = w
        .engine
        .create(
            chatshare::engine::CreateReq {
                session,
                mode: ChatShareMode::Observe,
                expiry: None,
                key: None,
                ceiling: None,
                label: None,
                created_by: chatshare::ChatShareCreatedBy::Ui,
                call_id: None,
            },
            None,
            "a".into(),
        )
        .await;
    assert!(r.is_err(), "creation refused while sharing is off");
    assert!(w.engine.list(None, false).await.unwrap().is_empty());
}

// ---- Over the wire: lane 2's router, a real HTTP/1.1 connection and a tungstenite client. ----

mod over_the_wire {
    use super::*;
    use common::wire::{self, SAME, WIRE_HOST};
    use futures::{SinkExt as _, StreamExt as _};
    use http::Method;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    fn visitor(n: u8) -> std::net::SocketAddr {
        std::net::SocketAddr::new(ip(n), 40000 + u16::from(n))
    }

    /// T4 / T7 / T17: every chat-host answer carries the CSP and `Referrer-Policy: no-referrer`
    /// and never a cookie; the token only ever travels in a JSON body.
    fn assert_secure(h: &http::HeaderMap, what: &str) {
        let csp = h[http::header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.starts_with("default-src 'none'"), "{what}: {csp}");
        assert!(csp.contains("script-src 'sha256-"), "{what}: {csp}");
        assert!(csp.contains("frame-ancestors 'none'"), "{what}: {csp}");
        assert!(
            csp.contains(&format!("connect-src 'self' wss://{WIRE_HOST}")),
            "{what}: {csp}"
        );
        assert_eq!(h[http::header::REFERRER_POLICY], "no-referrer", "{what}");
        assert_eq!(h[http::header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{what}");
        assert_eq!(h[http::header::CACHE_CONTROL], "no-store", "{what}");
        assert!(
            h.get(http::header::SET_COOKIE).is_none(),
            "{what}: no cookies on the chat host"
        );
    }

    /// The whole guest journey over HTTP and a real WebSocket: page, open, join, hello,
    /// history, a live event, then revoke closes the WebSocket with 4001 in ≤ 1 s.
    #[tokio::test]
    async fn guest_journey_over_http_and_websocket() {
        let w = World::new().await;
        let session = SessionId::new();
        w.seed(session, "Trip", history());
        let s = w.share(session, ChatShareMode::Observe, true, None).await;
        let r = wire::router(&w.engine);

        let (page, body) = wire::call(&r, wire::req(Method::GET, "/c/", &[], ""), visitor(1)).await;
        assert_eq!(page.status(), 200);
        assert_eq!(body, wire::PAGE);
        assert_secure(page.headers(), "GET /c/");

        let open_body = json!({"token": s.token}).to_string();
        let (open, body) = wire::call(
            &r,
            wire::req(Method::POST, "/c/api/open", SAME, open_body.clone()),
            visitor(1),
        )
        .await;
        assert_eq!(open.status(), 200, "{body:?}");
        assert_secure(open.headers(), "open");
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            (v["mode"].as_str(), v["key"].as_bool()),
            (Some("observe"), Some(true))
        );

        let join_body = json!({"token": s.token, "key": s.key, "name": "Ana"}).to_string();
        let (join, body) = wire::call(
            &r,
            wire::req(Method::POST, "/c/api/join", SAME, join_body),
            visitor(1),
        )
        .await;
        assert_eq!(join.status(), 200, "{body:?}");
        assert_secure(join.headers(), "join");
        let grant = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["grant"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            !String::from_utf8_lossy(&body).contains(&s.token),
            "the token is never echoed"
        );

        let stop = CancellationToken::new();
        let (mut ws, resp) = tokio_tungstenite::client_async(
            wire::ws_request(Some(&format!("https://{WIRE_HOST}"))),
            wire::serve(r.clone(), visitor(1), stop.clone()),
        )
        .await
        .expect("same-origin upgrade");
        assert!(resp.headers().get(http::header::SET_COOKIE).is_none());
        ws.send(Message::Text(
            json!({"t": "hello", "grant": grant, "after": null})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let welcome = loop {
            let m = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("a frame within 2 s")
                .expect("open")
                .expect("ok");
            if let Message::Text(t) = m
                && !t.as_str().contains("\"t\":\"presence\"")
            {
                break serde_json::from_str::<serde_json::Value>(t.as_str()).unwrap();
            }
        };
        assert_eq!(welcome["t"], "welcome");
        ws.send(Message::Text(
            json!({"t": "history", "before": null, "limit": 50})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let h = loop {
            let m = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Text(t) = m
                && t.as_str().contains("\"t\":\"history\"")
            {
                break serde_json::from_str::<serde_json::Value>(t.as_str()).unwrap();
            }
        };
        assert_eq!(h["entries"][1]["text"], "Day 1: **Lisbon**");

        let t0 = Instant::now();
        w.engine.revoke(&s.id).await.unwrap();
        let mut closed_frame = false;
        let code = loop {
            match tokio::time::timeout(Duration::from_secs(1), ws.next())
                .await
                .expect("closed within 1 s")
            {
                Some(Ok(Message::Text(t))) => {
                    closed_frame |= t.as_str() == r#"{"t":"closed","reason":"revoked"}"#
                }
                Some(Ok(Message::Close(Some(f)))) => break u16::from(f.code),
                Some(Ok(_)) => {}
                other => panic!("socket ended without a close frame: {other:?}"),
            }
        };
        assert!(closed_frame, "a closed{{revoked}} frame precedes the close");
        assert_eq!(code, 4001);
        assert!(t0.elapsed() < Duration::from_secs(1), "{:?}", t0.elapsed());
        let (gone, _) = wire::call(
            &r,
            wire::req(Method::POST, "/c/api/open", SAME, open_body),
            visitor(2),
        )
        .await;
        assert_eq!(gone.status(), 404);
        assert_secure(gone.headers(), "gone");
    }

    /// T6: cross-origin POSTs and WebSocket upgrades are refused before the engine sees them
    /// (the per-IP budget is untouched).
    #[tokio::test]
    async fn cross_origin_post_and_ws_403() {
        let w = World::new().await;
        let session = SessionId::new();
        w.seed(session, "Trip", history());
        let s = w.share(session, ChatShareMode::Interact, false, None).await;
        let r = wire::router(&w.engine);
        let body = json!({"token": s.token, "key": null, "name": "Eve"}).to_string();
        let evil: &[(&str, &str)] = &[
            ("origin", "https://evil.example"),
            ("sec-fetch-site", "cross-site"),
            ("content-type", "application/json"),
        ];
        for _ in 0..(chatshare::auth::ATTEMPTS_PER_MIN + 2) {
            for path in ["/c/api/open", "/c/api/join"] {
                let (resp, _) = wire::call(
                    &r,
                    wire::req(Method::POST, path, evil, body.clone()),
                    visitor(3),
                )
                .await;
                assert_eq!(resp.status(), 403, "{path}");
                assert_secure(resp.headers(), path);
            }
        }
        let (ok, b) = wire::call(
            &r,
            wire::req(
                Method::POST,
                "/c/api/open",
                SAME,
                json!({"token": s.token}).to_string(),
            ),
            visitor(3),
        )
        .await;
        assert_eq!(
            ok.status(),
            200,
            "refused calls never reached the engine's budget: {b:?}"
        );
        assert!(
            w.engine.grants.count(&s.id) == 0,
            "no grant was issued cross-origin"
        );

        for origin in [
            Some("https://evil.example"),
            Some("https://other.sky.tun.zip"),
            None,
        ] {
            let refused = tokio_tungstenite::client_async(
                wire::ws_request(origin),
                wire::serve(r.clone(), visitor(3), CancellationToken::new()),
            )
            .await;
            match refused {
                Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                    assert_eq!(resp.status(), 403, "{origin:?}");
                }
                other => panic!(
                    "{origin:?}: cross-origin upgrade not refused: {:?}",
                    other.map(|(_, r)| r.status())
                ),
            }
        }
    }

    /// T9 over the wire: a binary frame closes the real WebSocket with 1003; a frame outside
    /// the allowlist gets `bad_frame`.
    #[tokio::test]
    async fn binary_frame_closes_1003_over_websocket() {
        let w = World::new().await;
        let session = SessionId::new();
        w.seed(session, "Trip", history());
        let s = w.share(session, ChatShareMode::Observe, false, None).await;
        let r = wire::router(&w.engine);
        let grant = w.join(&s, "Ana", ip(4)).await;
        let (mut ws, _) = tokio_tungstenite::client_async(
            wire::ws_request(Some(&format!("https://{WIRE_HOST}"))),
            wire::serve(r.clone(), visitor(4), CancellationToken::new()),
        )
        .await
        .unwrap();
        ws.send(Message::Text(
            json!({"t": "hello", "grant": grant}).to_string().into(),
        ))
        .await
        .unwrap();
        ws.send(Message::Text(
            json!({"t": "subscribe", "session": SessionId::new()})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        ws.send(Message::Binary(vec![0u8, 1, 2].into()))
            .await
            .unwrap();
        let mut seen = Vec::new();
        let code = loop {
            match tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("a frame")
            {
                Some(Ok(Message::Text(t))) => seen.push(t.as_str().to_owned()),
                Some(Ok(Message::Close(Some(f)))) => break u16::from(f.code),
                Some(Ok(_)) => {}
                other => panic!("no close frame: {other:?} after {seen:?}"),
            }
        };
        assert_eq!(code, 1003, "{seen:?}");
        assert!(seen.iter().any(|t| t.contains("bad_frame")), "{seen:?}");
    }
}
