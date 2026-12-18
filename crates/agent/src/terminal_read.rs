//! `terminal_read` runtime tool (design doc 232 §3.2 & contract §6): read recorded terminal
//! transcripts, OSC 133 segmented commands, or actor-attributed input timelines under strict
//! `VisibilityScope::Agent` enforcement.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::{Runtime, SessionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use surface::anchor::{THEUTH_SCHEME, TheuthAnchor, TheuthKind};
use tools::registry::{RegisterTool, ToolRegistry};
use tools::{REGISTRY_ACTOR, Risk, Tool, ToolCx, ToolOutput};

use crate::rpc_terminals::{
    Actor, OscMarkKind, ReadStream, RemoteFetchError, TerminalCommand, TerminalEvent,
    TerminalHistoryReadReq, TerminalKind, TerminalReadPage, TerminalReadPageReq, TerminalRecord,
    TerminalRecordId, TerminalRemoteFetcher, TerminalState, TerminalStoreBackend, VisibilityScope,
    fallback_read_page_from_summary, is_remote, slice_text_page,
};

/// Tool name.
pub const NAME: &str = "terminal_read";

/// Output view for [`TerminalReadTool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminalReadMode {
    /// Paged scrubbed plain-text transcript (default).
    #[default]
    Plain,
    /// Segmented OSC 133 commands (or exact output slice when `command_seq` is set).
    Commands,
    /// Paged actor-attributed `events.jsonl` timeline.
    Events,
    /// Paged raw escape stream (decompressing `raw.log.zst` on the fly).
    Raw,
}

/// Arguments for [`TerminalReadTool`] (contract §6).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalReadArgs {
    /// ULID, `theuth://terminals/<ulid>[#cmd-<n>|#L<line>]`, or live/recent session job id (`j3`).
    pub id: String,
    /// Output view: `plain` (default), `commands`, `events`, or `raw`.
    #[serde(default)]
    pub mode: TerminalReadMode,
    /// Byte offset (plain/raw) or event index (events). Omit for tail page (plain/raw) or start (events).
    #[serde(default)]
    pub offset: Option<u64>,
    /// Max bytes (plain/raw: default 16384, max 65536) or max events (events: default 100, max 500).
    #[serde(default)]
    pub limit: Option<u32>,
    /// In `plain`/`raw` or `commands` mode: read the exact output slice of segmented command `seq`.
    #[serde(default)]
    pub command_seq: Option<u32>,
    /// Optional line filter in `plain` mode (case-insensitive substring or `/regex/`).
    #[serde(default)]
    pub grep: Option<String>,
}

/// Structured result returned by [`TerminalReadTool`] (contract §6).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct TerminalReadResult {
    /// Stable terminal ULID.
    pub id: TerminalRecordId,
    /// Canonical `theuth://terminals/<id>` URI.
    pub href: String,
    /// Terminal kind (`agent_pty`, `owner_pty`, `shell_job`).
    pub kind: TerminalKind,
    /// Mesh engine id hosting the terminal.
    pub engine: String,
    /// Command line or shell program.
    pub command: String,
    /// Working directory.
    pub cwd: String,
    /// Lifecycle state.
    pub state: TerminalState,
    /// Settlement exit string, if finished.
    pub exit: Option<String>,
    /// Start timestamp, unix ms.
    pub started_ms: i64,
    /// End timestamp, unix ms.
    pub ended_ms: Option<i64>,
    /// Requested view mode.
    pub mode: TerminalReadMode,
    /// True when OSC 133 marks segmented commands in this terminal.
    pub has_shell_integration: bool,
    /// True when the terminal lives on another mesh engine.
    pub from_remote_engine: bool,
    /// True when the owning engine was offline and replicated summary data was served.
    pub partial_remote_offline: bool,
    /// Returned transcript text (`plain`, `raw`, or `commands` with `command_seq`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Inclusive byte offset (`plain`/`raw`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    /// Exclusive byte offset (`plain`/`raw`) or next event index (`events`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
    /// Total available bytes (`plain`/`raw`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// True if the returned slice reached EOF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eof: Option<bool>,
    /// Cumulative bytes truncated from the middle of `raw.log`.
    #[serde(default)]
    pub truncated_middle_bytes: u64,
    /// Segmented commands (`commands` mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<TerminalCommand>>,
    /// Actor-attributed events (`events` mode or unmarked `commands` fallback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<TerminalEvent>>,
    /// Optional human-readable notice (offline fallback, unmarked fallback, truncation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// The `terminal_read` tool.
pub struct TerminalReadTool {
    data_dir: PathBuf,
    backend: Arc<dyn TerminalStoreBackend>,
    fetcher: Arc<dyn TerminalRemoteFetcher>,
}

impl TerminalReadTool {
    /// Construct a `terminal_read` tool backed by `backend` and `fetcher`.
    pub fn new(
        data_dir: PathBuf,
        backend: Arc<dyn TerminalStoreBackend>,
        fetcher: Arc<dyn TerminalRemoteFetcher>,
    ) -> Self {
        Self {
            data_dir,
            backend,
            fetcher,
        }
    }
}

/// Register [`TerminalReadTool`] on the process's [`ToolRegistry`] once it is up.
pub fn register(
    rt: &Runtime,
    backend: Arc<dyn TerminalStoreBackend>,
    fetcher: Arc<dyn TerminalRemoteFetcher>,
) {
    let rt = rt.clone();
    tokio::spawn(async move {
        let Some(reg) = rt.lookup_when::<ToolRegistry>(REGISTRY_ACTOR).await else {
            return;
        };
        let tool = TerminalReadTool::new(rt.data_dir.clone(), backend, fetcher);
        let _ = reg.ask(RegisterTool(Arc::new(tool))).await;
    });
}

#[async_trait::async_trait]
impl Tool for TerminalReadTool {
    const NAME: &'static str = NAME;
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    // `grep` / `id` are search/lookup literals; never expand `{{secret:...}}`.
    const CONSUMES_SECRETS: bool = false;
    type Args = TerminalReadArgs;

    fn description(&self) -> String {
        "Read a recorded terminal's history by ULID, `theuth://terminals/<ulid>[#cmd-<n>|#L<line>]` link, \
         or live/recent session job id (e.g. `j3`). Modes: `plain` (default, paged scrubbed text; omit \
         `offset` for the tail page; optional `grep` substring or `/regex/`), `commands` (OSC 133 segmented \
         commands, or one command's exact output slice with `command_seq`), `events` (actor-attributed \
         input/resize/cwd/mark/exit timeline), or `raw` (paged ANSI stream). Only agent-visible terminals \
         are accessible."
            .into()
    }

    async fn call(&self, args: TerminalReadArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        execute(
            self.backend.as_ref(),
            self.fetcher.as_ref(),
            &self.data_dir,
            args,
            cx.session,
        )
        .await
    }
}

struct ParsedTarget {
    id: TerminalRecordId,
    command_seq: Option<u32>,
    line: Option<u32>,
}

fn is_cell_ref(s: &str) -> bool {
    s.starts_with(tools::jobs::CELL_PREFIX)
        || s.ends_with(tools::jobs::CELL_COMMAND)
        || s.ends_with(".cell.log")
}

fn is_cell_record(rec: &TerminalRecord) -> bool {
    rec.name
        .as_deref()
        .is_some_and(|n| n.starts_with(tools::jobs::CELL_PREFIX))
        || rec.command.ends_with(tools::jobs::CELL_COMMAND)
        || rec
            .job_id
            .as_deref()
            .is_some_and(|n| n.starts_with(tools::jobs::CELL_PREFIX))
}

async fn resolve_target(
    backend: &dyn TerminalStoreBackend,
    session: SessionId,
    raw: &str,
) -> Result<ParsedTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("terminal not found".to_owned());
    }
    if is_cell_ref(trimmed) {
        return Err(tools::jobs::CELL_REFUSED.to_owned());
    }
    if trimmed.starts_with(THEUTH_SCHEME) {
        let anchor = TheuthAnchor::parse(trimmed)?;
        if anchor.kind != TheuthKind::Terminals {
            return Err(format!(
                "expected a theuth://terminals/<id> link, got theuth://{}/",
                anchor.kind.as_str()
            ));
        }
        let id = TerminalRecordId::parse(&anchor.id)?;
        let command_seq = anchor.locator.as_ref().and_then(|l| l.command_seq());
        let line = anchor.locator.as_ref().and_then(|l| l.line());
        return Ok(ParsedTarget {
            id,
            command_seq,
            line,
        });
    }
    if let Ok(id) = TerminalRecordId::parse(trimmed) {
        return Ok(ParsedTarget {
            id,
            command_seq: None,
            line: None,
        });
    }
    match backend
        .terminal_id_for_job(session, trimmed)
        .await
        .map_err(|e| e.to_string())?
    {
        Some(id) => Ok(ParsedTarget {
            id,
            command_seq: None,
            line: None,
        }),
        None => Err("terminal not found".to_owned()),
    }
}

/// Core execution of `terminal_read`, usable directly from unit tests.
pub(crate) async fn execute(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    args: TerminalReadArgs,
    session: SessionId,
) -> anyhow::Result<ToolOutput> {
    let target = match resolve_target(backend, session, &args.id).await {
        Ok(t) => t,
        Err(msg) => return Ok(ToolOutput::err(msg)),
    };

    // Privacy invariant (contract §6): ALWAYS query with `VisibilityScope::Agent`.
    // Private OwnerPty (`agent_visible == false`) yields the exact same error as nonexistent ID.
    let Some(rec) = backend
        .terminal_get(&target.id, VisibilityScope::Agent)
        .await?
    else {
        return Ok(ToolOutput::err("terminal not found"));
    };
    if is_cell_record(&rec) {
        return Ok(ToolOutput::err(tools::jobs::CELL_REFUSED));
    }

    let command_seq = args.command_seq.or(target.command_seq);
    let from_remote = is_remote(&rec.engine, backend.engine());

    let result = match args.mode {
        TerminalReadMode::Plain | TerminalReadMode::Raw => {
            let stream = match args.mode {
                TerminalReadMode::Raw => ReadStream::Raw,
                _ => ReadStream::Plain,
            };
            let grep = if args.mode == TerminalReadMode::Plain {
                args.grep.clone()
            } else {
                None
            };
            let page_req = TerminalReadPageReq {
                stream,
                offset: args.offset,
                limit: Some(args.limit.unwrap_or(16 * 1024).clamp(1, 64 * 1024)),
                command_seq,
                grep: grep.clone(),
            };
            let mut page =
                match fetch_page(backend, fetcher, data_dir, &rec, &page_req, from_remote).await {
                    Ok(p) => p,
                    Err(msg) => return Ok(ToolOutput::err(msg)),
                };
            // If a `#L<line>` anchor was given in plain mode with no explicit offset/command_seq,
            // slice from that 1-based line within the returned plain page when possible.
            if args.mode == TerminalReadMode::Plain
                && args.offset.is_none()
                && command_seq.is_none()
                && let Some(line_no) = target.line
                && let Some(sliced) = slice_from_line(&page.text, line_no)
            {
                page.text = sliced;
            }
            build_page_result(&rec, args.mode, from_remote, page, None)
        }
        TerminalReadMode::Commands => {
            let commands = backend
                .terminal_commands(&rec.id, VisibilityScope::Agent)
                .await
                .unwrap_or_default();
            if let Some(seq) = command_seq {
                let matched: Vec<TerminalCommand> =
                    commands.iter().filter(|c| c.seq == seq).cloned().collect();
                if matched.is_empty() {
                    return Ok(ToolOutput::err(format!("command #{seq} not found")));
                }
                let page_req = TerminalReadPageReq {
                    stream: ReadStream::Plain,
                    offset: args.offset,
                    limit: Some(args.limit.unwrap_or(16 * 1024).clamp(1, 64 * 1024)),
                    command_seq: Some(seq),
                    grep: args.grep.clone(),
                };
                let page = match fetch_page(
                    backend,
                    fetcher,
                    data_dir,
                    &rec,
                    &page_req,
                    from_remote,
                )
                .await
                {
                    Ok(p) => p,
                    Err(msg) => return Ok(ToolOutput::err(msg)),
                };
                build_page_result(
                    &rec,
                    TerminalReadMode::Commands,
                    from_remote,
                    page,
                    Some(matched),
                )
            } else if rec.has_shell_integration || !commands.is_empty() {
                TerminalReadResult {
                    id: rec.id.clone(),
                    href: rec.id.href(),
                    kind: rec.kind,
                    engine: rec.engine.clone(),
                    command: tools::secrets::redact(&rec.command).into_owned(),
                    cwd: rec.last_cwd.clone().unwrap_or_else(|| rec.cwd.clone()),
                    state: rec.state,
                    exit: rec.exit.clone(),
                    started_ms: rec.started_ms,
                    ended_ms: rec.ended_ms,
                    mode: TerminalReadMode::Commands,
                    has_shell_integration: rec.has_shell_integration,
                    from_remote_engine: from_remote,
                    partial_remote_offline: false,
                    text: None,
                    start: None,
                    end: None,
                    total_bytes: None,
                    eof: Some(true),
                    truncated_middle_bytes: rec.raw_truncated_bytes,
                    commands: Some(commands),
                    events: None,
                    notice: None,
                }
            } else {
                // Design §3.2: if no OSC 133 marks were present, note it and return the
                // input-event timeline summary instead.
                let (events, next_index, eof, offline) = match fetch_events(
                    backend,
                    fetcher,
                    data_dir,
                    &rec,
                    args.offset,
                    Some(args.limit.unwrap_or(100).clamp(1, 500)),
                    from_remote,
                )
                .await
                {
                    Ok(v) => v,
                    Err(msg) => return Ok(ToolOutput::err(msg)),
                };
                let notice = if offline {
                    format!(
                        "no OSC 133 marks recorded; owning engine {} is offline so input timeline is unavailable",
                        rec.engine
                    )
                } else {
                    "no OSC 133 shell integration marks were recorded; showing input-event timeline instead".to_owned()
                };
                TerminalReadResult {
                    id: rec.id.clone(),
                    href: rec.id.href(),
                    kind: rec.kind,
                    engine: rec.engine.clone(),
                    command: tools::secrets::redact(&rec.command).into_owned(),
                    cwd: rec.last_cwd.clone().unwrap_or_else(|| rec.cwd.clone()),
                    state: rec.state,
                    exit: rec.exit.clone(),
                    started_ms: rec.started_ms,
                    ended_ms: rec.ended_ms,
                    mode: TerminalReadMode::Commands,
                    has_shell_integration: false,
                    from_remote_engine: from_remote,
                    partial_remote_offline: offline,
                    text: None,
                    start: Some(args.offset.unwrap_or(0)),
                    end: Some(next_index),
                    total_bytes: None,
                    eof: Some(eof),
                    truncated_middle_bytes: rec.raw_truncated_bytes,
                    commands: Some(Vec::new()),
                    events: Some(events),
                    notice: Some(notice),
                }
            }
        }
        TerminalReadMode::Events => {
            let lim = args.limit.unwrap_or(100).clamp(1, 500);
            let (events, next_index, eof, offline) = match fetch_events(
                backend,
                fetcher,
                data_dir,
                &rec,
                args.offset,
                Some(lim),
                from_remote,
            )
            .await
            {
                Ok(v) => v,
                Err(msg) => return Ok(ToolOutput::err(msg)),
            };
            let notice = offline.then(|| {
                format!(
                    "owning engine {} is offline; events timeline is unavailable",
                    rec.engine
                )
            });
            TerminalReadResult {
                id: rec.id.clone(),
                href: rec.id.href(),
                kind: rec.kind,
                engine: rec.engine.clone(),
                command: tools::secrets::redact(&rec.command).into_owned(),
                cwd: rec.last_cwd.clone().unwrap_or_else(|| rec.cwd.clone()),
                state: rec.state,
                exit: rec.exit.clone(),
                started_ms: rec.started_ms,
                ended_ms: rec.ended_ms,
                mode: TerminalReadMode::Events,
                has_shell_integration: rec.has_shell_integration,
                from_remote_engine: from_remote,
                partial_remote_offline: offline,
                text: None,
                start: Some(args.offset.unwrap_or(0)),
                end: Some(next_index),
                total_bytes: None,
                eof: Some(eof),
                truncated_middle_bytes: rec.raw_truncated_bytes,
                commands: None,
                events: Some(events),
                notice,
            }
        }
    };

    let text = render_result(&result);
    Ok(ToolOutput {
        structured: serde_json::to_value(&result).ok(),
        ..ToolOutput::ok(text)
    })
}

async fn fetch_page(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    rec: &TerminalRecord,
    page_req: &TerminalReadPageReq,
    from_remote: bool,
) -> Result<TerminalReadPage, String> {
    if from_remote {
        let fwd = TerminalHistoryReadReq {
            id: rec.id.clone(),
            page: page_req.clone(),
            // Always enforce VisibilityScope::Agent on the owning engine too!
            agent_scope: true,
        };
        match fetcher.read_remote_page(&rec.engine, &fwd).await {
            Ok(page) => Ok(page),
            Err(RemoteFetchError::Offline(_)) => {
                let commands = backend
                    .terminal_commands(&rec.id, VisibilityScope::Agent)
                    .await
                    .unwrap_or_default();
                Ok(fallback_read_page_from_summary(rec, &commands, page_req))
            }
            Err(RemoteFetchError::Remote(msg)) => Err(msg),
        }
    } else {
        match backend
            .terminal_read_page(data_dir, &rec.id, page_req, VisibilityScope::Agent)
            .await
        {
            Ok(page) => Ok(page),
            Err(err) => {
                // If local file is missing but summary exists, surface the store error cleanly
                // unless it's a missing-command error.
                let msg = err.to_string();
                if msg.contains("not found") || page_req.command_seq.is_some() {
                    Err(msg)
                } else if !rec.plain_summary.is_empty() && page_req.stream == ReadStream::Plain {
                    let mut p = slice_text_page(
                        &rec.plain_summary,
                        page_req.offset,
                        page_req.limit,
                        page_req.grep.as_deref(),
                        rec.raw_truncated_bytes,
                    );
                    p.notice = Some(format!(
                        "local transcript unavailable ({msg}); showing summary"
                    ));
                    Ok(p)
                } else {
                    Err(msg)
                }
            }
        }
    }
}

async fn fetch_events(
    backend: &dyn TerminalStoreBackend,
    fetcher: &dyn TerminalRemoteFetcher,
    data_dir: &Path,
    rec: &TerminalRecord,
    after_index: Option<u64>,
    limit: Option<u32>,
    from_remote: bool,
) -> Result<(Vec<TerminalEvent>, u64, bool, bool), String> {
    if from_remote {
        match fetcher
            .read_remote_events(&rec.engine, &rec.id, after_index, limit, true)
            .await
        {
            Ok(resp) => Ok((
                resp.events,
                resp.next_index,
                resp.eof,
                resp.partial_remote_offline,
            )),
            Err(RemoteFetchError::Offline(_)) => {
                Ok((Vec::new(), after_index.unwrap_or(0), true, true))
            }
            Err(RemoteFetchError::Remote(msg)) => Err(msg),
        }
    } else {
        match backend
            .terminal_read_events(
                data_dir,
                &rec.id,
                after_index,
                limit,
                VisibilityScope::Agent,
            )
            .await
        {
            Ok((events, next_index, eof)) => Ok((events, next_index, eof, false)),
            Err(_) => Ok((Vec::new(), after_index.unwrap_or(0), true, false)),
        }
    }
}

fn build_page_result(
    rec: &TerminalRecord,
    mode: TerminalReadMode,
    from_remote: bool,
    page: TerminalReadPage,
    commands: Option<Vec<TerminalCommand>>,
) -> TerminalReadResult {
    TerminalReadResult {
        id: rec.id.clone(),
        href: rec.id.href(),
        kind: rec.kind,
        engine: rec.engine.clone(),
        command: tools::secrets::redact(&rec.command).into_owned(),
        cwd: rec.last_cwd.clone().unwrap_or_else(|| rec.cwd.clone()),
        state: rec.state,
        exit: rec.exit.clone(),
        started_ms: rec.started_ms,
        ended_ms: rec.ended_ms,
        mode,
        has_shell_integration: rec.has_shell_integration,
        from_remote_engine: from_remote,
        partial_remote_offline: page.partial_remote_offline,
        text: Some(page.text),
        start: Some(page.start),
        end: Some(page.end),
        total_bytes: Some(page.total_bytes),
        eof: Some(page.eof),
        truncated_middle_bytes: page.truncated_middle_bytes,
        commands,
        events: None,
        notice: page.notice,
    }
}

fn slice_from_line(text: &str, line_no: u32) -> Option<String> {
    let start_idx = line_no.saturating_sub(1) as usize;
    let lines: Vec<&str> = text.lines().collect();
    if start_idx >= lines.len() {
        return None;
    }
    Some(lines[start_idx..].join("\n"))
}

/// Human-readable model text for [`TerminalReadResult`].
pub fn render_result(res: &TerminalReadResult) -> String {
    let mut s = String::new();
    let mode = match res.mode {
        TerminalReadMode::Plain => "plain",
        TerminalReadMode::Commands => "commands",
        TerminalReadMode::Events => "events",
        TerminalReadMode::Raw => "raw",
    };
    let state = res.exit.as_deref().unwrap_or(res.state.as_str());
    let engine = if res.engine.is_empty() {
        "local"
    } else {
        res.engine.as_str()
    };
    let _ = writeln!(
        s,
        "[terminal_read {} · {} · engine={engine} · {state} · mode={mode}]",
        res.href,
        res.kind.as_str(),
    );
    let _ = writeln!(s, "command: {}", res.command);
    let _ = writeln!(s, "cwd: {}", res.cwd);
    if let Some(notice) = &res.notice {
        let _ = writeln!(s, "notice: {notice}");
    }
    if res.truncated_middle_bytes > 0 {
        let _ = writeln!(s, "truncated_middle_bytes: {}", res.truncated_middle_bytes);
    }
    if let Some(cmds) = &res.commands
        && !cmds.is_empty()
    {
        let _ = writeln!(s, "commands ({}):", cmds.len());
        for c in cmds {
            let cmd_text = c.command_text.as_deref().unwrap_or("<unknown>");
            let exit = c
                .exit_code
                .map_or_else(|| "-".to_owned(), |code| format!("exit {code}"));
            let cwd = c.cwd.as_deref().unwrap_or("");
            let _ = writeln!(
                s,
                "- #{} ({}#cmd-{}) [{exit}] {cwd}: {cmd_text}",
                c.seq, res.href, c.seq
            );
            if res.text.is_none() && !c.output_preview.is_empty() {
                let first_line = c.output_preview.lines().next().unwrap_or("");
                let _ = writeln!(s, "  preview: {first_line}");
            }
        }
    }
    if let Some(events) = &res.events {
        let _ = writeln!(s, "events ({}):", events.len());
        for ev in events {
            match ev {
                TerminalEvent::Input {
                    at_ms,
                    actor,
                    text,
                    keys,
                    suppressed_echo_off,
                    ..
                } => {
                    let who = match actor {
                        Actor::Owner => "owner".to_owned(),
                        Actor::Session { id, .. } => format!("session:{id}"),
                    };
                    if *suppressed_echo_off {
                        let _ = writeln!(s, "- @{at_ms} input [{who}]: [echo-off input redacted]");
                    } else {
                        let txt = text.as_deref().unwrap_or("").trim_end_matches('\n');
                        if keys.is_empty() {
                            let _ = writeln!(s, "- @{at_ms} input [{who}]: {txt}");
                        } else {
                            let _ = writeln!(s, "- @{at_ms} input [{who}]: {txt} keys={keys:?}");
                        }
                    }
                }
                TerminalEvent::Resize {
                    at_ms, rows, cols, ..
                } => {
                    let _ = writeln!(s, "- @{at_ms} resize {cols}x{rows}");
                }
                TerminalEvent::Cwd { at_ms, cwd, .. } => {
                    let _ = writeln!(s, "- @{at_ms} cwd {cwd}");
                }
                TerminalEvent::Mark {
                    at_ms,
                    kind,
                    exit_code,
                    ..
                } => {
                    let k = match kind {
                        OscMarkKind::Ready => "A/ready",
                        OscMarkKind::PromptEnd => "B/prompt_end",
                        OscMarkKind::Start => "C/start",
                        OscMarkKind::End => "D/end",
                    };
                    match exit_code {
                        Some(code) => {
                            let _ = writeln!(s, "- @{at_ms} mark {k} exit={code}");
                        }
                        None => {
                            let _ = writeln!(s, "- @{at_ms} mark {k}");
                        }
                    }
                }
                TerminalEvent::Exit { at_ms, exit, .. } => {
                    let _ = writeln!(s, "- @{at_ms} exit {exit}");
                }
            }
        }
    }
    if let Some(text) = &res.text {
        if let (Some(start), Some(end), Some(total)) = (res.start, res.end, res.total_bytes) {
            let eof = if res.eof.unwrap_or(false) { " eof" } else { "" };
            let _ = writeln!(s, "bytes {start}..{end}/{total}{eof}:");
        }
        s.push_str(text);
        if !text.ends_with('\n') && !text.is_empty() {
            s.push('\n');
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc_terminals::NoopRemoteFetcher;
    use crate::rpc_terminals::test_support::{FakeTerminalStore, sample_record};

    const ID_PRIV_OWNER: &str = "01JXYZ00000000000000000021";
    const ID_AGENT: &str = "01JXYZ00000000000000000022";
    const ID_UNMARKED: &str = "01JXYZ00000000000000000023";
    const ID_REMOTE: &str = "01JXYZ00000000000000000024";

    #[tokio::test]
    async fn enforces_agent_scope_refuses_cells_and_supports_all_modes_and_links() {
        let dir = crate::test_dir("terminal-read");
        let store = FakeTerminalStore::new("eng-local");
        let sess = SessionId::new();

        // 1. Private owner terminal (`agent_visible = false`).
        let priv_owner = sample_record(
            ID_PRIV_OWNER,
            TerminalKind::OwnerPty,
            "eng-local",
            None,
            Some("main"),
            false,
            1000,
        );
        store.insert(priv_owner, "top secret owner stuff", "", vec![], vec![]);

        // 2. Agent PTY with OSC 133 commands + events + multi-line output.
        let mut agent_rec = sample_record(
            ID_AGENT,
            TerminalKind::AgentPty,
            "eng-local",
            Some(sess),
            Some("j3"),
            true,
            2000,
        );
        agent_rec.has_shell_integration = true;
        agent_rec.command = "zsh".to_owned();
        let plain = "line one\nbuild ok\nerror: failed test\nline four\n";
        let cmd1 = TerminalCommand {
            id: "01JXYZ00000000000000000101".to_owned(),
            terminal_id: TerminalRecordId::parse(ID_AGENT).unwrap(),
            seq: 1,
            command_text: Some("cargo build".to_owned()),
            cwd: Some("/repo".to_owned()),
            exit_code: Some(0),
            started_ms: 2010,
            ended_ms: Some(2020),
            raw_start: 0,
            raw_end: Some(18),
            plain_start: 0,
            plain_end: Some(18),
            output_preview: "line one\nbuild ok\n".to_owned(),
        };
        let cmd2 = TerminalCommand {
            id: "01JXYZ00000000000000000102".to_owned(),
            terminal_id: TerminalRecordId::parse(ID_AGENT).unwrap(),
            seq: 2,
            command_text: Some("cargo test".to_owned()),
            cwd: Some("/repo".to_owned()),
            exit_code: Some(101),
            started_ms: 2030,
            ended_ms: Some(2050),
            raw_start: 18,
            raw_end: Some(plain.len() as u64),
            plain_start: 18,
            plain_end: Some(plain.len() as u64),
            output_preview: "error: failed test\nline four\n".to_owned(),
        };
        let evs = vec![
            TerminalEvent::Input {
                at_ms: 2005,
                actor: Actor::Session {
                    id: sess,
                    engine: "eng-local".into(),
                },
                text: Some("cargo build\n".into()),
                keys: vec![],
                suppressed_echo_off: false,
                raw_offset: 0,
            },
            TerminalEvent::Input {
                at_ms: 2025,
                actor: Actor::Owner,
                text: None,
                keys: vec![],
                suppressed_echo_off: true,
                raw_offset: 18,
            },
            TerminalEvent::Exit {
                at_ms: 2060,
                exit: "exited 0".into(),
                raw_offset: plain.len() as u64,
            },
        ];
        store.insert(
            agent_rec,
            plain,
            "\x1b[32mline one\x1b[0m\nbuild ok\nerror: failed test\nline four\n",
            vec![cmd1, cmd2],
            evs,
        );

        // 3. Unmarked terminal (no OSC 133).
        let unmarked = sample_record(
            ID_UNMARKED,
            TerminalKind::ShellJob,
            "eng-local",
            Some(sess),
            Some("j4"),
            true,
            3000,
        );
        store.insert(
            unmarked,
            "plain shell job output",
            "plain shell job output",
            vec![],
            vec![TerminalEvent::Input {
                at_ms: 3000,
                actor: Actor::Session {
                    id: sess,
                    engine: "eng-local".into(),
                },
                text: Some("echo hi".into()),
                keys: vec![],
                suppressed_echo_off: false,
                raw_offset: 0,
            }],
        );

        // 4. Remote offline terminal.
        let mut remote = sample_record(
            ID_REMOTE,
            TerminalKind::AgentPty,
            "eng-remote",
            Some(sess),
            Some("j5"),
            true,
            4000,
        );
        remote.plain_summary = "remote summary ok".to_owned();
        store.insert(remote, "", "", vec![], vec![]);

        // Private owner terminal MUST return exact `"terminal not found"`.
        let priv_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_PRIV_OWNER.into(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(priv_out.is_error);
        assert_eq!(priv_out.content, "terminal not found");

        // Cell kernel references MUST be refused with CELL_REFUSED.
        let cell_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: "cell:python-1".into(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(cell_out.is_error);
        assert_eq!(cell_out.content, tools::jobs::CELL_REFUSED);

        // Resolve via `theuth://terminals/<ulid>#cmd-2` in plain mode.
        let cmd2_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: format!("theuth://terminals/{ID_AGENT}#cmd-2"),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!cmd2_out.is_error, "{}", cmd2_out.content);
        let parsed: TerminalReadResult =
            serde_json::from_value(cmd2_out.structured.unwrap()).unwrap();
        assert_eq!(
            parsed.text.as_deref(),
            Some("error: failed test\nline four\n")
        );
        assert!(
            cmd2_out
                .content
                .contains(&format!("theuth://terminals/{ID_AGENT}"))
        );

        // Resolve via session job id (`j3`) with grep regex.
        let grep_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: "j3".into(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: Some("/^error:/".into()),
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!grep_out.is_error, "{}", grep_out.content);
        let parsed: TerminalReadResult =
            serde_json::from_value(grep_out.structured.unwrap()).unwrap();
        assert_eq!(parsed.text.as_deref(), Some("3: error: failed test\n"));

        // Mode = Raw.
        let raw_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_AGENT.into(),
                mode: TerminalReadMode::Raw,
                offset: Some(0),
                limit: Some(64),
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!raw_out.is_error);
        let parsed: TerminalReadResult =
            serde_json::from_value(raw_out.structured.unwrap()).unwrap();
        assert!(parsed.text.unwrap().contains("\x1b[32m"));

        // Mode = Commands (all).
        let cmds_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_AGENT.into(),
                mode: TerminalReadMode::Commands,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!cmds_out.is_error);
        let parsed: TerminalReadResult =
            serde_json::from_value(cmds_out.structured.unwrap()).unwrap();
        assert_eq!(parsed.commands.unwrap().len(), 2);

        // Mode = Commands on unmarked terminal falls back to events + notice.
        let unmarked_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_UNMARKED.into(),
                mode: TerminalReadMode::Commands,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!unmarked_out.is_error);
        let parsed: TerminalReadResult =
            serde_json::from_value(unmarked_out.structured.unwrap()).unwrap();
        assert!(!parsed.has_shell_integration);
        assert_eq!(parsed.events.unwrap().len(), 1);
        assert!(parsed.notice.unwrap().contains("no OSC 133"));

        // Mode = Events.
        let ev_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_AGENT.into(),
                mode: TerminalReadMode::Events,
                offset: Some(0),
                limit: Some(10),
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!ev_out.is_error);
        assert!(ev_out.content.contains("[echo-off input redacted]"));
        let parsed: TerminalReadResult =
            serde_json::from_value(ev_out.structured.unwrap()).unwrap();
        assert_eq!(parsed.events.unwrap().len(), 3);

        // Remote offline degrades cleanly with notice.
        let remote_out = execute(
            &store,
            &NoopRemoteFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_REMOTE.into(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(!remote_out.is_error);
        let parsed: TerminalReadResult =
            serde_json::from_value(remote_out.structured.unwrap()).unwrap();
        assert!(parsed.from_remote_engine);
        assert!(parsed.partial_remote_offline);
        assert_eq!(parsed.text.as_deref(), Some("remote summary ok"));
        assert!(parsed.notice.unwrap().contains("eng-remote is offline"));

        // Remote refusal (`RemoteFetchError::Remote`) MUST propagate as error and never fall back.
        struct RefusingFetcher;
        #[async_trait::async_trait]
        impl TerminalRemoteFetcher for RefusingFetcher {
            async fn read_remote_page(
                &self,
                _: &str,
                _: &TerminalHistoryReadReq,
            ) -> Result<TerminalReadPage, RemoteFetchError> {
                Err(RemoteFetchError::Remote("terminal not found".into()))
            }

            async fn read_remote_events(
                &self,
                _: &str,
                _: &TerminalRecordId,
                _: Option<u64>,
                _: Option<u32>,
                _: bool,
            ) -> Result<crate::rpc_terminals::TerminalHistoryEventsResp, RemoteFetchError>
            {
                Err(RemoteFetchError::Remote("terminal not found".into()))
            }

            async fn delete_remote(
                &self,
                _: &str,
                _: &TerminalRecordId,
            ) -> Result<bool, RemoteFetchError> {
                Err(RemoteFetchError::Remote("terminal not found".into()))
            }
        }

        let refused_plain = execute(
            &store,
            &RefusingFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_REMOTE.into(),
                mode: TerminalReadMode::Plain,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(refused_plain.is_error);
        assert_eq!(refused_plain.content, "terminal not found");

        let refused_events = execute(
            &store,
            &RefusingFetcher,
            dir.path(),
            TerminalReadArgs {
                id: ID_REMOTE.into(),
                mode: TerminalReadMode::Events,
                offset: None,
                limit: None,
                command_seq: None,
                grep: None,
            },
            sess,
        )
        .await
        .unwrap();
        assert!(refused_events.is_error);
        assert_eq!(refused_events.content, "terminal not found");
    }
}
