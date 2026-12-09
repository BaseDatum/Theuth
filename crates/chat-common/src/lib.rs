//! Helpers the chat adapters (`signal`, `slack`, `telegram`, `whatsapp`) share. Every item
//! here was a byte-identical copy in two or three of them; adapter-specific
//! variants stay in their crates.

pub mod commands;
pub mod media;
pub mod model3d;
pub mod port;
pub mod recent;

use std::path::Path;
use std::time::Duration;

pub use commands::{
    Selector, agent, communication_text, err, git_url, is_provider, jobs, mcp, mcp_entry, on_off,
    parse_broadcast, pending_id, receipt_text, short, synced, table, word,
};
pub use media::{extension_for, sniff};
pub use port::agents;
pub use recent::{RECENT_KEYS, RecentKeys};

/// Reconnect backoff: `min(2^min(attempt, 6), 60)` seconds (09 §3.1).
#[must_use]
pub fn backoff_delay(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.min(6)).min(60))
}

/// The 37 §7 line: where to enter a requested secret. Never answerable in chat.
#[must_use]
pub fn secret_notice(name: &str, note: &str) -> String {
    format!(
        "theuth asks for secret `{name}` — {note}. Enter it in the desktop app, the TUI (/secrets add {name}) or `t --secret-set {name}`; it will not be read from this chat."
    )
}

/// The 221 §9.4 line for a `secret_request` that stores into an external manager (`to` =
/// `bw/personal`). Answerable only on the app's masked card, never in chat.
#[must_use]
pub fn external_secret_notice(name: &str, note: &str, to: &str) -> String {
    format!(
        "theuth asks for secret `{name}` — {note}, to store in `{to}`. Answer it in the desktop app or the TUI (/secrets); it will not be read from this chat."
    )
}

/// The 221 §9.4 line for an unlock card (`target` = `bw/personal`). Never answerable in chat.
#[must_use]
pub fn unlock_notice(target: &str, account: &str) -> String {
    format!(
        "theuth needs `{target}` ({account}) unlocked. Unlock it in the desktop app or the TUI; the master password will not be read from this chat."
    )
}

/// Notice for a `secret_show` card: where to view or copy it (never in chat).
/// Sent to the owner only; never carries a value or its length.
#[must_use]
pub fn secret_shown_notice(title: &str, source: &str) -> String {
    if source.trim().is_empty() {
        format!(
            "theuth is showing secret `{title}`. Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        )
    } else {
        format!(
            "theuth is showing secret `{title}` ({source}). Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        )
    }
}

/// `s` cut to its first `max` chars with `…` appended when it was longer.
#[must_use]
pub fn truncate(s: &str, max: usize) -> String {
    platform::text::clip_then_ellipsis(s, max).into_owned()
}

/// Strips ` -.()` and prefixes `+` when what remains is all digits, so
/// `"+1 (409) 519-3333"` and `"14095193333"` both match `"+14095193333"`.
#[must_use]
pub fn normalize_number(s: &str) -> String {
    let stripped: String = s
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
        .collect();
    if !stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit()) {
        format!("+{stripped}")
    } else {
        stripped
    }
}

/// Normalize `s` and check it is E.164: `+` followed by 8–15 digits.
pub fn e164(s: &str) -> Result<String, String> {
    let n = normalize_number(s);
    let digits = n.strip_prefix('+').unwrap_or("");
    if !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (8..=15).contains(&digits.len())
    {
        Ok(n)
    } else {
        Err(format!("not an E.164 number (+ and 8–15 digits): {s}"))
    }
}

/// YAML value for a string key: double-quoted (`+1…` would otherwise parse as an int).
#[must_use]
pub fn yaml_str(s: &str) -> String {
    serde_json::to_string(s).expect("a str serialises to JSON")
}

/// Validate `owner` as E.164 and persist `<section>.owner` into `config_path`,
/// returning the normalized E.164 string.
pub fn persist_owner(config_path: &Path, section: &str, owner: &str) -> Result<String, String> {
    let normalized = e164(owner)?;
    runtime::write_config_value(config_path, section, "owner", &yaml_str(&normalized))
        .map_err(|e| format!("write {}: {e}", config_path.display()))?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_caps_at_sixty() {
        assert_eq!(backoff_delay(0), Duration::from_secs(1));
        assert_eq!(backoff_delay(3), Duration::from_secs(8));
        assert_eq!(backoff_delay(6), Duration::from_secs(60));
        assert_eq!(backoff_delay(40), Duration::from_secs(60));
    }

    #[test]
    fn secret_shown_notice_mentions_only_title_source_and_app() {
        let msg = secret_shown_notice("prod-db.admin.password", "Vault · v3");
        assert_eq!(
            msg,
            "theuth is showing secret `prod-db.admin.password` (Vault · v3). Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        );
        assert!(!msg.contains('•'));
        assert!(!msg.contains("length"));
        assert!(!msg.contains("chars"));

        let no_source = secret_shown_notice("prod-db.admin.password", "  ");
        assert_eq!(
            no_source,
            "theuth is showing secret `prod-db.admin.password`. Open the desktop or mobile app to view or copy it — secret values are never sent to this chat."
        );
    }
}
