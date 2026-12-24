//! One agent file: `agents/<name>.md` (67 §6.1). YAML front matter, the body
//! is the charter. Parse, render, atomic write, a single-key rewrite, and
//! the synthesised built-in default agent.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::types::{AgentFile, AgentLimits, AgentName, Budget, RunsIn};

/// Directory under `data_dir` holding the agent files.
pub const DIR: &str = "agents";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LimitsFrontMatter {
    max_live_children: Option<f64>,
    max_live_children_agent: Option<f64>,
    max_spawns_per_hour: Option<f64>,
    max_model_calls_per_hour: Option<f64>,
}

/// One `fallback:` entry: `{harness?, model}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FallbackFrontMatter {
    harness: Option<String>,
    model: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FrontMatter {
    title: Option<String>,
    reports_to: Option<String>,
    org: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    tools: Option<String>,
    mcp: Option<Vec<String>>,
    budget: Option<String>,
    capabilities: Option<String>,
    paused: Option<bool>,
    proposed_by: Option<String>,
    runs_in: Option<String>,
    memory: Option<String>,
    isolated_memory: Option<bool>,
    view_bytes: Option<u32>,
    tail_mode: Option<String>,
    /// R3-12: read as a number and refused unless whole (a clear reason, not
    /// a front-matter type error).
    tail_low_bytes: Option<f64>,
    tail_high_bytes: Option<f64>,
    tail_low_share: Option<f64>,
    tail_high_share: Option<f64>,
    profile: Option<String>,
    memory_model: Option<String>,
    memory_effort: Option<String>,
    /// 238 S8: maximum concurrent streams (`1..=8`, default `1`); read as f64
    /// so fractional values return a clear validation error.
    streams: Option<f64>,
    suggestions: Option<bool>,
    /// 01a25fc9-e3ef #3: parsed per-entry so a single malformed item is skipped
    /// with a warning instead of failing the whole agent file.
    fallback: Option<Vec<serde_json::Value>>,
    limits: Option<LimitsFrontMatter>,
    profiles: Option<Vec<String>>,
    tools_extra: Option<Vec<String>>,
    never: Option<Vec<String>>,
    environments: Option<Vec<String>>,
    roles: Option<Vec<String>>,
    subagents_exceed_parent: Option<bool>,
}

/// `true` when `name` matches `[a-z][a-z0-9-]{0,31}` (243 D2/D6).
pub fn is_valid_role_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validate and normalize an agent's `roles:` list: trim whitespace, reject
/// reserved `"user"` and names outside `[a-z][a-z0-9-]{0,31}`, and deduplicate
/// while preserving order (243 D2/D6).
pub fn validate_roles(raw: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let name = entry.trim();
        if name == "user" {
            return Err("roles: \"user\" is reserved".into());
        }
        if !is_valid_role_name(name) {
            return Err(format!("roles: {name:?}: expected [a-z][a-z0-9-]{{0,31}}"));
        }
        if !out.iter().any(|existing: &String| existing == name) {
            out.push(name.to_owned());
        }
    }
    Ok(out)
}

/// Normalize an agent's `environments:` list: trim whitespace, drop empties,
/// and deduplicate while preserving order.
pub(crate) fn normalize_environments(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let name = entry.trim();
        if !name.is_empty() && !out.iter().any(|existing: &String| existing == name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// `true` when `next` adds at least one environment not already present in `prev`.
pub(crate) fn widens_environments(prev: &[String], next: &[String]) -> bool {
    next.iter().any(|env| !prev.iter().any(|old| old == env))
}

/// Environment names present in `prev` that were removed in `next` (order preserved).
pub(crate) fn removed_environments(prev: &[String], next: &[String]) -> Vec<String> {
    prev.iter()
        .filter(|old| !next.iter().any(|env| env == *old))
        .cloned()
        .collect()
}

/// Parse one file's text as the agent `name`. `Err` is the user-facing reason
/// (`agent name …`, `front matter: …`, `budget: …`, `tools: …`, `runs_in: …`,
/// `memory: …`, `view_bytes: …`, `tail_…: …`, `profile: …`, `empty charter`,
/// `theuth is reserved`).
pub fn parse(name: &str, text: &str) -> Result<AgentFile, String> {
    let name = AgentName::new(name)?;
    if name.as_str() == AgentName::DEFAULT {
        return Err("theuth is reserved: the default agent has no roster file".into());
    }
    // 179: the agent crate reads `paused` at boot with this same parse.
    let (data, content) = agent::supervisor::pause::front_matter::<FrontMatter>(text)?;
    let fm = data.unwrap_or_default();
    // gray_matter returns empty `content` for input no longer than its `---`
    // delimiter; a three-byte charter ("QA.") is still a charter.
    let body = if text.len() <= 3 { text } else { &content }.trim();
    if body.is_empty() {
        return Err("empty charter".into());
    }
    let org = crate::org::normalize_org(fm.org)?;
    let tools = trimmed(fm.tools);
    if let Some(t) = &tools
        && !matches!(t.as_str(), "read_only" | "mutating" | "destructive")
    {
        return Err(format!(
            "tools: expected read_only|mutating|destructive, got {t:?}"
        ));
    }
    let budget = fm.budget.as_deref().map_or(Ok(Budget::None), str::parse)?;
    // 137 §10 / 235 §8: `memory: epochs | endless | log`, `fractal` (the product
    // name) read as `endless` (`render` keeps writing `endless` for older engines);
    // `view_bytes` within the fold's range.
    let memory = trimmed(fm.memory)
        .map(|m| {
            let wire = if m == "fractal" {
                "endless"
            } else {
                m.as_str()
            };
            wire.parse::<agent::MemoryMode>()
                .map_err(|_| format!("memory: expected epochs|fractal|endless|log, got {m:?}"))
        })
        .transpose()?;
    if let Some(b) = fm.view_bytes
        && !(16_000..=256_000).contains(&b)
    {
        return Err(format!("view_bytes: expected 16000..=256000, got {b}"));
    }
    // 201 §4.2 / §7.1: the tail keys within the `agent.endless` ranges; a pair
    // given in full must have its high mark above its low one.
    let tail_mode = trimmed(fm.tail_mode)
        .map(|m| {
            m.parse::<agent::TailMode>()
                .map_err(|_| format!("tail_mode: expected fixed|scaled, got {m:?}"))
        })
        .transpose()?;
    let profile = trimmed(fm.profile)
        .map(|p| {
            p.parse::<agent::Profile>()
                .map_err(|_| format!("profile: expected auto|standard|small, got {p:?}"))
        })
        .transpose()?;
    let whole = |key: &str, v: Option<f64>, lo: u32, hi: u32| -> Result<Option<u32>, String> {
        let Some(v) = v else { return Ok(None) };
        if v.fract() != 0.0 || !v.is_finite() {
            return Err(format!("{key}: expected a whole number of bytes, got {v}"));
        }
        if !(f64::from(lo)..=f64::from(hi)).contains(&v) {
            return Err(format!("{key}: expected {lo}..={hi}, got {v}"));
        }
        Ok(Some(v as u32))
    };
    let tail_low_bytes = whole("tail_low_bytes", fm.tail_low_bytes, 8_000, 256_000)?;
    let tail_high_bytes = whole("tail_high_bytes", fm.tail_high_bytes, 16_000, 512_000)?;
    for (key, v, lo, hi) in [
        ("tail_low_share", fm.tail_low_share, 0.02, 0.40),
        ("tail_high_share", fm.tail_high_share, 0.05, 0.60),
    ] {
        if let Some(v) = v
            && !(lo..=hi).contains(&v)
        {
            return Err(format!("{key}: expected {lo}..={hi}, got {v}"));
        }
    }
    if let (Some(lo), Some(hi)) = (tail_low_bytes, tail_high_bytes)
        && hi <= lo
    {
        return Err(format!(
            "tail_high_bytes: {hi} must be above tail_low_bytes {lo}"
        ));
    }
    if let (Some(lo), Some(hi)) = (fm.tail_low_share, fm.tail_high_share)
        && hi <= lo
    {
        return Err(format!(
            "tail_high_share: {hi} must be above tail_low_share {lo}"
        ));
    }
    let streams = match fm.streams {
        None => 1,
        Some(v) if v.is_finite() && v.fract() == 0.0 && (1.0..=8.0).contains(&v) => v as u8,
        Some(v) => return Err(format!("streams: expected 1..=8, got {v}")),
    };
    let pos_whole = |key: &str, v: Option<f64>| -> Result<Option<u32>, String> {
        let Some(v) = v else { return Ok(None) };
        if !v.is_finite() || v.fract() != 0.0 || v < 1.0 || v > f64::from(u32::MAX) {
            return Err(format!(
                "limits.{key}: expected a whole number >= 1, got {v}"
            ));
        }
        Ok(Some(v as u32))
    };
    let limits = match fm.limits {
        None => None,
        Some(l) => {
            let parsed = AgentLimits {
                max_live_children: pos_whole("max_live_children", l.max_live_children)?,
                max_live_children_agent: pos_whole(
                    "max_live_children_agent",
                    l.max_live_children_agent,
                )?,
                max_spawns_per_hour: pos_whole("max_spawns_per_hour", l.max_spawns_per_hour)?,
                max_model_calls_per_hour: pos_whole(
                    "max_model_calls_per_hour",
                    l.max_model_calls_per_hour,
                )?,
            };
            (!parsed.is_empty()).then_some(parsed)
        }
    };
    let fallback = fm
        .fallback
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .filter_map(
            |(i, raw)| match serde_json::from_value::<FallbackFrontMatter>(raw) {
                Ok(f) => {
                    let model = f.model.trim().to_owned();
                    if model.is_empty() {
                        tracing::warn!(
                            agent = %name.as_str(),
                            index = i,
                            "skipping malformed fallback entry: empty model"
                        );
                        None
                    } else {
                        Some(agent::FallbackModel {
                            harness: trimmed(f.harness),
                            model,
                        })
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        agent = %name.as_str(),
                        index = i,
                        "skipping malformed fallback entry: {e}"
                    );
                    None
                }
            },
        )
        .collect();
    Ok(AgentFile {
        title: trimmed(fm.title).unwrap_or_else(|| name.as_str().to_owned()),
        name,
        reports_to: trimmed(fm.reports_to).unwrap_or_else(|| AgentName::DEFAULT.to_owned()),
        org,
        model: trimmed(fm.model),
        effort: trimmed(fm.effort),
        tools,
        mcp: fm.mcp.map(|l| {
            l.into_iter()
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .collect()
        }),
        budget,
        capabilities: trimmed(fm.capabilities),
        paused: fm.paused.unwrap_or(false),
        proposed_by: trimmed(fm.proposed_by),
        runs_in: fm.runs_in.as_deref().map_or(Ok(RunsIn::Any), str::parse)?,
        memory,
        isolated_memory: fm.isolated_memory.unwrap_or(false),
        view_bytes: fm.view_bytes,
        tail_mode,
        tail_low_bytes,
        tail_high_bytes,
        tail_low_share: fm.tail_low_share,
        tail_high_share: fm.tail_high_share,
        profile,
        memory_model: trimmed(fm.memory_model),
        memory_effort: trimmed(fm.memory_effort),
        streams,
        suggestions: fm.suggestions.unwrap_or(false),
        fallback,
        limits,
        profiles: fm.profiles.map(|l| {
            l.into_iter()
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty())
                .collect()
        }),
        tools_extra: fm
            .tools_extra
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect(),
        never: fm
            .never
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect(),
        environments: normalize_environments(fm.environments.unwrap_or_default()),
        roles: validate_roles(fm.roles.unwrap_or_default())?,
        subagents_exceed_parent: fm.subagents_exceed_parent.unwrap_or(false),
        body: body.to_owned(),
    })
}

/// Trim; empty → `None`.
fn trimmed(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Render the file text: front matter with only the keys that differ from
/// their defaults, a blank line, the charter, trailing newline. `parse` of
/// the result is the input (`render_parse_round_trip`).
pub fn render(f: &AgentFile) -> String {
    let mut s = String::new();
    if f.title != f.name.as_str() {
        s.push_str(&format!("title: {}\n", yaml_str(&f.title)));
    }
    if f.reports_to != AgentName::DEFAULT {
        s.push_str(&format!("reports_to: {}\n", f.reports_to.trim()));
    }
    if let Some(o) = f.org.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
        s.push_str(&format!("org: {}\n", yaml_str(o)));
    }
    if let Some(m) = f.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        s.push_str(&format!("model: {m}\n"));
    }
    if let Some(e) = f.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        s.push_str(&format!("effort: {e}\n"));
    }
    if let Some(t) = f.tools.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        s.push_str(&format!("tools: {t}\n"));
    }
    if let Some(m) = &f.mcp {
        s.push_str(&format!("mcp: [{}]\n", m.join(", ")));
    }
    if f.budget != Budget::None {
        s.push_str(&format!("budget: {}\n", f.budget));
    }
    if let Some(c) = f
        .capabilities
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        s.push_str(&format!("capabilities: {}\n", yaml_str(c)));
    }
    if f.paused {
        s.push_str("paused: true\n");
    }
    if let Some(p) = f
        .proposed_by
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        s.push_str(&format!("proposed_by: {p}\n"));
    }
    if !f.runs_in.is_any() {
        s.push_str(&format!("runs_in: {}\n", f.runs_in));
    }
    if f.isolated_memory {
        s.push_str("isolated_memory: true\n");
    }
    if let Some(m) = f.memory {
        s.push_str(&format!("memory: {m}\n"));
    }
    if let Some(b) = f.view_bytes {
        s.push_str(&format!("view_bytes: {b}\n"));
    }
    if let Some(m) = f.tail_mode {
        s.push_str(&format!("tail_mode: {m}\n"));
    }
    if let Some(b) = f.tail_low_bytes {
        s.push_str(&format!("tail_low_bytes: {b}\n"));
    }
    if let Some(b) = f.tail_high_bytes {
        s.push_str(&format!("tail_high_bytes: {b}\n"));
    }
    if let Some(v) = f.tail_low_share {
        s.push_str(&format!("tail_low_share: {v}\n"));
    }
    if let Some(v) = f.tail_high_share {
        s.push_str(&format!("tail_high_share: {v}\n"));
    }
    if let Some(p) = f.profile {
        s.push_str(&format!("profile: {p}\n"));
    }
    if let Some(m) = f
        .memory_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        s.push_str(&format!("memory_model: {m}\n"));
    }
    if let Some(e) = f
        .memory_effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        s.push_str(&format!("memory_effort: {}\n", yaml_str(e)));
    }
    if f.streams > 1 {
        s.push_str(&format!("streams: {}\n", f.streams));
    }
    if f.suggestions {
        s.push_str("suggestions: true\n");
    }
    if !f.fallback.is_empty() {
        s.push_str("fallback:\n");
        for e in &f.fallback {
            match e.harness.as_deref() {
                Some(h) => s.push_str(&format!(
                    "  - harness: {}\n    model: {}\n",
                    yaml_str(h),
                    yaml_str(&e.model)
                )),
                None => s.push_str(&format!("  - model: {}\n", yaml_str(&e.model))),
            }
        }
    }
    if let Some(l) = f.limits.as_ref().filter(|l| !l.is_empty()) {
        s.push_str("limits:\n");
        if let Some(n) = l.max_live_children {
            s.push_str(&format!("  max_live_children: {n}\n"));
        }
        if let Some(n) = l.max_live_children_agent {
            s.push_str(&format!("  max_live_children_agent: {n}\n"));
        }
        if let Some(n) = l.max_spawns_per_hour {
            s.push_str(&format!("  max_spawns_per_hour: {n}\n"));
        }
        if let Some(n) = l.max_model_calls_per_hour {
            s.push_str(&format!("  max_model_calls_per_hour: {n}\n"));
        }
    }
    if let Some(p) = &f.profiles {
        let items: Vec<String> = p.iter().map(|x| yaml_str(x.trim())).collect();
        s.push_str(&format!("profiles: [{}]\n", items.join(", ")));
    }
    if !f.tools_extra.is_empty() {
        let items: Vec<String> = f
            .tools_extra
            .iter()
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .map(yaml_str)
            .collect();
        if !items.is_empty() {
            s.push_str(&format!("tools_extra: [{}]\n", items.join(", ")));
        }
    }
    if !f.never.is_empty() {
        let items: Vec<String> = f
            .never
            .iter()
            .map(|x| x.trim())
            .filter(|x| !x.is_empty())
            .map(yaml_str)
            .collect();
        if !items.is_empty() {
            s.push_str(&format!("never: [{}]\n", items.join(", ")));
        }
    }
    let envs = normalize_environments(f.environments.clone());
    if !envs.is_empty() {
        let rendered: Vec<String> = envs
            .iter()
            .map(|e| {
                if e.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    e.clone()
                } else {
                    yaml_str(e)
                }
            })
            .collect();
        s.push_str(&format!("environments: [{}]\n", rendered.join(", ")));
    }
    if !f.roles.is_empty() {
        let rendered: Vec<String> = f
            .roles
            .iter()
            .map(|r| {
                let r = r.trim();
                if is_valid_role_name(r) {
                    r.to_owned()
                } else {
                    yaml_str(r)
                }
            })
            .collect();
        s.push_str(&format!("roles: [{}]\n", rendered.join(", ")));
    }
    if f.subagents_exceed_parent {
        s.push_str("subagents_exceed_parent: true\n");
    }
    if !s.is_empty() {
        s.insert_str(0, "---\n");
        s.push_str("---\n\n");
    }
    s.push_str(f.body.trim());
    s.push('\n');
    s
}

/// Double-quoted YAML scalar (a JSON string is one), so a `:`, `#` or
/// leading `~` survive.
fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).expect("a str serialises to JSON")
}

/// Rewrite one `key:` line inside the front matter, byte-for-byte elsewhere
/// (67 §6.1 hot-reload; the schedule crate's `set_enabled` shape): replace
/// it when present, insert `key: value` after the opening `---` when absent,
/// remove it when `value` is `None`. Text without front matter gets one.
pub fn set_key(text: &str, key: &str, value: Option<&str>) -> String {
    let line = value.map(|v| format!("{key}: {v}\n"));
    if !text.starts_with("---\n") {
        return match line {
            Some(l) => format!("---\n{l}---\n{text}"),
            None => text.to_owned(),
        };
    }
    let prefix = format!("{key}:");
    let mut lines = text.split_inclusive('\n');
    let open = lines.next().unwrap_or_default();
    let mut out = String::with_capacity(text.len() + 32);
    out.push_str(open);
    let mut replaced = false;
    for l in &mut lines {
        if l.trim_end() == "---" {
            out.push_str(l);
            break;
        }
        if l.starts_with(&prefix) {
            if let Some(l) = &line {
                out.push_str(l);
            }
            replaced = true;
        } else {
            out.push_str(l);
        }
    }
    if !replaced && let Some(l) = &line {
        out.insert_str(open.len(), l);
    }
    out.extend(lines);
    out
}

/// Write `<dir>/<name>.md` atomically (dotfile temp in `dir`, then rename) so
/// the watcher never reads half of it. Creates `dir`. Returns the final path.
pub fn write_atomic(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{name}.md"));
    platform::files::write_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// The built-in default agent (67 §0 decision 1, §6.1): never a file. Charter
/// = `<data_dir>/prompt.md` (a one-line stand-in when it is empty or absent),
/// `reports_to: user`, `tools: destructive`, no `mcp` limit, no budget.
/// `model` is the live `roster.theuth_model` (148 E3; `None` = the default
/// for new sessions).
pub fn default_agent(data_dir: &Path, model: Option<String>) -> AgentFile {
    let prompt = std::fs::read_to_string(data_dir.join("prompt.md")).unwrap_or_default();
    let body = prompt.trim();
    let body = if body.is_empty() {
        "You are theuth, the default agent: you answer anything unaddressed and own delegation."
    } else {
        body
    };
    AgentFile {
        name: AgentName::theuth(),
        title: AgentName::DEFAULT.to_owned(),
        reports_to: "user".to_owned(),
        org: None,
        model,
        effort: None,
        tools: Some("destructive".to_owned()),
        mcp: None,
        budget: Budget::None,
        capabilities: None,
        paused: false,
        proposed_by: None,
        runs_in: RunsIn::Any,
        memory: None,
        isolated_memory: false,
        view_bytes: None,
        tail_mode: None,
        tail_low_bytes: None,
        tail_high_bytes: None,
        tail_low_share: None,
        tail_high_share: None,
        profile: None,
        memory_model: None,
        memory_effort: None,
        streams: 1,
        suggestions: true,
        fallback: Vec::new(),
        limits: None,
        profiles: None,
        tools_extra: Vec::new(),
        never: Vec::new(),
        environments: Vec::new(),
        roles: Vec::new(),
        body: body.to_owned(),
        subagents_exceed_parent: false,
    }
}

/// Merge `roster.theuth` config overrides onto a synthesised `theuth`
/// [`AgentFile`]. Invalid values in a hand-edited `config.yaml` are logged and
/// ignored so boot never breaks.
pub fn apply_theuth_overrides(f: &mut AgentFile, o: &crate::config::TheuthOverrides) {
    if let Some(t) = trimmed(o.tools.clone()) {
        if matches!(t.as_str(), "read_only" | "mutating" | "destructive") {
            f.tools = Some(t);
        } else {
            tracing::warn!(
                tools = %t,
                "roster.theuth.tools: expected read_only|mutating|destructive; ignoring"
            );
        }
    }
    if let Some(m) = &o.mcp {
        f.mcp = Some(
            m.iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        );
    }
    if let Some(b) = trimmed(o.budget.clone()) {
        match b.parse::<Budget>() {
            Ok(budget) => f.budget = budget,
            Err(e) => tracing::warn!("roster.theuth.{e}; ignoring"),
        }
    }
    if let Some(r) = trimmed(o.runs_in.clone()) {
        match r.parse::<RunsIn>() {
            Ok(runs_in) => f.runs_in = runs_in,
            Err(e) => tracing::warn!("roster.theuth.{e}; ignoring"),
        }
    }
    if let Some(m) = trimmed(o.memory.clone()) {
        let wire = if m == "fractal" {
            "endless"
        } else {
            m.as_str()
        };
        match wire.parse::<agent::MemoryMode>() {
            Ok(mode) => f.memory = Some(mode),
            Err(_) => tracing::warn!(
                memory = %m,
                "roster.theuth.memory: expected epochs|fractal|endless|log; ignoring"
            ),
        }
    }
    f.memory_model = trimmed(o.memory_model.clone());
    f.memory_effort = if f.memory_model.is_some() {
        trimmed(o.memory_effort.clone())
    } else {
        None
    };
    if let Some(s) = o.streams {
        if (1..=8).contains(&s) {
            f.streams = s;
        } else {
            tracing::warn!(
                streams = s,
                "roster.theuth.streams: expected 1..=8; ignoring"
            );
        }
    }
    if let Some(b) = o.view_bytes {
        if (16_000..=256_000).contains(&b) {
            f.view_bytes = Some(b);
        } else {
            tracing::warn!(
                view_bytes = b,
                "roster.theuth.view_bytes: expected 16000..=256000; ignoring"
            );
        }
    }
    if let Some(m) = trimmed(o.tail_mode.clone()) {
        match m.parse::<agent::TailMode>() {
            Ok(mode) => f.tail_mode = Some(mode),
            Err(_) => tracing::warn!(
                tail_mode = %m,
                "roster.theuth.tail_mode: expected fixed|scaled; ignoring"
            ),
        }
    }
    let low_b = o.tail_low_bytes.filter(|b| {
        let ok = (8_000..=256_000).contains(b);
        if !ok {
            tracing::warn!(
                tail_low_bytes = *b,
                "roster.theuth.tail_low_bytes: expected 8000..=256000; ignoring"
            );
        }
        ok
    });
    let high_b = o.tail_high_bytes.filter(|b| {
        let ok = (16_000..=512_000).contains(b);
        if !ok {
            tracing::warn!(
                tail_high_bytes = *b,
                "roster.theuth.tail_high_bytes: expected 16000..=512000; ignoring"
            );
        }
        ok
    });
    if let (Some(lo), Some(hi)) = (low_b, high_b)
        && hi <= lo
    {
        tracing::warn!(
            tail_low_bytes = lo,
            tail_high_bytes = hi,
            "roster.theuth.tail_high_bytes must be above tail_low_bytes; ignoring both"
        );
    } else {
        f.tail_low_bytes = low_b;
        f.tail_high_bytes = high_b;
    }
    let low_s = o.tail_low_share.filter(|v| {
        let ok = (0.02..=0.40).contains(v);
        if !ok {
            tracing::warn!(
                tail_low_share = *v,
                "roster.theuth.tail_low_share: expected 0.02..=0.40; ignoring"
            );
        }
        ok
    });
    let high_s = o.tail_high_share.filter(|v| {
        let ok = (0.05..=0.60).contains(v);
        if !ok {
            tracing::warn!(
                tail_high_share = *v,
                "roster.theuth.tail_high_share: expected 0.05..=0.60; ignoring"
            );
        }
        ok
    });
    if let (Some(lo), Some(hi)) = (low_s, high_s)
        && hi <= lo
    {
        tracing::warn!(
            tail_low_share = lo,
            tail_high_share = hi,
            "roster.theuth.tail_high_share must be above tail_low_share; ignoring both"
        );
    } else {
        f.tail_low_share = low_s;
        f.tail_high_share = high_s;
    }
    if let Some(p) = trimmed(o.profile.clone()) {
        match p.parse::<agent::Profile>() {
            Ok(profile) => f.profile = Some(profile),
            Err(_) => tracing::warn!(
                profile = %p,
                "roster.theuth.profile: expected auto|standard|small; ignoring"
            ),
        }
    }
    if let Some(s) = o.suggestions {
        f.suggestions = s;
    }
    if let Some(l) = &o.limits {
        match l.validate() {
            Ok(()) if !l.is_empty() => f.limits = Some(l.clone()),
            Ok(()) => f.limits = None,
            Err(e) => tracing::warn!("roster.theuth.{e}; ignoring"),
        }
    }
    if !o.environments.is_empty() {
        f.environments = normalize_environments(o.environments.clone());
    }
    if !o.roles.is_empty() {
        let mut out = Vec::with_capacity(o.roles.len());
        for entry in &o.roles {
            let name = entry.trim();
            if name == "user" {
                tracing::warn!("roster.theuth.roles: \"user\" is reserved; ignoring");
                continue;
            }
            if !is_valid_role_name(name) {
                tracing::warn!(
                    role = %name,
                    "roster.theuth.roles: expected [a-z][a-z0-9-]{{0,31}}; ignoring"
                );
                continue;
            }
            if !out.iter().any(|existing: &String| existing == name) {
                out.push(name.to_owned());
            }
        }
        f.roles = out;
    }
}

/// Validate the runtime fields of a `theuth` [`AgentFile`] (same rules as
/// [`parse`]) and convert them into [`crate::config::TheuthOverrides`].
pub fn validate_theuth_runtime(f: &AgentFile) -> Result<crate::config::TheuthOverrides, String> {
    let tools = trimmed(f.tools.clone());
    if let Some(t) = &tools
        && !matches!(t.as_str(), "read_only" | "mutating" | "destructive")
    {
        return Err(format!(
            "tools: expected read_only|mutating|destructive, got {t:?}"
        ));
    }
    let tools = tools.filter(|t| t != "destructive");
    let mcp = f.mcp.as_ref().map(|l| {
        l.iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect()
    });
    let budget = match &f.budget {
        Budget::None => None,
        Budget::Monthly { amount, currency } => {
            let cur = currency.trim();
            if !(amount.is_finite()
                && *amount >= 0.0
                && !cur.is_empty()
                && cur.chars().all(|c| c.is_ascii_alphabetic()))
            {
                return Err(format!(
                    "budget: expected `none` or `<amount> <CUR>/month`, got `{}`",
                    f.budget
                ));
            }
            Some(format!("{amount} {}/month", cur.to_ascii_uppercase()))
        }
    };
    let runs_in = (!f.runs_in.is_any()).then(|| f.runs_in.to_string());
    if let Some(b) = f.view_bytes
        && !(16_000..=256_000).contains(&b)
    {
        return Err(format!("view_bytes: expected 16000..=256000, got {b}"));
    }
    if let Some(lo) = f.tail_low_bytes
        && !(8_000..=256_000).contains(&lo)
    {
        return Err(format!("tail_low_bytes: expected 8000..=256000, got {lo}"));
    }
    if let Some(hi) = f.tail_high_bytes
        && !(16_000..=512_000).contains(&hi)
    {
        return Err(format!(
            "tail_high_bytes: expected 16000..=512000, got {hi}"
        ));
    }
    if let (Some(lo), Some(hi)) = (f.tail_low_bytes, f.tail_high_bytes)
        && hi <= lo
    {
        return Err(format!(
            "tail_high_bytes: {hi} must be above tail_low_bytes {lo}"
        ));
    }
    if let Some(lo) = f.tail_low_share
        && !(0.02..=0.40).contains(&lo)
    {
        return Err(format!("tail_low_share: expected 0.02..=0.4, got {lo}"));
    }
    if let Some(hi) = f.tail_high_share
        && !(0.05..=0.60).contains(&hi)
    {
        return Err(format!("tail_high_share: expected 0.05..=0.6, got {hi}"));
    }
    if let (Some(lo), Some(hi)) = (f.tail_low_share, f.tail_high_share)
        && hi <= lo
    {
        return Err(format!(
            "tail_high_share: {hi} must be above tail_low_share {lo}"
        ));
    }
    if !(1..=8).contains(&f.streams) {
        return Err(format!("streams: expected 1..=8, got {}", f.streams));
    }
    let memory_model = trimmed(f.memory_model.clone());
    let memory_effort = if memory_model.is_some() {
        trimmed(f.memory_effort.clone())
    } else {
        None
    };
    let limits = match f.limits.as_ref().filter(|l| !l.is_empty()) {
        Some(l) => {
            l.validate()?;
            Some(l.clone())
        }
        None => None,
    };
    Ok(crate::config::TheuthOverrides {
        tools,
        mcp,
        budget,
        runs_in,
        memory: f.memory.map(|m| m.to_string()),
        memory_model,
        memory_effort,
        streams: (f.streams > 1).then_some(f.streams),
        view_bytes: f.view_bytes,
        tail_mode: f.tail_mode.map(|m| m.to_string()),
        tail_low_bytes: f.tail_low_bytes,
        tail_high_bytes: f.tail_high_bytes,
        tail_low_share: f.tail_low_share,
        tail_high_share: f.tail_high_share,
        profile: f.profile.map(|p| p.to_string()),
        suggestions: (!f.suggestions).then_some(false),
        limits,
        environments: normalize_environments(f.environments.clone()),
        roles: validate_roles(f.roles.clone())?,
    })
}

/// Every `*.md` in `dir` (non-recursive; names starting with `.` ignored),
/// sorted by name: `(stem, parse result)`. Missing dir → empty; an unreadable
/// file → `Err` with the io error.
pub fn load_dir(dir: &Path) -> Vec<(String, Result<AgentFile, String>)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, Result<AgentFile, String>)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let stem = path.file_stem()?.to_str()?.to_owned();
            if path.extension()? != "md" || stem.starts_with('.') {
                return None;
            }
            let r = std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| parse(&stem, &text));
            Some((stem, r))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_file_is_body_plus_defaults() {
        let f = parse("ops", "You are Ops.\n").unwrap();
        assert_eq!(f.name.as_str(), "ops");
        assert_eq!(f.title, "ops");
        assert_eq!(f.reports_to, "theuth");
        assert_eq!(f.model, None);
        assert_eq!(f.tools, None);
        assert_eq!(f.mcp, None);
        assert_eq!(f.budget, Budget::None);
        assert!(!f.paused);
        assert!(!f.isolated_memory);
        assert_eq!(f.proposed_by, None);
        assert_eq!(f.body, "You are Ops.");
    }

    #[test]
    fn full_file() {
        let text = concat!(
            "---\n",
            "title: Ops\n",
            "reports_to: theuth\n",
            "model: anthropic/claude-opus-5-5\n",
            "effort: high\n",
            "tools: mutating\n",
            "mcp: [grafana, argocd_prod, slack]\n",
            "budget: 40 USD/month\n",
            "capabilities: >\n",
            "  Production health, incidents, Grafana and ArgoCD. Not code review.\n",
            "paused: false\n",
            "proposed_by: agent:cto\n",
            "---\n",
            "You are Ops. Your charter is production.\n",
        );
        let f = parse("ops", text).unwrap();
        assert_eq!(f.title, "Ops");
        assert_eq!(f.reports_to, "theuth");
        assert_eq!(f.model.as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(f.effort.as_deref(), Some("high"));
        assert_eq!(f.tools.as_deref(), Some("mutating"));
        assert_eq!(
            f.mcp,
            Some(vec!["grafana".into(), "argocd_prod".into(), "slack".into()])
        );
        assert_eq!(
            f.budget,
            Budget::Monthly {
                amount: 40.0,
                currency: "USD".into()
            }
        );
        assert_eq!(
            f.capabilities.as_deref(),
            Some("Production health, incidents, Grafana and ArgoCD. Not code review.")
        );
        assert!(!f.paused);
        assert!(!f.isolated_memory);
        assert_eq!(f.proposed_by.as_deref(), Some("agent:cto"));
        assert_eq!(f.runs_in, RunsIn::Any);
        assert_eq!(f.body, "You are Ops. Your charter is production.");
    }

    #[test]
    fn invalid_name_is_refused() {
        assert!(parse("Ops", "charter").is_err());
        assert!(parse("", "charter").is_err());
        assert!(parse("a_b", "charter").is_err());
        assert!(parse(&"a".repeat(33), "charter").is_err());
        assert!(parse("theuth", "charter").is_err());
        assert!(parse("ops", "---\ncomputer: build-A\n---\ncharter").is_err());
        assert!(
            parse("ops", "---\ntitle: Ops\n---\n").is_err(),
            "empty charter"
        );
    }

    #[test]
    fn mcp_is_three_valued() {
        assert_eq!(parse("ops", "---\nmcp: ~\n---\ncharter").unwrap().mcp, None);
        assert_eq!(parse("ops", "charter").unwrap().mcp, None);
        assert_eq!(
            parse("ops", "---\nmcp: []\n---\ncharter").unwrap().mcp,
            Some(vec![])
        );
        assert_eq!(
            parse("ops", "---\nmcp: [grafana]\n---\ncharter")
                .unwrap()
                .mcp,
            Some(vec!["grafana".to_owned()])
        );
        let mut f = parse("ops", "charter").unwrap();
        assert!(!render(&f).contains("mcp"));
        f.mcp = Some(vec![]);
        assert!(render(&f).contains("mcp: []\n"));
        assert_eq!(parse("ops", &render(&f)).unwrap(), f);
    }

    #[test]
    fn runs_in_forms() {
        assert_eq!(parse("ops", "Ops.").unwrap().runs_in, RunsIn::Any);
        assert_eq!(
            parse("ops", "---\nruns_in: any\n---\nOps.")
                .unwrap()
                .runs_in,
            RunsIn::Any
        );
        let own = parse("ops", "---\nruns_in: vm\n---\nOps.").unwrap();
        assert_eq!(own.runs_in, RunsIn::OwnVm);
        assert_eq!(render(&own), "---\nruns_in: vm\n---\n\nOps.\n");
        let named = parse("ops", "---\nruns_in: vm:lab\n---\nOps.").unwrap();
        assert_eq!(named.runs_in, RunsIn::Vm("lab".into()));
        assert_eq!(parse("ops", &render(&named)).unwrap(), named);
        let e = parse("ops", "---\nruns_in: docker\n---\nOps.").unwrap_err();
        assert!(e.starts_with("runs_in: "), "{e}");
        assert!(parse("ops", "---\nruns_in: 'vm:'\n---\nOps.").is_err());
    }

    #[test]
    fn memory_forms() {
        // 137 §10: absent → default (the config decides), both modes, bad value → Err.
        assert_eq!(parse("ops", "Ops.").unwrap().memory, None);
        let on = parse("ops", "---\nmemory: endless\n---\nOps.").unwrap();
        assert_eq!(on.memory, Some(agent::MemoryMode::Endless));
        assert_eq!(render(&on), "---\nmemory: endless\n---\n\nOps.\n");
        // The product name is an alias; the file is still written as `endless`.
        let alias = parse("ops", "---\nmemory: fractal\n---\nOps.").unwrap();
        assert_eq!(alias.memory, Some(agent::MemoryMode::Endless));
        assert_eq!(render(&alias), "---\nmemory: endless\n---\n\nOps.\n");
        let off = parse("ops", "---\nmemory: epochs\nview_bytes: 32000\n---\nOps.").unwrap();
        assert_eq!(
            (off.memory, off.view_bytes),
            (Some(agent::MemoryMode::Epochs), Some(32_000))
        );
        assert_eq!(parse("ops", &render(&off)).unwrap(), off);
        // 235 §8: `memory: log` parses and round-trips through `render`.
        let log = parse("ops", "---\nmemory: log\n---\nOps.").unwrap();
        assert_eq!(log.memory, Some(agent::MemoryMode::Log));
        assert_eq!(render(&log), "---\nmemory: log\n---\n\nOps.\n");
        assert_eq!(parse("ops", &render(&log)).unwrap(), log);
        let e = parse("ops", "---\nmemory: forever\n---\nOps.").unwrap_err();
        assert!(
            e.starts_with("memory: ") && e.contains("epochs|fractal|endless|log"),
            "{e}"
        );
        let e = parse("ops", "---\nview_bytes: 1000\n---\nOps.").unwrap_err();
        assert!(e.starts_with("view_bytes: "), "{e}");
    }

    #[test]
    fn tail_keys() {
        // 201 §4.2 / §7.1: absent → inherit; every key parsed and round-tripped.
        let none = parse("ops", "Ops.").unwrap();
        assert_eq!((none.tail_mode, none.profile), (None, None));
        let f = parse(
            "ops",
            "---\ntail_mode: scaled\ntail_low_bytes: 20000\ntail_high_bytes: 80000\n\
             tail_low_share: 0.05\ntail_high_share: 0.3\nprofile: small\n---\nOps.",
        )
        .unwrap();
        assert_eq!(f.tail_mode, Some(agent::TailMode::Scaled));
        assert_eq!(
            (f.tail_low_bytes, f.tail_high_bytes),
            (Some(20_000), Some(80_000))
        );
        assert_eq!(
            (f.tail_low_share, f.tail_high_share),
            (Some(0.05), Some(0.3))
        );
        assert_eq!(f.profile, Some(agent::Profile::Small));
        assert_eq!(parse("ops", &render(&f)).unwrap(), f);
        // Refusals: an unknown value, a range, and a pair whose high is not above its low.
        for (text, key) in [
            ("tail_mode: wide", "tail_mode: "),
            ("profile: tiny", "profile: "),
            ("tail_low_bytes: 1000", "tail_low_bytes: "),
            ("tail_high_share: 0.9", "tail_high_share: "),
            // R3-12: a byte mark that is not a whole number.
            (
                "tail_low_bytes: 24000.5",
                "tail_low_bytes: expected a whole number",
            ),
            (
                "tail_low_bytes: 64000\ntail_high_bytes: 64000",
                "tail_high_bytes: ",
            ),
            (
                "tail_low_share: 0.3\ntail_high_share: 0.2",
                "tail_high_share: ",
            ),
        ] {
            let e = parse("ops", &format!("---\n{text}\n---\nOps.")).unwrap_err();
            assert!(e.starts_with(key), "{text}: {e}");
        }
        let e = parse(
            "ops",
            "---\ntail_low_bytes: 64000\ntail_high_bytes: 32000\n---\nOps.",
        )
        .unwrap_err();
        assert!(e.contains("32000") && e.contains("64000"), "{e}");
    }

    #[test]
    fn render_parse_round_trip() {
        let f = AgentFile {
            name: AgentName::new("ops").unwrap(),
            title: "Ops: prod".into(),
            reports_to: "cto".into(),
            org: Some("4aDay: core".into()),
            model: Some("anthropic/claude-opus-5-5".into()),
            effort: Some("high".into()),
            tools: Some("mutating".into()),
            mcp: Some(vec![
                "grafana".into(),
                "argocd_prod.list_applications".into(),
            ]),
            budget: Budget::Monthly {
                amount: 40.0,
                currency: "USD".into(),
            },
            capabilities: Some("Production health. Not \"code\" review.".into()),
            paused: true,
            proposed_by: Some("agent:cto".into()),
            runs_in: RunsIn::Vm("lab".into()),
            memory: Some(agent::MemoryMode::Endless),
            isolated_memory: true,
            view_bytes: Some(96_000),
            tail_mode: Some(agent::TailMode::Fixed),
            tail_low_bytes: Some(16_000),
            tail_high_bytes: Some(48_000),
            tail_low_share: Some(0.1),
            tail_high_share: Some(0.25),
            profile: Some(agent::Profile::Standard),
            memory_model: Some("anthropic/claude-haiku-5-5".into()),
            memory_effort: Some("8000".into()),
            streams: 3,
            suggestions: true,
            fallback: Vec::new(),
            limits: Some(AgentLimits {
                max_live_children: Some(4),
                max_live_children_agent: Some(10),
                max_spawns_per_hour: Some(8),
                max_model_calls_per_hour: Some(90),
            }),
            profiles: Some(vec!["coding".into(), "ops".into()]),
            tools_extra: vec!["shell".into(), "read_file".into()],
            never: vec!["browser".into(), "mcp:prod".into()],
            environments: vec!["acme-dev".into(), "acme-prod".into()],
            roles: vec!["builder".into(), "reviewer".into()],
            body: "You are Ops.\n\nYour charter is production.".into(),
            subagents_exceed_parent: true,
        };
        assert_eq!(parse("ops", &render(&f)).unwrap(), f);
        assert!(render(&f).contains("org: \"4aDay: core\"\n"));
        assert!(render(&f).contains("subagents_exceed_parent: true\n"));
        let minimal = parse("qa", "Test things.").unwrap();
        assert_eq!(render(&minimal), "Test things.\n");
        assert_eq!(parse("qa", &render(&minimal)).unwrap(), minimal);
        // 194: a file older than `memory_effort:` loads with none; a written
        // budget stays a string.
        let old = parse("qa", "---\nmemory_model: p/m\n---\nTest things.").unwrap();
        assert_eq!(
            (old.memory_model.as_deref(), old.memory_effort),
            (Some("p/m"), None)
        );
        assert!(render(&f).contains("memory_effort: \"8000\"\n"));
        assert!(render(&f).contains("profiles: [\"coding\", \"ops\"]\n"));
        assert!(render(&f).contains("tools_extra: [\"shell\", \"read_file\"]\n"));
        assert!(render(&f).contains("never: [\"browser\", \"mcp:prod\"]\n"));
        assert!(render(&f).contains("roles: [builder, reviewer]\n"));

        // Explicit `profiles: []` (base-only) stays distinct from omitted `profiles` (`None`).
        let base_only = parse("qa", "---\nprofiles: []\n---\nTest things.").unwrap();
        assert_eq!(base_only.profiles, Some(vec![]));
        assert_eq!(
            parse("qa", &render(&base_only)).unwrap().profiles,
            Some(vec![])
        );
        assert_eq!(minimal.profiles, None);
    }

    #[test]
    fn agent_file_json_round_trip() {
        // Every field set to a non-default value (and every Option set to Some)
        // so custom Deserialize via `AgentFileDe` cannot silently drop a field.
        let hired = AgentFile {
            name: AgentName::new("ops").unwrap(),
            title: "Ops: prod".into(),
            reports_to: "cto".into(),
            org: Some("GSC".into()),
            model: Some("anthropic/claude-opus-5-5".into()),
            effort: Some("high".into()),
            tools: Some("mutating".into()),
            mcp: Some(vec![
                "grafana".into(),
                "argocd_prod.list_applications".into(),
            ]),
            budget: Budget::Monthly {
                amount: 40.0,
                currency: "USD".into(),
            },
            capabilities: Some("Production health. Not \"code\" review.".into()),
            paused: true,
            proposed_by: Some("agent:cto".into()),
            runs_in: RunsIn::Vm("lab".into()),
            memory: Some(agent::MemoryMode::Endless),
            isolated_memory: true,
            view_bytes: Some(96_000),
            tail_mode: Some(agent::TailMode::Fixed),
            tail_low_bytes: Some(16_000),
            tail_high_bytes: Some(48_000),
            tail_low_share: Some(0.1),
            tail_high_share: Some(0.25),
            profile: Some(agent::Profile::Standard),
            memory_model: Some("anthropic/claude-haiku-5-5".into()),
            memory_effort: Some("8000".into()),
            streams: 3,
            suggestions: true,
            fallback: Vec::new(),
            limits: Some(AgentLimits {
                max_live_children: Some(4),
                max_live_children_agent: Some(10),
                max_spawns_per_hour: Some(8),
                max_model_calls_per_hour: Some(90),
            }),
            profiles: Some(vec!["coding".into(), "ops".into()]),
            tools_extra: vec!["shell".into(), "read_file".into()],
            never: vec!["browser".into(), "mcp:prod".into()],
            environments: vec!["acme-dev".into(), "acme-prod".into()],
            roles: vec!["builder".into(), "reviewer".into()],
            body: "You are Ops.\n\nYour charter is production.".into(),
            subagents_exceed_parent: false,
        };
        let hired_json = serde_json::to_string(&hired).unwrap();
        let hired_back: AgentFile = serde_json::from_str(&hired_json).unwrap();
        assert_eq!(hired_back, hired);

        // Built-in `theuth` defaults to `suggestions: true`, so `suggestions: false`
        // is its non-default value; verify every other field survives too.
        let theuth = AgentFile {
            name: AgentName::theuth(),
            title: "Theuth: custom".into(),
            reports_to: "owner".into(),
            org: None,
            suggestions: false,
            fallback: Vec::new(),
            ..hired
        };
        let theuth_json = serde_json::to_string(&theuth).unwrap();
        let theuth_back: AgentFile = serde_json::from_str(&theuth_json).unwrap();
        assert_eq!(theuth_back, theuth);
    }

    #[test]
    fn set_key_rewrites_one_line() {
        let text = "---\ntitle: Ops\npaused: false\n---\ncharter\n";
        assert_eq!(
            set_key(text, "paused", Some("true")),
            "---\ntitle: Ops\npaused: true\n---\ncharter\n"
        );
        assert_eq!(
            set_key("---\ntitle: Ops\n---\ncharter\n", "paused", Some("true")),
            "---\npaused: true\ntitle: Ops\n---\ncharter\n"
        );
        assert_eq!(
            set_key("charter\n", "paused", Some("true")),
            "---\npaused: true\n---\ncharter\n"
        );
        assert_eq!(
            set_key(text, "paused", None),
            "---\ntitle: Ops\n---\ncharter\n"
        );
        assert!(
            parse("ops", &set_key(text, "paused", Some("true")))
                .unwrap()
                .paused
        );
    }

    #[test]
    fn default_agent_is_theuth() {
        let dir = std::env::temp_dir().join(format!("roster-default-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t = default_agent(&dir, None);
        assert!(t.name.is_default());
        assert_eq!(t.reports_to, "user");
        assert_eq!(t.tools.as_deref(), Some("destructive"));
        assert_eq!(t.mcp, None);
        assert_eq!(t.model, None, "unset = the default for new sessions");
        assert!(!t.body.is_empty());
        std::fs::write(dir.join("prompt.md"), "Standing instructions.\n").unwrap();
        let t = default_agent(&dir, Some("testvis/eyes".to_owned()));
        assert_eq!(t.body, "Standing instructions.");
        assert_eq!(
            t.model.as_deref(),
            Some("testvis/eyes"),
            "148 E3: the live roster.theuth_model"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streams_frontmatter_parse_validate_and_render() {
        // Default is 1 and omitted on render.
        let def = parse("ops", "Ops.").unwrap();
        assert_eq!(def.streams, 1);
        assert!(!render(&def).contains("streams:"));

        // Explicit 1..=8 are accepted; 1 is omitted on render, >1 round-trips.
        for n in 1..=8u8 {
            let f = parse("ops", &format!("---\nstreams: {n}\n---\nOps.")).unwrap();
            assert_eq!(f.streams, n);
            let rendered = render(&f);
            if n == 1 {
                assert!(!rendered.contains("streams:"), "{rendered}");
            } else {
                assert!(rendered.contains(&format!("streams: {n}\n")), "{rendered}");
            }
            assert_eq!(parse("ops", &rendered).unwrap(), f);
        }

        let three = parse("ops", "---\nstreams: 3\n---\nOps.").unwrap();
        assert_eq!(render(&three), "---\nstreams: 3\n---\n\nOps.\n");
        assert_eq!(parse("ops", &render(&three)).unwrap(), three);

        // Out-of-range and fractional values are rejected.
        for bad in ["0", "9", "-1", "1.5"] {
            let e = parse("ops", &format!("---\nstreams: {bad}\n---\nOps.")).unwrap_err();
            assert!(
                e.starts_with("streams: expected 1..=8, got "),
                "{bad} -> {e}"
            );
        }
    }

    #[test]
    fn fallback_frontmatter_round_trips_and_defaults_empty() {
        let none = parse("ops", "---\ntitle: Ops\n---\nOps.").unwrap();
        assert!(none.fallback.is_empty());
        assert!(!render(&none).contains("fallback"));
        let f = parse(
            "ops",
            "---\nfallback:\n  - harness: agy\n    model: claude-sonnet-5-5\n  - model: anthropic/claude-sonnet-5-5\n---\nOps.",
        )
        .unwrap();
        assert_eq!(
            f.fallback,
            vec![
                agent::FallbackModel {
                    harness: Some("agy".into()),
                    model: "claude-sonnet-5-5".into()
                },
                agent::FallbackModel {
                    harness: None,
                    model: "anthropic/claude-sonnet-5-5".into()
                },
            ]
        );
        let again = parse("ops", &render(&f)).unwrap();
        assert_eq!(again.fallback, f.fallback);
    }

    /// 01a25fc9-e3ef #3: a malformed `fallback:` entry (unknown key, missing
    /// `model`, or non-mapping scalar) is skipped with a warning rather than
    /// failing the whole agent file.
    #[test]
    fn malformed_fallback_entries_are_skipped_without_failing_agent_file() {
        let f = parse(
            "ops",
            r#"---
fallback:
  - harness: agy
    model: claude-sonnet-5-5
  - model: bad-extra
    effort: high
  - harness: omp
  - just-a-string
  - model: anthropic/claude-sonnet-5-5
---
Ops."#,
        )
        .expect("malformed fallback entry must be skipped so the agent file still loads");
        assert_eq!(
            f.fallback,
            vec![
                agent::FallbackModel {
                    harness: Some("agy".into()),
                    model: "claude-sonnet-5-5".into(),
                },
                agent::FallbackModel {
                    harness: None,
                    model: "anthropic/claude-sonnet-5-5".into(),
                },
            ]
        );
    }

    #[test]
    fn suggestions_frontmatter_and_defaults() {
        // Hired agent: absent or false defaults to false and is omitted on render.
        let def = parse("ops", "Ops.").unwrap();
        assert!(!def.suggestions);
        assert!(!render(&def).contains("suggestions:"));

        let off = parse("ops", "---\nsuggestions: false\n---\nOps.").unwrap();
        assert!(!off.suggestions);
        assert_eq!(render(&off), "Ops.\n");

        // Hired agent with suggestions: true renders and round-trips.
        let on = parse("ops", "---\nsuggestions: true\n---\nOps.").unwrap();
        assert!(on.suggestions);
        assert_eq!(render(&on), "---\nsuggestions: true\n---\n\nOps.\n");
        assert_eq!(parse("ops", &render(&on)).unwrap(), on);

        // Built-in root `theuth` defaults to suggestions: true; config override can turn it off.
        let dir = std::env::temp_dir().join(format!("roster-suggest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut root = default_agent(&dir, None);
        assert!(root.suggestions);
        apply_theuth_overrides(
            &mut root,
            &crate::config::TheuthOverrides {
                suggestions: Some(false),
                ..Default::default()
            },
        );
        assert!(!root.suggestions);
        let ov = validate_theuth_runtime(&root).unwrap();
        assert_eq!(ov.suggestions, Some(false));
        root.suggestions = true;
        assert_eq!(validate_theuth_runtime(&root).unwrap().suggestions, None);
        let _ = std::fs::remove_dir_all(&dir);

        // Deserializing JSON without `suggestions` leaves hired agents off and `theuth` on.
        let mut hired_json = serde_json::to_value(&def).unwrap();
        hired_json.as_object_mut().unwrap().remove("suggestions");
        let hired_de: AgentFile = serde_json::from_value(hired_json).unwrap();
        assert!(!hired_de.suggestions);

        let mut root_json = serde_json::to_value(&root).unwrap();
        root_json.as_object_mut().unwrap().remove("suggestions");
        let root_de: AgentFile = serde_json::from_value(root_json).unwrap();
        assert!(root_de.suggestions);
    }

    #[test]
    fn render_skips_empty_optional_string_fields() {
        let mut f = parse("ops", "Ops.").unwrap();
        f.org = Some("   ".into());
        f.model = Some(String::new());
        f.effort = Some("   ".into());
        f.tools = Some(String::new());
        f.capabilities = Some(" \t ".into());
        f.proposed_by = Some(String::new());
        f.memory_model = Some(String::new());
        f.memory_effort = Some(" ".into());
        let rendered = render(&f);
        assert_eq!(rendered, "Ops.\n");
        for key in [
            "org:",
            "model:",
            "effort:",
            "tools:",
            "capabilities:",
            "proposed_by:",
            "memory_model:",
            "memory_effort:",
        ] {
            assert!(!rendered.contains(key), "unexpected {key} in:\n{rendered}");
        }
    }

    #[test]
    fn roles_frontmatter_parse_validate_render_set_key_and_theuth_overrides() {
        // Default is empty and omitted on render.
        let empty = parse("ops", "Ops.").unwrap();
        assert!(empty.roles.is_empty());
        assert!(!render(&empty).contains("roles:"));

        // Valid roles parse, deduplicate preserving order, render cleanly, and round-trip.
        let f = parse(
            "ops",
            "---\nroles: [builder, reviewer, builder, code-review2]\n---\nOps.",
        )
        .unwrap();
        assert_eq!(f.roles, vec!["builder", "reviewer", "code-review2"]);
        let rendered = render(&f);
        assert_eq!(
            rendered,
            "---\nroles: [builder, reviewer, code-review2]\n---\n\nOps.\n"
        );
        assert_eq!(parse("ops", &rendered).unwrap(), f);

        // `roles:` survives `set_key` rewrites of other keys and of `roles` itself.
        let paused = set_key(&rendered, "paused", Some("true"));
        let parsed_paused = parse("ops", &paused).unwrap();
        assert!(parsed_paused.paused);
        assert_eq!(parsed_paused.roles, f.roles);

        let updated = set_key(&rendered, "roles", Some("[merger]"));
        assert_eq!(parse("ops", &updated).unwrap().roles, vec!["merger"]);

        // Invalid role names and reserved `user` are rejected.
        for bad in [
            "\"\"",
            "Builder",
            "1builder",
            "-builder",
            "code_review",
            "\"has space\"",
            &"a".repeat(33),
        ] {
            let err = parse("ops", &format!("---\nroles: [{bad}]\n---\nOps.")).unwrap_err();
            assert!(
                err.contains("expected [a-z][a-z0-9-]{0,31}"),
                "{bad} -> {err}"
            );
        }
        let user_err = parse("ops", "---\nroles: [user]\n---\nOps.").unwrap_err();
        assert!(user_err.contains("reserved"), "{user_err}");

        // `roster.theuth.roles` applies valid roles, ignores invalid ones on boot,
        // and rejects invalid ones in `validate_theuth_runtime`.
        let dir = std::env::temp_dir().join(format!("roster-roles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut root = default_agent(&dir, None);
        assert!(root.roles.is_empty());
        apply_theuth_overrides(
            &mut root,
            &crate::config::TheuthOverrides {
                roles: vec![
                    "reviewer".into(),
                    "BadRole".into(),
                    "user".into(),
                    "merger".into(),
                    "reviewer".into(),
                ],
                ..Default::default()
            },
        );
        assert_eq!(root.roles, vec!["reviewer", "merger"]);
        let ov = validate_theuth_runtime(&root).unwrap();
        assert_eq!(ov.roles, vec!["reviewer", "merger"]);

        root.roles = vec!["Invalid!".into()];
        assert!(validate_theuth_runtime(&root).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn org_frontmatter_parse_validate_and_render() {
        // Minimal file without `org:` parses as `None` and omits `org:` on render.
        let minimal = parse("ops", "Ops.").unwrap();
        assert_eq!(minimal.org, None);
        assert!(!render(&minimal).contains("org:"));

        // Unquoted `org: gsc` parses cleanly, renders quoted, and round-trips.
        let unquoted = parse("ops", "---\norg: gsc\n---\nOps.").unwrap();
        assert_eq!(unquoted.org.as_deref(), Some("gsc"));
        let rendered = render(&unquoted);
        assert_eq!(rendered, "---\norg: \"gsc\"\n---\n\nOps.\n");
        assert_eq!(parse("ops", &rendered).unwrap(), unquoted);

        // Quoted `org:` with colon and surrounding whitespace trims and round-trips.
        let quoted = parse("ops", "---\norg: \"  4aDay: core  \"\n---\nOps.").unwrap();
        assert_eq!(quoted.org.as_deref(), Some("4aDay: core"));
        let rendered = render(&quoted);
        assert_eq!(rendered, "---\norg: \"4aDay: core\"\n---\n\nOps.\n");
        assert_eq!(parse("ops", &rendered).unwrap(), quoted);

        // Blank `org: ""` and whitespace-only `org: "   "` normalize to `None` and omit on render.
        for blank in ["org: \"\"", "org: \"   \""] {
            let f = parse("ops", &format!("---\n{blank}\n---\nOps.")).unwrap();
            assert_eq!(f.org, None, "{blank}");
            assert!(!render(&f).contains("org:"), "{blank}");
        }

        // Control characters are rejected.
        for bad in ["org: \"bad\\norg\"", "org: \"bad\\torg\""] {
            let err = parse("ops", &format!("---\n{bad}\n---\nOps.")).unwrap_err();
            assert_eq!(err, crate::org::ERR_ORG_CONTROL_CHARS, "{bad}");
        }

        // More than 64 Unicode scalar values is rejected.
        let too_long = "a".repeat(crate::org::ORG_MAX_CHARS + 1);
        let err = parse("ops", &format!("---\norg: \"{too_long}\"\n---\nOps.")).unwrap_err();
        assert_eq!(err, crate::org::ERR_ORG_TOO_LONG);

        // Truly unknown front-matter fields are still rejected.
        assert!(parse("ops", "---\norganisation: gsc\n---\nOps.").is_err());
    }
}
