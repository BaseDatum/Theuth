//! 254 P1: the login environment latch, end to end in its own process (the latch is process-global).
//!
//! Owner, 2026-12-18: the engine started without the login shell must still give every spawn the user's FULL
//! login-shell environment — SSH_AUTH_SOCK, PATH, every variable — and a spawn that comes early must wait for it
//! rather than race it. A fake `$SHELL` stands in for the user's start-up files: it exports a socket and a PATH entry
//! only the login shell sets, after a delay so the early spawn is really early.
#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// `<tmp>/<name>/sh`, whose body prints a login environment for `-l -i -c 'env -0'`; removed on drop.
struct FakeShell(PathBuf);

impl FakeShell {
    fn new(name: &str, body: &str) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let d =
            std::env::temp_dir().join(format!("platform-login-env-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("sh");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(d)
    }

    fn sh(&self) -> PathBuf {
        self.0.join("sh")
    }

    fn dir(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for FakeShell {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a child spawned with no environment of its own sees, by absolute path (no PATH lookup involved).
async fn child_sees() -> String {
    let out = tokio::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"printf '%s|%s|%s' "$SSH_AUTH_SOCK" "$PATH" "$LOGIN_ONLY_PLATFORM_TEST""#,
        ])
        .output()
        .await
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_early_spawn_waits_for_the_capture_and_then_sees_the_login_environment() {
    // The interactive login shell answers after 300 ms; it is what `$SHELL -l -i -c 'exec t'` used to run.
    let shell = FakeShell::new(
        "interactive",
        r#"case "$*" in *-i*) ;; *) exit 9 ;; esac
sleep 0.3
printf 'SSH_AUTH_SOCK=/tmp/theuth-test-agent.sock\0PATH=/opt/login-only/bin:/usr/bin:/bin\0LOGIN_ONLY_PLATFORM_TEST=yes\0HOME=%s\0_=/usr/bin/env\0' "$HOME""#,
    );
    assert_ne!(
        std::env::var("SSH_AUTH_SOCK").ok().as_deref(),
        Some("/tmp/theuth-test-agent.sock")
    );

    platform::env::mark_login_env_pending();
    assert!(platform::env::login_env_pending());
    assert!(
        platform::env::login_env_now().is_none(),
        "nothing may read the environment before the capture"
    );

    // The early spawn: an MCP server, a terminal, a tool — anything that waits on the latch first.
    let started = Instant::now();
    let early = tokio::spawn(async {
        platform::env::login_env_ready().await;
        (Instant::now(), child_sees().await)
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !early.is_finished(),
        "the early spawn must wait for the latch, not race it"
    );

    let data = shell.dir();
    let env =
        platform::env::capture_login_env(shell.sh().as_os_str(), Duration::from_secs(60), &data)
            .await;
    assert_eq!(env.source, platform::env::LoginSource::Captured);
    assert!(!platform::env::login_env_pending());

    let (ran_at, seen) = early.await.unwrap();
    assert!(
        ran_at.duration_since(started) >= Duration::from_millis(250),
        "it ran after the capture, not before"
    );
    assert_eq!(
        seen, "/tmp/theuth-test-agent.sock|/opt/login-only/bin:/usr/bin:/bin|yes",
        "the spawned command sees the login shell's SSH_AUTH_SOCK, its PATH and every other variable"
    );
    // A spawn after the capture sees the same, from any call site (the environment is the engine's own now).
    assert_eq!(child_sees().await, seen);
    // The shell's own bookkeeping is not exported.
    assert_ne!(std::env::var("_").ok().as_deref(), Some("/usr/bin/env"));

    let status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data.join(platform::env::STATUS_FILE)).unwrap())
            .unwrap();
    assert_eq!(status["ok"], true);
    assert_eq!(status["source"], "captured");
}
