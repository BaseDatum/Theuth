//! T9 (design 251 §6): the guest socket answers nothing but its five frames. Property tests over
//! generated frames (arbitrary JSON, random `t` values, extra fields, oversized, binary, before
//! `hello`, a foreign session id): the engine only ever answers `welcome`/`presence`/`pong`/
//! `history`/`error`/`closed` frames or a close, never an `event` of another session, and never
//! anything after the third refusal.
//!
//! The workspace has no `proptest`; cases come from a fixed-seed xorshift generator so every run
//! is the same and a failure prints its seed.

use crate::common;

use std::time::Duration;

use chatshare::ChatShareMode;
use chatshare::socket::{MAX_IN, WsIn, WsOut};
use common::*;
use runtime::{SessionId, TurnId};
use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn string(&mut self) -> String {
        const POOL: &[&str] = &[
            "hello",
            "history",
            "send",
            "name",
            "ping",
            "pong",
            "welcome",
            "event",
            "approve",
            "chat_share_list",
            "chat_share_revoke",
            "load_session",
            "secret_show",
            "subscribe",
            "HELLO",
            "send ",
            "",
            "\u{0}",
            "../",
            "t",
            "grant",
            "session",
            "__proto__",
        ];
        if self.below(3) == 0 {
            let n = self.below(24) as usize;
            (0..n)
                .map(|_| char::from(32 + self.below(95) as u8))
                .collect()
        } else {
            POOL[self.below(POOL.len() as u64) as usize].to_owned()
        }
    }
    fn value(&mut self, depth: u32) -> Value {
        match self.below(if depth > 2 { 5 } else { 7 }) {
            0 => Value::Null,
            1 => Value::Bool(self.below(2) == 0),
            2 => json!(self.next() as i64),
            3 => json!(self.string()),
            4 => json!(uuid::Uuid::from_u64_pair(self.next(), self.next())),
            5 => Value::Array((0..self.below(4)).map(|_| self.value(depth + 1)).collect()),
            _ => {
                let mut m = serde_json::Map::new();
                for _ in 0..self.below(5) {
                    m.insert(self.string(), self.value(depth + 1));
                }
                Value::Object(m)
            }
        }
    }
    /// A frame that looks like the protocol often enough to reach the deeper checks.
    fn frame(&mut self, foreign: SessionId) -> Value {
        let mut f = match self.below(6) {
            0 => json!({"t": "history", "before": self.value(3), "limit": self.value(3)}),
            1 => json!({"t": "send", "id": self.value(3), "text": self.value(3)}),
            2 => json!({"t": "name", "name": self.value(3)}),
            3 => json!({"t": self.string()}),
            4 => self.value(0),
            _ => json!({"t": "history", "session": foreign, "share": self.string()}),
        };
        if let Value::Object(m) = &mut f
            && self.below(3) == 0
        {
            m.insert(self.string(), self.value(2));
        }
        f
    }
}

const ALLOWED_OUT: &[&str] = &[
    "welcome", "presence", "pong", "history", "error", "closed", "sent",
];

async fn world_with_two_chats() -> (World, Shared, SessionId) {
    let w = World::new().await;
    let (mine, foreign) = (SessionId::new(), SessionId::new());
    w.seed(
        mine,
        "Mine",
        vec![entry(json!({"role": "assistant", "text": "MINE"}))],
    );
    w.seed(
        foreign,
        "Foreign",
        vec![entry(
            json!({"role": "assistant", "text": "FOREIGN-HISTORY"}),
        )],
    );
    let s = w.share(mine, ChatShareMode::Observe, false, None).await;
    (w, s, foreign)
}

/// Assert every engine frame is an allowed type and nothing of `foreign` leaked.
fn check(g: &Guest, seed: u64) {
    for t in &g.seen {
        let v: Value = serde_json::from_str(t)
            .unwrap_or_else(|e| panic!("seed {seed}: non-JSON frame {t}: {e}"));
        let ty = v["t"].as_str().unwrap_or_default();
        assert!(
            ALLOWED_OUT.contains(&ty),
            "seed {seed}: unexpected frame {t}"
        );
        assert_ne!(ty, "sent", "seed {seed}: observe never acks a send: {t}");
        assert!(
            !t.contains("FOREIGN"),
            "seed {seed}: another session leaked: {t}"
        );
    }
}

#[tokio::test]
async fn allowlist_fuzz_arbitrary_json() {
    let (w, s, foreign) = world_with_two_chats().await;
    let turn = TurnId(uuid::Uuid::new_v4());
    for seed in 1..=60u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let grant = w.join(&s, "Fuzz", ip((seed % 200) as u8 + 1)).await;
        let (mut g, _) = w.guest(&grant, ip((seed % 200) as u8 + 1)).await;
        let mut refusals = 0;
        for _ in 0..12 {
            if g.closed.is_some() {
                break;
            }
            g.say(rng.frame(foreign)).await;
            w.engine
                .on_agent(event(json!({"type": "TextDelta", "session": foreign, "turn": turn, "text": "FOREIGN-LIVE"})))
                .await;
            g.drain(Duration::from_millis(20)).await;
            refusals = g
                .seen
                .iter()
                .filter(|t| t.contains("\"t\":\"error\""))
                .count();
            if refusals >= 3 {
                break;
            }
        }
        g.drain(Duration::from_millis(150)).await;
        check(&g, seed);
        if refusals >= 3 {
            assert_eq!(
                g.closed.map(|c| c.0),
                Some(4400),
                "seed {seed}: third refusal closes"
            );
            let after = g
                .seen
                .iter()
                .rposition(|t| t.contains("\"t\":\"error\""))
                .unwrap();
            assert_eq!(
                after + 1,
                g.seen.len(),
                "seed {seed}: nothing after the closing refusal"
            );
        }
        drop(g);
    }
    assert!(
        w.agent.sent.lock().is_empty(),
        "no fuzz frame reached the agent"
    );
}

#[tokio::test]
async fn allowlist_fuzz_binary_and_oversized() {
    let (w, s, _) = world_with_two_chats().await;
    // Binary after hello: 1003.
    let grant = w.join(&s, "Fuzz", ip(1)).await;
    let (mut g, _) = w.guest(&grant, ip(1)).await;
    g.raw(WsIn::Binary).await;
    assert_eq!(g.close_code().await, 1003);
    // Binary as the first frame: 1003.
    let mut g = Guest::connect(&w.engine, ip(2));
    g.raw(WsIn::Binary).await;
    assert_eq!(g.close_code().await, 1003);
    // Oversized frames are refused, never parsed; three close the socket.
    let grant = w.join(&s, "Fuzz", ip(3)).await;
    let (mut g, _) = w.guest(&grant, ip(3)).await;
    let big = format!(r#"{{"t":"name","name":"{}"}}"#, "A".repeat(MAX_IN));
    for _ in 0..3 {
        g.raw(WsIn::Text(big.clone())).await;
    }
    assert_eq!(g.close_code().await, 4400);
    let errs: Vec<&String> = g
        .seen
        .iter()
        .filter(|t| t.contains("\"t\":\"error\""))
        .collect();
    assert!(errs.iter().all(|t| t.contains("too_large")), "{errs:?}");
    // An oversized hello never opens a socket.
    let mut g = Guest::connect(&w.engine, ip(4));
    g.raw(WsIn::Text(format!(
        r#"{{"t":"hello","grant":"{grant}","after":"{}"}}"#,
        "x".repeat(MAX_IN)
    )))
    .await;
    assert_eq!(g.close_code().await, 4401);
    assert!(g.seen.iter().all(|t| !t.contains("welcome")));
}

#[tokio::test]
async fn allowlist_fuzz_before_hello() {
    let (w, s, foreign) = world_with_two_chats().await;
    let grant = w.join(&s, "Fuzz", ip(9)).await;
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let mut g = Guest::connect(&w.engine, ip(10));
        let mut f = rng.frame(foreign);
        // Near-misses of hello: wrong case, a foreign grant, extra fields, grant of the wrong type.
        if seed % 4 == 0 {
            f = match seed % 16 {
                0 => json!({"t": "HELLO", "grant": grant}),
                4 => json!({"t": "hello", "grant": chatshare::auth::new_token().0}),
                8 => json!({"t": "hello", "grant": grant, "session": foreign}),
                _ => json!({"t": "hello", "grant": [grant]}),
            };
        }
        g.say(f.clone()).await;
        let code = g.close_code().await;
        assert!(
            matches!(code, 4401 | 4001),
            "seed {seed}: {f} before hello closed with {code}"
        );
        assert!(
            g.seen
                .iter()
                .all(|t| !t.contains("welcome") && !t.contains("MINE") && !t.contains("FOREIGN")),
            "seed {seed}: {f} got {:?}",
            g.seen
        );
    }
    // Silence: no hello within HELLO_WITHIN closes with 4401.
    let mut g = Guest::connect(&w.engine, ip(11));
    let r = tokio::time::timeout(
        chatshare::socket::HELLO_WITHIN + Duration::from_secs(1),
        g.rx.recv(),
    )
    .await
    .expect("closed within HELLO_WITHIN");
    assert_eq!(r, Some(WsOut::Close(4401, "hello first")));
}
