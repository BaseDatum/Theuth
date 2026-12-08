//! Dispatch-level regression tests for secret placeholder handling on task-board tools
//! and backslash-escaped placeholders through `ToolRegistry::invoke`.

use std::sync::Arc;
use std::time::Duration;

use runtime::{Plugin as _, SessionId};
use serde_json::json;
use tasks::project_tools::{
    ProjectCreateTool, ProjectDeleteTool, ProjectListTool, ProjectUpdateTool,
};
use tasks::tools::{
    DecideTool, EscalateTool, TaskCheckoutTool, TaskCreateTool, TaskEventsTool, TaskGetTool,
    TaskInboxTool, TaskListTool, TaskMoveHomeTool, TaskMoveTool, TaskNoteTool, TaskPlaceTool,
    TaskReassignTool, TaskUpdateTool, TaskWaitingOnUserTool,
};
use tasks::{DeskRouter, GetTask, RegisterDeskRouter, Task, TaskId, TasksPlugin, Wake};
use tools::{Invoke, RegisterTool, Risk, Tool, ToolCall, ToolCx, ToolOutput};

/// Minimal `DeskRouter` that registers one test session as an owner chat so
/// `CallerOf` resolves it positively to `"user"` without loosening fail-closed
/// resolution for unregistered sessions.
struct OwnerChatRouter(String);

#[async_trait::async_trait]
impl DeskRouter for OwnerChatRouter {
    fn desk_for(&self, _: &str) -> Option<String> {
        None
    }

    async fn deliver(&self, _: &str, _: &Wake, _: Option<&Task>) -> anyhow::Result<()> {
        Ok(())
    }

    async fn is_owner_chat(&self, session: &str) -> Option<bool> {
        Some(session == self.0)
    }
}

/// Minimal `CONSUMES_SECRETS = true` tool to verify global escape vs expansion through dispatch.
struct EchoSecretTool;

#[async_trait::async_trait]
impl Tool for EchoSecretTool {
    const NAME: &'static str = "echo_secret";
    const RISK: Risk = Risk::ReadOnly;
    type Args = serde_json::Value;

    fn description(&self) -> String {
        String::new()
    }

    async fn call(&self, args: Self::Args, _: ToolCx) -> anyhow::Result<ToolOutput> {
        let text = args["text"].as_str().unwrap_or_default().to_owned();
        // Return a marker proving whether expansion actually occurred before output scrubbing.
        let saw_known = text.contains("super-secret-token-value-1234");
        Ok(ToolOutput::ok(format!("saw_known={saw_known}|text={text}")))
    }
}

#[tokio::test]
async fn task_tools_store_placeholders_verbatim_through_registry_dispatch() {
    // Every task-board / project-board tool opts out of secret expansion.
    const {
        assert!(!TaskCreateTool::CONSUMES_SECRETS);
        assert!(!TaskUpdateTool::CONSUMES_SECRETS);
        assert!(!TaskNoteTool::CONSUMES_SECRETS);
        assert!(!TaskMoveTool::CONSUMES_SECRETS);
        assert!(!TaskReassignTool::CONSUMES_SECRETS);
        assert!(!TaskPlaceTool::CONSUMES_SECRETS);
        assert!(!EscalateTool::CONSUMES_SECRETS);
        assert!(!DecideTool::CONSUMES_SECRETS);
        assert!(!TaskInboxTool::CONSUMES_SECRETS);
        assert!(!TaskListTool::CONSUMES_SECRETS);
        assert!(!TaskGetTool::CONSUMES_SECRETS);
        assert!(!TaskEventsTool::CONSUMES_SECRETS);
        assert!(!TaskWaitingOnUserTool::CONSUMES_SECRETS);
        assert!(!TaskCheckoutTool::CONSUMES_SECRETS);
        assert!(!TaskMoveHomeTool::CONSUMES_SECRETS);
        assert!(!ProjectListTool::CONSUMES_SECRETS);
        assert!(!ProjectCreateTool::CONSUMES_SECRETS);
        assert!(!ProjectUpdateTool::CONSUMES_SECRETS);
        assert!(!ProjectDeleteTool::CONSUMES_SECRETS);
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg = figment::Figment::new()
        .merge(("tools.approvals", false))
        .merge(("tools.login_path", false));
    let rt = runtime::Runtime::new(cfg, dir.path().to_path_buf());

    // Install a real Vault + Hook into the process-global tools::secrets dispatcher hook.
    let vault = Arc::new(
        secrets::Vault::open(dir.path(), secrets::KeyStore::File)
            .await
            .unwrap(),
    );
    vault
        .set("KNOWN", "super-secret-token-value-1234", None, "user")
        .await
        .unwrap();
    let externals = Arc::new(secrets::external::Externals::new(
        rt.clone(),
        Duration::from_secs(5),
    ));
    let hook = Arc::new(secrets::external::Hook::new(
        vault,
        externals,
        Duration::from_secs(5),
    ));
    tools::secrets::install(hook);

    // Boot real ToolRegistry and TasksPlugin (real Tasks actor).
    tools::declare_wire(&rt).await.unwrap();
    let reg = tools::registry::start(&rt).await.unwrap();
    Box::new(TasksPlugin).start(&rt).await.unwrap();
    tasks::tools::register(&reg).await;
    let _ = reg.ask(RegisterTool(Arc::new(EchoSecretTool))).await;
    let tasks_actor = tasks::actor().expect("TasksPlugin registered tasks actor");

    let session = SessionId::new();
    tasks_actor
        .ask(RegisterDeskRouter(Arc::new(OwnerChatRouter(
            session.to_string(),
        ))))
        .await
        .unwrap();
    let invoke = |id: &str, name: &str, args: serde_json::Value| {
        let reg = reg.clone();
        let call = ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            session,
            quiet: false,
        };
        async move { reg.ask(Invoke(call)).await.unwrap() }
    };

    // 1. task_create with unknown AND known placeholders in brief & done_when -> stored verbatim.
    let create_brief = concat!(
        "Document syntax `{{",
        "secret:MISSING}}` and real ref `{{",
        "secret:KNOWN}}` without expanding."
    );
    let create_done_when = concat!(
        "A body referencing `{{",
        "secret:MISSING}}` or `{{",
        "secret:KNOWN}}` is stored verbatim."
    );
    let out = invoke(
        "c1",
        "task_create",
        json!({
            "title": concat!("Handle {{", "secret:MISSING}} safely"),
            "brief": create_brief,
            "done_when": create_done_when,
            "state": "backlog"
        }),
    )
    .await;
    assert!(!out.is_error, "task_create failed: {}", out.content);
    let task_id_str = out
        .content
        .strip_prefix("created task ")
        .and_then(|rest| rest.split_whitespace().next())
        .expect("task_create receipt should include task id")
        .to_owned();
    let task_id = TaskId(task_id_str);

    let stored = tasks_actor.ask(GetTask(task_id.clone())).await.unwrap();
    assert_eq!(stored.brief, create_brief);
    assert_eq!(stored.done_when.as_deref(), Some(create_done_when));
    assert!(!stored.brief.contains("super-secret-token-value-1234"));
    assert!(
        !stored
            .done_when
            .as_deref()
            .unwrap()
            .contains("super-secret-token-value-1234")
    );

    // 2. task_update with unknown AND known placeholders in brief & done_when -> stored verbatim.
    let update_brief = concat!(
        "Updated brief quoting {{",
        "secret:MISSING2}} and {{",
        "secret:KNOWN}}"
    );
    let update_done_when = concat!(
        "Updated done_when quoting {{",
        "secret:MISSING2}} and {{",
        "secret:KNOWN}}"
    );
    let out = invoke(
        "c2",
        "task_update",
        json!({
            "id": task_id.0,
            "brief": update_brief,
            "done_when": update_done_when
        }),
    )
    .await;
    assert!(!out.is_error, "task_update failed: {}", out.content);

    let updated = tasks_actor.ask(GetTask(task_id.clone())).await.unwrap();
    assert_eq!(updated.brief, update_brief);
    assert_eq!(updated.done_when.as_deref(), Some(update_done_when));
    assert!(!updated.brief.contains("super-secret-token-value-1234"));
    assert!(
        !updated
            .done_when
            .as_deref()
            .unwrap()
            .contains("super-secret-token-value-1234")
    );

    // 3. task_note and task_move with placeholders succeed without failing on unknown secrets.
    let out = invoke(
        "c3",
        "task_note",
        json!({
            "id": task_id.0,
            "text": concat!("note referencing {{", "secret:MISSING}} and {{", "secret:KNOWN}}")
        }),
    )
    .await;
    assert!(!out.is_error, "task_note failed: {}", out.content);

    let out = invoke(
        "c4",
        "task_move",
        json!({
            "task": task_id.0,
            "state": "todo",
            "note": concat!("moved with {{", "secret:MISSING}}")
        }),
    )
    .await;
    assert!(!out.is_error, "task_move failed: {}", out.content);

    // 4. Consuming tool: backslash-escaped placeholders pass through literally; unescaped expand/fail.
    let out = invoke(
        "c5",
        "echo_secret",
        json!({
            "text": concat!(r"é\{{", "secret:MISSING}} and ", r"\{{", "secret:KNOWN}}→")
        }),
    )
    .await;
    assert!(!out.is_error, "escaped echo_secret failed: {}", out.content);
    assert_eq!(
        out.content,
        concat!(
            "saw_known=false|text=é{{",
            "secret:MISSING}} and {{",
            "secret:KNOWN}}→"
        )
    );

    let out = invoke(
        "c6",
        "echo_secret",
        json!({ "text": concat!("{{", "secret:MISSING}}") }),
    )
    .await;
    assert!(out.is_error, "unescaped unknown should fail");
    assert!(
        out.content.contains("unknown secret MISSING"),
        "unexpected error: {}",
        out.content
    );

    // Unescaped known placeholder still expands before the tool runs, and output is still scrubbed.
    let out = invoke(
        "c7",
        "echo_secret",
        json!({ "text": concat!("val={{", "secret:KNOWN}}") }),
    )
    .await;
    assert!(!out.is_error, "unescaped known failed: {}", out.content);
    assert_eq!(
        out.content,
        concat!("saw_known=true|text=val={{", "secret:KNOWN}}")
    );
}
