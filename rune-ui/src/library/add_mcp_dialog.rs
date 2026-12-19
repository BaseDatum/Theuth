//! Add / Edit / Test MCP server modal dialog (`components/library/AddMcpDialog.tsx` + `lib/mcpEntry.ts`).
//!
//! Supports both guided Form mode (`Remote HTTP` with OAuth / Bearer / Custom Headers, or
//! `Local stdio` with command, shell-parsed args, cwd, and env vars) and raw JSON / git URL mode,
//! inline `Test connection` preview (`test_mcp_server`), and OAuth sign-in completion watching
//! via `Event::ToolsMcpProgress`.
//!
//! Owned by lane `library-tools`.

use std::collections::BTreeMap;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, TextEdit, Tx, col, el, row, spacer,
    text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::tools::{self, NoticeTone, method_supported, toggle_group};
use crate::theme::{text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::textarea::textarea_scroll_box;
use crate::ui::{
    BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogProps, InputProps,
    TextareaProps, badge, button, button_with, control_ring_color, dialog_description,
    dialog_header, dialog_title, dialog_with, input_with, label, label_for, radius_md, shadow_xs,
    textarea_with,
};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{McpAuth, McpTestStatus};

/// Dialog overlay key in `UiState`.
pub const DIALOG_KEY: &str = "tools/add-mcp-dialog";
/// Trigger button key for automatic focus return on close.
pub const TRIGGER_KEY: &str = "tools/add-mcp-btn";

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

/// Inline probe & OAuth state machine matching `ProbeState` in `AddMcpDialog.tsx`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProbeState {
    #[default]
    Idle,
    Testing,
    Connected {
        tools: Vec<String>,
        saved: bool,
    },
    AuthRequired {
        server_name: String,
        saved: bool,
    },
    SigningIn {
        server_name: String,
        url: Option<String>,
        local: bool,
    },
    Failed {
        message: String,
    },
}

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

    // Internal Rune TextEdit backing fields and UI state
    pub(crate) next_row_id: u64,
    pub(crate) oauth_advanced_open: bool,
    pub(crate) probe: ProbeState,
    pub(crate) session: Option<String>,
    pub(crate) name_edit: TextEdit,
    pub(crate) url_edit: TextEdit,
    pub(crate) bearer_token_edit: TextEdit,
    pub(crate) oauth_client_id_edit: TextEdit,
    pub(crate) oauth_client_secret_edit: TextEdit,
    pub(crate) oauth_scopes_edit: TextEdit,
    pub(crate) oauth_redirect_uri_edit: TextEdit,
    pub(crate) command_edit: TextEdit,
    pub(crate) args_edit: TextEdit,
    pub(crate) cwd_edit: TextEdit,
    pub(crate) raw_json_edit: TextEdit,
    pub(crate) header_edits: BTreeMap<u64, (TextEdit, TextEdit)>,
    pub(crate) env_edits: BTreeMap<u64, (TextEdit, TextEdit)>,
    pub(crate) fallback_edit: TextEdit,
}

impl Default for AddMcpDialogState {
    fn default() -> Self {
        let mut header_edits = BTreeMap::new();
        header_edits.insert(1, (TextEdit::default(), TextEdit::default()));
        let mut env_edits = BTreeMap::new();
        env_edits.insert(1, (TextEdit::default(), TextEdit::default()));
        Self {
            open: false,
            editing_name: None,
            editor_mode: McpEditorMode::Form,
            name: String::new(),
            transport: McpTransport::Http,
            url: String::new(),
            auth_mode: McpAuthMode::Oauth,
            bearer_token: String::new(),
            headers: vec![KvRow {
                id: 1,
                key: String::new(),
                value: String::new(),
            }],
            oauth_client_id: String::new(),
            oauth_client_secret: String::new(),
            oauth_scopes: String::new(),
            oauth_redirect_uri: String::new(),
            command: String::new(),
            args: String::new(),
            cwd: String::new(),
            env: vec![KvRow {
                id: 1,
                key: String::new(),
                value: String::new(),
            }],
            raw_json: String::new(),
            testing: false,
            test_status: None,
            test_tools: Vec::new(),
            test_error: None,
            saving: false,
            error: None,
            next_row_id: 10,
            oauth_advanced_open: false,
            probe: ProbeState::Idle,
            session: None,
            name_edit: TextEdit::default(),
            url_edit: TextEdit::default(),
            bearer_token_edit: TextEdit::default(),
            oauth_client_id_edit: TextEdit::default(),
            oauth_client_secret_edit: TextEdit::default(),
            oauth_scopes_edit: TextEdit::default(),
            oauth_redirect_uri_edit: TextEdit::default(),
            command_edit: TextEdit::default(),
            args_edit: TextEdit::default(),
            cwd_edit: TextEdit::default(),
            raw_json_edit: TextEdit::default(),
            header_edits,
            env_edits,
            fallback_edit: TextEdit::default(),
        }
    }
}

impl AddMcpDialogState {
    /// Sync every `TextEdit` from its canonical `String` field (after reset or JSON → Form switch).
    pub(crate) fn sync_edits_from_strings(&mut self) {
        self.name_edit.replace_text(&self.name);
        self.url_edit.replace_text(&self.url);
        self.bearer_token_edit.replace_text(&self.bearer_token);
        self.oauth_client_id_edit.replace_text(&self.oauth_client_id);
        self.oauth_client_secret_edit
            .replace_text(&self.oauth_client_secret);
        self.oauth_scopes_edit.replace_text(&self.oauth_scopes);
        self.oauth_redirect_uri_edit
            .replace_text(&self.oauth_redirect_uri);
        self.command_edit.replace_text(&self.command);
        self.args_edit.replace_text(&self.args);
        self.cwd_edit.replace_text(&self.cwd);
        self.raw_json_edit.replace_text(&self.raw_json);

        self.header_edits.clear();
        for r in &self.headers {
            let mut k = TextEdit::default();
            k.replace_text(&r.key);
            let mut v = TextEdit::default();
            v.replace_text(&r.value);
            self.header_edits.insert(r.id, (k, v));
        }

        self.env_edits.clear();
        for r in &self.env {
            let mut k = TextEdit::default();
            k.replace_text(&r.key);
            let mut v = TextEdit::default();
            v.replace_text(&r.value);
            self.env_edits.insert(r.id, (k, v));
        }
    }

    pub(crate) fn set_probe(&mut self, next: ProbeState) {
        match &next {
            ProbeState::Idle => {
                self.testing = false;
                self.test_status = None;
                self.test_tools.clear();
                self.test_error = None;
                self.error = None;
            }
            ProbeState::Testing => {
                self.testing = true;
                self.test_status = Some("testing".to_owned());
                self.test_tools.clear();
                self.test_error = None;
                self.error = None;
            }
            ProbeState::Connected { tools, .. } => {
                self.testing = false;
                self.test_status = Some("connected".to_owned());
                self.test_tools = tools.clone();
                self.test_error = None;
                self.error = None;
            }
            ProbeState::AuthRequired { .. } => {
                self.testing = false;
                self.test_status = Some("auth_required".to_owned());
                self.test_tools.clear();
                self.test_error = None;
                self.error = None;
            }
            ProbeState::SigningIn { .. } => {
                self.testing = false;
                self.test_status = Some("signing_in".to_owned());
                self.test_error = None;
                self.error = None;
            }
            ProbeState::Failed { message } => {
                self.testing = false;
                self.test_status = Some("failed".to_owned());
                self.test_tools.clear();
                self.test_error = Some(message.clone());
                self.error = Some(message.clone());
            }
        }
        self.probe = next;
    }

    pub(crate) fn clear_probe_if_active(&mut self) {
        if self.probe != ProbeState::Idle {
            self.set_probe(ProbeState::Idle);
        }
    }

    pub(crate) fn reset_all(&mut self) {
        let open = self.open;
        let session = self.session.clone();
        *self = Self::default();
        self.open = open;
        self.session = session;
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.saving
            || matches!(
                self.probe,
                ProbeState::Testing | ProbeState::SigningIn { .. }
            )
    }
}

/// Open the Add MCP dialog cleanly for `session`.
pub fn open_dialog(s: &mut State, session: Option<String>) {
    s.library.tools.add_dialog.reset_all();
    s.library.tools.add_dialog.session = session;
    s.library.tools.add_dialog.open = true;
    s.ui.open(DIALOG_KEY);
}

/// Close and reset the Add MCP dialog.
pub fn close_and_reset(s: &mut State) {
    s.library.tools.add_dialog.open = false;
    s.library.tools.add_dialog.reset_all();
    s.ui.close(DIALOG_KEY);
}

/// Keyboard handler while the Add MCP dialog is open.
/// `Escape` closes the modal; `Enter` does not accidentally submit while editing KV rows.
pub fn on_key(s: &mut State, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if !s.library.tools.add_dialog.open {
        return false;
    }
    if ev.key == Key::Escape {
        close_and_reset(s);
        return true;
    }
    false
}

/// Watch `Event::ToolsMcpProgress` and `Event::AgentLogin` for OAuth sign-in completion
/// while the dialog is open (`AddMcpDialog.tsx` lines 260-293).
pub fn on_event(s: &mut State, ev: &wire::Event, _tx: &mut Tx) {
    if !s.library.tools.add_dialog.open {
        return;
    }
    let server_name = match &s.library.tools.add_dialog.probe {
        ProbeState::SigningIn { server_name, .. } => server_name.clone(),
        _ => return,
    };

    let matched = match ev {
        wire::Event::ToolsMcpProgress(prog) => prog.connected.iter().any(|n| n == &server_name),
        wire::Event::AgentLogin(fin) => fin.provider == server_name && fin.error.is_none(),
        _ => false,
    };
    if !matched {
        return;
    }

    let session = s.library.tools.add_dialog.session.clone();
    let rpc_session = session.clone().filter(|id| !id.is_empty());
    let srv_name = server_name.clone();
    s.rpc.call::<methods::ListMcp>((rpc_session,), move |s, res, _tx| {
        let tools = match res {
            Ok(list) => {
                let found_tools = list
                    .iter()
                    .find(|x| x.name == srv_name)
                    .map(|x| x.tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>())
                    .unwrap_or_default();
                s.library.tools.mcp_servers = list;
                found_tools
            }
            Err(_) => Vec::new(),
        };
        if s.library.tools.add_dialog.open {
            s.library.tools.add_dialog.set_probe(ProbeState::Connected {
                tools,
                saved: true,
            });
        }
        tools::set_notice(s, NoticeTone::Success, format!("Connected {srv_name}"));
    });
}

// ---------------------------------------------------------------------------
// Pure parsing / formatting helpers (AddMcpDialog.tsx + lib/mcpEntry.ts)
// ---------------------------------------------------------------------------

/// `^[a-z0-9][a-z0-9._-]*$`
pub fn is_valid_server_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
    })
}

/// `/mcp add` argument that means "clone a repo" (`lib/mcpEntry.ts#gitUrl`).
pub fn is_git_url(s: &str) -> bool {
    s.ends_with(".git")
        || s.contains("github.com/")
        || s.contains("gitlab.com/")
        || s.contains("codeberg.org/")
}

/// Parse one MCP server from pasted JSON (`lib/mcpEntry.ts#mcpEntry`):
/// a server object with a `name` key (stripped), `{ "<name>": {...} }`, or
/// `{ "mcpServers": { "<name>": {...} } }`.
pub fn parse_mcp_entry(text: &str) -> Result<(String, serde_json::Value), String> {
    let val: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let root = val
        .as_object()
        .ok_or_else(|| "expected a JSON object".to_owned())?;
    let obj = match root.get("mcpServers").and_then(|v| v.as_object()) {
        Some(servers) => servers,
        None => root,
    };
    if obj.contains_key("command") || obj.contains_key("url") {
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "server object needs a \"name\" field".to_owned())?
            .to_owned();
        let mut entry = obj.clone();
        entry.remove("name");
        return Ok((name, serde_json::Value::Object(entry)));
    }
    if obj.len() == 1
        && let Some((k, v)) = obj.iter().next()
        && v.is_object()
    {
        return Ok((k.clone(), v.clone()));
    }
    Err("expected exactly one server: {\"<name>\": {\"command\": ...}}".to_owned())
}

/// Split shell-like arguments (supports single/double quotes or newline-separated args).
pub fn parse_args(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('\n') {
        return trimmed
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in trimmed.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Build a normalized `(name, entry)` payload from `AddMcpDialogState`.
pub fn form_to_entry(d: &AddMcpDialogState) -> Result<(String, serde_json::Value), String> {
    let name = d.name.trim().to_ascii_lowercase();
    if name.is_empty() {
        return Err("Enter a server name".to_owned());
    }
    if !is_valid_server_name(&name) {
        return Err(
            "Server name must start with a letter or digit and use only a-z, 0-9, ., _, -"
                .to_owned(),
        );
    }

    let mut entry = serde_json::Map::new();
    match d.transport {
        McpTransport::Http => {
            let url = d.url.trim();
            if url.is_empty() {
                return Err("Enter a server URL".to_owned());
            }
            let lower_url = url.to_ascii_lowercase();
            if !(lower_url.starts_with("http://") || lower_url.starts_with("https://")) {
                return Err("Server URL must start with http:// or https://".to_owned());
            }
            entry.insert("url".to_owned(), serde_json::Value::String(url.to_owned()));

            let mut headers = serde_json::Map::new();
            match d.auth_mode {
                McpAuthMode::Bearer => {
                    let tok = d.bearer_token.trim();
                    if !tok.is_empty() {
                        let val = if tok.to_ascii_lowercase().starts_with("bearer ") {
                            tok.to_owned()
                        } else {
                            format!("Bearer {tok}")
                        };
                        headers.insert("Authorization".to_owned(), serde_json::Value::String(val));
                    }
                }
                McpAuthMode::Headers => {
                    for row in &d.headers {
                        let k = row.key.trim();
                        let v = row.value.trim();
                        if !k.is_empty() && !v.is_empty() {
                            headers.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                        }
                    }
                }
                McpAuthMode::Oauth => {
                    let mut oauth = serde_json::Map::new();
                    if !d.oauth_client_id.trim().is_empty() {
                        oauth.insert(
                            "client_id".to_owned(),
                            serde_json::Value::String(d.oauth_client_id.trim().to_owned()),
                        );
                    }
                    if !d.oauth_client_secret.trim().is_empty() {
                        oauth.insert(
                            "client_secret".to_owned(),
                            serde_json::Value::String(d.oauth_client_secret.trim().to_owned()),
                        );
                    }
                    let scopes: Vec<serde_json::Value> = d
                        .oauth_scopes
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| serde_json::Value::String(s.to_owned()))
                        .collect();
                    if !scopes.is_empty() {
                        oauth.insert("scopes".to_owned(), serde_json::Value::Array(scopes));
                    }
                    if !d.oauth_redirect_uri.trim().is_empty() {
                        oauth.insert(
                            "redirect_uri".to_owned(),
                            serde_json::Value::String(d.oauth_redirect_uri.trim().to_owned()),
                        );
                    }
                    if !oauth.is_empty() {
                        entry.insert("oauth".to_owned(), serde_json::Value::Object(oauth));
                    }
                }
            }
            if !headers.is_empty() {
                entry.insert("headers".to_owned(), serde_json::Value::Object(headers));
            }
            Ok((name, serde_json::Value::Object(entry)))
        }
        McpTransport::Stdio => {
            let command = d.command.trim();
            if command.is_empty() {
                return Err("Enter a command to run".to_owned());
            }
            entry.insert(
                "command".to_owned(),
                serde_json::Value::String(command.to_owned()),
            );
            let args = parse_args(&d.args);
            if !args.is_empty() {
                entry.insert(
                    "args".to_owned(),
                    serde_json::Value::Array(
                        args.into_iter().map(serde_json::Value::String).collect(),
                    ),
                );
            }
            if !d.cwd.trim().is_empty() {
                entry.insert(
                    "cwd".to_owned(),
                    serde_json::Value::String(d.cwd.trim().to_owned()),
                );
            }
            let mut env = serde_json::Map::new();
            for row in &d.env {
                let k = row.key.trim();
                if !k.is_empty() {
                    env.insert(
                        k.to_owned(),
                        serde_json::Value::String(row.value.clone()),
                    );
                }
            }
            if !env.is_empty() {
                entry.insert("env".to_owned(), serde_json::Value::Object(env));
            }
            Ok((name, serde_json::Value::Object(entry)))
        }
    }
}

/// Populate form fields from a parsed `(name, entry)` JSON object (JSON → Form mode switch).
pub fn entry_to_form(d: &mut AddMcpDialogState, name: &str, raw: &serde_json::Value) {
    let open = d.open;
    let session = d.session.clone();
    let mode = d.editor_mode;
    let raw_json = d.raw_json.clone();
    *d = AddMcpDialogState::default();
    d.open = open;
    d.session = session;
    d.editor_mode = mode;
    d.raw_json = raw_json;
    d.name = name.to_owned();

    let Some(obj) = raw.as_object() else {
        d.sync_edits_from_strings();
        return;
    };

    if let Some(url) = obj.get("url").and_then(|v| v.as_str()) {
        d.transport = McpTransport::Http;
        d.url = url.to_owned();
        if let Some(hdrs) = obj.get("headers").and_then(|v| v.as_object()) {
            let entries: Vec<(String, String)> = hdrs
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect();
            let auth_entry = entries
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"));
            if entries.len() == 1
                && let Some((_, val)) = auth_entry
                && val.len() >= 7
                && val[..7].eq_ignore_ascii_case("bearer ")
            {
                d.auth_mode = McpAuthMode::Bearer;
                d.bearer_token = val[7..].trim_start().to_owned();
            } else if !entries.is_empty() {
                d.auth_mode = McpAuthMode::Headers;
                d.headers = entries
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (key, value))| KvRow {
                        id: (idx + 1) as u64,
                        key,
                        value,
                    })
                    .collect();
            }
        }
        if let Some(oauth) = obj.get("oauth").and_then(|v| v.as_object()) {
            d.auth_mode = McpAuthMode::Oauth;
            if let Some(cid) = oauth.get("client_id").and_then(|v| v.as_str()) {
                d.oauth_client_id = cid.to_owned();
            }
            if let Some(csec) = oauth.get("client_secret").and_then(|v| v.as_str()) {
                d.oauth_client_secret = csec.to_owned();
            }
            if let Some(scopes) = oauth.get("scopes").and_then(|v| v.as_array()) {
                d.oauth_scopes = scopes
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            if let Some(redir) = oauth.get("redirect_uri").and_then(|v| v.as_str()) {
                d.oauth_redirect_uri = redir.to_owned();
            }
        }
    } else if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
        d.transport = McpTransport::Stdio;
        d.command = cmd.to_owned();
        if let Some(args) = obj.get("args").and_then(|v| v.as_array()) {
            d.args = args
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(" ");
        }
        if let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str()) {
            d.cwd = cwd.to_owned();
        }
        if let Some(env_obj) = obj.get("env").and_then(|v| v.as_object()) {
            let entries: Vec<(String, String)> = env_obj
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect();
            if !entries.is_empty() {
                d.env = entries
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (key, value))| KvRow {
                        id: (idx + 1) as u64,
                        key,
                        value,
                    })
                    .collect();
            }
        }
    }
    d.sync_edits_from_strings();
}

/// Format current form state as pretty JSON (`AddMcpDialog.tsx#formatServerJson`).
pub fn format_server_json(d: &AddMcpDialogState) -> String {
    let fallback_name = {
        let t = d.name.trim().to_ascii_lowercase();
        if t.is_empty() { "my-server".to_owned() } else { t }
    };
    let mut temp = AddMcpDialogState {
        name: fallback_name.clone(),
        transport: d.transport,
        url: d.url.clone(),
        auth_mode: d.auth_mode,
        bearer_token: d.bearer_token.clone(),
        headers: d.headers.clone(),
        oauth_client_id: d.oauth_client_id.clone(),
        oauth_client_secret: d.oauth_client_secret.clone(),
        oauth_scopes: d.oauth_scopes.clone(),
        oauth_redirect_uri: d.oauth_redirect_uri.clone(),
        command: d.command.clone(),
        args: d.args.clone(),
        cwd: d.cwd.clone(),
        env: d.env.clone(),
        ..AddMcpDialogState::default()
    };
    let obj = match form_to_entry(&temp) {
        Ok((n, entry)) => serde_json::json!({ n: entry }),
        Err(_) => match temp.transport {
            McpTransport::Http => {
                let url = temp.url.trim();
                let u = if url.is_empty() {
                    "https://mcp.example.com/mcp"
                } else {
                    url
                };
                serde_json::json!({ fallback_name: { "url": u } })
            }
            McpTransport::Stdio => {
                let cmd = temp.command.trim();
                let c = if cmd.is_empty() { "npx" } else { cmd };
                let args = parse_args(&temp.args);
                temp.args.clear();
                serde_json::json!({ fallback_name: { "command": c, "args": args } })
            }
        },
    };
    serde_json::to_string_pretty(&obj).unwrap_or_default()
}

enum ResolvedInput {
    Repo(String),
    Server {
        name: String,
        entry: serde_json::Value,
    },
}

fn resolve_input(d: &AddMcpDialogState, can_repo: bool) -> Result<ResolvedInput, String> {
    if d.editor_mode == McpEditorMode::Form {
        let (name, entry) = form_to_entry(d)?;
        return Ok(ResolvedInput::Server { name, entry });
    }
    let trimmed = d.raw_json.trim();
    if trimmed.is_empty() {
        return Err("Paste a server JSON object".to_owned());
    }
    if is_git_url(trimmed) {
        if !can_repo {
            return Err(
                "Git MCP repositories are not supported on this device; add a remote HTTP server instead"
                    .to_owned(),
            );
        }
        return Ok(ResolvedInput::Repo(trimmed.to_owned()));
    }
    let (name, entry) = parse_mcp_entry(trimmed)?;
    Ok(ResolvedInput::Server { name, entry })
}

fn compute_json_error(d: &AddMcpDialogState, can_repo: bool) -> Option<String> {
    if d.editor_mode != McpEditorMode::Json {
        return None;
    }
    let trimmed = d.raw_json.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_git_url(trimmed) {
        return if can_repo {
            None
        } else {
            Some("Git repos are desktop-only; use a remote HTTP JSON entry".to_owned())
        };
    }
    parse_mcp_entry(trimmed).err()
}

fn can_submit(d: &AddMcpDialogState, json_err: Option<&str>) -> bool {
    match d.editor_mode {
        McpEditorMode::Form => {
            if d.name.trim().is_empty() {
                return false;
            }
            match d.transport {
                McpTransport::Http => !d.url.trim().is_empty(),
                McpTransport::Stdio => !d.command.trim().is_empty(),
            }
        }
        McpEditorMode::Json => !d.raw_json.trim().is_empty() && json_err.is_none(),
    }
}

// ---------------------------------------------------------------------------
// Actions (mode switch, KV rows, Test connection, Save, OAuth)
// ---------------------------------------------------------------------------

fn switch_mode(s: &mut State, next: McpEditorMode) {
    let d = &mut s.library.tools.add_dialog;
    if d.editor_mode == next {
        return;
    }
    match next {
        McpEditorMode::Json => {
            d.raw_json = format_server_json(d);
            d.raw_json_edit.replace_text(&d.raw_json);
            d.editor_mode = McpEditorMode::Json;
        }
        McpEditorMode::Form => {
            let trimmed = d.raw_json.trim().to_owned();
            if !trimmed.is_empty()
                && !is_git_url(&trimmed)
                && let Ok((name, entry)) = parse_mcp_entry(&trimmed)
            {
                entry_to_form(d, &name, &entry);
            }
            d.editor_mode = McpEditorMode::Form;
        }
    }
}

fn add_kv_row(s: &mut State, is_headers: bool) {
    let d = &mut s.library.tools.add_dialog;
    let id = d.next_row_id;
    d.next_row_id += 1;
    let row = KvRow {
        id,
        key: String::new(),
        value: String::new(),
    };
    if is_headers {
        d.headers.push(row);
        d.header_edits
            .insert(id, (TextEdit::default(), TextEdit::default()));
    } else {
        d.env.push(row);
        d.env_edits
            .insert(id, (TextEdit::default(), TextEdit::default()));
    }
}

fn remove_kv_row(s: &mut State, is_headers: bool, id: u64) {
    let d = &mut s.library.tools.add_dialog;
    if is_headers {
        d.headers.retain(|r| r.id != id);
        d.header_edits.remove(&id);
        if d.headers.is_empty() {
            let new_id = d.next_row_id;
            d.next_row_id += 1;
            d.headers.push(KvRow {
                id: new_id,
                key: String::new(),
                value: String::new(),
            });
            d.header_edits
                .insert(new_id, (TextEdit::default(), TextEdit::default()));
        }
    } else {
        d.env.retain(|r| r.id != id);
        d.env_edits.remove(&id);
        if d.env.is_empty() {
            let new_id = d.next_row_id;
            d.next_row_id += 1;
            d.env.push(KvRow {
                id: new_id,
                key: String::new(),
                value: String::new(),
            });
            d.env_edits
                .insert(new_id, (TextEdit::default(), TextEdit::default()));
        }
    }
    d.clear_probe_if_active();
}

fn start_oauth_for(s: &mut State, server_name: String) {
    let local = true;
    s.library
        .tools
        .add_dialog
        .set_probe(ProbeState::SigningIn {
            server_name: server_name.clone(),
            url: None,
            local,
        });
    let srv = server_name.clone();
    s.rpc
        .call::<methods::McpLogin>((server_name,), move |s, res, _tx| match res {
            Ok(url) => {
                s.library
                    .tools
                    .add_dialog
                    .set_probe(ProbeState::SigningIn {
                        server_name: srv,
                        url: Some(url),
                        local,
                    });
            }
            Err(err) => {
                s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                    message: err.message,
                });
            }
        });
}

fn handle_test(s: &mut State) {
    let can_repo = method_supported(s, &["add_mcp_repo"]);
    let parsed = match resolve_input(&s.library.tools.add_dialog, can_repo) {
        Ok(p) => p,
        Err(msg) => {
            s.library
                .tools
                .add_dialog
                .set_probe(ProbeState::Failed { message: msg });
            return;
        }
    };
    let (name, entry) = match parsed {
        ResolvedInput::Repo(_) => {
            s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                message:
                    "Git repositories are cloned on Add; test connection applies to server entries."
                        .to_owned(),
            });
            return;
        }
        ResolvedInput::Server { name, entry } => (name, entry),
    };

    s.library.tools.add_dialog.set_probe(ProbeState::Testing);
    let srv_name = name.clone();
    s.rpc
        .call::<methods::TestMcpServer>((name, entry), move |s, res, _tx| match res {
            Ok(test_res) => match test_res.status {
                McpTestStatus::Connected => {
                    s.library
                        .tools
                        .add_dialog
                        .set_probe(ProbeState::Connected {
                            tools: test_res.tools,
                            saved: false,
                        });
                }
                McpTestStatus::AuthRequired => {
                    s.library
                        .tools
                        .add_dialog
                        .set_probe(ProbeState::AuthRequired {
                            server_name: srv_name,
                            saved: false,
                        });
                }
                McpTestStatus::Failed => {
                    s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                        message: test_res
                            .error
                            .unwrap_or_else(|| "Connection failed".to_owned()),
                    });
                }
            },
            Err(err) => {
                s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                    message: err.message,
                });
            }
        });
}

fn handle_save(s: &mut State, then_oauth: bool) {
    let can_repo = method_supported(s, &["add_mcp_repo"]);
    let parsed = match resolve_input(&s.library.tools.add_dialog, can_repo) {
        Ok(p) => p,
        Err(msg) => {
            s.library
                .tools
                .add_dialog
                .set_probe(ProbeState::Failed { message: msg });
            return;
        }
    };

    s.library.tools.add_dialog.saving = true;
    let session = s.library.tools.add_dialog.session.clone();

    match parsed {
        ResolvedInput::Repo(url) => {
            s.rpc
                .call::<methods::AddMcpRepo>((url, None), move |s, res, _tx| {
                    s.library.tools.add_dialog.saving = false;
                    match res {
                        Ok(repo) => {
                            tools::refresh_mcp(s, session);
                            tools::set_notice(
                                s,
                                NoticeTone::Success,
                                format!("Cloned {}", repo.name),
                            );
                            close_and_reset(s);
                        }
                        Err(err) => {
                            s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                                message: err.message,
                            });
                        }
                    }
                });
        }
        ResolvedInput::Server { name, entry } => {
            s.rpc.call::<methods::AddMcpServer>(
                (name, entry),
                move |s, res, _tx| {
                    s.library.tools.add_dialog.saving = false;
                    match res {
                        Ok(server) => {
                            tools::refresh_mcp(s, session);
                            if server.auth == McpAuth::Required || then_oauth {
                                let srv_name = server.name.clone();
                                s.library.tools.add_dialog.set_probe(
                                    ProbeState::AuthRequired {
                                        server_name: srv_name.clone(),
                                        saved: true,
                                    },
                                );
                                if then_oauth {
                                    start_oauth_for(s, srv_name);
                                }
                                return;
                            }
                            if server.connected {
                                tools::set_notice(
                                    s,
                                    NoticeTone::Success,
                                    format!(
                                        "Added {} ({} tools)",
                                        server.name,
                                        server.tools.len()
                                    ),
                                );
                                close_and_reset(s);
                                return;
                            }
                            s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                                message: server.reason.unwrap_or_else(|| {
                                    "Server added, but did not connect yet".to_owned()
                                }),
                            });
                        }
                        Err(err) => {
                            s.library.tools.add_dialog.set_probe(ProbeState::Failed {
                                message: err.message,
                            });
                        }
                    }
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------
// View helpers
// ---------------------------------------------------------------------------

fn compact_input(
    cx: &Cx<State>,
    key: String,
    edit: &TextEdit,
    placeholder: &str,
    mono: bool,
    secure: bool,
    disabled: bool,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let font = if mono {
        text_xs_mono(weight::NORMAL)
    } else {
        text_xs(weight::NORMAL)
    };
    let ring = control_ring_color(t, dark, false);
    let mut field = text_input(edit, font)
        .key(key)
        .single_line()
        .align_y(Align::Center)
        .h(32.0) // h-8
        .w_full()
        .min_w(0.0)
        .shrink()
        .px(10.0)
        .py(4.0)
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, t.input)
        .box_shadow(shadow_xs())
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, ring)
        .focus_ring_always()
        .placeholder(placeholder, t.muted_foreground);
    if secure {
        field = field.secure();
    }
    if disabled {
        field = field.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }
    field
}

fn mono_input(
    cx: &Cx<State>,
    key: String,
    edit: &TextEdit,
    placeholder: &str,
    disabled: bool,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let ring = control_ring_color(t, dark, false);
    let mut field = text_input(edit, text_xs_mono(weight::NORMAL))
        .key(key)
        .single_line()
        .align_y(Align::Center)
        .h(36.0)
        .w_full()
        .min_w(0.0)
        .shrink()
        .px(12.0)
        .py(4.0)
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, t.input)
        .box_shadow(shadow_xs())
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, ring)
        .focus_ring_always()
        .placeholder(placeholder, t.muted_foreground);
    if disabled {
        field = field.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }
    field
}

fn render_kv_editor(
    s: &State,
    cx: &Cx<State>,
    is_headers: bool,
    rows: &[KvRow],
    key_placeholder: &str,
    val_placeholder: &str,
    add_label: &str,
    remove_a11y: &str,
) -> El {
    let t = tok(cx);
    let d = &s.library.tools.add_dialog;
    let edits_map = if is_headers {
        &d.header_edits
    } else {
        &d.env_edits
    };
    let prefix = if is_headers { "hdr" } else { "env" };

    let mut stack = col().w_full().gap(8.0);
    for kv in rows {
        let row_id = kv.id;
        let (k_edit, v_edit) = edits_map
            .get(&row_id)
            .map(|(k, v)| (k, v))
            .unwrap_or((&d.fallback_edit, &d.fallback_edit));

        let key_in = compact_input(
            cx,
            format!("tools/add/{prefix}-key/{row_id}"),
            k_edit,
            key_placeholder,
            true,
            false,
            d.saving,
        )
        .grow(1.0)
        .on_edit(move |s: &mut State| {
            let map = if is_headers {
                &mut s.library.tools.add_dialog.header_edits
            } else {
                &mut s.library.tools.add_dialog.env_edits
            };
            &mut map.entry(row_id).or_default().0
        })
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let d = &mut s.library.tools.add_dialog;
            let text_val = if is_headers {
                d.header_edits
                    .get(&row_id)
                    .map(|p| p.0.text.clone())
                    .unwrap_or_default()
            } else {
                d.env_edits
                    .get(&row_id)
                    .map(|p| p.0.text.clone())
                    .unwrap_or_default()
            };
            let list = if is_headers {
                &mut d.headers
            } else {
                &mut d.env
            };
            if let Some(item) = list.iter_mut().find(|r| r.id == row_id) {
                item.key = text_val;
            }
            d.clear_probe_if_active();
        });

        let val_in = compact_input(
            cx,
            format!("tools/add/{prefix}-val/{row_id}"),
            v_edit,
            val_placeholder,
            true,
            false,
            d.saving,
        )
        .grow(1.0)
        .on_edit(move |s: &mut State| {
            let map = if is_headers {
                &mut s.library.tools.add_dialog.header_edits
            } else {
                &mut s.library.tools.add_dialog.env_edits
            };
            &mut map.entry(row_id).or_default().1
        })
        .on_input_change(move |s: &mut State, _tx: &mut Tx| {
            let d = &mut s.library.tools.add_dialog;
            let text_val = if is_headers {
                d.header_edits
                    .get(&row_id)
                    .map(|p| p.1.text.clone())
                    .unwrap_or_default()
            } else {
                d.env_edits
                    .get(&row_id)
                    .map(|p| p.1.text.clone())
                    .unwrap_or_default()
            };
            let list = if is_headers {
                &mut d.headers
            } else {
                &mut d.env
            };
            if let Some(item) = list.iter_mut().find(|r| r.id == row_id) {
                item.value = text_val;
            }
            d.clear_probe_if_active();
        });

        let rm_btn = button_with(
            cx,
            ButtonContent::Icon(icons::trash_2(14.0, t.foreground)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                .key(format!("tools/add/{prefix}-rm/{row_id}"))
                .a11y_label(remove_a11y)
                .disabled(d.saving),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            remove_kv_row(s, is_headers, row_id);
        });

        stack = stack.child(
            row()
                .key(format!("tools/add/{prefix}-row/{row_id}"))
                .w_full()
                .items_center()
                .gap(6.0)
                .child(key_in)
                .child(val_in)
                .child(rm_btn),
        );
    }

    let add_btn = button_with(
        cx,
        ButtonContent::IconText {
            icon: icons::plus(14.0, t.foreground),
            text: add_label.to_owned(),
        },
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("tools/add/{prefix}-add"))
            .has_svg(true)
            .disabled(d.saving),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        add_kv_row(s, is_headers);
    });

    stack.child(row().w_full().child(add_btn))
}

fn render_probe_banner(s: &State, cx: &Cx<State>) -> Option<El> {
    let t = tok(cx);
    let d = &s.library.tools.add_dialog;
    match &d.probe {
        ProbeState::Idle => None,
        ProbeState::Testing => Some(
            row()
                .key("tools/add/probe-testing")
                .w_full()
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(radius_md(t))
                .fill(t.muted.alpha(0.4))
                .border(1.0, t.border_subtle)
                .child(
                    icons::loader_circle(16.0, t.fg_secondary)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                )
                .child(
                    text("Testing connection…")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        ),
        ProbeState::Connected { tools, saved } => {
            let heading = format!(
                "{} · {} {}",
                if *saved {
                    "Signed in & connected"
                } else {
                    "Connection succeeded"
                },
                tools.len(),
                if tools.len() == 1 { "tool" } else { "tools" }
            );
            let mut box_col = col()
                .key("tools/add/probe-connected")
                .w_full()
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(radius_md(t))
                .fill(t.status_success_bg)
                .border(1.0, t.status_success_border.alpha(0.4))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(8.0)
                        .child(icons::check_circle_2(16.0, t.status_success_fg))
                        .child(
                            text(heading)
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary)
                                .wrap()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            if !tools.is_empty() {
                let mut chips = row().w_full().flex_wrap().gap(4.0);
                for tool in tools.iter().take(8) {
                    chips = chips.child(badge(
                        cx,
                        text(tool.clone())
                            .font(text_px(10.0, 14.0, weight::NORMAL).family(crate::theme::font::MONO))
                            .color(t.secondary_foreground),
                        BadgeVariant::Secondary,
                    ));
                }
                if tools.len() > 8 {
                    chips = chips.child(badge(
                        cx,
                        text(format!("+{} more", tools.len() - 8))
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(t.foreground),
                        BadgeVariant::Outline,
                    ));
                }
                box_col = box_col.child(chips);
            }
            Some(box_col)
        }
        ProbeState::AuthRequired { server_name, saved } => {
            let sub = if *saved {
                format!("Saved {server_name}. Sign in to authorize access.")
            } else {
                "Server is reachable and asks for OAuth authorization.".to_owned()
            };
            let srv = server_name.clone();
            let is_saved = *saved;
            Some(
                row()
                    .key("tools/add/probe-auth")
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(12.0)
                    .py(10.0)
                    .radius(radius_md(t))
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border.alpha(0.5))
                    .child(
                        row()
                            .items_center()
                            .gap(8.0)
                            .grow(1.0)
                            .min_w(0.0)
                            .child(icons::key_round(16.0, t.status_warning_fg))
                            .child(
                                col()
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .gap(2.0)
                                    .child(
                                        text("OAuth sign-in required")
                                            .font(text_xs(weight::MEDIUM))
                                            .color(t.fg_primary),
                                    )
                                    .child(
                                        text(sub)
                                            .font(text_xs(weight::NORMAL))
                                            .color(t.fg_secondary)
                                            .wrap(),
                                    ),
                            ),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::IconText {
                                icon: icons::key_round(14.0, t.primary_foreground),
                                text: "Sign in with OAuth".to_owned(),
                            },
                            ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                                .key("tools/add/banner-oauth-btn")
                                .has_svg(true)
                                .disabled(d.saving),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            if is_saved {
                                start_oauth_for(s, srv.clone());
                            } else {
                                handle_save(s, true);
                            }
                        }),
                    ),
            )
        }
        ProbeState::SigningIn { url, .. } => {
            let mut top = row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .child(
                            icons::loader_circle(16.0, t.fg_primary)
                                .looping(LoopSpec::rotation(1.0).essential(true)),
                        )
                        .child(
                            text("Waiting for OAuth sign-in…")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_primary),
                        ),
                );
            if let Some(u) = url {
                let open_u = u.clone();
                top = top.child(
                    row()
                        .key("tools/add/open-signin-link")
                        .role("link")
                        .focusable(true)
                        .press_on_return()
                        .cursor(Cursor::Pointer)
                        .items_center()
                        .gap(4.0)
                        .on_press(move |_s: &mut State, tx: &mut Tx| {
                            let _ = tx.open_url(&open_u);
                        })
                        .child(
                            text("Open sign-in")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_accent),
                        )
                        .child(icons::external_link(12.0, t.fg_accent)),
                );
            }
            Some(
                col()
                    .key("tools/add/probe-signing-in")
                    .w_full()
                    .gap(6.0)
                    .px(12.0)
                    .py(10.0)
                    .radius(radius_md(t))
                    .fill(t.muted.alpha(0.4))
                    .border(1.0, t.border_subtle)
                    .child(top)
                    .child(
                        text(
                            "Complete authorization in the browser window; this dialog will update automatically once connected.",
                        )
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                    ),
            )
        }
        ProbeState::Failed { message } => Some(
            row()
                .key("tools/add/probe-failed")
                .w_full()
                .items_start()
                .gap(8.0)
                .px(12.0)
                .py(10.0)
                .radius(radius_md(t))
                .fill(t.destructive.alpha(0.10))
                .border(1.0, t.destructive.alpha(0.40))
                .child(icons::x_circle(16.0, t.destructive))
                .child(
                    text(message.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.destructive)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        ),
    }
}

/// Renders the portaled `AddMcpDialog` modal when `s.library.tools.add_dialog.open` is true.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let d = &s.library.tools.add_dialog;
    if !d.open {
        return dialog_with(
            cx,
            DIALOG_KEY,
            false,
            el().size(0.0, 0.0),
            DialogProps::default(),
        );
    }

    let t = tok(cx);
    let (_, win_h) = cx.window_size();
    let can_test = method_supported(s, &["test_mcp_server"]);
    let can_repo = method_supported(s, &["add_mcp_repo"]);
    let json_err = compute_json_error(d, can_repo);
    let submittable = can_submit(d, json_err.as_deref());
    let busy = d.is_busy();

    // Header: title + Form / JSON toggle
    let mode_toggle = toggle_group(
        cx,
        "tools/add/mode",
        "Editor mode",
        match d.editor_mode {
            McpEditorMode::Form => Some("form"),
            McpEditorMode::Json => Some("json"),
        },
        &[("form", "Form", false, None), ("json", "JSON", false, None)],
        true,
        false,
        |s, val, _tx| match val {
            "form" => switch_mode(s, McpEditorMode::Form),
            "json" => switch_mode(s, McpEditorMode::Json),
            _ => {}
        },
    );

    let header = dialog_header(vec![
        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(8.0)
            .pr(24.0)
            .child(dialog_title(cx, Some("tools/add/title"), "Add MCP server"))
            .child(mode_toggle),
        dialog_description(
            cx,
            Some("tools/add/desc"),
            "Configure a remote HTTP or local stdio MCP server, test the connection, or paste JSON.",
        ),
    ]);

    // Body: Form or JSON
    let body = match d.editor_mode {
        McpEditorMode::Form => {
            let mut form_col = col().w_full().gap(16.0);

            // Name field
            form_col = form_col.child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(label_for(cx, "Name", "tools/add/name"))
                    .child(
                        input_with(
                            cx,
                            "tools/add/name",
                            &d.name_edit,
                            InputProps::default()
                                .placeholder("linear")
                                .disabled(d.saving)
                                .autofocus(true),
                        )
                        .on_edit(|s: &mut State| &mut s.library.tools.add_dialog.name_edit)
                        .on_input_change(|s: &mut State, _tx: &mut Tx| {
                            let d = &mut s.library.tools.add_dialog;
                            d.name = d.name_edit.text.clone();
                            d.clear_probe_if_active();
                        }),
                    ),
            );

            // Transport toggle
            let transport_toggle = toggle_group(
                cx,
                "tools/add/transport",
                "Transport",
                match d.transport {
                    McpTransport::Http => Some("http"),
                    McpTransport::Stdio => Some("stdio"),
                },
                &[
                    ("http", "Remote HTTP", false, None),
                    ("stdio", "Local stdio", false, None),
                ],
                true,
                d.saving,
                |s, val, _tx| {
                    let d = &mut s.library.tools.add_dialog;
                    d.transport = if val == "stdio" {
                        McpTransport::Stdio
                    } else {
                        McpTransport::Http
                    };
                    d.clear_probe_if_active();
                },
            );
            form_col = form_col.child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(label(cx, "Transport"))
                    .child(row().w_full().child(transport_toggle)),
            );

            match d.transport {
                McpTransport::Http => {
                    // Server URL
                    form_col = form_col.child(
                        col()
                            .w_full()
                            .gap(6.0)
                            .child(label_for(cx, "Server URL", "tools/add/url"))
                            .child(
                                input_with(
                                    cx,
                                    "tools/add/url",
                                    &d.url_edit,
                                    InputProps::default()
                                        .placeholder("https://mcp.linear.app/mcp")
                                        .disabled(d.saving),
                                )
                                .on_edit(|s: &mut State| &mut s.library.tools.add_dialog.url_edit)
                                .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                    let d = &mut s.library.tools.add_dialog;
                                    d.url = d.url_edit.text.clone();
                                    d.clear_probe_if_active();
                                }),
                            ),
                    );

                    // Authentication mode
                    let auth_toggle = toggle_group(
                        cx,
                        "tools/add/auth-mode",
                        "Authentication",
                        match d.auth_mode {
                            McpAuthMode::Oauth => Some("oauth"),
                            McpAuthMode::Bearer => Some("bearer"),
                            McpAuthMode::Headers => Some("headers"),
                        },
                        &[
                            ("oauth", "OAuth / None", false, None),
                            ("bearer", "Bearer token", false, None),
                            ("headers", "Headers", false, None),
                        ],
                        true,
                        d.saving,
                        |s, val, _tx| {
                            let d = &mut s.library.tools.add_dialog;
                            d.auth_mode = match val {
                                "bearer" => McpAuthMode::Bearer,
                                "headers" => McpAuthMode::Headers,
                                _ => McpAuthMode::Oauth,
                            };
                            d.clear_probe_if_active();
                        },
                    );

                    let mut auth_col = col()
                        .w_full()
                        .gap(8.0)
                        .child(label(cx, "Authentication"))
                        .child(row().w_full().child(auth_toggle));

                    match d.auth_mode {
                        McpAuthMode::Oauth => {
                            auth_col = auth_col.child(
                                text(
                                    "Connects directly, or prompts for OAuth sign-in automatically if the server requires authentication.",
                                )
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .wrap(),
                            );

                            let adv_open = d.oauth_advanced_open;
                            let adv_trigger = row()
                                .key("tools/add/oauth-advanced-toggle")
                                .role("button")
                                .expanded(adv_open)
                                .focusable(true)
                                .press_on_return()
                                .cursor(Cursor::Pointer)
                                .items_center()
                                .gap(4.0)
                                .on_press(|s: &mut State, _tx: &mut Tx| {
                                    let d = &mut s.library.tools.add_dialog;
                                    d.oauth_advanced_open = !d.oauth_advanced_open;
                                })
                                .child(if adv_open {
                                    icons::chevron_down(14.0, t.fg_secondary)
                                } else {
                                    icons::chevron_right(14.0, t.fg_secondary)
                                })
                                .child(
                                    text("Advanced OAuth options (optional)")
                                        .font(text_xs(weight::NORMAL))
                                        .color(t.fg_secondary),
                                );
                            auth_col = auth_col.child(adv_trigger);

                            if adv_open {
                                let adv_box = col()
                                    .key("tools/add/oauth-advanced-box")
                                    .w_full()
                                    .gap(8.0)
                                    .padding(12.0)
                                    .radius(radius_md(t))
                                    .border(1.0, t.border_subtle)
                                    .child(
                                        row()
                                            .w_full()
                                            .gap(8.0)
                                            .child(
                                                col()
                                                    .grow(1.0)
                                                    .min_w(0.0)
                                                    .gap(4.0)
                                                    .child(
                                                        text("Client ID")
                                                            .font(text_xs(weight::MEDIUM))
                                                            .color(t.foreground),
                                                    )
                                                    .child(
                                                        compact_input(
                                                            cx,
                                                            "tools/add/oauth-cid".to_owned(),
                                                            &d.oauth_client_id_edit,
                                                            "Optional",
                                                            false,
                                                            false,
                                                            d.saving,
                                                        )
                                                        .on_edit(|s: &mut State| {
                                                            &mut s
                                                                .library
                                                                .tools
                                                                .add_dialog
                                                                .oauth_client_id_edit
                                                        })
                                                        .on_input_change(
                                                            |s: &mut State, _tx: &mut Tx| {
                                                                let d = &mut s
                                                                    .library
                                                                    .tools
                                                                    .add_dialog;
                                                                d.oauth_client_id =
                                                                    d.oauth_client_id_edit.text.clone();
                                                                d.clear_probe_if_active();
                                                            },
                                                        ),
                                                    ),
                                            )
                                            .child(
                                                col()
                                                    .grow(1.0)
                                                    .min_w(0.0)
                                                    .gap(4.0)
                                                    .child(
                                                        text("Client secret")
                                                            .font(text_xs(weight::MEDIUM))
                                                            .color(t.foreground),
                                                    )
                                                    .child(
                                                        compact_input(
                                                            cx,
                                                            "tools/add/oauth-csec".to_owned(),
                                                            &d.oauth_client_secret_edit,
                                                            "Vault placeholder or value",
                                                            false,
                                                            true,
                                                            d.saving,
                                                        )
                                                        .on_edit(|s: &mut State| {
                                                            &mut s
                                                                .library
                                                                .tools
                                                                .add_dialog
                                                                .oauth_client_secret_edit
                                                        })
                                                        .on_input_change(
                                                            |s: &mut State, _tx: &mut Tx| {
                                                                let d = &mut s
                                                                    .library
                                                                    .tools
                                                                    .add_dialog;
                                                                d.oauth_client_secret = d
                                                                    .oauth_client_secret_edit
                                                                    .text
                                                                    .clone();
                                                                d.clear_probe_if_active();
                                                            },
                                                        ),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        row()
                                            .w_full()
                                            .gap(8.0)
                                            .child(
                                                col()
                                                    .grow(1.0)
                                                    .min_w(0.0)
                                                    .gap(4.0)
                                                    .child(
                                                        text("Scopes")
                                                            .font(text_xs(weight::MEDIUM))
                                                            .color(t.foreground),
                                                    )
                                                    .child(
                                                        compact_input(
                                                            cx,
                                                            "tools/add/oauth-scopes".to_owned(),
                                                            &d.oauth_scopes_edit,
                                                            "read write",
                                                            false,
                                                            false,
                                                            d.saving,
                                                        )
                                                        .on_edit(|s: &mut State| {
                                                            &mut s
                                                                .library
                                                                .tools
                                                                .add_dialog
                                                                .oauth_scopes_edit
                                                        })
                                                        .on_input_change(
                                                            |s: &mut State, _tx: &mut Tx| {
                                                                let d = &mut s
                                                                    .library
                                                                    .tools
                                                                    .add_dialog;
                                                                d.oauth_scopes =
                                                                    d.oauth_scopes_edit.text.clone();
                                                                d.clear_probe_if_active();
                                                            },
                                                        ),
                                                    ),
                                            )
                                            .child(
                                                col()
                                                    .grow(1.0)
                                                    .min_w(0.0)
                                                    .gap(4.0)
                                                    .child(
                                                        text("Redirect URI")
                                                            .font(text_xs(weight::MEDIUM))
                                                            .color(t.foreground),
                                                    )
                                                    .child(
                                                        compact_input(
                                                            cx,
                                                            "tools/add/oauth-redir".to_owned(),
                                                            &d.oauth_redirect_uri_edit,
                                                            "http://127.0.0.1:8765/callback",
                                                            false,
                                                            false,
                                                            d.saving,
                                                        )
                                                        .on_edit(|s: &mut State| {
                                                            &mut s
                                                                .library
                                                                .tools
                                                                .add_dialog
                                                                .oauth_redirect_uri_edit
                                                        })
                                                        .on_input_change(
                                                            |s: &mut State, _tx: &mut Tx| {
                                                                let d = &mut s
                                                                    .library
                                                                    .tools
                                                                    .add_dialog;
                                                                d.oauth_redirect_uri = d
                                                                    .oauth_redirect_uri_edit
                                                                    .text
                                                                    .clone();
                                                                d.clear_probe_if_active();
                                                            },
                                                        ),
                                                    ),
                                            ),
                                    );
                                auth_col = auth_col.child(adv_box);
                            }
                        }
                        McpAuthMode::Bearer => {
                            auth_col = auth_col
                                .child(
                                    input_with(
                                        cx,
                                        "tools/add/bearer",
                                        &d.bearer_token_edit,
                                        InputProps::default()
                                            .placeholder("Paste Bearer token or vault placeholder")
                                            .secure(true)
                                            .disabled(d.saving),
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s.library.tools.add_dialog.bearer_token_edit
                                    })
                                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                        let d = &mut s.library.tools.add_dialog;
                                        d.bearer_token = d.bearer_token_edit.text.clone();
                                        d.clear_probe_if_active();
                                    }),
                                )
                                .child(
                                    text(
                                        "Sent as Authorization: Bearer …. Vault placeholders like {{secret:NAME}} are supported.",
                                    )
                                    .font(text_xs(weight::NORMAL))
                                    .color(t.fg_tertiary)
                                    .wrap(),
                                );
                        }
                        McpAuthMode::Headers => {
                            auth_col = auth_col.child(render_kv_editor(
                                s,
                                cx,
                                true,
                                &d.headers,
                                "Header name",
                                "Value or vault placeholder",
                                "Add header",
                                "Remove header",
                            ));
                        }
                    }

                    form_col = form_col.child(auth_col);
                }
                McpTransport::Stdio => {
                    form_col = form_col
                        .child(
                            col()
                                .w_full()
                                .gap(6.0)
                                .child(label_for(cx, "Command", "tools/add/cmd"))
                                .child(
                                    mono_input(
                                        cx,
                                        "tools/add/cmd".to_owned(),
                                        &d.command_edit,
                                        "npx",
                                        d.saving,
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s.library.tools.add_dialog.command_edit
                                    })
                                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                        let d = &mut s.library.tools.add_dialog;
                                        d.command = d.command_edit.text.clone();
                                        d.clear_probe_if_active();
                                    }),
                                ),
                        )
                        .child(
                            col()
                                .w_full()
                                .gap(6.0)
                                .child(label_for(cx, "Arguments", "tools/add/args"))
                                .child(
                                    mono_input(
                                        cx,
                                        "tools/add/args".to_owned(),
                                        &d.args_edit,
                                        "-y @modelcontextprotocol/server-github",
                                        d.saving,
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s.library.tools.add_dialog.args_edit
                                    })
                                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                        let d = &mut s.library.tools.add_dialog;
                                        d.args = d.args_edit.text.clone();
                                        d.clear_probe_if_active();
                                    }),
                                ),
                        )
                        .child(
                            col()
                                .w_full()
                                .gap(6.0)
                                .child(label_for(
                                    cx,
                                    "Working directory (optional)",
                                    "tools/add/cwd",
                                ))
                                .child(
                                    mono_input(
                                        cx,
                                        "tools/add/cwd".to_owned(),
                                        &d.cwd_edit,
                                        "/path/to/repo",
                                        d.saving,
                                    )
                                    .on_edit(|s: &mut State| {
                                        &mut s.library.tools.add_dialog.cwd_edit
                                    })
                                    .on_input_change(|s: &mut State, _tx: &mut Tx| {
                                        let d = &mut s.library.tools.add_dialog;
                                        d.cwd = d.cwd_edit.text.clone();
                                        d.clear_probe_if_active();
                                    }),
                                ),
                        )
                        .child(
                            col()
                                .w_full()
                                .gap(8.0)
                                .child(label(cx, "Environment variables"))
                                .child(render_kv_editor(
                                    s,
                                    cx,
                                    false,
                                    &d.env,
                                    "KEY",
                                    "Value or vault placeholder",
                                    "Add variable",
                                    "Remove variable",
                                )),
                        );
                }
            }

            form_col
        }
        McpEditorMode::Json => {
            let ta_props = TextareaProps::default()
                .plain(true)
                .return_inserts_newline(true)
                .min_height(180.0)
                .max_height(260.0)
                .disabled(d.saving)
                .invalid(json_err.is_some())
                .placeholder(
                    "{\n  \"linear\": {\n    \"url\": \"https://mcp.linear.app/mcp\"\n  }\n}\n\n// Or paste a git URL to clone a local MCP repo",
                );
            let field = textarea_with(cx, "tools/add/json", &d.raw_json_edit, ta_props.clone())
                .font(text_xs_mono(weight::NORMAL))
                .on_edit(|s: &mut State| &mut s.library.tools.add_dialog.raw_json_edit)
                .on_input_change(|s: &mut State, _tx: &mut Tx| {
                    let d = &mut s.library.tools.add_dialog;
                    d.raw_json = d.raw_json_edit.text.clone();
                    d.clear_probe_if_active();
                });

            let mut json_col = col()
                .w_full()
                .gap(8.0)
                .child(label_for(
                    cx,
                    if can_repo {
                        "Server JSON or git URL"
                    } else {
                        "Server JSON"
                    },
                    "tools/add/json",
                ))
                .child(textarea_scroll_box(
                    cx,
                    "tools/add/json-scroll",
                    field,
                    &ta_props,
                ));

            if let Some(ref err_msg) = json_err {
                json_col = json_col.child(
                    text(err_msg.clone())
                        .font(text_xs(weight::NORMAL))
                        .color(t.destructive)
                        .wrap(),
                );
            }
            json_col
        }
    };

    // Footer
    let is_connected_saved = matches!(d.probe, ProbeState::Connected { saved: true, .. });
    let mut left_actions = row().items_center().gap(8.0);
    if can_test && !is_connected_saved {
        left_actions = left_actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plug_zap(14.0, t.foreground),
                    text: "Test connection".to_owned(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key("tools/add/test-btn")
                    .has_svg(true)
                    .disabled(!submittable || busy),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| handle_test(s)),
        );
    }

    let mut right_actions = row().items_center().gap(8.0);
    if is_connected_saved {
        right_actions = right_actions.child(
            button_with(
                cx,
                "Done",
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm).key("tools/add/done-btn"),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| close_and_reset(s)),
        );
    } else {
        right_actions = right_actions.child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm).key("tools/add/cancel-btn"),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| close_and_reset(s)),
        );
        if let ProbeState::AuthRequired { server_name, saved } = &d.probe {
            let srv = server_name.clone();
            let is_saved = *saved;
            let icon = if d.saving {
                icons::loader_circle(14.0, t.primary_foreground)
                    .looping(LoopSpec::rotation(1.0).essential(true))
            } else {
                icons::key_round(14.0, t.primary_foreground)
            };
            right_actions = right_actions.child(
                button_with(
                    cx,
                    ButtonContent::IconText {
                        icon,
                        text: if is_saved {
                            "Sign in with OAuth".to_owned()
                        } else {
                            "Save & Sign in".to_owned()
                        },
                    },
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key("tools/add/save-oauth-btn")
                        .has_svg(true)
                        .disabled(d.saving),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if is_saved {
                        start_oauth_for(s, srv.clone());
                    } else {
                        handle_save(s, true);
                    }
                }),
            );
        } else {
            let save_content = if d.saving {
                ButtonContent::IconText {
                    icon: icons::loader_circle(14.0, t.primary_foreground)
                        .looping(LoopSpec::rotation(1.0).essential(true)),
                    text: "Add server".to_owned(),
                }
            } else {
                ButtonContent::Text("Add server".to_owned())
            };
            right_actions = right_actions.child(
                button_with(
                    cx,
                    save_content,
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key("tools/add/save-btn")
                        .has_svg(d.saving)
                        .disabled(!submittable || busy),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| handle_save(s, false)),
            );
        }
    }

    let footer = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(left_actions)
        .child(spacer())
        .child(right_actions);

    let mut content = col().w_full().gap(16.0).child(header).child(body);
    if let Some(banner) = render_probe_banner(s, cx) {
        content = content.child(banner);
    }
    content = content.child(footer);

    let max_h = (win_h * 0.85).max(320.0);
    dialog_with(
        cx,
        DIALOG_KEY,
        true,
        content,
        DialogProps::default()
            .max_width(500.0)
            .max_height(max_h)
            .trigger_key(TRIGGER_KEY)
            .title_key("tools/add/title")
            .description_key("tools/add/desc")
            .on_close(|s, _tx| close_and_reset(s)),
    )
}
