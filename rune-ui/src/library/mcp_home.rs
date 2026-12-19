//! Pure MCP home-machine resolution & row action helpers (`mcp-home.ts`).
//! Owned by lane `library-tools`.

use crate::wire::types::{McpHomeAction, McpServer};

#[derive(Clone, Debug)]
pub struct HomeActionItem {
    pub action: McpHomeAction,
    pub label: String,
    pub pressed: bool,
}

pub fn home_chip(_server: &McpServer, _engines: &[(String, String, bool)]) -> String {
    todo!("lane library-tools: format home chip")
}

pub fn state_text(_server: &McpServer, _engines: &[(String, String, bool)]) -> String {
    todo!("lane library-tools: format server state text")
}

pub fn home_actions(_server: &McpServer, _engines: &[(String, String, bool)]) -> Vec<HomeActionItem> {
    todo!("lane library-tools: compute Run everywhere / Only on <home> / Move home here / Turn on|off here")
}
