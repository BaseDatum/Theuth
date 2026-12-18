//! Long-running MCP tool execution: `ClientHandler` with `on_progress` /
//! `on_task_status`, cancellation (`notifications/cancelled`), per-server
//! progress-resetting timeouts, and SEP-2663 MCP Tasks (`io.modelcontextprotocol/tasks`)
//! polling and cancellation.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rmcp::ClientHandler;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, CancelTaskParams,
    CancelledNotification, CancelledNotificationParam, ClientCapabilities, ClientConfig,
    ClientRequest, CreateTaskResult, DetailedTask, ExtensionCapabilities, GetTaskParams,
    ProgressNotificationParam, ProgressToken, RequestId, ResourceUpdatedNotificationParam,
    ServerResult, TaskPayload, TaskStatusNotificationParams,
};
use rmcp::service::{
    NotificationContext, Peer, PeerRequestOptions, RoleClient, RunningService, ServiceError,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::ToolCx;

/// Default `tools/call` timeout when no progress notifications arrive (2 min).
pub(super) const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Default `tools/call` idle timeout once progress notifications arrive (10 min).
pub(super) const DEFAULT_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Default polling interval when a server creates an MCP task without `pollIntervalMs`.
const DEFAULT_TASK_POLL: Duration = Duration::from_millis(1000);
/// Minimum polling interval clamped from server `pollIntervalMs`.
const MIN_TASK_POLL: Duration = Duration::from_millis(20);
/// Maximum polling interval clamped from server `pollIntervalMs`.
const MAX_TASK_POLL: Duration = Duration::from_secs(10);
/// Bound on sending `tasks/cancel` when cancelling or timing out a task.
const TASK_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum number of unmatched progress tokens retained briefly in case a
/// notification races ahead of waiter registration.
const MAX_EARLY_TOKENS: usize = 64;
/// Maximum buffered progress updates per early token.
const MAX_EARLY_PER_TOKEN: usize = 32;

/// Resolved timeouts for one MCP `tools/call`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CallTimeouts {
    /// Timeout before any progress arrives (default 2 min, or server override).
    pub initial: Duration,
    /// Idle timeout reset on every progress notification (default 10 min, or server override).
    pub on_progress: Duration,
}

impl CallTimeouts {
    /// Compute call timeouts from a server's optional configured base timeout.
    ///
    /// When unconfigured, silent calls time out after 2 min and calls that
    /// report progress reset an idle 10 min timeout on each progress update.
    /// When configured in the server's MCP JSON, that base timeout governs both
    /// and still resets whenever progress arrives.
    pub fn for_server(base: Option<Duration>) -> Self {
        match base {
            Some(d) => Self {
                initial: d,
                on_progress: d,
            },
            None => Self {
                initial: DEFAULT_CALL_TIMEOUT,
                on_progress: DEFAULT_PROGRESS_TIMEOUT,
            },
        }
    }
}

/// One progress notification forwarded from [`McpClientHandler::on_progress`].
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ProgressUpdate {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

/// Bounded FIFO buffer for progress notifications that arrive before a call registers its waiter.
type EarlyProgressBuffer = (
    VecDeque<ProgressToken>,
    HashMap<ProgressToken, Vec<ProgressUpdate>>,
);

/// Shared router connecting [`McpClientHandler`] notifications to in-flight tool calls.
#[derive(Default)]
pub(super) struct ProgressHub {
    call_waiters: Mutex<HashMap<ProgressToken, mpsc::UnboundedSender<ProgressUpdate>>>,
    early_progress: Mutex<EarlyProgressBuffer>,
    task_waiters: Mutex<HashMap<String, mpsc::UnboundedSender<DetailedTask>>>,
}

impl ProgressHub {
    fn deliver_progress(&self, token: ProgressToken, update: ProgressUpdate) {
        if let Some(tx) = self.call_waiters.lock().get(&token).cloned() {
            let _ = tx.send(update);
            return;
        }
        let mut early = self.early_progress.lock();
        if !early.1.contains_key(&token) {
            if early.0.len() >= MAX_EARLY_TOKENS
                && let Some(oldest) = early.0.pop_front()
            {
                early.1.remove(&oldest);
            }
            early.0.push_back(token.clone());
        }
        let buf = early.1.entry(token).or_default();
        if buf.len() < MAX_EARLY_PER_TOKEN {
            buf.push(update);
        }
    }

    fn deliver_task(&self, task: DetailedTask) {
        if let Some(tx) = self.task_waiters.lock().get(&task.task.task_id).cloned() {
            let _ = tx.send(task);
        }
    }

    fn subscribe_call(
        self: &Arc<Self>,
        token: ProgressToken,
    ) -> (mpsc::UnboundedReceiver<ProgressUpdate>, CallSubGuard) {
        let (tx, rx) = mpsc::unbounded_channel();
        // Register waiter first, then drain any buffered early notifications.
        self.call_waiters.lock().insert(token.clone(), tx.clone());
        let buffered = {
            let mut early = self.early_progress.lock();
            early.1.remove(&token)
        };
        if let Some(updates) = buffered {
            for u in updates {
                let _ = tx.send(u);
            }
        }
        (
            rx,
            CallSubGuard {
                hub: Arc::clone(self),
                token,
            },
        )
    }

    fn subscribe_task(
        self: &Arc<Self>,
        task_id: String,
    ) -> (mpsc::UnboundedReceiver<DetailedTask>, TaskSubGuard) {
        let (tx, rx) = mpsc::unbounded_channel();
        self.task_waiters.lock().insert(task_id.clone(), tx);
        (
            rx,
            TaskSubGuard {
                hub: Arc::clone(self),
                task_id,
            },
        )
    }
}

struct CallSubGuard {
    hub: Arc<ProgressHub>,
    token: ProgressToken,
}

impl Drop for CallSubGuard {
    fn drop(&mut self) {
        self.hub.call_waiters.lock().remove(&self.token);
        self.hub.early_progress.lock().1.remove(&self.token);
    }
}

struct TaskSubGuard {
    hub: Arc<ProgressHub>,
    task_id: String,
}

impl Drop for TaskSubGuard {
    fn drop(&mut self) {
        self.hub.task_waiters.lock().remove(&self.task_id);
    }
}

/// Sends `notifications/cancelled` if an in-flight `tools/call` future is dropped
/// before completing or explicitly cancelling.
struct CancelOnDrop {
    peer: Peer<RoleClient>,
    id: RequestId,
    armed: bool,
}

impl CancelOnDrop {
    fn new(peer: Peer<RoleClient>, id: RequestId) -> Self {
        Self {
            peer,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let peer = self.peer.clone();
        let id = self.id.clone();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                let _ = peer
                    .send_notification(
                        CancelledNotification::new(CancelledNotificationParam::new(
                            Some(id),
                            Some("request dropped".into()),
                        ))
                        .into(),
                    )
                    .await;
            });
        }
    }
}

/// MCP client handler for one connected server: advertises the Tasks extension
/// (`io.modelcontextprotocol/tasks`) and the MCP Apps extension
/// (`io.modelcontextprotocol/ui`, SEP-1865), forwards `notifications/progress` and
/// `notifications/tasks` to in-flight calls and tracing, and invalidates cached
/// `ui://` resources on `notifications/resources/list_changed` / `updated`.
#[derive(Clone)]
pub(super) struct McpClientHandler {
    server: String,
    hub: Arc<ProgressHub>,
    app_cache: Option<Arc<super::apps::McpAppResourceCache>>,
}

impl McpClientHandler {
    pub fn new(server: String) -> Self {
        Self {
            server,
            hub: Arc::new(ProgressHub::default()),
            app_cache: None,
        }
    }

    pub fn with_app_cache(
        server: String,
        app_cache: Option<Arc<super::apps::McpAppResourceCache>>,
    ) -> Self {
        Self {
            server,
            hub: Arc::new(ProgressHub::default()),
            app_cache,
        }
    }

    pub fn hub(&self) -> &Arc<ProgressHub> {
        &self.hub
    }
}

impl ClientHandler for McpClientHandler {
    fn get_info(&self) -> ClientConfig {
        let mut cfg = ClientConfig::default();
        let mut extensions = ExtensionCapabilities::new();
        let mut ui_settings = rmcp::model::JsonObject::new();
        ui_settings.insert(
            "mimeTypes".to_owned(),
            serde_json::json!([super::apps::MCP_APP_MIME_TYPE]),
        );
        extensions.insert(super::apps::MCP_APPS_EXTENSION_ID.to_owned(), ui_settings);
        // `enable_tasks()` inserts into `extensions`, so call it after `enable_extensions_with`
        // so both `io.modelcontextprotocol/ui` and `io.modelcontextprotocol/tasks` are advertised.
        cfg.capabilities = ClientCapabilities::builder()
            .enable_extensions_with(extensions)
            .enable_tasks()
            .build();
        cfg
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(cache) = &self.app_cache {
            tracing::debug!(
                server = %self.server,
                "mcp notifications/resources/list_changed: invalidating ui:// cache"
            );
            cache.invalidate_server(&self.server);
        }
    }

    async fn on_resource_updated(
        &self,
        params: ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        if let Some(cache) = &self.app_cache {
            tracing::debug!(
                server = %self.server,
                uri = %params.uri,
                "mcp notifications/resources/updated: invalidating ui:// cache entry"
            );
            cache.invalidate_uri(&self.server, &params.uri);
        }
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        tracing::debug!(
            server = %self.server,
            token = ?params.progress_token,
            progress = params.progress,
            total = ?params.total,
            message = ?params.message,
            "mcp notifications/progress"
        );
        self.hub.deliver_progress(
            params.progress_token,
            ProgressUpdate {
                progress: params.progress,
                total: params.total,
                message: params.message,
            },
        );
    }

    async fn on_task_status(
        &self,
        params: TaskStatusNotificationParams,
        _context: NotificationContext<RoleClient>,
    ) {
        tracing::info!(
            server = %self.server,
            task_id = %params.task.task.task_id,
            status = ?params.task.task.status,
            message = ?params.task.task.status_message,
            "mcp notifications/tasks"
        );
        self.hub.deliver_task(params.task);
    }
}

/// Format one progress notification for trace output.
fn format_progress(u: &ProgressUpdate) -> String {
    let pct = match u.total {
        Some(total) if total > 0.0 => format!("{}/{}", u.progress, total),
        _ => format!("{}", u.progress),
    };
    match u.message.as_deref() {
        Some(msg) if !msg.is_empty() => format!("{pct}: {msg}"),
        _ => pct,
    }
}

/// Execute `tools/call` on `service` with:
/// - `notifications/progress` forwarding and progress-resetting timeout,
/// - cancellation via `notifications/cancelled` when `cx.cancel` fires,
/// - SEP-2663 `io.modelcontextprotocol/tasks` polling (`tasks/get`) and `tasks/cancel`.
pub(super) async fn call_tool(
    service: &RunningService<RoleClient, McpClientHandler>,
    server: &str,
    params: CallToolRequestParams,
    timeouts: CallTimeouts,
    cx: &ToolCx,
) -> anyhow::Result<CallToolResult> {
    if cx.cancel.is_cancelled() {
        anyhow::bail!("cancelled");
    }
    let tool = params.name.to_string();
    let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
    let mut handle = service
        .peer()
        .send_request_with_option(request, PeerRequestOptions::no_options())
        .await?;
    let mut drop_guard = CancelOnDrop::new(handle.peer.clone(), handle.id.clone());
    let (mut progress_rx, _sub_guard) = service
        .service()
        .hub()
        .subscribe_call(handle.progress_token.clone());

    let mut saw_progress = false;
    let sleep = tokio::time::sleep(timeouts.initial);
    tokio::pin!(sleep);

    let server_result = loop {
        tokio::select! {
            biased;
            () = cx.cancel.cancelled() => {
                drop_guard.disarm();
                let _ = handle.cancel(Some("cancelled by user".into())).await;
                anyhow::bail!("cancelled");
            }
            resp = &mut handle.rx => {
                drop_guard.disarm();
                let resp = resp.map_err(|_| ServiceError::TransportClosed)??;
                break resp;
            }
            Some(update) = progress_rx.recv() => {
                saw_progress = true;
                sleep.as_mut().reset(Instant::now() + timeouts.on_progress);
                tracing::info!(
                    server = %server,
                    tool = %tool,
                    session = %cx.session,
                    call_id = %cx.call_id,
                    progress = update.progress,
                    total = ?update.total,
                    message = ?update.message,
                    summary = %format_progress(&update),
                    "mcp tool progress"
                );
            }
            () = &mut sleep => {
                drop_guard.disarm();
                let _ = handle.cancel(Some("request timeout".into())).await;
                let limit = if saw_progress {
                    timeouts.on_progress
                } else {
                    timeouts.initial
                };
                let what = if saw_progress { "progress" } else { "response" };
                anyhow::bail!(
                    "timed out after {}s waiting for {what}",
                    limit.as_secs_f64()
                );
            }
        }
    };

    match server_result {
        ServerResult::CallToolResult(result) => Ok(result),
        ServerResult::CreateTaskResult(created) => {
            poll_task(service, server, &tool, created, timeouts, cx).await
        }
        ServerResult::InputRequiredResult(_) => {
            anyhow::bail!(
                "server requested interactive input (input_required), which is not supported"
            )
        }
        _ => Err(ServiceError::UnexpectedResponse.into()),
    }
}

/// Drive a SEP-2663 task created by `tools/call` to completion via `tasks/get`,
/// waking early on `notifications/tasks` and calling `tasks/cancel` on cancel or timeout.
async fn poll_task(
    service: &RunningService<RoleClient, McpClientHandler>,
    server: &str,
    tool: &str,
    created: CreateTaskResult,
    timeouts: CallTimeouts,
    cx: &ToolCx,
) -> anyhow::Result<CallToolResult> {
    let task_id = created.task.task_id.clone();
    tracing::info!(
        server = %server,
        tool = %tool,
        session = %cx.session,
        call_id = %cx.call_id,
        task_id = %task_id,
        status = ?created.task.status,
        poll_interval_ms = ?created.task.poll_interval_ms,
        ttl_ms = ?created.task.ttl_ms,
        "mcp task started"
    );

    let (mut push_rx, _sub_guard) = service.service().hub().subscribe_task(task_id.clone());
    let mut poll_interval = task_poll_interval(created.task.poll_interval_ms);
    let mut last_updated = created.task.last_updated_at.clone();
    let mut last_message = created.task.status_message.clone();
    let mut immediate = created.task.status.is_terminal();

    let stall_sleep = tokio::time::sleep(timeouts.on_progress);
    tokio::pin!(stall_sleep);

    loop {
        if !immediate {
            let next_poll = tokio::time::sleep(poll_interval);
            tokio::pin!(next_poll);
            tokio::select! {
                biased;
                () = cx.cancel.cancelled() => {
                    cancel_task_best_effort(service.peer(), &task_id).await;
                    anyhow::bail!("cancelled");
                }
                () = &mut stall_sleep => {
                    cancel_task_best_effort(service.peer(), &task_id).await;
                    anyhow::bail!(
                        "MCP task {task_id} timed out after {}s without progress",
                        timeouts.on_progress.as_secs_f64()
                    );
                }
                Some(pushed) = push_rx.recv() => {
                    if let Some(done) = handle_detailed_task(
                        service.peer(),
                        server,
                        tool,
                        cx,
                        pushed,
                        &mut poll_interval,
                        &mut last_updated,
                        &mut last_message,
                        &mut stall_sleep,
                        timeouts.on_progress,
                    ).await? {
                        return Ok(done);
                    }
                    continue;
                }
                () = &mut next_poll => {}
            }
        }
        immediate = false;

        let got = tokio::select! {
            biased;
            () = cx.cancel.cancelled() => {
                cancel_task_best_effort(service.peer(), &task_id).await;
                anyhow::bail!("cancelled");
            }
            () = &mut stall_sleep => {
                cancel_task_best_effort(service.peer(), &task_id).await;
                anyhow::bail!(
                    "MCP task {task_id} timed out after {}s without progress",
                    timeouts.on_progress.as_secs_f64()
                );
            }
            res = service.peer().get_task(GetTaskParams::new(task_id.clone())) => res?,
        };

        if let Some(done) = handle_detailed_task(
            service.peer(),
            server,
            tool,
            cx,
            got.task,
            &mut poll_interval,
            &mut last_updated,
            &mut last_message,
            &mut stall_sleep,
            timeouts.on_progress,
        )
        .await?
        {
            return Ok(done);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_detailed_task(
    peer: &Peer<RoleClient>,
    server: &str,
    tool: &str,
    cx: &ToolCx,
    detailed: DetailedTask,
    poll_interval: &mut Duration,
    last_updated: &mut String,
    last_message: &mut Option<String>,
    stall_sleep: &mut std::pin::Pin<&mut tokio::time::Sleep>,
    stall_timeout: Duration,
) -> anyhow::Result<Option<CallToolResult>> {
    let task_id = detailed.task.task_id.clone();
    if let Some(ms) = detailed.task.poll_interval_ms {
        *poll_interval = task_poll_interval(Some(ms));
    }
    let progressed = detailed.task.last_updated_at != *last_updated
        || detailed.task.status_message != *last_message;
    if progressed {
        *last_updated = detailed.task.last_updated_at.clone();
        *last_message = detailed.task.status_message.clone();
        stall_sleep.as_mut().reset(Instant::now() + stall_timeout);
        tracing::info!(
            server = %server,
            tool = %tool,
            session = %cx.session,
            call_id = %cx.call_id,
            task_id = %task_id,
            status = ?detailed.task.status,
            message = ?detailed.task.status_message,
            "mcp task progress"
        );
    }

    match detailed.payload {
        TaskPayload::Working => Ok(None),
        TaskPayload::Completed { result } => {
            let parsed: CallToolResult =
                serde_json::from_value(Value::Object(result)).map_err(|e| {
                    anyhow::anyhow!("MCP task {task_id} returned invalid CallToolResult: {e}")
                })?;
            Ok(Some(parsed))
        }
        TaskPayload::Failed { error } => {
            let msg = error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| Value::Object(error).to_string());
            anyhow::bail!("MCP task {task_id} failed: {msg}");
        }
        TaskPayload::Cancelled => {
            anyhow::bail!("MCP task {task_id} was cancelled");
        }
        TaskPayload::InputRequired { .. } => {
            cancel_task_best_effort(peer, &task_id).await;
            anyhow::bail!("MCP task {task_id} requires interactive input (not supported)");
        }
        other => {
            anyhow::bail!("MCP task {task_id} entered unsupported state: {other:?}");
        }
    }
}

fn task_poll_interval(poll_interval_ms: Option<u64>) -> Duration {
    poll_interval_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_TASK_POLL)
        .clamp(MIN_TASK_POLL, MAX_TASK_POLL)
}

async fn cancel_task_best_effort(peer: &Peer<RoleClient>, task_id: &str) {
    let _ = tokio::time::timeout(
        TASK_CANCEL_TIMEOUT,
        peer.cancel_task(CancelTaskParams::new(task_id.to_owned())),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use rmcp::model::{
        CallToolResponse, ContentBlock, CreateTaskResult, DetailedTask, GetTaskResult,
        ListToolsResult, ProgressNotificationParam, ServerCapabilities, ServerConfig, Task,
        TaskStatus,
    };
    use rmcp::service::{NotificationContext, RequestContext, RoleServer, ServiceExt};
    use rmcp::{ErrorData, ServerHandler};
    use tokio::sync::Notify;

    use super::*;
    use crate::resources::SessionResources;

    fn test_cx(dir: &std::path::Path) -> ToolCx {
        ToolCx {
            session: runtime::SessionId::new(),
            call_id: "call-1".into(),
            quiet: false,
            resources: SessionResources::durable_arc(dir),
            cancel: tokio_util::sync::CancellationToken::new(),
            promote_after: None,
        }
    }

    #[derive(Clone)]
    enum Mode {
        /// Sends `ticks` progress notifications spaced by `interval`, then returns.
        ProgressTicks { ticks: usize, interval: Duration },
        /// Sleeps forever until cancelled.
        Hang,
        /// Returns a task that completes after `polls_until_done` `tasks/get` calls.
        Task {
            polls_until_done: usize,
            poll_interval_ms: u64,
        },
        /// Returns a task that never completes (for testing `tasks/cancel`).
        TaskHang { poll_interval_ms: u64 },
    }

    #[derive(Clone)]
    struct MockServer {
        mode: Mode,
        cancelled_requests: Arc<AtomicUsize>,
        cancelled_notify: Arc<Notify>,
        task_polls: Arc<AtomicUsize>,
        task_cancelled: Arc<AtomicBool>,
        task_cancel_notify: Arc<Notify>,
    }

    impl MockServer {
        fn new(mode: Mode) -> Self {
            Self {
                mode,
                cancelled_requests: Arc::new(AtomicUsize::new(0)),
                cancelled_notify: Arc::new(Notify::new()),
                task_polls: Arc::new(AtomicUsize::new(0)),
                task_cancelled: Arc::new(AtomicBool::new(false)),
                task_cancel_notify: Arc::new(Notify::new()),
            }
        }
    }

    impl ServerHandler for MockServer {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(
                ServerCapabilities::builder()
                    .enable_tools()
                    .enable_tasks()
                    .build(),
            )
        }

        async fn list_tools(
            &self,
            _request: Option<rmcp::model::PaginatedRequestParams>,
            _context: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            Ok(ListToolsResult::with_all_items(Vec::new()))
        }

        async fn on_cancelled(
            &self,
            _notification: CancelledNotificationParam,
            _context: NotificationContext<RoleServer>,
        ) {
            self.cancelled_requests.fetch_add(1, Ordering::SeqCst);
            self.cancelled_notify.notify_waiters();
        }

        async fn call_tool(
            &self,
            _req: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            match &self.mode {
                Mode::ProgressTicks { ticks, interval } => {
                    let token = context.meta.get_progress_token();
                    for i in 1..=*ticks {
                        tokio::time::sleep(*interval).await;
                        if let Some(tok) = token.clone() {
                            let _ = context
                                .peer
                                .notify_progress(
                                    ProgressNotificationParam::new(tok, i as f64)
                                        .with_total(*ticks as f64)
                                        .with_message(format!("step {i}")),
                                )
                                .await;
                        }
                    }
                    tokio::time::sleep(*interval).await;
                    Ok(CallToolResult::success(vec![ContentBlock::text("done")]).into())
                }
                Mode::Hang => {
                    tokio::select! {
                        () = context.ct.cancelled() => {
                            Err(ErrorData::internal_error("cancelled", None))
                        }
                        () = tokio::time::sleep(Duration::from_secs(60)) => {
                            Ok(CallToolResult::success(vec![ContentBlock::text("late")]).into())
                        }
                    }
                }
                Mode::Task {
                    poll_interval_ms, ..
                }
                | Mode::TaskHang { poll_interval_ms } => {
                    let task = Task::new(
                        "task-42",
                        TaskStatus::Working,
                        "2026-12-04T00:00:00Z",
                        "2026-12-04T00:00:00Z",
                    )
                    .with_poll_interval_ms(*poll_interval_ms);
                    Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
                }
            }
        }

        async fn get_task(
            &self,
            request: GetTaskParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<GetTaskResult, ErrorData> {
            let n = self.task_polls.fetch_add(1, Ordering::SeqCst) + 1;
            match &self.mode {
                Mode::Task {
                    polls_until_done,
                    poll_interval_ms,
                } => {
                    let task = Task::new(
                        request.task_id,
                        TaskStatus::Working,
                        "2026-12-04T00:00:00Z",
                        format!("2026-12-04T00:00:{n:02}Z"),
                    )
                    .with_poll_interval_ms(*poll_interval_ms)
                    .with_status_message(format!("poll {n}"));
                    let detailed = if n >= *polls_until_done {
                        let result =
                            CallToolResult::success(vec![ContentBlock::text("task-complete")]);
                        let obj = serde_json::to_value(result)
                            .unwrap()
                            .as_object()
                            .unwrap()
                            .clone();
                        DetailedTask::new(task, TaskPayload::Completed { result: obj })
                    } else {
                        DetailedTask::new(task, TaskPayload::Working)
                    };
                    Ok(GetTaskResult::new(detailed))
                }
                Mode::TaskHang { poll_interval_ms } => {
                    let task = Task::new(
                        request.task_id,
                        TaskStatus::Working,
                        "2026-12-04T00:00:00Z",
                        "2026-12-04T00:00:00Z",
                    )
                    .with_poll_interval_ms(*poll_interval_ms);
                    Ok(GetTaskResult::new(DetailedTask::new(
                        task,
                        TaskPayload::Working,
                    )))
                }
                _ => Err(ErrorData::internal_error("unexpected get_task", None)),
            }
        }

        async fn cancel_task(
            &self,
            _request: CancelTaskParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<(), ErrorData> {
            self.task_cancelled.store(true, Ordering::SeqCst);
            self.task_cancel_notify.notify_waiters();
            Ok(())
        }
    }

    async fn connect_pair(
        server: MockServer,
    ) -> (
        RunningService<RoleClient, McpClientHandler>,
        tokio::task::JoinHandle<()>,
    ) {
        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            if let Ok(running) = server.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let client = McpClientHandler::new("mock".into())
            .serve(client_io)
            .await
            .unwrap();
        (client, server_task)
    }

    #[test]
    fn default_timeouts_are_2min_without_progress_and_10min_with_progress() {
        let default = CallTimeouts::for_server(None);
        assert_eq!(default.initial, Duration::from_secs(120));
        assert_eq!(default.on_progress, Duration::from_secs(600));

        let custom = CallTimeouts::for_server(Some(Duration::from_secs(45)));
        assert_eq!(custom.initial, Duration::from_secs(45));
        assert_eq!(custom.on_progress, Duration::from_secs(45));
    }

    #[tokio::test]
    async fn progress_resets_timeout_so_long_call_succeeds() {
        let dir = crate::test_dir("mcp-progress-reset");
        let server = MockServer::new(Mode::ProgressTicks {
            ticks: 4,
            interval: Duration::from_millis(60),
        });
        let (client, server_task) = connect_pair(server).await;
        // Total runtime ~300ms > initial 140ms, but every progress tick resets the 140ms timer.
        let timeouts = CallTimeouts {
            initial: Duration::from_millis(140),
            on_progress: Duration::from_millis(140),
        };
        let cx = test_cx(dir.path());
        let res = call_tool(
            &client,
            "mock",
            CallToolRequestParams::new("render"),
            timeouts,
            &cx,
        )
        .await
        .expect("call with periodic progress must not time out");
        assert_eq!(res.content.len(), 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn silent_call_times_out_and_sends_cancelled_notification() {
        let dir = crate::test_dir("mcp-timeout");
        let server = MockServer::new(Mode::Hang);
        let cancelled = Arc::clone(&server.cancelled_requests);
        let notify = Arc::clone(&server.cancelled_notify);
        let (client, server_task) = connect_pair(server).await;
        let timeouts = CallTimeouts {
            initial: Duration::from_millis(80),
            on_progress: Duration::from_millis(80),
        };
        let cx = test_cx(dir.path());
        let err = call_tool(
            &client,
            "mock",
            CallToolRequestParams::new("slow"),
            timeouts,
            &cx,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        // Server receives notifications/cancelled.
        if cancelled.load(Ordering::SeqCst) == 0 {
            let _ = tokio::time::timeout(Duration::from_secs(2), notify.notified()).await;
        }
        assert!(cancelled.load(Ordering::SeqCst) >= 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn cancel_token_sends_cancelled_notification() {
        let dir = crate::test_dir("mcp-cancel");
        let server = MockServer::new(Mode::Hang);
        let cancelled = Arc::clone(&server.cancelled_requests);
        let notify = Arc::clone(&server.cancelled_notify);
        let (client, server_task) = connect_pair(server).await;
        let cx = test_cx(dir.path());
        let cancel = cx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            cancel.cancel();
        });
        let err = call_tool(
            &client,
            "mock",
            CallToolRequestParams::new("slow"),
            CallTimeouts::for_server(None),
            &cx,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        if cancelled.load(Ordering::SeqCst) == 0 {
            let _ = tokio::time::timeout(Duration::from_secs(2), notify.notified()).await;
        }
        assert!(cancelled.load(Ordering::SeqCst) >= 1);
        server_task.abort();
    }

    #[tokio::test]
    async fn mcp_task_polls_until_completed() {
        let dir = crate::test_dir("mcp-task-ok");
        let server = MockServer::new(Mode::Task {
            polls_until_done: 3,
            poll_interval_ms: 20,
        });
        let polls = Arc::clone(&server.task_polls);
        let (client, server_task) = connect_pair(server).await;
        let cx = test_cx(dir.path());
        let res = call_tool(
            &client,
            "mock",
            CallToolRequestParams::new("gen_video"),
            CallTimeouts::for_server(None),
            &cx,
        )
        .await
        .unwrap();
        assert_eq!(polls.load(Ordering::SeqCst), 3);
        let text = match &res.content[0] {
            ContentBlock::Text(t) => t.text.as_str(),
            other => panic!("unexpected block: {other:?}"),
        };
        assert_eq!(text, "task-complete");
        server_task.abort();
    }

    #[tokio::test]
    async fn mcp_task_cancellation_calls_tasks_cancel() {
        let dir = crate::test_dir("mcp-task-cancel");
        let server = MockServer::new(Mode::TaskHang {
            poll_interval_ms: 25,
        });
        let task_cancelled = Arc::clone(&server.task_cancelled);
        let notify = Arc::clone(&server.task_cancel_notify);
        let (client, server_task) = connect_pair(server).await;
        let cx = test_cx(dir.path());
        let cancel = cx.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            cancel.cancel();
        });
        let err = call_tool(
            &client,
            "mock",
            CallToolRequestParams::new("gen_video"),
            CallTimeouts::for_server(None),
            &cx,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        if !task_cancelled.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(Duration::from_secs(2), notify.notified()).await;
        }
        assert!(task_cancelled.load(Ordering::SeqCst));
        server_task.abort();
    }

    #[test]
    fn client_advertises_ui_and_tasks_extensions() {
        let handler = McpClientHandler::new("demo".into());
        let info = handler.get_info();
        assert!(info.capabilities.supports_tasks());
        let json = serde_json::to_value(&info.capabilities).unwrap();
        assert_eq!(
            json["extensions"][super::super::apps::MCP_APPS_EXTENSION_ID]["mimeTypes"],
            serde_json::json!([super::super::apps::MCP_APP_MIME_TYPE])
        );
        assert!(json["extensions"][rmcp::model::TASKS_EXTENSION_ID].is_object());
    }
}
