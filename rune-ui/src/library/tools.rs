//! `/tools` page: MCP servers, Built-in tools, Tool Categories, Always-ask rules, Add MCP dialog.
//!
//! Ports `crates/desktop/ui/src/components/library/Tools.tsx`, `routes/tools.tsx`,
//! `lib/mcp-hide.ts`, and `components/settings/shared.tsx` (`toastSync`, `Dot`, `Row`).
//!
//! Owned by lane `library-tools`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, ScrollSpec, TextEdit, Tx, col, el, row,
    text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::add_mcp_dialog::{self, AddMcpDialogState};
use crate::library::always_ask_select::{self, secret_ask_label, server_key as always_ask_server_key};
use crate::library::builtins;
use crate::library::mcp_home::{self, HomeActionItem};
use crate::library::origin::{mcp_name_segments, origin_back_band};
use crate::library::router::{ViewHost, navigate_in_host};
use crate::library::tool_categories;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::rpc::capabilities::is_query_supported;
use crate::rpc::discovery::DiscoveryPhase;
use crate::theme::{text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeProps, BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant,
    DialogFooterProps, DialogProps, SelectEntry, SelectOption, SelectProps, SelectSize,
    SwitchProps, badge_with, button_with, dialog_description, dialog_footer, dialog_header,
    dialog_title, dialog_with, select_with, switch_with,
};
use crate::wire;
use crate::wire::methods;
use crate::wire::types::{
    AlwaysAskState, BuiltinCategory, BuiltinTool, Gate, McpAuth, McpHomeAction, McpProgress,
    McpServer, McpState, McpToolInfo, PolicyAction, Risk, SyncResult, ToolCategoryInfo,
};

/// Hint explaining why "Off here" / per-chat switches require an open chat (`CHAT_HINT` in `Tools.tsx`).
pub(crate) const CHAT_HINT: &str = "Open from a chat: ⋯ › Tools… or /tools";

const ANNOTATIONS_VALUE: &str = "annotations";
const NO_CATEGORY_VALUE: &str = "__none__";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolsTab {
    #[default]
    Mcp,
    Builtins,
    Categories,
}

impl ToolsTab {
    fn from_param(tab: Option<&str>) -> Option<Self> {
        match tab?.trim().to_ascii_lowercase().as_str() {
            "mcp" | "servers" => Some(Self::Mcp),
            "builtins" | "builtin" => Some(Self::Builtins),
            "categories" | "category" => Some(Self::Categories),
            _ => None,
        }
    }

    fn as_param(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Builtins => "builtins",
            Self::Categories => "categories",
        }
    }
}

/// Visual tone for inline status notices (replaces Sonner toast in Rune).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeTone {
    Info,
    Success,
    Warning,
    Error,
}

/// One `set_mcp_hidden(session, names, hidden)` operation (`HideOp` in `lib/mcp-hide.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HideOp {
    pub names: Vec<String>,
    pub hidden: bool,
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

    // --- Internal UI & async state (`pub(crate)` for sibling `library-tools` modules) ---
    pub(crate) active_session: Option<String>,
    pub(crate) query_edit: TextEdit,
    pub(crate) builtin_categories: Vec<BuiltinCategory>,
    pub(crate) mcp_progress: Option<McpProgress>,
    pub(crate) strict_offline: Option<bool>,
    pub(crate) strict_offline_loading: bool,
    pub(crate) strict_offline_busy: bool,
    pub(crate) expanded_servers: BTreeSet<String>,
    pub(crate) expanded_builtin_cats: BTreeSet<String>,
    pub(crate) builtin_search_overrides: BTreeMap<String, (String, bool)>,
    pub(crate) expanded_tool_cats: BTreeSet<String>,
    pub(crate) cat_create_label: TextEdit,
    pub(crate) cat_create_desc: TextEdit,
    pub(crate) cat_edit_id: Option<String>,
    pub(crate) cat_edit_label: TextEdit,
    pub(crate) cat_edit_desc: TextEdit,
    pub(crate) cat_confirm_delete: Option<(String, String)>,
    pub(crate) confirm_remove_server: Option<(String, Option<String>)>,
    /// Server name -> `(auth_url, is_local_engine)` while waiting for OAuth completion.
    pub(crate) pending_logins: BTreeMap<String, (String, bool)>,
    pub(crate) syncing: bool,
    pub(crate) mcp_busy: bool,
    pub(crate) builtins_busy: bool,
    pub(crate) categories_busy: bool,
    pub(crate) always_ask_busy: bool,
    /// Draft-chat per-session hides when `session == Some("")` (`useDrafts.settings.hidden`).
    pub(crate) draft_hidden: BTreeMap<String, bool>,
    /// Draft-chat per-session always-ask entries when `session == Some("")`.
    pub(crate) draft_always_ask: BTreeSet<String>,
    pub(crate) notice: Option<(NoticeTone, String)>,
    pub(crate) builtins_loading: bool,
    pub(crate) builtins_error: Option<String>,
    pub(crate) categories_loading: bool,
    pub(crate) categories_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Shared capability, notice, formatting, and ToggleGroup helpers
// ---------------------------------------------------------------------------

/// Capability check mirroring `useQuerySupport`: when OpenRPC discovery is `Ready`, verifies
/// every required method is advertised; when disconnected/headless, returns `true` so static
/// scenes and optimistic renders display full controls.
pub(crate) fn method_supported(s: &State, methods: &[&str]) -> bool {
    let disc = s.rpc.discovery();
    if disc.phase == DiscoveryPhase::Ready {
        is_query_supported(&disc, methods)
    } else {
        true
    }
}

pub(crate) fn set_notice(s: &mut State, tone: NoticeTone, message: impl Into<String>) {
    s.library.tools.notice = Some((tone, message.into()));
}

pub(crate) fn risk_name(r: Risk) -> &'static str {
    match r {
        Risk::ReadOnly => "read-only",
        Risk::Mutating => "mutating",
        Risk::Destructive => "destructive",
    }
}

fn policy_action_name(a: PolicyAction) -> &'static str {
    match a {
        PolicyAction::Allow => "allow",
        PolicyAction::Ask => "ask",
        PolicyAction::Deny => "deny",
    }
}

/// Format a server, tool, or `secret:...` always-ask name (`Name` in `Tools.tsx`).
/// Splits underscore runs cleanly using [`mcp_name_segments`] so long names wrap at `_`/`__`.
pub(crate) fn render_name(name: &str, cx: &Cx<State>, mono: bool) -> El {
    let t = tok(cx);
    let font = if mono {
        text_px(13.0, 18.0, weight::NORMAL).family(crate::theme::font::MONO)
    } else {
        text_sm(weight::MEDIUM)
    };

    if let Some(secret_label) = secret_ask_label(name) {
        return text(secret_label)
            .font(font)
            .color(t.fg_primary)
            .help(name.to_string())
            .wrap();
    }

    let segs = mcp_name_segments(name);
    if segs.len() <= 1 {
        return text(name.to_string())
            .font(font)
            .color(t.fg_primary)
            .wrap();
    }

    // Insert zero-width space (`\u{200B}`) after each underscore-run segment so Rune wraps
    // cleanly at `_`/`__` boundaries, matching `<wbr/>` in `Tools.tsx#Name`.
    let joined = segs.join("\u{200B}");
    text(joined)
        .font(font)
        .color(t.fg_primary)
        .wrap()
}

/// Segmented single-select `ToggleGroup` matching shadcn `ToggleGroup variant="outline" size="sm"`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn toggle_group(
    cx: &Cx<State>,
    key: &str,
    a11y_label: &str,
    value: Option<&str>,
    items: &[(&'static str, &str, bool, Option<&str>)],
    compact: bool,
    disabled: bool,
    on_change: impl Fn(&mut State, &'static str, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let cb: Rc<dyn Fn(&mut State, &'static str, &mut Tx)> = Rc::new(on_change);
    let height = if compact { 28.0 } else { 32.0 };
    let px = if compact { 6.0 } else { 10.0 };
    let font = if compact {
        text_xs(weight::MEDIUM)
    } else {
        text_px(13.0, 18.0, weight::MEDIUM)
    };

    let mut group = row()
        .key(key.to_string())
        .role("radiogroup")
        .label(a11y_label.to_string())
        .shrink_by(0.0)
        .items_center()
        .radius(t.radius)
        .border(1.0, t.border)
        .clip_rounded(t.radius);

    for (idx, &(item_val, item_label, item_disabled, item_tip)) in items.iter().enumerate() {
        let selected = value == Some(item_val);
        let is_disabled = disabled || item_disabled;
        let fill = if selected {
            t.accent
        } else {
            Color::TRANSPARENT
        };
        let fg = if selected {
            t.accent_foreground
        } else if is_disabled {
            t.fg_tertiary
        } else {
            t.fg_secondary
        };

        let mut btn = row()
            .key(format!("{key}/{item_val}"))
            .role("radio")
            .label(item_label.to_string())
            .focusable(!is_disabled)
            .focus_on_press()
            .press_on_return()
            .cursor(if is_disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .h(height)
            .px(px)
            .center()
            .fill(fill)
            .child(text(item_label.to_string()).font(font.clone()).color(fg));

        if idx > 0 {
            btn = btn.border_sides([0.0, 0.0, 0.0, 1.0], t.border);
        }
        if let Some(tip) = item_tip {
            btn = btn.help(tip.to_string());
        }
        if is_disabled {
            btn = btn.opacity(0.5);
        } else {
            if !selected {
                btn = btn.hover_fill(t.muted);
            }
            let cb_item = Rc::clone(&cb);
            btn = btn.on_press(move |s: &mut State, tx: &mut Tx| {
                if !selected {
                    cb_item(s, item_val, tx);
                }
            });
        }
        group = group.child(btn);
    }

    group
}

// ---------------------------------------------------------------------------
// Per-session MCP hide helpers (`lib/mcp-hide.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServerSwitch {
    On,
    Session,
    Always,
}

impl ServerSwitch {
    fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Session => "session",
            Self::Always => "always",
        }
    }
}

fn server_switch(srv: &McpServer) -> ServerSwitch {
    if srv.gate == Some(Gate::Off) {
        return ServerSwitch::Always;
    }
    let live: Vec<&McpToolInfo> = srv
        .tools
        .iter()
        .filter(|t| t.registered.is_some())
        .collect();
    if !live.is_empty() && live.iter().all(|t| t.hidden) {
        ServerSwitch::Session
    } else {
        ServerSwitch::On
    }
}

fn mcp_hide_server_key(server: &str) -> String {
    format!("mcp:{server}")
}

fn registered_tool_names(srv: &McpServer) -> Vec<String> {
    srv.tools
        .iter()
        .filter_map(|t| t.registered.clone())
        .collect()
}

fn server_hide_state(srv: &McpServer) -> &'static str {
    let live: Vec<&McpToolInfo> = srv
        .tools
        .iter()
        .filter(|t| t.registered.is_some())
        .collect();
    let hidden = live.iter().filter(|t| t.hidden).count();
    if hidden == 0 {
        "on"
    } else if hidden == live.len() {
        "off"
    } else {
        "mixed"
    }
}

fn mcp_server_ops(srv: &McpServer, hidden: bool) -> Vec<HideOp> {
    if hidden {
        vec![HideOp {
            names: vec![mcp_hide_server_key(&srv.name)],
            hidden: true,
        }]
    } else {
        let mut names = vec![mcp_hide_server_key(&srv.name)];
        names.extend(registered_tool_names(srv));
        vec![HideOp {
            names,
            hidden: false,
        }]
    }
}

fn mcp_tool_ops(srv: &McpServer, tool: &str, hidden: bool) -> Vec<HideOp> {
    if hidden || server_hide_state(srv) != "off" {
        return vec![HideOp {
            names: vec![tool.to_string()],
            hidden,
        }];
    }
    let others: Vec<String> = registered_tool_names(srv)
        .into_iter()
        .filter(|n| n != tool)
        .collect();
    let mut ops = vec![HideOp {
        names: vec![mcp_hide_server_key(&srv.name), tool.to_string()],
        hidden: false,
    }];
    if !others.is_empty() {
        ops.push(HideOp {
            names: others,
            hidden: true,
        });
    }
    ops
}

fn server_with_draft_hides(srv: &McpServer, draft: &BTreeMap<String, bool>) -> McpServer {
    if draft.is_empty() {
        return srv.clone();
    }
    let server_off = draft
        .get(&mcp_hide_server_key(&srv.name))
        .copied()
        .unwrap_or(false);
    let mut copy = srv.clone();
    for tool in &mut copy.tools {
        if let Some(reg) = tool.registered.as_deref() {
            let per_tool = draft.get(reg).copied().unwrap_or(tool.hidden);
            tool.hidden = server_off || per_tool;
        }
    }
    copy
}

/// Apply `HideOp`s sequentially to `session` (`Some("")` = draft chat, `Some(id)` = live RPC,
/// `None` = refused with notice), then refresh MCP and optionally tool categories.
pub(crate) fn apply_mcp_hide(
    s: &mut State,
    session: Option<String>,
    ops: Vec<HideOp>,
    refresh_categories_too: bool,
) {
    if ops.is_empty() {
        return;
    }
    let Some(sess) = session else {
        set_notice(s, NoticeTone::Error, "Open a chat first");
        return;
    };
    s.library.tools.mcp_busy = true;
    if refresh_categories_too {
        s.library.tools.categories_busy = true;
    }
    run_mcp_hide_steps(s, sess, ops, 0, refresh_categories_too);
}

fn run_mcp_hide_steps(
    s: &mut State,
    session: String,
    ops: Vec<HideOp>,
    idx: usize,
    refresh_categories_too: bool,
) {
    if idx >= ops.len() {
        s.library.tools.mcp_busy = false;
        if refresh_categories_too {
            s.library.tools.categories_busy = false;
            refresh_assigned_views(s, Some(session));
        } else {
            refresh_mcp(s, Some(session.clone()));
            refresh_categories(s, Some(session));
        }
        return;
    }

    let op = ops[idx].clone();
    if session.is_empty() {
        for name in &op.names {
            s.library.tools.draft_hidden.insert(name.clone(), op.hidden);
        }
        run_mcp_hide_steps(s, session, ops, idx + 1, refresh_categories_too);
        return;
    }

    let sess_next = session.clone();
    s.rpc.call::<methods::SetMcpHidden>(
        (session, op.names, op.hidden),
        move |s, res, _tx| match res {
            Ok(()) => run_mcp_hide_steps(s, sess_next, ops, idx + 1, refresh_categories_too),
            Err(err) => {
                s.library.tools.mcp_busy = false;
                if refresh_categories_too {
                    s.library.tools.categories_busy = false;
                }
                set_notice(s, NoticeTone::Error, err.message);
                refresh_mcp(s, Some(sess_next.clone()));
                refresh_categories(s, Some(sess_next));
            }
        },
    );
}

fn switch_server_to(s: &mut State, srv: McpServer, to: ServerSwitch, session: Option<String>) {
    let from = server_switch(&srv);
    match to {
        ServerSwitch::On => {
            if from == ServerSwitch::Session {
                apply_mcp_hide(s, session, mcp_server_ops(&srv, false), false);
            } else if from == ServerSwitch::Always {
                set_mcp_gate(s, srv.name, None, None, session);
            }
        }
        ServerSwitch::Session => {
            apply_mcp_hide(s, session, mcp_server_ops(&srv, true), false);
        }
        ServerSwitch::Always => {
            if from != ServerSwitch::Always {
                set_mcp_gate(s, srv.name, None, Some(Gate::Off), session);
            }
        }
    }
}

fn set_mcp_gate(
    s: &mut State,
    server: String,
    tool: Option<String>,
    gate: Option<Gate>,
    session: Option<String>,
) {
    s.library.tools.mcp_busy = true;
    s.rpc.call::<methods::SetMcpGate>(
        (server, tool, gate),
        move |s, res, _tx| {
            s.library.tools.mcp_busy = false;
            match res {
                Ok(()) => refresh_mcp(s, session),
                Err(err) => set_notice(s, NoticeTone::Error, err.message),
            }
        },
    );
}

fn toast_sync_message(results: &[SyncResult]) -> (NoticeTone, String) {
    if results.is_empty() {
        return (NoticeTone::Info, "No MCP repos to sync".to_string());
    }
    let mut updated = Vec::new();
    let mut errors = Vec::new();
    for r in results {
        if r.status == "updated" {
            updated.push(r.name.as_str());
        } else if r.status.starts_with("error") {
            errors.push(format!("{}: {}", r.name, r.status));
        }
    }
    if !errors.is_empty() {
        return (NoticeTone::Error, errors.join(" · "));
    }
    if updated.is_empty() {
        return (
            NoticeTone::Info,
            format!("All {} MCP repos up to date", results.len()),
        );
    }
    (NoticeTone::Success, format!("Updated {}", updated.join(", ")))
}

// ---------------------------------------------------------------------------
// Data loading & refresh helpers
// ---------------------------------------------------------------------------

fn rpc_session_arg(session: Option<String>) -> Option<String> {
    session.filter(|id| !id.is_empty())
}

pub(crate) fn refresh_mcp(s: &mut State, session: Option<String>) {
    if !method_supported(s, &["list_mcp"]) {
        return;
    }
    s.library.tools.loading = true;
    s.rpc.call::<methods::ListMcp>(
        (rpc_session_arg(session),),
        |s, res, _tx| {
            s.library.tools.loading = false;
            s.library.tools.loaded = true;
            match res {
                Ok(servers) => {
                    s.library.tools.error = None;
                    // Clear any pending login once the server no longer requires auth.
                    for srv in &servers {
                        if srv.auth != McpAuth::Required {
                            s.library.tools.pending_logins.remove(&srv.name);
                        }
                    }
                    s.library.tools.mcp_servers = servers;
                }
                Err(err) => {
                    s.library.tools.error = Some(err.message);
                }
            }
        },
    );
}

pub(crate) fn refresh_mcp_status(s: &mut State) {
    if !method_supported(s, &["mcp_status"]) {
        return;
    }
    s.rpc.call::<methods::McpStatus>((), |s, res, _tx| {
        if let Ok(progress) = res {
            s.library.tools.mcp_progress = Some(progress);
        }
    });
}

pub(crate) fn refresh_builtins(s: &mut State, session: Option<String>) {
    if !method_supported(s, &["list_builtins"]) {
        return;
    }
    s.library.tools.builtins_loading = true;
    s.rpc.call::<methods::ListBuiltins>(
        (rpc_session_arg(session),),
        |s, res, _tx| {
            s.library.tools.builtins_loading = false;
            match res {
                Ok(cats) => {
                    s.library.tools.builtins_error = None;
                    // Keep frozen `pub builtins: Vec<BuiltinTool>` populated in sync.
                    let flat: Vec<BuiltinTool> =
                        cats.iter().flat_map(|c| c.tools.iter().cloned()).collect();
                    s.library.tools.builtins = flat;
                    s.library.tools.builtin_categories = cats;
                }
                Err(err) => {
                    s.library.tools.builtins_error = Some(err.message);
                }
            }
        },
    );
}

pub(crate) fn refresh_categories(s: &mut State, session: Option<String>) {
    if !method_supported(s, &["list_tool_categories"]) {
        return;
    }
    s.library.tools.categories_loading = true;
    s.rpc.call::<methods::ListToolCategories>(
        (rpc_session_arg(session),),
        |s, res, _tx| {
            s.library.tools.categories_loading = false;
            match res {
                Ok(cats) => {
                    s.library.tools.categories_error = None;
                    s.library.tools.categories = cats;
                }
                Err(err) => {
                    s.library.tools.categories_error = Some(err.message);
                }
            }
        },
    );
}

pub(crate) fn refresh_always_ask(s: &mut State, session: Option<String>) {
    if !method_supported(s, &["get_always_ask"]) {
        return;
    }
    s.rpc.call::<methods::GetAlwaysAsk>(
        (rpc_session_arg(session),),
        |s, res, _tx| {
            if let Ok(state) = res {
                s.library.tools.always_ask = Some(state);
            }
        },
    );
}

fn refresh_strict_offline(s: &mut State) {
    if !method_supported(s, &["mcp_apps_strict_offline_get"]) {
        return;
    }
    s.library.tools.strict_offline_loading = true;
    s.rpc.call::<methods::McpAppsStrictOfflineGet>((), |s, res, _tx| {
        s.library.tools.strict_offline_loading = false;
        if let Ok(resp) = res {
            s.library.tools.strict_offline = Some(resp.strict_offline);
        }
    });
}

pub(crate) fn refresh_assigned_views(s: &mut State, session: Option<String>) {
    refresh_categories(s, session.clone());
    refresh_mcp(s, session.clone());
    refresh_builtins(s, session);
}

// ---------------------------------------------------------------------------
// Frozen lifecycle hooks
// ---------------------------------------------------------------------------

pub fn start(_s: &mut State) {}

pub fn ensure_loaded(s: &mut State) {
    // Parse `?tab=` and `?session=` from the active route if we are on `/tools`.
    if let crate::app::Route::View(raw) = &s.route
        && let crate::library::router::LibraryRoute::Tools { tab, session } =
            crate::library::router::parse_view_path(raw)
    {
        if let Some(parsed) = ToolsTab::from_param(tab.as_deref()) {
            s.library.tools.active_tab = parsed;
        }
        if s.library.tools.active_session != session {
            s.library.tools.active_session = session;
            s.library.tools.loaded = false;
        }
    }

    if s.library.tools.loaded || s.library.tools.loading {
        return;
    }
    let session = s.library.tools.active_session.clone();
    refresh_mcp(s, session.clone());
    refresh_mcp_status(s);
    refresh_builtins(s, session.clone());
    refresh_categories(s, session.clone());
    refresh_always_ask(s, session);
    refresh_strict_offline(s);
}

pub fn on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx) {
    add_mcp_dialog::on_event(s, ev, tx);
    match ev {
        wire::Event::ToolsMcpProgress(progress) => {
            for connected_name in &progress.connected {
                s.library.tools.pending_logins.remove(connected_name);
            }
            s.library.tools.mcp_progress = Some(progress.clone());
            if s.library.tools.loaded {
                let sess = s.library.tools.active_session.clone();
                refresh_mcp(s, sess);
            }
        }
        wire::Event::AgentLogin(login) => {
            let had_pending = s
                .library
                .tools
                .pending_logins
                .remove(&login.provider)
                .is_some();
            let is_mcp_server = s
                .library
                .tools
                .mcp_servers
                .iter()
                .any(|srv| srv.name == login.provider);
            if had_pending || is_mcp_server {
                if let Some(err) = login.error.as_deref() {
                    set_notice(s, NoticeTone::Error, err.to_string());
                } else {
                    set_notice(
                        s,
                        NoticeTone::Success,
                        format!("Signed in to {}", login.provider),
                    );
                }
                let sess = s.library.tools.active_session.clone();
                refresh_mcp(s, sess);
            }
        }
        _ => {}
    }
}

pub fn poll(_s: &mut State, _now: f64, _tx: &mut Tx) -> bool {
    false
}

pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if add_mcp_dialog::on_key(s, k, tx) {
        return true;
    }
    if k.key == Key::Escape {
        if s.library.tools.confirm_remove_server.is_some() {
            s.library.tools.confirm_remove_server = None;
            return true;
        }
        if s.library.tools.cat_confirm_delete.is_some() {
            s.library.tools.cat_confirm_delete = None;
            return true;
        }
        if s.library.tools.cat_edit_id.is_some() {
            s.library.tools.cat_edit_id = None;
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Top-level `/tools` page view
// ---------------------------------------------------------------------------

pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    tab: Option<&str>,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let active_tab = ToolsTab::from_param(tab).unwrap_or(ts.active_tab);
    let effective_session = session.or(ts.active_session.as_deref());

    let mut page = col()
        .key("library/tools/page")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_page);

    // Origin back band ("← Library") when opened from `/library`, else top chrome header.
    if let Some(back_band) = origin_back_band(s, cx, host) {
        page = page.child(back_band);
    } else {
        page = page.child(render_top_bar(s, cx, host));
    }

    // Inner scrollable page body.
    let mut inner = col()
        .key("library/tools/inner")
        .w_full()
        .max_w(820.0)
        .px(20.0)
        .py(16.0)
        .gap(16.0);

    // 3-tab bar synced with `?tab=`.
    inner = inner.child(render_tab_bar(s, cx, active_tab, effective_session, host));

    // Inline dismissible notice banner (sync result, errors, OAuth status).
    if let Some((tone, ref msg)) = ts.notice {
        inner = inner.child(render_notice_banner(cx, tone, msg));
    }

    // Live `McpProgress` banner whenever any server is actively connecting.
    if let Some(progress) = ts.mcp_progress.as_ref()
        && !progress.connecting.is_empty()
    {
        inner = inner.child(render_progress_banner(cx, progress));
    }

    // Active tab panel.
    let tab_body = match active_tab {
        ToolsTab::Mcp => render_mcp_panel(s, cx, effective_session),
        ToolsTab::Builtins => builtins::view(s, cx, effective_session),
        ToolsTab::Categories => tool_categories::view_for_session(s, cx, effective_session),
    };
    inner = inner.child(tab_body);

    let scroll = col()
        .key("library/tools/scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(inner);

    page = page.child(scroll);

    // Portaled Add MCP Server modal.
    page = page.child(add_mcp_dialog::view(s, cx));

    // Portaled Remove MCP Server confirmation dialog.
    if let Some((srv_name, srv_repo)) = ts.confirm_remove_server.clone() {
        page = page.child(render_remove_server_dialog(
            s,
            cx,
            srv_name,
            srv_repo,
            effective_session,
        ));
    }

    page
}

fn render_top_bar(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let inside_tile = matches!(host, ViewHost::Tile { .. });
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;

    let height = if inside_tile { 40.0 } else { 52.0 };
    let leading_pad = if inside_tile {
        12.0
    } else {
        let corner = corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            s.new_chat.is_popout,
            false,
        );
        cx.chrome_insets().leading.max(corner)
    };
    let trailing_pad = if inside_tile {
        12.0
    } else {
        cx.chrome_insets().trailing.max(12.0)
    };

    let show_sidebar_lead = !inside_tile
        && !s.new_chat.is_popout
        && header_toggle(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
        );

    let mut header = row()
        .key("library/tools/top-bar")
        .w_full()
        .h(height)
        .pl(leading_pad)
        .pr(trailing_pad)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if show_sidebar_lead {
        header = header.child(
            row()
                .key("library/tools/top-bar/sidebar-lead")
                .items_center()
                .child(search_trigger(s, cx))
                .child(sidebar_toggle(s, cx)),
        );
    }

    header = header.child(
        row()
            .key("library/tools/top-bar/title")
            .items_center()
            .gap(8.0)
            .child(icons::wrench(16.0, t.fg_tertiary))
            .child(
                text("Tools")
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.foreground),
            ),
    );

    let mut drag_spacer = el()
        .key("library/tools/top-bar/drag-spacer")
        .grow(1.0)
        .min_w(0.0)
        .h_full();
    if !inside_tile && !s.new_chat.is_popout {
        drag_spacer = drag_spacer.window_drag();
    }
    header.child(drag_spacer)
}

fn render_tab_bar(
    s: &State,
    cx: &Cx<State>,
    active_tab: ToolsTab,
    session: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let builtin_count: usize = if !ts.builtin_categories.is_empty() {
        ts.builtin_categories.iter().map(|c| c.tools.len()).sum()
    } else {
        ts.builtins.len()
    };

    let tabs = [
        (ToolsTab::Mcp, "MCP Servers", ts.mcp_servers.len()),
        (ToolsTab::Builtins, "Builtins", builtin_count),
        (ToolsTab::Categories, "Categories", ts.categories.len()),
    ];

    let mut bar = row()
        .key("library/tools/tabs")
        .role("tablist")
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(4.0)
        .pb(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    for (tab_kind, label, count) in tabs {
        let is_active = active_tab == tab_kind;
        let fg = if is_active {
            t.fg_primary
        } else {
            t.fg_secondary
        };
        let icon_color = if is_active {
            t.fg_primary
        } else {
            t.fg_tertiary
        };
        let icon = match tab_kind {
            ToolsTab::Mcp => icons::server(14.0, icon_color),
            ToolsTab::Builtins => icons::blocks(14.0, icon_color),
            ToolsTab::Categories => icons::folder_kanban(14.0, icon_color),
        };
        let fill = if is_active {
            t.bg_layer_2
        } else {
            Color::TRANSPARENT
        };

        let host_owned = host.clone();
        let sess_owned = session.map(str::to_string);
        let mut tab_btn = row()
            .key(format!("library/tools/tab/{}", tab_kind.as_param()))
            .role("tab")
            .label(label.to_string())
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .h(32.0)
            .px(10.0)
            .gap(6.0)
            .items_center()
            .radius(t.radius)
            .fill(fill)
            .hover_fill(t.bg_layer_2)
            .child(icon)
            .child(
                text(label.to_string())
                    .font(text_px(
                        13.0,
                        18.0,
                        if is_active {
                            weight::SEMIBOLD
                        } else {
                            weight::MEDIUM
                        },
                    ))
                    .color(fg),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.library.tools.active_tab = tab_kind;
                let path = match sess_owned.as_deref() {
                    Some(sess) if !sess.is_empty() => {
                        format!("/tools?tab={}&session={sess}", tab_kind.as_param())
                    }
                    _ => format!("/tools?tab={}", tab_kind.as_param()),
                };
                navigate_in_host(s, &host_owned, &path, tx);
            });

        if count > 0 {
            tab_btn = tab_btn.child(
                text(count.to_string())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }

        bar = bar.child(tab_btn);
    }

    bar
}

fn render_notice_banner(cx: &Cx<State>, tone: NoticeTone, msg: &str) -> El {
    let t = tok(cx);
    let (bg, border, fg) = match tone {
        NoticeTone::Success => (t.status_success_bg, t.status_success_border, t.status_success_fg),
        NoticeTone::Warning => (t.status_warning_bg, t.status_warning_border, t.status_warning_fg),
        NoticeTone::Error => (t.status_danger_bg, t.status_danger_border, t.status_danger_fg),
        NoticeTone::Info => (t.status_info_bg, t.status_info_border, t.status_info_fg),
    };

    row()
        .key("library/tools/notice")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(t.radius)
        .fill(bg)
        .border(1.0, border)
        .child(
            text(msg.to_string())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(
            button_with(
                cx,
                ButtonContent::Icon(icons::x(14.0, fg)),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key("library/tools/notice/dismiss")
                    .a11y_label("Dismiss notice"),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.library.tools.notice = None;
            }),
        )
}

fn render_progress_banner(cx: &Cx<State>, progress: &McpProgress) -> El {
    let t = tok(cx);
    let label = format!("Connecting MCP servers: {}", progress.connecting.join(", "));
    let spinner = icons::loader_circle(14.0, t.status_info_fg)
        .looping(LoopSpec::rotation(1.0).essential(true))
        .shrink_by(0.0);

    row()
        .key("library/tools/mcp-progress")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(t.radius)
        .fill(t.status_info_bg)
        .border(1.0, t.status_info_border)
        .child(spinner)
        .child(
            text(label)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.status_info_fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

// ---------------------------------------------------------------------------
// MCP Servers tab (`Tools.tsx`)
// ---------------------------------------------------------------------------

fn render_mcp_panel(s: &State, cx: &mut Cx<State>, session: Option<&str>) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let can_categorize = method_supported(s, &["list_tool_categories", "set_mcp_category"]);
    let can_sync = method_supported(s, &["sync_mcp"]);
    let can_strict_offline = method_supported(
        s,
        &["mcp_apps_strict_offline_get", "mcp_apps_strict_offline_set"],
    );

    let mesh = s.pickers.mesh.as_ref().or(s.new_chat.mesh.as_ref());
    let mesh_loaded = s.pickers.mesh_loaded || s.new_chat.mesh.is_some();
    let machines = mcp_home::engines_from_mesh(mesh, mesh_loaded);

    let mut section = col().key("library/tools/mcp").w_full().gap(4.0);

    // Header row: "Servers" + Sync + Add.
    let mut header_actions = row().items_center().gap(6.0);
    if can_sync {
        let mut sync_icon = icons::refresh_cw(14.0, t.fg_secondary);
        if ts.syncing {
            sync_icon = sync_icon.looping(LoopSpec::rotation(1.0).essential(true));
        }
        let sess_sync = session.map(str::to_string);
        header_actions = header_actions.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: sync_icon,
                    text: "Sync".to_string(),
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                    .key("library/tools/mcp/sync")
                    .has_svg(true)
                    .disabled(ts.syncing),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.library.tools.syncing {
                    return;
                }
                s.library.tools.syncing = true;
                let sess_cb = sess_sync.clone();
                s.rpc.call::<methods::SyncMcp>((), move |s, res, _tx| {
                    s.library.tools.syncing = false;
                    match res {
                        Ok(results) => {
                            let (tone, msg) = toast_sync_message(&results);
                            set_notice(s, tone, msg);
                            refresh_mcp(s, sess_cb);
                        }
                        Err(err) => set_notice(s, NoticeTone::Error, err.message),
                    }
                });
            }),
        );
    }

    let sess_add = session.map(str::to_string);
    header_actions = header_actions.child(
        button_with(
            cx,
            ButtonContent::IconText {
                icon: icons::plus(14.0, t.fg_primary),
                text: "Add".to_string(),
            },
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key(add_mcp_dialog::TRIGGER_KEY)
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            add_mcp_dialog::open_dialog(s, sess_add.clone());
        }),
    );

    section = section.child(
        row()
            .key("library/tools/mcp/heading")
            .w_full()
            .items_center()
            .justify_between()
            .pb(4.0)
            .child(
                text("Servers")
                    .font(text_px(15.0, 22.0, weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(header_actions),
    );

    // Search input filtering MCP servers & their tools (backed by frozen `query`).
    let search_input = text_input(&ts.query_edit, text_sm(weight::NORMAL))
        .key("library/tools/mcp/search-input")
        .single_line()
        .align_y(Align::Center)
        .h_full()
        .label("Search MCP servers and tools")
        .placeholder("Search MCP servers and tools", t.fg_tertiary)
        .color(t.fg_primary)
        .caret(t.fg_primary, t.primary.alpha(0.25))
        .grow(1.0)
        .min_w(0.0)
        .on_edit(|s: &mut State| &mut s.library.tools.query_edit)
        .on_input_change(|s: &mut State, _tx: &mut Tx| {
            s.library.tools.query = s.library.tools.query_edit.text().to_string();
        })
        .on_input_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Escape && !s.library.tools.query.is_empty() {
                s.library.tools.query_edit.clear();
                s.library.tools.query.clear();
                true
            } else {
                false
            }
        });

    let search_box = row()
        .key("library/tools/mcp/search-wrap")
        .w_full()
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(10.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.input)
        .child(icons::search(16.0, t.fg_tertiary).shrink_by(0.0))
        .child(search_input);

    section = section.child(el().w_full().py(6.0).child(search_box));

    // `homes_problem` warning banner.
    if let Some(problem) = ts
        .mcp_progress
        .as_ref()
        .and_then(|p| p.homes_problem.as_deref())
        .filter(|p| !p.is_empty())
    {
        section = section.child(
            text(format!(
                "{problem} — homes stay as they were and nothing is written until it reads again."
            ))
            .font(text_px(13.0, 18.0, weight::NORMAL))
            .color(t.destructive)
            .wrap()
            .py(6.0),
        );
    }

    if let Some(err) = ts.error.as_deref() {
        section = section.child(
            text(err)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.destructive)
                .wrap()
                .py(6.0),
        );
    }
    if let Some(err) = ts.categories_error.as_deref() {
        section = section.child(
            text(err)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.destructive)
                .wrap()
                .py(6.0),
        );
    }

    if ts.loading && ts.mcp_servers.is_empty() {
        section = section.child(
            text("Loading…")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .py(8.0),
        );
    }

    let q = ts.query.trim().to_lowercase();
    let visible_servers: Vec<McpServer> = ts
        .mcp_servers
        .iter()
        .filter(|srv| {
            if q.is_empty() {
                return true;
            }
            srv.name.to_lowercase().contains(&q)
                || srv
                    .repo
                    .as_deref()
                    .is_some_and(|r| r.to_lowercase().contains(&q))
                || srv
                    .home_name
                    .as_deref()
                    .is_some_and(|h| h.to_lowercase().contains(&q))
                || srv.tools.iter().any(|tool| {
                    tool.name.to_lowercase().contains(&q)
                        || tool.description.to_lowercase().contains(&q)
                })
        })
        .map(|srv| {
            if session == Some("") {
                server_with_draft_hides(srv, &ts.draft_hidden)
            } else {
                srv.clone()
            }
        })
        .collect();

    if !ts.loading && ts.error.is_none() && ts.mcp_servers.is_empty() {
        section = section.child(
            text("No tool servers yet. An MCP server gives the harness tools (files, browsers, APIs…); add one with a git URL or a JSON entry.")
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else if !ts.mcp_servers.is_empty() && visible_servers.is_empty() {
        section = section.child(
            text(format!("No MCP server matches \"{}\".", ts.query.trim()))
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .py(12.0),
        );
    } else {
        let total = visible_servers.len();
        for (idx, srv) in visible_servers.into_iter().enumerate() {
            section = section.child(render_server_row(
                s,
                cx,
                &srv,
                session,
                machines.as_deref(),
                can_categorize,
                idx + 1 == total,
            ));
        }
    }

    // Strict offline MCP Apps footer row (Settings / no-session scope).
    if session.is_none() && can_strict_offline {
        let checked = ts.strict_offline.unwrap_or(false);
        let disabled = ts.strict_offline_loading || ts.strict_offline_busy;
        let next_on = !checked;
        let strict_row = row()
            .key("library/tools/mcp/strict-offline")
            .w_full()
            .mt(16.0)
            .pt(12.0)
            .gap(16.0)
            .items_center()
            .justify_between()
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text("Strict offline MCP Apps")
                            .font(text_sm(weight::MEDIUM))
                            .color(t.fg_primary),
                    )
                    .child(
                        text("Block external network domains declared by connected MCP App views (zero-egress sandbox).")
                            .font(text_px(13.0, 18.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap(),
                    ),
            )
            .child(
                switch_with(
                    cx,
                    "library/tools/mcp/strict-offline-switch",
                    checked,
                    SwitchProps::default()
                        .disabled(disabled)
                        .a11y_label("Strict offline MCP Apps"),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if s.library.tools.strict_offline_busy {
                        return;
                    }
                    s.library.tools.strict_offline_busy = true;
                    s.rpc.call::<methods::McpAppsStrictOfflineSet>(
                        (next_on,),
                        |s, res, _tx| {
                            s.library.tools.strict_offline_busy = false;
                            match res {
                                Ok(resp) => {
                                    s.library.tools.strict_offline = Some(resp.strict_offline);
                                }
                                Err(err) => set_notice(s, NoticeTone::Error, err.message),
                            }
                        },
                    );
                }),
            );
        section = section.child(strict_row);
    }

    section
}

#[allow(clippy::too_many_arguments)]
fn render_server_row(
    s: &State,
    cx: &mut Cx<State>,
    srv: &McpServer,
    session: Option<&str>,
    machines: Option<&[(String, String, bool)]>,
    can_categorize: bool,
    is_last: bool,
) -> El {
    let t = tok(cx);
    let ts = &s.library.tools;
    let narrow = cx.window_width() < 640.0;

    let is_open = ts.expanded_servers.contains(&srv.name)
        || ts.expanded_server.as_deref() == Some(srv.name.as_str());
    let sw = server_switch(srv);
    let live = srv.tools.iter().any(|tool| tool.registered.is_some());
    let is_on = sw != ServerSwitch::Always && srv.connected;

    let status_label = if sw == ServerSwitch::Always {
        "off".to_string()
    } else if srv.connected {
        "connected".to_string()
    } else if srv.auth == McpAuth::Required {
        "login required".to_string()
    } else {
        mcp_home::state_text(srv, machines.unwrap_or(&[]))
    };

    let dot_color = if is_on {
        t.status_success_fg
    } else if srv.state == McpState::Connecting {
        t.status_warning_fg
    } else if matches!(srv.state, McpState::Error | McpState::UnavailableHere) {
        t.status_danger_fg
    } else {
        t.fg_tertiary
    };

    let make_status_chip = |cx: &Cx<State>| {
        let t = tok(cx);
        row()
            .shrink_by(0.0)
            .items_center()
            .gap(6.0)
            .child(el().size(8.0, 8.0).radius(999.0).fill(dot_color).shrink_by(0.0))
            .child(
                text(status_label)
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_secondary),
            )
    };

    let mut chevron = icons::chevron_right(16.0, t.fg_tertiary).shrink_by(0.0);
    if is_open {
        chevron = chevron.rotate(std::f32::consts::FRAC_PI_2);
    }

    let can_expand = !srv.tools.is_empty();
    let toggle_name = srv.name.clone();
    let mut trigger = row()
        .key(format!("library/tools/mcp/srv/{}/trigger", srv.name))
        .role("button")
        .label(srv.name.clone())
        .focusable(can_expand)
        .focus_on_press()
        .press_on_return()
        .cursor(if can_expand {
            Cursor::Pointer
        } else {
            Cursor::Default
        })
        .grow(1.0)
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gaps(4.0, 8.0)
        .fill(Color::TRANSPARENT)
        .child(chevron)
        .child(render_name(&srv.name, cx, false))
        .child(
            text(if srv.connected {
                format!("{} tools", srv.tools.len())
            } else {
                "–".to_string()
            })
            .font(text_px(13.0, 18.0, weight::NORMAL))
            .color(t.fg_tertiary)
            .shrink_by(0.0),
        );

    if let Some(repo) = srv.repo.as_deref() {
        trigger = trigger.child(badge_with(
            cx,
            format!("⟳ {repo}"),
            BadgeProps::new(BadgeVariant::Outline),
        ));
    }
    if let Some(engines) = machines {
        trigger = trigger.child(badge_with(
            cx,
            mcp_home::home_chip(srv, engines),
            BadgeProps::new(BadgeVariant::Outline),
        ));
    }
    if can_expand {
        trigger = trigger.on_press(move |s: &mut State, _tx: &mut Tx| {
            let currently_open = s.library.tools.expanded_servers.contains(&toggle_name)
                || s.library.tools.expanded_server.as_deref() == Some(toggle_name.as_str());
            if currently_open {
                s.library.tools.expanded_servers.remove(&toggle_name);
                if s.library.tools.expanded_server.as_deref() == Some(toggle_name.as_str()) {
                    s.library.tools.expanded_server = None;
                }
            } else {
                s.library.tools.expanded_servers.insert(toggle_name.clone());
                s.library.tools.expanded_server = Some(toggle_name.clone());
            }
        });
    }

    let remove_name = srv.name.clone();
    let remove_repo = srv.repo.clone();
    let remove_btn = button_with(
        cx,
        ButtonContent::Icon(icons::trash_2(14.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
            .key(format!("library/tools/mcp/srv/{}/remove", srv.name))
            .a11y_label(format!("Remove {}", srv.name)),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.library.tools.confirm_remove_server = Some((remove_name.clone(), remove_repo.clone()));
    });

    let mut top_row = row()
        .w_full()
        .items_center()
        .gap(12.0)
        .child(trigger);
    if !narrow {
        top_row = top_row.child(make_status_chip(cx));
    }
    top_row = top_row.child(remove_btn);

    // Controls row (`mt-2 ml-6 flex-wrap items-center gap-2`).
    let session_hint = if session.is_none() {
        Some(CHAT_HINT)
    } else if !live {
        Some("Not connected")
    } else {
        None
    };

    let srv_for_switch = srv.clone();
    let sess_for_switch = session.map(str::to_string);
    let mut switch_group = toggle_group(
        cx,
        &format!("library/tools/mcp/srv/{}/switch", srv.name),
        &format!("{}: on or off", srv.name),
        Some(sw.as_str()),
        &[
            ("on", "On", ts.mcp_busy, None),
            (
                "session",
                "Off here",
                ts.mcp_busy || session_hint.is_some(),
                session_hint,
            ),
            ("always", "Off always", ts.mcp_busy, None),
        ],
        false,
        ts.mcp_busy,
        move |s: &mut State, val: &'static str, _tx: &mut Tx| {
            let to = match val {
                "on" => ServerSwitch::On,
                "session" => ServerSwitch::Session,
                "always" => ServerSwitch::Always,
                _ => return,
            };
            switch_server_to(s, srv_for_switch.clone(), to, sess_for_switch.clone());
        },
    );
    if let Some(tip) = session_hint {
        switch_group = switch_group.help(tip);
    }

    let srv_gate_name = srv.name.clone();
    let sess_gate = session.map(str::to_string);
    let gate_select = render_gate_select(
        s,
        cx,
        &format!("library/tools/mcp/srv/{}/gate", srv.name),
        match srv.gate {
            Some(Gate::Off) => None,
            other => other,
        },
        false,
        sw == ServerSwitch::Always || ts.mcp_busy,
        move |s: &mut State, next_gate: Option<Gate>, _tx: &mut Tx| {
            set_mcp_gate(s, srv_gate_name.clone(), None, next_gate, sess_gate.clone());
        },
    );

    let mut controls = row()
        .key(format!("library/tools/mcp/srv/{}/controls", srv.name))
        .mt(8.0)
        .ml(24.0)
        .flex_wrap()
        .items_center()
        .gap(8.0);

    if narrow {
        controls = controls.child(make_status_chip(cx));
    }
    controls = controls.child(switch_group).child(gate_select);

    if can_categorize {
        controls = controls.child(render_category_select(s, cx, &srv.name, session));
    }

    controls = controls.child(always_ask_select::view(
        s,
        cx,
        &always_ask_server_key(&srv.name),
        session,
        false,
    ));

    // OAuth Log in / Log out buttons when `srv.auth != McpAuth::None`.
    if srv.auth != McpAuth::None {
        if srv.auth == McpAuth::LoggedIn {
            controls = controls.child(
                text("logged in")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_secondary),
            );
        }
        let is_login = srv.auth == McpAuth::Required;
        let auth_srv = srv.name.clone();
        let sess_auth = session.map(str::to_string);
        controls = controls.child(
            button_with(
                cx,
                if is_login { "Log in" } else { "Log out" },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("library/tools/mcp/srv/{}/auth", srv.name))
                    .disabled(ts.mcp_busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.library.tools.mcp_busy {
                    return;
                }
                s.library.tools.mcp_busy = true;
                let name = auth_srv.clone();
                if is_login {
                    let is_local = s
                        .pickers
                        .mesh
                        .as_ref()
                        .map(|_| true)
                        .unwrap_or(true);
                    let name_cb = name.clone();
                    s.rpc.call::<methods::McpLogin>((name,), move |s, res, tx| {
                        s.library.tools.mcp_busy = false;
                        match res {
                            Ok(url) => {
                                let _ = tx.open_url(&url);
                                s.library
                                    .tools
                                    .pending_logins
                                    .insert(name_cb, (url, is_local));
                            }
                            Err(err) => set_notice(s, NoticeTone::Error, err.message),
                        }
                    });
                } else {
                    let sess_cb = sess_auth.clone();
                    s.rpc.call::<methods::McpLogout>((name,), move |s, res, _tx| {
                        s.library.tools.mcp_busy = false;
                        match res {
                            Ok(()) => refresh_mcp(s, sess_cb),
                            Err(err) => set_notice(s, NoticeTone::Error, err.message),
                        }
                    });
                }
            }),
        );
    }

    // Start / Retry button when server is in error/unavailable state and not disabled.
    if sw != ServerSwitch::Always
        && matches!(srv.state, McpState::Error | McpState::UnavailableHere)
        && method_supported(s, &["mcp_start"])
    {
        let start_srv = srv.name.clone();
        let sess_start = session.map(str::to_string);
        controls = controls.child(
            button_with(
                cx,
                ButtonContent::IconText {
                    icon: icons::plug_zap(14.0, t.fg_primary),
                    text: "Start".to_string(),
                },
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                    .key(format!("library/tools/mcp/srv/{}/start", srv.name))
                    .has_svg(true)
                    .disabled(ts.mcp_busy),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.library.tools.mcp_busy {
                    return;
                }
                s.library.tools.mcp_busy = true;
                let name = start_srv.clone();
                let sess_cb = sess_start.clone();
                s.rpc.call::<methods::McpStart>((name,), move |s, res, _tx| {
                    s.library.tools.mcp_busy = false;
                    match res {
                        Ok(()) => refresh_mcp(s, sess_cb),
                        Err(err) => set_notice(s, NoticeTone::Error, err.message),
                    }
                });
            }),
        );
    }

    // Home machine buttons (`Run everywhere`, `Only on <home>`, `Move home here`, `Turn off / on here`).
    if let Some(engines) = machines {
        for item in mcp_home::home_actions(srv, engines) {
            controls = controls.child(render_home_button(
                s,
                cx,
                &srv.name,
                item,
                session,
            ));
        }
    }

    let mut container = col()
        .key(format!("library/tools/mcp/srv/{}", srv.name))
        .w_full()
        .py(12.0)
        .child(top_row)
        .child(controls);

    if !is_last {
        container = container.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }

    if let Some(reason) = srv.reason.as_deref().filter(|r| !r.is_empty()) {
        container = container.child(
            text(reason.to_string())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap()
                .mt(4.0)
                .ml(24.0),
        );
    }

    // Pending OAuth URL helper line.
    if srv.auth == McpAuth::Required
        && let Some((url, is_local)) = ts.pending_logins.get(&srv.name)
    {
        let engine_name = s
            .pickers
            .mesh
            .as_ref()
            .or(s.new_chat.mesh.as_ref())
            .map(|m| m.self_name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("node");
        let prefix = if *is_local {
            "Browser didn't open? ".to_string()
        } else {
            format!("Sign in from the node ({engine_name}): ")
        };
        let url_open = url.clone();
        container = container.child(
            row()
                .key(format!("library/tools/mcp/srv/{}/pending-auth", srv.name))
                .mt(4.0)
                .ml(24.0)
                .flex_wrap()
                .items_center()
                .gap(6.0)
                .child(
                    text(prefix)
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_secondary),
                )
                .child(
                    text(url.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_primary)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::IconText {
                            icon: icons::external_link(12.0, t.fg_primary),
                            text: "Open".to_string(),
                        },
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                            .key(format!("library/tools/mcp/srv/{}/open-auth", srv.name))
                            .has_svg(true),
                    )
                    .on_press(move |_s: &mut State, tx: &mut Tx| {
                        let _ = tx.open_url(&url_open);
                    }),
                ),
        );
    }

    // Expanded tool list.
    if is_open && !srv.tools.is_empty() {
        let mut tools_col = col()
            .key(format!("library/tools/mcp/srv/{}/tools", srv.name))
            .mt(8.0)
            .ml(24.0);
        let len = srv.tools.len();
        for (idx, tool) in srv.tools.iter().enumerate() {
            tools_col = tools_col.child(render_mcp_tool_row(
                s,
                cx,
                srv,
                tool,
                session,
                idx + 1 == len,
            ));
        }
        container = container.child(tools_col);
    }

    container
}

fn render_home_button(
    s: &State,
    cx: &Cx<State>,
    server: &str,
    item: HomeActionItem,
    session: Option<&str>,
) -> El {
    let srv = server.to_string();
    let act = item.action;
    let sess = session.map(str::to_string);
    let variant = if item.pressed {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Outline
    };
    button_with(
        cx,
        item.label.clone(),
        ButtonProps::new(variant, ButtonSize::Sm)
            .key(format!("library/tools/mcp/srv/{server}/home/{}", item.label))
            .disabled(s.library.tools.mcp_busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        if s.library.tools.mcp_busy {
            return;
        }
        s.library.tools.mcp_busy = true;
        let sess_cb = sess.clone();
        s.rpc.call::<methods::SetMcpHome>(
            (srv.clone(), act),
            move |s, res, _tx| {
                s.library.tools.mcp_busy = false;
                match res {
                    Ok(()) => refresh_mcp(s, sess_cb),
                    Err(err) => set_notice(s, NoticeTone::Error, err.message),
                }
            },
        );
    })
}

fn render_mcp_tool_row(
    s: &State,
    cx: &mut Cx<State>,
    srv: &McpServer,
    tool: &McpToolInfo,
    session: Option<&str>,
    is_last: bool,
) -> El {
    let t = tok(cx);
    let narrow = cx.window_width() < 640.0;

    let risk_str = if tool.gate == Some(Gate::Off) {
        String::new()
    } else {
        let star = if tool.gate.is_some() { "*" } else { "" };
        format!(
            "{}{} ({})",
            risk_name(tool.risk),
            star,
            policy_action_name(tool.action)
        )
    };

    let mut name_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_baseline()
        .gaps(2.0, 8.0)
        .child(render_name(&tool.name, cx, false));

    if let Some(reg) = tool.registered.as_deref()
        && reg != tool.name
    {
        name_row = name_row.child(
            row()
                .items_baseline()
                .gap(4.0)
                .child(
                    text("as")
                        .font(text_px(13.0, 18.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(render_name(reg, cx, false)),
        );
    }

    let info_col = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(name_row)
        .child(
            text(tool.description.clone())
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );

    let srv_gate = srv.name.clone();
    let tool_gate = tool.name.clone();
    let sess_gate = session.map(str::to_string);
    let gate_el = render_gate_select(
        s,
        cx,
        &format!("library/tools/mcp/tool/{}/{}/gate", srv.name, tool.name),
        tool.gate,
        true,
        s.library.tools.mcp_busy,
        move |s: &mut State, next_gate: Option<Gate>, _tx: &mut Tx| {
            set_mcp_gate(
                s,
                srv_gate.clone(),
                Some(tool_gate.clone()),
                next_gate,
                sess_gate.clone(),
            );
        },
    );

    let ask_name = tool.registered.as_deref().unwrap_or(&tool.name);
    let ask_el = always_ask_select::view(s, cx, ask_name, session, false);

    let switch_disabled =
        session.is_none() || tool.registered.is_none() || s.library.tools.mcp_busy;
    let srv_hide = srv.clone();
    let reg_hide = tool.registered.clone();
    let sess_hide = session.map(str::to_string);
    let next_hidden = !tool.hidden; // checked = !tool.hidden -> toggling flips hidden
    let mut vis_switch = switch_with(
        cx,
        format!("library/tools/mcp/tool/{}/{}/vis", srv.name, tool.name),
        !tool.hidden,
        SwitchProps::default()
            .disabled(switch_disabled)
            .a11y_label(format!("Enable {} in this chat", tool.name)),
    );
    if session.is_none() {
        vis_switch = vis_switch.help(CHAT_HINT);
    }
    if !switch_disabled {
        vis_switch = vis_switch.on_press(move |s: &mut State, _tx: &mut Tx| {
            if let Some(ref reg) = reg_hide {
                let ops = mcp_tool_ops(&srv_hide, reg, next_hidden);
                apply_mcp_hide(s, sess_hide.clone(), ops, false);
            }
        });
    }

    let mut controls = row()
        .shrink_by(0.0)
        .flex_wrap()
        .items_center()
        .gap(12.0);
    if !risk_str.is_empty() {
        controls = controls.child(
            text(risk_str)
                .font(text_px(13.0, 18.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }
    controls = controls.child(gate_el).child(ask_el).child(vis_switch);

    let mut line = if narrow {
        col()
            .key(format!("library/tools/mcp/tool/{}/{}", srv.name, tool.name))
            .w_full()
            .gap(8.0)
            .py(8.0)
            .child(info_col)
            .child(controls)
    } else {
        row()
            .key(format!("library/tools/mcp/tool/{}/{}", srv.name, tool.name))
            .w_full()
            .items_start()
            .gap(12.0)
            .py(8.0)
            .child(info_col)
            .child(controls)
    };

    if !is_last {
        line = line.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }
    line
}

fn render_category_select(
    s: &State,
    cx: &Cx<State>,
    server: &str,
    session: Option<&str>,
) -> El {
    let ts = &s.library.tools;
    let current = ts
        .categories
        .iter()
        .find(|c| c.mcp_servers.iter().any(|m| m == server))
        .map(|c| c.id.as_str())
        .unwrap_or(NO_CATEGORY_VALUE);

    let mut entries = vec![SelectEntry::Option(SelectOption::new(
        NO_CATEGORY_VALUE,
        "No category",
    ))];
    for cat in &ts.categories {
        entries.push(SelectEntry::Option(SelectOption::new(
            cat.id.clone(),
            cat.label.clone(),
        )));
    }

    let srv_owned = server.to_string();
    let sess_owned = session.map(str::to_string);
    select_with(
        s,
        cx,
        format!("library/tools/mcp/srv/{server}/category"),
        Some(current),
        entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .width(160.0)
            .placeholder("Category")
            .disabled(ts.mcp_busy || ts.categories_busy)
            .a11y_label(format!("Category for {server}")),
        move |s: &mut State, val: String, _tx: &mut Tx| {
            let next_cat = if val == NO_CATEGORY_VALUE {
                None
            } else {
                Some(val)
            };
            s.library.tools.mcp_busy = true;
            let sess_cb = sess_owned.clone();
            s.rpc.call::<methods::SetMcpCategory>(
                (srv_owned.clone(), next_cat),
                move |s, res, _tx| {
                    s.library.tools.mcp_busy = false;
                    match res {
                        Ok(()) => refresh_assigned_views(s, sess_cb),
                        Err(err) => set_notice(s, NoticeTone::Error, err.message),
                    }
                },
            );
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn render_gate_select(
    s: &State,
    cx: &Cx<State>,
    key: &str,
    value: Option<Gate>,
    include_off: bool,
    disabled: bool,
    on_change: impl Fn(&mut State, Option<Gate>, &mut Tx) + 'static,
) -> El {
    let val_str = match value {
        None => ANNOTATIONS_VALUE,
        Some(Gate::ReadOnly) => "read_only",
        Some(Gate::Mutating) => "mutating",
        Some(Gate::Destructive) => "destructive",
        Some(Gate::Off) => "off",
    };

    let mut entries = vec![
        SelectEntry::Option(SelectOption::new(ANNOTATIONS_VALUE, "Annotations")),
        SelectEntry::Option(SelectOption::new("read_only", "Read-only")),
        SelectEntry::Option(SelectOption::new("mutating", "Mutating")),
        SelectEntry::Option(SelectOption::new("destructive", "Destructive")),
    ];
    if include_off {
        entries.push(SelectEntry::Option(SelectOption::new("off", "Off always")));
    }

    select_with(
        s,
        cx,
        key,
        Some(val_str),
        entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .width(128.0)
            .disabled(disabled)
            .a11y_label("Risk override"),
        move |s: &mut State, val: String, tx: &mut Tx| {
            let next = match val.as_str() {
                ANNOTATIONS_VALUE => None,
                "read_only" => Some(Gate::ReadOnly),
                "mutating" => Some(Gate::Mutating),
                "destructive" => Some(Gate::Destructive),
                "off" => Some(Gate::Off),
                _ => return,
            };
            on_change(s, next, tx);
        },
    )
}

fn render_remove_server_dialog(
    s: &State,
    cx: &Cx<State>,
    name: String,
    repo: Option<String>,
    session: Option<&str>,
) -> El {
    let desc = if repo.is_some() {
        "Its entry is deleted, or disabled when it is defined alongside other servers; the clone stays on disk."
    } else {
        "Its entry is deleted, or disabled when it is defined alongside other servers."
    };

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("library/tools/mcp/remove-cancel"),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.library.tools.confirm_remove_server = None;
    });

    let remove_name = name.clone();
    let sess_owned = session.map(str::to_string);
    let confirm_btn = button_with(
        cx,
        "Remove",
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
            .key("library/tools/mcp/remove-confirm")
            .disabled(s.library.tools.mcp_busy),
    )
    .on_press(move |s: &mut State, _tx: &mut Tx| {
        s.library.tools.confirm_remove_server = None;
        s.library.tools.mcp_busy = true;
        let sess_cb = sess_owned.clone();
        s.rpc.call::<methods::RemoveMcpServer>(
            (remove_name.clone(),),
            move |s, res, _tx| {
                s.library.tools.mcp_busy = false;
                match res {
                    Ok(()) => refresh_mcp(s, sess_cb),
                    Err(err) => set_notice(s, NoticeTone::Error, err.message),
                }
            },
        );
    });

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("library/tools/mcp/remove-title"),
                format!("Remove {name}?"),
            ),
            dialog_description(cx, Some("library/tools/mcp/remove-desc"), desc),
        ]))
        .child(dialog_footer(
            cx,
            vec![cancel_btn, confirm_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "library/tools/mcp/remove-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(440.0)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.library.tools.confirm_remove_server = None;
            }),
    )
}
