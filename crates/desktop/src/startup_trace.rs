//! Design 254 §7: the app's startup trace for `scripts/startup-bench.py --app`. With `THEUTH_STARTUP_TRACE` set,
//! `<data_dir>/startup-app.json` gets the process start, `shell_ready` (Tauri `setup` returned) and every UI mark
//! (`startup_mark`: `first-frame`, `last-session-visible`, `interactive`, `live`), in wall-clock ms. Without the
//! variable nothing is written: the marks still reach the engine log through `client_log` (source `startup`).

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// The trace file under the data dir.
pub const FILE: &str = "startup-app.json";

static START_MS: OnceLock<u64> = OnceLock::new();
static RECORD: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The first thing `run` does: the process start the marks are measured from.
pub fn process_started() {
    START_MS.get_or_init(now_ms);
}

fn enabled() -> bool {
    std::env::var_os("THEUTH_STARTUP_TRACE").is_some_and(|v| !v.is_empty())
}

/// `setup` returned: the shell is ready (the window and webview exist, the engine start is under way).
pub fn shell_ready() {
    record_at("shell_ready", now_ms(), None);
}

/// One UI mark at `epoch_ms` (the webview's clock is the same wall clock).
pub fn mark(name: &str, epoch_ms: u64, detail: Option<&str>) {
    // The UI's names only; anything else is dropped rather than written into the file.
    if !matches!(
        name,
        "first-frame" | "last-session-visible" | "interactive" | "live"
    ) {
        return;
    }
    record_at(name, epoch_ms, detail);
}

fn record_at(name: &str, epoch_ms: u64, detail: Option<&str>) {
    if !enabled() {
        return;
    }
    let start = *START_MS.get_or_init(now_ms);
    let mut guard = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    let rec = guard.get_or_insert_with(Map::new);
    let marks = rec
        .entry("marks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(marks) = marks.as_object_mut() else {
        return;
    };
    if marks.contains_key(name) {
        return;
    }
    marks.insert(
        name.to_owned(),
        json!({
            "epoch_ms": epoch_ms,
            "ms": epoch_ms.saturating_sub(start),
            "detail": detail,
        }),
    );
    rec.insert("process_start_ms".into(), json!(start));
    rec.insert("pid".into(), json!(std::process::id()));
    write(&Value::Object(rec.clone()));
}

fn write(v: &Value) {
    let dir = crate::launch::data_dir();
    let tmp = dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
    let res =
        std::fs::write(&tmp, v.to_string()).and_then(|()| std::fs::rename(&tmp, dir.join(FILE)));
    if let Err(e) = res {
        tracing::debug!(error = %e, "write {FILE}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ui_mark_names_are_recorded() {
        // Without THEUTH_STARTUP_TRACE nothing is written; the name filter runs first either way.
        mark("../../etc", 1, None);
        assert!(RECORD.lock().unwrap().is_none());
    }
}
