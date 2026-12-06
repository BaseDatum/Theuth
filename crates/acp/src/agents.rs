//! `<data_dir>/acp/agents.yaml`: one entry per runnable external harness
//! (design doc 06 §3.1). Read at every spawn and every `/acp`; no watcher
//! (06 §8.6).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol::AcpAgentConfig;
use anyhow::Context;
use serde::{Deserialize, Serialize};

/// Directory under the data dir holding `agents.yaml`, `registry.json`, `bin/`.
pub const DIR: &str = "acp";
/// The entries file inside [`DIR`].
pub const AGENTS_FILE: &str = "agents.yaml";

/// One harness: how to start it in ACP mode. `command`/`args`/`env` are
/// exactly [`AcpAgentConfig`] (which denies unknown fields, so this is our own
/// struct, 06 §8.4).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    /// Executable or command name.
    pub command: String,
    /// Arguments that put the harness into ACP mode.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment for the child (it inherits ours too).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Shown to the model in the `spawn_subagent` description.
    #[serde(default)]
    pub description: Option<String>,
    /// Model label shown beside the harness name when the harness does not
    /// report one in its session `configOptions` (06 §8.2). Never sent to the
    /// harness: it is a display fallback the user sets by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Write theuth skills into the child's cwd for it to load (design doc
    /// 75 §4); default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<bool>,
    /// Where, relative to the child's cwd; default [`DEFAULT_SKILLS_DIR`]
    /// (`.claude/skills` for Claude Code).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_dir: Option<PathBuf>,
    /// Give the child the theuth MCP back-channel (`list_skills`, `load_skill`,
    /// `send_message`; 75 §9, 141 D14; plus the six text tools, 193 §7) in `session/new` |
    /// `session/load` `mcpServers`. **Default on** for every harness — unset
    /// or `mcp: true` sends it, `mcp: false` opts out; read via
    /// [`Entry::mcp_enabled`]. A harness that rejects it is retried once
    /// without it (`Harness::connect`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<bool>,
    /// Extra `--allow <glob>` patterns passed to `t mcp --session` for this
    /// harness; empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_allow: Vec<String>,
    /// Load the bundled per-harness theuth plugin/extension/hooks; default
    /// true (`plugin: false` opts out). Read via [`Entry::plugin_enabled`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<bool>,
    /// 155 §8: which states this harness reports reliably. Unset = the
    /// built-in table by command ([`Reports::for_command`]); read via
    /// [`Entry::reports`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports: Option<Reports>,
    /// 06 §8.6: what a peer message does to this harness while it is busy
    /// (`steer`, `steer_window_ms`, `nudge_after_secs`, `max_nudges` at the
    /// entry's top level); read via [`Entry::steer`].
    #[serde(flatten)]
    pub steering: SteerKeys,
}

/// 06 §8.6: how a peer message reaches a harness that is busy with a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    /// Deliver the steer through a harness-native mechanism (`_session/steering`
    /// or concurrent `session/prompt`) when supported by `initialize`, falling
    /// back to [`Self::Interrupt`] when unsupported. This is the default when
    /// `steer:` is omitted (except Antigravity legacy, which defaults to
    /// [`Self::Queue`]).
    #[default]
    Native,
    /// `session/cancel` the turn in flight, then prompt again at once with
    /// the message(s) and a note to resume (what the user's Stop does,
    /// minus the stop). ACP makes `session/cancel` baseline, so every
    /// harness takes it.
    Interrupt,
    /// Queue the message until the turn's prompt returns (the pre-06 §8.6
    /// behaviour), for a harness that mishandles `session/cancel`.
    Queue,
}

/// The optional steering keys of an [`Entry`] as written; unset = default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerKeys {
    /// `interrupt` (default) | `queue`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer: Option<SteerMode>,
    /// Messages arriving within this many ms of the first share one
    /// interrupt; default [`Steer::DEFAULT_WINDOW`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer_window_ms: Option<u64>,
    /// Seconds without streaming (thought, text or tool activity) after a
    /// prompt that carries a message before the harness is nudged; `0`
    /// turns the watch off. Default [`Steer::DEFAULT_NUDGE_AFTER`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nudge_after_secs: Option<u64>,
    /// Nudges per silence before an error is published instead; default
    /// [`Steer::DEFAULT_MAX_NUDGES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nudges: Option<u32>,
}

/// [`SteerKeys`] resolved against the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Steer {
    /// What a peer message does to a busy harness.
    pub mode: SteerMode,
    /// The batching window of one interrupt.
    pub window: Duration,
    /// The no-activity watch after a message prompt; `None` = off.
    pub nudge_after: Option<Duration>,
    /// Nudges before the error.
    pub max_nudges: u32,
}

impl Steer {
    /// Default `steer_window_ms`.
    pub const DEFAULT_WINDOW: Duration = Duration::from_millis(1500);
    /// Default `nudge_after_secs`.
    pub const DEFAULT_NUDGE_AFTER: Duration = Duration::from_secs(20);
    /// Default `max_nudges`.
    pub const DEFAULT_MAX_NUDGES: u32 = 1;
}

impl Default for Steer {
    fn default() -> Self {
        SteerKeys::default().resolve()
    }
}

impl SteerKeys {
    /// Every unset key at its default (`SteerMode::Native`).
    #[must_use]
    pub fn resolve(&self) -> Steer {
        self.resolve_with_default(SteerMode::default())
    }

    /// Every unset key at its default, using `default_mode` when `steer` is
    /// unset (an explicit `steer:` in YAML always wins).
    #[must_use]
    pub fn resolve_with_default(&self, default_mode: SteerMode) -> Steer {
        Steer {
            mode: self.steer.unwrap_or(default_mode),
            window: self
                .steer_window_ms
                .map_or(Steer::DEFAULT_WINDOW, Duration::from_millis),
            nudge_after: match self.nudge_after_secs {
                Some(0) => None,
                Some(s) => Some(Duration::from_secs(s)),
                None => Some(Steer::DEFAULT_NUDGE_AFTER),
            },
            max_nudges: self.max_nudges.unwrap_or(Steer::DEFAULT_MAX_NUDGES),
        }
    }
}

/// Known external ACP harnesses with first-class plugin/default support.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HarnessKind {
    /// Claude Code (`@agentclientprotocol/claude-agent-acp`).
    Claude,
    /// OpenAI Codex (`@agentclientprotocol/codex-acp`).
    Codex,
    /// Oh My Pi (`omp acp`).
    Omp,
    /// Google Antigravity (`antigravity-acp`, `agy_acp_server`, `agy`).
    Antigravity,
}

impl HarnessKind {
    /// Lowercase harness identifier used in `t hook --harness <h>` and wire events.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Omp => "omp",
            Self::Antigravity => "antigravity",
        }
    }

    /// Directory name under `assets/harness-plugins/` and `<data_dir>/harness-plugins/`.
    #[must_use]
    pub const fn plugin_dir_name(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::Omp => "omp",
            Self::Antigravity => "antigravity",
        }
    }

    /// Detect a known harness from any combination of: `agents.yaml` key,
    /// command path/name, command args, and ACP `initialize.agentInfo.name`.
    #[must_use]
    pub fn detect(
        key: Option<&str>,
        command: Option<&str>,
        args: &[String],
        agent_name: Option<&str>,
    ) -> Option<Self> {
        if let Some(cmd) = command {
            if let Some(k) = Self::from_token(command_id(cmd, args)) {
                return Some(k);
            }
            for a in args {
                if !a.starts_with('-')
                    && let Some(k) = Self::from_token(strip_pkg_version(a))
                {
                    return Some(k);
                }
            }
            if crate::antigravity::variant_for_command(cmd, args).is_some() {
                return Some(Self::Antigravity);
            }
        }
        if let Some(name) = agent_name {
            if let Some(k) = Self::from_token(name) {
                return Some(k);
            }
            if crate::antigravity::variant_for_agent_info(name, None).is_some() {
                return Some(Self::Antigravity);
            }
        }
        if let Some(key) = key {
            if let Some(k) = Self::from_token(key) {
                return Some(k);
            }
            if crate::antigravity::variant_for_key(key).is_some() {
                return Some(Self::Antigravity);
            }
        }
        None
    }

    fn from_token(raw: &str) -> Option<Self> {
        let t = raw.trim().to_ascii_lowercase();
        if t.is_empty() {
            return None;
        }
        let t = t
            .strip_suffix(".exe")
            .or_else(|| t.strip_suffix(".par"))
            .unwrap_or(&t);
        if matches!(
            t,
            "claude"
                | "claude-acp"
                | "claude-code"
                | "claude-agent-acp"
                | "claude-code-acp"
                | "@agentclientprotocol/claude-agent-acp"
        ) || t.contains("claude-agent-acp")
            || t.contains("claude-code-acp")
            || t.starts_with("claude-")
            || t.starts_with("claude_")
        {
            return Some(Self::Claude);
        }
        if matches!(t, "codex" | "codex-acp" | "@agentclientprotocol/codex-acp")
            || t.contains("codex-acp")
            || t.starts_with("codex-")
            || t.starts_with("codex_")
        {
            return Some(Self::Codex);
        }
        if matches!(t, "omp" | "oh-my-pi") || t.starts_with("omp-") || t.starts_with("omp_") {
            return Some(Self::Omp);
        }
        None
    }
}

fn strip_pkg_version(pkg: &str) -> &str {
    match pkg.rfind('@') {
        Some(i) if i > 0 => &pkg[..i],
        _ => pkg,
    }
}

fn command_id<'a>(command: &'a str, args: &'a [String]) -> &'a str {
    let base = std::path::Path::new(command)
        .file_name()
        .and_then(|b| b.to_str())
        .unwrap_or(command);
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".par"))
        .unwrap_or(base);
    if matches!(base, "npx" | "bunx" | "pnpx") {
        // The package: the first non-flag argument, its `@version` cut.
        args.iter()
            .find(|a| !a.starts_with('-'))
            .map_or("", |pkg| strip_pkg_version(pkg))
    } else {
        base
    }
}

/// 155 §8.1 (D7): the capability entry of a harness, as data. All false
/// when unknown; a false gates, never a true (§8.2).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(default)]
pub struct Reports {
    /// Sends `session/request_permission` for gated tools.
    pub permission: bool,
    /// `session/prompt` returns when the turn is over (continuation work
    /// theuth already folds into a continuation turn counts as reported).
    pub turn_end: bool,
    /// Advertises `loadSession` and resumes a session id.
    pub session_load: bool,
}

impl Reports {
    /// The §8.1 table by command basename / npx package. Unknown → default.
    #[must_use]
    pub fn for_command(command: &str, args: &[String]) -> Self {
        if let Some(variant) = crate::antigravity::variant_for_command(command, args) {
            return variant.default_reports();
        }
        Self::for_registry(command_id(command, args))
    }

    /// The same table by public-registry id (`crates/acp/src/registry.rs`).
    #[must_use]
    pub fn for_registry(id: &str) -> Self {
        let known = |session_load| Self {
            permission: true,
            turn_end: true,
            session_load,
        };
        let id = id
            .strip_suffix(".exe")
            .or_else(|| id.strip_suffix(".par"))
            .unwrap_or(id);
        match id {
            // omp returns from `session/prompt` and may keep working; theuth
            // folds that into a continuation turn (§13 item 1).
            "omp" => known(true),
            // Verified 2026-11-29: opencode 2.4.1, claude-agent-acp 0.113.0, and
            // codex-acp 2.12.1 all advertise loadSession=true at initialize.
            "opencode" | "opencode2" => known(true),
            "claude-agent-acp" | "@agentclientprotocol/claude-agent-acp" => known(true),
            "codex-acp" | "@agentclientprotocol/codex-acp" => known(true),
            // Built-in `agy acp` CLI advertises loadSession=true; legacy
            // `agy_acp_server.par` keeps session_load=false.
            "agy" => crate::antigravity::Variant::Cli.default_reports(),
            "antigravity-acp" | "agy_acp_server" => {
                crate::antigravity::Variant::Legacy.default_reports()
            }
            _ => Self::default(),
        }
    }
}

impl Entry {
    /// The SDK launch configuration for this entry. `OPENCODE_PRINT_LOGS=1`
    /// is set unless the entry's `env` says otherwise: the child's stderr
    /// lands in `<data_dir>/logs/acp-<name>.log` (06 §8.4), and opencode
    /// (1.x and 2.x) prints its log there only with this variable or the
    /// removed-in-2.x `--print-logs`; other harnesses ignore it.
    #[must_use]
    pub fn config(&self) -> AcpAgentConfig {
        AcpAgentConfig::new(&self.command)
            .args(self.args.iter().cloned())
            .env("OPENCODE_PRINT_LOGS", "1")
            .envs(self.env.iter().map(|(k, v)| (k.clone(), v.clone())))
    }

    /// 141 D14: whether `session/new` | `session/load` carries the theuth
    /// MCP back-channel — `mcp` unset is **on**; only `mcp: false` opts out.
    #[must_use]
    pub fn mcp_enabled(&self) -> bool {
        self.mcp.unwrap_or(true)
    }

    /// Whether the bundled per-harness plugin/extension/hooks should be loaded —
    /// `plugin` unset is **on**; only `plugin: false` opts out.
    #[must_use]
    pub fn plugin_enabled(&self) -> bool {
        self.plugin.unwrap_or(true)
    }

    /// 155 §8.1: the explicit `reports:` block, else the built-in table.
    #[must_use]
    pub fn reports(&self) -> Reports {
        self.reports
            .unwrap_or_else(|| Reports::for_command(&self.command, &self.args))
    }

    /// 06 §8.6: the steering keys resolved against their per-harness defaults
    /// (`queue` for Antigravity legacy & CLI, `native` with `interrupt`
    /// fallback otherwise; explicit YAML always wins).
    #[must_use]
    pub fn steer(&self) -> Steer {
        self.steer_for(None)
    }

    /// Same as [`Entry::steer`], also considering the `agents.yaml` entry key
    /// when detecting Antigravity.
    #[must_use]
    pub fn steer_for(&self, key: Option<&str>) -> Steer {
        let default_mode = match crate::antigravity::detect(crate::antigravity::Probe {
            key,
            command: Some(&self.command),
            args: &self.args,
            ..Default::default()
        }) {
            Some(variant) => variant.default_steer(false),
            None => SteerMode::Native,
        };
        self.steering.resolve_with_default(default_mode)
    }
}

/// [`Entry::skills_dir`] when unset: what omp, opencode, Codex and Gemini read.
pub const DEFAULT_SKILLS_DIR: &str = ".agents/skills";

/// Kind of an ACP authentication method advertised in `initialize.authMethods`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum AuthMethodKind {
    /// Client authenticates via JSON-RPC `authenticate { methodId }`.
    Agent,
    /// User runs a command in a terminal; never passed to `authenticate`.
    Terminal,
}

/// Wire/UI view of one ACP authentication method from `initialize.authMethods`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AuthMethodInfo {
    /// Method id passed to `authenticate { methodId }`.
    pub id: String,
    /// Human-readable method name.
    pub name: String,
    /// Whether the client calls `authenticate` (`agent`) or the user runs a command (`terminal`).
    pub kind: AuthMethodKind,
}

/// Wire/UI shape for `/acp` and RPC.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EntryInfo {
    /// Key in `agents.yaml`.
    pub name: String,
    /// Executable or command name.
    pub command: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Optional description.
    pub description: Option<String>,
    /// `initialize` probe: `None` = not probed, `Some("ok" | "login required: <cmd>" | "spawn failed: <why>")`.
    pub status: Option<String>,
    /// 155 §8.1: [`Entry::reports`].
    #[serde(default)]
    pub reports: Reports,
    /// Authentication methods advertised in `initialize.authMethods` during probe.
    #[serde(default)]
    pub auth_methods: Vec<AuthMethodInfo>,
}

/// `<data_dir>/acp/agents.yaml`.
#[must_use]
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR).join(AGENTS_FILE)
}

/// Every entry, by name; a missing (or empty) file is an empty map.
pub fn load(data_dir: &Path) -> anyhow::Result<BTreeMap<String, Entry>> {
    let path = path(data_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) if text.trim().is_empty() => Ok(BTreeMap::new()),
        Ok(text) => {
            serde_yaml::from_str(&text).with_context(|| format!("parse {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Write every entry; creates the directory, atomic (tmp + rename).
pub fn save(data_dir: &Path, entries: &BTreeMap<String, Entry>) -> anyhow::Result<()> {
    let path = path(data_dir);
    let dir = path.parent().context("agents.yaml has a parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    platform::files::write_atomic(&path, serde_yaml::to_string(entries)?.as_bytes())
        .with_context(|| format!("write {}", path.display()))
}

/// One line for the tool description: `External harnesses: claude — …; codex — …`
/// plus how a busy harness takes a message (06 §8.3, §8.6).
/// With none configured it says so and how the user adds one, so the model
/// points at `/acp` instead of guessing a name. An entry without a description
/// shows its command line.
#[must_use]
pub fn describe(entries: &BTreeMap<String, Entry>) -> String {
    if entries.is_empty() {
        return "External harnesses: none configured; the user adds them with /acp (ACP registry) or in <data_dir>/acp/agents.yaml. Omit `agent` until then.".to_owned();
    }
    let items: Vec<String> = entries
        .iter()
        .map(|(name, e)| {
            let mut line = match &e.description {
                Some(d) if !d.trim().is_empty() => format!("{name} — {}", d.trim()),
                _ => {
                    let mut l = format!("{name} — {}", e.command);
                    for a in &e.args {
                        l.push(' ');
                        l.push_str(a);
                    }
                    l
                }
            };
            if e.steer_for(Some(name)).mode == SteerMode::Queue {
                line.push_str(" (send_message delivered at turn end)");
            }
            line
        })
        .collect();
    format!(
        "External harnesses: {}. A send_message to a busy harness steers it mid-turn (natively when supported, otherwise by interrupting within ~2 s and re-prompting with a note to resume), except queued harnesses (Antigravity/`agy` by default and any entry with `steer: queue`), where send_message is delivered at turn end — use stop_subagent to interrupt.",
        items.join("; ")
    )
}

/// Error text for a name that is not in `entries`: lists the configured names,
/// or says how to add one when there are none.
#[must_use]
pub fn unknown(name: &str, entries: &BTreeMap<String, Entry>) -> String {
    if entries.is_empty() {
        return format!(
            "unknown agent `{name}`; none configured - add one with /acp or in {DIR}/{AGENTS_FILE}"
        );
    }
    let names: Vec<&str> = entries.keys().map(String::as_str).collect();
    format!("unknown agent `{name}`; configured: {}", names.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "theuth-acp-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn load_missing_is_empty_and_save_round_trips() {
        let dir = tempdir();
        assert!(load(&dir).unwrap().is_empty());
        let mut entries = BTreeMap::new();
        entries.insert(
            "claude".to_owned(),
            Entry {
                command: "npx".into(),
                args: vec!["-y".into(), "@agentclientprotocol/claude-agent-acp".into()],
                env: BTreeMap::new(),
                description: None,
                model: None,
                skills: None,
                skills_dir: None,
                mcp: None,
                mcp_allow: Vec::new(),
                plugin: None,
                reports: None,
                steering: SteerKeys::default(),
            },
        );
        entries.insert(
            "oc".to_owned(),
            Entry {
                command: "/usr/local/bin/opencode".into(),
                args: vec!["acp".into()],
                env: [("OPENCODE_CONFIG".to_owned(), "/x.json".to_owned())].into(),
                description: Some("local build".into()),
                model: Some("gpt-5.4".into()),
                skills: Some(false),
                skills_dir: Some(".claude/skills".into()),
                mcp: None,
                mcp_allow: vec!["knowledge_*".into()],
                plugin: Some(false),
                reports: Some(Reports {
                    permission: true,
                    turn_end: true,
                    session_load: false,
                }),
                steering: SteerKeys {
                    steer: Some(SteerMode::Queue),
                    steer_window_ms: Some(500),
                    nudge_after_secs: Some(0),
                    max_nudges: Some(2),
                },
            },
        );
        save(&dir, &entries).unwrap();
        assert_eq!(load(&dir).unwrap(), entries);
        assert!(
            std::fs::read_dir(dir.join(DIR)).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
        let cfg = entries["oc"].config();
        assert_eq!(cfg.command(), Path::new("/usr/local/bin/opencode"));
        assert_eq!(cfg.arguments(), ["acp"]);
        assert_eq!(cfg.environment()["OPENCODE_CONFIG"], "/x.json");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 141 D14: the back-channel is on unless the entry says `mcp: false`.
    #[test]
    fn mcp_back_channel_defaults_on_and_false_opts_out() {
        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "omp:\n  command: omp\nquiet:\n  command: x\n  mcp: false\nloud:\n  command: y\n  mcp: true\n",
        )
        .unwrap();
        assert_eq!(entries["omp"].mcp, None);
        assert!(entries["omp"].mcp_enabled());
        assert!(!entries["quiet"].mcp_enabled());
        assert!(entries["loud"].mcp_enabled());
    }

    /// 155 §8.1: the built-in table by command basename / npx package;
    /// unknown is all false; an explicit block wins; an entry without one
    /// serialises without the key and reads back as `None`.
    #[test]
    fn reports_table_and_optional_block() {
        let all = Reports {
            permission: true,
            turn_end: true,
            session_load: true,
        };
        let no_load = Reports {
            session_load: false,
            ..all
        };
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(Reports::for_command("omp", &args(&["acp"])), all);
        assert_eq!(Reports::for_command("/opt/bin/omp", &[]), all);
        assert_eq!(
            Reports::for_command("/usr/local/bin/opencode", &args(&["acp"])),
            all
        );
        assert_eq!(Reports::for_command("opencode2", &[]), all);
        assert_eq!(
            Reports::for_command(
                "npx",
                &args(&["-y", "@agentclientprotocol/claude-agent-acp"])
            ),
            all
        );
        assert_eq!(
            Reports::for_command(
                "npx",
                &args(&["-y", "@agentclientprotocol/codex-acp@1.11.0"])
            ),
            all
        );
        assert_eq!(Reports::for_command("codex-acp", &[]), all);
        assert_eq!(
            Reports::for_command("gemini", &args(&["--acp"])),
            Reports::default()
        );
        assert_eq!(
            Reports::for_command("npx", &args(&["-y", "some-acp"])),
            Reports::default()
        );
        assert_eq!(Reports::for_registry("codex-acp"), all);
        assert_eq!(Reports::for_registry("antigravity-acp"), no_load);
        assert_eq!(Reports::for_registry("py"), Reports::default());

        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "omp:\n  command: omp\nquiet:\n  command: omp\n  reports:\n    permission: false\n",
        )
        .unwrap();
        assert_eq!(entries["omp"].reports, None);
        assert_eq!(
            entries["omp"].reports(),
            all,
            "table when the block is absent"
        );
        assert_eq!(
            entries["quiet"].reports(),
            Reports::default(),
            "an explicit block is taken whole, unset keys false"
        );
        let yaml = serde_yaml::to_string(&entries).unwrap();
        assert_eq!(yaml.matches("reports:").count(), 1, "{yaml}");
        assert!(yaml.contains("permission: false"), "{yaml}");
    }

    /// 06 §8.6: the steering keys sit at the entry's top level; unset ones
    /// take the defaults, `nudge_after_secs: 0` turns the watch off, an
    /// unknown mode is a parse error, and an entry without them writes none.
    #[test]
    fn steer_keys_default_and_override() {
        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "omp:\n  command: omp\nslow:\n  command: x\n  steer: queue\n  steer_window_ms: 250\n  nudge_after_secs: 0\n  max_nudges: 2\n",
        )
        .unwrap();
        assert_eq!(
            entries["omp"].steer(),
            Steer {
                mode: SteerMode::Native,
                window: Duration::from_millis(1500),
                nudge_after: Some(Duration::from_secs(20)),
                max_nudges: 1,
            }
        );
        let agy: BTreeMap<String, Entry> = serde_yaml::from_str(
            "legacy:
  command: /x/agy_acp_server.par
cli:
  command: /opt/homebrew/bin/agy
  args: [acp]
forced:
  command: x
  steer: interrupt
",
        )
        .unwrap();
        assert_eq!(agy["legacy"].steer().mode, SteerMode::Queue);
        assert_eq!(agy["cli"].steer().mode, SteerMode::Queue);
        assert_eq!(agy["forced"].steer().mode, SteerMode::Interrupt);
        assert_eq!(
            entries["slow"].steer(),
            Steer {
                mode: SteerMode::Queue,
                window: Duration::from_millis(250),
                nudge_after: None,
                max_nudges: 2,
            }
        );
        let yaml = serde_yaml::to_string(&entries).unwrap();
        assert_eq!(yaml.matches("steer").count(), 2, "{yaml}");
        assert!(serde_yaml::from_str::<Entry>("command: x\nsteer: later\n").is_err());
    }

    #[test]
    fn describe_line() {
        assert!(describe(&BTreeMap::new()).contains("none configured"));
        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "claude:\n  command: npx\n  args: [-y, x]\ncodex:\n  command: codex-acp\n  description: ChatGPT\n",
        )
        .unwrap();
        assert_eq!(
            describe(&entries),
            "External harnesses: claude — npx -y x; codex — ChatGPT. A send_message to a busy harness steers it mid-turn (natively when supported, otherwise by interrupting within ~2 s and re-prompting with a note to resume), except queued harnesses (Antigravity/`agy` by default and any entry with `steer: queue`), where send_message is delivered at turn end — use stop_subagent to interrupt."
        );
    }

    /// Reproduces the real `~/.theuth/acp/agents.yaml` `agy` entry (Antigravity
    /// CLI 1.5.20, no `steer:` key): confirms variant/version/native-steer
    /// resolution yields `SteerMode::Queue` / `EffectiveSteer::Queue`, and
    /// verifies `describe()` accurately advertises turn-end delivery and
    /// `stop_subagent` for `agy`.
    #[test]
    fn agy_1_5_20_entry_resolves_to_queue_and_is_described_accurately() {
        use crate::antigravity::{self, Variant};
        use crate::steer_native::{self, EffectiveSteer};
        use agent_client_protocol::schema::ProtocolVersion;
        use agent_client_protocol::v1::schema::{
            AgentCapabilities, Implementation, InitializeResponse, Meta,
        };

        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "agy:
  command: /opt/homebrew/bin/agy
  args:
    - acp
  env: {}
  description: Antigravity CLI 1.5.20
  reports:
    permission: true
    turn_end: true
    session_load: true
omp:
  command: /opt/homebrew/bin/omp
  args:
    - acp
  description: Oh My Pi coding agent
",
        )
        .unwrap();

        let agy = &entries["agy"];
        assert_eq!(agy.steering.steer, None);
        assert_eq!(
            antigravity::variant_for_entry("agy", agy),
            Some(Variant::Cli)
        );
        assert_eq!(antigravity::parse_version("1.5.20"), Some((1, 5, 20)));
        assert!(antigravity::supports_native_steer_version("1.5.20"));

        // Live `agy acp` 1.5.20 `initialize` payload: no `_meta.steering.supported`.
        let mut init = InitializeResponse::new(ProtocolVersion::V1);
        init.agent_info = Some(Implementation::new("Antigravity ACP Server", "1.5.20"));
        let caps_meta: Meta = serde_json::from_value(serde_json::json!({
            "antigravity": { "tier": true, "systemPrompt": { "append": true } }
        }))
        .unwrap();
        init.agent_capabilities = AgentCapabilities::new().meta(caps_meta);

        let native = steer_native::detect(&init, Some(&agy.command), &agy.args);
        assert_eq!(native, None);

        let resolved = agy.steer_for(Some("agy"));
        assert_eq!(resolved.mode, SteerMode::Queue);
        assert_eq!(
            steer_native::resolve_effective(resolved.mode, native),
            EffectiveSteer::Queue
        );
        assert_eq!(
            steer_native::resolve_for_entry(agy.steering.steer, Some(Variant::Cli), native),
            EffectiveSteer::Queue
        );

        let desc = describe(&entries);
        assert!(
            desc.contains("agy — Antigravity CLI 1.5.20 (send_message delivered at turn end)"),
            "{desc}"
        );
        assert!(
            !desc.contains("omp — Oh My Pi coding agent (send_message delivered at turn end)"),
            "{desc}"
        );
        assert!(desc.contains("delivered at turn end"), "{desc}");
        assert!(desc.contains("stop_subagent"), "{desc}");
    }

    #[test]
    fn plugin_and_mcp_allow_defaults_and_round_trip() {
        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "default:
  command: omp
off:
  command: omp
  plugin: false
  mcp_allow:
    - knowledge_*
    - task_*
",
        )
        .unwrap();
        assert_eq!(entries["default"].plugin, None);
        assert!(entries["default"].plugin_enabled());
        assert!(entries["default"].mcp_allow.is_empty());
        assert_eq!(entries["off"].plugin, Some(false));
        assert!(!entries["off"].plugin_enabled());
        assert_eq!(entries["off"].mcp_allow, vec!["knowledge_*", "task_*"]);
        let yaml = serde_yaml::to_string(&entries).unwrap();
        assert_eq!(yaml.matches("plugin:").count(), 1, "{yaml}");
        assert_eq!(yaml.matches("mcp_allow:").count(), 1, "{yaml}");
    }

    #[test]
    fn antigravity_reports_and_default_steer() {
        let all = Reports {
            permission: true,
            turn_end: true,
            session_load: true,
        };
        let legacy = Reports {
            permission: true,
            turn_end: true,
            session_load: false,
        };
        assert_eq!(Reports::for_registry("antigravity-acp"), legacy);
        assert_eq!(Reports::for_registry("agy_acp_server"), legacy);
        assert_eq!(Reports::for_registry("agy"), all);
        assert_eq!(
            Reports::for_command(
                "/Users/sky/.theuth/acp/bin/antigravity-acp/agy_acp_server.par",
                &[]
            ),
            legacy
        );
        assert_eq!(
            Reports::for_command("/usr/local/bin/agy", &["acp".into()]),
            all
        );

        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "antigravity-acp:
  command: /bin/agy_acp_server.par
agy-cli:
  command: /opt/homebrew/bin/agy
  args: [acp]
explicit:
  command: agy
  args: [acp]
  steer: interrupt
wrapper:
  command: /usr/local/bin/custom-wrapper
omp:
  command: omp
",
        )
        .unwrap();
        assert_eq!(entries["antigravity-acp"].steer().mode, SteerMode::Queue);
        assert_eq!(entries["agy-cli"].steer().mode, SteerMode::Queue);
        assert_eq!(
            entries["explicit"].steer().mode,
            SteerMode::Interrupt,
            "explicit YAML steer wins over antigravity default"
        );
        assert_eq!(
            entries["wrapper"].steer_for(Some("antigravity-acp")).mode,
            SteerMode::Queue,
            "key-based antigravity detection sets queue default"
        );
        assert_eq!(entries["omp"].steer().mode, SteerMode::Native);
    }

    #[test]
    fn harness_kind_detection_covers_key_command_args_and_agent_info() {
        let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            HarnessKind::detect(
                Some("claude-acp"),
                Some("npx"),
                &args(&["-y", "@agentclientprotocol/claude-agent-acp@0.113.0"]),
                None,
            ),
            Some(HarnessKind::Claude)
        );
        assert_eq!(
            HarnessKind::detect(None, Some("/bin/custom"), &[], Some("claude-agent-acp")),
            Some(HarnessKind::Claude)
        );
        assert_eq!(
            HarnessKind::detect(
                Some("codex"),
                Some("npx"),
                &args(&["-y", "@agentclientprotocol/codex-acp@2.12.1"]),
                None,
            ),
            Some(HarnessKind::Codex)
        );
        assert_eq!(
            HarnessKind::detect(None, Some("/opt/homebrew/bin/omp"), &args(&["acp"]), None),
            Some(HarnessKind::Omp)
        );
        assert_eq!(
            HarnessKind::detect(
                None,
                Some("/path/agy_acp_server.par"),
                &[],
                Some("antigravity-acp"),
            ),
            Some(HarnessKind::Antigravity)
        );
        assert_eq!(
            HarnessKind::detect(
                Some("opencode"),
                Some("opencode"),
                &args(&["acp"]),
                Some("OpenCode")
            ),
            None
        );
    }
}
