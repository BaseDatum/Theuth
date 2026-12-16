//! Antigravity (`agy`) CLI quota reader and defensive parser.
//!
//! Hard rule: quota comes ONLY from the `agy` CLI itself — either an ACP
//! `/usage` response from a live local `agy` child, or `agy -p "/usage"`
//! spawned as a subprocess on the engine that owns that `agy` install.
//! This module never makes HTTP requests, never reads `agy` credentials or
//! state directories, and never impersonates the `agy` client.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::UsageWindow;
use super::poll::PollData;

/// Bounded wall-clock timeout for a single `agy -p "/usage"` subprocess.
pub(crate) const CLI_TIMEOUT: Duration = Duration::from_secs(20);

/// Resolved `agy` executable and any environment variables from `agents.yaml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgyCommand {
    pub program: PathBuf,
    pub env: BTreeMap<String, String>,
}

/// Outcome of one `agy -p "/usage"` subprocess invocation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum AgyFetch {
    /// Parsed at least one valid quota window.
    Ok(PollData),
    /// `agy` binary is not installed or disappeared before spawn.
    Absent,
    /// Subprocess failed, timed out, or produced unparseable output.
    Failed(String),
}

/// Resolve the `agy` CLI binary on this engine:
/// 1. First look for a `Variant::Cli` Antigravity entry in `<data_dir>/acp/agents.yaml`
///    (theuth's own harness registry — never `agy`'s config or credentials).
/// 2. Otherwise fall back to `agy` on `PATH`.
pub(crate) fn resolve_binary_with_path(
    data_dir: &Path,
    path_env: Option<&OsStr>,
) -> Option<AgyCommand> {
    #[cfg(not(target_os = "ios"))]
    if let Ok(entries) = acp::agents::load(data_dir) {
        for (key, entry) in entries {
            if acp::antigravity::variant_for_entry(&key, &entry)
                == Some(acp::antigravity::Variant::Cli)
                && let Some(program) = resolve_executable(&entry.command, path_env)
            {
                return Some(AgyCommand {
                    program,
                    env: entry.env,
                });
            }
        }
    }
    #[cfg(target_os = "ios")]
    let _ = data_dir;
    let program = resolve_executable("agy", path_env)?;
    Some(AgyCommand {
        program,
        env: BTreeMap::new(),
    })
}

fn resolve_executable(cmd: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.components().count() > 1 || p.is_absolute() {
        return p.is_file().then(|| p.to_path_buf());
    }
    let path_env = path_env?;
    for dir in std::env::split_paths(path_env) {
        let candidate = dir.join(trimmed);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{trimmed}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

/// Run `<program> -p "/usage"` once with piped stdio (non-TTY mode, which
/// emits tab-separated RFC 3339 rows without making a model call).
pub(crate) async fn fetch_cli(cmd: &AgyCommand) -> AgyFetch {
    fetch_cli_with_timeout(cmd, CLI_TIMEOUT).await
}

pub(crate) async fn fetch_cli_with_timeout(cmd: &AgyCommand, timeout: Duration) -> AgyFetch {
    let mut proc = tokio::process::Command::new(&cmd.program);
    proc.args(["-p", "/usage"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(&cmd.env)
        .kill_on_drop(true);

    let child = match proc.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AgyFetch::Absent,
        Err(e) => return AgyFetch::Failed(format!("spawn {}: {e}", cmd.program.display())),
    };

    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return AgyFetch::Failed(format!("wait {}: {e}", cmd.program.display())),
        Err(_) => return AgyFetch::Failed("agy -p \"/usage\" timed out".into()),
    };

    if !output.status.success() {
        let code = output
            .status
            .code()
            .map_or_else(|| "signal".into(), |c| c.to_string());
        return AgyFetch::Failed(format!("agy -p \"/usage\" exited with {code}"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    match parse_usage_output(&stdout) {
        Some(data) => AgyFetch::Ok(data),
        None => AgyFetch::Failed("agy -p \"/usage\" returned no parseable quota rows".into()),
    }
}

/// Parse tab-separated `agy -p "/usage"` (or ACP `/usage`) output into
/// `UsageWindow`s.
///
/// Expected row format (one per line):
/// `<bucket>\t<window>\t<pct>%\t<reset RFC3339>` (4th column optional).
///
/// Defensive rules:
/// - Unknown / header / blank / malformed lines are ignored.
/// - `<pct>%` is remaining by default (`* Limit Remaining`), converted to
///   `used_fraction = (100 - pct) / 100`.
/// - An epoch reset (`1970-01-01T00:00:00Z`, i.e. timestamp <= 0 ms) means an
///   untouched/unused bucket and maps to `resets_at_ms = None`.
/// - Returns `None` when zero valid rows are present.
pub(crate) fn parse_usage_output(raw: &str) -> Option<PollData> {
    let mut windows: Vec<UsageWindow> = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if !line.contains('\t') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 3 {
            continue;
        }
        let bucket_raw = cols[0].trim();
        let window_raw = cols[1].trim();
        let pct_raw = cols[2].trim();
        let reset_raw = cols.get(3).map(|s| s.trim());

        if bucket_raw.is_empty() || window_raw.is_empty() {
            continue;
        }
        let Some(pct_num) = pct_raw
            .strip_suffix('%')
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|f| f.is_finite() && (0.0..=100.0).contains(f))
        else {
            continue;
        };

        let (bucket_id, bucket_label) = classify_bucket(bucket_raw);
        let (window_id, span_label, window_secs, is_used) = classify_window(window_raw);
        if bucket_id.is_empty() || window_id.is_empty() {
            continue;
        }

        let used_fraction = if is_used {
            (pct_num / 100.0).clamp(0.0, 1.0)
        } else {
            ((100.0 - pct_num) / 100.0).clamp(0.0, 1.0)
        };
        // Avoid `-0.0` or IEEE 754 drift like `0.22999999999999998` for `100 - 77`.
        let used_fraction = (used_fraction * 10_000.0).round() / 10_000.0;

        let resets_at_ms = reset_raw.and_then(parse_reset_ms);

        let id = format!("{bucket_id}:{window_id}");
        let label = format!("{bucket_label} · {span_label}");
        let win = UsageWindow {
            id,
            label,
            used_fraction,
            resets_at_ms,
            window_secs,
            history: Vec::new(),
        };
        if let Some(existing) = windows.iter_mut().find(|w| w.id == win.id) {
            *existing = win;
        } else {
            windows.push(win);
        }
    }

    if windows.is_empty() {
        return None;
    }

    Some(PollData {
        windows,
        ..PollData::default()
    })
}

fn classify_bucket(raw: &str) -> (String, String) {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("gemini") {
        ("gemini".into(), "Gemini".into())
    } else if lower.contains("claude") || lower.contains("gpt") {
        ("claude_gpt".into(), "Claude & GPT".into())
    } else {
        (slugify(raw), raw.to_owned())
    }
}

fn classify_window(raw: &str) -> (String, String, Option<u64>, bool) {
    let lower = raw.to_ascii_lowercase();
    let is_used = lower.contains("used") && !lower.contains("remaining");
    if lower.contains("five hour")
        || lower.contains("5 hour")
        || lower.contains("5-hour")
        || lower.contains("5h")
    {
        ("five_hour".into(), "5-hour".into(), Some(18_000), is_used)
    } else if lower.contains("weekly")
        || lower.contains("week")
        || lower.contains("7 day")
        || lower.contains("7-day")
        || lower.contains("7d")
    {
        ("weekly".into(), "Weekly".into(), Some(604_800), is_used)
    } else if lower.contains("daily")
        || lower.contains("day")
        || lower.contains("24 hour")
        || lower.contains("24h")
    {
        ("daily".into(), "Daily".into(), Some(86_400), is_used)
    } else if lower.contains("monthly") || lower.contains("month") || lower.contains("30 day") {
        ("monthly".into(), "Monthly".into(), None, is_used)
    } else {
        (slugify(raw), raw.to_owned(), None, is_used)
    }
}

fn parse_reset_ms(raw: &str) -> Option<u64> {
    if raw.is_empty() {
        return None;
    }
    let dt = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    let ms = dt.timestamp_millis();
    // Epoch reset (`1970-01-01T00:00:00Z`) denotes an untouched/unused bucket.
    if ms <= 0 { None } else { Some(ms as u64) }
}

fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_sep = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    out.trim_end_matches('_').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_SAMPLE: &str = "\
Gemini Models\tWeekly Limit Remaining\t77%\t2026-12-21T10:34:23Z
Gemini Models\tFive Hour Limit Remaining\t94%\t2026-12-16T14:36:13Z
Claude and GPT models\tWeekly Limit Remaining\t100%\t1970-01-01T00:00:00Z
Claude and GPT models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z
";

    #[test]
    fn parses_real_agy_usage_sample_and_epoch_resets() {
        let data = parse_usage_output(REAL_SAMPLE).expect("sample parses");
        assert_eq!(data.windows.len(), 4);

        let w0 = &data.windows[0];
        assert_eq!(w0.id, "gemini:weekly");
        assert_eq!(w0.label, "Gemini · Weekly");
        assert!((w0.used_fraction - 0.23).abs() < 1e-9);
        assert_eq!(w0.window_secs, Some(604_800));
        assert_eq!(
            w0.resets_at_ms,
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-12-21T10:34:23Z")
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        let w1 = &data.windows[1];
        assert_eq!(w1.id, "gemini:five_hour");
        assert_eq!(w1.label, "Gemini · 5-hour");
        assert!((w1.used_fraction - 0.06).abs() < 1e-9);
        assert_eq!(w1.window_secs, Some(18_000));
        assert_eq!(
            w1.resets_at_ms,
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-12-16T14:36:13Z")
                    .unwrap()
                    .timestamp_millis() as u64
            )
        );

        // Epoch reset (1970-01-01T00:00:00Z) = untouched bucket -> resets_at_ms = None.
        let w2 = &data.windows[2];
        assert_eq!(w2.id, "claude_gpt:weekly");
        assert_eq!(w2.label, "Claude & GPT · Weekly");
        assert_eq!(w2.used_fraction, 0.0);
        assert_eq!(w2.resets_at_ms, None);
        assert_eq!(w2.window_secs, Some(604_800));

        let w3 = &data.windows[3];
        assert_eq!(w3.id, "claude_gpt:five_hour");
        assert_eq!(w3.label, "Claude & GPT · 5-hour");
        assert_eq!(w3.used_fraction, 0.0);
        assert_eq!(w3.resets_at_ms, None);
        assert_eq!(w3.window_secs, Some(18_000));
    }

    #[test]
    fn parser_ignores_unknown_lines_and_rejects_empty_or_garbage() {
        assert!(parse_usage_output("").is_none());
        assert!(parse_usage_output("   \n\n").is_none());
        assert!(parse_usage_output("Quota:\nnot a tab row\nfoo\tbar\tbaz\n").is_none());
        assert!(parse_usage_output("Gemini Models\tWeekly\t150%\t2026-12-21T10:34:23Z").is_none());
        assert!(parse_usage_output("Gemini Models\tWeekly\t-5%\t2026-12-21T10:34:23Z").is_none());

        // Mixed surrounding lines (e.g. ACP /usage context summary + quota rows) still parse cleanly.
        let mixed = "\
Context: 12k / 1048k tokens
Quota:
Gemini Models\tFive Hour Limit Remaining\t0%\t2026-12-16T14:36:13Z
Garbage\tline\tno-percent
Future Bucket\tDaily Limit Remaining\t50%\tnot-a-date
";
        let data = parse_usage_output(mixed).expect("parses valid lines");
        assert_eq!(data.windows.len(), 2);
        assert_eq!(data.windows[0].id, "gemini:five_hour");
        assert_eq!(data.windows[0].used_fraction, 1.0);
        assert_eq!(data.windows[1].id, "future_bucket:daily");
        assert_eq!(data.windows[1].label, "Future Bucket · Daily");
        assert!((data.windows[1].used_fraction - 0.5).abs() < 1e-9);
        assert_eq!(data.windows[1].resets_at_ms, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stub_agy_binary_via_agents_yaml_and_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_dir("agy-stub-bin");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let stub = bin_dir.join("agy");
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"-p\" ] && [ \"$2\" = \"/usage\" ]; then\n  printf '%s' '{}'\n  exit 0\nfi\nexit 2\n",
            REAL_SAMPLE.replace('\'', "'\\''")
        );
        std::fs::write(&stub, script).unwrap();
        let mut perms = std::fs::metadata(&stub).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub, perms).unwrap();

        // 1. Resolved from PATH when agents.yaml has no entry.
        let from_path =
            resolve_binary_with_path(dir.path(), Some(bin_dir.as_os_str())).expect("found on PATH");
        assert_eq!(from_path.program, stub);
        match fetch_cli(&from_path).await {
            AgyFetch::Ok(data) => {
                assert_eq!(data.windows.len(), 4);
                assert_eq!(data.windows[0].id, "gemini:weekly");
                assert!((data.windows[0].used_fraction - 0.23).abs() < 1e-9);
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        // 2. Resolved from agents.yaml even with empty PATH.
        let mut entries = BTreeMap::new();
        entries.insert(
            "agy".to_owned(),
            acp::Entry {
                command: stub.display().to_string(),
                args: vec!["acp".into()],
                env: BTreeMap::new(),
                description: None,
                model: None,
                skills: None,
                skills_dir: None,
                mcp: None,
                mcp_allow: Vec::new(),
                plugin: None,
                reports: None,
                steering: acp::SteerKeys::default(),
            },
        );
        acp::agents::save(dir.path(), &entries).unwrap();
        let from_yaml =
            resolve_binary_with_path(dir.path(), Some(OsStr::new(""))).expect("found via yaml");
        assert_eq!(from_yaml.program, stub);
        assert!(matches!(fetch_cli(&from_yaml).await, AgyFetch::Ok(_)));

        // 3. Absent binary resolves to None and fetch_cli returns Absent.
        let empty = crate::test_dir("agy-absent");
        assert!(resolve_binary_with_path(empty.path(), Some(OsStr::new(""))).is_none());
        let missing = AgyCommand {
            program: empty.path().join("does-not-exist-agy"),
            env: BTreeMap::new(),
        };
        assert_eq!(fetch_cli(&missing).await, AgyFetch::Absent);

        // 4. Unparseable output returns Failed (never panics, never fabricates windows).
        let bad = bin_dir.join("agy-bad");
        std::fs::write(&bad, "#!/bin/sh\necho 'not valid quota output'\n").unwrap();
        let mut perms = std::fs::metadata(&bad).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bad, perms).unwrap();
        let bad_cmd = AgyCommand {
            program: bad,
            env: BTreeMap::new(),
        };
        assert!(matches!(fetch_cli(&bad_cmd).await, AgyFetch::Failed(_)));
    }

    /// Hard-rule static audit: `crates/agent/src/limits` must never reference
    /// direct Google/Antigravity HTTP endpoints or agy credential/state files.
    #[test]
    fn no_direct_google_or_antigravity_endpoints_or_agy_credentials() {
        let sources = [
            ("limits/agy.rs", include_str!("agy.rs")),
            ("limits/mod.rs", include_str!("mod.rs")),
            ("limits/poll.rs", include_str!("poll.rs")),
            ("limits/headers.rs", include_str!("headers.rs")),
        ];
        // Split needles so this test file itself does not contain literal endpoint strings.
        let forbidden: [String; 8] = [
            ["google", "apis.com"].concat(),
            ["cloudcode", "-pa"].concat(),
            ["daily-cloud", "code"].concat(),
            ["antigravity", ".google"].concat(),
            ["accounts.google", ".com"].concat(),
            [".gemini/", "antigravity"].concat(),
            ["oauth_creds", ".json"].concat(),
            ["application_default", "_credentials"].concat(),
        ];
        for (name, src) in sources {
            let lower = src.to_ascii_lowercase();
            for needle in &forbidden {
                assert!(
                    !lower.contains(needle.as_str()),
                    "HARD RULE VIOLATION: {name} must not contain `{needle}`"
                );
            }
        }
    }
}
