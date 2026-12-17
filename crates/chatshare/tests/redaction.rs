//! T12 / §4 (design 251): the projection is the only path from session data to guest bytes.
//! These drive `chatshare::project` directly with a vault value the redactor knows.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use chatshare::project::{self, FileRef, GuestEvent, HIDDEN, Projector, Scrubber};
use common::*;
use runtime::{SessionId, TurnId};
use serde_json::json;

fn scrubber(strip: Vec<String>) -> Scrubber {
    install_vault();
    Scrubber {
        session: SessionId::new(),
        strip,
    }
}

fn none(_: &Path) -> Option<FileRef> {
    None
}

fn as_text<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap()
}

#[test]
fn secret_value_in_tool_output_not_in_guest_frames() {
    let sc = scrubber(Vec::new());
    let session = sc.session;
    let hist = entry(json!({"role": "tool", "call_id": "c1", "name": "shell",
        "args": {"cmd": format!("export K={SECRET}"), "nested": [{"v": SECRET}]},
        "result": [format!("ok {SECRET} ok"), false]}));
    let g = project::entry(&sc, 0, &hist, &mut none).expect("tool cards are projected");
    let t = as_text(&g);
    assert!(!t.contains(SECRET) && !t.contains(SECRET_NAME), "{t}");
    assert!(t.contains(HIDDEN), "{t}");

    let mut p = Projector::new(scrubber(Vec::new()));
    let turn = TurnId(uuid::Uuid::new_v4());
    let now = Instant::now();
    let mut out = Vec::new();
    for ev in [
        json!({"type": "ToolCallStarted", "session": session, "turn": turn, "call_id": "c2",
               "name": "http_get", "args": {"headers": {"Authorization": format!("Bearer {SECRET}")}}}),
        json!({"type": "ToolCallFinished", "session": session, "turn": turn, "call_id": "c2",
               "output": format!("{{\"token\":\"{SECRET}\"}}"), "is_error": false}),
        json!({"type": "Error", "session": session, "turn": turn, "message": format!("provider said {SECRET} at /Users/owner/.config")}),
    ] {
        out.extend(p.agent(&event(ev), now, &mut none).0);
    }
    let t = as_text(&out);
    assert!(!t.contains(SECRET), "{t}");
    assert!(
        !t.contains("/Users/owner"),
        "raw error text never reaches guests: {t}"
    );
    assert!(out.contains(&GuestEvent::Error {
        text: project::ERROR_TEXT.into()
    }));
}

#[test]
fn secret_show_card_redacted() {
    let sc = scrubber(Vec::new());
    let card = "[secret_show:0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b]";
    for name in [
        "secret_show",
        "secret_get",
        "vault_read",
        "secret_external_set",
    ] {
        let e = entry(json!({"role": "tool", "call_id": "c", "name": name,
            "args": {"name": SECRET_NAME}, "result": [card, false]}));
        let g = project::entry(&sc, 0, &e, &mut none).unwrap();
        assert_eq!(
            serde_json::to_value(&g).unwrap(),
            json!({"kind": "redacted", "call_id": "c", "label": "Secret shown to the owner"}),
            "{name}"
        );
    }
    // The card marker in any text, and the placeholder, never show (nor the secret's name).
    let e = entry(
        json!({"role": "assistant", "text": format!("see {card} for {{{{secret:{SECRET_NAME}}}}}")}),
    );
    let t = as_text(&project::entry(&sc, 0, &e, &mut none).unwrap());
    assert!(
        !t.contains("secret_show:") && !t.contains(SECRET_NAME) && !t.contains("{{secret"),
        "{t}"
    );
    // Live: a secret tool's card is redacted from its first event on.
    let mut p = Projector::new(scrubber(Vec::new()));
    let (session, turn) = (SessionId::new(), TurnId(uuid::Uuid::new_v4()));
    let mut out = Vec::new();
    for ev in [
        json!({"type": "ToolCallPending", "session": session, "turn": turn, "call_id": "s1", "name": "secret_show"}),
        json!({"type": "ToolCallStarted", "session": session, "turn": turn, "call_id": "s1", "name": "secret_show", "args": {"name": SECRET_NAME}}),
        json!({"type": "ToolCallFinished", "session": session, "turn": turn, "call_id": "s1", "output": card, "is_error": false}),
    ] {
        out.extend(p.agent(&event(ev), Instant::now(), &mut none).0);
    }
    assert_eq!(out.len(), 3);
    assert!(
        out.iter().all(|e| matches!(e, GuestEvent::Redacted { .. })),
        "{out:?}"
    );
}

/// A vault value split across two deltas must not leak whole, nor as a streamed prefix: the
/// projector redacts the accumulated text, so a frame flushed between the two halves must not
/// carry the first half either.
#[test]
fn split_secret_across_deltas_redacted() {
    let mut p = Projector::new(scrubber(Vec::new()));
    let (session, turn) = (SessionId::new(), TurnId(uuid::Uuid::new_v4()));
    let (a, b) = SECRET.split_at(SECRET.len() / 2);
    let t0 = Instant::now();
    let mut out = Vec::new();
    out.extend(p.agent(&event(json!({"type": "TextDelta", "session": session, "turn": turn, "text": format!("key: {a}")})), t0, &mut none).0);
    out.extend(p.tick(t0 + Duration::from_millis(150)));
    out.extend(p.agent(&event(json!({"type": "TextDelta", "session": session, "turn": turn, "text": format!("{b} done")})), t0 + Duration::from_millis(300), &mut none).0);
    out.extend(p.tick(t0 + Duration::from_millis(450)));
    let texts: Vec<&str> = out
        .iter()
        .filter_map(|e| match e {
            GuestEvent::AssistantText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts.last().copied(),
        Some(format!("key: {HIDDEN} done").as_str())
    );
    for t in &texts {
        assert!(!t.contains(SECRET), "whole secret streamed: {t}");
        assert!(
            !t.contains(a),
            "secret prefix streamed before the second delta: {t}"
        );
    }
}

#[test]
fn reasoning_never_projected() {
    let sc = scrubber(Vec::new());
    let e = entry(json!({"role": "reasoning", "text": "PRIVATE-THOUGHT"}));
    assert!(project::entry(&sc, 0, &e, &mut none).is_none());
    let e = entry(json!({"role": "compacted", "epoch": 1, "summary": "PRIVATE-DIGEST"}));
    let t = as_text(&project::entry(&sc, 0, &e, &mut none).unwrap());
    assert!(!t.contains("PRIVATE-DIGEST"), "{t}");
    let e = entry(json!({"role": "error", "text": "PRIVATE-ERROR /Users/owner"}));
    let t = as_text(&project::entry(&sc, 0, &e, &mut none).unwrap());
    assert!(!t.contains("PRIVATE"), "{t}");
    let mut p = Projector::new(scrubber(Vec::new()));
    let (session, turn) = (SessionId::new(), TurnId(uuid::Uuid::new_v4()));
    let mut out = Vec::new();
    for _ in 0..3 {
        out.extend(p.agent(&event(json!({"type": "ReasoningDelta", "session": session, "turn": turn, "text": "PRIVATE-THOUGHT"})), Instant::now(), &mut none).0);
    }
    assert_eq!(
        out,
        vec![GuestEvent::Status {
            status: "thinking".into()
        }],
        "deduplicated status only"
    );
}

#[test]
fn approval_args_never_sent() {
    let p = Projector::new(scrubber(Vec::new()));
    let id = uuid::Uuid::new_v4();
    let mut r = approval_requested(
        id,
        SessionId::new(),
        "shell",
        json!({"cmd": format!("PRIVATE {SECRET}")}),
    );
    r.human_only = true;
    let ev = serde_json::to_value(p.approval_requested(&r)).unwrap();
    assert_eq!(
        ev,
        json!({"kind": "approval_wait", "call_id": id.to_string(), "tool": "shell"})
    );
    let q = approval_requested(
        id,
        SessionId::new(),
        "ask_user",
        json!({"question": "PRIVATE"}),
    );
    assert_eq!(
        serde_json::to_value(p.approval_requested(&q)).unwrap()["tool"],
        "question"
    );
}

#[test]
fn token_and_grant_stripped() {
    let (token, _) = chatshare::auth::new_token();
    let grant = "Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cXV4Zm9vYmFyYmF6cQ";
    let sc = scrubber(vec![grant.to_owned(), token.clone()]);
    let out = sc.scrub(&format!("link https://chat.x/c/#{token} grant {grant}"));
    assert!(!out.contains(&token) && !out.contains(grant), "{out}");
}

/// §4 step 5: local paths in markdown never reach guests unless exposed (images only).
#[test]
fn local_paths_removed_unless_exposed() {
    let sc = scrubber(Vec::new());
    let mut deny = none;
    let out = sc.scrub_markdown(
        "![shot](/Users/owner/Desktop/private.png) and [notes](file:///Users/owner/notes.md) and [cfg](~/.ssh/config)",
        &mut deny,
    );
    assert!(
        !out.contains("/Users/owner") && !out.contains(".ssh"),
        "{out}"
    );
    let mut grant = |p: &Path| {
        (p == Path::new("/tmp/chart.png")).then(|| FileRef {
            handle: "H".repeat(22),
            name: "chart.png".into(),
            mime: "image/png".into(),
            bytes: 1,
        })
    };
    let out = sc.scrub_markdown("![c](/tmp/chart.png) [doc](/tmp/chart.png)", &mut grant);
    assert_eq!(out, format!("![c](/c/f/{}) doc", "H".repeat(22)));
}
