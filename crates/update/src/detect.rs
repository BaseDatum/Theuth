//! Pure install-kind detection and updateability evaluation.
//!
//! Detection inspects how the *running* binary was installed (`current_exe`,
//! bundle/cellar/container/cloud-node/sandbox-VM markers, environment variables,
//! and filesystem writability) via an injectable [`InstallProbe`]. Host names
//! are never consulted.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::UpdateConfig;

/// How the running engine binary was installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    /// macOS `.app` desktop bundle (`<App>.app/Contents/MacOS/...`).
    MacosApp,
    /// Homebrew / tap CLI formula (`/Cellar/theuth/...` or Homebrew prefix).
    HomebrewCli,
    /// Windows binary installation (`.exe`).
    Windows,
    /// Linux or standalone Unix headless CLI binary.
    LinuxHeadless,
    /// Native cloud node provisioned by `cloudnodes` (`vm-cloud-init.sh`).
    CloudNode,
    /// Microsandbox VM guest (`/var/lib/theuth-vm/bootstrapped` or VM marker).
    SandboxVm,
    /// Containerized engine (Docker, Podman, Kubernetes, Fly.io).
    Container,
}

impl InstallKind {
    /// Canonical `snake_case` identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacosApp => "macos_app",
            Self::HomebrewCli => "homebrew_cli",
            Self::Windows => "windows",
            Self::LinuxHeadless => "linux_headless",
            Self::CloudNode => "cloud_node",
            Self::SandboxVm => "sandbox_vm",
            Self::Container => "container",
        }
    }
}

impl std::fmt::Display for InstallKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Injectable environment probe for pure, unit-testable install-kind detection
/// and updateability evaluation.
pub trait InstallProbe: Send + Sync {
    /// Target OS (`std::env::consts::OS`, e.g. `"macos"`, `"linux"`, `"windows"`).
    fn os(&self) -> &str;
    /// Target CPU architecture (`std::env::consts::ARCH`, e.g. `"aarch64"`, `"x86_64"`).
    fn arch(&self) -> &str;
    /// Path to the currently running executable (canonicalized when available).
    fn current_exe(&self) -> Option<PathBuf>;
    /// Lookup an environment variable.
    fn env(&self, key: &str) -> Option<String>;
    /// Whether `path` exists on disk.
    fn path_exists(&self, path: &Path) -> bool;
    /// Read a small UTF-8 file (e.g. `/proc/1/cgroup`), returning `None` on failure.
    fn read_to_string(&self, path: &Path) -> Option<String>;
    /// Whether the current user can create/replace files in `dir` without sudo.
    fn dir_writable(&self, dir: &Path) -> bool;
    /// Whether the process runs under a service manager (launchd/systemd) that restarts on exit 75.
    fn service_managed(&self) -> bool;
    /// Whether the desktop Tauri host's local update endpoint (`<data_dir>/desktop-update.json`)
    /// is alive and reachable for delegating desktop app updates.
    fn desktop_host_alive(&self) -> bool;
}

/// Live host implementation of [`InstallProbe`].
#[derive(Clone, Debug, Default)]
pub struct SystemInstallProbe {
    data_dir: Option<PathBuf>,
}

impl SystemInstallProbe {
    /// Construct a probe that looks up `<data_dir>/desktop-update.json` in `data_dir`.
    pub fn with_data_dir(data_dir: PathBuf) -> Self {
        Self {
            data_dir: Some(data_dir),
        }
    }
}

impl InstallProbe for SystemInstallProbe {
    fn os(&self) -> &str {
        std::env::consts::OS
    }

    fn arch(&self) -> &str {
        std::env::consts::ARCH
    }

    fn current_exe(&self) -> Option<PathBuf> {
        let raw = std::env::current_exe().ok()?;
        Some(raw.canonicalize().unwrap_or(raw))
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn read_to_string(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        platform::files::writable(dir)
    }

    fn service_managed(&self) -> bool {
        platform::service::managed()
    }

    fn desktop_host_alive(&self) -> bool {
        let dir = self
            .data_dir
            .clone()
            .unwrap_or_else(platform::env::data_dir);
        crate::installer::discover_desktop_host(&dir).is_some()
    }
}

/// Pure in-memory [`InstallProbe`] for deterministic unit and integration tests.
#[derive(Clone, Debug)]
pub struct MockInstallProbe {
    /// Simulated OS name (`"macos"`, `"linux"`, `"windows"`).
    pub os: String,
    /// Simulated CPU architecture (`"aarch64"`, `"x86_64"`).
    pub arch: String,
    /// Simulated running executable path.
    pub exe: Option<PathBuf>,
    /// Simulated environment variables.
    pub env: HashMap<String, String>,
    /// Virtual paths reported as existing.
    pub paths: HashSet<PathBuf>,
    /// Virtual UTF-8 file contents (e.g. `/proc/1/cgroup`).
    pub files: HashMap<PathBuf, String>,
    /// Virtual directories reported as writable without elevation.
    pub writable_dirs: HashSet<PathBuf>,
    /// Whether the process runs under a service manager (launchd/systemd).
    pub managed: bool,
    /// Whether a live desktop Tauri host update endpoint is available.
    pub desktop_host: bool,
}

impl Default for MockInstallProbe {
    fn default() -> Self {
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            exe: Some(PathBuf::from("/usr/local/bin/t")),
            env: HashMap::new(),
            paths: HashSet::new(),
            files: HashMap::new(),
            writable_dirs: HashSet::from([PathBuf::from("/usr/local/bin")]),
            managed: true,
            desktop_host: false,
        }
    }
}

impl MockInstallProbe {
    /// Builder for a Linux headless standalone binary.
    pub fn linux_headless(exe: impl Into<PathBuf>, writable: bool, managed: bool) -> Self {
        let exe = exe.into();
        let mut writable_dirs = HashSet::new();
        if writable && let Some(parent) = exe.parent() {
            writable_dirs.insert(parent.to_path_buf());
        }
        Self {
            os: "linux".into(),
            arch: "x86_64".into(),
            exe: Some(exe),
            env: HashMap::new(),
            paths: HashSet::new(),
            files: HashMap::new(),
            writable_dirs,
            managed,
            desktop_host: false,
        }
    }

    /// Builder for a macOS `.app` desktop bundle.
    pub fn macos_app(bundle: impl Into<PathBuf>, writable: bool) -> Self {
        let bundle = bundle.into();
        let exe = bundle.join("Contents/MacOS/t");
        let mut writable_dirs = HashSet::new();
        if writable {
            writable_dirs.insert(bundle.clone());
            if let Some(parent) = bundle.parent() {
                writable_dirs.insert(parent.to_path_buf());
            }
            if let Some(parent) = exe.parent() {
                writable_dirs.insert(parent.to_path_buf());
            }
        }
        Self {
            os: "macos".into(),
            arch: "aarch64".into(),
            exe: Some(exe),
            env: HashMap::new(),
            paths: HashSet::new(),
            files: HashMap::new(),
            writable_dirs,
            managed: false,
            desktop_host: true,
        }
    }

    /// Builder for a Homebrew / tap CLI install.
    pub fn homebrew_cli(exe: impl Into<PathBuf>, writable: bool, managed: bool) -> Self {
        let exe = exe.into();
        let mut writable_dirs = HashSet::new();
        if writable && let Some(parent) = exe.parent() {
            writable_dirs.insert(parent.to_path_buf());
        }
        Self {
            os: "macos".into(),
            arch: "aarch64".into(),
            exe: Some(exe),
            env: HashMap::new(),
            paths: HashSet::new(),
            files: HashMap::new(),
            writable_dirs,
            managed,
            desktop_host: false,
        }
    }

    /// Builder for a native cloud node (`vm-cloud-init.sh` markers).
    pub fn cloud_node(writable: bool, managed: bool) -> Self {
        let exe = PathBuf::from("/data/bin/t");
        let mut writable_dirs = HashSet::new();
        if writable {
            writable_dirs.insert(PathBuf::from("/data/bin"));
        }
        Self {
            os: "linux".into(),
            arch: "x86_64".into(),
            exe: Some(exe),
            env: HashMap::from([("THEUTH_DATA_DIR".into(), "/data".into())]),
            paths: HashSet::from([
                PathBuf::from("/etc/systemd/system/theuth-engine.service"),
                PathBuf::from("/usr/local/lib/theuth-install.sh"),
            ]),
            files: HashMap::new(),
            writable_dirs,
            managed,
            desktop_host: false,
        }
    }

    /// Builder for a sandbox microVM guest (`deploy/vm/bootstrap.sh` markers).
    pub fn sandbox_vm(writable: bool, managed: bool) -> Self {
        let exe = PathBuf::from("/usr/local/bin/t");
        let mut writable_dirs = HashSet::new();
        if writable {
            writable_dirs.insert(PathBuf::from("/usr/local/bin"));
        }
        Self {
            os: "linux".into(),
            arch: "aarch64".into(),
            exe: Some(exe),
            env: HashMap::new(),
            paths: HashSet::from([PathBuf::from("/var/lib/theuth-vm/bootstrapped")]),
            files: HashMap::new(),
            writable_dirs,
            managed,
            desktop_host: false,
        }
    }

    /// Builder for a container environment (`/.dockerenv`).
    pub fn container() -> Self {
        Self {
            os: "linux".into(),
            arch: "x86_64".into(),
            exe: Some(PathBuf::from("/data/bin/t")),
            env: HashMap::new(),
            paths: HashSet::from([PathBuf::from("/.dockerenv")]),
            files: HashMap::new(),
            writable_dirs: HashSet::from([PathBuf::from("/data/bin")]),
            managed: true,
            desktop_host: false,
        }
    }

    /// Builder for a Windows CLI installation.
    pub fn windows_cli(exe: impl Into<PathBuf>, writable: bool) -> Self {
        let exe = exe.into();
        let mut writable_dirs = HashSet::new();
        if writable && let Some(parent) = exe.parent() {
            writable_dirs.insert(parent.to_path_buf());
        }
        Self {
            os: "windows".into(),
            arch: "x86_64".into(),
            exe: Some(exe),
            env: HashMap::new(),
            paths: HashSet::new(),
            files: HashMap::new(),
            writable_dirs,
            managed: false,
            desktop_host: false,
        }
    }

    /// Set whether a live desktop Tauri host update endpoint is available.
    pub fn with_desktop_host(mut self, alive: bool) -> Self {
        self.desktop_host = alive;
        self
    }

    /// Insert an environment variable.
    pub fn with_env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.insert(k.into(), v.into());
        self
    }

    /// Mark a path as existing.
    pub fn with_path(mut self, p: impl Into<PathBuf>) -> Self {
        self.paths.insert(p.into());
        self
    }

    /// Provide contents for a virtual file (e.g. `/proc/1/cgroup`).
    pub fn with_file(mut self, p: impl Into<PathBuf>, content: impl Into<String>) -> Self {
        let p = p.into();
        self.paths.insert(p.clone());
        self.files.insert(p, content.into());
        self
    }

    /// Mark a directory as writable.
    pub fn with_writable(mut self, dir: impl Into<PathBuf>) -> Self {
        self.writable_dirs.insert(dir.into());
        self
    }
}

impl InstallProbe for MockInstallProbe {
    fn os(&self) -> &str {
        &self.os
    }

    fn arch(&self) -> &str {
        &self.arch
    }

    fn current_exe(&self) -> Option<PathBuf> {
        self.exe.clone()
    }

    fn env(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned()
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.paths.contains(path) || self.files.contains_key(path)
    }

    fn read_to_string(&self, path: &Path) -> Option<String> {
        self.files.get(path).cloned()
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        self.writable_dirs.contains(dir)
    }

    fn service_managed(&self) -> bool {
        self.managed
    }

    fn desktop_host_alive(&self) -> bool {
        self.desktop_host
    }
}

/// Truthy env flag helper (`"1"`, `"true"`, `"yes"`).
fn env_truthy(probe: &dyn InstallProbe, key: &str) -> bool {
    probe
        .env(key)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Non-empty env helper.
fn env_nonempty(probe: &dyn InstallProbe, key: &str) -> bool {
    probe.env(key).is_some_and(|v| !v.trim().is_empty())
}

/// True when the probe indicates a containerized runtime (Docker, Podman,
/// Kubernetes, Fly.io, systemd-nspawn, LXC).
fn is_container(probe: &dyn InstallProbe) -> bool {
    if probe.path_exists(Path::new("/.dockerenv"))
        || probe.path_exists(Path::new("/run/.containerenv"))
    {
        return true;
    }
    if env_nonempty(probe, "container")
        || env_truthy(probe, "THEUTH_CONTAINER")
        || env_nonempty(probe, "KUBERNETES_SERVICE_HOST")
        || env_nonempty(probe, "FLY_APP_NAME")
    {
        return true;
    }
    probe
        .read_to_string(Path::new("/proc/1/cgroup"))
        .is_some_and(|s| {
            ["docker", "containerd", "kubepods", "lxc", "podman"]
                .iter()
                .any(|k| s.contains(k))
        })
}

/// True when the probe indicates a sandbox microVM guest (`deploy/vm/bootstrap.sh`).
fn is_sandbox_vm(probe: &dyn InstallProbe) -> bool {
    if env_truthy(probe, "THEUTH_SANDBOX_VM")
        || probe.path_exists(Path::new("/var/lib/theuth-vm/bootstrapped"))
    {
        return true;
    }
    probe.path_exists(Path::new("/etc/systemd/system/theuth.service"))
        && probe.path_exists(Path::new("/etc/systemd/system/xvnc.service"))
        && probe.path_exists(Path::new("/etc/tmpfiles.d/theuth-vm.conf"))
}

/// True when the probe indicates a native cloud node (`deploy/computer/vm-cloud-init.sh`).
fn is_cloud_node(probe: &dyn InstallProbe, exe: Option<&Path>) -> bool {
    if env_truthy(probe, "THEUTH_CLOUD_NODE") {
        return true;
    }
    let has_install_sh = probe.path_exists(Path::new("/usr/local/lib/theuth-install.sh"));
    if probe.path_exists(Path::new("/etc/systemd/system/theuth-engine.service")) && has_install_sh {
        return true;
    }
    if env_nonempty(probe, "THEUTH_NODE_NAME") && has_install_sh {
        return true;
    }
    exe.is_some_and(|p| p == Path::new("/data/bin/t")) && has_install_sh
}

/// Extract `<X>.app` from `<X>.app/Contents/MacOS/<binary>`.
pub fn macos_bundle_dir(exe: &Path) -> Option<PathBuf> {
    let s = exe.to_string_lossy();
    if !(s.contains(".app/Contents/MacOS/") || s.contains(".app\\Contents\\MacOS\\")) {
        return None;
    }
    exe.ancestors()
        .nth(3)
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .map(Path::to_path_buf)
}

/// True when `exe` lives inside a Homebrew Cellar or Homebrew prefix.
fn is_homebrew_exe(exe: &Path) -> bool {
    let s = exe.to_string_lossy();
    if s.contains("/Cellar/theuth/") {
        return true;
    }
    (s.starts_with("/opt/homebrew/")
        || s.starts_with("/usr/local/Homebrew/")
        || s.contains("/.linuxbrew/"))
        && (s.ends_with("/bin/t") || s.ends_with("/bin/theuth"))
}

/// True when `exe` is a Windows `.exe` or the probe OS is `"windows"`.
fn is_windows(probe: &dyn InstallProbe, exe: Option<&Path>) -> bool {
    probe.os().eq_ignore_ascii_case("windows")
        || exe.is_some_and(|p| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                || p.to_string_lossy().to_ascii_lowercase().ends_with(".exe")
        })
}

/// True when the probe indicates a Linux desktop AppImage/deb/rpm bundled sidecar.
fn is_linux_desktop_sidecar(probe: &dyn InstallProbe, exe: Option<&Path>) -> bool {
    if probe.os() != "linux" {
        return false;
    }
    if probe.env("THEUTH_PARENT_PID").is_some() {
        return true;
    }
    let Some(exe) = exe else {
        return false;
    };
    if let Some(appdir) = probe.env("APPDIR").filter(|s| !s.is_empty())
        && exe.starts_with(Path::new(&appdir))
    {
        return true;
    }
    exe.parent()
        .is_some_and(|dir| probe.path_exists(&dir.join("theuth-desktop")))
}

/// True when the probe indicates a Windows desktop bundled sidecar.
fn is_windows_desktop_sidecar(probe: &dyn InstallProbe, exe: Option<&Path>) -> bool {
    if probe.env("THEUTH_PARENT_PID").is_some() {
        return true;
    }
    exe.and_then(Path::parent)
        .is_some_and(|dir| probe.path_exists(&dir.join("theuth-desktop.exe")))
}

/// Pure install-kind detection from the running binary's environment and markers.
/// Never inspects host names.
pub fn detect_install_kind(probe: &dyn InstallProbe) -> InstallKind {
    let exe = probe.current_exe();

    // 1. Container markers always win (containers may also mount `/data/bin/t` or set `THEUTH_NODE_NAME`).
    if is_container(probe) {
        return InstallKind::Container;
    }

    // 2. Sandbox microVM guest markers (`deploy/vm/bootstrap.sh`).
    if is_sandbox_vm(probe) {
        return InstallKind::SandboxVm;
    }

    // 3. Native cloud node markers (`deploy/computer/vm-cloud-init.sh`).
    if is_cloud_node(probe, exe.as_deref()) {
        return InstallKind::CloudNode;
    }

    // 4. macOS `.app` bundle (or macOS desktop sidecar).
    if exe.as_deref().and_then(macos_bundle_dir).is_some() {
        return InstallKind::MacosApp;
    }
    if probe.os().eq_ignore_ascii_case("macos")
        && (probe.env("THEUTH_PARENT_PID").is_some()
            || exe
                .as_deref()
                .and_then(Path::parent)
                .is_some_and(|d| probe.path_exists(&d.join("theuth-desktop"))))
    {
        return InstallKind::MacosApp;
    }

    // 5. Homebrew / tap CLI install.
    if exe.as_deref().is_some_and(is_homebrew_exe) {
        return InstallKind::HomebrewCli;
    }

    // 6. Windows installation.
    if is_windows(probe, exe.as_deref()) {
        return InstallKind::Windows;
    }

    // 7. Standalone / headless binary (Linux or standalone Unix CLI).
    InstallKind::LinuxHeadless
}

/// Which `t` this binary is, baked in at build time: the full desktop/CLI build or the headless
/// lite build (`theuth` built with `--features lite`, which turns on this crate's `lite`).
/// Each flavour updates only to its own artefacts, so a lite node never installs a full `t`
/// and a full one never installs a lite `t`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    /// The default build.
    Full,
    /// The headless build without the desktop-only subsystems.
    Lite,
}

impl Flavor {
    /// The flavour this binary was built as.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(feature = "lite") {
            Self::Lite
        } else {
            Self::Full
        }
    }
}

/// Manifest `platforms` key for `(kind, os, arch)` of this binary's [`Flavor`].
pub fn platform_key_for(kind: InstallKind, os: &str, arch: &str) -> String {
    flavored_platform_key(kind, os, arch, Flavor::current())
}

/// Manifest `platforms` key for `(kind, os, arch)` of `flavor`. A lite `t` reads only
/// `cli-lite-<os>-<arch>` whatever its install kind: the release ships no lite app bundle or
/// installer, and a missing key means "no update", never a full artefact.
pub fn flavored_platform_key(kind: InstallKind, os: &str, arch: &str, flavor: Flavor) -> String {
    if flavor == Flavor::Lite {
        return format!("cli-lite-{os}-{arch}");
    }
    match kind {
        InstallKind::MacosApp => format!("darwin-{arch}"),
        InstallKind::Windows => format!("cli-windows-{arch}"),
        InstallKind::HomebrewCli
        | InstallKind::LinuxHeadless
        | InstallKind::CloudNode
        | InstallKind::SandboxVm
        | InstallKind::Container => format!("cli-{os}-{arch}"),
    }
}

/// Result of evaluating whether a running engine can self-update remotely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Updateability {
    /// Detected install kind of the running binary.
    pub kind: InstallKind,
    /// Whether this engine can self-update and restart remotely.
    pub can_update: bool,
    /// Human-readable reason when `can_update` is `false`.
    pub reason: Option<String>,
}

impl Updateability {
    fn allowed(kind: InstallKind) -> Self {
        Self {
            kind,
            can_update: true,
            reason: None,
        }
    }

    fn refused(kind: InstallKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            can_update: false,
            reason: Some(reason.into()),
        }
    }
}

/// Pure evaluation of whether the running engine can perform a remote self-update.
pub fn evaluate_updateability(
    probe: &dyn InstallProbe,
    cfg: &UpdateConfig,
    debug_build: bool,
) -> Updateability {
    let kind = detect_install_kind(probe);
    let exe = probe.current_exe();

    if !cfg.enabled {
        return Updateability::refused(kind, "update_apply is disabled by config");
    }
    if debug_build {
        return Updateability::refused(kind, "update_apply is disabled in debug builds");
    }

    match kind {
        InstallKind::Container => {
            Updateability::refused(kind, "managed by its image: redeploy the container")
        }
        InstallKind::MacosApp => {
            let Some(bundle) = exe.as_deref().and_then(macos_bundle_dir) else {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled in the desktop app bundle (Tauri owns updates)",
                );
            };
            let parent_writable = bundle.parent().is_some_and(|p| probe.dir_writable(p));
            if !parent_writable || !probe.dir_writable(&bundle) {
                return Updateability::refused(
                    kind,
                    "macOS app bundle is not writable without administrator privileges (sudo)",
                );
            }
            if !probe.desktop_host_alive() {
                return Updateability::refused(
                    kind,
                    "desktop app host is not running; open theuth.app to install updates",
                );
            }
            Updateability::allowed(kind)
        }
        InstallKind::HomebrewCli => {
            if let Some(parent) = exe.as_deref().and_then(Path::parent)
                && !probe.dir_writable(parent)
            {
                return Updateability::refused(
                    kind,
                    "Homebrew Cellar is not writable without elevated privileges; run `brew upgrade theuth` manually",
                );
            }
            if !probe.service_managed() {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled because this daemon is not running under a service manager (launchd/systemd)",
                );
            }
            Updateability::allowed(kind)
        }
        InstallKind::CloudNode => {
            if let Some(parent) = exe.as_deref().and_then(Path::parent)
                && !probe.dir_writable(parent)
            {
                return Updateability::refused(
                    kind,
                    "binary directory is not writable without sudo",
                );
            }
            if !probe.service_managed() {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled because this daemon is not running under a service manager (launchd/systemd)",
                );
            }
            Updateability::allowed(kind)
        }
        InstallKind::SandboxVm => {
            if let Some(parent) = exe.as_deref().and_then(Path::parent)
                && !probe.dir_writable(parent)
            {
                return Updateability::refused(
                    kind,
                    "managed by the sandbox host (binary directory is not writable): update or recreate the sandbox from its host",
                );
            }
            if !probe.service_managed() {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled because this daemon is not running under a service manager (launchd/systemd)",
                );
            }
            Updateability::allowed(kind)
        }
        InstallKind::Windows => {
            if is_windows_desktop_sidecar(probe, exe.as_deref()) {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled in the desktop app bundle (Tauri owns updates)",
                );
            }
            if let Some(parent) = exe.as_deref().and_then(Path::parent)
                && !probe.dir_writable(parent)
            {
                return Updateability::refused(
                    kind,
                    "install directory is not writable without administrator privileges",
                );
            }
            Updateability::allowed(kind)
        }
        InstallKind::LinuxHeadless => {
            if is_linux_desktop_sidecar(probe, exe.as_deref()) {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled in the desktop app bundle (Tauri owns updates)",
                );
            }
            if let Some(exe_path) = exe.as_deref() {
                let s = exe_path.to_string_lossy();
                if s.starts_with("/snap/") || s.starts_with("/app/") {
                    return Updateability::refused(
                        kind,
                        "managed by system package manager (snap/flatpak): update through your package manager",
                    );
                }
                if let Some(parent) = exe_path.parent()
                    && !probe.dir_writable(parent)
                {
                    return Updateability::refused(
                        kind,
                        "binary directory is not writable without sudo: run `sudo t --update` on the host",
                    );
                }
            }
            if !probe.service_managed() {
                return Updateability::refused(
                    kind,
                    "update_apply is disabled because this daemon is not running under a service manager (launchd/systemd)",
                );
            }
            Updateability::allowed(kind)
        }
    }
}
