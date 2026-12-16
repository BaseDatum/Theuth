//! The `show_desktop` agent tool: opens a live whole-desktop pane for the local host or
//! any paired mesh node that reports a display (`macOS`, `Windows`, or `Linux`).
//!
//! Security: owner-only — never permitted from contact/A2A inbox sessions (even full-share
//! contacts) or non-owner channel threads. Viewing is the default; taking control is an
//! explicit toggle in the UI.

use std::sync::Arc;

use kameo::actor::ActorRef;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use runtime::SessionId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{Risk, Tool, ToolCx, ToolOutput};
use wire::RuntimeWire as _;
use winstream::DisplayDescriptor;

use crate::show_window::{ComputerWindowEvent, clean_title};
use crate::tools::Ctx;
use crate::window_hub::{CallerKind, DesktopStatus, EngineTarget};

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

/// Error returned when a non-owner (contact, A2A peer, or non-owner channel thread) attempts
/// to invoke `show_desktop`.
pub const OWNER_ONLY_REFUSED: &str =
    "show_desktop is restricted to the owner and cannot be opened by contacts or A2A peers";

/// Optional display selector accepted by `show_desktop`: either a 1-based display index
/// (`1`, `2`, ...) or a display id / name substring (`"main"`, `"display-2"`, `"Studio Display"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum DisplayArg {
    /// 1-based display index (e.g. `1` for primary).
    Index(u32),
    /// Display id (`"display-1"`, `"main"`) or case-insensitive substring of its name.
    Name(String),
}

/// Arguments for the `show_desktop` agent tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ShowDesktopArgs {
    /// Target mesh engine id or friendly name (omitted or `"local"` = this engine).
    #[serde(default)]
    pub engine: Option<String>,
    /// Optional display to open on a multi-monitor node (1-based index, `"main"`, `"display-2"`,
    /// or display name substring). Defaults to the primary display.
    #[serde(default)]
    pub display: Option<DisplayArg>,
    /// Optional custom pane title override.
    #[serde(default)]
    pub title: Option<String>,
}

/// Resolved desktop display ready to publish and format as a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDesktop {
    /// Canonical whole-desktop window identifier (`"display-1"`, `"display-2"`, ...).
    pub window_id: String,
    /// Single-line sanitized pane title.
    pub title: String,
    /// Target mesh engine id or friendly name, when remote.
    pub engine: Option<String>,
    /// Resolved 1-based display index.
    pub display_index: u32,
    /// Human-readable OS display name.
    pub display_name: String,
}

/// Enforce that `session` belongs to the owner (rejects contact-scoped sessions, non-owner
/// channel threads, and full-share contact/A2A inbox sessions plus their subagents).
pub(crate) async fn ensure_owner_session(session: SessionId) -> Result<(), String> {
    if let Ok(Some(registry)) = ActorRef::<tools::ToolRegistry>::lookup(tools::REGISTRY_ACTOR) {
        match registry.ask(tools::IsOwnerAbsent(session)).await {
            Ok(true) => return Err(OWNER_ONLY_REFUSED.to_owned()),
            Ok(false) => {}
            Err(_) => return Err(OWNER_ONLY_REFUSED.to_owned()),
        }
    }
    if let Ok(Some(agents)) = ActorRef::<agent::Agents>::lookup(agent::AGENT_ACTOR) {
        match agents.ask(agent::IsContactSession(session)).await {
            Ok(true) => return Err(OWNER_ONLY_REFUSED.to_owned()),
            Ok(false) => {}
            Err(_) => return Err(OWNER_ONLY_REFUSED.to_owned()),
        }
    }
    Ok(())
}

/// Resolve the requested display from `status.displays`.
pub fn resolve_display(
    args: &ShowDesktopArgs,
    engine: Option<String>,
    displays: &[DisplayDescriptor],
) -> Result<ResolvedDesktop, String> {
    if displays.is_empty() {
        return Err("show_desktop: no display is attached on this node".to_owned());
    }

    let chosen: &DisplayDescriptor = match &args.display {
        None => displays
            .iter()
            .find(|d| d.main)
            .unwrap_or(&displays[0]),
        Some(DisplayArg::Index(idx)) => displays
            .iter()
            .find(|d| d.index == *idx)
            .ok_or_else(|| {
                let avail = displays
                    .iter()
                    .map(|d| format!("{} ({})", d.index, d.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("show_desktop: display {idx} not found; available displays: {avail}")
            })?,
        Some(DisplayArg::Name(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("main")
                || trimmed.eq_ignore_ascii_case("primary")
                || trimmed.eq_ignore_ascii_case("display-main")
            {
                displays.iter().find(|d| d.main).unwrap_or(&displays[0])
            } else {
                let lower = trimmed.to_ascii_lowercase();
                let bare_idx = lower
                    .strip_prefix("display-")
                    .unwrap_or(&lower)
                    .parse::<u32>()
                    .ok();
                if let Some(d) = displays.iter().find(|d| {
                    d.id.eq_ignore_ascii_case(trimmed)
                        || bare_idx.is_some_and(|i| d.index == i)
                }) {
                    d
                } else {
                    let matches: Vec<&DisplayDescriptor> = displays
                        .iter()
                        .filter(|d| d.name.to_ascii_lowercase().contains(&lower))
                        .collect();
                    match matches.as_slice() {
                        [only] => only,
                        [] => {
                            let avail = displays
                                .iter()
                                .map(|d| format!("{} ({})", d.index, d.name))
                                .collect::<Vec<_>>()
                                .join(", ");
                            return Err(format!(
                                "show_desktop: display `{trimmed}` not found; available displays: {avail}"
                            ));
                        }
                        many => {
                            let avail = many
                                .iter()
                                .map(|d| format!("{} ({})", d.index, d.name))
                                .collect::<Vec<_>>()
                                .join(", ");
                            return Err(format!(
                                "show_desktop: display `{trimmed}` matched multiple displays ({avail}); pass a 1-based display index"
                            ));
                        }
                    }
                }
            }
        }
    };

    let default_title = match (&engine, displays.len() > 1) {
        (Some(eng), true) => format!("{eng} · {}", clean_title(&chosen.name)),
        (Some(eng), false) => format!("{eng} Desktop"),
        (None, true) => format!("Desktop · {}", clean_title(&chosen.name)),
        (None, false) => "Desktop".to_owned(),
    };
    let title = args
        .title
        .as_deref()
        .map(clean_title)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_title);

    Ok(ResolvedDesktop {
        window_id: chosen.id.clone(),
        title,
        engine,
        display_index: chosen.index,
        display_name: clean_title(&chosen.name),
    })
}

/// Format the receipt line parsed by `WindowViewCard.tsx`:
/// `desktop view opened · <title> · tile window:<display_id>?...`
#[must_use]
pub fn format_desktop_receipt(
    resolved: &ResolvedDesktop,
    interactive: bool,
    has_client: bool,
) -> String {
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
    params.push("app=Desktop".to_owned());
    params.push(format!("interactive={interactive}"));

    let mut out = format!(
        "desktop view opened \u{b7} {title} \u{b7} tile window:{}?{}",
        resolved.window_id,
        params.join("&")
    );
    if !has_client {
        out.push('\n');
        out.push_str(NO_APP_NOTE);
    }
    out
}

/// `show_desktop` agent tool: opens a live whole-desktop pane for the local host or a paired
/// mesh node that has a display (macOS, Windows, or Linux).
pub struct ShowDesktopTool(pub(crate) Arc<Ctx>);

#[async_trait::async_trait]
impl Tool for ShowDesktopTool {
    const NAME: &'static str = "show_desktop";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const DIRECT: bool = true;
    type Args = ShowDesktopArgs;

    fn description(&self) -> String {
        "Open a live view of the whole desktop of this machine or a paired mesh node that has a \
         display (macOS, Windows, or Linux) in a workspace pane beside the chat. Viewing is the \
         default; taking control is an explicit toggle in the pane. Pass `engine` for a remote \
         mesh node (omitted = this machine) and optional `display` (1-based index or name) on \
         multi-monitor nodes. Owner only — refused for contacts and A2A peers."
            .to_owned()
    }

    async fn call(&self, args: ShowDesktopArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        // Owner-only enforcement: never allow contacts, A2A peers, or non-owner channel threads.
        if let Err(msg) = ensure_owner_session(cx.session).await {
            return Ok(ToolOutput::err(msg));
        }

        let explicit_engine = args
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("local"))
            .map(str::to_owned);

        let (resolved_engine, status): (Option<String>, DesktopStatus) =
            if let Some(engine_name) = explicit_engine {
                match crate::window_hub::resolve_engine_peer(&engine_name).await {
                    EngineTarget::Local => {
                        let st = match self
                            .0
                            .window_hub
                            .desktop_status(CallerKind::Local, true)
                            .await
                        {
                            Ok(s) => s,
                            Err(e) => return Ok(ToolOutput::err(format!("show_desktop: {e}"))),
                        };
                        (None, st)
                    }
                    EngineTarget::Peer(peer) => {
                        let mut ext = jsonrpsee::Extensions::new();
                        ext.insert(rpc_core::RpcPeer::internal());
                        let st: DesktopStatus = match agent::rpc_forward::call_peer(
                            &ext,
                            &peer,
                            "desktop_status",
                            (Option::<String>::None, Some(true)),
                        )
                        .await
                        {
                            Ok(s) => s,
                            Err(e) => {
                                return Ok(ToolOutput::err(format!(
                                    "show_desktop: failed inspecting desktop on `{engine_name}`: {}",
                                    e.message()
                                )));
                            }
                        };
                        (Some(engine_name), st)
                    }
                    EngineTarget::NotFound => {
                        return Ok(ToolOutput::err(format!(
                            "show_desktop: remote engine `{engine_name}` is not connected"
                        )));
                    }
                }
            } else {
                let st = match self
                    .0
                    .window_hub
                    .desktop_status(CallerKind::Local, true)
                    .await
                {
                    Ok(s) => s,
                    Err(e) => return Ok(ToolOutput::err(format!("show_desktop: {e}"))),
                };
                (None, st)
            };

        if !status.available {
            let reason = status
                .reason
                .unwrap_or_else(|| "Desktop viewing is unavailable on this node".to_owned());
            return Ok(ToolOutput::err(format!("show_desktop: {reason}")));
        }

        let resolved = match resolve_display(&args, resolved_engine, &status.displays) {
            Ok(r) => r,
            Err(msg) => return Ok(ToolOutput::err(msg)),
        };

        let rt = self.0.window_hub.runtime();
        rt.publish(ComputerWindowEvent::WindowViewOpened {
            session: cx.session,
            call_id: cx.call_id.clone(),
            window_id: resolved.window_id.clone(),
            title: resolved.title.clone(),
            app: "Desktop".to_owned(),
            engine: resolved.engine.clone(),
            interactive: status.interactive,
        })
        .await;

        let has_client = rt.wire_external_stream_count() > 0;
        let content = format_desktop_receipt(&resolved, status.interactive, has_client);
        Ok(ToolOutput {
            structured: Some(serde_json::json!({
                "window_id": resolved.window_id,
                "display_index": resolved.display_index,
                "display_name": resolved.display_name,
                "title": resolved.title,
                "app": "Desktop",
                "engine": resolved.engine,
                "interactive": status.interactive,
                "displays": status.displays,
                "session": cx.session,
            })),
            ..ToolOutput::ok(content)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_hub::WindowHub;
    use crate::window_hub::test_support::MockHost;
    use crate::{ComputerConfig, a11y::A11y, clipboard::Clipboard, input};
    use browser::OwnOrigins;
    use kameo::actor::Spawn as _;
    use kameo::message::{Context, Message};
    use runtime::Runtime;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;
    use tools::{SessionResources, SetAllowOnly, SetNonOwnerThread};
    use winstream::CapturePermissionState;

    #[derive(kameo::Actor)]
    struct EventCollector(tokio::sync::mpsc::UnboundedSender<ComputerWindowEvent>);

    impl Message<ComputerWindowEvent> for EventCollector {
        type Reply = ();

        async fn handle(
            &mut self,
            ev: ComputerWindowEvent,
            _: &mut Context<Self, ()>,
        ) {
            let _ = self.0.send(ev);
        }
    }

    fn make_tool(dir: &std::path::Path, host: Arc<MockHost>) -> (ShowDesktopTool, Runtime) {
        let rt = Runtime::new(figment::Figment::new(), dir.to_path_buf());
        let cfg = ComputerConfig::default();
        let origins = OwnOrigins::new("127.0.0.1:7777", None);
        let hub = WindowHub::with_host(rt.clone(), &cfg, origins.clone(), host);
        let ctx = Arc::new(Ctx {
            cfg,
            input: input::spawn(),
            frames: Mutex::new(HashMap::new()),
            a11y: A11y::new(dir),
            clipboard: Clipboard::default(),
            origins,
            window_hub: hub,
        });
        (ShowDesktopTool(ctx), rt)
    }

    fn make_cx(session: SessionId, dir: &std::path::Path) -> ToolCx {
        ToolCx {
            session,
            call_id: "call-desktop-1".to_owned(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tools::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[test]
    fn resolve_display_picks_primary_by_default_and_supports_index_and_name() {
        let displays = vec![
            DisplayDescriptor {
                id: "display-1".to_owned(),
                index: 1,
                native_id: 1,
                name: "Built-in Retina Display".to_owned(),
                main: true,
                x: 0.0,
                y: 0.0,
                width: 1512.0,
                height: 982.0,
                scale: 2.0,
            },
            DisplayDescriptor {
                id: "display-2".to_owned(),
                index: 2,
                native_id: 2,
                name: "Studio Display".to_owned(),
                main: false,
                x: 1512.0,
                y: 0.0,
                width: 2560.0,
                height: 1440.0,
                scale: 2.0,
            },
        ];

        let primary = resolve_display(&ShowDesktopArgs::default(), None, &displays).unwrap();
        assert_eq!(primary.window_id, "display-1");
        assert_eq!(primary.display_index, 1);

        let by_idx = resolve_display(
            &ShowDesktopArgs {
                display: Some(DisplayArg::Index(2)),
                ..Default::default()
            },
            Some("studio".to_owned()),
            &displays,
        )
        .unwrap();
        assert_eq!(by_idx.window_id, "display-2");
        assert_eq!(by_idx.title, "studio · Studio Display");

        let by_name = resolve_display(
            &ShowDesktopArgs {
                display: Some(DisplayArg::Name("studio".to_owned())),
                ..Default::default()
            },
            None,
            &displays,
        )
        .unwrap();
        assert_eq!(by_name.window_id, "display-2");

        let missing = resolve_display(
            &ShowDesktopArgs {
                display: Some(DisplayArg::Index(9)),
                ..Default::default()
            },
            None,
            &displays,
        )
        .unwrap_err();
        assert!(missing.contains("display 9 not found"), "{missing}");
    }

    #[test]
    fn desktop_receipt_format_matches_window_view_card_contract() {
        let resolved = ResolvedDesktop {
            window_id: "display-1".to_owned(),
            title: "Workstation Desktop".to_owned(),
            engine: Some("workstation".to_owned()),
            display_index: 1,
            display_name: "Display 1".to_owned(),
        };
        assert_eq!(
            format_desktop_receipt(&resolved, true, true),
            "desktop view opened · Workstation Desktop · tile window:display-1?engine=workstation&app=Desktop&interactive=true"
        );
    }

    #[tokio::test]
    async fn show_desktop_opens_display_for_owner_and_refuses_contact_and_non_owner_sessions() {
        let _approval_guard = crate::tools::tests::APPROVAL_TEST_LOCK.write().await;
        let dir = tempfile::tempdir().unwrap();
        let host = MockHost::macos_default();
        let (tool, rt) = make_tool(dir.path(), Arc::clone(&host));
        crate::declare_wire(&rt).await.unwrap();

        // Start a live ToolRegistry to exercise owner vs contact/A2A/non-owner gating.
        let registry = tools::registry::start(&rt).await.unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let collector =
            EventCollector::spawn_with_mailbox(EventCollector(tx), runtime::subscriber_mailbox());
        rt.subscribe::<EventCollector, ComputerWindowEvent>(&collector)
            .await;

        // 1. Contact-scoped session (e.g. contact/A2A inbox with allowlist) -> REFUSED.
        let contact_session = SessionId::new();
        registry
            .ask(SetAllowOnly {
                session: contact_session,
                tools: Some(vec!["show_desktop".to_owned()]),
                turn: false,
            })
            .await
            .unwrap();
        let out = tool
            .call(ShowDesktopArgs::default(), make_cx(contact_session, dir.path()))
            .await
            .unwrap();
        assert!(out.is_error, "contact session must be refused: {out:?}");
        assert_eq!(out.content, OWNER_ONLY_REFUSED);

        // 2. Non-owner channel thread (e.g. non-owner Slack/Telegram user) -> REFUSED.
        let non_owner_session = SessionId::new();
        registry
            .ask(SetNonOwnerThread {
                session: non_owner_session,
                on: true,
            })
            .await
            .unwrap();
        let out = tool
            .call(
                ShowDesktopArgs::default(),
                make_cx(non_owner_session, dir.path()),
            )
            .await
            .unwrap();
        assert!(out.is_error, "non-owner thread must be refused: {out:?}");
        assert_eq!(out.content, OWNER_ONLY_REFUSED);

        // 3. Owner session -> SUCCEEDS and publishes WindowViewOpened for `display-1`.
        let owner_session = SessionId::new();
        let out = tool
            .call(ShowDesktopArgs::default(), make_cx(owner_session, dir.path()))
            .await
            .unwrap();
        assert!(!out.is_error, "owner session must succeed: {out:?}");
        assert!(out.content.contains("desktop view opened · Desktop · tile window:display-1"));
        let ev = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("expected WindowViewOpened event")
            .unwrap();
        assert_eq!(
            ev,
            ComputerWindowEvent::WindowViewOpened {
                session: owner_session,
                call_id: "call-desktop-1".to_owned(),
                window_id: "display-1".to_owned(),
                title: "Desktop".to_owned(),
                app: "Desktop".to_owned(),
                engine: None,
                interactive: true,
            }
        );

        // 4. Missing capture permission triggers prompt and returns clear reason.
        let prompts_before = host.prompt_calls.load(Ordering::Relaxed);
        *host.permission.lock().await = CapturePermissionState {
            capture_granted: false,
            input_granted: true,
            reason: Some("Screen Recording permission required".to_owned()),
        };
        let out = tool
            .call(ShowDesktopArgs::default(), make_cx(owner_session, dir.path()))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("Screen Recording permission required"));
        assert_eq!(
            host.prompt_calls.load(Ordering::Relaxed),
            prompts_before + 1
        );

        // 5. No display attached returns clear reason.
        *host.permission.lock().await = CapturePermissionState {
            capture_granted: true,
            input_granted: true,
            reason: None,
        };
        host.displays.lock().await.clear();
        let out = tool
            .call(ShowDesktopArgs::default(), make_cx(owner_session, dir.path()))
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("No display"));

        registry.kill();
        if let Ok(Some(a)) =
            kameo::actor::ActorRef::<tools::Approval>::lookup(tools::APPROVAL_ACTOR)
        {
            a.kill();
        }
        if let Ok(Some(a)) = kameo::actor::ActorRef::<tools::AskUser>::lookup(tools::ASK_ACTOR) {
            a.kill();
        }
        if let Ok(Some(a)) =
            kameo::actor::ActorRef::<tools::jobs::Jobs>::lookup(tools::jobs::JOBS_ACTOR)
        {
            a.kill();
        }
        {
            let mut reg = kameo::registry::ACTOR_REGISTRY
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            for name in [
                tools::REGISTRY_ACTOR,
                tools::APPROVAL_ACTOR,
                tools::ASK_ACTOR,
                tools::jobs::JOBS_ACTOR,
            ] {
                reg.remove(name);
            }
        }
    }
}
