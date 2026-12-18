//! `t hook --session <id> --harness <h> --event <E>`: lifecycle hook ingest CLI
//! called by per-harness ACP plugins (Claude Code, Codex, omp, Antigravity).
//!
//! Reads the harness's hook JSON payload on stdin (capped at 256 KiB), forwards
//! it to the running engine's `harness_hook` RPC with a 1.5 s overall timeout,
//! and ALWAYS exits 0 so hooks never block or fail a harness. Prints nothing to
//! stdout except for Claude Code `SessionStart`, which emits `additionalContext`.

use std::io::{IsTerminal as _, Read as _};
use std::path::Path;
use std::time::{Duration, Instant};

use jsonrpsee::core::client::ClientT;
use jsonrpsee::rpc_params;
use serde_json::{Value, json};

/// Maximum stdin payload read (256 KiB).
pub const MAX_STDIN_BYTES: usize = 256 * 1024;
/// Overall budget for stdin read + engine RPC (strictly under the 2 s contract).
pub const HOOK_TIMEOUT: Duration = Duration::from_millis(1500);

/// Parse raw stdin bytes (already capped at [`MAX_STDIN_BYTES`]) into a JSON value.
/// Empty input becomes `{}`; invalid JSON is wrapped so the heartbeat still lands.
#[must_use]
pub fn parse_payload(bytes: &[u8]) -> Value {
    let trimmed = std::str::from_utf8(bytes).map(str::trim);
    match trimmed {
        Ok("") => Value::Object(Default::default()),
        Ok(s) => serde_json::from_str(s).unwrap_or_else(|_| {
            json!({
                "_raw": s.chars().take(1024).collect::<String>(),
                "_truncated": bytes.len() >= MAX_STDIN_BYTES,
            })
        }),
        Err(_) => json!({ "_binary": true, "_bytes": bytes.len() }),
    }
}

/// Read at most [`MAX_STDIN_BYTES`] from `reader`.
pub fn read_capped<R: std::io::Read>(reader: R) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = reader.take(MAX_STDIN_BYTES as u64).read_to_end(&mut buf);
    buf
}

/// Build the optional stdout JSON string expected by the harness.
/// Only Claude Code `SessionStart` emits `hookSpecificOutput.additionalContext`;
/// all other `(harness, event)` pairs emit nothing.
#[must_use]
pub fn stdout_response(
    session: &str,
    harness: &str,
    event: &str,
    parent: Option<&str>,
) -> Option<String> {
    let is_claude =
        harness.eq_ignore_ascii_case("claude") || harness.eq_ignore_ascii_case("claude-code");
    if !is_claude || event != "SessionStart" || session.trim().is_empty() {
        return None;
    }
    let role = match parent.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("child of {p}"),
        None => "top-level".to_owned(),
    };
    let context = format!(
        "This is theuth session {session} ({role}); use the `theuth` MCP tools; send_message reaches the parent or peers."
    );
    let body = json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": context,
        }
    });
    serde_json::to_string(&body).ok()
}

/// Run `t hook`: never returns an error so the binary always exits 0.
pub async fn run(data_dir: &Path, session: Option<String>, harness: String, event: String) {
    let session = session
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("THEUTH_SESSION_ID")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let Some(session) = session else {
        return;
    };
    let parent = std::env::var("THEUTH_PARENT").ok();

    let deadline = Instant::now() + HOOK_TIMEOUT;
    let bytes = read_stdin_bounded(Duration::from_millis(400)).await;
    let payload = parse_payload(&bytes);

    let remaining = deadline.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        let _ = tokio::time::timeout(
            remaining,
            send_to_engine(data_dir, &session, &harness, &event, payload, remaining),
        )
        .await;
    }

    if let Some(line) = stdout_response(&session, &harness, &event, parent.as_deref()) {
        println!("{line}");
    }
}

/// Read stdin up to [`MAX_STDIN_BYTES`] within `budget` without using Tokio's
/// blocking pool, so an unclosed pipe never stalls runtime shutdown past the
/// 2 s exit-0 contract.
async fn read_stdin_bounded(budget: Duration) -> Vec<u8> {
    if std::io::stdin().is_terminal() {
        return Vec::new();
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_capped(std::io::stdin().lock()));
    });
    tokio::time::timeout(budget, rx)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

async fn send_to_engine(
    data_dir: &Path,
    session: &str,
    harness: &str,
    event: &str,
    payload: Value,
    timeout: Duration,
) -> anyhow::Result<()> {
    let Some(listen) = rpc::engine::discover(data_dir).and_then(|r| r.record.listen) else {
        return Ok(());
    };
    let url = format!("{listen}/?client=harness-hook");
    let client = crate::link_cli::connect_with_timeout(data_dir, &url, timeout).await?;
    let _: Value = client
        .request(
            "harness_hook",
            rpc_params![session, harness, event, payload],
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_capped_limits_to_256_kib() {
        let big = vec![b'a'; MAX_STDIN_BYTES + 4096];
        let got = read_capped(std::io::Cursor::new(big));
        assert_eq!(got.len(), MAX_STDIN_BYTES);
    }

    #[test]
    fn parse_payload_handles_empty_valid_and_invalid_json() {
        assert_eq!(parse_payload(b""), json!({}));
        assert_eq!(parse_payload(b"   \n"), json!({}));
        assert_eq!(
            parse_payload(br#"{"tool_name":"Bash"}"#),
            json!({"tool_name": "Bash"})
        );
        let bad = parse_payload(b"{not json");
        assert_eq!(bad["_raw"], "{not json");
    }

    #[test]
    fn claude_session_start_emits_additional_context_and_others_are_silent() {
        let child = stdout_response("sess-1", "claude", "SessionStart", Some("parent-9")).unwrap();
        let v: Value = serde_json::from_str(&child).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let ctx = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("sess-1"), "{ctx}");
        assert!(ctx.contains("child of parent-9"), "{ctx}");
        assert!(ctx.contains("theuth"), "{ctx}");
        assert!(ctx.contains("send_message"), "{ctx}");

        let top = stdout_response("sess-2", "claude", "SessionStart", Some("")).unwrap();
        let v: Value = serde_json::from_str(&top).unwrap();
        let ctx = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("sess-2"), "{ctx}");
        assert!(ctx.contains("top-level"), "{ctx}");

        assert!(stdout_response("sess-1", "claude", "PreToolUse", None).is_none());
        assert!(stdout_response("sess-1", "codex", "SessionStart", None).is_none());
        assert!(stdout_response("sess-1", "antigravity", "SessionStart", None).is_none());
        assert!(stdout_response("sess-1", "omp", "Stop", None).is_none());
    }

    #[test]
    fn cli_parses_hook_subcommand_contract() {
        use clap::Parser as _;
        let cli = crate::Cli::try_parse_from([
            "t",
            "--data-dir",
            "/tmp/theuth-data",
            "hook",
            "--session",
            "00000000-0000-0000-0000-000000000001",
            "--harness",
            "claude",
            "--event",
            "SessionStart",
        ])
        .expect("parse t hook");
        assert_eq!(cli.data_dir.as_deref(), Some(Path::new("/tmp/theuth-data")));
        match cli.cmd {
            Some(crate::Cmd::Hook {
                session,
                harness,
                event,
            }) => {
                assert_eq!(
                    session.as_deref(),
                    Some("00000000-0000-0000-0000-000000000001")
                );
                assert_eq!(harness, "claude");
                assert_eq!(event, "SessionStart");
            }
            other => panic!("expected Cmd::Hook, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn run_without_engine_completes_quickly_without_error() {
        let tmp = tempfile::tempdir().unwrap();
        let start = Instant::now();
        run(
            tmp.path(),
            Some("00000000-0000-0000-0000-000000000001".to_owned()),
            "codex".to_owned(),
            "PreToolUse".to_owned(),
        )
        .await;
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "hook run took {:?}",
            start.elapsed()
        );
    }
}
