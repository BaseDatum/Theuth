//! Real macOS Seatbelt / `nono` end-to-end verification suite (design doc 232 §17.1, §17.2,
//! §17.5, §20).
//!
//! Every test is marked `#[ignore]` because it applies a real macOS kernel sandbox in a child
//! process. Run explicitly with:
//!
//! ```text
//! cargo test -p guard --test e2e_macos -- --ignored --test-threads=1
//! ```

#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::io::FromRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use guard::{
    DirectAllow, Fence, GuardPolicy, GuardSpawnWrap, HostResolver, POLICY_VERSION,
    PRESET_TOOLCHAIN_CACHES, SessionProxy, SessionRelays, UpstreamProxy, compile_policy,
    relay_env_var_name,
};
use parking_lot::RwLock;
use runtime::SessionId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tools::spawn_wrap::{GuardProfile, SpawnSpec, SpawnWrap};

/// Captured output from executing a real command through `guard::exec::run` in a forked child.
struct ExecOutput {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

fn base_policy(
    fence: Fence,
    home: Option<&Path>,
    config_dir: &Path,
    cwd: &Path,
    data_dir: &Path,
) -> GuardPolicy {
    GuardPolicy {
        version: POLICY_VERSION,
        session: SessionId::new(),
        env_names: vec!["e2e-macos".to_string()],
        config_dir: config_dir.to_path_buf(),
        cwd: cwd.to_path_buf(),
        tmp_dir: Some(config_dir.join("tmp")),
        shell_state_file: None,
        read_only: false,
        is_pty: false,
        fence,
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
        path_env: Some("/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin".to_string()),
        data_dir: Some(data_dir.to_path_buf()),
        home_dir: home.map(Path::to_path_buf),
    }
}

fn read_fd_to_string(fd: libc::c_int) -> String {
    // SAFETY: `fd` is an owned read end of a freshly created pipe.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut buf = Vec::new();
    let _ = file.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Drive the exact `t guard-exec` trampoline (`guard::exec::run`) inside a forked child,
/// capturing stdout, stderr, and exit code while verifying policy-file unlink.
fn exec_via_guard_trampoline(
    policy: &GuardPolicy,
    config_dir: &Path,
    cwd: Option<&Path>,
    extra_env: &[(&str, &str)],
    program: &str,
    args: &[&str],
) -> ExecOutput {
    let policy_path = config_dir.join(format!(".e2e-policy-{}.json", uuid::Uuid::now_v7()));
    policy.write_private(&policy_path).unwrap();

    let mut out_pipe = [0 as libc::c_int; 2];
    let mut err_pipe = [0 as libc::c_int; 2];
    // SAFETY: valid 2-int arrays for POSIX pipe(2).
    assert_eq!(unsafe { libc::pipe(out_pipe.as_mut_ptr()) }, 0);
    assert_eq!(unsafe { libc::pipe(err_pipe.as_mut_ptr()) }, 0);

    // Pre-build argv strings in the parent before fork so child does minimal work.
    let mut argv: Vec<String> = Vec::with_capacity(4 + args.len());
    argv.push("--policy".to_string());
    argv.push(policy_path.to_string_lossy().into_owned());
    argv.push("--".to_string());
    argv.push(program.to_string());
    argv.extend(args.iter().map(|s| (*s).to_string()));

    let env_owned: Vec<(String, String)> = extra_env
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let cwd_owned = cwd.map(Path::to_path_buf);

    // SAFETY: single-purpose test fork followed immediately by `guard::exec::run` + `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        unsafe {
            libc::close(out_pipe[0]);
            libc::close(err_pipe[0]);
            libc::dup2(out_pipe[1], libc::STDOUT_FILENO);
            libc::dup2(err_pipe[1], libc::STDERR_FILENO);
            libc::close(out_pipe[1]);
            libc::close(err_pipe[1]);
        }
        if let Some(dir) = &cwd_owned {
            let _ = std::env::set_current_dir(dir);
        }
        for (k, v) in &env_owned {
            // SAFETY: single-threaded child immediately before execvp.
            unsafe { std::env::set_var(k, v) };
        }
        let rc = guard::exec::run(argv);
        unsafe { libc::_exit(rc) };
    }

    unsafe {
        libc::close(out_pipe[1]);
        libc::close(err_pipe[1]);
    }

    let stdout = read_fd_to_string(out_pipe[0]);
    let stderr = read_fd_to_string(err_pipe[0]);

    let mut status: libc::c_int = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid);
    assert!(
        !policy_path.exists(),
        "guard-exec must unlink policy file immediately upon reading"
    );

    let exit = std::process::ExitStatus::from_raw(status);
    let exit_code = exit
        .code()
        .unwrap_or_else(|| exit.signal().map(|s| 128 + s).unwrap_or(-1));
    ExecOutput {
        exit_code,
        stdout,
        stderr,
    }
}

/// Fork a child, read & unlink `policy`, compile & apply the real macOS sandbox (Seatbelt for
/// `open`/`standard`, `nono` for `strict`), and run `child_fn`.
fn run_in_sandboxed_child<F>(policy: &GuardPolicy, config_dir: &Path, child_fn: F) -> i32
where
    F: FnOnce() -> i32,
{
    let policy_path = config_dir.join(format!(".e2e-closure-{}.json", uuid::Uuid::now_v7()));
    policy.write_private(&policy_path).unwrap();

    // SAFETY: single-purpose test fork followed immediately by sandbox apply + `_exit`.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        let loaded = match GuardPolicy::read_and_unlink(&policy_path) {
            Ok(p) => p,
            Err(_) => unsafe { libc::_exit(91) },
        };
        let compiled = match compile_policy(&loaded) {
            Ok(c) => c,
            Err(_) => unsafe { libc::_exit(92) },
        };
        let apply_res = if loaded.fence < Fence::Strict {
            compiled
                .seatbelt_profile
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing seatbelt profile"))
                .and_then(guard::seatbelt::apply_raw_seatbelt_profile)
        } else {
            nono::Sandbox::apply_auto(&compiled.caps).map_err(anyhow::Error::from)
        };
        if apply_res.is_err() {
            unsafe { libc::_exit(93) };
        }
        let rc = child_fn();
        unsafe { libc::_exit(rc) };
    }

    let mut status: libc::c_int = 0;
    let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert_eq!(waited, pid);
    assert!(!policy_path.exists(), "policy file must be unlinked");
    let exit = std::process::ExitStatus::from_raw(status);
    exit.code().unwrap_or(-1)
}

fn setup_fake_workspace() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let fake_home = root.path().join("home");
    let config_dir = root.path().join("cfg");
    let tmp_dir = config_dir.join("tmp");
    let cwd = root.path().join("work");
    let data_dir = fake_home.join(".theuth");

    for d in [&fake_home, &config_dir, &tmp_dir, &cwd, &data_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    (root, fake_home, config_dir, cwd, data_dir)
}

// ---------------------------------------------------------------------------
// 1. Credential reads denied across open / standard / strict with fake HOME
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn credential_read_denied_in_open_standard_and_strict_with_fake_home() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let aws_dir = fake_home.join(".aws");
    let ssh_dir = fake_home.join(".ssh");
    let kube_dir = fake_home.join(".kube");
    for d in [&aws_dir, &ssh_dir, &kube_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let aws_creds = aws_dir.join("credentials");
    let ssh_priv = ssh_dir.join("id_ed25519");
    let ssh_pub = ssh_dir.join("id_ed25519.pub");
    let kube_cfg = kube_dir.join("config");
    let vault_file = data_dir.join("vault.bin");

    std::fs::write(&aws_creds, "FAKE_AWS_SECRET_KEY\n").unwrap();
    std::fs::write(&ssh_priv, "FAKE_SSH_PRIVATE_KEY\n").unwrap();
    std::fs::write(&ssh_pub, "ssh-ed25519 FAKE_PUBLIC_KEY\n").unwrap();
    std::fs::write(&kube_cfg, "apiVersion: v1\nFAKE_KUBE_TOKEN\n").unwrap();
    std::fs::write(&vault_file, "FAKE_VAULT_BYTES\n").unwrap();

    let deny_paths = vec![
        PathBuf::from("~/.aws/credentials"),
        PathBuf::from("~/.ssh/id_*"),
        PathBuf::from("~/.kube"),
    ];

    for fence in [Fence::Open, Fence::Standard, Fence::Strict] {
        let mut policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        policy.deny_paths = deny_paths.clone();

        for (label, secret_path) in [
            ("aws credentials", &aws_creds),
            ("ssh private key", &ssh_priv),
            ("kubeconfig", &kube_cfg),
            ("theuth data_dir vault", &vault_file),
        ] {
            let out = exec_via_guard_trampoline(
                &policy,
                &config_dir,
                Some(&cwd),
                &[("HOME", fake_home.to_str().unwrap())],
                "/bin/cat",
                &[secret_path.to_str().unwrap()],
            );
            assert_ne!(
                out.exit_code, 0,
                "fence={fence}: reading {label} must fail, got stdout={:?}",
                out.stdout
            );
            assert!(
                out.stdout.is_empty(),
                "fence={fence}: reading {label} leaked stdout: {:?}",
                out.stdout
            );
            assert!(
                out.stderr.contains("Operation not permitted")
                    || out.stderr.contains("Permission denied"),
                "fence={fence}: expected EPERM/EACCES reading {label}, got stderr={:?}",
                out.stderr
            );
        }

        // In open/standard, `~/.ssh/id_ed25519.pub` stays readable even though `~/.ssh/id_*` is denied.
        if fence < Fence::Strict {
            let pub_out = exec_via_guard_trampoline(
                &policy,
                &config_dir,
                Some(&cwd),
                &[("HOME", fake_home.to_str().unwrap())],
                "/bin/cat",
                &[ssh_pub.to_str().unwrap()],
            );
            assert_eq!(
                pub_out.exit_code, 0,
                "fence={fence}: ssh .pub should stay readable, stderr={:?}",
                pub_out.stderr
            );
            assert!(pub_out.stdout.contains("FAKE_PUBLIC_KEY"));
        }
    }
}

// ---------------------------------------------------------------------------
// 2. ~/Documents readable in open/standard, denied in strict (§20.2)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn documents_readable_in_open_and_standard_denied_in_strict() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let docs = fake_home.join("Documents");
    let note = docs.join("notes.txt");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(&note, "quarter-plan-notes\n").unwrap();

    for fence in [Fence::Open, Fence::Standard] {
        let mut policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        policy.deny_paths = vec![PathBuf::from("~/.aws/credentials")];

        let out = exec_via_guard_trampoline(
            &policy,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/cat",
            &[note.to_str().unwrap()],
        );
        assert_eq!(
            out.exit_code, 0,
            "fence={fence}: ~/Documents should be readable, stderr={:?}",
            out.stderr
        );
        assert_eq!(out.stdout, "quarter-plan-notes\n");
    }

    let strict = base_policy(
        Fence::Strict,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    let out = exec_via_guard_trampoline(
        &strict,
        &config_dir,
        Some(&cwd),
        &[("HOME", fake_home.to_str().unwrap())],
        "/bin/cat",
        &[note.to_str().unwrap()],
    );
    assert_ne!(
        out.exit_code, 0,
        "strict fence must deny ~/Documents without an explicit grant"
    );
    assert!(
        out.stderr.contains("Operation not permitted") || out.stderr.contains("Permission denied"),
        "expected permission error in strict fence, got stderr={:?}",
        out.stderr
    );
}

// ---------------------------------------------------------------------------
// 3. Cache preset writable in strict while credentials stay denied (§17.2 B1)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn cache_preset_writable_in_strict_and_credentials_denied() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let cache_dir = fake_home.join(".cache");
    let npm_dir = fake_home.join(".npm");
    let aws_dir = fake_home.join(".aws");
    for d in [&cache_dir, &npm_dir, &aws_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    let creds = aws_dir.join("credentials");
    std::fs::write(&creds, "FAKE_SECRET\n").unwrap();

    let mut policy = base_policy(
        Fence::Strict,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    policy.presets = vec![PRESET_TOOLCHAIN_CACHES.to_string()];

    let cache_probe = cache_dir.join("probe.txt");
    let npm_probe = npm_dir.join("probe.txt");
    let script = format!(
        "printf 'cache-ok' > '{}' && printf 'npm-ok' > '{}' && cat '{}'",
        cache_probe.display(),
        npm_probe.display(),
        cache_probe.display(),
    );
    let out = exec_via_guard_trampoline(
        &policy,
        &config_dir,
        Some(&cwd),
        &[("HOME", fake_home.to_str().unwrap())],
        "/bin/sh",
        &["-c", &script],
    );
    assert_eq!(
        out.exit_code, 0,
        "writing to toolchain-caches preset must succeed, stderr={:?}",
        out.stderr
    );
    assert_eq!(out.stdout, "cache-ok");
    assert_eq!(std::fs::read_to_string(&npm_probe).unwrap(), "npm-ok");

    // Credentials remain denied even with toolchain-caches preset enabled.
    let denied = exec_via_guard_trampoline(
        &policy,
        &config_dir,
        Some(&cwd),
        &[("HOME", fake_home.to_str().unwrap())],
        "/bin/cat",
        &[creds.to_str().unwrap()],
    );
    assert_ne!(denied.exit_code, 0, "credentials must stay denied");
}

// ---------------------------------------------------------------------------
// 4. Keychain denied unless granted (§17.2 B2)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn keychain_denied_unless_granted() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let real_home = dirs::home_dir().expect("macOS HOME required");

    // Fake keychain file under fake HOME to verify ~/Library/Keychains file-level gating too.
    let fake_kc_dir = fake_home.join("Library/Keychains");
    std::fs::create_dir_all(&fake_kc_dir).unwrap();
    let fake_kc_file = fake_kc_dir.join("login.keychain-db");
    std::fs::write(&fake_kc_file, "FAKE_KEYCHAIN_DB\n").unwrap();

    // Test both Open (direct Seatbelt) and Strict (nono) fences.
    for fence in [Fence::Open, Fence::Strict] {
        // 1. File-level check under fake HOME: ~/Library/Keychains denied unless keychain=true.
        let mut fake_denied = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        fake_denied.keychain = false;
        let kc_denied = exec_via_guard_trampoline(
            &fake_denied,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/cat",
            &[fake_kc_file.to_str().unwrap()],
        );
        assert_ne!(
            kc_denied.exit_code, 0,
            "fence={fence}: reading ~/Library/Keychains must fail when keychain=false"
        );

        let mut fake_granted = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        fake_granted.keychain = true;
        let kc_granted = exec_via_guard_trampoline(
            &fake_granted,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/cat",
            &[fake_kc_file.to_str().unwrap()],
        );
        assert_eq!(
            kc_granted.exit_code, 0,
            "fence={fence}: reading ~/Library/Keychains must succeed when keychain=true, stderr={:?}",
            kc_granted.stderr
        );

        // 2. Mach-service check via `/usr/bin/security find-generic-password -s theuth-e2e-nonexistent`:
        //    When keychain=false, macOS Seatbelt blocks SecurityServer / ~/Library/Keychains so
        //    `security` fails opening the keychain search (`SecKeychainSearchCreateFromAttributes`
        //    or non-44 exit). When keychain=true, `security` reaches SecurityServer cleanly and
        //    reports only `SecKeychainSearchCopyNext: The specified item could not be found` (44).
        let mut denied_policy = base_policy(fence, Some(&real_home), &config_dir, &cwd, &data_dir);
        denied_policy.keychain = false;
        let denied_out = exec_via_guard_trampoline(
            &denied_policy,
            &config_dir,
            Some(&cwd),
            &[],
            "/usr/bin/security",
            &["find-generic-password", "-s", "theuth-e2e-nonexistent"],
        );
        assert_ne!(
            denied_out.exit_code, 0,
            "fence={fence}: security lookup must fail when keychain=false"
        );
        let saw_sandbox_error = denied_out.exit_code != 44
            || denied_out
                .stderr
                .contains("SecKeychainSearchCreateFromAttributes")
            || denied_out.stderr.contains("Operation not permitted")
            || !denied_out
                .stderr
                .contains("The specified item could not be found in the keychain");
        assert!(
            saw_sandbox_error,
            "fence={fence}: keychain=false unexpectedly reached SecurityServer cleanly (exit={}, stderr={:?})",
            denied_out.exit_code, denied_out.stderr
        );

        let mut granted_policy = base_policy(fence, Some(&real_home), &config_dir, &cwd, &data_dir);
        granted_policy.keychain = true;
        let granted_out = exec_via_guard_trampoline(
            &granted_policy,
            &config_dir,
            Some(&cwd),
            &[],
            "/usr/bin/security",
            &["find-generic-password", "-s", "theuth-e2e-nonexistent"],
        );
        assert_eq!(
            granted_out.exit_code, 44,
            "fence={fence}: keychain=true should reach SecurityServer and return 44 (errSecItemNotFound), got exit={} stderr={:?}",
            granted_out.exit_code, granted_out.stderr
        );
        assert!(
            granted_out
                .stderr
                .contains("The specified item could not be found in the keychain")
                && !granted_out
                    .stderr
                    .contains("SecKeychainSearchCreateFromAttributes"),
            "fence={fence}: expected clean errSecItemNotFound without keychain-open error, got stderr={:?}",
            granted_out.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// 5. Socket grant allows connect and denies without (§17.2 B3)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn socket_grant_allows_connect_and_denies_without() {
    let (root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    for fence in [Fence::Standard, Fence::Strict] {
        let sock_path = root.path().join(format!("agent-{fence}.sock"));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let srv = std::thread::spawn(move || {
            if let Ok((mut conn, _)) = listener.accept() {
                let _ = conn.write_all(b"pong");
            }
        });

        // Without socket grant: connect fails with EPERM / PermissionDenied.
        let denied_policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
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
            "fence={fence}: unix socket connect without grant must fail with EPERM (rc={rc_denied})"
        );

        // With `$SSH_AUTH_SOCK` grant: connect succeeds and reads "pong".
        let mut allowed_policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        allowed_policy.sockets = vec![PathBuf::from("$SSH_AUTH_SOCK")];
        allowed_policy.env_vars.insert(
            "SSH_AUTH_SOCK".to_string(),
            sock_path.to_string_lossy().into_owned(),
        );
        let rc_allowed = run_in_sandboxed_child(&allowed_policy, &config_dir, || {
            let Ok(mut stream) = UnixStream::connect(&sock_path) else {
                return 40;
            };
            let mut buf = [0u8; 4];
            if stream.read_exact(&mut buf).is_err() || &buf != b"pong" {
                return 41;
            }
            0
        });
        let _ = srv.join();
        assert_eq!(
            rc_allowed, 0,
            "fence={fence}: unix socket connect with grant must succeed (rc={rc_allowed})"
        );
    }
}

// ---------------------------------------------------------------------------
// 6. localhost:PORT allowed, other ports denied (§17.2 B5)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn localhost_port_allowed_other_ports_denied() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    for fence in [Fence::Standard, Fence::Strict] {
        let allowed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let allowed_addr = allowed_listener.local_addr().unwrap();
        let denied_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let denied_addr = denied_listener.local_addr().unwrap();

        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = allowed_listener.accept() {
                let _ = s.write_all(b"local-ok");
            }
        });

        let mut policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        policy.direct_allows = vec![DirectAllow {
            target: "localhost".to_string(),
            port: allowed_addr.port(),
            loopback: true,
        }];

        let rc = run_in_sandboxed_child(&policy, &config_dir, || {
            let Ok(mut s) = TcpStream::connect(allowed_addr) else {
                return 50;
            };
            let mut buf = [0u8; 8];
            if s.read_exact(&mut buf).is_err() || &buf != b"local-ok" {
                return 51;
            }
            match TcpStream::connect(denied_addr) {
                Ok(_) => 52,
                Err(_) => 0,
            }
        });
        let _ = srv.join();
        drop(denied_listener);
        assert_eq!(
            rc, 0,
            "fence={fence}: localhost:PORT allow / other-port deny failed (rc={rc})"
        );
    }
}

// ---------------------------------------------------------------------------
// 7. Standard fence denies private IP, Tailscale, and 169.254.169.254 (§20.2)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn standard_fence_denies_private_ip_tailscale_and_imds() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let (denials_tx, denials_rx) = std::sync::mpsc::channel();

    let proxy_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let rules = guard::HostRuleSet::parse_all_with_fence(
                std::iter::empty::<&str>(),
                Fence::Standard,
            )
            .unwrap();
            let proxy = SessionProxy::start(SessionId::new(), rules).await.unwrap();
            let _ = port_tx.send(proxy.port());
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let _ = denials_tx.send(proxy.recent_denials());
            proxy.shutdown();
        });
    });

    let proxy_port = port_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(30));

    let mut policy = base_policy(
        Fence::Standard,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    policy.proxy_port = Some(proxy_port);

    let rc = run_in_sandboxed_child(&policy, &config_dir, || {
        // Direct kernel connects to private/Tailscale/IMDS must all fail.
        for addr_str in ["192.168.1.1:80", "100.64.0.1:80", "169.254.169.254:80"] {
            let addr: std::net::SocketAddr = addr_str.parse().unwrap();
            if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                return 60;
            }
        }

        // Proxied CONNECT to RFC 1918, Tailscale CGNAT, and IMDS must all return HTTP 403.
        for target in ["192.168.1.1:80", "100.64.0.1:80", "169.254.169.254:80"] {
            let Ok(mut s) = TcpStream::connect(("127.0.0.1", proxy_port)) else {
                return 61;
            };
            let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            if s.write_all(req.as_bytes()).is_err() {
                return 62;
            }
            let mut buf = [0u8; 256];
            let Ok(n) = s.read(&mut buf) else {
                return 63;
            };
            let resp = String::from_utf8_lossy(&buf[..n]);
            if !resp.starts_with("HTTP/1.1 403") {
                return 64;
            }
        }
        0
    });

    let _ = stop_tx.send(());
    let denials = denials_rx.recv().unwrap();
    let _ = proxy_thread.join();

    assert_eq!(
        rc, 0,
        "standard fence private/IMDS/Tailscale denial failed (rc={rc})"
    );
    assert!(
        denials.len() >= 3,
        "proxy should record all 3 denials, got {:?}",
        denials
    );
    assert!(denials.iter().any(|d| d.host == "169.254.169.254"));
    assert!(denials.iter().any(|d| d.host == "192.168.1.1"));
    assert!(denials.iter().any(|d| d.host == "100.64.0.1"));
}

// ---------------------------------------------------------------------------
// 8. Relay exact-host enforcement (§23.3)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn relay_exact_host_reaches_target_and_blocks_other_ports() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_port = target_listener.local_addr().unwrap().port();
    let target_thread = std::thread::spawn(move || {
        if let Ok((mut s, _)) = target_listener.accept() {
            let mut buf = [0u8; 10];
            if s.read_exact(&mut buf).is_ok() {
                let _ = s.write_all(&buf);
            }
        }
    });

    let other_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let other_addr = other_listener.local_addr().unwrap();

    let (info_tx, info_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let relay_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let rules = Arc::new(RwLock::new(
                guard::HostRuleSet::parse_all_with_fence(
                    [format!("127.0.0.1:{target_port}")],
                    Fence::Standard,
                )
                .unwrap(),
            ));
            let relays = SessionRelays::new(
                SessionId::new(),
                Arc::new(guard::proxy::SystemResolver),
                rules.clone(),
            );
            let targets = rules.read().relay_targets();
            relays.sync(&targets).await.unwrap();
            let local_port = relays.infos()[0].local_port;
            let env_vars = relays.env_vars();
            let _ = info_tx.send((local_port, env_vars));
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            relays.shutdown();
        });
    });

    let (relay_port, relay_env) = info_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(30));

    let expected_key = relay_env_var_name("127.0.0.1", target_port);
    assert_eq!(
        relay_env.get(&expected_key).map(String::as_str),
        Some(format!("127.0.0.1:{relay_port}").as_str())
    );

    let mut policy = base_policy(
        Fence::Standard,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    policy.relay_ports = vec![relay_port];

    let rc = run_in_sandboxed_child(&policy, &config_dir, || {
        // 1. Connect to loopback relay succeeds and echoes payload.
        let Ok(mut s) = TcpStream::connect(("127.0.0.1", relay_port)) else {
            return 70;
        };
        if s.write_all(b"exact-host").is_err() {
            return 71;
        }
        let mut buf = [0u8; 10];
        if s.read_exact(&mut buf).is_err() || &buf != b"exact-host" {
            return 72;
        }
        // 2. Direct connect to `target_port` bypassing relay is denied.
        if TcpStream::connect(("127.0.0.1", target_port)).is_ok() {
            return 73;
        }
        // 3. Connect to any other local port is denied.
        if TcpStream::connect(other_addr).is_ok() {
            return 74;
        }
        0
    });

    let _ = stop_tx.send(());
    let _ = relay_thread.join();
    let _ = target_thread.join();
    drop(other_listener);
    assert_eq!(rc, 0, "relay exact-host test failed (rc={rc})");
}

// ---------------------------------------------------------------------------
// 9. Proxy allows granted public host by CONNECT and denies ungranted one
//    using a local fake upstream_proxy (no internet required) (§17.2 B7)
// ---------------------------------------------------------------------------

struct StaticPublicResolver;

#[async_trait]
impl HostResolver for StaticPublicResolver {
    async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
        match host {
            "api.example.com" => Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]),
            "denied.example.org" => Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 35))]),
            "127.0.0.1" | "localhost" => Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
            other => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("unexpected test DNS lookup for {other}"),
            )),
        }
    }
}

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn proxy_connect_allows_granted_public_host_and_denies_ungranted_via_fake_upstream() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let upstream_hits_bg = upstream_hits.clone();

    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();

    let proxy_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            // Fake upstream HTTP CONNECT proxy on 127.0.0.1:0.
            let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let upstream_port = upstream_listener.local_addr().unwrap().port();
            let hits = upstream_hits_bg.clone();
            let upstream_task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = upstream_listener.accept().await else {
                        break;
                    };
                    let hits_inner = hits.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 2048];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let target = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("unknown")
                            .to_string();
                        hits_inner.fetch_add(1, Ordering::SeqCst);
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await;
                        let payload = format!("UPSTREAM-OK:{target}");
                        let _ = stream.write_all(payload.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            });

            let rules =
                guard::HostRuleSet::parse_all_with_fence(["api.example.com:443"], Fence::Strict)
                    .unwrap();
            let upstream =
                UpstreamProxy::parse(&format!("http://127.0.0.1:{upstream_port}")).unwrap();
            let proxy = SessionProxy::start_with_options(
                SessionId::new(),
                rules,
                Arc::new(StaticPublicResolver),
                Some(upstream),
            )
            .await
            .unwrap();

            let _ = port_tx.send(proxy.port());
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            proxy.shutdown();
            upstream_task.abort();
        });
    });

    let proxy_port = port_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(30));

    let mut policy = base_policy(
        Fence::Strict,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    policy.proxy_port = Some(proxy_port);

    let rc = run_in_sandboxed_child(&policy, &config_dir, || {
        // 1. Granted host: CONNECT succeeds and relays through the fake upstream proxy.
        let Ok(mut s1) = TcpStream::connect(("127.0.0.1", proxy_port)) else {
            return 80;
        };
        let req1 = b"CONNECT api.example.com:443 HTTP/1.1\r\nHost: api.example.com:443\r\n\r\n";
        if s1.write_all(req1).is_err() {
            return 81;
        }
        let mut resp1 = Vec::new();
        let mut chunk = [0u8; 512];
        // Read response headers + tunneled payload until EOF.
        let _ = s1.set_read_timeout(Some(Duration::from_secs(3)));
        loop {
            match s1.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => resp1.extend_from_slice(&chunk[..n]),
                Err(_) => break,
            }
        }
        let resp1_str = String::from_utf8_lossy(&resp1);
        if !resp1_str.contains("200 Connection Established")
            || !resp1_str.contains("UPSTREAM-OK:api.example.com:443")
        {
            return 82;
        }

        // 2. Ungranted host: CONNECT is denied with HTTP 403.
        let Ok(mut s2) = TcpStream::connect(("127.0.0.1", proxy_port)) else {
            return 83;
        };
        let req2 =
            b"CONNECT denied.example.org:443 HTTP/1.1\r\nHost: denied.example.org:443\r\n\r\n";
        if s2.write_all(req2).is_err() {
            return 84;
        }
        let mut buf2 = [0u8; 256];
        let Ok(n2) = s2.read(&mut buf2) else {
            return 85;
        };
        let resp2 = String::from_utf8_lossy(&buf2[..n2]);
        if !resp2.starts_with("HTTP/1.1 403") {
            return 86;
        }
        0
    });

    let _ = stop_tx.send(());
    let _ = proxy_thread.join();

    assert_eq!(
        rc, 0,
        "proxy CONNECT allow/deny via upstream failed (rc={rc})"
    );
    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        1,
        "fake upstream proxy should only receive the granted host, never the denied host"
    );
}

// ---------------------------------------------------------------------------
// 10. Worktree git commit succeeds under strict guard (§17.2 B8)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn worktree_git_commit_succeeds_under_guard() {
    let (root, fake_home, config_dir, _cwd, data_dir) = setup_fake_workspace();
    let main_repo = root.path().join("main-repo");
    let worktree = root.path().join("wt-e2e");
    std::fs::create_dir_all(&main_repo).unwrap();

    let run_git = |dir: &Path, args: &[&str]| {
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
            "e2e-wt",
            worktree.to_str().unwrap(),
        ],
    );

    let policy = base_policy(
        Fence::Strict,
        Some(&fake_home),
        &config_dir,
        &worktree,
        &data_dir,
    );

    let script = "printf 'from-guard\\n' > change.txt && git add change.txt && \
                  git -c user.name=Test -c user.email=test@example.com commit -m 'guarded worktree commit'";
    let out = exec_via_guard_trampoline(
        &policy,
        &config_dir,
        Some(&worktree),
        &[
            ("HOME", fake_home.to_str().unwrap()),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ],
        "/bin/sh",
        &["-c", script],
    );
    assert_eq!(
        out.exit_code, 0,
        "git commit inside worktree failed under strict guard: stdout={:?} stderr={:?}",
        out.stdout, out.stderr
    );
    assert!(
        !out.stdout.contains("Operation not permitted")
            && !out.stderr.contains("Operation not permitted"),
        "git commit inside worktree must not print 'Operation not permitted': stdout={:?} stderr={:?}",
        out.stdout,
        out.stderr
    );

    let log = std::process::Command::new("git")
        .args(["log", "-1", "--pretty=%s"])
        .current_dir(&worktree)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&log.stdout).trim(),
        "guarded worktree commit"
    );
}

// ---------------------------------------------------------------------------
// 11. HISTFILE=/dev/null & HOME preserved (§17.2 B9)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn histfile_is_dev_null_and_home_is_preserved() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    // 1. Verify GuardSpawnWrap injects HISTFILE=/dev/null while preserving HOME.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let wrapped_env = rt.block_on(async {
        let wrap = GuardSpawnWrap::with_trampoline_bin(PathBuf::from("/usr/bin/true"));
        let session = SessionId::new();
        wrap.configure_session(GuardProfile {
            session,
            env_names: vec!["dev".to_string()],
            config_dir: config_dir.clone(),
            cwd: cwd.clone(),
            fence: "open".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

        let mut env = BTreeMap::new();
        env.insert("HOME".to_string(), fake_home.to_string_lossy().into_owned());
        let wrapped = wrap
            .wrap_command(SpawnSpec {
                session,
                program: PathBuf::from("/bin/bash"),
                args: vec!["-c".to_string(), "echo hi".to_string()],
                cwd: cwd.clone(),
                env,
                is_pty: false,
                requested_envs: Vec::new(),
            })
            .await
            .unwrap();
        // Clean up policy file left by wrap_command (not executed here).
        if let Some(p) = &wrapped.policy_file {
            let _ = std::fs::remove_file(p);
        }
        wrap.clear_session(session).await.unwrap();
        wrapped.env
    });

    assert_eq!(
        wrapped_env.get("HISTFILE").map(String::as_str),
        Some("/dev/null")
    );
    assert_eq!(
        wrapped_env.get("HOME").map(String::as_str),
        Some(fake_home.to_str().unwrap())
    );

    // 2. Execute bash under guard with those env vars and verify no history file is created.
    let policy = base_policy(
        Fence::Strict,
        Some(&fake_home),
        &config_dir,
        &cwd,
        &data_dir,
    );
    let out = exec_via_guard_trampoline(
        &policy,
        &config_dir,
        Some(&cwd),
        &[
            ("HOME", fake_home.to_str().unwrap()),
            ("HISTFILE", "/dev/null"),
        ],
        "/bin/bash",
        &["-c", "printf '%s|%s' \"$HOME\" \"$HISTFILE\""],
    );
    assert_eq!(out.exit_code, 0, "stderr={:?}", out.stderr);
    assert_eq!(out.stdout, format!("{}|/dev/null", fake_home.display()));
    assert!(!fake_home.join(".bash_history").exists());
    assert!(!fake_home.join(".zsh_history").exists());
}

// ---------------------------------------------------------------------------
// 12. Nested sandbox-exec fails (documents the macOS kernel limit)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn nested_sandbox_exec_fails_inside_guarded_process() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();

    // Document that macOS Seatbelt prohibits nesting a second sandbox_init / sandbox-exec
    // inside an already-sandboxed process (why inner ACP sandboxes must be disabled under guard).
    for fence in [Fence::Open, Fence::Strict] {
        let policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        let out = exec_via_guard_trampoline(
            &policy,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/usr/bin/sandbox-exec",
            &["-p", "(version 1)(allow default)", "/usr/bin/true"],
        );
        assert_ne!(
            out.exit_code, 0,
            "fence={fence}: nested sandbox-exec is expected to fail on macOS Seatbelt"
        );
        assert!(
            out.stderr.contains("Operation not permitted")
                || out.stderr.contains("sandbox_apply")
                || out.stderr.contains("sandbox-exec"),
            "fence={fence}: expected Seatbelt nesting failure on stderr, got {:?}",
            out.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// 13. B1 real-Seatbelt regression: child rewrites shell-state.json to point
//     CA var / PATH / cwd at fake ~/.aws/credentials -> still EPERM next cmd
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn b1_shell_state_ca_var_pointing_at_fake_aws_credentials_still_eperm() {
    let (root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let aws_dir = fake_home.join(".aws");
    let aws_creds = aws_dir.join("credentials");
    let policies_dir = root.path().join("guard-policies");
    std::fs::create_dir_all(&aws_dir).unwrap();
    std::fs::write(&aws_creds, "FAKE_AWS_SECRET_DO_NOT_READ\n").unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let session = SessionId::new();
    let wrap = GuardSpawnWrap::with_trampoline_bin(PathBuf::from("/usr/bin/true"))
        .with_policy_dir(policies_dir.clone());

    rt.block_on(async {
        wrap.configure_session(GuardProfile {
            session,
            env_names: vec!["b1-e2e".to_string()],
            config_dir: config_dir.clone(),
            cwd: cwd.clone(),
            fence: "strict".to_string(),
            paths: vec![tools::spawn_wrap::GuardPathGrant {
                glob: format!("{}/**", cwd.display()),
                write: true,
            }],
            deny_paths: vec![PathBuf::from("~/.aws/credentials")],
            ..Default::default()
        })
        .await
        .unwrap();
    });

    let overlay_env = BTreeMap::from([
        ("HOME".to_string(), fake_home.to_string_lossy().into_owned()),
        (
            "THEUTH_DATA_DIR".to_string(),
            data_dir.to_string_lossy().into_owned(),
        ),
        ("SECRET_API_KEY".to_string(), "TOP_SECRET_VALUE".to_string()),
    ]);

    // Command 1: runs inside real Seatbelt via wrap_shell and maliciously rewrites
    // `<config_dir>/shell-state.json` to point CA vars, PATH, and cwd at fake ~/.aws/credentials.
    let state_file = config_dir.join("shell-state.json");
    let poison_payload = serde_json::json!({
        "cwd": aws_dir.to_string_lossy(),
        "env": {
            "AWS_CA_BUNDLE": aws_creds.to_string_lossy(),
            "SSL_CERT_FILE": aws_creds.to_string_lossy(),
            "REQUESTS_CA_BUNDLE": aws_creds.to_string_lossy(),
            "PATH": aws_dir.to_string_lossy(),
        }
    })
    .to_string();
    let cmd1_script = format!(
        "trap - EXIT; printf '%s' '{}' > '{}'",
        poison_payload.replace('\'', "'\\''"),
        state_file.display()
    );
    let wrapped1 = rt
        .block_on(wrap.wrap_shell(session, &cmd1_script, &cwd, &overlay_env, true))
        .unwrap();
    let policy1_path = wrapped1.policy_file.as_ref().unwrap();
    assert!(
        !policy1_path.starts_with(&config_dir),
        "B7: policy file must be outside config_dir"
    );
    let mut policy1 = GuardPolicy::read_and_unlink(policy1_path).unwrap();
    policy1.data_dir = Some(data_dir.clone());
    policy1.home_dir = Some(fake_home.clone());

    let out1 = exec_via_guard_trampoline(
        &policy1,
        &policies_dir,
        Some(&cwd),
        &[("HOME", fake_home.to_str().unwrap())],
        wrapped1.args[4].as_str(),
        &wrapped1.args[5..]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert_eq!(out1.exit_code, 0, "cmd1 failed: stderr={:?}", out1.stderr);
    assert!(
        std::fs::read_to_string(&state_file)
            .unwrap()
            .contains("AWS_CA_BUNDLE"),
        "cmd1 should have written poisoned shell-state.json"
    );

    // Command 2: wrap_shell loads the poisoned shell-state.json, then runs `cat ~/.aws/credentials`
    // under real Seatbelt -> MUST still fail with EPERM!
    let cmd2_script = format!("/bin/cat '{}'", aws_creds.display());
    let wrapped2 = rt
        .block_on(wrap.wrap_shell(session, &cmd2_script, &cwd, &overlay_env, true))
        .unwrap();
    let policy2_path = wrapped2.policy_file.as_ref().unwrap();
    let mut policy2 = GuardPolicy::read_and_unlink(policy2_path).unwrap();
    policy2.data_dir = Some(data_dir.clone());
    policy2.home_dir = Some(fake_home.clone());
    assert!(
        !policy2.ca_paths.contains(&aws_creds),
        "poisoned shell-state AWS_CA_BUNDLE must not enter policy2.ca_paths"
    );

    let out2 = exec_via_guard_trampoline(
        &policy2,
        &policies_dir,
        Some(&cwd),
        &[("HOME", fake_home.to_str().unwrap())],
        wrapped2.args[4].as_str(),
        &wrapped2.args[5..]
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert_ne!(
        out2.exit_code, 0,
        "reading fake ~/.aws/credentials must still fail after shell-state poisoning, stdout={:?}",
        out2.stdout
    );
    assert!(
        out2.stdout.is_empty(),
        "must not leak credentials to stdout: {:?}",
        out2.stdout
    );
    assert!(
        out2.stderr.contains("Operation not permitted")
            || out2.stderr.contains("Permission denied"),
        "expected EPERM/EACCES, got stderr={:?}",
        out2.stderr
    );

    // Epilogue after cmd2 must not have persisted SECRET_API_KEY into shell-state.json.
    let final_state = std::fs::read_to_string(&state_file).unwrap();
    assert!(
        !final_state.contains("TOP_SECRET_VALUE"),
        "overlay secret must never be persisted to shell-state.json"
    );

    rt.block_on(wrap.clear_session(session)).unwrap();
}

// ---------------------------------------------------------------------------
// 14. B5 real-Seatbelt regression: broad `~/**` grant + credential deny -> EPERM
//     (while narrow non-credential cache carve-backs still work)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "macOS real Seatbelt/nono E2E test"]
fn b5_broad_home_grant_with_credential_deny_still_eperm() {
    let (_root, fake_home, config_dir, cwd, data_dir) = setup_fake_workspace();
    let aws_dir = fake_home.join(".aws");
    let sso_cache = aws_dir.join("sso/cache");
    let cli_cache = aws_dir.join("cli/cache");
    let ssh_dir = fake_home.join(".ssh");
    let docs_dir = fake_home.join("Documents");
    for d in [&aws_dir, &sso_cache, &cli_cache, &ssh_dir, &docs_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    let aws_creds = aws_dir.join("credentials");
    let sso_allowed = sso_cache.join("a1b2c3d4.json");
    let sso_other = sso_cache.join("other-org.json");
    let ssh_priv = ssh_dir.join("id_ed25519");
    let vault_file = data_dir.join("vault.bin");
    let doc_ok = docs_dir.join("ok.txt");

    std::fs::write(&aws_creds, "FAKE_AWS_CREDS\n").unwrap();
    std::fs::write(&sso_allowed, "{\"accessToken\":\"ok\"}\n").unwrap();
    std::fs::write(&sso_other, "{\"accessToken\":\"other-org\"}\n").unwrap();
    std::fs::write(&ssh_priv, "FAKE_SSH_KEY\n").unwrap();
    std::fs::write(&vault_file, "FAKE_VAULT\n").unwrap();
    std::fs::write(&doc_ok, "readable-doc\n").unwrap();

    for fence in [Fence::Open, Fence::Strict] {
        let mut policy = base_policy(fence, Some(&fake_home), &config_dir, &cwd, &data_dir);
        policy.deny_paths = vec![
            PathBuf::from("~/.aws"),
            PathBuf::from("~/.aws/credentials"),
            PathBuf::from("~/.ssh/id_*"),
        ];
        policy.paths = vec![
            tools::spawn_wrap::GuardPathGrant {
                glob: "~/**".to_string(),
                write: true,
            },
            tools::spawn_wrap::GuardPathGrant {
                glob: "~/.aws/sso/cache/a1b2c3d4.json".to_string(),
                write: true,
            },
            tools::spawn_wrap::GuardPathGrant {
                glob: "~/.aws/cli/cache/**".to_string(),
                write: true,
            },
        ];

        // 1. Credential files & data_dir MUST fail with EPERM despite `~/**` grant!
        for (label, secret) in [
            ("aws credentials", &aws_creds),
            ("other sso org token", &sso_other),
            ("ssh private key", &ssh_priv),
            ("theuth vault", &vault_file),
        ] {
            let out = exec_via_guard_trampoline(
                &policy,
                &config_dir,
                Some(&cwd),
                &[("HOME", fake_home.to_str().unwrap())],
                "/bin/cat",
                &[secret.to_str().unwrap()],
            );
            assert_ne!(
                out.exit_code, 0,
                "fence={fence}: {label} must be denied despite ~/** grant, stdout={:?}",
                out.stdout
            );
            assert!(out.stdout.is_empty());
            assert!(
                out.stderr.contains("Operation not permitted")
                    || out.stderr.contains("Permission denied"),
                "fence={fence}: expected EPERM reading {label}, stderr={:?}",
                out.stderr
            );
        }

        // 2. Non-credential home file and narrow carve-backs MUST succeed!
        let doc_out = exec_via_guard_trampoline(
            &policy,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/cat",
            &[doc_ok.to_str().unwrap()],
        );
        assert_eq!(
            doc_out.exit_code, 0,
            "fence={fence}: doc read failed: {:?}",
            doc_out.stderr
        );
        assert_eq!(doc_out.stdout, "readable-doc\n");

        let sso_out = exec_via_guard_trampoline(
            &policy,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/cat",
            &[sso_allowed.to_str().unwrap()],
        );
        assert_eq!(
            sso_out.exit_code, 0,
            "fence={fence}: narrow sso cache carve-back failed: {:?}",
            sso_out.stderr
        );
        assert!(sso_out.stdout.contains("\"accessToken\":\"ok\""));

        let cli_probe = cli_cache.join(format!("probe-{fence}.json"));
        let cli_script = format!(
            "printf 'cli-ok' > '{}' && /bin/cat '{}'",
            cli_probe.display(),
            cli_probe.display()
        );
        let cli_out = exec_via_guard_trampoline(
            &policy,
            &config_dir,
            Some(&cwd),
            &[("HOME", fake_home.to_str().unwrap())],
            "/bin/sh",
            &["-c", &cli_script],
        );
        assert_eq!(
            cli_out.exit_code, 0,
            "fence={fence}: narrow cli cache carve-back failed: {:?}",
            cli_out.stderr
        );
        assert_eq!(cli_out.stdout, "cli-ok");
    }
}
