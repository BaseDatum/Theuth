//! Human-readable tool summaries, edit diff builder, and injected tag parsers (voice note, spoken, meeting, broadcast).
//! Lane: `session-store`. React source: `crates/desktop/ui/src/lib/{describe,editDiff,injected}.ts`.

#![allow(dead_code, unused_variables)]

use crate::session::Entry;

pub fn describe_tool(name: &str, input: &serde_json::Value) -> String {
    todo!("session-store: concise one-line tool call summary")
}

pub fn entry_preview(entry: &Entry) -> String {
    todo!("session-store: short preview text for ruler ticks and search")
}
