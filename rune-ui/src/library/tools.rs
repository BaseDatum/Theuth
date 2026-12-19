//! `/tools` page: MCP servers, Built-in tools, Tool Categories, Always-ask rules, Add MCP dialog.
//!
//! Ports `crates/desktop/ui/src/components/library/Tools.tsx`.
//!
//! Owned by lane `library-tools`.

use rune::{Cx, El, KeyEvent, Tx};

use crate::app::State;
use crate::library::add_mcp_dialog::AddMcpDialogState;
use crate::library::router::ViewHost;
use crate::wire;
use crate::wire::types::{AlwaysAskState, BuiltinTool, McpServer, ToolCategoryInfo};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolsTab {
    #[default]
    Mcp,
    Builtins,
    Categories,
}

#[derive(Default)]
pub struct ToolsState {
    pub loaded: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub active_tab: ToolsTab,
    pub query: String,
    pub mcp_servers: Vec<McpServer>,
    pub builtins: Vec<BuiltinTool>,
    pub categories: Vec<ToolCategoryInfo>,
    pub always_ask: Option<AlwaysAskState>,
    pub expanded_server: Option<String>,
    pub add_dialog: AddMcpDialogState,
}

pub fn start(_s: &mut State) {}
pub fn ensure_loaded(_s: &mut State) {
    todo!("lane library-tools: fetch list_mcp_servers, list_builtin_tools, list_tool_categories, get_always_ask")
}
pub fn on_event(_s: &mut State, _ev: &wire::Event, _tx: &mut Tx) {}
pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}
pub fn on_key(_s: &mut State, _k: &KeyEvent, _tx: &mut Tx) -> bool {
    false
}

pub fn view(
    _s: &State,
    _cx: &mut Cx<State>,
    _tab: Option<&str>,
    _session: Option<&str>,
    _host: &ViewHost,
) -> El {
    todo!("lane library-tools: render Tools page")
}
