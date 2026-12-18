//! The login shell's environment (58 §3.1 `env.rs`): [`login_path`] probes
//! `PATH` for `tools.login_path`; [`login_env`] captures the whole
//! environment for user-cell kernels (171 §5.4).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::time::Duration;

/// `$THEUTH_DATA_DIR`, else `~/.theuth` (`.theuth` relative when there is no home).
pub fn data_dir() -> std::path::PathBuf {
    std::env::var_os("THEUTH_DATA_DIR").map_or_else(
        || dirs::home_dir().unwrap_or_default().join(".theuth"),
        std::path::PathBuf::from,
    )
}

/// Run `shell -l -i -c 'printf %s "$PATH"'` once, stdin from `/dev/null`,
/// stderr discarded, in its own session (a `zsh -i` that can reach the tty
/// takes its foreground away from the TUI; a new process group alone still
/// shares the session's tty). `Err` says why it gave no usable `PATH`.
/// Windows and iOS have no login-shell environment problem: the current `PATH`.
pub async fn login_path(shell: &OsStr, timeout: Duration) -> Result<String, String> {
    #[cfg(any(windows, target_os = "ios"))]
    {
        let _ = (shell, timeout);
        std::env::var("PATH").map_err(|e| e.to_string())
    }
    #[cfg(not(any(windows, target_os = "ios")))]
    {
        let out = login_output(shell, r#"printf %s "$PATH""#, timeout).await?;
        let path = String::from_utf8_lossy(&out).trim().to_owned();
        if path.is_empty() {
            return Err("printed an empty PATH".into());
        }
        Ok(path)
    }
}

/// 171 §5.4: run `shell -l -i -c 'env -0'` under the same harness as
/// [`login_path`] and parse the NUL-separated `KEY=VALUE` entries (first
/// `=` splits; entries without one or with an empty key are skipped).
/// Windows and iOS have no login shell: the process's own environment.
pub async fn login_env(
    shell: &OsStr,
    timeout: Duration,
) -> Result<BTreeMap<String, String>, String> {
    #[cfg(any(windows, target_os = "ios"))]
    {
        let _ = (shell, timeout);
        Ok(std::env::vars().collect())
    }
    #[cfg(not(any(windows, target_os = "ios")))]
    {
        let out = login_output(shell, "env -0", timeout).await?;
        let env = parse_env0(&out);
        if env.is_empty() {
            return Err("printed no environment".into());
        }
        Ok(env)
    }
}

/// `shell -l -i -c <script>`'s stdout under the harness both probes share.
#[cfg(not(any(windows, target_os = "ios")))]
async fn login_output(shell: &OsStr, script: &str, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut cmd = tokio::process::Command::new(shell);
    cmd.args(["-l", "-i", "-c", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::process::own_session(&mut cmd);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => Ok(out.stdout),
        Ok(Ok(out)) => Err(format!("exited with {}", out.status)),
        Ok(Err(e)) => Err(format!("could not start: {e}")),
        Err(_) => Err(format!("timed out after {}s", timeout.as_secs())),
    }
}

// ── 254 P1: the login environment latch ────────────────────────────────────────────────────────────────────────────────
//
// Owner, 2026-12-18 (decision `theuth-startup-keeps-the-login-shell-environment`): the engine's environment and every
// shell it opens must be exactly the user's login shell's — SSH_AUTH_SOCK, PATH, every variable. The desktop used to
// get that by starting the engine as `$SHELL -l -i -c 'exec t …'`, which put the user's start-up files (seconds) in
// front of the whole start. Now the desktop on macOS starts `t` directly with `THEUTH_LOGIN_ENV=capture`; the engine
// runs that same `$SHELL -l -i -c` once in the background ([`capture_login_env`], phase `login-env`), exports the result
// into its own environment, and only then opens this latch. Everything that needs the environment waits on it
// ([`login_env_ready`]): MCP server spawns, every tool call (shell, start, git, ssh …), cells, terminals, external
// harnesses and plugins. An engine started any other way (a terminal, the service, the desktop's fallback wrapper)
// already has the login environment: the latch is open from the start and nothing waits.

/// Set by the desktop to `capture` when it starts the engine without the login shell (254 P1).
pub const CAPTURE_VAR: &str = "THEUTH_LOGIN_ENV";
/// `<data_dir>/login-env.json`: the last capture's outcome, read by the desktop to choose how it starts the engine.
pub const STATUS_FILE: &str = "login-env.json";

/// Where the environment the engine's spawns see came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginSource {
    /// The engine was started by a login shell (or nothing asked for a capture): its own environment.
    Inherited,
    /// `$SHELL -l -i -c 'env -0'` succeeded.
    Captured,
    /// The interactive capture failed (`why`); a non-interactive login shell's environment, or the engine's own plus the
    /// login `PATH`, was used. The desktop starts the next engine through the login shell again.
    Fallback(String),
}

/// The login environment and where it came from.
#[derive(Clone, Debug)]
pub struct LoginEnv {
    /// Every variable, as the login shell exported it.
    pub vars: std::sync::Arc<BTreeMap<String, String>>,
    /// How it was obtained.
    pub source: LoginSource,
}

static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LATCH: std::sync::LazyLock<tokio::sync::watch::Sender<Option<std::sync::Arc<LoginEnv>>>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(None).0);

/// The engine was started without the login shell and must capture it (macOS only: elsewhere the desktop still starts
/// the engine through the login shell, so the environment is inherited and nothing is captured).
pub fn capture_requested() -> bool {
    cfg!(target_os = "macos") && std::env::var(CAPTURE_VAR).is_ok_and(|v| v == "capture")
}

/// Close the latch until [`resolve_login_env`] runs. Call once, early, before anything could spawn.
pub fn mark_login_env_pending() {
    PENDING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Whether spawns still wait for the capture.
pub fn login_env_pending() -> bool {
    PENDING.load(std::sync::atomic::Ordering::SeqCst) && LATCH.borrow().is_none()
}

/// Open the latch with `env`; later calls are ignored (the first answer stands for the engine's lifetime).
pub fn resolve_login_env(env: LoginEnv) {
    LATCH.send_if_modified(|slot| {
        if slot.is_some() {
            return false;
        }
        *slot = Some(std::sync::Arc::new(env));
        true
    });
}

fn inherited() -> std::sync::Arc<LoginEnv> {
    static INHERITED: std::sync::OnceLock<std::sync::Arc<LoginEnv>> = std::sync::OnceLock::new();
    INHERITED
        .get_or_init(|| {
            std::sync::Arc::new(LoginEnv {
                vars: std::sync::Arc::new(std::env::vars().collect()),
                source: LoginSource::Inherited,
            })
        })
        .clone()
}

/// The login environment once it is known: at once when no capture is pending (the engine inherited it), else after
/// [`resolve_login_env`]. Spawn after this returns and the child inherits the login environment.
pub async fn login_env_ready() -> std::sync::Arc<LoginEnv> {
    if !PENDING.load(std::sync::atomic::Ordering::SeqCst) {
        return LATCH.borrow().clone().unwrap_or_else(inherited);
    }
    let mut rx = LATCH.subscribe();
    match rx.wait_for(Option::is_some).await {
        Ok(v) => v.clone().unwrap_or_else(inherited),
        // The sender is a static: it is never dropped.
        Err(_) => inherited(),
    }
}

/// The login environment if it is known now (never blocks).
pub fn login_env_now() -> Option<std::sync::Arc<LoginEnv>> {
    if !PENDING.load(std::sync::atomic::Ordering::SeqCst) {
        return Some(LATCH.borrow().clone().unwrap_or_else(inherited));
    }
    LATCH.borrow().clone()
}

/// Variables of the captured environment that describe the capture's own shell process, not the login session; they
/// are not exported into the engine (the engine's own value stands, as when the shell `exec`ed it).
const NOT_EXPORTED: &[&str] = &["_", "SHLVL", "PWD", "OLDPWD", CAPTURE_VAR];

/// `THEUTH_*` variables the login shell sets differently from how the engine was started: the engine read its config
/// before the capture, so a start-up file that sets these needs the old login-shell start. The launcher's own are not
/// counted.
pub fn theuth_overrides(vars: &BTreeMap<String, String>) -> Vec<String> {
    const LAUNCHER: &[&str] = &[
        CAPTURE_VAR,
        "THEUTH_LAUNCH",
        "THEUTH_RPC__LISTEN",
        "THEUTH_PARENT_PID",
    ];
    vars.iter()
        .filter(|(k, _)| k.starts_with("THEUTH_") && !LAUNCHER.contains(&k.as_str()))
        .filter(|(k, v)| std::env::var(k).ok().as_deref() != Some(v.as_str()))
        .map(|(k, _)| k.clone())
        .collect()
}

/// Make the engine's own environment the login shell's: every variable the shell exported that differs from the
/// engine's (except [`NOT_EXPORTED`] and the launcher's `THEUTH_*`), so every child spawned afterwards, from any
/// call site, inherits it exactly as it did when the shell `exec`ed the engine.
///
/// macOS only, where libc's `getenv`/`setenv` share one lock (Libc's `environ_lock_np`), so the write is safe
/// against C code reading the environment on other threads; std's own readers and `Command::spawn` hold std's
/// environment lock. Runs before the latch opens, so a waiting spawn never sees half of it.
#[cfg(target_os = "macos")]
fn export_to_process(vars: &BTreeMap<String, String>) -> usize {
    let mut n = 0;
    for (k, v) in vars {
        if NOT_EXPORTED.contains(&k.as_str())
            || k.starts_with("THEUTH_")
            || k.is_empty()
            || k.contains('=')
            || k.contains('\0')
            || v.contains('\0')
        {
            continue;
        }
        if std::env::var_os(k).as_deref() == Some(std::ffi::OsStr::new(v)) {
            continue;
        }
        // SAFETY: see the function doc — macOS serialises getenv/setenv on one lock, and std's readers take std's
        // environment lock, which `set_var` holds for the write.
        unsafe { std::env::set_var(k, v) };
        n += 1;
    }
    n
}

/// 254 P1: run the login shell once, export its environment into the engine and open the latch. Never fails: the
/// interactive login shell first (exactly what the old `$SHELL -l -i -c 'exec t'` start ran), then a non-interactive
/// login shell, then the engine's own environment plus the login `PATH`; anything but the first is a `Fallback` and
/// `<data_dir>/login-env.json` says so, so the desktop starts the next engine through the login shell again.
pub async fn capture_login_env(
    shell: &OsStr,
    timeout: Duration,
    data_dir: &std::path::Path,
) -> std::sync::Arc<LoginEnv> {
    let started = std::time::Instant::now();
    let env = match login_env(shell, timeout).await {
        Ok(vars) => LoginEnv {
            vars: std::sync::Arc::new(vars),
            source: LoginSource::Captured,
        },
        Err(why) => {
            tracing::warn!(%why, "login environment: the interactive login shell failed; falling back");
            let vars = match login_env_noninteractive(shell, timeout).await {
                Ok(v) => v,
                Err(why2) => {
                    tracing::warn!(why = %why2, "login environment: the non-interactive login shell failed too");
                    let mut v: BTreeMap<String, String> = std::env::vars().collect();
                    if let Ok(p) = login_path(shell, timeout).await {
                        v.insert("PATH".into(), p);
                    }
                    v
                }
            };
            LoginEnv {
                vars: std::sync::Arc::new(vars),
                source: LoginSource::Fallback(why),
            }
        }
    };
    let overrides = theuth_overrides(&env.vars);
    #[cfg(target_os = "macos")]
    let exported = export_to_process(&env.vars);
    #[cfg(not(target_os = "macos"))]
    let exported = 0usize;
    let ms = started.elapsed().as_millis() as u64;
    tracing::info!(source = ?env.source, vars = env.vars.len(), exported, ms, "login environment ready");
    let status = serde_json::json!({
        "v": 1,
        "ok": env.source == LoginSource::Captured && overrides.is_empty(),
        "source": match &env.source { LoginSource::Inherited => "inherited", LoginSource::Captured => "captured", LoginSource::Fallback(_) => "fallback" },
        "error": match &env.source { LoginSource::Fallback(why) => Some(why.clone()), _ => None },
        "theuth_overrides": overrides,
        "ms": ms,
        "pid": std::process::id(),
    });
    let path = data_dir.join(STATUS_FILE);
    if let Err(e) = crate::files::write_private(&path, status.to_string().as_bytes()) {
        tracing::debug!(error = %e, "write {}", path.display());
    }
    resolve_login_env(env);
    login_env_ready().await
}

/// `shell -l -c 'env -0'` (no `-i`): for start-up files that only fail interactively.
async fn login_env_noninteractive(
    shell: &OsStr,
    timeout: Duration,
) -> Result<BTreeMap<String, String>, String> {
    #[cfg(any(windows, target_os = "ios"))]
    {
        let _ = (shell, timeout);
        Ok(std::env::vars().collect())
    }
    #[cfg(not(any(windows, target_os = "ios")))]
    {
        let mut cmd = tokio::process::Command::new(shell);
        cmd.args(["-l", "-c", "env -0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        crate::process::own_session(&mut cmd);
        let out = match tokio::time::timeout(timeout, cmd.output()).await {
            Ok(Ok(out)) if out.status.success() => out.stdout,
            Ok(Ok(out)) => return Err(format!("exited with {}", out.status)),
            Ok(Err(e)) => return Err(format!("could not start: {e}")),
            Err(_) => return Err(format!("timed out after {}s", timeout.as_secs())),
        };
        Ok(parse_env0(&out))
    }
}

/// NUL-separated `KEY=VALUE` entries (first `=` splits; entries without one or with an empty key are skipped).
fn parse_env0(out: &[u8]) -> BTreeMap<String, String> {
    out.split(|b| *b == 0)
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let (k, v) = entry.split_once('=')?;
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// The shell the login environment comes from: `$SHELL`, else zsh on macOS and `sh` elsewhere.
pub fn login_shell() -> std::ffi::OsString {
    std::env::var_os("SHELL")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if cfg!(target_os = "macos") {
                "/bin/zsh".into()
            } else {
                "/bin/sh".into()
            }
        })
}

#[cfg(all(test, unix, not(target_os = "ios")))]
mod tests {
    use super::*;

    /// A fake shell at `<tmp>/<name>/sh` whose body is `script`; removed on drop.
    struct FakeShell(std::path::PathBuf);

    impl FakeShell {
        fn new(name: &str, script: &str) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            let d =
                std::env::temp_dir().join(format!("platform-env-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            let p = d.join("sh");
            std::fs::write(&p, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self(d)
        }

        fn path(&self) -> std::path::PathBuf {
            self.0.join("sh")
        }
    }

    impl Drop for FakeShell {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn login_env_parses_nul_separated_entries() {
        let sh = FakeShell::new(
            "parse",
            r#"printf 'A=1\0B=two words\0C=x=y\0novalue\0=empty\0'"#,
        );
        // A cap, not a wait: generous so a loaded machine (shared builders) cannot trip it.
        let env = login_env(sh.path().as_os_str(), Duration::from_secs(30))
            .await
            .unwrap();
        let want: BTreeMap<String, String> = [("A", "1"), ("B", "two words"), ("C", "x=y")]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        assert_eq!(env, want);
    }

    #[tokio::test]
    async fn login_env_times_out() {
        let sh = FakeShell::new("slow", "sleep 5");
        let err = login_env(sh.path().as_os_str(), Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }
}
