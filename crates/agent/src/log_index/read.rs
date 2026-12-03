//! `log_read`: verbatim rows from sessions.sqlite (232 §6.3). Lane B.

use std::fmt::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use genai::chat::{Binary, BinarySource, ChatMessage, ChatRole, ContentPart};
use runtime::SessionId;
use rusqlite::{Connection, ToSql, types::Value};

/// Result of reading a verbatim `messages` range from `sessions.sqlite`.
pub struct ReadOut {
    /// Rendered transcript text for the included rows.
    pub text: String,
    /// Next unread `seq` when output hit the byte cap; `None` at end of range.
    pub next_seq: Option<i64>,
    /// Decoded binaries `(name, mime, bytes)` from the included rows.
    pub binaries: Vec<(String /*name*/, String /*mime*/, Vec<u8>)>,
}

fn role_label(role: &ChatRole) -> &'static str {
    match role {
        ChatRole::User => "user",
        ChatRole::Assistant => "assistant",
        ChatRole::Tool => "tool",
        ChatRole::System => "system",
    }
}

fn binary_name(b: &Binary) -> String {
    if let Some(name) = b
        .name
        .as_deref()
        .and_then(|n| Path::new(n).file_name())
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
    {
        return name.to_owned();
    }
    let ext = mime_guess::get_mime_extensions_str(&b.content_type)
        .and_then(|exts| exts.first().copied())
        .unwrap_or("bin");
    if b.is_pdf() {
        format!("document.{ext}")
    } else if b.content_type.starts_with("image/") {
        format!("image.{ext}")
    } else {
        format!("file.{ext}")
    }
}

fn render_binary(out: &mut String, b: &Binary, binaries: &mut Vec<(String, String, Vec<u8>)>) {
    let kind = if b.is_pdf() { "document" } else { "image" };
    let name = binary_name(b);
    match &b.source {
        BinarySource::Base64(data) => match BASE64.decode(data.as_bytes()) {
            Ok(bytes) => {
                let len = bytes.len();
                let _ = writeln!(out, "[{kind}: {name}, {len} bytes]");
                binaries.push((name, b.content_type.clone(), bytes));
            }
            Err(_) => {
                let _ = writeln!(out, "[{kind}: {name}, invalid base64]");
            }
        },
        BinarySource::Url(url) => {
            let _ = writeln!(out, "[{kind}: {name}, url: {url}]");
        }
    }
}

fn render_row(
    seq: i64,
    body: &str,
    at: Option<&str>,
    excluded: Option<&str>,
) -> (String, Vec<(String, String, Vec<u8>)>) {
    let mut out = String::new();
    let mut binaries = Vec::new();

    match serde_json::from_str::<ChatMessage>(body) {
        Ok(msg) => {
            let _ = write!(out, "--- seq {seq} [{}]", role_label(&msg.role));
            if let Some(ts) = at.filter(|s| !s.is_empty()) {
                let _ = write!(out, " ({ts})");
            }
            if excluded.is_some() {
                out.push_str(" [excluded]");
            }
            out.push_str(" ---\n");

            for part in msg.content.iter() {
                match part {
                    ContentPart::Text(t) => {
                        out.push_str(t);
                        if !t.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    ContentPart::ToolCall(c) => {
                        let args =
                            serde_json::to_string(&c.fn_arguments).unwrap_or_else(|_| "{}".into());
                        let _ =
                            writeln!(out, "[tool_call {} id={}] {}", c.fn_name, c.call_id, args);
                    }
                    ContentPart::ToolResponse(r) => {
                        let _ = writeln!(out, "[tool_result id={}]", r.call_id);
                        out.push_str(&r.content);
                        if !r.content.ends_with('\n') {
                            out.push('\n');
                        }
                        for img in &r.images {
                            render_binary(&mut out, img, &mut binaries);
                        }
                    }
                    ContentPart::ReasoningContent(r) => {
                        out.push_str("[thinking]\n");
                        out.push_str(r);
                        if !r.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    ContentPart::Binary(b) => {
                        render_binary(&mut out, b, &mut binaries);
                    }
                    ContentPart::ThoughtSignature(_) => {}
                    ContentPart::Custom(c) => {
                        let raw = serde_json::to_string(c).unwrap_or_default();
                        let _ = writeln!(out, "[custom] {raw}");
                    }
                }
            }
        }
        Err(_) => {
            let _ = write!(out, "--- seq {seq} [raw]");
            if let Some(ts) = at.filter(|s| !s.is_empty()) {
                let _ = write!(out, " ({ts})");
            }
            if excluded.is_some() {
                out.push_str(" [excluded]");
            }
            out.push_str(" ---\n");
            out.push_str(body);
            if !body.ends_with('\n') {
                out.push('\n');
            }
        }
    }

    (out, binaries)
}

fn messages_has_column(conn: &Connection, col: &str) -> bool {
    let Ok(mut stmt) = conn.prepare("PRAGMA table_info(messages)") else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    rows.flatten().any(|name| name == col)
}

/// Verbatim rows [from, to] of `session` from sessions.sqlite `messages`, rendered like the tail; capped at `cap` bytes.
pub fn read(
    sessions: &Connection,
    session: SessionId,
    from: i64,
    to: Option<i64>,
    cap: usize,
) -> anyhow::Result<ReadOut> {
    let has_at = messages_has_column(sessions, "at");
    let has_excluded = messages_has_column(sessions, "excluded");
    let at_col = if has_at { "at" } else { "NULL" };
    let exc_col = if has_excluded { "excluded" } else { "NULL" };

    let mut sql = format!(
        "SELECT seq, body, {at_col}, {exc_col} FROM messages WHERE session_id = ?1 AND seq >= ?2"
    );
    let mut params = vec![Value::Text(session.to_string()), Value::Integer(from)];
    if let Some(end) = to {
        sql.push_str(" AND seq <= ?3");
        params.push(Value::Integer(end));
    }
    sql.push_str(" ORDER BY seq ASC");

    let param_refs: Vec<&dyn ToSql> = params.iter().map(|v| v as &dyn ToSql).collect();
    let mut stmt = sessions.prepare(&sql)?;
    let mut rows = stmt.query(param_refs.as_slice())?;

    let mut text = String::new();
    let mut binaries = Vec::new();
    let mut next_seq = None;

    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(0)?;
        let body: String = row.get(1)?;
        let at: Option<String> = row.get(2)?;
        let excluded: Option<String> = row.get(3)?;

        let (chunk, row_bins) = render_row(seq, &body, at.as_deref(), excluded.as_deref());

        if text.is_empty() {
            if cap > 0 && chunk.len() > cap {
                let total_bytes = chunk.len();
                let note = format!(
                    "\n[… truncated at {cap} bytes; seq {seq} is {total_bytes} bytes total]"
                );
                if note.len() < cap {
                    let cut = chunk.floor_char_boundary(cap - note.len());
                    text.push_str(&chunk[..cut]);
                    text.push_str(&note);
                } else {
                    let cut = chunk.floor_char_boundary(cap);
                    text.push_str(&chunk[..cut]);
                }
                binaries.extend(row_bins);
                if let Some(peek) = rows.next()? {
                    next_seq = Some(peek.get(0)?);
                }
                break;
            }
            text.push_str(&chunk);
            binaries.extend(row_bins);
        } else if cap > 0 && text.len() + chunk.len() > cap {
            next_seq = Some(seq);
            break;
        } else {
            text.push_str(&chunk);
            binaries.extend(row_bins);
        }
    }

    if text.is_empty() {
        let end_label = to.map_or_else(|| "end".to_owned(), |t| t.to_string());
        text = format!("(no messages in seq {from}..={end_label})");
    }

    Ok(ReadOut {
        text,
        next_seq,
        binaries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use genai::chat::{MessageContent, ToolCall, ToolResponse};
    use serde_json::json;

    fn open_test_sessions() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY);
             CREATE TABLE messages (
               session_id TEXT NOT NULL,
               seq INTEGER NOT NULL,
               body TEXT NOT NULL,
               at TEXT NULL,
               excluded TEXT NULL,
               PRIMARY KEY (session_id, seq)
             );",
        )
        .unwrap();
        conn
    }

    fn insert_msg(
        conn: &Connection,
        session: SessionId,
        seq: i64,
        msg: &ChatMessage,
        at: Option<&str>,
        excluded: Option<&str>,
    ) {
        let body = serde_json::to_string(msg).unwrap();
        conn.execute(
            "INSERT INTO messages(session_id, seq, body, at, excluded) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![session.to_string(), seq, body, at, excluded],
        )
        .unwrap();
    }

    #[test]
    fn renders_roles_tools_binaries_and_pages_with_next_seq() {
        let conn = open_test_sessions();
        let s = SessionId::new();
        conn.execute("INSERT INTO sessions(id) VALUES (?1)", [s.to_string()])
            .unwrap();

        let png_bytes = b"\x89PNG\r\n\x1a\nfake";
        let png_b64 = BASE64.encode(png_bytes);

        insert_msg(
            &conn,
            s,
            0,
            &ChatMessage::user(MessageContent::from_parts(vec![
                ContentPart::Text("inspect this screenshot".into()),
                ContentPart::from_binary_base64(
                    "image/png",
                    png_b64.clone(),
                    Some("shot.png".into()),
                ),
            ])),
            Some("2026-12-03T08:00:00Z"),
            None,
        );
        insert_msg(
            &conn,
            s,
            1,
            &ChatMessage::assistant(MessageContent::from_parts(vec![
                ContentPart::Text("checking".into()),
                ContentPart::ToolCall(ToolCall {
                    call_id: "c1".into(),
                    fn_name: "read_file".into(),
                    fn_arguments: json!({"path": "src/main.rs"}),
                    thought_signatures: None,
                }),
            ])),
            Some("2026-12-03T08:00:05Z"),
            None,
        );
        insert_msg(
            &conn,
            s,
            2,
            &ChatMessage::from(vec![ToolResponse::new("c1", "fn main() {}")]),
            Some("2026-12-03T08:00:06Z"),
            Some("trimmed"),
        );

        // Read all with generous cap
        let out = read(&conn, s, 0, None, 16_384).unwrap();
        assert_eq!(out.next_seq, None);
        assert!(
            out.text
                .contains("--- seq 0 [user] (2026-12-03T08:00:00Z) ---")
        );
        assert!(out.text.contains("inspect this screenshot"));
        assert!(out.text.contains("[image: shot.png, 12 bytes]"));
        assert!(out.text.contains("[tool_call read_file id=c1]"));
        assert!(out.text.contains("[tool_result id=c1]"));
        assert!(out.text.contains("[excluded]"));
        assert_eq!(out.binaries.len(), 1);
        assert_eq!(out.binaries[0].0, "shot.png");
        assert_eq!(out.binaries[0].1, "image/png");
        assert_eq!(out.binaries[0].2, png_bytes);

        // Tight cap forces paging with next_seq
        let page1 = read(&conn, s, 0, None, 160).unwrap();
        assert!(page1.next_seq.is_some(), "expected paging: {}", page1.text);
        let next = page1.next_seq.unwrap();
        assert!(next > 0);
        let page2 = read(&conn, s, next, None, 16_384).unwrap();
        assert_eq!(page2.next_seq, None);
        assert!(page2.text.contains(&format!("--- seq {next}")));
    }

    #[test]
    fn oversized_single_row_is_truncated_and_still_sets_next_seq() {
        let conn = open_test_sessions();
        let s = SessionId::new();
        conn.execute("INSERT INTO sessions(id) VALUES (?1)", [s.to_string()])
            .unwrap();

        insert_msg(
            &conn,
            s,
            10,
            &ChatMessage::user("A".repeat(2_000)),
            None,
            None,
        );
        insert_msg(&conn, s, 11, &ChatMessage::user("after"), None, None);

        let out = read(&conn, s, 10, None, 300).unwrap();
        assert!(out.text.len() <= 300, "len={}", out.text.len());
        assert!(out.text.contains("truncated at 300 bytes"), "{}", out.text);
        assert_eq!(out.next_seq, Some(11));
    }
}
