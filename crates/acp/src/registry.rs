//! The public ACP agent registry (design doc 06 §1, §3.1): fetched into
//! `<data_dir>/acp/registry.json`, refetched when older than a day, and turned
//! into [`Entry`]s. `binary` distributions download into `<data_dir>/acp/bin/<id>/`
//! and shell out to `tar` / `unzip` (06 §8.14).
//!
//! For Antigravity (`antigravity-acp`), [`install`] prefers Google's built-in
//! `agy acp` CLI server whenever the registry offers it or `agy` ≥ 1.5.5 is
//! already installed on `PATH`, while keeping the legacy `agy_acp_server.par`
//! binary path working. [`suggest_migration`] reports legacy entries that can
//! move to `agy acp` without rewriting `agents.yaml`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::{DIR, Entry, EntryInfo, Reports};
use crate::antigravity::{self, Probe, Variant};

/// Where the registry lives.
pub const URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Cache file name inside [`DIR`].
const CACHE_FILE: &str = "registry.json";
/// Cache lifetime.
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// One registry agent.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RegistryAgent {
    /// Registry id (`codex-acp`); also the `bin/<id>` directory for binary installs.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version string.
    #[serde(default)]
    pub version: String,
    /// One-line description.
    #[serde(default)]
    pub description: String,
    /// `{binary: {<platform>: {archive, sha256, cmd, args, env}}, npx: {package, args}, uvx: {package, args}}`.
    pub distribution: Value,
}

/// Top-level registry file.
#[derive(Deserialize)]
struct Registry {
    agents: Vec<RegistryAgent>,
}

/// `npx` / `uvx` distribution.
#[derive(Deserialize)]
struct Package {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// One platform of a `binary` distribution.
#[derive(Deserialize)]
struct Binary {
    archive: String,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct Distribution {
    npx: Option<Package>,
    uvx: Option<Package>,
    #[serde(default)]
    binary: BTreeMap<String, Binary>,
}

/// Suggested upgrade from a legacy `agy_acp_server.par` entry to built-in
/// `agy acp` when Antigravity CLI ≥ 1.5.5 is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationSuggestion {
    /// `agents.yaml` key of the legacy entry (e.g. `"antigravity-acp"`).
    pub entry_name: String,
    /// Absolute path to the installed `agy` CLI executable.
    pub agy_path: PathBuf,
    /// Version reported by `agy --version` (e.g. `"1.5.20"`).
    pub agy_version: String,
    /// Human-readable upgrade hint surfaced in `list_acp` [`EntryInfo::description`].
    pub message: String,
}

fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR).join(CACHE_FILE)
}

fn parse(text: &str) -> anyhow::Result<Vec<RegistryAgent>> {
    Ok(serde_json::from_str::<Registry>(text)?.agents)
}

/// The registry: the cache when younger than a day, else a fresh fetch (cached
/// on success); offline falls back to any cache, or Err when there is none.
pub async fn fetch(data_dir: &Path) -> anyhow::Result<Vec<RegistryAgent>> {
    let path = cache_path(data_dir);
    let cached = std::fs::read_to_string(&path).ok();
    let fresh = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < MAX_AGE);
    if fresh
        && let Some(text) = &cached
        && let Ok(agents) = parse(text)
    {
        return Ok(agents);
    }
    let fetched = async {
        let text = reqwest::get(URL).await?.error_for_status()?.text().await?;
        let agents = parse(&text)?;
        anyhow::Ok((text, agents))
    }
    .await;
    match fetched {
        Ok((text, agents)) => {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = platform::files::write_atomic(&path, text.as_bytes()) {
                tracing::warn!("acp registry cache: {e}");
            }
            Ok(agents)
        }
        Err(e) => match cached.as_deref().map(parse) {
            Some(Ok(agents)) => {
                tracing::warn!("acp registry fetch failed, using cache: {e:#}");
                Ok(agents)
            }
            _ => Err(e).context("fetch ACP registry"),
        },
    }
}

/// `darwin-aarch64` | `darwin-x86_64` | `linux-aarch64` | `linux-x86_64`.
fn platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

fn description(agent: &RegistryAgent) -> Option<String> {
    let d = agent.description.trim();
    (!d.is_empty()).then(|| d.to_owned())
}

/// The entry for a `npx` / `uvx` distribution (06 §3.1); `Ok(None)` when the
/// distribution has neither (binary only).
pub fn entry_from_distribution(
    dist: &Value,
    description: Option<String>,
) -> anyhow::Result<Option<Entry>> {
    let dist: Distribution = serde_json::from_value(dist.clone()).context("distribution")?;
    let (command, package) = match (&dist.npx, &dist.uvx) {
        (Some(p), _) => ("npx", p),
        (None, Some(p)) => ("uvx", p),
        (None, None) => return Ok(None),
    };
    let mut args = Vec::with_capacity(package.args.len() + 2);
    if command == "npx" {
        args.push("-y".to_owned());
    }
    args.push(package.package.clone());
    args.extend(package.args.iter().cloned());
    Ok(Some(Entry {
        command: command.to_owned(),
        args,
        env: package.env.clone(),
        description,
        model: None,
        skills: None,
        skills_dir: None,
        mcp: None,
        mcp_allow: Vec::new(),
        plugin: None,
        reports: None,
        steering: Default::default(),
    }))
}

/// Build an [`Entry`] from a registry agent: `npx`/`uvx` map to a command line;
/// `binary` uses the same-named executable when it is already on `PATH`, else
/// downloads this platform's archive into `<data_dir>/acp/bin/<id>/`, verifies
/// `sha256`, extracts it, and points `command` at the extracted `cmd`.
///
/// For Antigravity, prefers the built-in `agy acp` CLI path when the registry
/// offers it or when `agy` ≥ 1.5.5 is already installed on `PATH`.
pub async fn install(data_dir: &Path, agent: &RegistryAgent) -> anyhow::Result<Entry> {
    install_inner(data_dir, agent, None).await
}

async fn install_inner(
    data_dir: &Path,
    agent: &RegistryAgent,
    explicit_path_env: Option<&OsStr>,
) -> anyhow::Result<Entry> {
    let description = description(agent);
    let is_agy = antigravity::detect(Probe {
        key: Some(&agent.id),
        agent_name: Some(&agent.name),
        ..Default::default()
    })
    .is_some();

    if is_agy
        && let Some(entry) =
            resolve_antigravity_cli_entry(agent, description.clone(), explicit_path_env)?
    {
        return Ok(entry);
    }

    if let Some(mut entry) = entry_from_distribution(&agent.distribution, description.clone())? {
        entry.reports = Some(Reports::for_registry(&agent.id));
        return Ok(entry);
    }
    let dist: Distribution =
        serde_json::from_value(agent.distribution.clone()).context("distribution")?;
    let platform = platform();
    let Some(bin) = dist.binary.get(&platform) else {
        let have: Vec<&str> = dist.binary.keys().map(String::as_str).collect();
        bail!(
            "{}: no distribution for {platform} (binary: {})",
            agent.id,
            if have.is_empty() {
                "none".to_owned()
            } else {
                have.join(", ")
            }
        );
    };
    let bin_reports = reports_for_binary(&agent.id, &bin.cmd, &bin.args);
    let found_on_path = match explicit_path_env {
        Some(p) => find_in_path_env(bin.cmd.trim_start_matches("./"), p),
        None => on_path(bin.cmd.trim_start_matches("./")),
    };
    if let Some(command) = found_on_path {
        return Ok(Entry {
            command: command.to_string_lossy().into_owned(),
            args: bin.args.clone(),
            env: bin.env.clone(),
            description,
            model: None,
            skills: None,
            skills_dir: None,
            mcp: None,
            mcp_allow: Vec::new(),
            plugin: None,
            reports: Some(bin_reports),
            steering: Default::default(),
        });
    }

    let dir = bin_dir(data_dir, &agent.id);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let bytes = reqwest::get(&bin.archive)
        .await
        .and_then(reqwest::Response::error_for_status)
        .with_context(|| format!("download {}", bin.archive))?
        .bytes()
        .await
        .with_context(|| format!("download {}", bin.archive))?;
    if let Some(want) = &bin.sha256 {
        let got = platform::sha256::hex(&bytes);
        if !got.eq_ignore_ascii_case(want.trim()) {
            bail!(
                "{}: sha256 mismatch (expected {want}, got {got})",
                bin.archive
            );
        }
    }
    let file_name = bin
        .archive
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or("archive");
    let archive = dir.join(file_name);
    tokio::fs::write(&archive, &bytes)
        .await
        .with_context(|| format!("write {}", archive.display()))?;

    let mut cmd = if file_name.ends_with(".zip") {
        let mut c = tokio::process::Command::new("unzip");
        c.arg("-o").arg(&archive).arg("-d").arg(&dir);
        c
    } else {
        let mut c = tokio::process::Command::new("tar");
        c.arg("xf").arg(&archive).arg("-C").arg(&dir);
        c
    };
    platform::process::hide_console(cmd.as_std_mut());
    let out = cmd
        .output()
        .await
        .with_context(|| format!("run {:?}", cmd.as_std().get_program()))?;
    if !out.status.success() {
        bail!(
            "extract {}: {}\n{}",
            archive.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let _ = std::fs::remove_file(&archive);

    let command = dir.join(bin.cmd.trim_start_matches("./"));
    if !command.exists() {
        bail!("{}: extracted archive has no {}", agent.id, bin.cmd);
    }
    Ok(Entry {
        command: command.to_string_lossy().into_owned(),
        args: bin.args.clone(),
        env: bin.env.clone(),
        description,
        model: None,
        skills: None,
        skills_dir: None,
        mcp: None,
        mcp_allow: Vec::new(),
        plugin: None,
        reports: Some(bin_reports),
        steering: Default::default(),
    })
}

/// Prefer `agy acp` when installing Antigravity if `agy` ≥ 1.5.5 is already on
/// `PATH` (whether the registry entry ships CLI or legacy `agy_acp_server`).
/// If the registry itself offers a CLI binary distribution and `agy` is not on
/// `PATH`, returns `Ok(None)` so the caller downloads and extracts the registry
/// CLI archive normally (with [`Variant::Cli`] defaults via
/// [`reports_for_binary`]).
fn resolve_antigravity_cli_entry(
    agent: &RegistryAgent,
    description: Option<String>,
    explicit_path_env: Option<&OsStr>,
) -> anyhow::Result<Option<Entry>> {
    let dist: Distribution =
        serde_json::from_value(agent.distribution.clone()).context("distribution")?;
    let plat = platform();
    let registry_cli = dist
        .binary
        .get(&plat)
        .filter(|b| antigravity::variant_for_command(&b.cmd, &b.args) == Some(Variant::Cli));

    let agy = match explicit_path_env {
        Some(p) => find_agy_cli_in_path(Some(p)),
        None => find_agy_cli(),
    };
    let Some((agy_path, _version)) = agy else {
        return Ok(None);
    };

    let (args, env) = match registry_cli {
        Some(b) => (b.args.clone(), b.env.clone()),
        None => (vec!["acp".to_owned()], BTreeMap::new()),
    };
    Ok(Some(Entry {
        command: agy_path.to_string_lossy().into_owned(),
        args,
        env,
        description,
        model: None,
        skills: None,
        skills_dir: None,
        mcp: None,
        mcp_allow: Vec::new(),
        plugin: None,
        reports: Some(Variant::Cli.default_reports()),
        steering: Default::default(),
    }))
}

fn reports_for_binary(registry_id: &str, cmd: &str, args: &[String]) -> Reports {
    if let Some(variant) = antigravity::variant_for_command(cmd, args) {
        return variant.default_reports();
    }
    Reports::for_registry(registry_id)
}

/// Construct an `agents.yaml` [`Entry`] for the locally installed `agy` ≥ 1.5.5
/// CLI (`agy acp`), without touching any existing legacy `antigravity-acp`
/// entry. Used by `add_acp("agy")` from Settings › Harnesses.
pub fn install_agy_cli() -> anyhow::Result<Entry> {
    install_agy_cli_with(find_agy_cli())
}

/// Testable [`install_agy_cli`] resolving `agy` from an explicit `PATH` value.
pub fn install_agy_cli_with_path(path_env: Option<&OsStr>) -> anyhow::Result<Entry> {
    install_agy_cli_with(find_agy_cli_in_path(path_env))
}

fn install_agy_cli_with(agy: Option<(PathBuf, String)>) -> anyhow::Result<Entry> {
    let Some((agy_path, version)) = agy else {
        anyhow::bail!(
            "Antigravity CLI (`agy` >= {}.{}.{}) not found on PATH",
            antigravity::MIN_CLI_VERSION.0,
            antigravity::MIN_CLI_VERSION.1,
            antigravity::MIN_CLI_VERSION.2,
        );
    };
    Ok(Entry {
        command: agy_path.to_string_lossy().into_owned(),
        args: vec!["acp".to_owned()],
        env: BTreeMap::new(),
        description: Some(format!("Antigravity CLI {version}")),
        model: None,
        skills: None,
        skills_dir: None,
        mcp: None,
        mcp_allow: Vec::new(),
        plugin: None,
        reports: Some(Variant::Cli.default_reports()),
        steering: Default::default(),
    })
}

/// Locate `agy` ≥ 1.5.5 on the system `PATH` (including login shell paths on
/// macOS) and return `(absolute_path, version_string)`.
#[must_use]
pub fn find_agy_cli() -> Option<(PathBuf, String)> {
    find_agy_cli_in_path(std::env::var_os("PATH").as_deref()).or_else(|| {
        let p = platform::shell::which("agy")?;
        let version = probe_agy_version(&p)?;
        Some((make_absolute(p), version))
    })
}

/// Locate `agy` ≥ 1.5.5 using only the provided `PATH` value.
#[must_use]
pub fn find_agy_cli_in_path(path_env: Option<&OsStr>) -> Option<(PathBuf, String)> {
    let path_env = path_env?;
    let candidate = find_in_path_env("agy", path_env)?;
    let version = probe_agy_version(&candidate)?;
    Some((candidate, version))
}

/// Check `entries` for any legacy Antigravity (`agy_acp_server.par`) entry when
/// `agy` ≥ 1.5.5 is installed on `PATH`. Does not modify `agents.yaml`.
#[must_use]
pub fn suggest_migration(entries: &BTreeMap<String, Entry>) -> Vec<MigrationSuggestion> {
    suggest_migration_with(entries, find_agy_cli())
}

/// Testable [`suggest_migration`] variant resolving `agy` from `path_env`.
#[must_use]
pub fn suggest_migration_with_path(
    entries: &BTreeMap<String, Entry>,
    path_env: Option<&OsStr>,
) -> Vec<MigrationSuggestion> {
    suggest_migration_with(entries, find_agy_cli_in_path(path_env))
}

fn suggest_migration_with(
    entries: &BTreeMap<String, Entry>,
    agy: Option<(PathBuf, String)>,
) -> Vec<MigrationSuggestion> {
    let Some((agy_path, agy_version)) = agy else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|(name, e)| antigravity::variant_for_entry(name, e) == Some(Variant::Legacy))
        .map(|(name, _)| MigrationSuggestion {
            entry_name: name.clone(),
            agy_path: agy_path.clone(),
            agy_version: agy_version.clone(),
            message: format!(
                "upgrade available: Antigravity CLI {agy_version} found at {} — switch to `{} acp` (or re-add via /acp)",
                agy_path.display(),
                agy_path.display()
            ),
        })
        .collect()
}

/// Surface a matching [`MigrationSuggestion`] on a `list_acp` [`EntryInfo`] by
/// appending it to [`EntryInfo::description`], keeping [`EntryInfo::status`]
/// intact for probe/login UI checks.
pub fn apply_migration_hint(info: &mut EntryInfo, suggestions: &[MigrationSuggestion]) {
    if let Some(s) = suggestions.iter().find(|s| s.entry_name == info.name) {
        info.description = Some(match &info.description {
            Some(d) if !d.trim().is_empty() => format!("{} ({})", d.trim(), s.message),
            _ => s.message.clone(),
        });
    }
}

fn probe_agy_version(path: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(path);
    cmd.arg("--version");
    platform::process::hide_console(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let text = if !stdout.is_empty() {
        stdout
    } else {
        String::from_utf8_lossy(&out.stderr).trim().to_owned()
    };
    antigravity::meets_min_cli_version(&text).then_some(text)
}

fn make_absolute(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn find_in_path_env(name: &str, path_env: &OsStr) -> Option<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        return None;
    }
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(make_absolute(candidate));
        }
        #[cfg(windows)]
        if !name.ends_with(".exe") {
            let exe = dir.join(format!("{name}.exe"));
            if is_executable(&exe) {
                return Some(make_absolute(exe));
            }
        }
    }
    None
}

/// The user's own install of `name`, if `PATH` has one.
fn on_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return None;
    }
    platform::shell::which(name)
}

fn bin_dir(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join(DIR).join("bin").join(id)
}

/// Delete `<data_dir>/acp/bin/<id>` if present.
pub fn remove_bin(data_dir: &Path, id: &str) -> std::io::Result<()> {
    match std::fs::remove_dir_all(bin_dir(data_dir, id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg_attr(not(unix), allow(unused_imports))]
    use crate::agents::SteerMode;

    const SAMPLE: &str = r#"{"version":"1.0.0","agents":[
      {"id":"codex-acp","name":"Codex","version":"1.11.0","description":"OpenAI Codex",
       "distribution":{"npx":{"package":"@agentclientprotocol/codex-acp@1.11.0"}}},
      {"id":"opencode","name":"OpenCode","version":"1.18.20",
       "distribution":{"binary":{"darwin-aarch64":{"archive":"https://x/opencode-darwin-arm64.zip","cmd":"./opencode","args":["acp"],"sha256":"a5e4"}}}},
      {"id":"py","name":"Py","version":"0.1","distribution":{"uvx":{"package":"py-acp","args":["--acp"]}}}
    ],"extensions":[]}"#;

    #[test]
    fn registry_sample_parses() {
        let agents = parse(SAMPLE).unwrap();
        assert_eq!(agents.len(), 3);
        assert_eq!(agents[0].id, "codex-acp");
        assert_eq!(agents[0].description, "OpenAI Codex");
        assert_eq!(agents[1].description, "");
        assert_eq!(
            agents[1].distribution["binary"]["darwin-aarch64"]["cmd"],
            "./opencode"
        );
    }

    #[test]
    fn npx_and_uvx_entries() {
        let agents = parse(SAMPLE).unwrap();
        let codex = entry_from_distribution(&agents[0].distribution, description(&agents[0]))
            .unwrap()
            .unwrap();
        assert_eq!(codex.command, "npx");
        assert_eq!(codex.args, ["-y", "@agentclientprotocol/codex-acp@1.11.0"]);
        assert_eq!(codex.description.as_deref(), Some("OpenAI Codex"));

        let py = entry_from_distribution(&agents[2].distribution, None)
            .unwrap()
            .unwrap();
        assert_eq!(py.command, "uvx");
        assert_eq!(py.args, ["py-acp", "--acp"]);
        assert_eq!(py.description, None);

        assert!(
            entry_from_distribution(&agents[1].distribution, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn remove_missing_bin_is_ok() {
        let dir = std::env::temp_dir().join(format!("theuth-acp-reg-{}", std::process::id()));
        remove_bin(&dir, "nope").unwrap();
        std::fs::create_dir_all(bin_dir(&dir, "x")).unwrap();
        remove_bin(&dir, "x").unwrap();
        assert!(!bin_dir(&dir, "x").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn write_fake_exec(dir: &Path, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    fn fake_antigravity_registry_json(cmd: &str, args: &[&str]) -> String {
        let plat = platform();
        serde_json::json!({
            "version": "1.0.0",
            "agents": [{
                "id": "antigravity-acp",
                "name": "Google Antigravity",
                "version": "1.5.2",
                "description": "Google's AI coding agent",
                "distribution": {
                    "binary": {
                        plat: {
                            "archive": "https://example.invalid/agy.zip",
                            "cmd": cmd,
                            "args": args
                        }
                    }
                }
            }],
            "extensions": []
        })
        .to_string()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_install_prefers_cli_over_legacy_when_agy_ge_1_5_5_on_path() {
        let base = std::env::temp_dir().join(format!(
            "theuth-acp-agy-cli-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        let data = base.join("data");

        let agy_bin = write_fake_exec(&bin, "agy", "#!/bin/sh\necho 1.5.20\n");
        let _legacy_bin = write_fake_exec(&bin, "agy_acp_server.par", "#!/bin/sh\nexit 0\n");

        let raw = fake_antigravity_registry_json("./agy_acp_server.par", &[]);
        let agents = parse(&raw).unwrap();
        let entry = install_inner(&data, &agents[0], Some(bin.as_os_str()))
            .await
            .unwrap();

        assert_eq!(entry.command, agy_bin.to_string_lossy());
        assert_eq!(entry.args, ["acp"]);
        assert_eq!(entry.reports, Some(Variant::Cli.default_reports()));
        assert_eq!(entry.steer().mode, SteerMode::Queue);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_install_keeps_legacy_when_agy_missing_or_too_old() {
        let base = std::env::temp_dir().join(format!(
            "theuth-acp-agy-legacy-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        let data = base.join("data");

        // `agy` present but older than 1.5.5 -> must keep legacy path
        write_fake_exec(&bin, "agy", "#!/bin/sh\necho 1.5.2\n");
        let legacy_bin = write_fake_exec(&bin, "agy_acp_server.par", "#!/bin/sh\nexit 0\n");

        let raw = fake_antigravity_registry_json("./agy_acp_server.par", &[]);
        let agents = parse(&raw).unwrap();
        let entry = install_inner(&data, &agents[0], Some(bin.as_os_str()))
            .await
            .unwrap();

        assert_eq!(entry.command, legacy_bin.to_string_lossy());
        assert!(entry.args.is_empty());
        assert_eq!(entry.reports, Some(Variant::Legacy.default_reports()));
        assert_eq!(entry.steer().mode, SteerMode::Queue);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn antigravity_install_uses_registry_cli_distribution() {
        let base = std::env::temp_dir().join(format!(
            "theuth-acp-agy-regcli-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bin = base.join("bin");
        let data = base.join("data");

        let agy_bin = write_fake_exec(&bin, "agy", "#!/bin/sh\necho 1.5.5\n");

        let raw = fake_antigravity_registry_json("./agy", &["acp", "--disable-telemetry"]);
        let agents = parse(&raw).unwrap();
        let entry = install_inner(&data, &agents[0], Some(bin.as_os_str()))
            .await
            .unwrap();

        assert_eq!(entry.command, agy_bin.to_string_lossy());
        assert_eq!(entry.args, ["acp", "--disable-telemetry"]);
        assert_eq!(entry.reports, Some(Variant::Cli.default_reports()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn migration_suggestion_detects_legacy_and_annotates_entry_info() {
        let base = std::env::temp_dir().join(format!(
            "theuth-acp-agy-mig-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let bin_new = base.join("bin_new");
        let bin_old = base.join("bin_old");

        let agy_new = write_fake_exec(&bin_new, "agy", "#!/bin/sh\necho 1.5.20\n");
        write_fake_exec(&bin_old, "agy", "#!/bin/sh\necho 1.5.4\n");

        let entries: BTreeMap<String, Entry> = serde_yaml::from_str(
            "antigravity-acp:\n  command: /data/acp/bin/antigravity-acp/agy_acp_server.par\n  description: Google AI\nagy:\n  command: /opt/homebrew/bin/agy\n  args: [acp]\n",
        )
        .unwrap();

        // With agy >= 1.5.5: suggests migration only for legacy entry, not `agy`
        let hints = suggest_migration_with_path(&entries, Some(bin_new.as_os_str()));
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].entry_name, "antigravity-acp");
        assert_eq!(hints[0].agy_path, agy_new);
        assert_eq!(hints[0].agy_version, "1.5.20");
        assert!(hints[0].message.contains("1.5.20"));
        assert!(hints[0].message.contains("acp"));

        // Surface via EntryInfo.description while keeping status untouched
        let mut info = EntryInfo {
            name: "antigravity-acp".into(),
            command: entries["antigravity-acp"].command.clone(),
            args: Vec::new(),
            description: entries["antigravity-acp"].description.clone(),
            status: Some("ok".into()),
            reports: Reports::default(),
            auth_methods: Vec::new(),
        };
        apply_migration_hint(&mut info, &hints);
        assert_eq!(info.status.as_deref(), Some("ok"));
        let desc = info.description.as_deref().unwrap();
        assert!(desc.starts_with("Google AI (upgrade available:"), "{desc}");

        // With agy < 1.5.5 or absent: no suggestion
        assert!(suggest_migration_with_path(&entries, Some(bin_old.as_os_str())).is_empty());
        assert!(suggest_migration_with_path(&entries, None).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
