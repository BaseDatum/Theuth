//! Machine-wide build-slot counting semaphore and `cargo`/`rustc` shim.
//!
//! Prevents concurrent heavy Rust builds across independent agent sessions from
//! exhausting machine memory and swap. State lives in one per-machine directory
//! (`<data_dir>/run/build-slots/`, overridable via [`ENV_SLOTS_DIR`]) protected
//! by an OS file lock (`state.lock`) over an atomically replaced `state.json`.
//!
//! Every acquirer:
//! 1. Reaps stale holders and waiters whose PID is dead, zombie, or reused
//!    (verified by OS process start time).
//! 2. Checks the OS free-memory gate (never swap): macOS
//!    `sysctl kern.memorystatus_level`, Linux `/proc/meminfo`
//!    (`MemAvailable / MemTotal`), Windows `GlobalMemoryStatusEx`
//!    (`ullAvailPhys / ullTotalPhys`).
//! 3. Prints visible status lines to stderr while queued (immediately on first
//!    wait, then at most every 30 s) so waiting never looks like a silent hang.
//! 4. Sets [`ENV_SLOT_MARKER`] on the spawned real binary so nested `cargo` /
//!    `rustc` invocations pass through without double-counting or deadlocking.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Default maximum number of concurrent heavy Rust builds per machine.
pub const DEFAULT_MAX_CONCURRENT: usize = 3;
/// Default minimum free physical memory percentage required before granting a new slot.
pub const DEFAULT_MIN_FREE_MEMORY_PCT: u8 = 20;
/// Default interval between repeated "waiting for a build slot" lines on stderr.
pub const DEFAULT_STATUS_INTERVAL: Duration = Duration::from_secs(30);
/// Default poll interval while queued for a slot.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Environment variable set on the spawned real `cargo`/`rustc` so nested
/// invocations inherit the held slot without taking a second one.
pub const ENV_SLOT_MARKER: &str = "THEUTH_BUILD_SLOT";
/// Environment variable overriding `<data_dir>/run/build-slots` (primarily for tests).
pub const ENV_SLOTS_DIR: &str = "THEUTH_BUILD_SLOTS_DIR";
/// Environment variable overriding `<data_dir>/run/bin`.
pub const ENV_SHIM_DIR: &str = "THEUTH_BUILD_SHIM_DIR";
/// Environment variable overriding `builds.max_concurrent`.
pub const ENV_MAX_CONCURRENT: &str = "THEUTH_BUILD_SLOTS_MAX";
/// Environment variable overriding `builds.min_free_memory_pct`.
pub const ENV_MIN_FREE_PCT: &str = "THEUTH_BUILD_SLOTS_MIN_FREE_PCT";
/// Marker embedded inside generated shim scripts so [`find_real_binary`] never
/// recurses onto another copy or symlink of a theuth shim.
pub const SHIM_MARKER: &str = "theuth-build-slot-shim";

const STATE_FILE: &str = "state.json";
const LOCK_FILE: &str = "state.lock";

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// `builds` section of `config.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildsConfig {
    /// Maximum concurrent heavy Rust builds machine-wide (default: 3).
    pub max_concurrent: usize,
    /// Minimum free memory percentage required before granting a new slot (default: 20).
    pub min_free_memory_pct: u8,
    /// Optional explicit path to the real `cargo` binary, bypassing discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_cargo: Option<PathBuf>,
    /// Optional explicit path to the real `rustc` binary, bypassing discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_rustc: Option<PathBuf>,
}

impl Default for BuildsConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            min_free_memory_pct: DEFAULT_MIN_FREE_MEMORY_PCT,
            real_cargo: None,
            real_rustc: None,
        }
    }
}

impl BuildsConfig {
    /// Configured real binary path for `tool` (`cargo` or `rustc`), if set.
    #[must_use]
    pub fn real_binary_for(&self, tool: &str) -> Option<&Path> {
        match tool_base_name(tool) {
            "cargo" => self.real_cargo.as_deref(),
            "rustc" => self.real_rustc.as_deref(),
            _ => None,
        }
    }

    /// Apply optional environment overrides ([`ENV_MAX_CONCURRENT`], [`ENV_MIN_FREE_PCT`]).
    #[must_use]
    pub fn with_env_overrides(mut self) -> Self {
        if let Ok(raw) = std::env::var(ENV_MAX_CONCURRENT)
            && let Ok(n) = raw.trim().parse::<usize>()
        {
            self.max_concurrent = n;
        }
        if let Ok(raw) = std::env::var(ENV_MIN_FREE_PCT)
            && let Ok(pct) = raw.trim().parse::<u8>()
        {
            self.min_free_memory_pct = pct.min(100);
        }
        self
    }
}

/// Directory storing build-slot state (`state.json`, `state.lock`).
///
/// Uses [`ENV_SLOTS_DIR`] when set and non-empty, else `<data_dir>/run/build-slots`.
#[must_use]
pub fn slots_dir(data_dir: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os(ENV_SLOTS_DIR).filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    data_dir.join("run").join("build-slots")
}

/// Directory where the `cargo` and `rustc` shims are materialized.
///
/// Uses [`ENV_SHIM_DIR`] when set and non-empty, else `<data_dir>/run/bin`.
#[must_use]
pub fn shim_dir(data_dir: &Path) -> PathBuf {
    if let Some(dir) = std::env::var_os(ENV_SHIM_DIR).filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    data_dir.join("run").join("bin")
}

/// Prepend `shim_dir` to a `PATH` string, moving it to the front without
/// duplicating it if already present. Uses `:` on Unix and `;` on Windows.
#[must_use]
pub fn prepend_shim_dir(existing_path: Option<&str>, shim_dir: &Path) -> String {
    let mut entries = Vec::new();
    entries.push(shim_dir.to_path_buf());
    if let Some(raw) = existing_path
        && !raw.is_empty()
    {
        for p in std::env::split_paths(raw) {
            if !p.as_os_str().is_empty() && p != shim_dir {
                entries.push(p);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(&entries) {
        return joined.to_string_lossy().into_owned();
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    entries
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep)
}

/// Prepend `<data_dir>/run/bin` (or [`ENV_SHIM_DIR`]) to the `PATH` key of `env`.
///
/// When `env` has no `PATH` entry, seeds from the current process's `PATH`.
pub fn prepend_shim_to_env_map(env: &mut BTreeMap<String, String>, data_dir: &Path) {
    let dir = shim_dir(data_dir);
    let path_key = if cfg!(windows) {
        env.keys()
            .find(|k| k.eq_ignore_ascii_case("PATH"))
            .cloned()
            .unwrap_or_else(|| "PATH".to_owned())
    } else {
        "PATH".to_owned()
    };
    let existing = env
        .get(&path_key)
        .cloned()
        .or_else(|| std::env::var("PATH").ok());
    let updated = prepend_shim_dir(existing.as_deref(), &dir);
    env.insert(path_key, updated);
}

/// Materialize the `cargo` and `rustc` shim executables under `<data_dir>/run/bin/`.
///
/// On Unix, writes 0755 `#!/bin/sh` scripts that `exec` `<theuth_bin> __cargo-shim`.
/// On Windows, writes `cargo.cmd` and `rustc.cmd` batch shims.
/// Writes atomically and skips rewriting when already up to date.
pub fn install_shims(data_dir: &Path, theuth_bin: &Path) -> io::Result<PathBuf> {
    let dir = shim_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    for tool in ["cargo", "rustc"] {
        install_one_shim(&dir, tool, theuth_bin)?;
    }
    Ok(dir)
}

fn install_one_shim(dir: &Path, tool: &str, theuth_bin: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    let (file_name, content) = {
        let quoted_bin = shell_single_quote(&theuth_bin.to_string_lossy());
        (
            tool.to_owned(),
            format!(
                "#!/bin/sh\n# {SHIM_MARKER}\nexec {quoted_bin} __cargo-shim --tool {tool} -- \"$@\"\n"
            ),
        )
    };
    #[cfg(windows)]
    let (file_name, content) = {
        let bin = theuth_bin.to_string_lossy();
        (
            format!("{tool}.cmd"),
            format!(
                "@echo off\r\nREM {SHIM_MARKER}\r\n\"{bin}\" __cargo-shim --tool {tool} -- %*\r\n"
            ),
        )
    };

    let target = dir.join(&file_name);
    if let Ok(existing) = std::fs::read_to_string(&target)
        && existing == content
    {
        return Ok(target);
    }

    let tmp = dir.join(format!(
        ".{file_name}.tmp.{}.{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, content.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(target)
}

#[cfg(unix)]
fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Returns `true` when invoking `tool` with `args` should consume a build slot.
///
/// - For `cargo`: heavy subcommands are `build` (`b`), `test` (`t`), `check` (`c`),
///   `clippy`, `run` (`r`), `nextest`, `bench`, and `rustc`. Light commands (`fmt`,
///   `metadata`, `--version`, `-V`, `locate-project`, `tree`, `--help`, etc.) return `false`.
/// - For `rustc` invoked directly: compilation commands return `true`, while
///   version/help/print probes (`-V`, `--version`, `-vV`, `-h`, `--help`, `--print`,
///   `--explain`) return `false`.
#[must_use]
pub fn is_heavy_invocation(tool: &str, args: &[OsString]) -> bool {
    let base = tool_base_name(tool);
    match base {
        "cargo" => is_heavy_cargo(args),
        "rustc" => is_heavy_rustc(args),
        _ => false,
    }
}

fn tool_base_name(tool: &str) -> &str {
    let name = Path::new(tool)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(tool);
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".bat"))
        .unwrap_or(name)
}

fn is_heavy_cargo(args: &[OsString]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let Some(arg) = args[i].to_str() else {
            return false;
        };
        if i == 0 && arg.starts_with('+') {
            // rustup toolchain selector, e.g. `cargo +nightly build`
            i += 1;
            continue;
        }
        match arg {
            "-V" | "--version" | "-h" | "--help" | "--list" => return false,
            "-C" | "--config" | "-Z" | "--color" => {
                // Global options taking a separate value argument.
                i += 2;
                continue;
            }
            _ if arg.starts_with('-') => {
                // Boolean global flag (`-q`, `-v`, `-vv`, `--locked`, `--frozen`,
                // `--offline`, `--verbose`, `--quiet`) or `--opt=val`.
                i += 1;
                continue;
            }
            sub => {
                return matches!(
                    sub,
                    "build"
                        | "b"
                        | "test"
                        | "t"
                        | "check"
                        | "c"
                        | "run"
                        | "r"
                        | "clippy"
                        | "nextest"
                        | "bench"
                        | "rustc"
                );
            }
        }
    }
    false
}

fn is_heavy_rustc(args: &[OsString]) -> bool {
    if args.is_empty() {
        return false;
    }
    for arg in args {
        let Some(s) = arg.to_str() else {
            continue;
        };
        if matches!(
            s,
            "-V" | "--version" | "-vV" | "-h" | "--help" | "--print" | "--explain"
        ) || s.starts_with("--print=")
            || s.starts_with("--explain=")
        {
            return false;
        }
    }
    true
}

/// Resolve the real executable for `tool` (`cargo` or `rustc`) in priority order:
/// 1. `configured` (`builds.real_cargo` / `builds.real_rustc`), if set and executable
///    (supports leading `~/` expansion against `home_dir`).
/// 2. `<cargo_home>/bin/<tool>` (`$CARGO_HOME/bin/<tool>`), if it exists and is executable.
/// 3. `<home_dir>/.cargo/bin/<tool>` (`~/.cargo/bin/<tool>`), if it exists and is executable.
/// 4. First non-shim match on `path_env` via [`find_real_binary`].
///
/// In all tiers, skips `shim_dir`, the current executable itself, and any script
/// carrying [`SHIM_MARKER`].
#[must_use]
pub fn resolve_real_binary(
    tool: &str,
    configured: Option<&Path>,
    cargo_home: Option<&Path>,
    home_dir: Option<&Path>,
    path_env: &OsStr,
    shim_dir: Option<&Path>,
) -> Option<PathBuf> {
    let base = tool_base_name(tool);
    let canon_shim_dir = shim_dir.and_then(|d| std::fs::canonicalize(d).ok());
    let canon_self = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());

    if let Some(cfg_path) = configured
        && !cfg_path.as_os_str().is_empty()
    {
        let expanded = expand_tilde(cfg_path, home_dir);
        if is_valid_real_candidate(
            &expanded,
            shim_dir,
            canon_shim_dir.as_deref(),
            canon_self.as_deref(),
        ) {
            return Some(expanded);
        }
    }

    if let Some(ch) = cargo_home.filter(|p| !p.as_os_str().is_empty()) {
        let bin_dir = ch.join("bin");
        if let Some(found) = first_valid_in_dir(
            &bin_dir,
            base,
            shim_dir,
            canon_shim_dir.as_deref(),
            canon_self.as_deref(),
        ) {
            return Some(found);
        }
    }

    if let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) {
        let bin_dir = home.join(".cargo").join("bin");
        if let Some(found) = first_valid_in_dir(
            &bin_dir,
            base,
            shim_dir,
            canon_shim_dir.as_deref(),
            canon_self.as_deref(),
        ) {
            return Some(found);
        }
    }

    find_real_binary_with_canon(
        base,
        path_env,
        shim_dir,
        canon_shim_dir.as_deref(),
        canon_self.as_deref(),
    )
}

/// Find the next real executable for `tool` on `path_env`, skipping `shim_dir`,
/// the current executable itself, and any script carrying [`SHIM_MARKER`].
#[must_use]
pub fn find_real_binary(tool: &str, path_env: &OsStr, shim_dir: Option<&Path>) -> Option<PathBuf> {
    let base = tool_base_name(tool);
    let canon_shim_dir = shim_dir.and_then(|d| std::fs::canonicalize(d).ok());
    let canon_self = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    find_real_binary_with_canon(
        base,
        path_env,
        shim_dir,
        canon_shim_dir.as_deref(),
        canon_self.as_deref(),
    )
}

fn find_real_binary_with_canon(
    base: &str,
    path_env: &OsStr,
    shim_dir: Option<&Path>,
    canon_shim_dir: Option<&Path>,
    canon_self: Option<&Path>,
) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if let Some(found) = first_valid_in_dir(&dir, base, shim_dir, canon_shim_dir, canon_self) {
            return Some(found);
        }
    }
    None
}

fn first_valid_in_dir(
    dir: &Path,
    base: &str,
    shim_dir: Option<&Path>,
    canon_shim_dir: Option<&Path>,
    canon_self: Option<&Path>,
) -> Option<PathBuf> {
    if is_shim_dir_match(dir, shim_dir, canon_shim_dir) {
        return None;
    }
    candidate_binaries(dir, base)
        .into_iter()
        .find(|candidate| is_valid_real_candidate(candidate, shim_dir, canon_shim_dir, canon_self))
}

fn is_shim_dir_match(dir: &Path, shim_dir: Option<&Path>, canon_shim_dir: Option<&Path>) -> bool {
    if let Some(sd) = shim_dir
        && dir == sd
    {
        return true;
    }
    if let (Some(csd), Ok(cdir)) = (canon_shim_dir, std::fs::canonicalize(dir))
        && cdir == csd
    {
        return true;
    }
    false
}

fn is_valid_real_candidate(
    candidate: &Path,
    shim_dir: Option<&Path>,
    canon_shim_dir: Option<&Path>,
    canon_self: Option<&Path>,
) -> bool {
    if let Some(parent) = candidate.parent()
        && is_shim_dir_match(parent, shim_dir, canon_shim_dir)
    {
        return false;
    }
    if !is_executable_file(candidate) {
        return false;
    }
    if let (Some(cself), Ok(ccand)) = (canon_self, std::fs::canonicalize(candidate))
        && ccand == cself
    {
        return false;
    }
    !is_shim_script(candidate)
}

fn expand_tilde(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    let Some(home) = home_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return path.to_path_buf();
    };
    if let Ok(rest) = path.strip_prefix("~") {
        return home.join(rest);
    }
    path.to_path_buf()
}

fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

fn candidate_binaries(dir: &Path, base: &str) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_owned());
        for ext in exts.split(';').filter(|e| !e.is_empty()) {
            out.push(dir.join(format!("{base}{}", ext.to_ascii_lowercase())));
        }
        out.push(dir.join(base));
        out
    }
    #[cfg(not(windows))]
    {
        vec![dir.join(base)]
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_shim_script(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    // Shim scripts are tiny (~150 bytes); never read multi-megabyte binaries.
    if meta.len() > 4096 {
        return false;
    }
    std::fs::read(path).ok().is_some_and(|bytes| {
        bytes
            .windows(SHIM_MARKER.len())
            .any(|w| w == SHIM_MARKER.as_bytes())
    })
}

/// Best-effort label identifying the holder: `THEUTH_SESSION_NAME`, else
/// `THEUTH_SESSION_ID`, else the current working directory.
#[must_use]
pub fn default_holder_label() -> String {
    for var in ["THEUTH_SESSION_NAME", "THEUTH_SESSION_ID"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// Injectable OS probe for free memory percentage and process start-time checks.
pub trait Probe: Send + Sync {
    /// Free physical memory percentage (`0..=100`), or `None` when unavailable.
    fn free_memory_pct(&self) -> Option<u8>;
    /// Start-time token for a live (non-zombie) process `pid`, or `None` if dead.
    fn process_start_time(&self, pid: u32) -> Option<u64>;
}

/// Live OS implementation of [`Probe`].
#[derive(Clone, Copy, Debug, Default)]
pub struct OsProbe;

impl Probe for OsProbe {
    fn free_memory_pct(&self) -> Option<u8> {
        os::free_memory_pct()
    }

    fn process_start_time(&self, pid: u32) -> Option<u64> {
        os::process_start_time(pid)
    }
}

/// On-disk JSON state stored in `<slots_dir>/state.json` under `state.lock`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotState {
    /// Currently held build slots.
    #[serde(default)]
    pub holders: Vec<SlotHolder>,
    /// Processes currently queued waiting for a build slot.
    #[serde(default)]
    pub waiters: Vec<SlotWaiter>,
}

/// One active slot holder recorded in `state.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotHolder {
    /// Zero-based slot index (`0..max_concurrent`).
    pub slot: usize,
    /// Unique acquisition token (`<pid>-<seq>`).
    pub token: String,
    /// Holder OS process id.
    pub pid: u32,
    /// OS process start time at acquisition (detects PID reuse).
    pub start_time: u64,
    /// Human-readable session id/name or cwd label.
    pub label: String,
    /// Acquisition time in Unix epoch milliseconds.
    pub acquired_at_ms: u64,
}

/// One queued waiter recorded in `state.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotWaiter {
    /// Unique waiter token (`<pid>-<seq>`).
    pub token: String,
    /// Waiter OS process id.
    pub pid: u32,
    /// OS process start time at enqueue (detects PID reuse).
    pub start_time: u64,
    /// Human-readable session id/name or cwd label.
    pub label: String,
    /// Enqueue time in Unix epoch milliseconds.
    pub queued_at_ms: u64,
}

/// Options controlling [`acquire_with`].
#[derive(Clone, Debug)]
pub struct AcquireOptions {
    /// Directory containing `state.json` and `state.lock`.
    pub slots_dir: PathBuf,
    /// Concurrency and memory-gate settings.
    pub config: BuildsConfig,
    /// Label recorded for this holder (`THEUTH_SESSION_NAME` / `THEUTH_SESSION_ID` / cwd).
    pub label: String,
    /// Sleep duration between polling attempts while queued.
    pub poll_interval: Duration,
    /// Minimum interval between repeated status messages on stderr.
    pub status_interval: Duration,
    /// Optional deadline after which acquisition fails with `TimedOut`.
    pub timeout: Option<Duration>,
}

impl AcquireOptions {
    /// Construct default options for `slots_dir` and `config`.
    #[must_use]
    pub fn new(slots_dir: PathBuf, config: BuildsConfig) -> Self {
        Self {
            slots_dir,
            config,
            label: default_holder_label(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            status_interval: DEFAULT_STATUS_INTERVAL,
            timeout: None,
        }
    }
}

/// RAII guard for a held build slot; releases the slot on [`Drop`].
#[derive(Debug)]
pub struct SlotGuard {
    slots_dir: PathBuf,
    slot: usize,
    token: String,
    released: bool,
}

impl SlotGuard {
    /// Zero-based slot index.
    #[must_use]
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// Unique value written into [`ENV_SLOT_MARKER`] for child processes.
    #[must_use]
    pub fn slot_id(&self) -> String {
        format!("slot-{}-{}", self.slot, self.token)
    }

    /// Explicitly release the slot now (also happens automatically on drop).
    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = remove_holder(&self.slots_dir, &self.token);
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Removes a queued waiter entry if the acquirer aborts or times out before
/// obtaining a slot.
struct WaiterCleanup {
    slots_dir: PathBuf,
    token: String,
    armed: bool,
}

impl WaiterCleanup {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaiterCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_waiter(&self.slots_dir, &self.token);
        }
    }
}

/// Error returned by [`acquire`] and [`acquire_with`].
#[derive(Debug)]
pub enum AcquireError {
    /// Slot-store filesystem or lock I/O error (e.g. unwritable dir, disk full).
    StoreIo(io::Error),
    /// Timed out waiting for a free build slot or memory recovery (`AcquireOptions::timeout`).
    TimedOut(String),
}

impl std::fmt::Display for AcquireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StoreIo(e) => write!(f, "{e}"),
            Self::TimedOut(msg) => write!(f, "timed out: {msg}"),
        }
    }
}

impl std::error::Error for AcquireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::StoreIo(e) => Some(e),
            Self::TimedOut(_) => None,
        }
    }
}

impl From<io::Error> for AcquireError {
    fn from(err: io::Error) -> Self {
        Self::StoreIo(err)
    }
}

/// Acquire a build slot using the live OS probe and writing status lines to stderr.
pub fn acquire(opts: AcquireOptions) -> Result<SlotGuard, AcquireError> {
    let mut stderr = io::stderr();
    acquire_with(opts, &OsProbe, &mut stderr)
}

/// Acquire a build slot with an injectable [`Probe`] and status writer.
pub fn acquire_with(
    opts: AcquireOptions,
    probe: &dyn Probe,
    status_out: &mut dyn Write,
) -> Result<SlotGuard, AcquireError> {
    std::fs::create_dir_all(&opts.slots_dir)?;
    let max_slots = opts.config.max_concurrent.max(1);
    let pid = std::process::id();
    let start_time = probe.process_start_time(pid).unwrap_or(0);
    let token = format!("{pid}-{}", NEXT_TOKEN.fetch_add(1, Ordering::Relaxed));
    let started = Instant::now();
    let mut last_printed: Option<Instant> = None;
    let mut cleanup = WaiterCleanup {
        slots_dir: opts.slots_dir.clone(),
        token: token.clone(),
        armed: false,
    };

    loop {
        let wait_msg = {
            let _lock = lock_state(&opts.slots_dir)?;
            let mut state = load_state(&opts.slots_dir);
            let mut dirty = reap_stale(&mut state, probe);

            let free_pct = probe.free_memory_pct();
            let mem_blocked = free_pct.is_some_and(|pct| pct < opts.config.min_free_memory_pct);

            if !mem_blocked && state.holders.len() < max_slots {
                state.waiters.retain(|w| w.token != token);
                let slot = first_free_slot(&state.holders, max_slots);
                state.holders.push(SlotHolder {
                    slot,
                    token: token.clone(),
                    pid,
                    start_time,
                    label: opts.label.clone(),
                    acquired_at_ms: now_ms(),
                });
                save_state(&opts.slots_dir, &state)?;
                cleanup.disarm();
                return Ok(SlotGuard {
                    slots_dir: opts.slots_dir,
                    slot,
                    token,
                    released: false,
                });
            }

            if !state.waiters.iter().any(|w| w.token == token) {
                state.waiters.push(SlotWaiter {
                    token: token.clone(),
                    pid,
                    start_time,
                    label: opts.label.clone(),
                    queued_at_ms: now_ms(),
                });
                cleanup.armed = true;
                dirty = true;
            }
            if dirty {
                save_state(&opts.slots_dir, &state)?;
            }

            if mem_blocked {
                let pct = free_pct.unwrap_or(0);
                format!(
                    "waiting for a build slot (memory: {pct}% free < {}%)",
                    opts.config.min_free_memory_pct
                )
            } else {
                let queued = state.waiters.len();
                let held_by = state
                    .holders
                    .iter()
                    .map(|h| format!("{}/{}", h.pid, h.label))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("waiting for a build slot ({queued} queued, held by: {held_by})")
            }
        };

        if last_printed.is_none_or(|t| t.elapsed() >= opts.status_interval) {
            let _ = writeln!(status_out, "{wait_msg}");
            let _ = status_out.flush();
            last_printed = Some(Instant::now());
        }

        if let Some(limit) = opts.timeout
            && started.elapsed() >= limit
        {
            return Err(AcquireError::TimedOut(wait_msg));
        }

        std::thread::sleep(opts.poll_interval);
    }
}

/// Remove entries whose PID is dead or whose OS process start time no longer matches.
/// Returns `true` if any entry was reaped.
pub fn reap_stale(state: &mut SlotState, probe: &dyn Probe) -> bool {
    let before_h = state.holders.len();
    let before_w = state.waiters.len();
    state
        .holders
        .retain(|h| is_same_live_process(h.pid, h.start_time, probe));
    state
        .waiters
        .retain(|w| is_same_live_process(w.pid, w.start_time, probe));
    state.holders.len() != before_h || state.waiters.len() != before_w
}

fn is_same_live_process(pid: u32, recorded_start_time: u64, probe: &dyn Probe) -> bool {
    probe
        .process_start_time(pid)
        .is_some_and(|actual| actual == recorded_start_time)
}

fn first_free_slot(holders: &[SlotHolder], max_slots: usize) -> usize {
    for idx in 0..max_slots {
        if !holders.iter().any(|h| h.slot == idx) {
            return idx;
        }
    }
    holders.len()
}

fn lock_state(slots_dir: &Path) -> io::Result<File> {
    std::fs::create_dir_all(slots_dir)?;
    let lock_path = slots_dir.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    file.lock()?;
    Ok(file)
}

fn load_state(slots_dir: &Path) -> SlotState {
    let path = slots_dir.join(STATE_FILE);
    let Ok(bytes) = std::fs::read(path) else {
        return SlotState::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_state(slots_dir: &Path, state: &SlotState) -> io::Result<()> {
    let path = slots_dir.join(STATE_FILE);
    let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
    let tmp = slots_dir.join(format!(
        ".{STATE_FILE}.tmp.{}.{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, &bytes)?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&path, &bytes)?;
    }
    Ok(())
}

fn remove_holder(slots_dir: &Path, token: &str) -> io::Result<()> {
    let _lock = lock_state(slots_dir)?;
    let mut state = load_state(slots_dir);
    let before = state.holders.len();
    state.holders.retain(|h| h.token != token);
    if state.holders.len() != before {
        save_state(slots_dir, &state)?;
    }
    Ok(())
}

fn remove_waiter(slots_dir: &Path, token: &str) -> io::Result<()> {
    let _lock = lock_state(slots_dir)?;
    let mut state = load_state(slots_dir);
    let before = state.waiters.len();
    state.waiters.retain(|w| w.token != token);
    if state.waiters.len() != before {
        save_state(slots_dir, &state)?;
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(u128::from(u64::MAX)) as u64)
}

/// Options for executing a `cargo`/`rustc` shim invocation via [`run_shim_with`].
#[derive(Clone, Debug)]
pub struct ShimRunOptions {
    /// Directory containing slot state.
    pub slots_dir: PathBuf,
    /// Optional shim directory to skip during real-binary lookup.
    pub shim_dir: Option<PathBuf>,
    /// `PATH` searched for the real `cargo`/`rustc` binary.
    pub path_env: OsString,
    /// Optional `$CARGO_HOME` checked before `$HOME/.cargo` and `PATH`.
    pub cargo_home: Option<PathBuf>,
    /// Optional user home directory (`$HOME`) whose `.cargo/bin` is checked before `PATH`.
    pub home_dir: Option<PathBuf>,
    /// Existing [`ENV_SLOT_MARKER`] value if already inside a slotted build.
    pub existing_slot_marker: Option<String>,
    /// Build-slot concurrency and memory-gate config.
    pub config: BuildsConfig,
    /// Holder label written to slot state.
    pub label: String,
    /// Poll interval while queued.
    pub poll_interval: Duration,
    /// Minimum interval between stderr wait messages.
    pub status_interval: Duration,
    /// Optional acquire timeout (primarily for tests).
    pub timeout: Option<Duration>,
    /// When `true` on Unix, light/nested commands `exec` the real binary in place.
    pub allow_exec: bool,
}

impl ShimRunOptions {
    /// Build runtime options from `data_dir`, `config`, and the current process environment.
    #[must_use]
    pub fn from_env(data_dir: &Path, config: BuildsConfig) -> Self {
        Self {
            slots_dir: slots_dir(data_dir),
            shim_dir: Some(shim_dir(data_dir)),
            path_env: std::env::var_os("PATH").unwrap_or_default(),
            cargo_home: std::env::var_os("CARGO_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            home_dir: default_home_dir(),
            existing_slot_marker: std::env::var(ENV_SLOT_MARKER).ok(),
            config: config.with_env_overrides(),
            label: default_holder_label(),
            poll_interval: DEFAULT_POLL_INTERVAL,
            status_interval: DEFAULT_STATUS_INTERVAL,
            timeout: None,
            allow_exec: true,
        }
    }
}

/// Run the shim for `tool` (`cargo` or `rustc`) with `args`, returning the child's exit code.
///
/// Releases any acquired slot before returning so callers can safely pass the
/// returned status straight to `std::process::exit`.
pub fn run_shim(tool: &str, args: &[OsString], opts: ShimRunOptions) -> i32 {
    let mut stderr = io::stderr();
    run_shim_with(tool, args, opts, &OsProbe, &mut stderr)
}

/// Injectable version of [`run_shim`] for deterministic testing.
pub fn run_shim_with(
    tool: &str,
    args: &[OsString],
    opts: ShimRunOptions,
    probe: &dyn Probe,
    status_out: &mut dyn Write,
) -> i32 {
    let Some(real_bin) = resolve_real_binary(
        tool,
        opts.config.real_binary_for(tool),
        opts.cargo_home.as_deref(),
        opts.home_dir.as_deref(),
        &opts.path_env,
        opts.shim_dir.as_deref(),
    ) else {
        let _ = writeln!(
            status_out,
            "theuth build-slot shim: could not locate real `{tool}` on PATH"
        );
        return 127;
    };

    let already_held = opts
        .existing_slot_marker
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    let needs_slot = !already_held && is_heavy_invocation(tool, args);

    if !needs_slot {
        return run_passthrough(&real_bin, args, &opts.path_env, opts.allow_exec, status_out);
    }

    let acquire_opts = AcquireOptions {
        slots_dir: opts.slots_dir,
        config: opts.config,
        label: opts.label,
        poll_interval: opts.poll_interval,
        status_interval: opts.status_interval,
        timeout: opts.timeout,
    };
    let mut guard = match acquire_with(acquire_opts, probe, status_out) {
        Ok(g) => g,
        Err(AcquireError::StoreIo(e)) => {
            let _ = writeln!(
                status_out,
                "theuth build-slots: slot store unavailable ({e}); running without a slot"
            );
            let _ = status_out.flush();
            return run_passthrough(&real_bin, args, &opts.path_env, opts.allow_exec, status_out);
        }
        Err(AcquireError::TimedOut(msg)) => {
            let _ = writeln!(status_out, "theuth build-slot shim: timed out: {msg}");
            return 1;
        }
    };

    let mut cmd = Command::new(&real_bin);
    cmd.args(args)
        .env("PATH", &opts.path_env)
        .env(ENV_SLOT_MARKER, guard.slot_id());
    let exit_code = match cmd.status() {
        Ok(status) => status_exit_code(status),
        Err(e) => {
            let _ = writeln!(
                status_out,
                "theuth build-slot shim: failed to spawn {}: {e}",
                real_bin.display()
            );
            126
        }
    };
    guard.release();
    exit_code
}

fn run_passthrough(
    real_bin: &Path,
    args: &[OsString],
    path_env: &OsStr,
    allow_exec: bool,
    status_out: &mut dyn Write,
) -> i32 {
    let mut cmd = Command::new(real_bin);
    cmd.args(args).env("PATH", path_env);
    #[cfg(unix)]
    if allow_exec {
        use std::os::unix::process::CommandExt as _;
        let err = cmd.exec();
        let _ = writeln!(
            status_out,
            "theuth build-slot shim: failed to exec {}: {err}",
            real_bin.display()
        );
        return 126;
    }
    #[cfg(not(unix))]
    let _ = allow_exec;

    match cmd.status() {
        Ok(status) => status_exit_code(status),
        Err(e) => {
            let _ = writeln!(
                status_out,
                "theuth build-slot shim: failed to spawn {}: {e}",
                real_bin.display()
            );
            126
        }
    }
}

fn status_exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

/// Parse `/proc/meminfo` text (`MemAvailable` / `MemTotal`) into a free percentage
/// (`0..=100`). Never reads swap fields.
#[must_use]
pub fn parse_linux_meminfo_free_pct(meminfo: &str) -> Option<u8> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_ascii_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_ascii_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
        if total_kb.is_some() && avail_kb.is_some() {
            break;
        }
    }
    let total = total_kb.filter(|&t| t > 0)?;
    let avail = avail_kb?;
    let pct = (u128::from(avail) * 100) / u128::from(total);
    Some(pct.min(100) as u8)
}

/// Parse Linux `/proc/<pid>/stat` into field 22 (`starttime`, clock ticks since boot).
/// Returns `None` for zombies (`Z`) or dead (`X`/`x`) processes.
#[must_use]
pub fn parse_linux_proc_stat_starttime(stat: &str) -> Option<u64> {
    // Field 2 `(comm)` may contain spaces or parentheses; resume after the last `)`.
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // `state` is field 3 (index 0). Field 22 is index 19, i.e. 18 items after `state`.
    fields.nth(18)?.parse::<u64>().ok()
}

mod os {
    #[cfg(target_os = "macos")]
    pub fn free_memory_pct() -> Option<u8> {
        let mut level: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        // SAFETY: `kern.memorystatus_level` is NUL-terminated; `level` and `len` are valid out-params.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_level".as_ptr(),
                (&raw mut level).cast(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        Some(level.clamp(0, 100) as u8)
    }

    #[cfg(target_os = "macos")]
    pub fn process_start_time(pid: u32) -> Option<u64> {
        let Ok(pid_i32) = libc::c_int::try_from(pid) else {
            return None;
        };
        if pid_i32 <= 0 {
            return None;
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` matches `PROC_PIDTBSDINFO` with exact size.
        let n = unsafe {
            libc::proc_pidinfo(
                pid_i32,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if n == size {
            // SAFETY: kernel initialized all `size` bytes.
            let info = unsafe { info.assume_init() };
            // On macOS XNU, `SZOMB == 5`; treat unreaped zombies as dead.
            if info.pbi_status == 5 {
                return None;
            }
            return Some(
                info.pbi_start_tvsec
                    .saturating_mul(1_000_000)
                    .saturating_add(info.pbi_start_tvusec),
            );
        }
        None
    }

    #[cfg(target_os = "linux")]
    pub fn free_memory_pct() -> Option<u8> {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        super::parse_linux_meminfo_free_pct(&text)
    }

    #[cfg(target_os = "linux")]
    pub fn process_start_time(pid: u32) -> Option<u64> {
        if pid == 0 {
            return None;
        }
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        super::parse_linux_proc_stat_starttime(&text)
    }

    #[cfg(windows)]
    pub fn free_memory_pct() -> Option<u8> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        let mut stat: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        stat.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: `stat` is properly sized with `dwLength` set.
        let ok = unsafe { GlobalMemoryStatusEx(&raw mut stat) };
        if ok == 0 || stat.ullTotalPhys == 0 {
            return None;
        }
        // Physical memory only — never pagefile/swap.
        let pct = (u128::from(stat.ullAvailPhys) * 100) / u128::from(stat.ullTotalPhys);
        Some(pct.min(100) as u8)
    }

    #[cfg(windows)]
    pub fn process_start_time(pid: u32) -> Option<u64> {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        if pid == 0 {
            return None;
        }
        // SAFETY: `OpenProcess` returns null on failure, checked immediately below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        struct HandleGuard(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for HandleGuard {
            fn drop(&mut self) {
                // SAFETY: owned kernel handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
        let guard = HandleGuard(handle);

        let mut exit_code: u32 = 0;
        // SAFETY: valid handle and out-param.
        if unsafe { GetExitCodeProcess(guard.0, &raw mut exit_code) } == 0
            || exit_code != STILL_ACTIVE as u32
        {
            return None;
        }

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: valid handle and four `FILETIME` out-params.
        if unsafe {
            GetProcessTimes(
                guard.0,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        } == 0
        {
            return None;
        }
        Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    pub fn free_memory_pct() -> Option<u8> {
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    pub fn process_start_time(pid: u32) -> Option<u64> {
        #[cfg(unix)]
        {
            let Ok(pid_i32) = libc::c_int::try_from(pid) else {
                return None;
            };
            // SAFETY: signal 0 checks process existence only.
            (unsafe { libc::kill(pid_i32, 0) } == 0).then_some(0)
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    struct MockProbe {
        free_pct: Arc<AtomicU8>,
    }

    impl MockProbe {
        fn new(pct: u8) -> (Self, Arc<AtomicU8>) {
            let atom = Arc::new(AtomicU8::new(pct));
            (
                Self {
                    free_pct: Arc::clone(&atom),
                },
                atom,
            )
        }
    }

    impl Probe for MockProbe {
        fn free_memory_pct(&self) -> Option<u8> {
            Some(self.free_pct.load(Ordering::SeqCst))
        }

        fn process_start_time(&self, pid: u32) -> Option<u64> {
            OsProbe.process_start_time(pid)
        }
    }

    #[cfg(unix)]
    fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn parse_linux_meminfo_ignores_swap_and_computes_pct() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         1000000 kB
MemAvailable:    4096000 kB
SwapTotal:      16384000 kB
SwapFree:              0 kB
";
        assert_eq!(parse_linux_meminfo_free_pct(sample), Some(25));
    }

    #[test]
    fn parse_linux_proc_stat_handles_spaces_parens_and_zombies() {
        let alive =
            "4242 (cargo (build) 1) R 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654321 20";
        assert_eq!(parse_linux_proc_stat_starttime(alive), Some(987654321));
        let zombie = "4242 (cargo) Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654321 20";
        assert_eq!(parse_linux_proc_stat_starttime(zombie), None);
    }

    #[test]
    fn heavy_and_light_classification() {
        let args = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
        for heavy in [
            &["build"][..],
            &["test", "-p", "platform"][..],
            &["check"][..],
            &["clippy", "--tests"][..],
            &["run"][..],
            &["nextest", "run"][..],
            &["bench"][..],
            &["+nightly", "--locked", "-C", "/tmp", "build"][..],
            &["--color", "always", "check"][..],
        ] {
            assert!(
                is_heavy_invocation("cargo", &args(heavy)),
                "expected heavy: {heavy:?}"
            );
        }
        for light in [
            &[][..],
            &["fmt"][..],
            &["metadata", "--no-deps"][..],
            &["--version"][..],
            &["-V"][..],
            &["locate-project"][..],
            &["tree"][..],
            &["--help"][..],
            &["+nightly", "--version"][..],
        ] {
            assert!(
                !is_heavy_invocation("cargo", &args(light)),
                "expected light: {light:?}"
            );
        }
        assert!(is_heavy_invocation("rustc", &args(&["src/main.rs"])));
        assert!(!is_heavy_invocation("rustc", &args(&["--version"])));
        assert!(!is_heavy_invocation("rustc", &args(&["-vV"])));
        assert!(!is_heavy_invocation("rustc", &args(&["--print", "cfg"])));
    }

    #[test]
    fn n_plus_one_acquirers_run_at_most_n_and_rest_print_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        let real_bin_dir = tmp.path().join("real-bin");
        let shim_bin_dir = tmp.path().join("shim-bin");
        let count_dir = tmp.path().join("counts");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        std::fs::create_dir_all(&shim_bin_dir).unwrap();
        std::fs::create_dir_all(&count_dir).unwrap();

        #[cfg(unix)]
        {
            write_executable(
                &real_bin_dir,
                "cargo",
                &format!(
                    "tag=\"{dir}/active.$2\"\n\
                     mkdir \"$tag\"\n\
                     sleep 0.12\n\
                     ls -1d \"{dir}\"/active.* 2>/dev/null | wc -l > \"{dir}/peak.$2\"\n\
                     sleep 0.18\n\
                     rmdir \"$tag\"",
                    dir = count_dir.display()
                ),
            );
        }

        let base_path = format!("{}:/usr/bin:/bin", real_bin_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_bin_dir));
        let (probe, _) = MockProbe::new(80);
        let probe = Arc::new(probe);
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let outputs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let mut handles = Vec::new();
        for idx in 0..4 {
            let slots_dir = slots_dir.clone();
            let shim_bin_dir = shim_bin_dir.clone();
            let path_env = path_env.clone();
            let probe = Arc::clone(&probe);
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            let max_seen = Arc::clone(&max_seen);
            let outputs = Arc::clone(&outputs);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut buf = Vec::new();
                #[cfg(unix)]
                {
                    let code = run_shim_with(
                        "cargo",
                        &[OsString::from("build"), OsString::from(idx.to_string())],
                        ShimRunOptions {
                            slots_dir,
                            shim_dir: Some(shim_bin_dir),
                            path_env,
                            cargo_home: None,
                            home_dir: None,
                            existing_slot_marker: None,
                            config: BuildsConfig {
                                max_concurrent: 3,
                                min_free_memory_pct: 20,
                                ..BuildsConfig::default()
                            },
                            label: format!("sess-{idx}"),
                            poll_interval: Duration::from_millis(20),
                            status_interval: Duration::from_secs(30),
                            timeout: Some(Duration::from_secs(10)),
                            allow_exec: false,
                        },
                        probe.as_ref(),
                        &mut buf,
                    );
                    assert_eq!(
                        code,
                        0,
                        "fake cargo failed: {}",
                        String::from_utf8_lossy(&buf)
                    );
                    let _ = (&active, &max_seen);
                }
                #[cfg(not(unix))]
                {
                    let _ = (&shim_bin_dir, &path_env);
                    let opts = AcquireOptions {
                        slots_dir,
                        config: BuildsConfig {
                            max_concurrent: 3,
                            min_free_memory_pct: 20,
                            ..BuildsConfig::default()
                        },
                        label: format!("sess-{idx}"),
                        poll_interval: Duration::from_millis(20),
                        status_interval: Duration::from_secs(30),
                        timeout: Some(Duration::from_secs(10)),
                    };
                    let _guard = acquire_with(opts, probe.as_ref(), &mut buf).unwrap();
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(cur, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(250));
                    active.fetch_sub(1, Ordering::SeqCst);
                }
                outputs
                    .lock()
                    .unwrap()
                    .push(String::from_utf8(buf).unwrap());
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        #[cfg(unix)]
        {
            let mut peak = 0usize;
            for idx in 0..4 {
                let n: usize = std::fs::read_to_string(count_dir.join(format!("peak.{idx}")))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                peak = peak.max(n);
            }
            assert!(peak <= 3, "max concurrency exceeded 3: {peak}");
            assert_eq!(
                peak, 3,
                "expected 3 concurrent holders, observed peak {peak}"
            );
        }
        #[cfg(not(unix))]
        {
            assert!(
                max_seen.load(Ordering::SeqCst) <= 3,
                "max concurrency exceeded 3: {}",
                max_seen.load(Ordering::SeqCst)
            );
        }
        let outs = outputs.lock().unwrap();
        assert!(
            outs.iter()
                .any(|s| s.contains("waiting for a build slot") && s.contains("held by:")),
            "expected at least one waiter to print waiting message; got: {outs:?}"
        );
    }

    #[test]
    fn ten_concurrent_from_distinct_sessions_run_at_most_three() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        let real_bin_dir = tmp.path().join("real-bin");
        let shim_bin_dir = tmp.path().join("shim-bin");
        let count_dir = tmp.path().join("counts");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        std::fs::create_dir_all(&shim_bin_dir).unwrap();
        std::fs::create_dir_all(&count_dir).unwrap();

        #[cfg(unix)]
        {
            write_executable(
                &real_bin_dir,
                "cargo",
                &format!(
                    "tag=\"{dir}/active.$2\"\n\
                     mkdir \"$tag\"\n\
                     sleep 0.05\n\
                     ls -1d \"{dir}\"/active.* 2>/dev/null | wc -l > \"{dir}/peak.$2\"\n\
                     sleep 0.07\n\
                     rmdir \"$tag\"",
                    dir = count_dir.display()
                ),
            );
        }

        let base_path = format!("{}:/usr/bin:/bin", real_bin_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_bin_dir));
        let (probe, _) = MockProbe::new(80);
        let probe = Arc::new(probe);
        let barrier = Arc::new(std::sync::Barrier::new(10));
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for idx in 0..10 {
            let slots_dir = slots_dir.clone();
            let shim_bin_dir = shim_bin_dir.clone();
            let path_env = path_env.clone();
            let probe = Arc::clone(&probe);
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            let max_seen = Arc::clone(&max_seen);
            let completed = Arc::clone(&completed);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut buf = Vec::new();
                #[cfg(unix)]
                {
                    let code = run_shim_with(
                        "cargo",
                        &[OsString::from("test"), OsString::from(idx.to_string())],
                        ShimRunOptions {
                            slots_dir,
                            shim_dir: Some(shim_bin_dir),
                            path_env,
                            cargo_home: None,
                            home_dir: None,
                            existing_slot_marker: None,
                            config: BuildsConfig {
                                max_concurrent: 3,
                                min_free_memory_pct: 20,
                                ..BuildsConfig::default()
                            },
                            label: format!("session-{idx}"),
                            poll_interval: Duration::from_millis(15),
                            status_interval: Duration::from_secs(30),
                            timeout: Some(Duration::from_secs(15)),
                            allow_exec: false,
                        },
                        probe.as_ref(),
                        &mut buf,
                    );
                    assert_eq!(
                        code,
                        0,
                        "fake cargo failed: {}",
                        String::from_utf8_lossy(&buf)
                    );
                    let _ = (&active, &max_seen);
                }
                #[cfg(not(unix))]
                {
                    let _ = (&shim_bin_dir, &path_env);
                    let opts = AcquireOptions {
                        slots_dir,
                        config: BuildsConfig {
                            max_concurrent: 3,
                            min_free_memory_pct: 20,
                            ..BuildsConfig::default()
                        },
                        label: format!("session-{idx}"),
                        poll_interval: Duration::from_millis(15),
                        status_interval: Duration::from_secs(30),
                        timeout: Some(Duration::from_secs(15)),
                    };
                    let _guard = acquire_with(opts, probe.as_ref(), &mut buf).unwrap();
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(cur, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(80));
                    active.fetch_sub(1, Ordering::SeqCst);
                }
                completed.fetch_add(1, Ordering::SeqCst);
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(completed.load(Ordering::SeqCst), 10);
        #[cfg(unix)]
        {
            let mut peak = 0usize;
            for idx in 0..10 {
                let n: usize = std::fs::read_to_string(count_dir.join(format!("peak.{idx}")))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                peak = peak.max(n);
            }
            assert!(peak <= 3, "peak concurrency was {peak}, expected <= 3");
            assert!(peak >= 2, "expected concurrent execution, peak was {peak}");
        }
        #[cfg(not(unix))]
        {
            let peak = max_seen.load(Ordering::SeqCst);
            assert!(peak <= 3, "peak concurrency was {peak}, expected <= 3");
            assert!(peak >= 2, "expected concurrent execution, peak was {peak}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn sigkilled_holder_frees_its_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        std::fs::create_dir_all(&slots_dir).unwrap();

        // Spawn a real child process that acts as the live holder of slot 0.
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let child_pid = child.id();
        let child_start = OsProbe
            .process_start_time(child_pid)
            .expect("live child must report start time");

        let seeded = SlotState {
            holders: vec![SlotHolder {
                slot: 0,
                token: format!("{child_pid}-seed"),
                pid: child_pid,
                start_time: child_start,
                label: "doomed-holder".to_owned(),
                acquired_at_ms: now_ms(),
            }],
            waiters: Vec::new(),
        };
        save_state(&slots_dir, &seeded).unwrap();

        let (probe, _) = MockProbe::new(80);
        let probe = Arc::new(probe);

        let waiter_slots = slots_dir.clone();
        let waiter_probe = Arc::clone(&probe);
        let waiter = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let opts = AcquireOptions {
                slots_dir: waiter_slots,
                config: BuildsConfig {
                    max_concurrent: 1,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "next-waiter".to_owned(),
                poll_interval: Duration::from_millis(25),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(5)),
            };
            let guard = acquire_with(opts, waiter_probe.as_ref(), &mut buf).unwrap();
            let out = String::from_utf8(buf).unwrap();
            drop(guard);
            out
        });

        // Wait until the waiter has enqueued against the live holder.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while load_state(&slots_dir).waiters.is_empty() && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !load_state(&slots_dir).waiters.is_empty(),
            "waiter should be queued before SIGKILL"
        );

        // SIGKILL the holder mid-hold (never releases cleanly).
        // SAFETY: `child_pid` is a child process spawned by this test.
        let rc = unsafe { libc::kill(child_pid as libc::c_int, libc::SIGKILL) };
        assert_eq!(rc, 0, "SIGKILL failed");
        let _ = child.wait();

        let waiter_stderr = waiter.join().unwrap();
        assert!(
            waiter_stderr.contains("waiting for a build slot")
                && waiter_stderr.contains("doomed-holder"),
            "waiter should have waited on doomed-holder before reaping: {waiter_stderr}"
        );
    }

    #[test]
    fn pid_reuse_is_detected_by_start_time() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        std::fs::create_dir_all(&slots_dir).unwrap();

        let live_pid = std::process::id();
        let real_start = OsProbe
            .process_start_time(live_pid)
            .expect("current process must have start time");
        let wrong_start = real_start.wrapping_add(123_456);

        let seeded = SlotState {
            holders: vec![SlotHolder {
                slot: 0,
                token: "reused-pid-token".to_owned(),
                pid: live_pid,
                start_time: wrong_start,
                label: "stale-reused-pid".to_owned(),
                acquired_at_ms: now_ms(),
            }],
            waiters: Vec::new(),
        };
        save_state(&slots_dir, &seeded).unwrap();

        let (probe, _) = MockProbe::new(80);
        let mut buf = Vec::new();
        let opts = AcquireOptions {
            slots_dir: slots_dir.clone(),
            config: BuildsConfig {
                max_concurrent: 1,
                min_free_memory_pct: 20,
                ..BuildsConfig::default()
            },
            label: "new-acquirer".to_owned(),
            poll_interval: Duration::from_millis(20),
            status_interval: Duration::from_secs(30),
            timeout: Some(Duration::from_secs(2)),
        };
        let guard = acquire_with(opts, &probe, &mut buf)
            .expect("reused PID with wrong start time must be reaped immediately");
        assert_eq!(guard.slot(), 0);
        let out = String::from_utf8(buf).unwrap();
        assert!(
            out.is_empty(),
            "stale reused PID should be reaped without waiting; got: {out}"
        );
    }

    #[test]
    fn memory_gate_holds_new_starts_and_releases_on_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        let (probe, free_pct) = MockProbe::new(10);
        let probe = Arc::new(probe);

        let acquired = Arc::new(AtomicUsize::new(0));
        let acquired_flag = Arc::clone(&acquired);
        let waiter_probe = Arc::clone(&probe);
        let waiter_slots = slots_dir.clone();

        let handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let opts = AcquireOptions {
                slots_dir: waiter_slots,
                config: BuildsConfig {
                    max_concurrent: 3,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "mem-gated".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(5)),
            };
            let guard = acquire_with(opts, waiter_probe.as_ref(), &mut buf).unwrap();
            acquired_flag.store(1, Ordering::SeqCst);
            drop(guard);
            String::from_utf8(buf).unwrap()
        });

        // While free memory is 10% (< 20%), wait until queued and verify slot is NOT granted.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while load_state(&slots_dir).waiters.is_empty() && Instant::now() < wait_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(
            acquired.load(Ordering::SeqCst),
            0,
            "slot must not be granted while free memory is 10% < 20%"
        );

        // Recover memory to 50%; acquirer must now proceed.
        free_pct.store(50, Ordering::SeqCst);
        let stderr = handle.join().unwrap();
        assert_eq!(acquired.load(Ordering::SeqCst), 1);
        assert!(
            stderr.contains("waiting for a build slot (memory: 10% free < 20%)"),
            "expected memory waiting message, got: {stderr}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn nested_cargo_inherits_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        let real_bin_dir = tmp.path().join("real-bin");
        let shim_bin_dir = tmp.path().join("shim-bin");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        std::fs::create_dir_all(&shim_bin_dir).unwrap();

        let marker_out = tmp.path().join("marker.txt");
        write_executable(
            &real_bin_dir,
            "cargo",
            &format!(
                "printf '%s' \"${ENV_SLOT_MARKER}\" > '{}'",
                marker_out.display()
            ),
        );

        let base_path = format!("{}:/usr/bin:/bin", real_bin_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_bin_dir));
        let (probe, _) = MockProbe::new(80);

        // Verify outer `run_shim_with` sets `THEUTH_BUILD_SLOT` in the spawned real binary's env.
        let mut first_buf = Vec::new();
        let first_code = run_shim_with(
            "cargo",
            &[OsString::from("build")],
            ShimRunOptions {
                slots_dir: slots_dir.clone(),
                shim_dir: Some(shim_bin_dir.clone()),
                path_env: path_env.clone(),
                cargo_home: None,
                home_dir: None,
                existing_slot_marker: None,
                config: BuildsConfig {
                    max_concurrent: 1,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "outer-shim".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
                allow_exec: false,
            },
            &probe,
            &mut first_buf,
        );
        assert_eq!(first_code, 0);
        let propagated_marker = std::fs::read_to_string(&marker_out).unwrap();
        assert!(
            propagated_marker.starts_with("slot-0-"),
            "outer shim must export {ENV_SLOT_MARKER} to real cargo; got: {propagated_marker:?}"
        );

        // Outer holder occupies the ONLY slot (max_concurrent = 1).
        let mut outer_buf = Vec::new();
        let outer = acquire_with(
            AcquireOptions {
                slots_dir: slots_dir.clone(),
                config: BuildsConfig {
                    max_concurrent: 1,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "outer-holder".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
            },
            &probe,
            &mut outer_buf,
        )
        .unwrap();

        // Nested invocation sees `THEUTH_BUILD_SLOT` set by the outer holder:
        // must pass through immediately without deadlocking or taking a second slot.
        let mut inner_buf = Vec::new();
        let code = run_shim_with(
            "cargo",
            &[OsString::from("build")],
            ShimRunOptions {
                slots_dir: slots_dir.clone(),
                shim_dir: Some(shim_bin_dir),
                path_env,
                cargo_home: None,
                home_dir: None,
                existing_slot_marker: Some(outer.slot_id()),
                config: BuildsConfig {
                    max_concurrent: 1,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "inner-nested".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_millis(300)),
                allow_exec: false,
            },
            &probe,
            &mut inner_buf,
        );
        assert_eq!(
            code,
            0,
            "nested cargo failed: {}",
            String::from_utf8_lossy(&inner_buf)
        );
        assert!(
            inner_buf.is_empty(),
            "nested cargo must not wait: {}",
            String::from_utf8_lossy(&inner_buf)
        );
        let state = load_state(&slots_dir);
        assert_eq!(
            state.holders.len(),
            1,
            "nested cargo must not take a second slot"
        );
        drop(outer);
    }

    #[cfg(unix)]
    #[test]
    fn light_subcommands_take_no_slot() {
        let tmp = tempfile::tempdir().unwrap();
        let slots_dir = tmp.path().join("slots");
        let real_bin_dir = tmp.path().join("real-bin");
        let shim_bin_dir = tmp.path().join("shim-bin");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        std::fs::create_dir_all(&shim_bin_dir).unwrap();

        let log_file = tmp.path().join("light.log");
        write_executable(
            &real_bin_dir,
            "cargo",
            &format!("echo \"$*\" >> '{}'", log_file.display()),
        );

        let base_path = format!("{}:/usr/bin:/bin", real_bin_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_bin_dir));
        let (probe, _) = MockProbe::new(80);

        // Hold the ONLY slot (max_concurrent = 1).
        let mut hold_buf = Vec::new();
        let _held = acquire_with(
            AcquireOptions {
                slots_dir: slots_dir.clone(),
                config: BuildsConfig {
                    max_concurrent: 1,
                    min_free_memory_pct: 20,
                    ..BuildsConfig::default()
                },
                label: "busy-holder".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
            },
            &probe,
            &mut hold_buf,
        )
        .unwrap();

        for sub in [&["fmt"][..], &["metadata"][..], &["--version"][..]] {
            let mut out = Vec::new();
            let code = run_shim_with(
                "cargo",
                &sub.iter().map(OsString::from).collect::<Vec<_>>(),
                ShimRunOptions {
                    slots_dir: slots_dir.clone(),
                    shim_dir: Some(shim_bin_dir.clone()),
                    path_env: path_env.clone(),
                    cargo_home: None,
                    home_dir: None,
                    existing_slot_marker: None,
                    config: BuildsConfig {
                        max_concurrent: 1,
                        min_free_memory_pct: 20,
                        ..BuildsConfig::default()
                    },
                    label: "light-caller".to_owned(),
                    poll_interval: Duration::from_millis(20),
                    status_interval: Duration::from_secs(30),
                    timeout: Some(Duration::from_millis(200)),
                    allow_exec: false,
                },
                &probe,
                &mut out,
            );
            assert_eq!(code, 0, "light subcommand {sub:?} failed");
            assert!(
                out.is_empty(),
                "light subcommand {sub:?} should not wait: {}",
                String::from_utf8_lossy(&out)
            );
        }

        let logged = std::fs::read_to_string(&log_file).unwrap();
        assert!(logged.contains("fmt"));
        assert!(logged.contains("metadata"));
        assert!(logged.contains("--version"));
    }

    #[cfg(unix)]
    #[test]
    fn find_real_binary_skips_shim_dir_and_marker_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let real_dir = tmp.path().join("real");
        let theuth_dir = tmp.path().join("theuth");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(&theuth_dir).unwrap();

        let fake_theuth = write_executable(&theuth_dir, "t", "exit 0");
        let installed_shim_dir = install_shims(&data_dir, &fake_theuth).unwrap();
        let real_cargo = write_executable(&real_dir, "cargo", "echo real");

        let path_env = OsString::from(prepend_shim_dir(
            Some(&real_dir.to_string_lossy()),
            &installed_shim_dir,
        ));
        // Even without passing shim_dir, the SHIM_MARKER guard prevents recursion.
        assert_eq!(
            find_real_binary("cargo", &path_env, Some(&installed_shim_dir)),
            Some(real_cargo.clone())
        );
        assert_eq!(find_real_binary("cargo", &path_env, None), Some(real_cargo));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn os_probe_reports_live_memory_and_process_start_time() {
        let pct = OsProbe.free_memory_pct();
        assert!(pct.is_some_and(|p| p <= 100), "got {pct:?}");
        let start = OsProbe.process_start_time(std::process::id());
        assert!(start.is_some_and(|t| t > 0), "got {start:?}");
    }

    #[cfg(unix)]
    #[test]
    fn slot_store_io_error_fails_open_with_warning_and_passes_exit_code() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let real_bin_dir = tmp.path().join("real-bin");
        let shim_bin_dir = tmp.path().join("shim-bin");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        std::fs::create_dir_all(&shim_bin_dir).unwrap();

        let ran_file = tmp.path().join("ran.log");
        write_executable(
            &real_bin_dir,
            "cargo",
            &format!(
                "echo \"$*\" >> '{}'\nexit \"${{2:-0}}\"",
                ran_file.display()
            ),
        );

        let base_path = format!("{}:/usr/bin:/bin", real_bin_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_bin_dir));
        let (probe, _) = MockProbe::new(80);

        // Case 1: unwritable slots dir (chmod 0500) still runs fake heavy cargo with rc 0.
        let readonly_slots = tmp.path().join("readonly-slots");
        std::fs::create_dir_all(&readonly_slots).unwrap();
        std::fs::set_permissions(&readonly_slots, std::fs::Permissions::from_mode(0o500)).unwrap();

        let mut out = Vec::new();
        let code = run_shim_with(
            "cargo",
            &[OsString::from("build")],
            ShimRunOptions {
                slots_dir: readonly_slots.clone(),
                shim_dir: Some(shim_bin_dir.clone()),
                path_env: path_env.clone(),
                cargo_home: None,
                home_dir: None,
                existing_slot_marker: None,
                config: BuildsConfig::default(),
                label: "fail-open-chmod".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
                allow_exec: false,
            },
            &probe,
            &mut out,
        );
        // Restore permissions before assertions so tempdir cleanup always succeeds.
        let _ = std::fs::set_permissions(&readonly_slots, std::fs::Permissions::from_mode(0o700));

        let stderr = String::from_utf8(out).unwrap();
        assert_eq!(
            code, 0,
            "expected rc 0 on unwritable slots dir; stderr: {stderr}"
        );
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(
            lines.len(),
            1,
            "expected exactly one warning line, got: {lines:?}"
        );
        assert!(
            lines[0].starts_with("theuth build-slots: slot store unavailable (")
                && lines[0].ends_with("); running without a slot"),
            "unexpected warning format: {:?}",
            lines[0]
        );
        assert!(
            std::fs::read_to_string(&ran_file)
                .unwrap()
                .contains("build"),
            "fake cargo should have executed"
        );

        // Case 2: file where slots dir should be fails open and passes child exit code through.
        let file_slots = tmp.path().join("slots-is-a-file");
        std::fs::write(&file_slots, b"not a directory").unwrap();

        let mut out2 = Vec::new();
        let code2 = run_shim_with(
            "cargo",
            &[OsString::from("build"), OsString::from("42")],
            ShimRunOptions {
                slots_dir: file_slots,
                shim_dir: Some(shim_bin_dir),
                path_env,
                cargo_home: None,
                home_dir: None,
                existing_slot_marker: None,
                config: BuildsConfig::default(),
                label: "fail-open-file".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
                allow_exec: false,
            },
            &probe,
            &mut out2,
        );
        let stderr2 = String::from_utf8(out2).unwrap();
        assert_eq!(
            code2, 42,
            "expected child exit code 42 passthrough; stderr: {stderr2}"
        );
        let lines2: Vec<&str> = stderr2.lines().collect();
        assert_eq!(
            lines2.len(),
            1,
            "expected exactly one warning line, got: {lines2:?}"
        );
        assert!(
            lines2[0].starts_with("theuth build-slots: slot store unavailable (")
                && lines2[0].ends_with("); running without a slot"),
            "unexpected warning format: {:?}",
            lines2[0]
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_cargo_resolution_prefers_config_then_cargo_home_then_home_then_path() {
        let tmp = tempfile::tempdir().unwrap();
        let shim_dir = tmp.path().join("shim");
        let mbx_dir = tmp.path().join("mbx").join("bin");
        let cargo_home = tmp.path().join("cargo-home");
        let cargo_home_bin = cargo_home.join("bin");
        let fake_home = tmp.path().join("home");
        let home_cargo_bin = fake_home.join(".cargo").join("bin");
        let custom_dir = tmp.path().join("custom");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::create_dir_all(&mbx_dir).unwrap();
        std::fs::create_dir_all(&cargo_home_bin).unwrap();
        std::fs::create_dir_all(&home_cargo_bin).unwrap();
        std::fs::create_dir_all(&custom_dir).unwrap();

        let ran_file = tmp.path().join("ran.txt");
        let mbx_cargo = write_executable(
            &mbx_dir,
            "cargo",
            &format!("printf 'mbx' > '{}'", ran_file.display()),
        );
        let cargo_home_cargo = write_executable(
            &cargo_home_bin,
            "cargo",
            &format!("printf 'cargo_home' > '{}'", ran_file.display()),
        );
        let cargo_home_rustc = write_executable(&cargo_home_bin, "rustc", "echo cargo-home-rustc");
        let home_cargo = write_executable(
            &home_cargo_bin,
            "cargo",
            &format!("printf 'home' > '{}'", ran_file.display()),
        );
        let configured_cargo = write_executable(
            &custom_dir,
            "cargo",
            &format!("printf 'configured' > '{}'", ran_file.display()),
        );
        let configured_rustc = write_executable(&custom_dir, "rustc", "echo configured-rustc");

        let base_path = format!("{}:/usr/bin:/bin", mbx_dir.display());
        let path_env = OsString::from(prepend_shim_dir(Some(&base_path), &shim_dir));

        // 1. Temp PATH has fake mbx first, temp CARGO_HOME has bin/cargo: CARGO_HOME wins.
        assert_eq!(
            resolve_real_binary(
                "cargo",
                None,
                Some(&cargo_home),
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(cargo_home_cargo.clone())
        );
        assert_eq!(
            resolve_real_binary(
                "rustc",
                None,
                Some(&cargo_home),
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(cargo_home_rustc)
        );

        // 2. Configured builds.real_cargo / builds.real_rustc wins over CARGO_HOME, HOME, and PATH.
        assert_eq!(
            resolve_real_binary(
                "cargo",
                Some(&configured_cargo),
                Some(&cargo_home),
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(configured_cargo.clone())
        );
        assert_eq!(
            resolve_real_binary(
                "rustc",
                Some(&configured_rustc),
                Some(&cargo_home),
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(configured_rustc)
        );

        // 3. Non-executable / missing configured key falls through to $CARGO_HOME/bin/cargo.
        let non_exec = custom_dir.join("not-exec-cargo");
        std::fs::write(&non_exec, b"#!/bin/sh\nexit 0\n").unwrap();
        assert_eq!(
            resolve_real_binary(
                "cargo",
                Some(&non_exec),
                Some(&cargo_home),
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(cargo_home_cargo)
        );

        // 4. Without configured key or CARGO_HOME, ~/.cargo/bin/cargo beats fake mbx on PATH.
        assert_eq!(
            resolve_real_binary(
                "cargo",
                None,
                None,
                Some(&fake_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(home_cargo)
        );

        // 5. With neither configured key, CARGO_HOME, nor ~/.cargo/bin present, PATH walk is unchanged.
        let empty_home = tmp.path().join("empty-home");
        std::fs::create_dir_all(&empty_home).unwrap();
        assert_eq!(
            resolve_real_binary(
                "cargo",
                None,
                None,
                Some(&empty_home),
                &path_env,
                Some(&shim_dir),
            ),
            Some(mbx_cargo)
        );

        // 6. End-to-end through run_shim_with: CARGO_HOME runs instead of mbx, and configured key wins.
        let slots_dir = tmp.path().join("slots");
        let (probe, _) = MockProbe::new(80);
        let mut out = Vec::new();
        let rc = run_shim_with(
            "cargo",
            &[OsString::from("--version")],
            ShimRunOptions {
                slots_dir: slots_dir.clone(),
                shim_dir: Some(shim_dir.clone()),
                path_env: path_env.clone(),
                cargo_home: Some(cargo_home.clone()),
                home_dir: Some(fake_home.clone()),
                existing_slot_marker: None,
                config: BuildsConfig::default(),
                label: "resolve-cargo-home".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
                allow_exec: false,
            },
            &probe,
            &mut out,
        );
        assert_eq!(rc, 0, "stderr: {}", String::from_utf8_lossy(&out));
        assert_eq!(std::fs::read_to_string(&ran_file).unwrap(), "cargo_home");

        let mut out2 = Vec::new();
        let rc2 = run_shim_with(
            "cargo",
            &[OsString::from("--version")],
            ShimRunOptions {
                slots_dir,
                shim_dir: Some(shim_dir),
                path_env,
                cargo_home: Some(cargo_home),
                home_dir: Some(fake_home),
                existing_slot_marker: None,
                config: BuildsConfig {
                    real_cargo: Some(configured_cargo),
                    ..BuildsConfig::default()
                },
                label: "resolve-configured".to_owned(),
                poll_interval: Duration::from_millis(20),
                status_interval: Duration::from_secs(30),
                timeout: Some(Duration::from_secs(2)),
                allow_exec: false,
            },
            &probe,
            &mut out2,
        );
        assert_eq!(rc2, 0, "stderr: {}", String::from_utf8_lossy(&out2));
        assert_eq!(std::fs::read_to_string(&ran_file).unwrap(), "configured");
    }
}
