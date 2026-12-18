//! Sign-in flow runner, health checks, AWS SSO cache grant computation, device-code parsing,
//! and credential expiry extraction (design doc 232 §16, §17.3 A1–A4, §19.3).
//!
//! Security invariants:
//! - Login commands NEVER run inside a sandbox and NEVER run on an agent's behalf (human press only).
//! - All streamed and returned command output is scrubbed via [`tools::secrets::redact`].
//! - Cache JSON expiry extraction reads only timestamp fields (`expiresAt` / `Expiration`) and
//!   never retains or returns token values.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;
#[cfg_attr(not(unix), allow(unused_imports))]
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use runtime::SessionId;
use sha1::{Digest as _, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::model::{
    DeviceCodeInfo, Environment, LoginGrant, LoginOutcome, LoginState, LoginStatus, PathAccess,
    Primitive,
};

/// Timeout for a single `login.check` health probe (§16.2).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// Timeout for a human-triggered `login.command` sign-in run (§16.2).
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Maximum retained bytes in `LoginOutcome::output_tail`.
pub const OUTPUT_TAIL_MAX_BYTES: usize = 8 * 1024;

/// Stateful cache and runner for environment sign-in checks and runs (§19.3).
///
/// Lane H wires a shared instance into `EnvironmentsService` / `plugin.rs` for periodic
/// health checks and `EnvironmentsEvent::LoginState` publishing.
#[derive(Debug, Default)]
pub struct LoginRunner {
    /// Cached per-`(env_name, login_name)` state.
    states: RwLock<HashMap<(String, String), LoginState>>,
}

impl LoginRunner {
    /// Create an empty [`LoginRunner`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return all cached [`LoginState`] rows for `env_name`, sorted by login name.
    #[must_use]
    pub fn cached_for_env(&self, env_name: &str) -> Vec<LoginState> {
        let mut out: Vec<LoginState> = self
            .states
            .read()
            .iter()
            .filter(|((e, _), _)| e == env_name)
            .map(|(_, st)| st.clone())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Return `true` if any cached login for `env_name` is in [`LoginStatus::Expired`].
    #[must_use]
    pub fn needs_login(&self, env_name: &str) -> bool {
        self.states
            .read()
            .iter()
            .any(|((e, _), st)| e == env_name && st.state == LoginStatus::Expired)
    }

    /// Earliest known credential expiry across cached logins for `env_name` (Unix epoch ms).
    #[must_use]
    pub fn earliest_expiry_ms(&self, env_name: &str) -> Option<i64> {
        self.states
            .read()
            .iter()
            .filter(|((e, _), _)| e == env_name)
            .filter_map(|(_, st)| st.expires_at_ms)
            .min()
    }

    /// Mark `(env_name, login_name)` as currently [`LoginStatus::Running`].
    pub fn set_running(&self, env_name: &str, login_name: &str) {
        let now_ms = Utc::now().timestamp_millis();
        self.states.write().insert(
            (env_name.to_owned(), login_name.to_owned()),
            LoginState {
                name: login_name.to_owned(),
                state: LoginStatus::Running,
                checked_at_ms: Some(now_ms),
                detail: "sign-in in progress".to_owned(),
                expires_at_ms: None,
            },
        );
    }

    /// Drop cached login states for `env_name` (e.g. on environment delete).
    pub fn clear_env(&self, env_name: &str) {
        self.states.write().retain(|(e, _), _| e != env_name);
    }

    /// Run all `login.check` probes for `env`, update the runner's cache, and return the results.
    pub async fn check_env(
        &self,
        env: &Environment,
        overlay_env: &BTreeMap<String, String>,
    ) -> Vec<LoginState> {
        let results = check_all(env, overlay_env).await;
        {
            let mut map = self.states.write();
            map.retain(|(e, _), _| e != &env.name);
            for st in &results {
                map.insert((env.name.clone(), st.name.clone()), st.clone());
            }
        }
        results
    }

    /// Run one login command for `env` with explicit `overlay_env`, updating cached state.
    pub async fn run_env_login(
        &self,
        env: &Environment,
        login_name: &str,
        session: SessionId,
        overlay_env: &BTreeMap<String, String>,
        engine_is_headless: bool,
        sink: impl Fn(String),
    ) -> LoginOutcome {
        self.set_running(&env.name, login_name);
        let outcome = run_login_with_env(
            env,
            login_name,
            session,
            overlay_env,
            engine_is_headless,
            sink,
        )
        .await;
        let now_ms = Utc::now().timestamp_millis();
        self.states.write().insert(
            (env.name.clone(), login_name.to_owned()),
            LoginState {
                name: login_name.to_owned(),
                state: outcome.state,
                checked_at_ms: Some(now_ms),
                detail: first_line_snippet(&outcome.output_tail),
                expires_at_ms: outcome.expires_at_ms,
            },
        );
        outcome
    }
}

/// Detect whether the current engine is headless or remote (no local display), so device-code
/// mode is selected automatically (§16.2, §17.3 A4).
#[must_use]
pub fn is_engine_headless() -> bool {
    if std::env::var("THEUTH_HEADLESS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if std::env::var_os("SSH_CONNECTION").is_some() || std::env::var_os("SSH_TTY").is_some() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Run every `login.check` command declared in `env` on the host tier (unsandboxed, 15 s timeout,
/// with `overlay_env` applied) and return per-login health states (§16.2, §19.3).
pub async fn check_all(
    env: &Environment,
    overlay_env: &BTreeMap<String, String>,
) -> Vec<LoginState> {
    let aws_cfg = extract_aws_config_text(env);
    let cache_expiry_ms = match dirs::home_dir() {
        Some(h) => read_sso_cache_expiry_ms_async(env, &aws_cfg, &h).await,
        None => None,
    };

    let mut out = Vec::new();
    for prim in &env.primitives {
        if let Primitive::Login { name, check, .. } = prim {
            let state = check_one(name, check.as_deref(), overlay_env, cache_expiry_ms).await;
            out.push(state);
        }
    }
    out
}

async fn check_one(
    login_name: &str,
    check_cmd: Option<&str>,
    overlay_env: &BTreeMap<String, String>,
    cache_expiry_ms: Option<i64>,
) -> LoginState {
    let now_ms = Utc::now().timestamp_millis();
    let Some(cmd) = check_cmd.map(str::trim).filter(|c| !c.is_empty()) else {
        return LoginState {
            name: login_name.to_owned(),
            state: LoginStatus::Unknown,
            checked_at_ms: Some(now_ms),
            detail: "no check command configured".to_owned(),
            expires_at_ms: cache_expiry_ms,
        };
    };

    let mut command = host_shell_command(cmd);
    for (k, v) in overlay_env {
        command.env(k, v);
    }
    command.kill_on_drop(true);
    command.stdin(Stdio::null());

    let output = match tokio::time::timeout(CHECK_TIMEOUT, command.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return LoginState {
                name: login_name.to_owned(),
                state: LoginStatus::Expired,
                checked_at_ms: Some(now_ms),
                detail: format!("check spawn error: {e}"),
                expires_at_ms: None,
            };
        }
        Err(_) => {
            return LoginState {
                name: login_name.to_owned(),
                state: LoginStatus::Expired,
                checked_at_ms: Some(now_ms),
                detail: format!("check timed out after {}s", CHECK_TIMEOUT.as_secs()),
                expires_at_ms: None,
            };
        }
    };

    let stdout_raw = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr_raw = String::from_utf8_lossy(&output.stderr).into_owned();
    let exit_code = output.status.code().unwrap_or(-1);

    // Extract expiry before redacting (timestamp is non-secret; token values are never returned).
    let output_expiry = parse_check_output_expiry_ms(&stdout_raw);
    let expires_at_ms = if output.status.success() {
        output_expiry.or(cache_expiry_ms)
    } else {
        None
    };

    let raw_snippet = if output.status.success() {
        if stdout_raw.trim().is_empty() {
            stderr_raw
        } else {
            stdout_raw
        }
    } else if stderr_raw.trim().is_empty() {
        stdout_raw
    } else {
        stderr_raw
    };
    let redacted = tools::secrets::redact(&raw_snippet);
    let snippet = first_line_snippet(&redacted);
    let detail = if snippet.is_empty() {
        format!("exit {exit_code}")
    } else {
        format!("exit {exit_code} ({snippet})")
    };

    LoginState {
        name: login_name.to_owned(),
        state: if output.status.success() {
            LoginStatus::Ok
        } else {
            LoginStatus::Expired
        },
        checked_at_ms: Some(now_ms),
        detail,
        expires_at_ms,
    }
}

/// Run a human-triggered sign-in command for `login_name` in `env` outside any sandbox,
/// streaming scrubbed output chunks into `sink`, then re-running `check` (§16.2, §17.3, §19.3).
///
/// When `interactive` is `true` and device-code mode is not forced (by `device_code: true` or
/// `engine_is_headless: true`), this attempts to run in a visible owner PTY (`tools::Jobs`)
/// so the user can answer MFA/passphrase prompts directly; theuth never types into it.
pub async fn run_login(
    env: &Environment,
    login_name: &str,
    session: SessionId,
    engine_is_headless: bool,
    sink: impl Fn(String),
) -> LoginOutcome {
    let mut temp_dir_guard: Option<tempfile::TempDir> = None;
    let overlay_env = match tools::spawn_wrap::fetch_session_overlay(session).await {
        Ok(Some(ov)) => ov
            .resolve_env_for_names(std::slice::from_ref(&env.name))
            .unwrap_or_else(|_| tools::spawn_wrap::resolved_overlay_env(&ov)),
        _ => {
            let (map, tmp) = build_lightweight_overlay_async(env.clone()).await;
            temp_dir_guard = tmp;
            map
        }
    };
    let outcome = run_login_with_env(
        env,
        login_name,
        session,
        &overlay_env,
        engine_is_headless,
        sink,
    )
    .await;
    drop(temp_dir_guard);
    outcome
}

/// Variant of [`run_login`] accepting an explicit materialized `overlay_env` map.
pub async fn run_login_with_env(
    env: &Environment,
    login_name: &str,
    _session: SessionId,
    overlay_env: &BTreeMap<String, String>,
    engine_is_headless: bool,
    sink: impl Fn(String),
) -> LoginOutcome {
    let found = env.primitives.iter().find_map(|p| match p {
        Primitive::Login {
            name,
            command,
            check,
            device_code,
            interactive,
            ..
        } if name == login_name => {
            Some((command.clone(), check.clone(), *device_code, *interactive))
        }
        _ => None,
    });

    let Some((raw_cmd, check_cmd, device_code_flag, interactive_flag)) = found else {
        return LoginOutcome {
            state: LoginStatus::Unknown,
            output_tail: format!(
                "login `{login_name}` not found in environment `{}`",
                env.name
            ),
            device: None,
            expires_at_ms: None,
            terminal_id: None,
        };
    };

    let use_device_code = device_code_flag || engine_is_headless;
    let effective_cmd = if use_device_code {
        maybe_append_device_code_flag(&raw_cmd)
    } else {
        raw_cmd
    };

    let use_pty = interactive_flag && !use_device_code;
    let (run_ok, output_tail, device, terminal_id) = if use_pty {
        match run_in_owner_pty(&env.name, login_name, &effective_cmd, overlay_env, &sink).await {
            Some(res) => res,
            None => {
                let (ok, tail, dev) = run_piped_command(&effective_cmd, overlay_env, &sink).await;
                (ok, tail, dev, None)
            }
        }
    } else {
        let (ok, tail, dev) = run_piped_command(&effective_cmd, overlay_env, &sink).await;
        (ok, tail, dev, None)
    };

    let aws_cfg = extract_aws_config_text(env);
    let cache_expiry_ms = match dirs::home_dir() {
        Some(h) => read_sso_cache_expiry_ms_async(env, &aws_cfg, &h).await,
        None => None,
    };

    // Re-run health check after command finishes (§16.2).
    let (final_state, expires_at_ms) = if check_cmd.is_some() {
        let st = check_one(
            login_name,
            check_cmd.as_deref(),
            overlay_env,
            cache_expiry_ms,
        )
        .await;
        (st.state, st.expires_at_ms)
    } else if run_ok {
        (LoginStatus::Ok, cache_expiry_ms)
    } else {
        (LoginStatus::Expired, None)
    };

    LoginOutcome {
        state: final_state,
        output_tail,
        device,
        expires_at_ms,
        terminal_id,
    }
}

/// Non-blocking wrapper around [`build_lightweight_overlay`] offloading temp-dir/file I/O
/// to Tokio's blocking pool.
pub(crate) async fn build_lightweight_overlay_async(
    env: Environment,
) -> (BTreeMap<String, String>, Option<tempfile::TempDir>) {
    tokio::task::spawn_blocking(move || build_lightweight_overlay(&env))
        .await
        .unwrap_or_default()
}

/// Build a lightweight overlay (plain `Var` + non-secret `File` primitives) when `run_login` is
/// invoked before the environment is active on a session (e.g. from Settings detail page).
pub(crate) fn build_lightweight_overlay(
    env: &Environment,
) -> (BTreeMap<String, String>, Option<tempfile::TempDir>) {
    let mut map = BTreeMap::new();
    let mut temp_dir: Option<tempfile::TempDir> = None;

    for prim in &env.primitives {
        if let Primitive::File {
            filename,
            content,
            env: env_key,
            mode,
        } = prim
        {
            // Never expand secret placeholders here; only write non-secret config files (like aws-config).
            if content.contains("{{secret:") {
                continue;
            }
            if crate::store::validate_filename(filename).is_err() {
                continue;
            }
            let dir = match &temp_dir {
                Some(d) => d.path().to_path_buf(),
                None => match tempfile::Builder::new()
                    .prefix("theuth-env-login-")
                    .tempdir()
                {
                    Ok(d) => {
                        let p = d.path().to_path_buf();
                        temp_dir = Some(d);
                        p
                    }
                    Err(_) => continue,
                },
            };
            let dest = dir.join(filename);
            let file_mode = mode.unwrap_or(0o600);
            if platform::files::write_atomic_with_mode(&dest, content.as_bytes(), Some(file_mode))
                .is_ok()
                && let Some(k) = env_key
            {
                map.insert(k.clone(), dest.to_string_lossy().into_owned());
            }
        }
    }

    for prim in &env.primitives {
        if let Primitive::Var { key, value } = prim {
            let resolved = match &temp_dir {
                Some(d) => crate::materialize::resolve_env_file_refs(value, d.path())
                    .unwrap_or_else(|_| value.clone()),
                None => value.clone(),
            };
            map.insert(key.clone(), resolved);
        }
    }

    (map, temp_dir)
}

/// Append `--use-device-code` for `aws sso login` commands when device-code mode is requested
/// and no device-code / no-browser flag is already present (§16.1).
#[must_use]
pub fn maybe_append_device_code_flag(command: &str) -> String {
    let trimmed = command.trim();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let is_aws_sso_login = tokens.len() >= 3
        && (tokens[0] == "aws" || tokens[0].ends_with("/aws"))
        && tokens[1] == "sso"
        && tokens[2] == "login";
    if is_aws_sso_login
        && !tokens
            .iter()
            .any(|t| *t == "--use-device-code" || *t == "--no-browser")
    {
        format!("{trimmed} --use-device-code")
    } else {
        trimmed.to_owned()
    }
}

/// Launch an interactive login in a visible owner terminal via `tools::Jobs` (§17.3 A2).
/// Returns `None` if the `jobs` actor is unavailable (e.g. unit tests / non-daemon process).
#[cfg(unix)]
async fn run_in_owner_pty(
    env_name: &str,
    login_name: &str,
    cmd: &str,
    overlay_env: &BTreeMap<String, String>,
    sink: &impl Fn(String),
) -> Option<(bool, String, Option<DeviceCodeInfo>, Option<String>)> {
    let jobs = kameo::actor::ActorRef::<tools::Jobs>::lookup(tools::JOBS_ACTOR)
        .ok()
        .flatten()?;

    // Write a mode-0700 launcher script on the blocking pool so overlay env vars never appear in `ps` argv.
    let mut script = String::from("#!/bin/sh\nrm -f \"$0\" 2>/dev/null || true\n");
    for (k, v) in overlay_env {
        if crate::store::validate_env_key(k).is_ok() {
            let escaped = v.replace('\'', "'\\''");
            script.push_str(&format!("export {k}='{escaped}'\n"));
        }
    }
    script.push_str(cmd);
    script.push('\n');
    let (script_dir, script_path) = tokio::task::spawn_blocking(move || {
        let dir = tempfile::Builder::new()
            .prefix("theuth-login-pty-")
            .tempdir()
            .ok()?;
        let path = dir.path().join("run.sh");
        platform::files::write_atomic_with_mode(&path, script.as_bytes(), Some(0o700)).ok()?;
        Some((dir, path))
    })
    .await
    .ok()??;
    let _script_dir = script_dir;

    let term_id = format!(
        "env-login-{}-{}-{}",
        env_name,
        login_name,
        &uuid::Uuid::now_v7().simple().to_string()[..8]
    );
    let opened_id = jobs
        .ask(tools::OpenOwnerTerminal {
            id: Some(term_id.clone()),
            program: Some(PathBuf::from("/bin/sh")),
            argv: Some(vec![script_path.to_string_lossy().into_owned()]),
            cwd: dirs::home_dir(),
            cols: 100,
            rows: 30,
            name: Some(format!("Sign in: {env_name} / {login_name}")),
        })
        .await
        .ok()?;

    let mut attached = jobs
        .ask(tools::OwnerTerminalAttach {
            id: opened_id.clone(),
            size: None,
        })
        .await
        .ok()?;

    let mut tail = String::new();
    let mut device: Option<DeviceCodeInfo> = None;

    if !attached.replay.is_empty() {
        let chunk = tools::secrets::redact(&String::from_utf8_lossy(&attached.replay)).into_owned();
        append_tail(&mut tail, &chunk);
        if device.is_none()
            && let Some((url, code)) = parse_device_code(&tail)
        {
            device = Some(DeviceCodeInfo { url, code });
        }
        sink(chunk);
    }

    if let Some(exit) = attached.exit {
        let ok = matches!(exit, tools::JobExit::Exited(0));
        return Some((ok, tail, device, Some(opened_id)));
    }

    let deadline = tokio::time::Instant::now() + LOGIN_TIMEOUT;
    let run_ok = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            let msg = format!("\nlogin timed out after {}s\n", LOGIN_TIMEOUT.as_secs());
            append_tail(&mut tail, &msg);
            sink(msg);
            break false;
        }
        match tokio::time::timeout(remaining, attached.rx.recv()).await {
            Ok(Ok(tools::PtyOut::Data(bytes))) => {
                let chunk = tools::secrets::redact(&String::from_utf8_lossy(&bytes)).into_owned();
                append_tail(&mut tail, &chunk);
                if device.is_none()
                    && let Some((url, code)) = parse_device_code(&tail)
                {
                    device = Some(DeviceCodeInfo { url, code });
                }
                sink(chunk);
            }
            Ok(Ok(tools::PtyOut::Exit(exit))) => {
                break matches!(exit, tools::JobExit::Exited(0));
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break false,
            Err(_) => {
                let msg = format!("\nlogin timed out after {}s\n", LOGIN_TIMEOUT.as_secs());
                append_tail(&mut tail, &msg);
                sink(msg);
                break false;
            }
        }
    };

    Some((run_ok, tail, device, Some(opened_id)))
}

#[cfg(not(unix))]
async fn run_in_owner_pty(
    _env_name: &str,
    _login_name: &str,
    _cmd: &str,
    _overlay_env: &BTreeMap<String, String>,
    _sink: &impl Fn(String),
) -> Option<(bool, String, Option<DeviceCodeInfo>, Option<String>)> {
    None
}

async fn run_piped_command(
    cmd: &str,
    overlay_env: &BTreeMap<String, String>,
    sink: &impl Fn(String),
) -> (bool, String, Option<DeviceCodeInfo>) {
    let mut command = host_shell_command(cmd);
    for (k, v) in overlay_env {
        command.env(k, v);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("failed to start login command: {e}");
            sink(msg.clone());
            return (false, msg, None);
        }
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        spawn_reader(stdout, tx.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_reader(stderr, tx.clone());
    }
    drop(tx);

    let mut tail = String::new();
    let mut device: Option<DeviceCodeInfo> = None;
    let deadline = tokio::time::Instant::now() + LOGIN_TIMEOUT;

    let mut timed_out = false;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(chunk)) => {
                let redacted = tools::secrets::redact(&chunk).into_owned();
                append_tail(&mut tail, &redacted);
                if device.is_none()
                    && let Some((url, code)) = parse_device_code(&tail)
                {
                    device = Some(DeviceCodeInfo { url, code });
                }
                sink(redacted);
            }
            Ok(None) => break,
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    if timed_out {
        let _ = child.kill().await;
        let msg = format!("\nlogin timed out after {}s\n", LOGIN_TIMEOUT.as_secs());
        append_tail(&mut tail, &msg);
        sink(msg);
        return (false, tail, device);
    }

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let run_ok = match tokio::time::timeout(remaining, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        Ok(Err(e)) => {
            let msg = format!("\nwait error: {e}\n");
            append_tail(&mut tail, &msg);
            sink(msg);
            false
        }
        Err(_) => {
            let _ = child.kill().await;
            let msg = format!("\nlogin timed out after {}s\n", LOGIN_TIMEOUT.as_secs());
            append_tail(&mut tail, &msg);
            sink(msg);
            false
        }
    };

    (run_ok, tail, device)
}

fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
) {
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let s = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if tx.send(s).is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn host_shell_command(cmd: &str) -> tokio::process::Command {
    #[cfg(unix)]
    {
        let mut c = tokio::process::Command::new("/bin/sh");
        c.arg("-c").arg(cmd);
        c
    }
    #[cfg(windows)]
    {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(cmd);
        c
    }
}

fn append_tail(tail: &mut String, chunk: &str) {
    tail.push_str(chunk);
    if tail.len() > OUTPUT_TAIL_MAX_BYTES {
        let mut start = tail.len() - OUTPUT_TAIL_MAX_BYTES;
        while !tail.is_char_boundary(start) && start < tail.len() {
            start += 1;
        }
        tail.drain(..start);
    }
}

fn first_line_snippet(text: &str) -> String {
    text.trim()
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(160)
        .collect()
}

/// Extract concatenated AWS config text from any `file` primitive in `env` targeting
/// `AWS_CONFIG_FILE` or named `aws-config`.
#[must_use]
pub fn extract_aws_config_text(env: &Environment) -> String {
    let mut parts = Vec::new();
    for prim in &env.primitives {
        if let Primitive::File {
            filename,
            content,
            env: env_key,
            ..
        } = prim
            && (env_key.as_deref() == Some("AWS_CONFIG_FILE")
                || filename == "aws-config"
                || filename == "aws_config")
        {
            parts.push(content.as_str());
        }
    }
    parts.join("\n")
}

/// Compute AWS SSO cache filesystem grants for guarded sandboxes (§16.2, §19.3).
///
/// Supports both AWS CLI v2 `sso-session` profiles (`sha1(session_name)`) and legacy SSO profiles
/// (`sha1(sso_start_url)`), plus `--sso-session <name>` referenced in `env`'s `login` commands.
/// When any SSO session or legacy SSO profile is found, also adds `~/.aws/cli/cache/**` (`readwrite`).
#[must_use]
pub fn sso_cache_grants(env: &Environment, aws_config_text: &str) -> Vec<LoginGrant> {
    let mut cache_keys: Vec<String> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    let mut has_aws_sso_login = false;

    let mut push_key = |key: &str| {
        let trimmed = key.trim();
        if !trimmed.is_empty() && seen_keys.insert(trimmed.to_owned()) {
            cache_keys.push(trimmed.to_owned());
        }
    };

    // 1. Scan `login` commands in `env` for `aws sso login --sso-session <S>`
    for prim in &env.primitives {
        if let Primitive::Login { command, .. } = prim {
            let tokens: Vec<&str> = command.split_whitespace().collect();
            if tokens.len() >= 3
                && (tokens[0] == "aws" || tokens[0].ends_with("/aws"))
                && tokens[1] == "sso"
                && tokens[2] == "login"
            {
                has_aws_sso_login = true;
            }
            for i in 0..tokens.len() {
                if tokens[i] == "--sso-session"
                    && let Some(val) = tokens.get(i + 1)
                {
                    push_key(val.trim_matches(|c| c == '"' || c == '\''));
                } else if let Some(val) = tokens[i].strip_prefix("--sso-session=") {
                    push_key(val.trim_matches(|c| c == '"' || c == '\''));
                }
            }
        }
    }

    // 2. Parse `aws_config_text` INI sections
    #[derive(Default)]
    struct IniSection {
        header: String,
        sso_session: Option<String>,
        sso_start_url: Option<String>,
    }

    let mut sections: Vec<IniSection> = Vec::new();
    let mut current: Option<IniSection> = None;

    for raw_line in aws_config_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(sec) = current.take() {
                sections.push(sec);
            }
            current = Some(IniSection {
                header: line[1..line.len() - 1].trim().to_owned(),
                ..Default::default()
            });
            continue;
        }
        if let Some(sec) = current.as_mut()
            && let Some((k, v)) = line.split_once('=')
        {
            let key = k.trim();
            let val = v.trim();
            if key == "sso_session" && !val.is_empty() {
                sec.sso_session = Some(val.to_owned());
            } else if key == "sso_start_url" && !val.is_empty() {
                sec.sso_start_url = Some(val.to_owned());
            }
        }
    }
    if let Some(sec) = current {
        sections.push(sec);
    }

    // First collect all modern `sso-session` names (from `[sso-session <name>]` headers and profile references).
    for sec in &sections {
        if let Some(name) = sec.header.strip_prefix("sso-session") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                push_key(trimmed);
            }
        }
        if let Some(sess) = &sec.sso_session {
            push_key(sess);
        }
    }

    // Then collect legacy profiles (`sso_start_url` present on a non-`sso-session` section without `sso_session`).
    for sec in &sections {
        if sec.header.starts_with("sso-session") {
            continue;
        }
        if sec.sso_session.is_none()
            && let Some(start_url) = &sec.sso_start_url
        {
            push_key(start_url);
        }
    }

    let mut grants: Vec<LoginGrant> = Vec::new();
    let mut seen_globs: BTreeSet<String> = BTreeSet::new();

    for key in &cache_keys {
        let hash = sha1_hex(key.as_bytes());
        let glob = format!("~/.aws/sso/cache/{hash}.json");
        if seen_globs.insert(glob.clone()) {
            grants.push(LoginGrant {
                glob,
                access: PathAccess::Readwrite,
            });
        }
    }

    if !cache_keys.is_empty() || has_aws_sso_login {
        let cli_cache = "~/.aws/cli/cache/**".to_owned();
        if seen_globs.insert(cli_cache.clone()) {
            grants.push(LoginGrant {
                glob: cli_cache,
                access: PathAccess::Readwrite,
            });
        }
    }

    grants
}

/// Parse device-code verification URL and user code from CLI output (§16.2, §19.3).
///
/// Handles:
/// - AWS CLI (`aws sso login --use-device-code`):
///   URL on its own line (`https://device.sso.<region>.amazonaws.com/` or `https://.../?user_code=...`)
///   followed by `Then enter the code:` and `XXXX-XXXX`
/// - Azure CLI (`az login --use-device-code`):
///   `... open the page https://microsoft.com/devicelogin and enter the code A1B2C3D4E ...`
/// - GitHub CLI (`gh auth login`):
///   `! First copy your one-time code: 1234-5678` + `https://github.com/login/device`
#[must_use]
pub fn parse_device_code(output: &str) -> Option<(String, String)> {
    let url = extract_verification_url(output)?;
    let code = extract_user_code(output, &url)?;
    Some((url, code))
}

fn extract_verification_url(output: &str) -> Option<String> {
    let mut urls: Vec<String> = Vec::new();
    for token in output.split_whitespace() {
        let clean = token.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';'
            )
        });
        let clean = clean.trim_end_matches('.');
        if clean.starts_with("https://") || clean.starts_with("http://") {
            urls.push(clean.to_owned());
        }
    }
    if urls.is_empty() {
        return None;
    }
    // Prefer URLs that look like device/SSO verification endpoints.
    urls.iter()
        .find(|u| {
            let lower = u.to_ascii_lowercase();
            lower.contains("device")
                || lower.contains("sso")
                || lower.contains("awsapps.com")
                || lower.contains("login")
                || lower.contains("activate")
        })
        .cloned()
        .or_else(|| urls.into_iter().next())
}

fn extract_user_code(output: &str, url: &str) -> Option<String> {
    let lines: Vec<&str> = output.lines().collect();

    // 1. Look for explicit prompt phrases like "Then enter the code:", "one-time code:", "user code:".
    for (idx, raw) in lines.iter().enumerate() {
        let lower = raw.to_ascii_lowercase();
        for marker in [
            "enter the code:",
            "one-time code:",
            "user code:",
            "verification code:",
            "code:",
        ] {
            if let Some(pos) = lower.find(marker) {
                let after = raw[pos + marker.len()..].trim();
                if let Some(tok) = after.split_whitespace().next()
                    && let Some(clean) = clean_code_candidate(tok)
                {
                    return Some(clean);
                }
                // Check subsequent non-empty lines (AWS prints a blank line before `ABCD-EFGH`).
                for next in lines.iter().skip(idx + 1) {
                    let trimmed = next.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Some(tok) = trimmed.split_whitespace().next()
                        && let Some(clean) = clean_code_candidate(tok)
                    {
                        return Some(clean);
                    }
                    break;
                }
            }
        }

        // Inline phrase without colon, e.g. Azure CLI: "enter the code A1B2C3D4E to authenticate"
        if let Some(pos) = lower.find("enter the code ") {
            let after = raw[pos + "enter the code ".len()..].trim();
            if let Some(tok) = after.split_whitespace().next()
                && let Some(clean) = clean_code_candidate(tok)
            {
                return Some(clean);
            }
        }
    }

    // 2. Query param `user_code=...` in the verification URL (AWS sometimes embeds it).
    if let Some((_, query)) = url.split_once('?') {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("user_code=")
                && let Some(clean) = clean_code_candidate(val)
            {
                return Some(clean);
            }
        }
    }

    // 3. Fallback: standalone `XXXX-XXXX` hyphenated uppercase device code on its own line.
    for raw in &lines {
        let trimmed = raw.trim();
        if is_hyphenated_device_code(trimmed) {
            return Some(trimmed.to_owned());
        }
    }

    None
}

fn clean_code_candidate(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | '(' | ')' | '[' | ']' | '"' | '\'' | '`'
        )
    });
    if trimmed.len() < 4 || trimmed.len() > 24 {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    if !trimmed
        .chars()
        .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_hyphenated_device_code(s: &str) -> bool {
    let Some((left, right)) = s.split_once('-') else {
        return false;
    };
    !right.contains('-')
        && (3..=6).contains(&left.len())
        && (3..=6).contains(&right.len())
        && left
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && right
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Parse credential expiry timestamp (Unix epoch ms) from AWS SSO cache JSON (`expiresAt`)
/// or STS / kube credential JSON without returning or exposing any token values (§17.3 A3).
#[must_use]
pub fn parse_sso_cache_expiry_ms(json_text: &str) -> Option<i64> {
    let val: serde_json::Value = serde_json::from_str(json_text).ok()?;
    extract_expiry_ms_from_json(&val)
}

/// Extract credential expiry timestamp (Unix epoch ms) from a `login.check` command's stdout
/// if it contains JSON with an expiry field (e.g. STS `Expiration` or kube `expirationTimestamp`).
#[must_use]
pub fn parse_check_output_expiry_ms(output: &str) -> Option<i64> {
    let trimmed = output.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return extract_expiry_ms_from_json(&val);
    }
    None
}

fn extract_expiry_ms_from_json(val: &serde_json::Value) -> Option<i64> {
    let obj = val.as_object()?;
    for key in [
        "expiresAt",
        "Expiration",
        "expirationTimestamp",
        "expires_at",
        "expiration",
    ] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str())
            && let Some(ms) = parse_iso8601_ms(s)
        {
            return Some(ms);
        }
    }
    // Nested AWS STS `Credentials.Expiration` or kube `status.expirationTimestamp`
    for container in ["Credentials", "credentials", "status"] {
        if let Some(nested) = obj.get(container)
            && let Some(ms) = extract_expiry_ms_from_json(nested)
        {
            return Some(ms);
        }
    }
    None
}

fn parse_iso8601_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    // AWS CLI sometimes writes `"2026-12-03T18:30:00UTC"` instead of `"Z"`.
    if let Some(prefix) = trimmed.strip_suffix("UTC") {
        let normalized = format!("{prefix}Z");
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return Some(dt.timestamp_millis());
        }
    }
    None
}

/// Read only the matching `~/.aws/sso/cache/<sha1>.json` files for `env` under `home_dir`
/// and return the earliest `expiresAt` timestamp in Unix epoch ms without returning tokens (§17.3 A3).
#[must_use]
pub fn read_sso_cache_expiry_ms(
    env: &Environment,
    aws_config_text: &str,
    home_dir: &Path,
) -> Option<i64> {
    let grants = sso_cache_grants(env, aws_config_text);
    let mut earliest: Option<i64> = None;
    for grant in grants {
        let Some(rel) = grant.glob.strip_prefix("~/") else {
            continue;
        };
        if !rel.ends_with(".json") || rel.contains('*') {
            continue;
        }
        let path = home_dir.join(rel);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(ms) = parse_sso_cache_expiry_ms(&raw) {
            earliest = Some(match earliest {
                Some(prev) => prev.min(ms),
                None => ms,
            });
        }
    }
    earliest
}

/// Async variant of [`read_sso_cache_expiry_ms`] using [`tokio::fs::read_to_string`] so async
/// login checks never block Tokio worker threads.
pub async fn read_sso_cache_expiry_ms_async(
    env: &Environment,
    aws_config_text: &str,
    home_dir: &Path,
) -> Option<i64> {
    let grants = sso_cache_grants(env, aws_config_text);
    let mut earliest: Option<i64> = None;
    for grant in grants {
        let Some(rel) = grant.glob.strip_prefix("~/") else {
            continue;
        };
        if !rel.ends_with(".json") || rel.contains('*') {
            continue;
        }
        let path = home_dir.join(rel);
        let Ok(raw) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        if let Some(ms) = parse_sso_cache_expiry_ms(&raw) {
            earliest = Some(match earliest {
                Some(prev) => prev.min(ms),
                None => ms,
            });
        }
    }
    earliest
}

/// SHA-1 returning a 40-character lowercase hex digest (via the `sha1` crate).
///
/// Used exclusively to match AWS CLI's `~/.aws/sso/cache/<sha1>.json` filename convention.
#[must_use]
pub fn sha1_hex(input: &[u8]) -> String {
    let digest = Sha1::digest(input);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EnvColor, EnvPolicy, EnvStatus};

    fn blank_env() -> Environment {
        Environment {
            name: "acme-prod".to_owned(),
            title: "Acme Prod".to_owned(),
            parent: crate::model::default_parent(),
            color: EnvColor::Orange,
            status: EnvStatus::Approved,
            created_by: "human".to_owned(),
            primitives: Vec::new(),
            policy: EnvPolicy::default(),
            checks: None,
            revision: 0,
            approved_revision: None,
            guard: crate::model::GuardMode::Off,
            hidden_paths: Vec::new(),
        }
    }

    #[test]
    fn sha1_matches_nist_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn sso_cache_grants_computes_sha1_for_sso_session_and_legacy_profiles() {
        let mut env = blank_env();
        env.primitives.push(Primitive::Login {
            name: "corp-sso".to_owned(),
            command: "aws sso login --sso-session corp".to_owned(),
            check: None,
            device_code: false,
            interactive: true,
            grants: Vec::new(),
        });

        let aws_config = r#"
[sso-session corp]
sso_start_url = https://corp.awsapps.com/start
sso_region = us-east-1

[profile prod-admin]
sso_session = corp
sso_account_id = 111111111111
sso_role_name = Admin

[profile legacy-ops]
sso_start_url = https://legacy.awsapps.com/start
sso_region = us-west-2
sso_account_id = 222222222222
sso_role_name = ReadOnly
"#;

        let grants = sso_cache_grants(&env, aws_config);
        let expected_session_hash = sha1_hex(b"corp");
        let expected_legacy_hash = sha1_hex(b"https://legacy.awsapps.com/start");

        assert_eq!(
            grants,
            vec![
                LoginGrant {
                    glob: format!("~/.aws/sso/cache/{expected_session_hash}.json"),
                    access: PathAccess::Readwrite,
                },
                LoginGrant {
                    glob: format!("~/.aws/sso/cache/{expected_legacy_hash}.json"),
                    access: PathAccess::Readwrite,
                },
                LoginGrant {
                    glob: "~/.aws/cli/cache/**".to_owned(),
                    access: PathAccess::Readwrite,
                },
            ]
        );
    }

    #[test]
    fn sso_cache_grants_does_not_hash_start_url_when_profile_uses_sso_session() {
        let env = blank_env();
        let aws_config = r#"
[sso-session acme]
sso_start_url = https://acme.awsapps.com/start

[profile acme-core]
sso_session = acme
sso_start_url = https://acme.awsapps.com/start
"#;
        let grants = sso_cache_grants(&env, aws_config);
        let session_glob = format!("~/.aws/sso/cache/{}.json", sha1_hex(b"acme"));
        let start_url_glob = format!(
            "~/.aws/sso/cache/{}.json",
            sha1_hex(b"https://acme.awsapps.com/start")
        );
        assert!(grants.iter().any(|g| g.glob == session_glob));
        assert!(!grants.iter().any(|g| g.glob == start_url_glob));
        assert!(grants.iter().any(|g| g.glob == "~/.aws/cli/cache/**"));
    }

    #[test]
    fn parse_device_code_handles_aws_sso_output_and_other_clis() {
        let aws_out = "\
Attempting to automatically open the SSO authorization page in your default browser.\n\
If the browser does not open or you wish to use a different device to authorize this request, open the following URL:\n\
\n\
https://device.sso.us-east-1.amazonaws.com/\n\
\n\
Then enter the code:\n\
\n\
ABCD-EFGH\n";
        assert_eq!(
            parse_device_code(aws_out),
            Some((
                "https://device.sso.us-east-1.amazonaws.com/".to_owned(),
                "ABCD-EFGH".to_owned()
            ))
        );

        let aws_query = "Open https://device.sso.us-west-2.amazonaws.com/?user_code=WXYZ-1234 in your browser.\n";
        assert_eq!(
            parse_device_code(aws_query),
            Some((
                "https://device.sso.us-west-2.amazonaws.com/?user_code=WXYZ-1234".to_owned(),
                "WXYZ-1234".to_owned()
            ))
        );

        let az_out = "To sign in, use a web browser to open the page https://microsoft.com/devicelogin and enter the code A1B2C3D4E to authenticate.";
        assert_eq!(
            parse_device_code(az_out),
            Some((
                "https://microsoft.com/devicelogin".to_owned(),
                "A1B2C3D4E".to_owned()
            ))
        );

        assert_eq!(parse_device_code("nothing relevant here"), None);
    }

    #[test]
    fn parse_sso_cache_expiry_extracts_timestamp_without_returning_tokens() {
        let cache_z = r#"{
            "startUrl": "https://corp.awsapps.com/start",
            "region": "us-east-1",
            "accessToken": "DO-NOT-RETURN-ME",
            "expiresAt": "2026-12-03T18:30:00Z"
        }"#;
        let expected = DateTime::parse_from_rfc3339("2026-12-03T18:30:00Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(parse_sso_cache_expiry_ms(cache_z), Some(expected));

        // AWS CLI sometimes formats expiresAt with literal "UTC"
        let cache_utc = r#"{
            "accessToken": "ALSO-SECRET",
            "expiresAt": "2026-12-03T18:30:00UTC"
        }"#;
        assert_eq!(parse_sso_cache_expiry_ms(cache_utc), Some(expected));

        // STS Credentials JSON
        let sts = r#"{
            "Credentials": {
                "AccessKeyId": "ASIA...",
                "SecretAccessKey": "SECRET",
                "SessionToken": "TOKEN",
                "Expiration": "2026-12-03T18:30:00+00:00"
            }
        }"#;
        assert_eq!(parse_check_output_expiry_ms(sts), Some(expected));

        // Reading from fake HOME cache file
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join(".aws/sso/cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let hash = sha1_hex(b"corp");
        std::fs::write(cache_dir.join(format!("{hash}.json")), cache_z).unwrap();

        let env = blank_env();
        let cfg = "[sso-session corp]\nsso_start_url = https://corp.awsapps.com/start\n";
        assert_eq!(
            read_sso_cache_expiry_ms(&env, cfg, tmp.path()),
            Some(expected)
        );
    }

    #[test]
    fn maybe_append_device_code_flag_only_augments_aws_sso_login() {
        assert_eq!(
            maybe_append_device_code_flag("aws sso login --sso-session corp"),
            "aws sso login --sso-session corp --use-device-code"
        );
        assert_eq!(
            maybe_append_device_code_flag("aws sso login --sso-session corp --use-device-code"),
            "aws sso login --sso-session corp --use-device-code"
        );
        assert_eq!(
            maybe_append_device_code_flag("gcloud auth login"),
            "gcloud auth login"
        );
    }

    #[tokio::test]
    async fn check_all_and_run_login_execute_on_host_and_stream_output() {
        let mut env = blank_env();
        env.primitives.push(Primitive::Var {
            key: "LOGIN_TEST_FLAG".to_owned(),
            value: "ok-val".to_owned(),
        });
        env.primitives.push(Primitive::Login {
            name: "demo-sso".to_owned(),
            command: "echo 'open https://device.sso.us-east-1.amazonaws.com/'; echo 'Then enter the code:'; echo 'ABCD-EFGH'".to_owned(),
            check: Some("test \"$LOGIN_TEST_FLAG\" = \"ok-val\" && echo signed-in".to_owned()),
            device_code: true,
            interactive: false,
            grants: Vec::new(),
        });

        let mut overlay = BTreeMap::new();
        overlay.insert("LOGIN_TEST_FLAG".to_owned(), "ok-val".to_owned());

        let states = check_all(&env, &overlay).await;
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].name, "demo-sso");
        assert_eq!(states[0].state, LoginStatus::Ok);
        assert!(states[0].detail.contains("signed-in"));

        let chunks = std::sync::Mutex::new(Vec::new());
        let outcome = run_login(&env, "demo-sso", SessionId::new(), true, |s| {
            chunks.lock().unwrap().push(s);
        })
        .await;
        assert_eq!(outcome.state, LoginStatus::Ok);
        assert_eq!(
            outcome.device,
            Some(DeviceCodeInfo {
                url: "https://device.sso.us-east-1.amazonaws.com/".to_owned(),
                code: "ABCD-EFGH".to_owned(),
            })
        );
        assert!(!chunks.lock().unwrap().is_empty());
    }
}
