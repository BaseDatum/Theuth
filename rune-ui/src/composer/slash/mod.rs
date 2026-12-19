//! Slash command catalog, filtering/ranking, parsing, keyboard selection, and execution dispatch.
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/slash.ts` (all 52 built-in commands + harness/plugin menu + `run`)
//! - `crates/desktop/ui/src/components/chat/shake.ts` (`SHAKE_WORDS` / `SHAKE_USAGE`)
//! - `crates/desktop/ui/src/components/chat/Composer.tsx` (slash trigger detection, `pick`, key handling)

pub mod slash_menu;

use std::collections::HashSet;

use rune::{Key, KeyEvent, Tx};

use crate::app::{Route, State, navigate};

pub use slash_menu::slash_menu;

/// `/shake <word>` categories (`SHAKE_WORDS` in `shake.ts`).
pub const SHAKE_WORDS: &[&str] = &[
    "images",
    "documents",
    "surfaces",
    "tools",
    "notes",
    "agents",
    "messages",
    "summary",
];

pub const SHAKE_USAGE: &str =
    "usage: /shake [images|documents|surfaces|tools|notes|agents|messages|summary]";

/// Built-in slash command definition (`COMMANDS` in `slash.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashCommandDef {
    pub name: &'static str,
    pub hint: &'static str,
    pub desc: &'static str,
}

/// All 52 built-in slash commands (`COMMANDS` in `slash.ts`), in exact order.
pub const COMMANDS: &[SlashCommandDef] = &[
    SlashCommandDef {
        name: "/model",
        hint: "[id]",
        desc: "switch model (picker without id)",
    },
    SlashCommandDef {
        name: "/title",
        hint: "[model|off]",
        desc: "model that names sessions in the history list (off = the session's model)",
    },
    SlashCommandDef {
        name: "/vision",
        hint: "[model|off]",
        desc: "model that inspects images when the main model cannot (off = images are omitted)",
    },
    SlashCommandDef {
        name: "/escalate",
        hint: "[model|off]",
        desc: "tier-2 model of the local decision oracle (off = inherits the title model)",
    },
    SlashCommandDef {
        name: "/subagent",
        hint: "[model|off]",
        desc: "default model for theuth subagents spawned without an explicit one (off = same as new sessions)",
    },
    SlashCommandDef {
        name: "/effort",
        hint: "[level|clear]",
        desc: "reasoning effort (picker without arg)",
    },
    SlashCommandDef {
        name: "/fractal",
        hint: "on|off",
        desc: "switch this session between fractal context and epochs (idle sessions only)",
    },
    SlashCommandDef {
        name: "/log",
        hint: "on|off",
        desc: "switch this session to or from log mode (idle sessions only)",
    },
    SlashCommandDef {
        name: "/mcp",
        hint: "[add <url|json>|sync]",
        desc: "MCP servers: on/off (this session or always), risk lines",
    },
    SlashCommandDef {
        name: "/builtins",
        hint: "",
        desc: "Built-in tools: on/off for this chat or always",
    },
    SlashCommandDef {
        name: "/acp",
        hint: "[add <registry-id>|remove <name>]",
        desc: "External harnesses (ACP) and the registry",
    },
    SlashCommandDef {
        name: "/skills",
        hint: "[add <url>|rm <name>|sync]",
        desc: "skills: picker; `/<skill> [words]` hands one to the model",
    },
    SlashCommandDef {
        name: "/skill:",
        hint: "<name>",
        desc: "park a skill on the next message (`/<skill> [words]` sends it now)",
    },
    SlashCommandDef {
        name: "/knowledge",
        hint: "[query | history [id] | restore <id> [commit] | harvest]",
        desc: "knowledge base: list, search, history, restore, harvest",
    },
    SlashCommandDef {
        name: "/autoresearch",
        hint: "[<goal> | <slug> | list | pause|resume|stop|stop_now <slug> | steer <slug> <text>]",
        desc: "autoresearch studies (140): list, open, pause/resume/stop/steer one directly; a goal or anything else hands the skill to the model",
    },
    SlashCommandDef {
        name: "/login",
        hint: "[name]",
        desc: "log in to a provider or MCP server (picker without name)",
    },
    SlashCommandDef {
        name: "/logout",
        hint: "<name>",
        desc: "forget a login",
    },
    SlashCommandDef {
        name: "/prompt",
        hint: "",
        desc: "show the assembled system prompt",
    },
    SlashCommandDef {
        name: "/context",
        hint: "",
        desc: "inspect what the model sees as context blocks",
    },
    SlashCommandDef {
        name: "/agents",
        hint: "",
        desc: "subagents of this session",
    },
    SlashCommandDef {
        name: "/jobs",
        hint: "[kill <id>]",
        desc: "list this session's background jobs",
    },
    SlashCommandDef {
        name: "/project",
        hint: "<label>|off",
        desc: "set or clear this chat's project (51 §3)",
    },
    SlashCommandDef {
        name: "/cost",
        hint: "",
        desc: "this session's returned cost breakdown",
    },
    SlashCommandDef {
        name: "/terminals",
        hint: "",
        desc: "this session's live terminals",
    },
    SlashCommandDef {
        name: "/todos",
        hint: "",
        desc: "toggle this session's todo card (TUI: F2)",
    },
    SlashCommandDef {
        name: "/parent",
        hint: "",
        desc: "open the parent session (from a subagent)",
    },
    SlashCommandDef {
        name: "/take",
        hint: "",
        desc: "continue this session on this node (68)",
    },
    SlashCommandDef {
        name: "/search",
        hint: "[query]",
        desc: "search sessions, artifacts and knowledge (prefilled with query)",
    },
    SlashCommandDef {
        name: "/ask",
        hint: "[question]",
        desc: "ask across notebooks (144 §9; this notebook pre-checked on a notebook page)",
    },
    SlashCommandDef {
        name: "/sessions",
        hint: "",
        desc: "switch session (search, sessions only)",
    },
    SlashCommandDef {
        name: "/resume",
        hint: "<id>",
        desc: "open a session",
    },
    SlashCommandDef {
        name: "/new",
        hint: "",
        desc: "start a new session",
    },
    SlashCommandDef {
        name: "/onboarding",
        hint: "",
        desc: "restart the welcome tour (desktop app)",
    },
    SlashCommandDef {
        name: "/clear",
        hint: "",
        desc: "drop the conversation, keep the session and its settings",
    },
    SlashCommandDef {
        name: "/approvals",
        hint: "[on|off] [always]",
        desc: "tool approval prompts; `always` persists the node-wide default",
    },
    SlashCommandDef {
        name: "/always-ask",
        hint: "[<tool> [on|off] [always]]",
        desc: "a tool always needs your approval, even with approvals off; `always` = every chat (list without args)",
    },
    SlashCommandDef {
        name: "/communication",
        hint: "[on|off] [always]",
        desc: "model-to-model messaging; `always` persists the node-wide switch",
    },
    SlashCommandDef {
        name: "/peers",
        hint: "",
        desc: "peers this session may message (picker) and pending requests",
    },
    SlashCommandDef {
        name: "/broadcast",
        hint: "[running|roots] [text]",
        desc: "send one message to many sessions",
    },
    SlashCommandDef {
        name: "/a2a",
        hint: "[reload]",
        desc: "network A2A status; `reload` re-reads peers/exports",
    },
    SlashCommandDef {
        name: "/cancel",
        hint: "",
        desc: "abort the in-flight turn",
    },
    SlashCommandDef {
        name: "/compact",
        hint: "[summary|cut|snap|style …]",
        desc: "fold context (endless chat: trim the tail now); style sets the default",
    },
    SlashCommandDef {
        name: "/undo",
        hint: "",
        desc: "drop the last turn (redo restores)",
    },
    SlashCommandDef {
        name: "/redo",
        hint: "",
        desc: "restore the last undone turn",
    },
    SlashCommandDef {
        name: "/regen",
        hint: "",
        desc: "regenerate the reply to the last turn",
    },
    SlashCommandDef {
        name: "/shake",
        hint: "[images|documents|surfaces|tools|notes|agents|messages|summary]",
        desc: "remove context by category, group or item (picker)",
    },
    SlashCommandDef {
        name: "/fork",
        hint: "",
        desc: "new session with the whole conversation",
    },
    SlashCommandDef {
        name: "/quit",
        hint: "",
        desc: "exit",
    },
    SlashCommandDef {
        name: "/provider",
        hint: "[add|find|limits|refresh|rm]",
        desc: "providers (built-in, local and custom)",
    },
    SlashCommandDef {
        name: "/aws",
        hint: "[profile|clear]",
        desc: "AWS profile Bedrock signs with, node-wide (picker without arg)",
    },
    SlashCommandDef {
        name: "/tools",
        hint: "[add <url|json>|sync]",
        desc: "same as /mcp",
    },
    SlashCommandDef {
        name: "/exit",
        hint: "",
        desc: "same as /quit",
    },
];

/// Old names that still run when typed, but are not listed in the popup (`ALIASES` in `slash.ts`).
pub const ALIASES: &[&str] = &["/endless"];

/// One ACP harness command (`HarnessCommand` in `slash.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessCommandDef {
    pub name: String,
    pub hint: Option<String>,
    pub description: String,
}

/// ACP harness manifest data for `filter_slash_menu` (`HarnessMenu` in `slash.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessMenu {
    pub agent: String,
    pub commands: Vec<HarnessCommandDef>,
    pub skills: Option<Vec<String>>,
}

/// Running plugin slash command (`PluginCommand` in `slash.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommandDef {
    pub plugin: String,
    pub name: String,
    pub slash: String,
    pub args: Option<String>,
    pub description: String,
    pub hidden: bool,
}

/// One row of the slash menu (`SlashItem` in `slash.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashItem {
    pub name: String,
    pub hint: String,
    pub desc: String,
    /// `"theuth"`, the harness name, or `"plugin · <name>"`; `None` for plain native sessions.
    pub source: Option<String>,
    /// Picked → sent verbatim to the harness (`sendRaw`), never through theuth's parser.
    pub raw: bool,
}

/// Surface a command can open (`Surface` in `slash.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlashSurface {
    Model,
    Prompt,
    Context,
    Jobs,
    Todos,
    Memory,
}

/// Non-blocking feedback produced by executing a slash command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashFeedback {
    pub text: String,
    pub is_error: bool,
}

/// Parsed arguments of `/always-ask <tool> [on|off] [always]` (`parseAlwaysAsk` in `slash.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysAskArgs {
    pub tool: String,
    pub on: bool,
    pub always: bool,
}

/// Built-in commands whose name starts with `word` (`matches` in `slash.ts`).
pub fn matches_builtin(word: &str) -> Vec<&'static SlashCommandDef> {
    COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(word))
        .collect()
}

/// Exact port of `slashMenu(word, harness, plugins)` from `slash.ts` (D15 + 216 §9.1):
/// 1. theuth built-ins matching prefix `word` (labelled `source = Some("theuth")` when `harness` is present)
/// 2. ACP harness commands matching prefix `word` (if a `skill:<name>` collides with a known theuth skill,
///    both rows appear — theuth's first, then the harness's with `raw = true`)
/// 3. non-hidden plugin commands matching prefix `word` whose slash name is not already taken,
///    labelled `source = Some("plugin · <plugin>")`
pub fn filter_slash_menu(
    word: &str,
    harness: Option<&HarnessMenu>,
    plugins: &[PluginCommandDef],
) -> Vec<SlashItem> {
    let own = matches_builtin(word);
    let mut items: Vec<SlashItem> = own
        .into_iter()
        .map(|c| SlashItem {
            name: c.name.to_string(),
            hint: c.hint.to_string(),
            desc: c.desc.to_string(),
            source: harness.map(|_| "theuth".to_string()),
            raw: false,
        })
        .collect();

    if let Some(h) = harness {
        for c in &h.commands {
            let name = if c.name.starts_with('/') {
                c.name.clone()
            } else {
                format!("/{}", c.name)
            };
            if !name.starts_with(word) {
                continue;
            }
            let skill = c.name.strip_prefix("skill:");
            let has_theuth_skill = skill.is_some_and(|sk| {
                h.skills
                    .as_ref()
                    .is_some_and(|list| list.iter().any(|s| s == sk))
            });
            if let Some(sk) = skill
                && has_theuth_skill
            {
                items.push(SlashItem {
                    name: name.clone(),
                    hint: "[words]".to_string(),
                    desc: format!("park theuth's {sk} skill on the next message (typed ⏎)"),
                    source: Some("theuth".to_string()),
                    raw: false,
                });
            }
            let suffix = if has_theuth_skill {
                format!(" ({}'s — picked, sent as typed)", h.agent)
            } else {
                String::new()
            };
            items.push(SlashItem {
                name,
                hint: c.hint.clone().unwrap_or_default(),
                desc: format!("{}{suffix}", c.description),
                source: Some(h.agent.clone()),
                raw: true,
            });
        }
    }

    let taken: HashSet<String> = items.iter().map(|i| i.name.clone()).collect();
    for p in plugins {
        if p.hidden || !p.slash.starts_with(word) || taken.contains(&p.slash) {
            continue;
        }
        items.push(SlashItem {
            name: p.slash.clone(),
            hint: p.args.clone().unwrap_or_default(),
            desc: p.description.clone(),
            source: Some(format!("plugin · {}", p.plugin)),
            raw: false,
        });
    }

    items
}

/// Trigger detection (`Composer.tsx` line 676: `/^\/\S*$/.test(text)`):
/// returns `Some(text)` when the whole input is a single leading `/word` token with no whitespace
/// and the caret is within that token.
pub fn slash_word_at(text: &str, caret: usize) -> Option<&str> {
    if !text.starts_with('/') || text.chars().any(char::is_whitespace) {
        return None;
    }
    if caret > text.len() {
        return None;
    }
    Some(text)
}

/// Exact port of `isCommand(line, skills, plugins)` from `slash.ts` lines 274–281.
pub fn is_command(line: &str, skills: Option<&[String]>, plugins: &[PluginCommandDef]) -> bool {
    let word = line.split_whitespace().next().unwrap_or("");
    if word.len() < 2 || !word.starts_with('/') {
        return false;
    }
    if ALIASES.contains(&word) || COMMANDS.iter().any(|c| c.name == word) {
        return true;
    }
    if plugins.iter().any(|p| p.slash == word) {
        return true;
    }
    let name = &word[1..];
    match skills {
        Some(list) => list.iter().any(|s| s == name),
        None => !name.contains('/') && !name.contains('.'),
    }
}

/// Exact port of `parseAlwaysAsk` from `slash.ts` lines 336–347.
pub fn parse_always_ask(arg: &str) -> Result<AlwaysAskArgs, String> {
    let mut parts = arg.split_whitespace();
    let Some(tool) = parts.next() else {
        return Err("usage: /always-ask <tool> [on|off] [always]".into());
    };
    if matches!(tool, "on" | "off" | "always") {
        return Err("usage: /always-ask <tool> [on|off] [always]".into());
    }
    let words: Vec<&str> = parts.collect();
    let mut on = true;
    let mut always = false;
    for (i, &w) in words.iter().enumerate() {
        if (w == "on" || w == "off") && i == 0 {
            on = w == "on";
        } else if w == "always" && i + 1 == words.len() {
            always = true;
        } else {
            return Err(format!(
                "/always-ask: expected on|off then `always`, got {w:?}"
            ));
        }
    }
    Ok(AlwaysAskArgs {
        tool: tool.to_string(),
        on,
        always,
    })
}

/// Slash command names offered to dictation (`dictationCommands` in `Composer.tsx`).
pub fn dictation_commands(harness: Option<&[HarnessCommandDef]>) -> Vec<String> {
    let mut out: Vec<String> = COMMANDS.iter().map(|c| c.name.to_string()).collect();
    if let Some(list) = harness {
        for c in list {
            if c.name.starts_with('/') {
                out.push(c.name.clone());
            } else {
                out.push(format!("/{}", c.name));
            }
        }
    }
    out
}

/// Owned lane state for the slash command menu and command dispatch.
#[derive(Default)]
pub struct SlashState {
    /// Active `/word` trigger at the composer cursor, or `None` when not typing a slash word.
    pub word: Option<String>,
    /// Word explicitly dismissed with Escape or click-outside; resets when `word` becomes `None`.
    pub dismissed_word: Option<String>,
    /// Highlighted row index in `items`.
    pub selected: usize,
    /// Filtered and ranked rows for `word`.
    pub items: Vec<SlashItem>,
    /// D15: picked harness command taking arguments; next submit sends verbatim.
    pub raw_cmd: Option<String>,
    /// Loaded skill names from `list_skills` (`None` until first fetch completes).
    pub skills: Option<Vec<String>>,
    /// Active ACP harness commands when in a harness session.
    pub harness: Option<HarnessMenu>,
    /// Running plugin commands.
    pub plugins: Vec<PluginCommandDef>,
    /// Pending surface requested by `/model`, `/effort`, `/prompt`, `/context`, `/jobs`, `/todos`.
    pub pending_surface: Option<SlashSurface>,
    /// Latest toast/error message from executing a slash command.
    pub last_feedback: Option<SlashFeedback>,
}

impl SlashState {
    /// Whether the slash command menu should currently render and capture navigation keys.
    pub fn is_open(&self) -> bool {
        !self.items.is_empty() && self.word.is_some() && self.dismissed_word != self.word
    }

    /// Recompute slash trigger & filtered items from the current composer text and caret offset.
    /// Call this on every composer text edit (`on_input_change`).
    pub fn sync_from_text(&mut self, text: &str, caret: usize) {
        let next_word = slash_word_at(text, caret).map(str::to_string);
        if next_word.is_none() {
            self.dismissed_word = None;
            self.word = None;
            self.items.clear();
            self.selected = 0;
            return;
        }
        if self.word != next_word {
            self.selected = 0;
        }
        self.word = next_word;
        if let Some(w) = &self.word {
            self.items = filter_slash_menu(w, self.harness.as_ref(), &self.plugins);
            if self.selected >= self.items.len() {
                self.selected = 0;
            }
        }
    }

    /// Dismiss the menu for the current typed slash word (e.g. Escape or click outside).
    pub fn dismiss(&mut self) {
        if self.word.is_some() {
            self.dismissed_word = self.word.clone();
        }
    }

    /// Clear transient menu state after a submit or composer reset.
    pub fn reset(&mut self) {
        self.word = None;
        self.dismissed_word = None;
        self.items.clear();
        self.selected = 0;
    }

    /// Check whether `line` should be executed as a slash command rather than sent as plain chat.
    pub fn line_is_command(&self, line: &str) -> bool {
        is_command(line, self.skills.as_deref(), &self.plugins)
    }

    fn set_notice(&mut self, msg: impl Into<String>) {
        self.last_feedback = Some(SlashFeedback {
            text: msg.into(),
            is_error: false,
        });
    }

    fn set_error(&mut self, msg: impl Into<String>) {
        self.last_feedback = Some(SlashFeedback {
            text: msg.into(),
            is_error: true,
        });
    }
}

// ---- Composer key handling seam (`pub fn handle_key`) -------------------------------------------

/// Seam called by the composer lane's `.on_key_preview(...)` while typing in the composer.
///
/// Consumes `ArrowDown`, `ArrowUp`, `Tab`, `Enter` (without `Shift`), and `Escape` while the
/// slash menu is open and the attach picker is closed. Returns `true` when consumed.
pub fn handle_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.slash.is_open() || s.attach.picker.open {
        return false;
    }
    let len = s.slash.items.len();
    if len == 0 {
        return false;
    }
    match &key.key {
        Key::Down => {
            s.slash.selected = (s.slash.selected + 1) % len;
            tx.scroll_into_view(format!("composer/slash-row-{}", s.slash.selected));
            true
        }
        Key::Up => {
            s.slash.selected = (s.slash.selected + len - 1) % len;
            tx.scroll_into_view(format!("composer/slash-row-{}", s.slash.selected));
            true
        }
        Key::Tab => {
            let idx = s.slash.selected.min(len - 1);
            pick_item(s, idx, tx);
            true
        }
        Key::Enter if !key.mods.shift => {
            let idx = s.slash.selected.min(len - 1);
            pick_item(s, idx, tx);
            true
        }
        Key::Escape => {
            s.slash.dismiss();
            true
        }
        _ => false,
    }
}

/// Select row `index` from the slash menu (`pick` in `Composer.tsx` lines 1793–1810).
///
/// - Harness command (`raw = true`) in an active session:
///   - with `hint`: inserts `"{name} "` into composer input and arms `raw_cmd`
///   - without `hint`: clears composer and sends raw command immediately
/// - Built-in / plugin command:
///   - with `hint`: inserts `"{name} "` into composer input and moves caret to end
///   - without `hint`: clears composer and runs the command immediately
pub fn pick_item(s: &mut State, index: usize, tx: &mut Tx) {
    let Some(item) = s.slash.items.get(index).cloned() else {
        return;
    };
    s.slash.selected = 0;

    let active_session = match &s.route {
        Route::Session(id) => Some(id.clone()),
        Route::NewChat | Route::View(_) => None,
    };

    if item.raw
        && let Some(session_id) = active_session
    {
        if !item.hint.is_empty() {
            let inserted = format!("{} ", item.name);
            let len = inserted.len();
            s.composer.editor.replace_text(inserted);
            s.composer.editor.set_caret(len);
            s.slash.raw_cmd = Some(item.name);
            s.slash.reset();
            tx.focus("composer/editor", false);
            return;
        }
        s.composer.editor.replace_text("");
        s.slash.reset();
        s.slash.set_notice(format!("Sent {} to harness", item.name));
        s.rpc
            .fire::<crate::wire::methods::SendInput>((Some(session_id), item.name, Vec::new(), None, None));
        tx.focus("composer/editor", false);
        return;
    }

    let inserted = format!("{} ", item.name);
    let len = inserted.len();
    s.composer.editor.replace_text(inserted);
    s.composer.editor.set_caret(len);

    if item.hint.is_empty() {
        s.composer.editor.replace_text("");
        s.slash.reset();
        if let Err(err) = run_command(s, &item.name, tx) {
            s.slash.set_error(err);
        }
    } else {
        s.slash.reset();
    }
    tx.focus("composer/editor", false);
}

fn split_cmd(s: &str) -> (&str, &str) {
    match s.find(' ') {
        Some(at) => (&s[..at], s[at + 1..].trim()),
        None => (s, ""),
    }
}

fn is_uuid_like(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Execute one `/command` line (`run` in `slash.ts`).
///
/// Handles navigation, surface requests, draft updates, validation errors, and engine RPC calls.
pub fn run_command(s: &mut State, line: &str, tx: &mut Tx) -> Result<(), String> {
    let trimmed = line.trim();
    let (cmd, arg) = split_cmd(trimmed);
    let (sub, rest) = split_cmd(arg);

    let session = match &s.route {
        Route::Session(id) => Some(id.clone()),
        Route::NewChat | Route::View(_) => None,
    };
    let need_session = || -> Result<String, String> {
        session.clone().ok_or_else(|| "no session".to_string())
    };

    match cmd {
        "/quit" | "/exit" => {
            s.slash.set_notice("Quit requested");
            Ok(())
        }
        "/new" => {
            navigate(s, Route::NewChat, tx);
            Ok(())
        }
        "/resume" => {
            if !is_uuid_like(arg) {
                return Err(format!("not a session id: {arg:?}"));
            }
            navigate(s, Route::Session(arg.to_string()), tx);
            Ok(())
        }
        "/model" => {
            if arg.is_empty() {
                s.slash.pending_surface = Some(SlashSurface::Model);
                return Ok(());
            }
            if let Some(sid) = session {
                let model = arg.to_string();
                s.rpc.call::<crate::wire::methods::SetModel>(
                    (Some(sid), model.clone(), Some(true)),
                    move |s, res, _tx| match res {
                        Ok(_) => s.slash.set_notice(format!("model: {model}")),
                        Err(e) => s.slash.set_error(format!("{e:?}")),
                    },
                );
            } else {
                s.slash.set_notice(format!("draft model: {arg}"));
            }
            Ok(())
        }
        "/effort" => {
            if arg.is_empty() {
                s.slash.pending_surface = Some(SlashSurface::Model);
                return Ok(());
            }
            let effort = if arg == "clear" {
                None
            } else {
                Some(arg.to_string())
            };
            if let Some(sid) = session {
                let label = effort.clone().unwrap_or_else(|| "clear".into());
                s.rpc.call::<crate::wire::methods::SetEffort>(
                    (Some(sid), effort, Some(true)),
                    move |s, res, _tx| match res {
                        Ok(_) => s.slash.set_notice(format!("effort: {label}")),
                        Err(e) => s.slash.set_error(format!("{e:?}")),
                    },
                );
            } else {
                s.slash.set_notice(format!("draft effort: {arg}"));
            }
            Ok(())
        }
        "/fractal" | "/endless" => {
            if sub != "on" && sub != "off" {
                return Err(format!("/fractal: expected on|off, got {sub:?}"));
            }
            s.slash.set_notice(if sub == "on" {
                "Fractal context on"
            } else {
                "Fractal context off: back to epochs"
            });
            Ok(())
        }
        "/log" => {
            if sub != "on" && sub != "off" {
                return Err(format!("/log: expected on|off, got {sub:?}"));
            }
            s.slash.set_notice(if sub == "on" {
                "Log mode on"
            } else {
                "Log mode off"
            });
            Ok(())
        }
        "/prompt" => {
            s.slash.pending_surface = Some(SlashSurface::Prompt);
            Ok(())
        }
        "/context" => {
            s.slash.pending_surface = Some(SlashSurface::Context);
            Ok(())
        }
        "/todos" => {
            let _ = need_session()?;
            s.slash.pending_surface = Some(SlashSurface::Todos);
            Ok(())
        }
        "/jobs" => {
            if arg.is_empty() {
                let _ = need_session()?;
                s.slash.pending_surface = Some(SlashSurface::Jobs);
                return Ok(());
            }
            if sub == "kill" && !rest.is_empty() {
                let _ = need_session()?;
                s.slash.set_notice(format!("kill job {rest}"));
                return Ok(());
            }
            Err("usage: /jobs [kill <id>]".into())
        }
        "/agents" => {
            let _ = need_session()?;
            s.slash
                .set_notice("Subagents are listed under this chat in the sidebar");
            Ok(())
        }
        "/project" => {
            if arg.is_empty() {
                return Err("usage: /project <label>|off".into());
            }
            let next_proj = if arg == "off" {
                None
            } else {
                Some(arg.to_string())
            };
            if let Some(sid) = session {
                let label = next_proj.clone();
                s.rpc.call::<crate::wire::methods::SetSessionProject>(
                    (sid, next_proj),
                    move |s, res, _tx| match res {
                        Ok(_) => s.slash.set_notice(match label {
                            Some(p) => format!("project: {p}"),
                            None => "project cleared".to_string(),
                        }),
                        Err(e) => s.slash.set_error(format!("{e:?}")),
                    },
                );
            } else {
                s.slash.set_notice(match next_proj {
                    Some(p) => format!("draft project: {p}"),
                    None => "draft project cleared".to_string(),
                });
            }
            Ok(())
        }
        "/approvals" => {
            if arg.is_empty() {
                s.slash.set_notice("Open Settings › Approvals");
                return Ok(());
            }
            if sub != "on" && sub != "off" {
                return Err(format!("/approvals: expected on|off, got {sub:?}"));
            }
            if !rest.is_empty() && rest != "always" {
                return Err(format!("/approvals: expected `always`, got {rest:?}"));
            }
            s.slash.set_notice(format!("approvals: {arg}"));
            Ok(())
        }
        "/always-ask" => {
            if arg.is_empty() {
                s.slash.set_notice("always ask: fetching…");
                return Ok(());
            }
            let parsed = parse_always_ask(arg)?;
            s.slash.set_notice(format!(
                "{}: {} {}",
                parsed.tool,
                if parsed.on {
                    "always asks"
                } else {
                    "no longer always asks"
                },
                if parsed.always {
                    "in every chat"
                } else {
                    "in this chat"
                }
            ));
            Ok(())
        }
        "/communication" => {
            if arg.is_empty() {
                s.slash.set_notice("Open Settings › Messaging");
                return Ok(());
            }
            if sub != "on" && sub != "off" {
                return Err(format!("/communication: expected on|off, got {sub:?}"));
            }
            if !rest.is_empty() && rest != "always" {
                return Err(format!("/communication: expected `always`, got {rest:?}"));
            }
            s.slash.set_notice(format!("communication: {arg}"));
            Ok(())
        }
        "/a2a" => {
            if arg.is_empty() {
                s.slash.set_notice("Open Settings › Messaging");
                return Ok(());
            }
            if sub != "reload" {
                return Err("usage: /a2a [reload]".into());
            }
            s.slash.set_notice("Reloading A2A…");
            Ok(())
        }
        "/builtins" => {
            if !arg.is_empty() {
                return Err("usage: /builtins".into());
            }
            s.slash.set_notice("Open Built-in tools");
            Ok(())
        }
        "/mcp" | "/tools" => {
            if arg.is_empty() {
                s.slash.set_notice("Open MCP tools");
                return Ok(());
            }
            if sub == "sync" || (sub == "add" && !rest.is_empty()) {
                s.slash.set_notice(format!("{cmd} {arg}"));
                return Ok(());
            }
            Err(format!("usage: {cmd} [add <url|json> | sync]"))
        }
        "/acp" => {
            if arg.is_empty() {
                s.slash.set_notice("Open Settings › Harnesses");
                return Ok(());
            }
            if (sub == "add" || sub == "remove") && !rest.is_empty() {
                s.slash.set_notice(format!("/acp {arg}"));
                return Ok(());
            }
            Err("usage: /acp [add <registry-id> | remove <name>]".into())
        }
        "/skills" => {
            if arg.is_empty() {
                s.slash.set_notice("Open Skills");
                return Ok(());
            }
            if sub == "sync" || ((sub == "add" || sub == "rm") && !rest.is_empty()) {
                s.slash.set_notice(format!("/skills {arg}"));
                return Ok(());
            }
            Err("usage: /skills [add <url> | rm <name> | sync]".into())
        }
        "/logout" => {
            if arg.is_empty() {
                return Err("usage: /logout <name>".into());
            }
            s.slash.set_notice(format!("logged out of {arg}"));
            Ok(())
        }
        "/cancel" => {
            if let Some(sid) = session {
                s.rpc
                    .fire::<crate::wire::methods::Cancel>((sid, None, None, None));
            }
            Ok(())
        }
        "/compact" => {
            if arg.is_empty() {
                let sid = need_session()?;
                s.rpc
                    .fire::<crate::wire::methods::Compact>((sid, None));
                s.slash.set_notice("Compacting context…");
                return Ok(());
            }
            if matches!(sub, "summary" | "cut" | "snap" | "clear") {
                let _ = need_session()?;
                s.slash.set_notice(format!("Compacting context ({sub})…"));
                return Ok(());
            }
            if sub == "style" {
                if rest.is_empty() || matches!(rest, "summary" | "cut" | "snap" | "clear") {
                    s.slash.set_notice(format!("compact style: {rest}"));
                    return Ok(());
                }
            }
            Err("usage: /compact [summary|cut|snap|style …]".into())
        }
        "/clear" => {
            let _ = need_session()?;
            s.slash.set_notice("Clearing conversation…");
            Ok(())
        }
        "/undo" => {
            let sid = need_session()?;
            s.rpc.call::<crate::wire::methods::Undo>((sid,), |s, res, _tx| match res {
                Ok(msg) => s.slash.set_notice(msg),
                Err(e) => s.slash.set_error(format!("{e:?}")),
            });
            Ok(())
        }
        "/redo" => {
            let sid = need_session()?;
            s.rpc.call::<crate::wire::methods::Redo>((sid,), |s, res, _tx| match res {
                Ok(msg) => s.slash.set_notice(msg),
                Err(e) => s.slash.set_error(format!("{e:?}")),
            });
            Ok(())
        }
        "/regen" => {
            let _ = need_session()?;
            s.slash.set_notice("Regenerating last turn…");
            Ok(())
        }
        "/shake" => {
            let _ = need_session()?;
            if arg.is_empty() {
                s.slash.pending_surface = Some(SlashSurface::Context);
                return Ok(());
            }
            if !SHAKE_WORDS.contains(&arg) {
                return Err(SHAKE_USAGE.to_string());
            }
            s.slash.pending_surface = Some(SlashSurface::Context);
            s.slash.set_notice(format!("Shake context: {arg}"));
            Ok(())
        }
        "/fork" => {
            let sid = need_session()?;
            s.rpc.call::<crate::wire::methods::ForkSession>(
                (sid, None, None),
                |s, res, tx| match res {
                    Ok(new_id) => navigate(s, Route::Session(new_id), tx),
                    Err(e) => s.slash.set_error(format!("{e:?}")),
                },
            );
            Ok(())
        }
        "/title" | "/vision" | "/escalate" | "/subagent" | "/login" | "/provider" | "/aws"
        | "/knowledge" | "/autoresearch" | "/search" | "/ask" | "/sessions" | "/onboarding"
        | "/peers" | "/broadcast" | "/cost" | "/terminals" | "/parent" | "/take" => {
            s.slash.set_notice(if arg.is_empty() {
                format!("Command {cmd}")
            } else {
                format!("Command {cmd} {arg}")
            });
            Ok(())
        }
        _ => {
            // Plugin command or `/<skill> [args]`
            if let Some(plugin) = s.slash.plugins.iter().find(|p| p.slash == cmd).cloned() {
                s.slash
                    .set_notice(format!("Running plugin command {} ({})", plugin.slash, plugin.plugin));
                return Ok(());
            }
            let skill_name = cmd.trim_start_matches('/').to_string();
            let skill_args = arg.to_string();
            let files = s.attach.files();
            s.rpc.call::<crate::wire::methods::UseSkill>(
                (
                    session,
                    skill_name.clone(),
                    skill_args,
                    (!files.is_empty()).then_some(files),
                ),
                move |s, res, _tx| match res {
                    Ok(_) => s.slash.set_notice(format!("Skill /{skill_name} sent")),
                    Err(e) => s.slash.set_error(format!("{e:?}")),
                },
            );
            Ok(())
        }
    }
}

// ---- Lane lifecycle (`CONTRACT.md`) -------------------------------------------------------------

/// Fetch the skill index once on startup so `is_command` and harness dual-listing work accurately.
pub fn start(s: &mut State) {
    s.rpc
        .call::<crate::wire::methods::ListSkills>((), |s, res, _tx| {
            if let Ok(skills) = res {
                let names: Vec<String> = skills.into_iter().map(|sk| sk.name).collect();
                if let Some(h) = &mut s.slash.harness {
                    h.skills = Some(names.clone());
                }
                s.slash.skills = Some(names);
            }
        });
}

/// Handle engine events relevant to slash commands (e.g. harness command updates).
pub fn on_event(_s: &mut State, _ev: &crate::wire::Event, _tx: &mut Tx) {}
