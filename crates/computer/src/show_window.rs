//! The `show_window` agent tool and [`ComputerWindowEvent::WindowViewOpened`] wire event
//! (design 240 §3.1, §4.1).
//!
//! Resolves a native desktop window (by canonical `window_id`, or unambiguously by `app`/`title`,
//! locally or on a paired mesh `engine`), refuses `theuth`'s own windows, publishes
//! `ComputerWindowEvent::WindowViewOpened` on the bus, and returns the structured receipt line
//! parsed by `WindowViewCard.tsx`.

use std::sync::Arc;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use wire::RuntimeWire as _;
use winstream::{WindowId, WindowInfo, WindowSummary, split_engine_prefix};

use crate::tools::Ctx;
use crate::window_hub::{EngineTarget, SELF_WINDOW_REFUSED};

/// Characters encoded in `tile window:<id>?...` query parameter values (RFC 3986 unreserved kept).
const QUERY_VALUE_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'!')
    .add(b'"')
    .add(b'#')
    .add(b'$')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

const NO_APP_NOTE: &str = "note: no app is connected; the card in the chat opens it later";

fn default_true() -> bool {
    true
}

/// Arguments for the `show_window` agent tool (240 §3.1).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ShowWindowArgs {
    /// Window identifier (`"w-<CGWindowID>"`, `"hwnd-<hex>"`, `"x11-<xid>"`, `"wl-<id>"`, or `"wl-pick"`,
    /// optionally prefixed with `"<engine>:"`) from `computer_windows` / `window_list`.
    /// Optional if `app` or `title` unambiguously identifies one non-self window.
    #[serde(default)]
    pub window_id: Option<String>,
    /// Target mesh engine id or friendly name (overrides prefix in `window_id`; omitted = local engine).
    #[serde(default)]
    pub engine: Option<String>,
    /// Optional application name filter when resolving without `window_id` (case-insensitive substring).
    #[serde(default)]
    pub app: Option<String>,
    /// Optional window title filter or custom pane title override.
    #[serde(default)]
    pub title: Option<String>,
    /// Allow interactive input in the pane (default `true`).
    #[serde(default = "default_true")]
    pub interactive: bool,
}

/// Wire event family emitted by `show_window` (240 §3.1).
///
/// Topic: `"computer.window-view-opened"` (wire versioned `"computer.window-view-opened@1"`).
/// Exposure: `wire::Exposure::Public` (all field names intentionally avoid sensitive words).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum ComputerWindowEvent {
    /// A `show_window` call opened a live native window pane beside the chat.
    WindowViewOpened {
        /// Calling session (the chat receiving the tile).
        session: SessionId,
        /// Tool call id joining the transcript card.
        call_id: String,
        /// Canonical window identifier (`"w-42"`, `"hwnd-1a04f2"`, `"x11-2400007"`, `"wl-12"`, or `"wl-pick"`).
        window_id: String,
        /// Pane and card title.
        title: String,
        /// Application display name.
        app: String,
        /// Target mesh engine id or friendly name when hosted on a peer engine.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        engine: Option<String>,
        /// Whether interactive input is permitted in the pane.
        interactive: bool,
    },
}

impl wire::WireEvent for ComputerWindowEvent {
    const TOPIC: &'static str = "computer.window-view-opened";
    const VERSION: u32 = 1;
    const EXPOSURE: wire::Exposure = wire::Exposure::Public;
}

/// Wire event family emitted on the host node whenever whole-desktop viewing starts or stops.
///
/// Topic: `"computer.desktop-viewing"` (wire versioned `"computer.desktop-viewing@1"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(tag = "type")]
pub enum DesktopViewingEvent {
    /// Active desktop viewer count or streamed displays changed on this host node.
    DesktopViewingChanged {
        /// Number of live whole-desktop viewer streams currently active on this node.
        active_viewers: u32,
        /// Sorted canonical display IDs currently being viewed (e.g. `["display-1"]`).
        displays: Vec<String>,
    },
}

impl wire::WireEvent for DesktopViewingEvent {
    const TOPIC: &'static str = "computer.desktop-viewing";
    const VERSION: u32 = 1;
    const EXPOSURE: wire::Exposure = wire::Exposure::Public;
}

/// Parsed target extracted from [`ShowWindowArgs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTarget {
    /// Target mesh engine (`None` = local engine).
    pub engine: Option<String>,
    /// Parsed canonical [`WindowId`], when `window_id` was provided.
    pub window_id: Option<WindowId>,
}

/// Resolved window metadata ready to publish and format as a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWindow {
    /// Canonical window ID string (`"w-42"`, `"hwnd-1a04f2"`, `"x11-2400007"`, `"wl-12"`, `"wl-pick"`).
    pub window_id: String,
    /// Single-line sanitized title.
    pub title: String,
    /// Owning application name (may be empty for `"wl-pick"`).
    pub app: String,
    /// Target mesh engine id or friendly name, when remote.
    pub engine: Option<String>,
}

/// Collapse whitespace and strip control characters so the receipt line stays strictly single-line.
#[must_use]
pub fn clean_title(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parse `window_id` (with optional `"<engine>:"` prefix) and `engine` override from [`ShowWindowArgs`].
pub fn parse_target(args: &ShowWindowArgs) -> Result<ParsedTarget, String> {
    let explicit_engine = args
        .engine
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"))
        .map(str::to_owned);

    let Some(raw_wid) = args
        .window_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(ParsedTarget {
            engine: explicit_engine,
            window_id: None,
        });
    };

    let (prefix_engine, bare_wid) = split_engine_prefix(raw_wid);
    let prefix_engine = prefix_engine
        .map(str::trim)
        .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"))
        .map(str::to_owned);

    let parsed: WindowId = bare_wid
        .parse()
        .map_err(|e: winstream::WindowIdError| format!("show_window: {e}"))?;

    Ok(ParsedTarget {
        engine: explicit_engine.or(prefix_engine),
        window_id: Some(parsed),
    })
}

/// Resolve a candidate window from a `(WindowInfo, is_self)` list (local host path).
pub fn resolve_from_local_list(
    parsed: &ParsedTarget,
    args: &ShowWindowArgs,
    windows: &[(WindowInfo, bool)],
) -> Result<ResolvedWindow, String> {
    let title_override = args
        .title
        .as_deref()
        .map(clean_title)
        .filter(|s| !s.is_empty());
    let app_filter = args
        .app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(wid) = &parsed.window_id {
        if wid.is_wayland_pick() {
            return Ok(ResolvedWindow {
                window_id: wid.to_string(),
                title: title_override.unwrap_or_else(|| "Pick a window".to_owned()),
                app: app_filter.map(str::to_owned).unwrap_or_default(),
                engine: parsed.engine.clone(),
            });
        }
        if let Some((info, is_self)) = windows.iter().find(|(w, _)| &w.window_id == wid) {
            if *is_self {
                return Err(SELF_WINDOW_REFUSED.to_owned());
            }
            let title = title_override
                .or_else(|| {
                    let t = clean_title(&info.title);
                    (!t.is_empty()).then_some(t)
                })
                .or_else(|| {
                    let a = clean_title(&info.app);
                    (!a.is_empty()).then_some(a)
                })
                .unwrap_or_else(|| wid.to_string());
            return Ok(ResolvedWindow {
                window_id: wid.to_string(),
                title,
                app: clean_title(&info.app),
                engine: parsed.engine.clone(),
            });
        }
        return Err(format!(
            "show_window: window `{wid}` not found; call `computer_windows` to list open windows"
        ));
    }

    let title_filter = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if app_filter.is_none() && title_filter.is_none() {
        return Err("show_window: provide `window_id`, `app`, or `title`".to_owned());
    }

    let matches_filter = |w: &WindowInfo| {
        let app_ok = app_filter.is_none_or(|f| {
            let needle = f.to_ascii_lowercase();
            w.app.to_ascii_lowercase().contains(&needle)
                || w.app_id
                    .as_deref()
                    .is_some_and(|id| id.to_ascii_lowercase().contains(&needle))
        });
        let title_ok = title_filter.is_none_or(|f| {
            let needle = f.to_ascii_lowercase();
            w.title.to_ascii_lowercase().contains(&needle)
        });
        app_ok && title_ok
    };

    let matched_all: Vec<&(WindowInfo, bool)> = windows
        .iter()
        .filter(|(w, _)| matches_filter(w))
        .collect();
    if matched_all.is_empty() {
        return Err(
            "show_window: no matching window found; call `computer_windows` to see open windows"
                .to_owned(),
        );
    }

    let non_self: Vec<&WindowInfo> = matched_all
        .iter()
        .filter_map(|(w, is_self)| (!*is_self).then_some(w))
        .collect();
    if non_self.is_empty() {
        return Err(SELF_WINDOW_REFUSED.to_owned());
    }

    if non_self.len() > 1 {
        let preview = non_self
            .iter()
            .take(8)
            .map(|w| {
                let t = clean_title(&w.title);
                if t.is_empty() {
                    format!("{} ({})", w.window_id, w.app)
                } else {
                    format!("{} ({}: {t})", w.window_id, w.app)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "show_window: {} windows matched ({preview}); pass an explicit `window_id`",
            non_self.len()
        ));
    }

    let chosen = non_self[0];
    let title = {
        let t = clean_title(&chosen.title);
        if !t.is_empty() {
            t
        } else {
            let a = clean_title(&chosen.app);
            if !a.is_empty() {
                a
            } else {
                chosen.window_id.to_string()
            }
        }
    };
    Ok(ResolvedWindow {
        window_id: chosen.window_id.to_string(),
        title,
        app: clean_title(&chosen.app),
        engine: parsed.engine.clone(),
    })
}

/// Resolve a candidate window from a remote peer's `window_list` (`Vec<WindowSummary>`).
pub fn resolve_from_remote_summaries(
    parsed: &ParsedTarget,
    args: &ShowWindowArgs,
    summaries: &[WindowSummary],
) -> Result<ResolvedWindow, String> {
    let mut infos = Vec::with_capacity(summaries.len());
    for s in summaries {
        if let Ok(wid) = s.window_id.parse::<WindowId>() {
            infos.push((
                WindowInfo {
                    window_id: wid,
                    title: s.title.clone(),
                    app: s.app.clone(),
                    pid: s.pid,
                    bounds: s.bounds,
                    focused: s.focused,
                    minimized: s.minimized,
                    app_id: None,
                    display_id: None,
                    scale: 1.0,
                },
                false,
            ));
        }
    }
    resolve_from_local_list(parsed, args, &infos)
}

/// Format the §3.1 receipt line parsed by `WindowViewCard.tsx`:
/// `window view opened · <title> · tile window:<window_id>[?engine=...&app=...&interactive=<true|false>]`
#[must_use]
pub fn format_receipt(resolved: &ResolvedWindow, interactive: bool, has_client: bool) -> String {
    let title = {
        let t = clean_title(&resolved.title);
        if t.is_empty() {
            resolved.window_id.clone()
        } else {
            t
        }
    };

    let mut params = Vec::new();
    if let Some(engine) = resolved.engine.as_deref().filter(|s| !s.is_empty()) {
        params.push(format!(
            "engine={}",
            utf8_percent_encode(engine, QUERY_VALUE_ENCODE)
        ));
    }
    if !resolved.app.is_empty() {
        params.push(format!(
            "app={}",
            utf8_percent_encode(&resolved.app, QUERY_VALUE_ENCODE)
        ));
    }
    params.push(format!("interactive={interactive}"));

    let mut out = format!(
        "window view opened \u{b7} {title} \u{b7} tile window:{}?{}",
        resolved.window_id,
        params.join("&")
    );
    if !has_client {
        out.push('\n');
        out.push_str(NO_APP_NOTE);
    }
    out
}

/// `show_window` agent tool (240 §3.1): opens a live native desktop window in a workspace pane.
pub struct ShowWindowTool(pub(crate) Arc<Ctx>);

#[async_trait::async_trait]
impl Tool for ShowWindowTool {
    const NAME: &'static str = "show_window";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = ShowWindowArgs;

    fn description(&self) -> String {
        "Open a live native desktop window in a workspace pane beside the chat so the user can \
         view and drive it at low latency (macOS, Windows, Linux X11/Wayland, or a paired mesh \
         engine). Pass `window_id` (`w-<CGWindowID>`, `hwnd-<hex>`, `x11-<xid>`, `wl-<id>`, or \
         `wl-pick`, optionally prefixed with `<engine>:`), or pass `app` / `title` when it \
         unambiguously matches one open window. Use `engine` to target another paired machine \
         in the mesh. `theuth`'s own windows are always refused."
            .to_owned()
    }

    async fn call(&self, args: ShowWindowArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let mut parsed = match parse_target(&args) {
            Ok(p) => p,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        // Resolve whether an explicit/prefixed engine names this local engine, a paired peer,
        // or an unknown engine (240 contract #3).
        let remote_target = if let Some(ref engine_name) = parsed.engine {
            match crate::window_hub::resolve_engine_peer(engine_name).await {
                EngineTarget::Local => {
                    parsed.engine = None;
                    None
                }
                EngineTarget::Peer(peer) => Some((engine_name.clone(), peer)),
                EngineTarget::NotFound => {
                    return Ok(ToolOutput::err(format!(
                        "show_window: remote engine `{engine_name}` is not connected"
                    )));
                }
            }
        } else {
            None
        };

        let resolved = if let Some((engine_name, peer)) = remote_target {
            // Wayland interactive picker sentinel does not require pre-listing.
            if parsed
                .window_id
                .as_ref()
                .is_some_and(WindowId::is_wayland_pick)
            {
                resolve_from_local_list(&parsed, &args, &[])
            } else {
                let mut ext = jsonrpsee::Extensions::new();
                ext.insert(rpc_core::RpcPeer::internal());
                let summaries: Vec<WindowSummary> = match agent::rpc_forward::call_peer(
                    &ext,
                    &peer,
                    "window_list",
                    (args.app.clone(), Option::<String>::None),
                )
                .await
                {
                    Ok(list) => list,
                    Err(e) => {
                        return Ok(ToolOutput::err(format!(
                            "show_window: failed listing windows on `{engine_name}`: {}",
                            e.message()
                        )));
                    }
                };
                resolve_from_remote_summaries(&parsed, &args, &summaries)
            }
        } else if parsed
            .window_id
            .as_ref()
            .is_some_and(WindowId::is_wayland_pick)
        {
            resolve_from_local_list(&parsed, &args, &[])
        } else {
            let windows = match self
                .0
                .window_hub
                .list_windows_with_self_flag(None)
                .await
            {
                Ok(list) => list,
                Err(e) => return Ok(ToolOutput::err(format!("show_window: {e}"))),
            };
            resolve_from_local_list(&parsed, &args, &windows)
        };

        let resolved = match resolved {
            Ok(r) => r,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let rt = self.0.window_hub.runtime();
        rt.publish(ComputerWindowEvent::WindowViewOpened {
            session: cx.session,
            call_id: cx.call_id.clone(),
            window_id: resolved.window_id.clone(),
            title: resolved.title.clone(),
            app: resolved.app.clone(),
            engine: resolved.engine.clone(),
            interactive: args.interactive,
        })
        .await;

        let has_client = rt.wire_external_stream_count() > 0;
        let content = format_receipt(&resolved, args.interactive, has_client);
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "window_id": resolved.window_id,
                "title": resolved.title,
                "app": resolved.app,
                "engine": resolved.engine,
                "interactive": args.interactive,
                "session": cx.session,
            })),
            ..ToolOutput::ok(content)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_hub::test_support::{MockHost, sample_window};
    use crate::window_hub::WindowHub;
    use crate::{ComputerConfig, a11y::A11y, clipboard::Clipboard, input};
    use browser::OwnOrigins;
    use kameo::actor::Spawn;
    use kameo::message::{Context, Message};
    use runtime::Runtime;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tools::SessionResources;

    #[test]
    fn parse_target_supports_all_window_id_grammars_and_engine_prefixes() {
        let cases = [
            ("w-42", None, None, Some(WindowId::MacOs(42))),
            ("hwnd-1a04f2", None, None, Some(WindowId::Windows(0x1a04f2))),
            ("x11-2400007", None, None, Some(WindowId::X11(2_400_007))),
            ("wl-12", None, None, Some(WindowId::Wayland("12".to_owned()))),
            ("wl-pick", None, None, Some(WindowId::WaylandPick)),
            (
                "p50:hwnd-1a04f2",
                None,
                Some("p50"),
                Some(WindowId::Windows(0x1a04f2)),
            ),
            (
                "lab:x11-2400007",
                None,
                Some("lab"),
                Some(WindowId::X11(2_400_007)),
            ),
            // Explicit `engine` overrides prefix in `window_id`.
            (
                "lab:x11-2400007",
                Some("prod"),
                Some("prod"),
                Some(WindowId::X11(2_400_007)),
            ),
        ];

        for (wid, eng, want_eng, want_wid) in cases {
            let args = ShowWindowArgs {
                window_id: Some(wid.to_owned()),
                engine: eng.map(str::to_owned),
                ..Default::default()
            };
            let parsed = parse_target(&args).unwrap_or_else(|e| panic!("failed {wid}: {e}"));
            assert_eq!(parsed.engine.as_deref(), want_eng, "wid={wid}");
            assert_eq!(parsed.window_id, want_wid, "wid={wid}");
        }

        // Reject malformed window IDs.
        let bad = ShowWindowArgs {
            window_id: Some("bad-id".to_owned()),
            ..Default::default()
        };
        assert!(parse_target(&bad).is_err());
    }

    #[test]
    fn receipt_format_matches_window_view_card_contract() {
        let local = ResolvedWindow {
            window_id: "w-42".to_owned(),
            title: "Untitled.txt\nExtra".to_owned(),
            app: "TextEdit".to_owned(),
            engine: None,
        };
        assert_eq!(
            format_receipt(&local, true, true),
            "window view opened · Untitled.txt Extra · tile window:w-42?app=TextEdit&interactive=true"
        );

        let remote = ResolvedWindow {
            window_id: "hwnd-1a04f2".to_owned(),
            title: "Budget 2026 - Notepad".to_owned(),
            app: "Notepad++".to_owned(),
            engine: Some("p50".to_owned()),
        };
        assert_eq!(
            format_receipt(&remote, false, true),
            "window view opened · Budget 2026 - Notepad · tile window:hwnd-1a04f2?engine=p50&app=Notepad%2B%2B&interactive=false"
        );

        let wl_pick = ResolvedWindow {
            window_id: "wl-pick".to_owned(),
            title: "Pick a window".to_owned(),
            app: String::new(),
            engine: None,
        };
        let with_note = format_receipt(&wl_pick, true, false);
        assert!(with_note.starts_with(
            "window view opened · Pick a window · tile window:wl-pick?interactive=true\n"
        ));
        assert!(with_note.contains(NO_APP_NOTE));
    }

    #[test]
    fn resolve_enforces_self_refusal_and_ambiguity() {
        let windows = vec![
            (sample_window(WindowId::MacOs(10), "Theuth", "Main", 100), true),
            (
                sample_window(WindowId::MacOs(42), "TextEdit", "Notes.txt", 200),
                false,
            ),
            (
                sample_window(WindowId::MacOs(43), "TextEdit", "Draft.txt", 200),
                false,
            ),
        ];

        // Self window by explicit ID -> exact refusal string.
        let args = ShowWindowArgs {
            window_id: Some("w-10".to_owned()),
            interactive: true,
            ..Default::default()
        };
        let parsed = parse_target(&args).unwrap();
        assert_eq!(
            resolve_from_local_list(&parsed, &args, &windows).unwrap_err(),
            SELF_WINDOW_REFUSED
        );

        // Self window by app filter -> exact refusal string.
        let args = ShowWindowArgs {
            app: Some("theuth".to_owned()),
            interactive: true,
            ..Default::default()
        };
        let parsed = parse_target(&args).unwrap();
        assert_eq!(
            resolve_from_local_list(&parsed, &args, &windows).unwrap_err(),
            SELF_WINDOW_REFUSED
        );

        // Ambiguous app filter -> error listing candidates.
        let args = ShowWindowArgs {
            app: Some("textedit".to_owned()),
            interactive: true,
            ..Default::default()
        };
        let parsed = parse_target(&args).unwrap();
        let err = resolve_from_local_list(&parsed, &args, &windows).unwrap_err();
        assert!(err.contains("2 windows matched"), "{err}");
        assert!(err.contains("w-42") && err.contains("w-43"), "{err}");

        // Disambiguated by title -> succeeds!
        let args = ShowWindowArgs {
            app: Some("textedit".to_owned()),
            title: Some("draft".to_owned()),
            interactive: true,
            ..Default::default()
        };
        let parsed = parse_target(&args).unwrap();
        let resolved = resolve_from_local_list(&parsed, &args, &windows).unwrap();
        assert_eq!(resolved.window_id, "w-43");
        assert_eq!(resolved.title, "Draft.txt");
        assert_eq!(resolved.app, "TextEdit");
    }

    #[derive(kameo::Actor)]
    struct EventSink(Arc<Mutex<Vec<ComputerWindowEvent>>>);

    impl Message<ComputerWindowEvent> for EventSink {
        type Reply = ();

        async fn handle(
            &mut self,
            msg: ComputerWindowEvent,
            _: &mut Context<Self, Self::Reply>,
        ) -> Self::Reply {
            self.0.lock().unwrap().push(msg);
        }
    }

    #[tokio::test]
    async fn show_window_tool_publishes_event_and_returns_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        crate::declare_wire(&rt).await.unwrap();

        let received = Arc::new(Mutex::new(Vec::<ComputerWindowEvent>::new()));
        let sink = EventSink::spawn(EventSink(Arc::clone(&received)));
        rt.subscribe(&sink).await;

        let host = MockHost::macos_default();
        host.windows.lock().await.push(sample_window(
            WindowId::MacOs(42),
            "TextEdit",
            "Notes.txt",
            5555,
        ));
        let hub = WindowHub::with_host(
            rt.clone(),
            &ComputerConfig::default(),
            OwnOrigins::new("127.0.0.1:7777", None),
            host,
        );
        let ctx = Arc::new(Ctx {
            cfg: ComputerConfig::default(),
            input: input::spawn(),
            frames: Mutex::new(HashMap::new()),
            a11y: A11y::new(dir.path()),
            clipboard: Clipboard::default(),
            origins: OwnOrigins::new("127.0.0.1:7777", None),
            window_hub: hub,
        });

        let session = SessionId::new();
        let tool = ShowWindowTool(ctx);
        let out = tool
            .call(
                ShowWindowArgs {
                    app: Some("TextEdit".to_owned()),
                    interactive: true,
                    ..Default::default()
                },
                ToolCx {
                    session,
                    call_id: "call-1".to_owned(),
                    quiet: false,
                    resources: SessionResources::durable_arc(dir.path()),
                    cancel: tools::CancellationToken::new(),
                    promote_after: None,
                },
            )
            .await
            .unwrap();

        assert!(!out.is_error, "unexpected error: {}", out.content);
        assert!(
            out.content.starts_with(
                "window view opened · Notes.txt · tile window:w-42?app=TextEdit&interactive=true"
            ),
            "unexpected receipt: {}",
            out.content
        );

        // Wait briefly for bus delivery.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while received.lock().unwrap().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("WindowViewOpened should be published on bus");

        let events = received.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![ComputerWindowEvent::WindowViewOpened {
                session,
                call_id: "call-1".to_owned(),
                window_id: "w-42".to_owned(),
                title: "Notes.txt".to_owned(),
                app: "TextEdit".to_owned(),
                engine: None,
                interactive: true,
            }]
        );

        // Verify serialized wire shape matches `wire.ts` (`type: "WindowViewOpened"`).
        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(json["type"], "WindowViewOpened");
        assert_eq!(json["window_id"], "w-42");
        assert_eq!(json["interactive"], true);
        assert!(json.get("engine").is_none());
    }
}
