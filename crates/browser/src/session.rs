//! One obscura isolate per session on its own OS thread (23 §3.2).
//! `Page`/`BrowserState` are `!Send` (RefCell + V8), so the thread owns a
//! `current_thread` runtime and one `BrowserState`; commands arrive over a
//! channel and the loop mirrors `obscura_mcp::run`: between commands it pumps
//! `advance_active_page_tasks` so timers and fetches keep running. Dropping
//! every [`Handle`] closes the channel, the loop ends and the isolate dies
//! with the thread; [`Handle::exited`] observes that (51 §4.5 close barrier).
//!
//! The isolate *is* the profile: `BrowserState` holds the cookie jar and
//! storage in memory and obscura writes nothing to disk, so a private root's
//! browser state never touches the data dir and is gone once the thread ends.

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::BrowserConfig;

/// Maximum time `browser_upload`'s in-page evaluation may take (decoding up to 100 MB base64).
const UPLOAD_TIMEOUT_MS: u64 = 30_000;

/// Build the IIFE evaluated in the headless obscura page to populate an `<input type="file">` via
/// obscura's `globalThis.__obscura_setInputFiles` helper (the same helper obscura's CDP
/// `DOM.setFileInputFiles` invokes, which creates real `File` objects, assigns `FileList`, and
/// dispatches trusted `input` and `change` events with `bubbles: true`).
///
/// Pure function so it can be unit-tested without starting a V8 isolate.
#[must_use]
pub fn headless_upload_js(ref_: Option<&str>, selector: Option<&str>, files: &Value) -> String {
    let ref_json = serde_json::to_string(&ref_).unwrap_or_else(|_| "null".to_owned());
    let sel_json = serde_json::to_string(&selector).unwrap_or_else(|_| "null".to_owned());
    let files_json = serde_json::to_string(files).unwrap_or_else(|_| "[]".to_owned());
    format!(
        r#"(() => {{
  const refVal = {ref_json};
  const selVal = {sel_json};
  let el = null;
  if (refVal) {{
    el = document.querySelector('[data-obscura-ref=' + JSON.stringify(refVal) + ']');
    if (!el) return JSON.stringify({{ error: 'unknown or stale ref ' + refVal + ': re-run browser_elements' }});
  }} else if (selVal) {{
    try {{
      el = document.querySelector(selVal);
    }} catch (_) {{
      return JSON.stringify({{ error: 'invalid CSS selector ' + JSON.stringify(selVal) }});
    }}
    if (!el) return JSON.stringify({{ error: 'no element matches ' + JSON.stringify(selVal) }});
  }} else {{
    return JSON.stringify({{ error: 'pass `ref` or `selector`' }});
  }}
  if (el.tagName !== 'INPUT' || (el.getAttribute('type') || '').toLowerCase() !== 'file') {{
    return JSON.stringify({{ error: 'element is not an <input type="file">' }});
  }}
  if (el.disabled) {{
    return JSON.stringify({{ error: 'file input is disabled' }});
  }}
  const specs = {files_json};
  if (!Array.isArray(specs) || specs.length === 0) {{
    return JSON.stringify({{ error: 'pass at least one file to upload' }});
  }}
  if (specs.length > 1 && !el.hasAttribute('multiple')) {{
    return JSON.stringify({{ error: 'file input does not accept multiple files (got ' + specs.length + ')' }});
  }}
  if (typeof globalThis.__obscura_setInputFiles !== 'function') {{
    return JSON.stringify({{ error: 'file input helper unavailable in headless browser' }});
  }}
  if (globalThis.__obscura_setInputFiles(el, specs) !== true) {{
    return JSON.stringify({{ error: 'failed to set files on <input type="file">' }});
  }}
  const label = el.getAttribute('aria-label') || el.getAttribute('name') || el.id || '';
  const target = label ? 'input "' + label + '"' : 'input[type=file]';
  const assigned = Array.from(el.files || []).map((f) => ({{ name: f.name, size: f.size }}));
  return JSON.stringify({{ uploaded: target, files: assigned }});
}})()"#
    )
}

/// Execute `browser_upload` on the headless obscura isolate by running [`headless_upload_js`]
/// through `browser_evaluate` and shaping the result as an MCP `{ content, isError }` object.
async fn call_upload(state: &mut obscura_mcp::BrowserState, args: &Value) -> Result<Value, String> {
    let ref_ = args.get("ref").and_then(Value::as_str);
    let selector = args.get("selector").and_then(Value::as_str);
    let files = args.get("files").unwrap_or(&Value::Null);
    let js = headless_upload_js(ref_, selector, files);
    let eval = obscura_mcp::call_tool(
        state,
        "browser_evaluate",
        &json!({ "expression": js, "timeoutMs": UPLOAD_TIMEOUT_MS }),
    )
    .await?;
    let (raw, is_error) = crate::tools::text_of(&eval);
    if is_error {
        return Ok(eval);
    }
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return Ok(json!({
                "content": [{ "type": "text", "text": format!("upload reply was not JSON: {e}: {raw}") }],
                "isError": true,
            }));
        }
    };
    if let Some(err) = parsed.get("error").and_then(Value::as_str) {
        return Ok(json!({
            "content": [{ "type": "text", "text": err }],
            "isError": true,
        }));
    }
    let target = parsed.get("uploaded").and_then(Value::as_str);
    let assigned: Vec<(String, u64)> = parsed["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some((
                        f.get("name")?.as_str()?.to_owned(),
                        f.get("size")?.as_u64()?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let text = crate::tools::format_uploaded(target, &assigned);
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    }))
}

/// Error text when the browser thread is gone (panic inside the isolate, or
/// the thread failed to start).
pub const THREAD_EXITED: &str = "browser thread exited";

/// Command to the browser thread.
enum Cmd {
    /// One `obscura_mcp::call_tool`; the reply is its `result` object.
    Call {
        name: String,
        args: Value,
        reply: oneshot::Sender<Result<Value, String>>,
    },
}

/// Clonable sender to one session's browser thread.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Cmd>,
    /// Cancelled when the thread ends (or never started).
    exited: CancellationToken,
}

impl Handle {
    /// Run one obscura-mcp tool on this session's isolate. `Ok` is the MCP
    /// `result` object (`{ content, isError }`, 23 §3.3); `Err` is
    /// [`THREAD_EXITED`] when the thread is gone.
    pub async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Call {
                name: name.to_owned(),
                args,
                reply,
            })
            .await
            .map_err(|_| THREAD_EXITED.to_owned())?;
        rx.await.map_err(|_| THREAD_EXITED.to_owned())?
    }

    /// `true` once the browser thread has ended (its receiver dropped).
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Resolves once the browser thread has ended. Every [`Handle`] must be
    /// dropped first (the future holds none), or the loop never sees its
    /// channel close.
    pub fn exited(&self) -> WaitForCancellationFutureOwned {
        self.exited.clone().cancelled_owned()
    }
}

/// Start a browser thread for one session and return its handle. A thread
/// that fails to start (or panics later) is observed through the closed
/// channel: [`Handle::call`] returns [`THREAD_EXITED`] and the actor
/// spawns a fresh one on the next call (23 §4 errors).
pub fn spawn(cfg: &BrowserConfig) -> Handle {
    let (tx, rx) = mpsc::channel(16);
    let exited = CancellationToken::new();
    // Cancels on any exit path — normal end, panic unwinding, or the closure
    // being dropped because the thread never started.
    let guard = exited.clone().drop_guard();
    let proxy = cfg.proxy.clone();
    let user_agent = cfg.user_agent.clone();
    let stealth = cfg.stealth;
    // obscura_render::dom::build recurses per DOM nesting level with large
    // frames; a 12-deep page overflowed the 2 MiB default (release build).
    // Virtual reservation only, so size for the deepest page we expect.
    let spawned = std::thread::Builder::new()
        .name("browser".to_owned())
        .stack_size(64 << 20)
        .spawn(move || {
            let _exit = guard;
            run(rx, proxy, user_agent, stealth);
        });
    if let Err(e) = spawned {
        tracing::error!("cannot start browser thread: {e}");
    }
    Handle { tx, exited }
}

/// Thread body: `current_thread` runtime, one `BrowserState`, the pump loop.
/// A panic anywhere in here unwinds through `block_on`, drops `rx` and ends
/// the thread; nothing joins it, so the panic never propagates (the process
/// panic hook logs it).
fn run(
    mut rx: mpsc::Receiver<Cmd>,
    proxy: Option<String>,
    user_agent: Option<String>,
    stealth: bool,
) {
    // 254 P6: the warm obscura isolate (and V8's first) is built on the main thread beside the plugin starts;
    // no page isolate may be built before it.
    js_runtime::wait_platform();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("cannot build browser runtime: {e}");
            return;
        }
    };
    rt.block_on(async move {
        let mut state = obscura_mcp::BrowserState::new(proxy, user_agent, stealth);
        // Armed while the active page has pending JS work (timers, fetches):
        // then the loop races the next command against one pump turn.
        let mut pump_armed = false;
        loop {
            let cmd = if pump_armed {
                tokio::select! {
                    biased;
                    cmd = rx.recv() => cmd,
                    pumped = state.advance_active_page_tasks() => {
                        pump_armed = match pumped {
                            Ok(reached_idle) => !reached_idle,
                            Err(e) => {
                                tracing::warn!("browser page task failed: {e}");
                                false
                            }
                        };
                        continue;
                    }
                }
            } else {
                rx.recv().await
            };
            let Some(Cmd::Call { name, args, reply }) = cmd else {
                break;
            };
            let out = if name == "browser_upload" {
                call_upload(&mut state, &args).await
            } else {
                obscura_mcp::call_tool(&mut state, &name, &args).await
            };
            pump_armed = state.has_active_page_runtime();
            // The caller may have given up (timeout); nothing to do about it.
            let _ = reply.send(out);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_upload_js_targets_ref_or_selector_and_carries_specs() {
        let files = json!([{ "name": "shot.png", "type": "image/png", "b64": "iVBORw==" }]);
        let js = headless_upload_js(Some("e1-3"), None, &files);
        assert!(js.contains("globalThis.__obscura_setInputFiles(el, specs)"));
        assert!(js.contains("\"e1-3\""));
        assert!(js.contains("\"shot.png\""));
        assert!(js.contains("\"image/png\""));
        assert!(js.contains("data-obscura-ref"));

        let by_sel = headless_upload_js(None, Some("#f"), &files);
        assert!(by_sel.contains("\"#f\""));
        assert!(by_sel.contains("const refVal = null;"));
    }
}
