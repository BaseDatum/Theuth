//! Inbound mail (CONTRACT.md §9): one watcher per account with `watch.enabled`, woken by the
//! server's push channel (JMAP EventSource, IMAP IDLE) or a fallback poll, reading
//! [`crate::MailBackend::changes`] from the state persisted in `<data_dir>/mail/inbound.json`
//! (restarts never re-alert, the first run never emits the backlog). Each new message in a
//! watched mailbox publishes [`crate::wire::MailNew`], fires matching `on: event` routines
//! (`event: mail`, `type: mail.new`) and raises an Attention item `mail:<account>:<id>`; more than
//! [`inbox::BURST_MAX`] in a minute collapse into one `mail:<account>:burst:<ms>` item.
//!
//! Subject, sender and preview are untrusted text: they are cleaned ([`preview::clean`]) for
//! the inbox and never reach a model except through the fenced `mail_read` tool.

mod idle;
pub mod inbox;
pub mod preview;
mod push;
pub mod routines;
pub mod rpc;
pub mod state;
mod watcher;

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::AccountConfig;

pub use watcher::{Inbound, Sink, start};

/// Fallback poll interval when `watch.interval_secs` is not set.
pub const DEFAULT_INTERVAL_SECS: u64 = 300;
/// Bounds of `watch.interval_secs`.
pub const MIN_INTERVAL_SECS: u64 = 60;
/// Upper bound of `watch.interval_secs` (a day).
pub const MAX_INTERVAL_SECS: u64 = 86_400;

/// `mail.accounts[].watch`: what the inbound watcher does for one account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WatchConfig {
    /// Watch the account for new mail. Default `true`.
    pub enabled: bool,
    /// Mailboxes to watch: id, path, name or role, case-insensitive. Default `["INBOX"]`; an
    /// empty list means the same. IMAP accounts only report new mail in `INBOX`.
    pub mailboxes: Vec<String>,
    /// Seconds between fallback polls (push wakes the watcher sooner when the server has it).
    /// Clamped to 60..=86400; default 300.
    pub interval_secs: u64,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mailboxes: vec!["INBOX".to_owned()],
            interval_secs: DEFAULT_INTERVAL_SECS,
        }
    }
}

impl WatchConfig {
    /// The account's watch settings with defaults filled in and bounds applied.
    #[must_use]
    pub fn of(account: &AccountConfig) -> Self {
        let mut w = account.watch.clone().unwrap_or_default();
        w.mailboxes.retain(|m| !m.trim().is_empty());
        if w.mailboxes.is_empty() {
            w.mailboxes.push("INBOX".to_owned());
        }
        w.interval_secs = w.interval_secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS);
        w
    }
}

/// The engine's inbound service, once [`start`] ran (the RPCs read it).
static INBOUND: std::sync::OnceLock<Arc<Inbound>> = std::sync::OnceLock::new();

/// The running inbound service, if the mail plugin started it.
#[must_use]
pub fn handle() -> Option<Arc<Inbound>> {
    INBOUND.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_defaults_and_clamps() {
        let yaml = "name: a\naddress: a@b.c\npassword: \"{{secret:x}}\"\n";
        let mut a: AccountConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(WatchConfig::of(&a), WatchConfig::default());
        a.watch = Some(WatchConfig {
            enabled: false,
            mailboxes: vec![" ".into()],
            interval_secs: 5,
        });
        let w = WatchConfig::of(&a);
        assert!(!w.enabled);
        assert_eq!(w.mailboxes, ["INBOX"]);
        assert_eq!(w.interval_secs, MIN_INTERVAL_SECS);
        let partial: AccountConfig =
            serde_yaml::from_str(&format!("{yaml}watch: {{ enabled: false }}\n")).unwrap();
        let w = WatchConfig::of(&partial);
        assert!(!w.enabled);
        assert_eq!(w.interval_secs, DEFAULT_INTERVAL_SECS);
        // Absent stays absent on the way back out (config.yaml and the RPC).
        assert!(
            !serde_json::to_string(&a.to_rpc())
                .unwrap()
                .contains("watch\":null")
        );
    }
}
