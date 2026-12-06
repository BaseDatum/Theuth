//! Google Antigravity ACP detection, variant defaults, and model-id
//! normalisation.
//!
//! Two Antigravity ACP servers exist in the wild:
//! - [`Variant::Legacy`]: standalone `agy_acp_server.par` / `agy_acp_server`
//!   (e.g. 1.5.2 from the ACP registry). Has known quirks (cancel-on-steer
//!   stalls, dropped permission steps, no native steering), so its defaults
//!   stay conservative (`Reports::default()`, `SteerMode::Queue`).
//! - [`Variant::Cli`]: built-in `agy acp` inside Antigravity CLI (≥ 1.5.5
//!   recommended; ACP introduced in 1.5.0). Advertises `loadSession`,
//!   `session/resume`, and separate `model` + `thought_level` config options.
//!   Defaults to [`SteerMode::Queue`] because live verification against
//!   `agy acp` 1.5.20 showed concurrent `session/prompt` ends the first turn
//!   early and streams its output into the second (see `steer_native::detect`).

use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOptions,
};

use crate::agents::{Entry, Reports, SteerMode};

/// Minimum Antigravity CLI version preferred by `/acp add` and migration hints.
pub const MIN_CLI_VERSION: (u64, u64, u64) = (1, 5, 5);

/// Minimum Antigravity CLI version whose built-in `agy acp` supports native
/// mid-turn steering via concurrent `session/prompt` (introduced in 1.5.0).
pub const MIN_NATIVE_STEER_VERSION: (u64, u64, u64) = (1, 5, 0);

/// Which Antigravity ACP server implementation a harness refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// Standalone `agy_acp_server.par` / `agy_acp_server(.exe)` binary.
    Legacy,
    /// Built-in `agy acp` subcommand of the Antigravity CLI.
    Cli,
}

impl Variant {
    /// Default [`Reports`] capability flags for this Antigravity variant.
    ///
    /// - [`Variant::Cli`]: `agy acp` advertises `loadSession: true`, reports
    ///   permission prompts (with dedup fixes), and returns from
    ///   `session/prompt` at turn end.
    /// - [`Variant::Legacy`]: keeps the conservative all-false defaults.
    #[must_use]
    pub const fn default_reports(self) -> Reports {
        match self {
            Self::Cli => Reports {
                permission: true,
                turn_end: true,
                session_load: true,
            },
            Self::Legacy => Reports {
                permission: true,
                turn_end: true,
                session_load: false,
            },
        }
    }

    /// Default [`SteerMode`] for this Antigravity variant when `steer:` is
    /// omitted from `agents.yaml`.
    ///
    /// - [`Variant::Legacy`]: always [`SteerMode::Queue`] (cancel stalls turns).
    /// - [`Variant::Cli`]: [`SteerMode::Native`] when the server supports
    ///   native steering, else [`SteerMode::Queue`].
    #[must_use]
    pub const fn default_steer(self, supports_native: bool) -> SteerMode {
        match self {
            Self::Legacy => SteerMode::Queue,
            Self::Cli if supports_native => SteerMode::Native,
            Self::Cli => SteerMode::Queue,
        }
    }
}

/// Signals used by [`detect`] to determine whether a harness is Antigravity.
///
/// Callers supply whichever fields they have (e.g. `agents.yaml` key, launch
/// command + args, and/or `initialize.agentInfo`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Probe<'a> {
    /// `agents.yaml` key or ACP registry id (`antigravity-acp`, `agy`, `antigravity`).
    pub key: Option<&'a str>,
    /// Executable path or command name (`agy`, `/opt/homebrew/bin/agy`, `.../agy_acp_server.par`).
    pub command: Option<&'a str>,
    /// Command arguments (`["acp"]`, `["--uid="]`, ...).
    pub args: &'a [String],
    /// `initialize.agentInfo.name` (`"Antigravity ACP Server"`, `"antigravity-acp"`, ...).
    pub agent_name: Option<&'a str>,
    /// `initialize.agentInfo.version` (`"1.5.20"`, `"1.5.2"`, ...).
    pub agent_version: Option<&'a str>,
}

/// Single Antigravity detection entrypoint used everywhere theuth needs to
/// recognise an Antigravity harness and distinguish [`Variant::Legacy`] from
/// [`Variant::Cli`].
///
/// Precedence:
/// 1. `command` + `args` (most specific: a migrated `antigravity-acp` entry
///    running `agy acp` is [`Variant::Cli`]).
/// 2. `agent_name` (+ optional `agent_version`) from `initialize.agentInfo`.
/// 3. `key` (`agents.yaml` key or registry id).
#[must_use]
pub fn detect(probe: Probe<'_>) -> Option<Variant> {
    if let Some(cmd) = probe.command
        && let Some(v) = detect_command(cmd, probe.args)
    {
        return Some(v);
    }
    if let Some(name) = probe.agent_name
        && let Some(v) = detect_agent_info(name, probe.agent_version)
    {
        return Some(v);
    }
    if let Some(key) = probe.key
        && let Some(v) = detect_key(key)
    {
        return Some(v);
    }
    None
}

/// Convenience wrapper over [`detect`] matching all available signals.
#[must_use]
pub fn variant(
    key: Option<&str>,
    command: Option<&str>,
    args: &[String],
    agent_name: Option<&str>,
    agent_version: Option<&str>,
) -> Option<Variant> {
    detect(Probe {
        key,
        command,
        args,
        agent_name,
        agent_version,
    })
}

/// Convenience wrapper over [`detect`] for a command + argument list.
#[must_use]
pub fn variant_for_command(command: &str, args: &[String]) -> Option<Variant> {
    detect(Probe {
        command: Some(command),
        args,
        ..Default::default()
    })
}

/// Convenience wrapper over [`detect`] for an `agents.yaml` key or registry id.
#[must_use]
pub fn variant_for_key(key: &str) -> Option<Variant> {
    detect(Probe {
        key: Some(key),
        ..Default::default()
    })
}

/// Convenience wrapper over [`detect`] for `initialize.agentInfo`.
#[must_use]
pub fn variant_for_agent_info(name: &str, version: Option<&str>) -> Option<Variant> {
    detect(Probe {
        agent_name: Some(name),
        agent_version: version,
        ..Default::default()
    })
}

/// Convenience wrapper over [`detect`] for a named `agents.yaml` [`Entry`].
#[must_use]
pub fn variant_for_entry(key: &str, entry: &Entry) -> Option<Variant> {
    detect(Probe {
        key: Some(key),
        command: Some(&entry.command),
        args: &entry.args,
        ..Default::default()
    })
}

/// Whether [`detect`] identifies the probe as any Antigravity variant.
#[must_use]
pub fn is_antigravity(probe: Probe<'_>) -> bool {
    detect(probe).is_some()
}

fn detect_command(command: &str, args: &[String]) -> Option<Variant> {
    let base = command
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".exe").unwrap_or(&base);
    let stem_no_par = stem.strip_suffix(".par").unwrap_or(stem);
    if stem_no_par == "agy_acp_server" {
        return Some(Variant::Legacy);
    }
    if matches!(stem, "agy" | "antigravity") && args.iter().any(|a| a == "acp") {
        return Some(Variant::Cli);
    }
    None
}

fn detect_agent_info(name: &str, version: Option<&str>) -> Option<Variant> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "antigravity acp server" | "antigravity-cli" | "agy" | "agy-acp" | "agy acp" => {
            Some(Variant::Cli)
        }
        "antigravity-acp" | "agy_acp_server" | "agy-acp-server" => Some(Variant::Legacy),
        "google antigravity" => {
            if version.is_some_and(meets_min_cli_version) {
                Some(Variant::Cli)
            } else {
                Some(Variant::Legacy)
            }
        }
        _ if lower.contains("antigravity") => {
            if lower.contains("cli") || lower.contains("acp server") {
                Some(Variant::Cli)
            } else {
                Some(Variant::Legacy)
            }
        }
        _ => None,
    }
}

fn detect_key(key: &str) -> Option<Variant> {
    match key.trim().to_ascii_lowercase().as_str() {
        "antigravity-acp" => Some(Variant::Legacy),
        "agy" | "antigravity" => Some(Variant::Cli),
        _ => None,
    }
}

/// Parse a `major.minor[.patch]` semantic version from CLI output or
/// `agentInfo.version` (e.g. `"1.5.20"`, `"agy 1.5.5"`, `"v1.5.5-rc1"`).
#[must_use]
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    for token in raw.split_whitespace() {
        let trimmed = token
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .split(['-', '+', ',', ')', ']'])
            .next()
            .unwrap_or("");
        let mut parts = trimmed.split('.');
        let major = parts.next()?.parse::<u64>().ok();
        let minor = parts.next().and_then(|s| s.parse::<u64>().ok());
        let patch = parts.next().and_then(|s| s.parse::<u64>().ok());
        if let (Some(maj), Some(min)) = (major, minor) {
            return Some((maj, min, patch.unwrap_or(0)));
        }
    }
    None
}

/// Whether `raw` parses as an Antigravity CLI version `>= MIN_CLI_VERSION` (1.5.5).
#[must_use]
pub fn meets_min_cli_version(raw: &str) -> bool {
    parse_version(raw).is_some_and(|v| v >= MIN_CLI_VERSION)
}

/// Whether `raw` parses as a CLI version that supports native concurrent-prompt
/// steering (`>= MIN_NATIVE_STEER_VERSION`, 1.5.0).
#[must_use]
pub fn supports_native_steer_version(raw: &str) -> bool {
    parse_version(raw).is_some_and(|v| v >= MIN_NATIVE_STEER_VERSION)
}

/// Effort suffixes that legacy Antigravity model ids append to base ids.
/// Longest first; `extra` maps to Antigravity's `xhigh` thought level.
const EFFORT_SUFFIXES: &[(&str, &str)] = &[
    ("-minimal", "minimal"),
    ("-medium", "medium"),
    ("-xhigh", "xhigh"),
    ("-extra", "xhigh"),
    ("-high", "high"),
    ("-low", "low"),
    ("-max", "max"),
];

/// Split a possibly effort-suffixed Antigravity model id into `(base_id, effort)`.
///
/// Antigravity's `agy acp` `session/set_config_option` expects base model ids
/// such as `gemini-4-neon` or `claude-opus-5-5` with effort controlled via the
/// separate `thought_level` option — never suffixed ids like
/// `gemini-4-neon-high`.
#[must_use]
pub fn split_model_effort(raw: &str) -> (&str, Option<&str>) {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for &(suffix, effort) in EFFORT_SUFFIXES {
        if lower.ends_with(suffix) && trimmed.len() > suffix.len() {
            return (&trimmed[..trimmed.len() - suffix.len()], Some(effort));
        }
    }
    (trimmed, None)
}

/// Normalise an Antigravity model id to its base id (e.g. `gemini-4-neon-high`
/// → `gemini-4-neon`), stripping any trailing effort suffix.
#[must_use]
pub fn normalize_model_id(raw: &str) -> &str {
    split_model_effort(raw).0
}

/// Normalise `raw` before `session/set_config_option` for the `model` option.
///
/// Always strips effort suffixes (e.g. `gemini-4-neon-high` → `gemini-4-neon`)
/// unless the live `model` config option explicitly lists `raw` and does *not*
/// list the stripped base (e.g. `gpt-oss-120b-medium`, which has no bare
/// `gpt-oss-120b` option in `agy acp`).
#[must_use]
pub fn normalize_model_for_options<'a>(raw: &'a str, options: &[SessionConfigOption]) -> &'a str {
    let trimmed = raw.trim();
    let base = normalize_model_id(trimmed);
    if base == trimmed {
        return base;
    }
    let Some(model_opt) = options
        .iter()
        .find(|o| o.category == Some(SessionConfigOptionCategory::Model))
        .or_else(|| {
            options.iter().find(|o| {
                o.id.0.to_ascii_lowercase().contains("model")
                    || o.name.to_ascii_lowercase().contains("model")
            })
        })
    else {
        return base;
    };
    let values = select_option_values(model_opt);
    if !values.is_empty() && values.contains(&trimmed) && !values.contains(&base) {
        return trimmed;
    }
    base
}

fn select_option_values(opt: &SessionConfigOption) -> Vec<&str> {
    let SessionConfigKind::Select(select) = &opt.kind else {
        return Vec::new();
    };
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(v) => v.iter().map(|o| &*o.value.0).collect(),
        SessionConfigSelectOptions::Grouped(g) => g
            .iter()
            .flat_map(|grp| grp.options.iter().map(|o| &*o.value.0))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{
        SessionConfigId, SessionConfigSelect, SessionConfigSelectOption, SessionConfigValueId,
    };

    fn args(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_owned()).collect()
    }

    fn model_option(values: &[&str]) -> SessionConfigOption {
        let opts = values
            .iter()
            .map(|v| SessionConfigSelectOption::new(SessionConfigValueId::new(*v), *v))
            .collect();
        let select = SessionConfigSelect::new(
            SessionConfigValueId::new(values[0]),
            SessionConfigSelectOptions::Ungrouped(opts),
        );
        SessionConfigOption::new(
            SessionConfigId::new("model"),
            "Model",
            SessionConfigKind::Select(select),
        )
        .category(SessionConfigOptionCategory::Model)
    }

    #[test]
    fn detection_table_keys_commands_and_agent_info() {
        // Keys
        assert_eq!(variant_for_key("antigravity-acp"), Some(Variant::Legacy));
        assert_eq!(variant_for_key("Antigravity-ACP"), Some(Variant::Legacy));
        assert_eq!(variant_for_key("agy"), Some(Variant::Cli));
        assert_eq!(variant_for_key("antigravity"), Some(Variant::Cli));
        assert_eq!(variant_for_key("claude-acp"), None);
        assert_eq!(variant_for_key("codex"), None);
        assert_eq!(variant_for_key("omp"), None);
        assert_eq!(variant_for_key("opencode"), None);

        // Commands + args
        assert_eq!(
            variant_for_command(
                "/Users/sky/.theuth/acp/bin/antigravity-acp/agy_acp_server.par",
                &[]
            ),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_command("./agy_acp_server.par", &args(&["--uid="])),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_command("agy_acp_server", &[]),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_command(r"C:\antigravity\agy_acp_server.exe", &[]),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_command("/opt/homebrew/bin/agy", &args(&["acp"])),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant_for_command("agy", &args(&["acp", "--sandbox"])),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant_for_command("agy.exe", &args(&["acp"])),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant_for_command("/usr/local/bin/antigravity", &args(&["acp"])),
            Some(Variant::Cli)
        );
        // `agy` without `acp` subcommand is not an ACP server command
        assert_eq!(variant_for_command("agy", &args(&["--version"])), None);
        assert_eq!(variant_for_command("omp", &args(&["acp"])), None);
        assert_eq!(variant_for_command("opencode", &args(&["acp"])), None);

        // agentInfo names
        assert_eq!(
            variant_for_agent_info("Antigravity ACP Server", Some("1.5.20")),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant_for_agent_info("antigravity-acp", Some("1.5.2")),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_agent_info("Google Antigravity", Some("1.5.2")),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_agent_info("Google Antigravity", Some("1.5.20")),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant_for_agent_info("agy_acp_server", None),
            Some(Variant::Legacy)
        );
        assert_eq!(
            variant_for_agent_info("Claude Agent", Some("0.113.0")),
            None
        );
        assert_eq!(variant_for_agent_info("Codex", Some("2.12.1")), None);

        // Precedence: explicit command overrides key
        assert_eq!(
            variant(
                Some("antigravity-acp"),
                Some("/opt/homebrew/bin/agy"),
                &args(&["acp"]),
                None,
                None,
            ),
            Some(Variant::Cli)
        );
        assert_eq!(
            variant(
                Some("agy"),
                Some("/tmp/agy_acp_server.par"),
                &[],
                None,
                None,
            ),
            Some(Variant::Legacy)
        );
    }

    #[test]
    fn variant_default_reports_and_steer() {
        assert_eq!(
            Variant::Cli.default_reports(),
            Reports {
                permission: true,
                turn_end: true,
                session_load: true,
            }
        );
        assert_eq!(
            Variant::Legacy.default_reports(),
            Reports {
                permission: true,
                turn_end: true,
                session_load: false,
            }
        );

        assert_eq!(Variant::Legacy.default_steer(false), SteerMode::Queue);
        assert_eq!(Variant::Legacy.default_steer(true), SteerMode::Queue);
        assert_eq!(Variant::Cli.default_steer(true), SteerMode::Native);
        assert_eq!(Variant::Cli.default_steer(false), SteerMode::Queue);
    }

    #[test]
    fn version_parsing() {
        assert_eq!(parse_version("1.5.20"), Some((1, 5, 20)));
        assert_eq!(parse_version("1.5.20\n"), Some((1, 5, 20)));
        assert_eq!(parse_version("agy 1.5.5 (abc123)"), Some((1, 5, 5)));
        assert_eq!(parse_version("v1.5.4-rc1"), Some((1, 5, 4)));
        assert_eq!(parse_version("1.6"), Some((1, 6, 0)));
        assert_eq!(parse_version("unknown"), None);

        assert!(meets_min_cli_version("1.5.5"));
        assert!(meets_min_cli_version("1.5.20"));
        assert!(meets_min_cli_version("2.0.0"));
        assert!(!meets_min_cli_version("1.5.4"));
        assert!(!meets_min_cli_version("1.5.2"));
        assert!(supports_native_steer_version("1.5.0"));
        assert!(!supports_native_steer_version("1.4.9"));
    }

    #[test]
    fn model_id_normalisation() {
        assert_eq!(normalize_model_id("gemini-4-neon-high"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon-xhigh"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon-medium"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon-low"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon-minimal"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon-max"), "gemini-4-neon");
        assert_eq!(normalize_model_id("gemini-4-neon"), "gemini-4-neon");
        assert_eq!(
            normalize_model_id("claude-opus-5-5-high"),
            "claude-opus-5-5"
        );
        assert_eq!(
            normalize_model_id("gemini-pro-orchestrator-neon"),
            "gemini-pro-orchestrator-neon"
        );
        assert_eq!(
            split_model_effort("gemini-4-neon-xhigh"),
            ("gemini-4-neon", Some("xhigh"))
        );
        assert_eq!(split_model_effort("gemini-4-neon"), ("gemini-4-neon", None));

        // Against real `agy acp` 1.5.20 option values:
        let opts = vec![model_option(&[
            "gemini-4-neon",
            "claude-opus-5-5",
            "gpt-oss-120b-medium",
        ])];
        assert_eq!(
            normalize_model_for_options("gemini-4-neon-high", &opts),
            "gemini-4-neon"
        );
        assert_eq!(
            normalize_model_for_options("claude-opus-5-5-low", &opts),
            "claude-opus-5-5"
        );
        // Preserves literal server option when no base id exists
        assert_eq!(
            normalize_model_for_options("gpt-oss-120b-medium", &opts),
            "gpt-oss-120b-medium"
        );
        // Without options list, never sends suffixed id
        assert_eq!(
            normalize_model_for_options("gemini-4-neon-high", &[]),
            "gemini-4-neon"
        );
    }
}
