//! D14 / D15 agent tools for task execution graphs:
//! - `graph_list(for?)` (read_only)
//! - `graph_get(name, version?)` (read_only)
//! - `graph_draft(name, text, replace?)` (mutating)

use std::sync::Arc;

use kameo::actor::ActorRef;
use kameo::error::SendError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tools::{RegisterTool, Risk, Tool, ToolCx, ToolOutput, ToolRegistry};

use crate::graph::{DraftGraph, GetGraph, Graphs, ListGraphs, actor as graphs_actor};
use crate::tools::{CallerOf, unknown_caller};

fn require_graphs() -> anyhow::Result<ActorRef<Graphs>> {
    graphs_actor().ok_or_else(|| anyhow::anyhow!("graphs service is not running"))
}

/// Register `graph_list`, `graph_get`, and `graph_draft` on `reg`.
pub async fn register(reg: &ActorRef<ToolRegistry>) {
    let _ = reg.ask(RegisterTool(Arc::new(GraphListTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(GraphGetTool))).await;
    let _ = reg.ask(RegisterTool(Arc::new(GraphDraftTool))).await;
}

// ---------------------------------------------------------------------------
// graph_list
// ---------------------------------------------------------------------------

/// Arguments for `graph_list`.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct GraphListArgs {
    /// Optional `for` tag filter (e.g. `"software"`, `"research"`, `"content"`).
    #[serde(rename = "for", default)]
    pub for_tag: Option<String>,
}

/// `graph_list`: list execution graphs with status, latest version, pending edit, and built-in flag.
pub struct GraphListTool;

#[async_trait::async_trait]
impl Tool for GraphListTool {
    const NAME: &'static str = "graph_list";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "list";
    const CONSUMES_SECRETS: bool = false;
    type Args = GraphListArgs;

    fn description(&self) -> String {
        "List task execution graphs (name, title, for tags, status, latest approved version, \
         pending_edit, builtin). Optionally filter by a `for` tag (e.g. `software`, `research`)."
            .into()
    }

    async fn call(&self, a: GraphListArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let graphs = require_graphs()?;
        let list = graphs
            .ask(ListGraphs { for_tag: a.for_tag })
            .await
            .map_err(|e| anyhow::anyhow!("graphs actor: {e}"))?;
        let text = serde_json::to_string_pretty(&list)?;
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&list)?),
            ..ToolOutput::ok(text)
        })
    }
}

// ---------------------------------------------------------------------------
// graph_get
// ---------------------------------------------------------------------------

/// Arguments for `graph_get`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphGetArgs {
    /// Graph name (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Optional version number (`0` for shipped built-in, `>= 1` for a specific approved version).
    #[serde(default)]
    pub version: Option<u32>,
}

/// `graph_get`: read one execution graph's parsed definition, stage list, raw text, and Mermaid picture.
pub struct GraphGetTool;

#[async_trait::async_trait]
impl Tool for GraphGetTool {
    const NAME: &'static str = "graph_get";
    const RISK: Risk = Risk::ReadOnly;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = GraphGetArgs;

    fn description(&self) -> String {
        "Read one task execution graph by name (and optional approved version): returns its \
         summary, parsed graph specification, ordered stage list, exact markdown text, and a \
         Mermaid stateDiagram picture."
            .into()
    }

    async fn call(&self, a: GraphGetArgs, _cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let graphs = require_graphs()?;
        let detail = match graphs
            .ask(GetGraph {
                name: a.name,
                version: a.version,
            })
            .await
        {
            Ok(d) => d,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Err(anyhow::anyhow!("graphs actor: {e}")),
        };
        let text = serde_json::to_string_pretty(&detail)?;
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&detail)?),
            ..ToolOutput::ok(text)
        })
    }
}

// ---------------------------------------------------------------------------
// graph_draft
// ---------------------------------------------------------------------------

/// Arguments for `graph_draft`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct GraphDraftArgs {
    /// Graph name (`[a-z0-9-]{1,32}`, cannot be `"freeform"`).
    pub name: String,
    /// Full markdown + YAML front-matter definition of the graph (D1).
    pub text: String,
    /// Must be `true` to propose an edit to an already-approved graph or built-in.
    #[serde(default)]
    pub replace: bool,
}

/// `graph_draft`: validate and write a draft graph file, then file an `Approve graph <name>` task for the user (D14).
pub struct GraphDraftTool;

#[async_trait::async_trait]
impl Tool for GraphDraftTool {
    const NAME: &'static str = "graph_draft";
    const RISK: Risk = Risk::Mutating;
    const RETURNS: &'static str = "dict";
    const CONSUMES_SECRETS: bool = false;
    type Args = GraphDraftArgs;

    fn description(&self) -> String {
        "Draft a new task execution graph (or propose an edit to an existing approved graph with \
         `replace: true`). Validates the definition first (nothing is written on error), writes \
         `graphs/<name>.md` as `status: draft`, and files an `Approve graph <name>` task owned by \
         the user. Graphs cannot be used by tasks until the user approves them."
            .into()
    }

    async fn call(&self, a: GraphDraftArgs, cx: ToolCx) -> anyhow::Result<ToolOutput> {
        let graphs = require_graphs()?;
        let session = cx.session.to_string();
        let caller = match crate::actor() {
            Some(tasks) => tasks
                .ask(CallerOf(session.clone()))
                .await
                .unwrap_or_else(|_| unknown_caller(&session)),
            None => unknown_caller(&session),
        };
        if caller.starts_with("unknown:") {
            return Ok(ToolOutput::err(
                "graph_draft: caller session identity could not be resolved",
            ));
        }
        if caller.starts_with("deck:") {
            return Ok(ToolOutput::err(
                "graph_draft: deck scripts cannot draft execution graphs",
            ));
        }
        let res = match graphs
            .ask(DraftGraph {
                name: a.name,
                text: a.text,
                replace: a.replace,
                proposed_by: caller,
            })
            .await
        {
            Ok(r) => r,
            Err(SendError::HandlerError(e)) => return Ok(ToolOutput::err(e)),
            Err(e) => return Err(anyhow::anyhow!("graphs actor: {e}")),
        };
        let text = serde_json::to_string_pretty(&res)?;
        Ok(ToolOutput {
            structured: Some(serde_json::to_value(&res)?),
            ..ToolOutput::ok(text)
        })
    }
}
