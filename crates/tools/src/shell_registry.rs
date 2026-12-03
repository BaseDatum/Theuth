//! Login-shell resolution, id validation, and working-directory helpers for
//! owner-opened interactive terminals.
//!
//! Owner terminals live inside [`crate::Jobs`] beside agent PTY jobs so every
//! terminal tool works uniformly across both, while remaining sessionless:
//! opening one creates no session, chat, SQLite job row, `THEUTH_AGENT_PTY`
//! env var, or unattached `<job_result>`. Closing the terminal removes the
//! entry and sends `SIGHUP` to its process group (escalating if a child
//! ignores `SIGHUP`) so no shell leaks.

use std::path::{Path, PathBuf};

/// 232-MIRROR(L4): expose sibling `osc_hooks` module here until integrator adds
/// `pub mod osc_hooks;` to `crates/tools/src/lib.rs`.
/// At integration, replace these two lines with `use crate::osc_hooks;`.
#[path = "osc_hooks.rs"]
pub mod osc_hooks;
/// 232-MIRROR(L4): expose sibling `osc_segment` module here until integrator adds
/// `pub mod osc_segment;` to `crates/tools/src/lib.rs`.
#[path = "osc_segment.rs"]
pub mod osc_segment;

// 232-MIRROR(L4): config subset matching §1 `TerminalsConfig` / `TerminalHistoryConfig`
// until L1 + L2 expose `crate::terminal_history::TerminalsConfig`.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TerminalsShellIntegrationConfig {
    history: TerminalHistoryShellIntegrationConfig,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(default)]
struct TerminalHistoryShellIntegrationConfig {
    shell_integration: bool,
}

impl Default for TerminalHistoryShellIntegrationConfig {
    fn default() -> Self {
        Self {
            shell_integration: true,
        }
    }
}

/// Resolved spawn invocation for a theuth-managed shell (program, argv, extra env).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellSpawn {
    /// Shell executable path.
    pub program: PathBuf,
    /// Argv passed to the shell executable.
    pub args: Vec<String>,
    /// Extra environment variables injected at spawn time.
    pub extra_env: Vec<(String, String)>,
    /// True when spawn-time OSC 133/7 shell integration wrapper was applied.
    pub shell_integration_active: bool,
}

/// Read the single kill switch `terminals.history.shell_integration` from
/// `rt` (default `true`, design doc 232 Owner Decision #4).
pub fn shell_integration_enabled(rt: &runtime::Runtime) -> bool {
    if rt.config.contains("terminals") {
        rt.section::<TerminalsShellIntegrationConfig>("terminals")
            .map(|c| c.history.shell_integration)
            .unwrap_or(true)
    } else {
        true
    }
}

/// Apply spawn-time OSC 133/7 shell integration wrapping to `(program, base_args)`
/// when `shell_integration == true`, without ever modifying user dotfiles.
///
/// When `shell_integration == false`, performs no disk I/O and returns the
/// caller's `(program, base_args)` untouched.
pub fn prepare_shell_spawn(
    program: PathBuf,
    base_args: Vec<String>,
    data_dir: &Path,
    shell_integration: bool,
) -> ShellSpawn {
    if !shell_integration {
        return ShellSpawn {
            program,
            args: base_args,
            extra_env: Vec::new(),
            shell_integration_active: false,
        };
    }

    let rc_dir = match osc_hooks::ensure_rc_files(data_dir) {
        Ok(dir) => dir,
        Err(e) => {
            tracing::warn!(
                error = %e,
                data_dir = %data_dir.display(),
                "failed to prepare OSC shell integration wrappers; spawning shell unwrapped"
            );
            return ShellSpawn {
                program,
                args: base_args,
                extra_env: Vec::new(),
                shell_integration_active: false,
            };
        }
    };

    match osc_hooks::wrap_shell(&program, &base_args, &rc_dir) {
        Some(inv) => ShellSpawn {
            program,
            args: inv.args,
            extra_env: inv.extra_env,
            shell_integration_active: true,
        },
        None => ShellSpawn {
            program,
            args: base_args,
            extra_env: Vec::new(),
            shell_integration_active: false,
        },
    }
}

/// Resolve an owner-opened interactive login shell (`OpenOwnerTerminal` /
/// `engine_shell`) with spawn-time OSC 133/7 hooks enabled by default whenever
/// `terminals.history.shell_integration == true`.
pub fn prepare_owner_shell(
    rt: &runtime::Runtime,
    program: Option<PathBuf>,
    argv: Option<Vec<String>>,
) -> ShellSpawn {
    let program = program.unwrap_or_else(|| {
        login_shell(std::env::var_os("SHELL").map(PathBuf::from), Path::exists)
    });
    let base_args = argv.unwrap_or_else(|| login_shell_argv(&program));
    let enabled = shell_integration_enabled(rt);
    prepare_shell_spawn(program, base_args, &rt.data_dir, enabled)
}

/// Prepare an agent `start()` PTY shell invocation with spawn-time OSC 133/7
/// hooks enabled by default whenever `terminals.history.shell_integration == true`.
///
/// Strict cell exclusion (171 §12.1): when `is_cell == true`, returns the
/// kernel's own `(program, argv)` completely untouched.
pub fn prepare_agent_shell(
    rt: &runtime::Runtime,
    program: PathBuf,
    argv: Vec<String>,
    is_cell: bool,
) -> ShellSpawn {
    let enabled = !is_cell && shell_integration_enabled(rt);
    prepare_shell_spawn(program, argv, &rt.data_dir, enabled)
}

/// Default shell id for a node's interactive terminal.
pub const DEFAULT_SHELL_ID: &str = "main";

/// Maximum length of a shell id.
const MAX_ID_LEN: usize = 64;

/// `$SHELL` when it names an existing absolute path, else `/bin/bash`, else `/bin/sh`.
#[cfg(unix)]
pub fn login_shell(shell: Option<PathBuf>, exists: impl Fn(&Path) -> bool) -> PathBuf {
    shell
        .filter(|s| s.is_absolute() && exists(s))
        .or_else(|| Some(PathBuf::from("/bin/bash")).filter(|b| exists(b)))
        .unwrap_or_else(|| PathBuf::from("/bin/sh"))
}

/// Preferred interactive shell on Windows: explicit existing absolute `shell`,
/// else `pwsh.exe` / `powershell.exe` on `PATH` (or under
/// `%SystemRoot%\System32\WindowsPowerShell\v1.0\`), else `%COMSPEC%`, else
/// `cmd.exe`.
#[cfg(windows)]
pub fn login_shell(shell: Option<PathBuf>, exists: impl Fn(&Path) -> bool) -> PathBuf {
    login_shell_windows(
        shell,
        platform::shell::which,
        std::env::var_os("COMSPEC").map(PathBuf::from),
        std::env::var_os("SystemRoot").map(PathBuf::from),
        exists,
    )
}

/// Default argv for an interactive login shell spawned for `program`.
///
/// On Unix this passes `-l` to launch a login shell. On Windows it passes
/// `-NoLogo` for PowerShell (`pwsh` / `powershell`) and no flags for `cmd.exe`
/// or other executables.
#[cfg(unix)]
pub fn login_shell_argv(_program: impl AsRef<Path>) -> Vec<String> {
    vec!["-l".into()]
}

/// Default argv for an interactive login shell spawned for `program`.
///
/// On Unix this passes `-l` to launch a login shell. On Windows it passes
/// `-NoLogo` for PowerShell (`pwsh` / `powershell`) and no flags for `cmd.exe`
/// or other executables.
#[cfg(windows)]
pub fn login_shell_argv(program: impl AsRef<Path>) -> Vec<String> {
    login_shell_argv_windows(program.as_ref())
}

#[cfg(any(windows, all(test, not(target_os = "ios"))))]
fn is_windows_absolute(p: &Path) -> bool {
    if cfg!(windows) {
        p.is_absolute()
    } else {
        let s = p.to_string_lossy();
        let b = s.as_bytes();
        (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
            || s.starts_with(r"\\")
    }
}

#[cfg(any(windows, all(test, not(target_os = "ios"))))]
fn login_shell_windows(
    shell: Option<PathBuf>,
    which: impl Fn(&str) -> Option<PathBuf>,
    comspec: Option<PathBuf>,
    system_root: Option<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(s) = shell.filter(|s| is_windows_absolute(s) && exists(s)) {
        return s;
    }
    for name in ["pwsh", "powershell"] {
        if let Some(found) = which(name).filter(|p| exists(p)) {
            return found;
        }
    }
    if let Some(root) = system_root.filter(|r| !r.as_os_str().is_empty()) {
        let win_ps = root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if exists(&win_ps) {
            return win_ps;
        }
    }
    if let Some(cs) = comspec.filter(|c| !c.as_os_str().is_empty() && exists(c)) {
        return cs;
    }
    PathBuf::from("cmd.exe")
}

#[cfg(any(windows, all(test, not(target_os = "ios"))))]
fn login_shell_argv_windows(program: &Path) -> Vec<String> {
    let raw = program.to_string_lossy();
    let name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match name.as_str() {
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => vec!["-NoLogo".into()],
        _ => Vec::new(),
    }
}

/// The data dir's parent (the `engine` user's home on a node), else `$HOME`.
pub fn shell_cwd(data_dir: &Path) -> PathBuf {
    data_dir
        .parent()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| data_dir.to_path_buf())
}

/// Validate an owner terminal id (`1..=64` ASCII alphanumeric / `-` / `_` / `.`).
pub fn validate_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(format!("shell id must be 1..={MAX_ID_LEN} characters"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("invalid shell id `{id}`"));
    }
    Ok(())
}

/// Parse `lsof -a -p <pid> -d cwd -Fn` output, returning the `n<path>` entry
/// belonging to the `fcwd` record.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_lsof_cwd(stdout: &str) -> Option<String> {
    let mut in_cwd = false;
    for line in stdout.lines() {
        if let Some(fd) = line.strip_prefix('f') {
            in_cwd = fd == "cwd";
        } else if in_cwd && let Some(path) = line.strip_prefix('n') {
            let trimmed = path.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
    }
    None
}

/// Current working directory of live process `pid`, or `None` when exited or
/// unsupported on this OS.
#[cfg(target_os = "macos")]
pub fn process_cwd(pid: u32) -> Option<String> {
    let pid_arg = pid.to_string();
    let args = ["-a", "-p", &pid_arg, "-d", "cwd", "-Fn"];
    let out = std::process::Command::new("/usr/sbin/lsof")
        .args(args)
        .output()
        .or_else(|_| std::process::Command::new("lsof").args(args).output())
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_lsof_cwd(&stdout)
}

/// Current working directory of live process `pid`, or `None` when exited or
/// unsupported on this OS.
#[cfg(target_os = "linux")]
pub fn process_cwd(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd"))
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .filter(|s| !s.is_empty())
}

/// Current working directory of live process `pid`, or `None` when exited or
/// unsupported on this OS.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn process_cwd(_pid: u32) -> Option<String> {
    None
}

#[cfg(all(test, not(target_os = "ios")))]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::pty::{
        CloseOwnerTerminal, Key, OpenOwnerTerminal, OwnerTerminalAttach, OwnerTerminalCwd,
        OwnerTerminalInput, OwnerTerminalPid, OwnerTerminalResize, PtyOut,
    };

    #[cfg(unix)]
    #[test]
    fn login_shell_prefers_existing_absolute_shell() {
        let all = |_: &Path| true;
        let none = |_: &Path| false;
        let zsh = Some(PathBuf::from("/bin/zsh"));
        assert_eq!(login_shell(zsh.clone(), all), PathBuf::from("/bin/zsh"));
        assert_eq!(
            login_shell(Some("zsh".into()), all),
            PathBuf::from("/bin/bash")
        );
        assert_eq!(login_shell(None, all), PathBuf::from("/bin/bash"));
        assert_eq!(login_shell(zsh, none), PathBuf::from("/bin/sh"));
        assert_eq!(login_shell_argv("/bin/zsh"), ["-l"]);
        assert_eq!(login_shell_argv(Path::new("/bin/sh")), ["-l"]);
    }

    #[cfg(windows)]
    #[test]
    fn login_shell_and_argv_on_windows() {
        let none = |_: &Path| false;
        let custom = PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe");
        assert_eq!(login_shell(Some(custom.clone()), |_: &Path| true), custom);
        assert_eq!(login_shell(None, none), PathBuf::from("cmd.exe"));
        assert_eq!(login_shell_argv(&custom), ["-NoLogo"]);
        assert!(login_shell_argv("cmd.exe").is_empty());
    }

    #[test]
    fn windows_login_shell_prefers_pwsh_then_powershell_then_comspec_then_cmd() {
        let all = |_: &Path| true;
        let none = |_: &Path| false;
        let no_which = |_: &str| None;
        let pwsh = PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe");
        let ps = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let comspec = PathBuf::from(r"C:\Windows\System32\cmd.exe");
        let sysroot = PathBuf::from(r"C:\Windows");

        // Explicit existing absolute shell wins; relative shell is ignored.
        let custom = PathBuf::from(r"C:\Tools\nu.exe");
        assert_eq!(
            login_shell_windows(Some(custom.clone()), no_which, None, None, all),
            custom
        );
        assert_eq!(
            login_shell_windows(
                Some(PathBuf::from("pwsh.exe")),
                |name| (name == "pwsh").then(|| pwsh.clone()),
                None,
                None,
                all,
            ),
            pwsh
        );

        // Prefers pwsh over powershell when both are on PATH.
        let both_which = |name: &str| match name {
            "pwsh" => Some(pwsh.clone()),
            "powershell" => Some(ps.clone()),
            _ => None,
        };
        assert_eq!(
            login_shell_windows(
                None,
                both_which,
                Some(comspec.clone()),
                Some(sysroot.clone()),
                all
            ),
            pwsh
        );

        // Falls back to powershell on PATH when pwsh is absent.
        let ps_only = |name: &str| (name == "powershell").then(|| ps.clone());
        assert_eq!(
            login_shell_windows(
                None,
                ps_only,
                Some(comspec.clone()),
                Some(sysroot.clone()),
                all
            ),
            ps
        );

        // Falls back to standard SystemRoot WindowsPowerShell path when not on PATH.
        let expected_sysroot_ps = sysroot
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        assert_eq!(
            login_shell_windows(
                None,
                no_which,
                Some(comspec.clone()),
                Some(sysroot.clone()),
                |p| p == expected_sysroot_ps.as_path(),
            ),
            expected_sysroot_ps
        );

        // Falls back to COMSPEC when PowerShell is unavailable.
        assert_eq!(
            login_shell_windows(None, no_which, Some(comspec.clone()), Some(sysroot), |p| p
                == comspec.as_path(),),
            comspec
        );

        // Final fallback is cmd.exe when nothing exists.
        assert_eq!(
            login_shell_windows(Some(custom), both_which, Some(comspec), None, none),
            PathBuf::from("cmd.exe")
        );
    }

    #[test]
    fn windows_login_shell_argv_uses_nologo_for_powershell_and_empty_otherwise() {
        for ps in [
            "pwsh",
            "pwsh.exe",
            "PWSH.EXE",
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            "powershell",
            "powershell.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        ] {
            assert_eq!(
                login_shell_argv_windows(Path::new(ps)),
                ["-NoLogo"],
                "expected -NoLogo for {ps}"
            );
        }
        for other in [
            "cmd",
            "cmd.exe",
            r"C:\Windows\System32\cmd.exe",
            r"C:\Program Files\Git\bin\bash.exe",
            "",
        ] {
            assert!(
                login_shell_argv_windows(Path::new(other)).is_empty(),
                "expected empty argv for {other}"
            );
        }
    }

    #[tokio::test]
    async fn invalid_shell_ids_are_rejected() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let jobs = crate::Jobs::spawn(crate::Jobs::new(
            rt,
            Duration::from_secs(3),
            Duration::from_secs(30),
        ));
        let cwd = std::env::temp_dir();
        for bad in ["", "a/b", "a b", &"x".repeat(65)] {
            assert!(
                jobs.ask(OpenOwnerTerminal {
                    id: Some(bad.to_owned()),
                    program: Some(PathBuf::from("/bin/sh")),
                    argv: Some(Vec::new()),
                    cwd: Some(cwd.clone()),
                    cols: 80,
                    rows: 24,
                    name: None,
                })
                .await
                .is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn open_input_output_reuse_resize_and_close_kills_child() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let jobs = crate::Jobs::spawn(crate::Jobs::new(
            rt,
            Duration::from_secs(3),
            Duration::from_secs(30),
        ));

        let id = jobs
            .ask(OpenOwnerTerminal {
                id: Some(DEFAULT_SHELL_ID.to_owned()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(dir.path().to_path_buf()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .expect("open shell");
        assert_eq!(id, DEFAULT_SHELL_ID);
        let pid = jobs
            .ask(OwnerTerminalPid(DEFAULT_SHELL_ID.to_owned()))
            .await
            .unwrap()
            .expect("pid recorded");
        assert!(platform::process::pid_alive(pid));

        // Opening the same id reuses the live shell rather than spawning a second one.
        let reused = jobs
            .ask(OpenOwnerTerminal {
                id: Some(DEFAULT_SHELL_ID.to_owned()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(dir.path().to_path_buf()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .expect("reuse shell");
        assert_eq!(reused, DEFAULT_SHELL_ID);
        assert_eq!(
            jobs.ask(OwnerTerminalPid(DEFAULT_SHELL_ID.to_owned()))
                .await
                .unwrap(),
            Some(pid)
        );

        let mut at = jobs
            .ask(OwnerTerminalAttach {
                id: DEFAULT_SHELL_ID.to_owned(),
                size: Some((30, 100)),
            })
            .await
            .expect("attach");
        assert_eq!((at.rows, at.cols), (30, 100));

        // Verify input/output and that THEUTH_AGENT_PTY is NOT set.
        jobs.ask(OwnerTerminalInput {
            id: DEFAULT_SHELL_ID.to_owned(),
            text: Some("printf 'NODE_OK:%s\\n' \"${THEUTH_AGENT_PTY:-unset}\"".into()),
            keys: vec![Key::Enter],
        })
        .await
        .expect("input");

        let mut buf = String::from_utf8_lossy(&at.replay).into_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !buf.contains("NODE_OK:unset") {
            let chunk = tokio::time::timeout_at(deadline, at.rx.recv())
                .await
                .expect("timed out waiting for shell output")
                .expect("broadcast open");
            if let PtyOut::Data(bytes) = chunk {
                buf.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        assert!(buf.contains("NODE_OK:unset"), "output was: {buf}");

        // Resize updates the grid.
        jobs.ask(OwnerTerminalResize {
            id: DEFAULT_SHELL_ID.to_owned(),
            rows: 35,
            cols: 110,
        })
        .await
        .expect("resize");
        let at2 = jobs
            .ask(OwnerTerminalAttach {
                id: DEFAULT_SHELL_ID.to_owned(),
                size: None,
            })
            .await
            .expect("reattach");
        assert_eq!((at2.rows, at2.cols), (35, 110));

        // Close removes the entry and kills the child process group.
        assert!(
            jobs.ask(CloseOwnerTerminal {
                id: DEFAULT_SHELL_ID.to_owned(),
                origin: crate::CancelOrigin::Ui,
                by_session: None,
            })
            .await
            .unwrap()
        );
        assert!(
            !jobs
                .ask(CloseOwnerTerminal {
                    id: DEFAULT_SHELL_ID.to_owned(),
                    origin: crate::CancelOrigin::Ui,
                    by_session: None,
                })
                .await
                .unwrap(),
            "close is idempotent"
        );
        assert!(
            jobs.ask(OwnerTerminalAttach {
                id: DEFAULT_SHELL_ID.to_owned(),
                size: None,
            })
            .await
            .is_err()
        );

        // Wait up to 3s for the child process to terminate and be reaped.
        let gone_by = tokio::time::Instant::now() + Duration::from_secs(3);
        while platform::process::pid_alive(pid) && tokio::time::Instant::now() < gone_by {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !platform::process::pid_alive(pid),
            "shell child pid {pid} leaked after close"
        );
    }

    #[test]
    fn parse_lsof_cwd_extracts_fcwd_name() {
        let sample = "p12345\nfcwd\nn/Users/sky/Develop/theuth\n";
        assert_eq!(
            parse_lsof_cwd(sample).as_deref(),
            Some("/Users/sky/Develop/theuth")
        );
        let with_spaces = "p99\nftxt\nn/bin/zsh\nfcwd\nn/Users/sky/My Folder/proj\n";
        assert_eq!(
            parse_lsof_cwd(with_spaces).as_deref(),
            Some("/Users/sky/My Folder/proj")
        );
        assert_eq!(parse_lsof_cwd("p99\nftxt\nn/bin/zsh\n"), None);
        assert_eq!(parse_lsof_cwd(""), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn shell_cwd_tracks_live_directory_and_returns_none_when_closed() {
        use kameo::actor::Spawn as _;
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime::Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let jobs = crate::Jobs::spawn(crate::Jobs::new(
            rt,
            Duration::from_secs(3),
            Duration::from_secs(30),
        ));
        assert_eq!(
            jobs.ask(OwnerTerminalCwd("missing".into())).await.unwrap(),
            None
        );

        let sub = dir.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        let canonical_dir = std::fs::canonicalize(dir.path()).unwrap();
        let canonical_sub = std::fs::canonicalize(&sub).unwrap();

        let id = jobs
            .ask(OpenOwnerTerminal {
                id: Some("cwd-test".into()),
                program: Some(PathBuf::from("/bin/sh")),
                argv: Some(Vec::new()),
                cwd: Some(canonical_dir.clone()),
                cols: 80,
                rows: 24,
                name: None,
            })
            .await
            .expect("open shell");
        let mut at = jobs
            .ask(OwnerTerminalAttach {
                id: id.clone(),
                size: None,
            })
            .await
            .expect("attach");

        // Initial cwd matches the spawned directory.
        let got = jobs
            .ask(OwnerTerminalCwd(id.clone()))
            .await
            .unwrap()
            .expect("initial cwd reported");
        assert_eq!(
            std::fs::canonicalize(&got).unwrap(),
            canonical_dir,
            "initial shell cwd mismatch"
        );

        // Changing directory inside the shell updates reported cwd.
        let cmd = format!("cd '{}' && printf 'CD_DONE\\n'", canonical_sub.display());
        jobs.ask(OwnerTerminalInput {
            id: id.clone(),
            text: Some(cmd),
            keys: vec![Key::Enter],
        })
        .await
        .expect("input cd");
        let mut buf = String::from_utf8_lossy(&at.replay).into_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !buf.contains("CD_DONE") {
            let chunk = tokio::time::timeout_at(deadline, at.rx.recv())
                .await
                .expect("timed out waiting for cd")
                .expect("broadcast open");
            if let PtyOut::Data(bytes) = chunk {
                buf.push_str(&String::from_utf8_lossy(&bytes));
            }
        }

        let got_after = jobs
            .ask(OwnerTerminalCwd(id.clone()))
            .await
            .unwrap()
            .expect("updated cwd reported");
        assert_eq!(
            std::fs::canonicalize(&got_after).unwrap(),
            canonical_sub,
            "updated shell cwd mismatch"
        );

        assert!(
            jobs.ask(CloseOwnerTerminal {
                id: id.clone(),
                origin: crate::CancelOrigin::Ui,
                by_session: None,
            })
            .await
            .unwrap()
        );
        assert_eq!(jobs.ask(OwnerTerminalCwd(id)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn osc_shell_integration_defaults_on_and_kill_switch_disables_both_owner_and_agent() {
        let dir = tempfile::tempdir().unwrap();
        let default_rt =
            runtime::Runtime::new(figment::Figment::new(), dir.path().join("default"));
        assert!(shell_integration_enabled(&default_rt));

        // Owner login shell (zsh): hooks injected by default.
        let owner_zsh = prepare_owner_shell(
            &default_rt,
            Some(PathBuf::from("/bin/zsh")),
            Some(vec!["-l".into()]),
        );
        assert!(owner_zsh.shell_integration_active);
        assert_eq!(owner_zsh.args, vec!["-l"]);
        assert!(
            owner_zsh
                .extra_env
                .iter()
                .any(|(k, v)| k == "ZDOTDIR" && v.ends_with("terminals/rc/zsh"))
        );

        // Agent PTY (`start()`, non-cell): hooks injected by default too.
        let agent_bash = prepare_agent_shell(
            &default_rt,
            PathBuf::from("/bin/bash"),
            vec!["-lc".into(), "cargo test".into()],
            false,
        );
        assert!(agent_bash.shell_integration_active);
        assert_eq!(agent_bash.args, vec!["-lc", "cargo test"]);
        assert!(
            agent_bash
                .extra_env
                .iter()
                .any(|(k, _)| k == "PROMPT_COMMAND")
        );

        // Cell kernel (`is_cell = true`): strictly excluded (171 §12.1).
        let cell_zsh = prepare_agent_shell(
            &default_rt,
            PathBuf::from("/bin/zsh"),
            vec!["-i".into()],
            true,
        );
        assert!(!cell_zsh.shell_integration_active);
        assert_eq!(cell_zsh.args, vec!["-i"]);
        assert!(cell_zsh.extra_env.is_empty());

        // Kill switch `terminals.history.shell_integration: false` disables injection cleanly
        // for BOTH owner terminals and agent PTYs, without creating rc files.
        let disabled_dir = dir.path().join("disabled");
        let disabled_cfg = figment::Figment::from(figment::providers::Serialized::defaults(
            serde_json::json!({
                "terminals": {
                    "history": {
                        "shell_integration": false
                    }
                }
            }),
        ));
        let disabled_rt = runtime::Runtime::new(disabled_cfg, disabled_dir.clone());
        assert!(!shell_integration_enabled(&disabled_rt));

        let owner_off = prepare_owner_shell(
            &disabled_rt,
            Some(PathBuf::from("/bin/zsh")),
            Some(vec!["-l".into()]),
        );
        assert!(!owner_off.shell_integration_active);
        assert_eq!(owner_off.args, vec!["-l"]);
        assert!(owner_off.extra_env.is_empty());

        let agent_off = prepare_agent_shell(
            &disabled_rt,
            PathBuf::from("/bin/bash"),
            vec!["-l".into()],
            false,
        );
        assert!(!agent_off.shell_integration_active);
        assert_eq!(agent_off.args, vec!["-l"]);
        assert!(agent_off.extra_env.is_empty());

        assert!(
            !osc_hooks::rc_dir(&disabled_dir).exists(),
            "kill switch must not write rc files"
        );
    }
}
