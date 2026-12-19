//! Headless end-to-end live RPC check (`--live-check`).
//!
//! Connects to the local theuth daemon (`~/.theuth/engine.json` + `~/.theuth/token`,
//! `ws://<listen>/?token=<token>&client=rune`) without opening a Rune window and verifies:
//! 1. `list_sessions []` -> prints session count
//! 2. `new_session []` -> creates a scratch session
//! 3. `set_event_focus [[session]]` then `subscribe_events [session, true]`
//! 4. `steer [session, "Reply with exactly: ok. Do not call any tool.", null, [], null]`
//! 5. Reads notifications until `TurnFinished`, counting text/reasoning deltas and tool calls
//! 6. `load_session [session, null, null, null]` -> requires stored history rows

use std::time::{Duration, Instant};

use serde_json::Value;

use crate::rpc::BlockingRpc;
use crate::wire::methods;

const PROMPT: &str = "Reply with exactly: ok. Do not call any tool.";
const TURN_TIMEOUT: Duration = Duration::from_secs(90);

/// Run the headless live check against the local theuth daemon.
/// Returns `0` on success, non-zero on any failure.
pub fn run() -> i32 {
    match run_inner() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("[live-check] FAILED: {err}");
            1
        }
    }
}

fn run_inner() -> Result<(), String> {
    let mut rpc = BlockingRpc::connect_local(Some("rune".to_owned()))
        .map_err(|e| format!("connect failed: {e}"))?;

    // 1) list_sessions []
    let sessions = rpc
        .call::<methods::ListSessions>(())
        .map_err(|e| format!("list_sessions failed: {e}"))?;
    let session_count = sessions.len();
    println!("[live-check] 1) list_sessions: {session_count} sessions");

    // 2) new_session []
    let session = rpc
        .call::<methods::NewSession>(())
        .map_err(|e| format!("new_session failed: {e}"))?;
    let session_str = serde_json::to_value(&session)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .ok_or_else(|| "new_session did not serialize as a session id string".to_owned())?;
    println!("[live-check] 2) new_session: {session_str}");

    // 3) set_event_focus [[session]] then subscribe_events [session, true]
    rpc.call::<methods::SetEventFocus>((vec![session.clone()],))
        .map_err(|e| format!("set_event_focus failed: {e}"))?;
    let sub_id = rpc
        .subscribe::<methods::SubscribeEvents>((Some(session.clone()), Some(true)))
        .map_err(|e| format!("subscribe_events failed: {e}"))?;
    println!("[live-check] 3) set_event_focus + subscribe_events: sub_id={sub_id}");

    // 4) steer [session, PROMPT, null, [], null]
    let _input_id = rpc
        .call::<methods::Steer>((session.clone(), PROMPT.to_owned(), None, Vec::new(), None))
        .map_err(|e| format!("steer failed: {e}"))?;
    println!("[live-check] 4) steer accepted");

    // 5) read notifications until TurnFinished
    let deadline = Instant::now() + TURN_TIMEOUT;
    let mut text_deltas: usize = 0;
    let mut reasoning_deltas: usize = 0;
    let mut tool_calls: usize = 0;
    let mut typed_events: usize = 0;
    let mut reply_text = String::new();
    let mut stop_reason = String::new();
    let mut last_error: Option<String> = None;
    let mut finished = false;

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let notif = rpc
            .next_notification(remaining.min(Duration::from_secs(2)))
            .map_err(|e| format!("reading notifications failed: {e}"))?;
        let Some((method, notif_sub_id, payload)) = notif else {
            continue;
        };
        if method != "subscribe_events" || notif_sub_id != sub_id {
            continue;
        }
        if serde_json::from_value::<crate::wire::Event>(payload.clone()).is_ok() {
            typed_events += 1;
        }

        let event_session = payload.get("session").and_then(Value::as_str);
        if let Some(es) = event_session
            && es != session_str
        {
            continue;
        }

        match payload.get("type").and_then(Value::as_str) {
            Some("TextDelta") => {
                text_deltas += 1;
                if let Some(chunk) = payload.get("text").and_then(Value::as_str) {
                    reply_text.push_str(chunk);
                }
            }
            Some("ReasoningDelta") => {
                reasoning_deltas += 1;
            }
            Some("ToolCallStarted") => {
                tool_calls += 1;
            }
            Some("Error") => {
                if let Some(msg) = payload.get("message").and_then(Value::as_str) {
                    last_error = Some(msg.to_owned());
                }
            }
            Some("TurnFinished") => {
                stop_reason = payload
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                finished = true;
                break;
            }
            _ => {}
        }
    }

    if !finished {
        rpc.close();
        return Err(format!(
            "timed out after {}s waiting for TurnFinished (text_deltas={text_deltas}, reasoning_deltas={reasoning_deltas}, tool_calls={tool_calls}, last_error={last_error:?})",
            TURN_TIMEOUT.as_secs()
        ));
    }
    println!(
        "[live-check] 5) TurnFinished: stop_reason={stop_reason}, text_deltas={text_deltas}, reasoning_deltas={reasoning_deltas}, tool_calls={tool_calls}, typed_events={typed_events}, reply={:?}",
        reply_text.trim()
    );

    // 6) load_session [session, null, null, null]
    let loaded = rpc
        .call::<methods::LoadSession>((session.clone(), None, None, None))
        .map_err(|e| format!("load_session failed: {e}"))?;
    let stored_rows = loaded.history.len();
    rpc.close();

    if stored_rows == 0 {
        return Err("load_session returned 0 stored history rows".into());
    }
    if let Some(err_msg) = last_error
        && stop_reason == "error"
    {
        return Err(format!("turn ended with error: {err_msg}"));
    }

    println!(
        "[live-check] 6) load_session: {stored_rows} stored rows (model={})",
        loaded.model
    );
    println!(
        "[live-check] OK: sessions={session_count}, session={session_str}, text_deltas={text_deltas}, reasoning_deltas={reasoning_deltas}, tool_calls={tool_calls}, stop_reason={stop_reason}, stored_rows={stored_rows}, reply={:?}",
        reply_text.trim()
    );
    Ok(())
}
