//! T13 / §3 per-frame checks (design 251): socket caps, frame and send rates, queue caps, sizes,
//! name rules, the key alphabet and the per-IP API budget.

use crate::common;

use std::collections::HashSet;
use std::time::Duration;

use chatshare::ChatShareMode;
use chatshare::auth;
use chatshare::engine::{SOCKETS_PER_BUCKET, SOCKETS_PER_ENGINE, SOCKETS_PER_SHARE};
use common::*;
use runtime::SessionId;
use serde_json::json;

async fn world(mode: ChatShareMode) -> (World, Shared) {
    let w = World::new().await;
    let session = SessionId::new();
    let history = (0..120)
        .map(|i| entry(json!({"role": "assistant", "text": format!("row {i}")})))
        .collect();
    w.seed(session, "Trip", history);
    let s = w.share(session, mode, false, None).await;
    (w, s)
}

#[tokio::test]
async fn socket_caps_enforced() {
    let (w, s) = world(ChatShareMode::Observe).await;
    // Per (share, IP bucket): the 5th socket from one IP closes 4429.
    let mut open = Vec::new();
    for _ in 0..SOCKETS_PER_BUCKET {
        let grant = w.join(&s, "Ana", ip(1)).await;
        open.push(w.guest(&grant, ip(1)).await.0);
    }
    let grant = w.join(&s, "Ana", ip(1)).await;
    let mut extra = Guest::connect(&w.engine, ip(1));
    extra.say(json!({"t": "hello", "grant": grant})).await;
    assert_eq!(extra.close_code().await, 4429);
    assert!(extra.seen.iter().all(|t| !t.contains("welcome")));
    // IPv6 shares a bucket per /64.
    let a: std::net::IpAddr = "2001:db8:1:2::1".parse().unwrap();
    let b: std::net::IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
    assert_eq!(auth::ip_bucket(a), auth::ip_bucket(b));
    drop(open);
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Per share and per engine, at the admission seam.
    let mut slots = Vec::new();
    for i in 0..SOCKETS_PER_SHARE {
        slots.push(
            w.engine
                .admit_socket("share-x", &format!("b{}", i / SOCKETS_PER_BUCKET))
                .expect("under the share cap"),
        );
    }
    assert_eq!(
        w.engine.admit_socket("share-x", "fresh").err(),
        Some(4503),
        "share cap"
    );
    drop(slots);
    assert!(
        w.engine.admit_socket("share-x", "fresh").is_ok(),
        "slots are freed on drop"
    );
    let mut slots = Vec::new();
    for i in 0..SOCKETS_PER_ENGINE {
        let share = format!("s{}", i / SOCKETS_PER_SHARE as usize);
        let bucket = format!("b{}", i);
        slots.push(
            w.engine
                .admit_socket(&share, &bucket)
                .expect("under the engine cap"),
        );
    }
    assert_eq!(
        w.engine.admit_socket("another", "b").err(),
        Some(4503),
        "engine cap"
    );
}

#[tokio::test]
async fn frame_flood_closes_4429() {
    let (w, s) = world(ChatShareMode::Observe).await;
    let grant = w.join(&s, "Ana", ip(2)).await;
    let (mut g, _) = w.guest(&grant, ip(2)).await;
    for _ in 0..60 {
        g.say(json!({"t": "ping"})).await;
    }
    assert_eq!(g.close_code().await, 4429);
    let pongs = g.seen.iter().filter(|t| t.contains("pong")).count();
    assert!(pongs <= 41, "burst is 40 frames: {pongs} pongs");
}

#[tokio::test]
async fn send_rate_and_queue_caps() {
    let (w, s) = world(ChatShareMode::Interact).await;
    let grant = w.join(&s, "Ana", ip(3)).await;
    let (mut g, _) = w.guest(&grant, ip(3)).await;
    // Sizes: empty and > 16 KiB are refused before anything reaches the agent.
    g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "   "}))
        .await;
    assert_eq!(g.next_json().await["code"], "too_large");
    g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "x".repeat(chatshare::socket::TEXT_MAX + 1)})).await;
    assert_eq!(g.next_json().await["code"], "too_large");
    assert!(w.agent.sent.lock().is_empty());

    let grant = w.join(&s, "Ana", ip(4)).await;
    let (mut g, _) = w.guest(&grant, ip(4)).await;
    // Burst 3, then rate_limited.
    for _ in 0..3 {
        g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "hi"}))
            .await;
        assert_eq!(g.next_json().await["state"], "queued");
    }
    g.say(json!({"t": "send", "id": uuid::Uuid::new_v4(), "text": "hi"}))
        .await;
    assert_eq!(g.next_json().await["code"], "rate_limited");
    // One token back after 2 s, but three sends are already queued: rejected busy.
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let id = uuid::Uuid::new_v4();
    g.say(json!({"t": "send", "id": id, "text": "hi"})).await;
    assert_eq!(
        g.next_json().await,
        json!({"t": "sent", "id": id, "state": "rejected", "reason": "busy"})
    );
    assert_eq!(w.agent.sent.lock().len(), 3);
}

#[tokio::test]
async fn history_page_capped_at_50() {
    let (w, s) = world(ChatShareMode::Observe).await;
    let grant = w.join(&s, "Ana", ip(5)).await;
    let (mut g, _) = w.guest(&grant, ip(5)).await;
    g.say(json!({"t": "history", "before": null, "limit": 100000}))
        .await;
    let h = g.next_json().await;
    assert_eq!(
        h["entries"].as_array().unwrap().len(),
        chatshare::socket::PAGE_MAX as usize
    );
    assert!(
        h["before"].is_string(),
        "older pages exist: {}",
        h["before"]
    );
    g.say(json!({"t": "history", "before": "not-a-cursor"}))
        .await;
    assert_eq!(g.next_json().await["code"], "bad_frame");
}

#[tokio::test]
async fn api_budget_per_ip() {
    let (w, s) = world(ChatShareMode::Observe).await;
    for _ in 0..auth::ATTEMPTS_PER_MIN {
        assert_eq!(w.engine.api_open(&s.token, ip(6)).await.status, 200);
    }
    let a = w.engine.api_open(&s.token, ip(6)).await;
    assert_eq!(
        (a.status, a.body["error"].as_str()),
        (429, Some("rate_limited"))
    );
    let a = w.engine.api_join(&s.token, None, "Ana", ip(6)).await;
    assert_eq!(a.status, 429, "the budget spans all of /c/api/*");
    assert_eq!(
        w.engine.api_open(&s.token, ip(7)).await.status,
        200,
        "other IPs unaffected"
    );
    // Unknown tokens spend the budget too (no free enumeration).
    for _ in 0..auth::ATTEMPTS_PER_MIN {
        let _ = w.engine.api_open(&auth::new_token().0, ip(8)).await;
    }
    assert_eq!(w.engine.api_open(&s.token, ip(8)).await.status, 429);
}

#[tokio::test]
async fn name_rules() {
    assert_eq!(auth::clean_name("  Ana  ").as_deref(), Some("Ana"));
    assert_eq!(
        auth::clean_name("A\u{202E}na\u{200B}\u{0007}").as_deref(),
        Some("Ana")
    );
    assert_eq!(
        auth::clean_name(&"é".repeat(60)).map(|n| n.chars().count()),
        Some(40)
    );
    for bad in ["", "   ", "\u{202E}\u{2066}", "\n\t"] {
        assert_eq!(auth::clean_name(bad), None, "{bad:?}");
    }
    let (w, s) = world(ChatShareMode::Observe).await;
    let a = w.engine.api_join(&s.token, None, "\u{202E}", ip(9)).await;
    assert_eq!(
        (a.status, a.body["error"].as_str()),
        (400, Some("bad_name"))
    );
    // Rename keeps the rules and refuses bad names as a refusal.
    let grant = w.join(&s, "Ana", ip(10)).await;
    let (mut g, _) = w.guest(&grant, ip(10)).await;
    g.say(json!({"t": "name", "name": ""})).await;
    assert_eq!(g.next_json().await["code"], "bad_frame");
    g.say(json!({"t": "name", "name": "<b>Bo</b>"})).await;
    g.drain(Duration::from_millis(200)).await;
    let snap = w.engine.presence.snapshot(&s.id, &s.session.to_string());
    assert_eq!(
        snap.viewers[0].name, "<b>Bo</b>",
        "display-only text, kept verbatim, never markup"
    );
}

#[test]
fn key_alphabet_and_normalisation() {
    let mut keys = HashSet::new();
    for _ in 0..2000 {
        let k = auth::new_key();
        assert_eq!(k.len(), 9, "{k}");
        assert_eq!(&k[4..5], "-", "{k}");
        assert!(
            k.chars()
                .filter(|c| *c != '-')
                .all(|c| auth::KEY_ALPHABET.contains(&(c as u8))),
            "{k}"
        );
        assert!(!k.contains(['0', 'O', '1', 'I']), "{k}");
        keys.insert(k);
    }
    assert!(keys.len() > 1990, "keys are random");
    assert_eq!(auth::KEY_ALPHABET.len(), 32);
    let k = auth::new_key();
    let plain = k.replace('-', "");
    assert_eq!(
        auth::normalize_key(&k.to_lowercase()),
        auth::normalize_key(&plain)
    );
    assert!(auth::normalize_key(&plain).is_some());
    assert_eq!(auth::normalize_key("ABCD-EFG"), None, "7 characters");
    assert_eq!(
        auth::normalize_key("ABCD-EFG0"),
        None,
        "0 is not in the alphabet"
    );
    let phc = auth::hash_key(&k).unwrap();
    assert!(
        phc.starts_with("$argon2id$"),
        "stored as argon2id PHC: {phc}"
    );
    assert!(!phc.contains(&plain));
    assert!(auth::verify_key(&k.to_lowercase(), &phc));
    assert!(!auth::verify_key("ZZZZ-ZZZZ", &phc) || k == "ZZZZ-ZZZZ");
    // Tokens: 128-bit, b64url, unique; only the hash is looked up.
    let mut toks = HashSet::new();
    for _ in 0..500 {
        let (t, h) = auth::new_token();
        assert_eq!(t.len(), 22);
        assert!(
            t.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{t}"
        );
        assert_eq!(auth::token_hash(&t), Some(h));
        toks.insert(t);
    }
    assert_eq!(toks.len(), 500);
    assert_eq!(auth::token_hash("short"), None);
}
