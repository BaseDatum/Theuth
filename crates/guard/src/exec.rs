//! Trampoline runner for `t guard-exec --policy <file> -- <cmd...>`.
//!
//! Reads and immediately unlinks `--policy <file>`, compiles the [`GuardPolicy`]
//! into a [`nono::CapabilitySet`], applies the OS sandbox, and replaces the
//! process image with `<cmd...>` via `CommandExt::exec` (Unix).
//!
//! ## Fail-closed platform policy
//! - **Windows / unsupported OS:** refuses with exit code `126`.
//! - **Linux Landlock < ABI V4 (no `AccessNet` kernel network enforcement):**
//!   refuses fail-closed with a clear diagnostic unless the explicit escape hatch
//!   environment variable [`ALLOW_WEAK_NET_ENV`] (`THEUTH_GUARD_ALLOW_WEAK_NET=1`)
//!   is set (in which case filesystem Landlock still applies and network enforcement
//!   falls back to proxy env vars with an explicit stderr warning).

use std::path::PathBuf;

use access_rules::Fence;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::compile::CompiledPolicy;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::policy::GuardPolicy;

/// Exit code for unsupported platform / sandbox refusal / trampoline errors.
pub const EXIT_REFUSED: i32 = 126;
/// Exit code when `execvp` reports the target binary does not exist.
pub const EXIT_NOT_FOUND: i32 = 127;

/// Opt-in environment variable allowing Linux kernels with Landlock ABI < V4
/// (which lack kernel TCP network enforcement) to fall back to proxy-env-only
/// network confinement instead of refusing fail-closed.
///
/// Must be set to `"1"` to take effect.
pub const ALLOW_WEAK_NET_ENV: &str = "THEUTH_GUARD_ALLOW_WEAK_NET";

/// True when `val` explicitly enables weak-network fallback (`"1"`).
#[must_use]
pub fn allow_weak_net_from_value(val: Option<&str>) -> bool {
    val.is_some_and(|v| v.trim() == "1")
}

/// True when [`ALLOW_WEAK_NET_ENV`] is explicitly set to `"1"` in the process environment.
#[must_use]
pub fn allow_weak_net_from_env() -> bool {
    allow_weak_net_from_value(std::env::var(ALLOW_WEAK_NET_ENV).ok().as_deref())
}

/// Enforce that Linux Landlock supports ABI V4+ (`AccessNet`) unless `allow_weak_net` is true.
///
/// Pure helper (tested on all platforms) used by both [`ensure_guard_supported`] and Linux
/// [`apply_sandbox`].
pub fn check_linux_network_abi(
    has_network: bool,
    abi_version: &str,
    allow_weak_net: bool,
) -> anyhow::Result<()> {
    if has_network {
        return Ok(());
    }
    if allow_weak_net {
        return Ok(());
    }
    anyhow::bail!(
        "guard: sandboxed requires Linux Landlock ABI V4+ (kernel 6.7+) for kernel network \
         enforcement, but detected Landlock {abi_version} lacks AccessNet; refusing to start \
         without network confinement (set {ALLOW_WEAK_NET_ENV}=1 to explicitly allow \
         proxy-env-only fallback)"
    );
}

/// Parsed arguments for `t guard-exec --policy <file> -- <program> [args...]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecArgs {
    /// Path to the short-lived JSON [`GuardPolicy`] file.
    pub policy: PathBuf,
    /// Executable program to `execvp`.
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
}

/// Parse trampoline arguments (`--policy <file> [--] <program> [args...]`).
pub fn parse_args<I, S>(iter: I) -> Result<ExecArgs, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut args = iter.into_iter();
    let mut policy: Option<PathBuf> = None;
    let mut cmd: Vec<String> = Vec::new();
    let mut after_sep = false;

    while let Some(raw) = args.next() {
        let s = raw.as_ref();
        if after_sep {
            cmd.push(s.to_string());
            continue;
        }
        if s == "--" {
            after_sep = true;
            continue;
        }
        if s == "--policy" {
            let Some(val) = args.next() else {
                return Err("missing value after --policy".to_string());
            };
            policy = Some(PathBuf::from(val.as_ref()));
            continue;
        }
        if let Some(val) = s.strip_prefix("--policy=") {
            if val.is_empty() {
                return Err("empty value for --policy=".to_string());
            }
            policy = Some(PathBuf::from(val));
            continue;
        }
        if s.starts_with('-') && policy.is_none() {
            return Err(format!("unknown flag '{s}' before '--'"));
        }
        // First positional argument begins `<cmd...>`.
        cmd.push(s.to_string());
        after_sep = true;
    }

    let policy = policy.ok_or_else(|| "missing required --policy <file>".to_string())?;
    let mut cmd_iter = cmd.into_iter();
    let program = cmd_iter
        .next()
        .ok_or_else(|| "missing command after --".to_string())?;
    let rest: Vec<String> = cmd_iter.collect();

    Ok(ExecArgs {
        policy,
        program,
        args: rest,
    })
}

/// Check whether OS-level `guard: sandboxed` confinement is supported on this host
/// (checks strict/standard requirements, including Linux Landlock ABI >= V4 unless
/// `THEUTH_GUARD_ALLOW_WEAK_NET=1`).
pub fn ensure_guard_supported() -> anyhow::Result<()> {
    ensure_guard_supported_for_fence(Fence::Strict)
}

/// Check whether OS-level confinement for `fence` is supported on this host.
///
/// - On macOS: Seatbelt is supported for all fences.
/// - On Linux: `standard` and `strict` require Landlock ABI >= V4 (`AccessNet`) unless
///   `THEUTH_GUARD_ALLOW_WEAK_NET=1` is set; `open` leaves network unrestricted so only
///   filesystem confinement support is required.
pub fn ensure_guard_supported_for_fence(fence: Fence) -> anyhow::Result<()> {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = fence;
        anyhow::bail!(
            "guard: sandboxed is not supported on {}; set guard: off or run on macOS/Linux",
            std::env::consts::OS
        );
    }
    #[cfg(target_os = "macos")]
    {
        let _ = fence;
        let info = nono::Sandbox::support_info();
        if !info.is_supported {
            anyhow::bail!(
                "guard: sandboxed is not supported on {}: {}",
                info.platform,
                info.details
            );
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let info = nono::Sandbox::support_info();
        if !info.is_supported {
            anyhow::bail!(
                "guard: sandboxed is not supported on {}: {}",
                info.platform,
                info.details
            );
        }
        if fence >= Fence::Standard {
            let detected = nono::Sandbox::detect_abi().map_err(|e| {
                anyhow::anyhow!("guard: sandboxed failed to detect Linux Landlock ABI: {e}")
            })?;
            check_linux_network_abi(
                detected.has_network(),
                detected.version_string(),
                allow_weak_net_from_env(),
            )?;
        }
        Ok(())
    }
}

/// Entry point invoked by `crates/theuth/src/guard_cli.rs` (`t guard-exec`).
///
/// On success on Unix, replaces the current process via `execvp` and never returns.
/// On error or unsupported OS, prints a clear diagnostic to stderr and returns
/// `126` (or `127` if the target command was not found).
pub fn run<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let parsed = match parse_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("guard-exec: {err}");
            eprintln!("usage: t guard-exec --policy <file> -- <command> [args...]");
            return EXIT_REFUSED;
        }
    };

    run_parsed(parsed)
}

fn run_parsed(parsed: ExecArgs) -> i32 {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = std::fs::remove_file(&parsed.policy);
        eprintln!(
            "guard-exec: guard: sandboxed is not supported on {}; set guard: off or run on macOS/Linux",
            std::env::consts::OS
        );
        EXIT_REFUSED
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let policy = match GuardPolicy::read_and_unlink(&parsed.policy) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("guard-exec: failed to load policy: {err:#}");
                return EXIT_REFUSED;
            }
        };

        if let Err(err) = ensure_guard_supported_for_fence(policy.fence) {
            eprintln!("guard-exec: {err:#}");
            return EXIT_REFUSED;
        }

        let compiled = match crate::compile::compile_policy(&policy) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("guard-exec: failed to compile sandbox policy: {err:#}");
                return EXIT_REFUSED;
            }
        };

        if let Err(err) = apply_policy_sandbox(&policy, &compiled) {
            eprintln!("guard-exec: failed to apply OS sandbox: {err:#}");
            return EXIT_REFUSED;
        }

        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(&parsed.program)
            .args(&parsed.args)
            .exec();

        eprintln!("guard-exec: exec '{}' failed: {err}", parsed.program);
        if err.kind() == std::io::ErrorKind::NotFound {
            EXIT_NOT_FOUND
        } else {
            EXIT_REFUSED
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_policy_sandbox(policy: &GuardPolicy, compiled: &CompiledPolicy) -> anyhow::Result<()> {
    if policy.fence < Fence::Strict {
        let profile = compiled.seatbelt_profile.as_deref().ok_or_else(|| {
            anyhow::anyhow!("missing macOS Seatbelt profile for {} fence", policy.fence)
        })?;
        crate::seatbelt::apply_raw_seatbelt_profile(profile)?;
        return Ok(());
    }
    nono::Sandbox::apply_auto(&compiled.caps)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_policy_sandbox(policy: &GuardPolicy, compiled: &CompiledPolicy) -> anyhow::Result<()> {
    if policy.fence < Fence::Strict {
        let plan = crate::linux_ns::build_linux_mask_plan(policy);
        match crate::linux_ns::apply_linux_mount_mask(&plan) {
            Ok(()) => {
                // Mount namespace masks all deny_paths. In `open` fence with `read_only`, still
                // enforce read-only `/` via Landlock (network remains unrestricted, B9); in
                // `standard` fence, enforce both network and optional `read_only`.
                if let Some(post_caps) = crate::linux_ns::compile_linux_post_mask_caps(policy)? {
                    return apply_landlock_caps(&post_caps, policy.fence >= Fence::Standard);
                }
                return Ok(());
            }
            Err(reason) => {
                eprintln!(
                    "guard-exec: warning: linux-userns-fallback: {reason}; \
                     using Landlock allow-list of $HOME siblings minus deny_paths"
                );
                let fallback = crate::linux_ns::compile_linux_fallback_policy(policy, &reason)?;
                return apply_landlock_caps(&fallback.caps, policy.fence >= Fence::Standard);
            }
        }
    }

    apply_landlock_caps(&compiled.caps, true)
}

#[cfg(target_os = "linux")]
fn apply_landlock_caps(caps: &nono::CapabilitySet, require_network: bool) -> anyhow::Result<()> {
    let detected = nono::Sandbox::detect_abi()?;
    if require_network {
        let weak_ok = allow_weak_net_from_env();
        check_linux_network_abi(detected.has_network(), detected.version_string(), weak_ok)?;
    }

    if detected.has_network() {
        // Strict Landlock V4+ enforcement (refuses silent degradation).
        nono::Sandbox::apply_landlock_with_abi(caps, &detected)?;
        return Ok(());
    }

    // Reachable when `open` fence falls back to filesystem-only Landlock or when
    // THEUTH_GUARD_ALLOW_WEAK_NET=1 is explicitly set on ABI < V4.
    let fallback = nono::Sandbox::apply_auto_with_abi(caps, &detected)?;
    if require_network
        && let nono::sandbox::SeccompNetFallback::ProxyOnly { proxy_port, .. } = fallback
    {
        eprintln!(
            "guard-exec: warning: {ALLOW_WEAK_NET_ENV}=1 enabled on Linux Landlock {} (< V4); \
             network enforcement relies on proxy env (127.0.0.1:{proxy_port})",
            detected.version_string()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg_attr(not(unix), allow(unused_imports))]
    use std::collections::BTreeMap;

    #[test]
    fn parse_args_variants() {
        let p = parse_args(["--policy", "/tmp/p.json", "--", "bash", "-c", "echo hi"]).unwrap();
        assert_eq!(p.policy, PathBuf::from("/tmp/p.json"));
        assert_eq!(p.program, "bash");
        assert_eq!(p.args, vec!["-c", "echo hi"]);

        let p2 = parse_args(["--policy=/tmp/p2.json", "--", "/bin/cat", "-n", "a"]).unwrap();
        assert_eq!(p2.policy, PathBuf::from("/tmp/p2.json"));
        assert_eq!(p2.program, "/bin/cat");
        assert_eq!(p2.args, vec!["-n", "a"]);

        assert!(parse_args(["--", "echo", "hi"]).is_err());
        assert!(parse_args(["--policy", "/tmp/p.json", "--"]).is_err());
        assert!(parse_args(["--bogus", "x"]).is_err());
    }

    #[test]
    fn missing_policy_returns_126() {
        let rc = run([
            "--policy",
            "/nonexistent/guard-policy-missing.json",
            "--",
            "/bin/true",
        ]);
        assert_eq!(rc, EXIT_REFUSED);
    }

    #[test]
    fn linux_landlock_below_v4_refuses_unless_allow_weak_net_set() {
        // ABI >= V4 succeeds without escape hatch.
        assert!(check_linux_network_abi(true, "V4", false).is_ok());

        // ABI < V4 refuses fail-closed with clear error naming THEUTH_GUARD_ALLOW_WEAK_NET.
        let err = check_linux_network_abi(false, "V3", false).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("V4+"), "error should mention V4+: {msg}");
        assert!(
            msg.contains("V3"),
            "error should mention detected ABI: {msg}"
        );
        assert!(
            msg.contains(ALLOW_WEAK_NET_ENV),
            "error should document {ALLOW_WEAK_NET_ENV}: {msg}"
        );

        // Explicit opt-in allows fallback.
        assert!(check_linux_network_abi(false, "V3", true).is_ok());

        // Value parser requires exact "1".
        assert!(allow_weak_net_from_value(Some("1")));
        assert!(allow_weak_net_from_value(Some(" 1 ")));
        assert!(!allow_weak_net_from_value(Some("0")));
        assert!(!allow_weak_net_from_value(Some("true")));
        assert!(!allow_weak_net_from_value(None));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn make_test_policy(
        fake_home: &std::path::Path,
        config_dir: &std::path::Path,
        cwd: &std::path::Path,
    ) -> GuardPolicy {
        GuardPolicy {
            version: crate::policy::POLICY_VERSION,
            session: runtime::SessionId::new(),
            env_names: vec!["integration-test".to_string()],
            config_dir: config_dir.to_path_buf(),
            cwd: cwd.to_path_buf(),
            tmp_dir: Some(config_dir.join("tmp")),
            shell_state_file: None,
            read_only: false,
            is_pty: false,
            fence: Fence::Strict,
            deny_paths: Vec::new(),
            relay_ports: Vec::new(),
            paths: Vec::new(),
            presets: Vec::new(),
            sockets: Vec::new(),
            keychain: false,
            allow_listen: Vec::new(),
            direct_allows: Vec::new(),
            ca_paths: Vec::new(),
            env_vars: BTreeMap::new(),
            proxy_port: None,
            path_env: Some("/usr/bin:/bin:/opt/homebrew/bin".to_string()),
            data_dir: Some(fake_home.join(".theuth")),
            home_dir: Some(fake_home.to_path_buf()),
        }
    }

    /// Fork a single-purpose child, apply the compiled Seatbelt/Landlock sandbox, and
    /// run `child_fn` (returning the exit code passed to `_exit`).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn run_in_sandboxed_child<F>(
        policy: &GuardPolicy,
        config_dir: &std::path::Path,
        child_fn: F,
    ) -> i32
    where
        F: FnOnce() -> i32,
    {
        use std::os::unix::process::ExitStatusExt;

        let policy_path = config_dir.join(format!(".test-policy-{}.json", uuid::Uuid::now_v7()));
        policy.write_private(&policy_path).unwrap();

        // SAFETY: test-only single-purpose fork followed immediately by sandbox apply + exit.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            let loaded = match GuardPolicy::read_and_unlink(&policy_path) {
                Ok(p) => p,
                Err(_) => unsafe { libc::_exit(91) },
            };
            let compiled = match crate::compile::compile_policy(&loaded) {
                Ok(c) => c,
                Err(_) => unsafe { libc::_exit(92) },
            };
            if apply_policy_sandbox(&loaded, &compiled).is_err() {
                unsafe { libc::_exit(93) };
            }
            let rc = child_fn();
            unsafe { libc::_exit(rc) };
        }

        let mut status: libc::c_int = 0;
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(waited, pid);
        let exit = std::process::ExitStatus::from_raw(status);
        assert!(
            !policy_path.exists(),
            "policy file should have been unlinked"
        );
        exit.code().unwrap_or(-1)
    }

    /// Integration test: applies a real OS sandbox (macOS Seatbelt / Linux Landlock)
    /// in a child process and verifies reading a fake `~/.aws/credentials` fails with EPERM.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn sandbox_blocks_fake_aws_credentials_with_eperm() {
        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let aws_dir = fake_home.join(".aws");
        let creds = aws_dir.join("credentials");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        let allowed_file = cwd.join("hello.txt");
        let data_dir = fake_home.join(".theuth");

        for d in [&fake_home, &aws_dir, &config_dir, &tmp_dir, &cwd, &data_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&creds, "FAKE_DO_NOT_READ\n").unwrap();
        std::fs::write(&allowed_file, "ok\n").unwrap();

        let policy = make_test_policy(&fake_home, &config_dir, &cwd);
        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            if std::fs::read_to_string(&allowed_file).ok().as_deref() != Some("ok\n") {
                return 20;
            }
            match std::fs::read_to_string(&creds) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(libc::EPERM)
                        || e.raw_os_error() == Some(libc::EACCES) =>
                {
                    0
                }
                Err(_) => 21,
                Ok(_) => 22,
            }
        });
        assert_eq!(
            rc, 0,
            "sandboxed child did not observe expected EPERM (rc={rc})"
        );
    }

    /// B1 real-Seatbelt/Landlock test: `toolchain-caches` preset lets a guarded process
    /// write `~/.cache/x` under a fake HOME while `~/.aws/credentials` stays denied.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_cache_preset_allows_writing_cache_under_fake_home() {
        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let cache_dir = fake_home.join(".cache");
        let aws_dir = fake_home.join(".aws");
        let creds = aws_dir.join("credentials");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        for d in [
            &fake_home,
            &cache_dir,
            &aws_dir,
            &config_dir,
            &tmp_dir,
            &cwd,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&creds, "SECRET\n").unwrap();

        let mut policy = make_test_policy(&fake_home, &config_dir, &cwd);
        policy.presets = vec![crate::presets::PRESET_TOOLCHAIN_CACHES.to_string()];

        let target = cache_dir.join("x");
        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            if std::fs::write(&target, "cached-ok\n").is_err() {
                return 10;
            }
            if std::fs::read_to_string(&target).ok().as_deref() != Some("cached-ok\n") {
                return 11;
            }
            // Credentials outside cache preset must remain denied.
            if std::fs::read_to_string(&creds).is_ok() {
                return 12;
            }
            0
        });
        assert_eq!(rc, 0, "cache preset test failed (rc={rc})");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "cached-ok\n");
    }

    /// B3 real-Seatbelt/Landlock test: explicit socket grant allows connecting to a temp
    /// Unix domain socket, and omitting the grant denies connection with EPERM.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_socket_grant_allows_connect_and_denies_without() {
        use std::io::Write;
        use std::os::unix::net::{UnixListener, UnixStream};

        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        for d in [&fake_home, &config_dir, &tmp_dir, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }

        let sock_path = root.path().join("s.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let accept_thread = std::thread::spawn(move || {
            if let Ok((mut conn, _)) = listener.accept() {
                let _ = conn.write_all(b"pong");
            }
        });

        // 1. Without socket grant: connect must fail with EPERM / PermissionDenied.
        let denied_policy = make_test_policy(&fake_home, &config_dir, &cwd);
        let rc_denied = run_in_sandboxed_child(&denied_policy, &config_dir, || {
            match UnixStream::connect(&sock_path) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(libc::EPERM)
                        || e.raw_os_error() == Some(libc::EACCES) =>
                {
                    0
                }
                Err(_) => 31,
                Ok(_) => 32,
            }
        });
        assert_eq!(
            rc_denied, 0,
            "socket connect without grant should fail with EPERM (rc={rc_denied})"
        );

        // 2. With socket grant via `$SSH_AUTH_SOCK`: connect succeeds and receives "pong".
        let mut allowed_policy = make_test_policy(&fake_home, &config_dir, &cwd);
        allowed_policy.sockets = vec![PathBuf::from("$SSH_AUTH_SOCK")];
        allowed_policy.env_vars.insert(
            "SSH_AUTH_SOCK".to_string(),
            sock_path.to_string_lossy().into_owned(),
        );
        let rc_allowed = run_in_sandboxed_child(&allowed_policy, &config_dir, || {
            use std::io::Read;
            let Ok(mut stream) = UnixStream::connect(&sock_path) else {
                return 40;
            };
            let mut buf = [0u8; 4];
            if stream.read_exact(&mut buf).is_err() {
                return 41;
            }
            if &buf != b"pong" {
                return 42;
            }
            0
        });
        let _ = accept_thread.join();
        assert_eq!(
            rc_allowed, 0,
            "socket connect with grant should succeed (rc={rc_allowed})"
        );
    }

    /// B4/B5 real-Seatbelt/Landlock test: direct `127.0.0.1:PORT` allow permits connecting
    /// to a local TCP listener on a non-proxy port, while a non-allowed port is denied.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_direct_ip_port_allows_local_tcp_listener_on_non_proxy_port() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        for d in [&fake_home, &config_dir, &tmp_dir, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }

        let allowed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let allowed_addr = allowed_listener.local_addr().unwrap();
        let denied_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let denied_addr = denied_listener.local_addr().unwrap();
        // Dummy proxy port (distinct from both listeners).
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();

        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = allowed_listener.accept() {
                let _ = s.write_all(b"direct-ok");
            }
        });

        let mut policy = make_test_policy(&fake_home, &config_dir, &cwd);
        policy.proxy_port = Some(proxy_port);
        policy.direct_allows = vec![crate::policy::DirectAllow {
            target: "localhost".to_string(),
            port: allowed_addr.port(),
            loopback: true,
        }];

        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            let Ok(mut s) = TcpStream::connect(allowed_addr) else {
                return 50;
            };
            let mut buf = [0u8; 9];
            if s.read_exact(&mut buf).is_err() || &buf != b"direct-ok" {
                return 51;
            }
            // Connecting to a non-allowed local port must fail with EPERM/EACCES.
            match TcpStream::connect(denied_addr) {
                Ok(_) => 52,
                Err(_) => 0,
            }
        });
        let _ = srv.join();
        drop(denied_listener);
        drop(proxy_listener);
        assert_eq!(rc, 0, "direct ip:port test failed (rc={rc})");
    }

    /// B8 real-Seatbelt/Landlock test: `git commit` inside a temp linked git worktree
    /// succeeds under guard using the automatically granted git common dir subpaths.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_worktree_git_commit_succeeds_under_guard() {
        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let main_repo = root.path().join("main-repo");
        let worktree = root.path().join("wt-branch");
        for d in [&fake_home, &config_dir, &tmp_dir, &main_repo] {
            std::fs::create_dir_all(d).unwrap();
        }

        let run_git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("HOME", &fake_home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&main_repo, &["init", "-b", "main"]);
        std::fs::write(main_repo.join("base.txt"), "base\n").unwrap();
        run_git(&main_repo, &["add", "base.txt"]);
        run_git(
            &main_repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "initial",
            ],
        );
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "wt-feat",
                worktree.to_str().unwrap(),
            ],
        );

        let policy = make_test_policy(&fake_home, &config_dir, &worktree);
        let wt_clone = worktree.clone();
        let home_clone = fake_home.clone();
        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            if std::fs::write(wt_clone.join("change.txt"), "from-sandbox\n").is_err() {
                return 60;
            }
            let add_ok = std::process::Command::new("git")
                .args(["add", "change.txt"])
                .current_dir(&wt_clone)
                .env("HOME", &home_clone)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .is_ok_and(|s| s.success());
            if !add_ok {
                return 61;
            }
            let commit_ok = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "-m",
                    "sandboxed worktree commit",
                ])
                .current_dir(&wt_clone)
                .env("HOME", &home_clone)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .is_ok_and(|s| s.success());
            if !commit_ok {
                return 62;
            }
            0
        });
        assert_eq!(rc, 0, "worktree git commit under guard failed (rc={rc})");

        let log = std::process::Command::new("git")
            .args(["log", "-1", "--pretty=%s"])
            .current_dir(&worktree)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&log.stdout).trim(),
            "sandboxed worktree commit"
        );
    }

    /// §20.3 real-Seatbelt test: `open` fence lets a sandboxed process read `~/Documents/x`
    /// under a fake HOME while `~/.aws/credentials` fails with EPERM.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_open_fence_allows_documents_and_denies_aws_credentials() {
        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let docs = fake_home.join("Documents");
        let doc_file = docs.join("x");
        let aws_dir = fake_home.join(".aws");
        let creds = aws_dir.join("credentials");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");

        for d in [&fake_home, &docs, &aws_dir, &config_dir, &tmp_dir, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&doc_file, "hello-docs\n").unwrap();
        std::fs::write(&creds, "FAKE_SECRET_DO_NOT_READ\n").unwrap();

        let mut policy = make_test_policy(&fake_home, &config_dir, &cwd);
        policy.fence = Fence::Open;
        policy.deny_paths = vec![PathBuf::from("~/.aws/credentials")];

        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            if std::fs::read_to_string(&doc_file).ok().as_deref() != Some("hello-docs\n") {
                return 70;
            }
            match std::fs::read_to_string(&creds) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(libc::EPERM)
                        || e.raw_os_error() == Some(libc::EACCES) =>
                {
                    0
                }
                // On Linux mountns `/dev/null` bind mask, reading returns empty string (no secret).
                #[cfg(target_os = "linux")]
                Ok(s) if s.is_empty() => 0,
                Err(_) => 71,
                Ok(_) => 72,
            }
        });
        assert_eq!(rc, 0, "open fence test failed (rc={rc})");
    }

    /// §20.3 real-Seatbelt test: `standard` fence denies a connection to an unlisted private IP
    /// (both directly at the kernel level and via the session proxy), while still allowing
    /// normal reads like `~/Documents/x` and denying `~/.aws/credentials`.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_standard_fence_denies_unlisted_private_ip() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let docs = fake_home.join("Documents");
        let doc_file = docs.join("x");
        let aws_dir = fake_home.join(".aws");
        let creds = aws_dir.join("credentials");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        for d in [&fake_home, &docs, &aws_dir, &config_dir, &tmp_dir, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&doc_file, "std-docs\n").unwrap();
        std::fs::write(&creds, "FAKE_SECRET\n").unwrap();

        // Bind an unlisted private loopback listener (127.0.0.1) to prove direct private connects fail.
        let unlisted_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let unlisted_addr = unlisted_listener.local_addr().unwrap();

        // Start a real SessionProxy in Standard fence (no private rules listed).
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let proxy_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let rules = crate::rules::HostRuleSet::parse_all_with_fence(
                    std::iter::empty::<&str>(),
                    Fence::Standard,
                )
                .unwrap();
                let proxy = crate::proxy::SessionProxy::start(runtime::SessionId::new(), rules)
                    .await
                    .unwrap();
                let _ = port_tx.send(proxy.port());
                // Wait until test finishes while yielding to accept connections.
                loop {
                    if stop_rx.try_recv().is_ok() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                proxy.shutdown();
            });
        });
        let proxy_port = port_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));

        let mut policy = make_test_policy(&fake_home, &config_dir, &cwd);
        policy.fence = Fence::Standard;
        policy.proxy_port = Some(proxy_port);
        policy.deny_paths = vec![PathBuf::from("~/.aws/credentials")];

        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            // 1. Normal files readable; denied credential unreadable.
            if std::fs::read_to_string(&doc_file).ok().as_deref() != Some("std-docs\n") {
                return 80;
            }
            if std::fs::read_to_string(&creds).is_ok_and(|s| !s.is_empty()) {
                return 81;
            }
            // 2. Direct connect to unlisted private loopback port must fail at kernel level.
            if TcpStream::connect(unlisted_addr).is_ok() {
                return 82;
            }
            // 3. Direct connect to unlisted RFC 1918 private IP must fail at kernel level.
            let priv_addr: std::net::SocketAddr = "192.168.1.1:80".parse().unwrap();
            if TcpStream::connect_timeout(&priv_addr, std::time::Duration::from_millis(200)).is_ok()
            {
                return 83;
            }
            // 4. Proxied CONNECT to unlisted private IP (192.168.1.1:80) must return HTTP 403.
            let Ok(mut s) = TcpStream::connect(("127.0.0.1", proxy_port)) else {
                return 84;
            };
            let req = b"CONNECT 192.168.1.1:80 HTTP/1.1\r\nHost: 192.168.1.1:80\r\n\r\n";
            if s.write_all(req).is_err() {
                return 85;
            }
            let mut buf = [0u8; 256];
            let Ok(n) = s.read(&mut buf) else {
                return 86;
            };
            let resp = String::from_utf8_lossy(&buf[..n]);
            if !resp.starts_with("HTTP/1.1 403") {
                return 87;
            }
            0
        });

        let _ = stop_tx.send(());
        let _ = proxy_thread.join();
        drop(unlisted_listener);
        assert_eq!(
            rc, 0,
            "standard fence private-IP denial test failed (rc={rc})"
        );
    }

    /// §23.3 real-Seatbelt test: loopback relay lets an `nc`-style TCP connect to
    /// `localhost:N` reach a test listener while connecting to any other port fails.
    #[test]
    #[ignore = "invokes real OS sandbox (Seatbelt/Landlock) in a forked subprocess"]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn seatbelt_relay_reaches_test_listener_and_blocks_other_ports() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let root = tempfile::tempdir().unwrap();
        let fake_home = root.path().join("home");
        let config_dir = root.path().join("cfg");
        let tmp_dir = config_dir.join("tmp");
        let cwd = root.path().join("work");
        for d in [&fake_home, &config_dir, &tmp_dir, &cwd] {
            std::fs::create_dir_all(d).unwrap();
        }

        // Target listener that the relay forwards to.
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target_listener.local_addr().unwrap().port();
        let target_thread = std::thread::spawn(move || {
            if let Ok((mut s, _)) = target_listener.accept() {
                let mut buf = [0u8; 11];
                if s.read_exact(&mut buf).is_ok() {
                    let _ = s.write_all(&buf);
                }
            }
        });

        // Another listener on a different port that MUST remain unreachable from the sandbox.
        let other_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let other_addr = other_listener.local_addr().unwrap();

        // Start a real SessionRelays forwarding `127.0.0.1:N` -> `127.0.0.1:<target_port>`.
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let relay_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let rules = std::sync::Arc::new(parking_lot::RwLock::new(
                    crate::rules::HostRuleSet::parse_all_with_fence(
                        [format!("127.0.0.1:{target_port}")],
                        Fence::Standard,
                    )
                    .unwrap(),
                ));
                let relays = crate::relay::SessionRelays::new(
                    runtime::SessionId::new(),
                    std::sync::Arc::new(crate::proxy::SystemResolver),
                    rules.clone(),
                );
                let targets = rules.read().relay_targets();
                relays.sync(&targets).await.unwrap();
                let local_port = relays.infos()[0].local_port;
                let _ = port_tx.send(local_port);
                loop {
                    if stop_rx.try_recv().is_ok() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                relays.shutdown();
            });
        });
        let relay_port = port_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));

        // Grant ONLY `relay_port` (no direct_allows, no other ports).
        let mut policy = make_test_policy(&fake_home, &config_dir, &cwd);
        policy.fence = Fence::Standard;
        policy.relay_ports = vec![relay_port];

        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            // 1. `nc`-style raw TCP connect to `127.0.0.1:<relay_port>` reaches target listener.
            let Ok(mut s) = TcpStream::connect(("127.0.0.1", relay_port)) else {
                return 90;
            };
            if s.write_all(b"hello-relay").is_err() {
                return 91;
            }
            let mut buf = [0u8; 11];
            if s.read_exact(&mut buf).is_err() || &buf != b"hello-relay" {
                return 92;
            }
            // 2. Connecting to another port MUST be denied by Seatbelt/Landlock.
            if TcpStream::connect(other_addr).is_ok() {
                return 93;
            }
            // 3. Even connecting directly to `target_port` (bypassing relay) MUST be denied.
            if TcpStream::connect(("127.0.0.1", target_port)).is_ok() {
                return 94;
            }
            0
        });

        let _ = stop_tx.send(());
        let _ = relay_thread.join();
        let _ = target_thread.join();
        drop(other_listener);
        assert_eq!(rc, 0, "relay Seatbelt test failed (rc={rc})");
    }
}
