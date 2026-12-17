//! What survives a restart, per account: the backend's change state (so the next run asks
//! "what is new since then" instead of re-alerting), recently handled message ids (dedupe across
//! push, poll and re-baselines) and the pending Attention items. One private JSON file,
//! `<data_dir>/mail/inbound.json`, rewritten atomically.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{AccountConfig, AccountKind};

/// Recently handled message ids kept per account.
pub const SEEN_CAP: usize = 2000;

/// One new message as the inbox shows it. Every text field is cleaned untrusted text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brief {
    /// Backend message id (for `mail_read`).
    pub id: String,
    /// Mailbox label (`inbox`, or the path).
    pub mailbox: String,
    /// Sender, `Name <addr>`.
    pub from: String,
    /// Subject.
    pub subject: String,
    /// A short preview of the body.
    pub preview: String,
    /// Server receive time, ms since epoch.
    pub received_ms: u64,
    /// When the watcher saw it, ms since epoch (burst windows count these).
    pub arrived_ms: u64,
}

/// One Attention item: a single message (`mail:<account>:<id>`) or a collapsed burst
/// (`mail-burst:<account>:<start ms>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// The Attention item id.
    pub key: String,
    /// The account's `name`.
    pub account: String,
    /// The message (single) or the first [`crate::inbound::inbox::BURST_KEEP`] of a burst.
    pub messages: Vec<Brief>,
    /// Messages it stands for (> `messages.len()` for a long burst).
    pub count: u32,
    /// Arrival of the first message, ms.
    pub start_ms: u64,
    /// Arrival of the latest message, ms (the item's `at_ms`).
    pub at_ms: u64,
}

impl Pending {
    /// Whether this is a collapsed burst.
    #[must_use]
    pub fn is_burst(&self) -> bool {
        self.key.starts_with("mail-burst:")
    }
}

/// Persisted per-account state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountState {
    /// Which server and login `state` belongs to ([`identity`]); a change re-baselines.
    pub identity: String,
    /// The backend's change state after the last processed batch.
    pub state: Option<String>,
    /// Recently handled message ids, oldest first.
    pub seen: VecDeque<String>,
    /// Pending Attention items, oldest first.
    pub items: Vec<Pending>,
}

impl AccountState {
    /// Record `id` as handled; `false` when it already was (a duplicate).
    pub fn first_sight(&mut self, id: &str) -> bool {
        if self.seen.iter().any(|s| s == id) {
            return false;
        }
        if self.seen.len() >= SEEN_CAP {
            self.seen.pop_front();
        }
        self.seen.push_back(id.to_owned());
        true
    }
}

/// The server and login an account's state is valid for.
#[must_use]
pub fn identity(a: &AccountConfig) -> String {
    let server = match a.kind {
        AccountKind::Jmap => a.jmap_session_base(),
        AccountKind::Imap => a
            .imap
            .as_ref()
            .map(|i| format!("{}:{}", i.host, i.port))
            .unwrap_or_default(),
    };
    format!("{}|{server}|{}", a.kind.as_str(), a.login())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    accounts: BTreeMap<String, AccountState>,
}

/// The whole file in memory.
#[derive(Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
    accounts: BTreeMap<String, AccountState>,
}

impl Store {
    /// Read `path` (`None` = memory only). A missing file is empty; an unreadable one is kept
    /// aside as `<name>.bad` and the store starts empty (watchers re-baseline, nothing re-alerts).
    #[must_use]
    pub fn load(path: Option<PathBuf>) -> Self {
        let accounts = path.as_deref().map(read).unwrap_or_default();
        Self { path, accounts }
    }

    /// Write the file (owner-only, atomic).
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = File {
            accounts: self.accounts.clone(),
        };
        let bytes = serde_json::to_vec(&file).map_err(io::Error::other)?;
        platform::files::write_private(path, &bytes)
    }

    /// The state of account `name` (created empty).
    pub fn account(&mut self, name: &str) -> &mut AccountState {
        self.accounts.entry(name.to_owned()).or_default()
    }

    /// The change state to resume from for `name`, or `None` (baseline) when there is none or
    /// it belongs to another server/login (then the old state and dedupe set are dropped;
    /// pending items stay).
    pub fn resume_state(&mut self, name: &str, identity: &str) -> Option<String> {
        let a = self.account(name);
        if a.identity != identity {
            a.identity = identity.to_owned();
            a.state = None;
            a.seen.clear();
        }
        a.state.clone()
    }

    /// Forget accounts not in `keep` (deleted from config).
    pub fn retain_accounts(&mut self, keep: &[String]) -> bool {
        let before = self.accounts.len();
        self.accounts.retain(|k, _| keep.contains(k));
        before != self.accounts.len()
    }

    /// Every pending item, all accounts.
    pub fn items(&self) -> impl Iterator<Item = &Pending> {
        self.accounts.values().flat_map(|a| a.items.iter())
    }

    /// The pending item `key`.
    #[must_use]
    pub fn item(&self, key: &str) -> Option<&Pending> {
        self.items().find(|p| p.key == key)
    }

    /// Remove and return the pending item `key`.
    pub fn take_item(&mut self, key: &str) -> Option<Pending> {
        for a in self.accounts.values_mut() {
            if let Some(i) = a.items.iter().position(|p| p.key == key) {
                return Some(a.items.remove(i));
            }
        }
        None
    }
}

fn read(path: &Path) -> BTreeMap<String, AccountState> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(e) => {
            tracing::warn!(target: "mail", path = %path.display(), "inbound state unreadable: {e}");
            return BTreeMap::new();
        }
    };
    match serde_json::from_slice::<File>(&bytes) {
        Ok(f) => f.accounts,
        Err(e) => {
            tracing::warn!(target: "mail", path = %path.display(), "inbound state corrupt, starting over: {e}");
            let _ = std::fs::rename(path, path.with_extension("json.bad"));
            BTreeMap::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief(id: &str) -> Brief {
        Brief {
            id: id.into(),
            mailbox: "inbox".into(),
            from: "A <a@x.y>".into(),
            subject: "s".into(),
            preview: "p".into(),
            received_ms: 1,
            arrived_ms: 2,
        }
    }

    #[test]
    fn state_survives_a_restart_and_resets_on_a_new_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        let mut s = Store::load(Some(path.clone()));
        assert_eq!(s.resume_state("me", "jmap|https://a|me"), None);
        let a = s.account("me");
        a.state = Some("st-7".into());
        assert!(a.first_sight("m1"));
        a.items.push(Pending {
            key: "mail:me:m1".into(),
            account: "me".into(),
            messages: vec![brief("m1")],
            count: 1,
            start_ms: 2,
            at_ms: 2,
        });
        s.save().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "inbound.json is owner-only");
        }

        let mut s = Store::load(Some(path.clone()));
        assert_eq!(
            s.resume_state("me", "jmap|https://a|me").as_deref(),
            Some("st-7")
        );
        assert!(!s.account("me").first_sight("m1"), "dedupe set persisted");
        assert!(s.item("mail:me:m1").is_some());

        // Same name, other server: baseline again, drop the dedupe set, keep the items.
        assert_eq!(s.resume_state("me", "jmap|https://b|me"), None);
        assert!(s.account("me").first_sight("m1"));
        assert!(s.item("mail:me:m1").is_some());
        assert_eq!(s.take_item("mail:me:m1").unwrap().count, 1);
        assert!(s.item("mail:me:m1").is_none());

        assert!(s.retain_accounts(&[]));
        assert_eq!(s.items().count(), 0);
    }

    #[test]
    fn corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbound.json");
        std::fs::write(&path, b"{not json").unwrap();
        let mut s = Store::load(Some(path.clone()));
        assert_eq!(s.resume_state("me", "x"), None);
        assert!(dir.path().join("inbound.json.bad").exists());
    }

    #[test]
    fn dedupe_set_is_bounded() {
        let mut a = AccountState::default();
        for i in 0..SEEN_CAP + 5 {
            assert!(a.first_sight(&i.to_string()));
        }
        assert_eq!(a.seen.len(), SEEN_CAP);
        assert!(a.first_sight("0"), "the oldest ids fall off");
        assert!(!a.first_sight(&(SEEN_CAP + 4).to_string()));
    }

    #[test]
    fn burst_keys() {
        let mut p = Pending {
            key: "mail-burst:me:5".into(),
            account: "me".into(),
            messages: vec![],
            count: 0,
            start_ms: 0,
            at_ms: 0,
        };
        assert!(p.is_burst());
        p.key = "mail:me:burst:1:2".into();
        assert!(!p.is_burst());
    }
}
