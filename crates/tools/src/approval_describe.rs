//! Redacted argument formatting and obviousness heuristic for approval explanations
//! (design doc 239).

use crate::Risk;

/// Maximum characters kept for a single-line argument value before summarizing or truncating.
const MAX_LINE_CHARS: usize = 120;

/// Format tool arguments for approval explanation prompts, mirroring the UI's `describe(name, args)`
/// while guaranteeing that any registered secret values are scrubbed via [`crate::secrets::redact`].
/// `{{secret:NAME}}` placeholders are preserved intact.
#[must_use]
pub fn describe_approval_args(tool: &str, args: &serde_json::Value) -> Vec<String> {
    let mut clean = args.clone();
    crate::secrets::redact_value(&mut clean);

    let mut lines = Vec::new();
    let Some(obj) = clean.as_object() else {
        if !clean.is_null() {
            lines.push(truncate_chars(&clean.to_string(), MAX_LINE_CHARS));
        }
        return redact_lines(lines);
    };

    if tool == "shell"
        && let Some(cmd) = obj.get("command").and_then(|v| v.as_str())
    {
        for (i, line) in cmd.lines().enumerate() {
            if i == 0 {
                lines.push(format!("$ {line}"));
            } else {
                lines.push(format!("  {line}"));
            }
        }
        if let Some(cwd) = obj.get("cwd").and_then(|v| v.as_str())
            && !cwd.is_empty()
        {
            lines.push(format!("cwd: {cwd}"));
        }
        if let Some(env) = obj.get("env").and_then(|v| v.as_object()) {
            for (k, v) in env {
                let val = match v.as_str() {
                    Some(s) => s.to_owned(),
                    None => v.to_string(),
                };
                lines.push(format!("env {k}={val}"));
            }
        }
        return redact_lines(lines);
    }

    let is_wb = tool.starts_with("wb_");
    for (k, v) in obj {
        if is_wb
            && let Some(inner) = v.as_object()
            && let Some(t) = inner.get("t").and_then(|x| x.as_str())
        {
            lines.push(format!("{k}:"));
            for line in t.lines() {
                lines.push(format!("  {line}"));
            }
            continue;
        }
        match v.as_str() {
            Some(s) => {
                if !s.contains('\n') && s.chars().count() <= MAX_LINE_CHARS {
                    lines.push(format!("{k}: {s}"));
                } else {
                    let n_lines = s.lines().count().max(1);
                    lines.push(format!("{k}: ({n_lines} lines, {} bytes)", s.len()));
                }
            }
            None => {
                let rendered = v.to_string();
                lines.push(format!(
                    "{k}: {}",
                    truncate_chars(&rendered, MAX_LINE_CHARS)
                ));
            }
        }
    }

    redact_lines(lines)
}

fn redact_lines(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .map(|l| crate::secrets::redact(&l).into_owned())
        .collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Sensitive path substrings that disqualify a single-path edit from being treated as obvious.
const SENSITIVE_PATH_MARKERS: &[&str] =
    &["/etc/", ".ssh", ".aws", ".gnupg", "config.yaml", "secrets"];

/// Read-only single-path / inspection tools considered obvious when `risk == Risk::ReadOnly`.
const OBVIOUS_READ_TOOLS: &[&str] = &[
    "read_file",
    "read",
    "list_dir",
    "glob",
    "grep",
    "search_files",
    "stat",
];

/// Single-path file edit tools considered obvious when targeting a single non-sensitive path.
const OBVIOUS_EDIT_TOOLS: &[&str] = &["write_file", "edit", "edit_file", "replace_in_file"];

/// Single-token read-only shell commands considered obvious (when unpiped/unchained).
const OBVIOUS_SHELL_BINS: &[&str] = &[
    "ls", "pwd", "whoami", "date", "uname", "which", "cat", "head", "tail", "wc",
];

/// Returns `true` when the tool call's purpose is immediately obvious from the card itself,
/// so no title-model explanation call is needed (design doc 239 §A).
#[must_use]
pub fn is_obvious_approval(tool: &str, args: &serde_json::Value, risk: Risk) -> bool {
    if risk == Risk::Destructive {
        return false;
    }
    if crate::secrets::mentions(args) || args.to_string().contains("{{secret:") {
        return false;
    }

    if risk == Risk::ReadOnly && OBVIOUS_READ_TOOLS.contains(&tool) {
        return true;
    }

    if OBVIOUS_EDIT_TOOLS.contains(&tool) {
        let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
            return false;
        };
        let path = path.trim();
        if path.is_empty() {
            return false;
        }
        let lower = path.to_ascii_lowercase();
        if SENSITIVE_PATH_MARKERS.iter().any(|m| lower.contains(m)) {
            return false;
        }
        return true;
    }

    if tool == "shell" {
        let Some(cmd) = args.get("command").and_then(|v| v.as_str()) else {
            return false;
        };
        return is_obvious_shell_command(cmd);
    }

    false
}

fn is_obvious_shell_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Reject pipes, chains, redirections, subshells, multi-line scripts.
    if trimmed.contains('\n')
        || trimmed.contains('|')
        || trimmed.contains('>')
        || trimmed.contains('<')
        || trimmed.contains("&&")
        || trimmed.contains("||")
        || trimmed.contains(';')
        || trimmed.contains('`')
        || trimmed.contains("$(")
    {
        return false;
    }

    let mut tokens = trimmed.split_whitespace();
    let Some(first) = tokens.next() else {
        return false;
    };
    let bin = first.rsplit('/').next().unwrap_or(first);

    if OBVIOUS_SHELL_BINS.contains(&bin) {
        return true;
    }

    if bin == "git" {
        let rest: Vec<&str> = tokens.collect();
        let Some(&sub) = rest.first() else {
            return false;
        };
        return match sub {
            "status" | "diff" | "log" | "show" | "rev-parse" => true,
            "branch" => !rest[1..].iter().any(|a| {
                matches!(
                    *a,
                    "-d" | "-D" | "-m" | "-M" | "--delete" | "--move" | "-c" | "-C"
                )
            }),
            _ => false,
        };
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn describe_shell_includes_command_cwd_and_env() {
        let _secrets = crate::secrets::test_secrets_read();
        let lines = describe_approval_args(
            "shell",
            &json!({
                "command": "echo hi\necho bye",
                "cwd": "/repo",
                "env": { "RUST_LOG": "debug" }
            }),
        );
        assert_eq!(lines[0], "$ echo hi");
        assert_eq!(lines[1], "  echo bye");
        assert_eq!(lines[2], "cwd: /repo");
        assert_eq!(lines[3], "env RUST_LOG=debug");
    }

    #[test]
    fn describe_collapses_long_and_multiline_strings_and_preserves_placeholders() {
        let _secrets = crate::secrets::test_secrets_read();
        let long = "a".repeat(150);
        let lines = describe_approval_args(
            "write_file",
            &json!({
                "path": "src/lib.rs",
                "content": long,
                "note": "line1\nline2",
                "token_ref": "{{secret:GITHUB_TOKEN}}",
            }),
        );
        assert!(lines.iter().any(|l| l == "path: src/lib.rs"));
        assert!(lines.iter().any(|l| l == "content: (1 lines, 150 bytes)"));
        assert!(lines.iter().any(|l| l == "note: (2 lines, 11 bytes)"));
        assert!(
            lines
                .iter()
                .any(|l| l == "token_ref: {{secret:GITHUB_TOKEN}}")
        );
    }

    #[test]
    fn describe_truncates_long_non_string_json() {
        let _secrets = crate::secrets::test_secrets_read();
        let items: Vec<i32> = (0..100).collect();
        let lines = describe_approval_args("custom_tool", &json!({ "items": items }));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("items: "));
        assert!(lines[0].ends_with('…'));
    }

    #[test]
    fn obvious_read_only_tools() {
        for tool in OBVIOUS_READ_TOOLS {
            assert!(
                is_obvious_approval(tool, &json!({"path": "src/main.rs"}), Risk::ReadOnly),
                "expected {tool} ReadOnly to be obvious"
            );
            assert!(
                !is_obvious_approval(tool, &json!({"path": "src/main.rs"}), Risk::Destructive),
                "destructive must never be obvious"
            );
        }
    }

    #[test]
    fn obvious_single_path_edits_and_sensitive_path_exclusion() {
        assert!(is_obvious_approval(
            "write_file",
            &json!({"path": "src/foo.rs", "content": "x"}),
            Risk::Mutating
        ));
        assert!(is_obvious_approval(
            "edit",
            &json!({"path": "README.md"}),
            Risk::Mutating
        ));
        for sensitive in [
            "/etc/hosts",
            "/Users/sky/.ssh/config",
            "/Users/sky/.aws/credentials",
            "/Users/sky/.gnupg/gpg.conf",
            ".theuth/config.yaml",
            "ops/secrets/prod.env",
        ] {
            assert!(
                !is_obvious_approval("write_file", &json!({"path": sensitive}), Risk::Mutating),
                "sensitive path {sensitive} must not be obvious"
            );
        }
        assert!(!is_obvious_approval(
            "write_file",
            &json!({"path": "src/foo.rs"}),
            Risk::Destructive
        ));
    }

    #[test]
    fn obvious_shell_commands_and_non_obvious_exclusions() {
        for ok in [
            "ls -la",
            "pwd",
            "git status",
            "git diff HEAD~1",
            "git log -n 5",
            "git show HEAD",
            "git rev-parse --short HEAD",
            "git branch -a",
            "/usr/bin/cat README.md",
        ] {
            assert!(
                is_obvious_approval("shell", &json!({"command": ok}), Risk::ReadOnly),
                "expected `{ok}` to be obvious"
            );
        }

        for not_ok in [
            "ls | xargs rm",
            "git status && rm -rf /tmp/x",
            "git branch -D feature",
            "git branch -d feature",
            "git push origin main",
            "curl https://example.com",
            "rm -rf dist",
            "cat foo > bar",
            "echo $(whoami)",
            "ls; pwd",
            "ls\npwd",
        ] {
            assert!(
                !is_obvious_approval("shell", &json!({"command": not_ok}), Risk::Mutating),
                "expected `{not_ok}` NOT to be obvious"
            );
        }

        // Non-obvious tools
        assert!(!is_obvious_approval(
            "http_request",
            &json!({"url": "https://example.com"}),
            Risk::ReadOnly
        ));
        assert!(!is_obvious_approval(
            "python",
            &json!({"code": "print(1)"}),
            Risk::Mutating
        ));
        assert!(!is_obvious_approval(
            "github__create_issue",
            &json!({"title": "hi"}),
            Risk::Mutating
        ));
        // Secret placeholder makes any call non-obvious
        assert!(!is_obvious_approval(
            "read_file",
            &json!({"path": "{{secret:KEY}}"}),
            Risk::ReadOnly
        ));
    }

    #[test]
    fn describe_scrubs_registered_secret_values() {
        use std::borrow::Cow;
        use std::sync::Arc;

        struct ScrubHook;
        impl crate::secrets::Secrets for ScrubHook {
            fn expand(&self, _: &mut serde_json::Value) -> Result<usize, String> {
                Ok(0)
            }
            fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
                if text.contains("super-secret-value") {
                    Cow::Owned(text.replace("super-secret-value", "{{secret:API_TOKEN}}"))
                } else {
                    Cow::Borrowed(text)
                }
            }
            fn redact_value(&self, v: &mut serde_json::Value) {
                match v {
                    serde_json::Value::String(s) => {
                        if s.contains("super-secret-value") {
                            *s = s.replace("super-secret-value", "{{secret:API_TOKEN}}");
                        }
                    }
                    serde_json::Value::Array(a) => {
                        for item in a {
                            self.redact_value(item);
                        }
                    }
                    serde_json::Value::Object(map) => {
                        for val in map.values_mut() {
                            self.redact_value(val);
                        }
                    }
                    _ => {}
                }
            }
        }

        let _guard = crate::secrets::test_override(Arc::new(ScrubHook));
        let lines = describe_approval_args(
            "shell",
            &json!({
                "command": "curl -H 'Authorization: super-secret-value' https://api.example.com",
                "env": { "TOK": "super-secret-value" }
            }),
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("super-secret-value"));
        assert!(joined.contains("{{secret:API_TOKEN}}"));
    }
}
