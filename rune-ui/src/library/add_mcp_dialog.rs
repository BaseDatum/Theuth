//! Add / Edit / Test MCP server modal dialog (`AddMcpDialog.tsx`).
//! Owned by lane `library-tools`.

use rune::{Cx, El};
use crate::app::State;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpTransport {
    #[default]
    Http,
    Stdio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpAuthMode {
    #[default]
    Oauth,
    Bearer,
    Headers,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum McpEditorMode {
    #[default]
    Form,
    Json,
}

#[derive(Clone, Debug, Default)]
pub struct KvRow {
    pub id: u64,
    pub key: String,
    pub value: String,
}

#[derive(Default)]
pub struct AddMcpDialogState {
    pub open: bool,
    pub editing_name: Option<String>,
    pub editor_mode: McpEditorMode,
    pub name: String,
    pub transport: McpTransport,
    pub url: String,
    pub auth_mode: McpAuthMode,
    pub bearer_token: String,
    pub headers: Vec<KvRow>,
    pub oauth_client_id: String,
    pub oauth_client_secret: String,
    pub oauth_scopes: String,
    pub oauth_redirect_uri: String,
    pub command: String,
    pub args: String,
    pub cwd: String,
    pub env: Vec<KvRow>,
    pub raw_json: String,
    pub testing: bool,
    pub test_status: Option<String>,
    pub test_tools: Vec<String>,
    pub test_error: Option<String>,
    pub saving: bool,
    pub error: Option<String>,
}

pub fn view(_s: &State, _cx: &mut Cx<State>) -> El {
    todo!("lane library-tools: render AddMcpDialog")
}
