//! 254 P1: a failed interactive capture falls back to a login shell's environment (never the bare one) and tells the
//! desktop to start the next engine through the login shell again. Its own process: the latch is process-global.
#![cfg(target_os = "macos")]

use std::time::Duration;

#[tokio::test]
async fn a_failed_interactive_capture_falls_back_and_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let d = std::env::temp_dir().join(format!(
        "platform-login-env-fallback-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let sh = d.join("sh");
    // Interactive start-up files that fail; the non-interactive login shell still answers.
    std::fs::write(
        &sh,
        "#!/bin/sh\ncase \"$*\" in *-i*) exit 1 ;; esac\nprintf 'PATH=/opt/login-noninteractive/bin:/usr/bin:/bin\\0SSH_AUTH_SOCK=/tmp/theuth-fallback.sock\\0'\n",
    )
    .unwrap();
    std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();

    platform::env::mark_login_env_pending();
    let env = platform::env::capture_login_env(sh.as_os_str(), Duration::from_secs(60), &d).await;
    assert!(
        matches!(env.source, platform::env::LoginSource::Fallback(_)),
        "{:?}",
        env.source
    );
    assert_eq!(
        env.vars.get("SSH_AUTH_SOCK").map(String::as_str),
        Some("/tmp/theuth-fallback.sock")
    );
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", r#"printf %s "$PATH""#])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "/opt/login-noninteractive/bin:/usr/bin:/bin"
    );
    let status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join(platform::env::STATUS_FILE)).unwrap())
            .unwrap();
    assert_eq!(
        status["ok"], false,
        "the desktop starts the next engine through the login shell"
    );
    assert_eq!(status["source"], "fallback");
    let _ = std::fs::remove_dir_all(&d);
}
