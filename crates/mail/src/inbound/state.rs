//! What survives a restart, per account: the backend's change state (so the next run asks
//! "what is new since then" instead of replaying) and recently handled message ids (dedupe across
//! push, poll and re-baselines). One private JSON file, `<data_dir>/mail/inbound.json`, rewritten
//! atomically. Old state files that still contain legacy pending Attention `items` are tolerated
//! on load and stripped on the next save.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{AccountConfig, AccountKind};

/// Recently handled message ids kept per account.
pub const SEEN_CAP: usize = 2000;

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

#[derive(Default, Serialize)]
struct File {
    accounts: BTreeMap<String, AccountState>,
}

/// Deserialization shape that tolerates and detects legacy `items` from pre-removal state files.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RawAccountState {
    identity: String,
    state: Option<String>,
    seen: VecDeque<String>,
    items: Option<serde_json::Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawFile {
    accounts: BTreeMap<String, RawAccountState>,
}

/// The whole file in memory.
#[derive(Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
    accounts: BTreeMap<String, AccountState>,
    had_legacy_items: bool,
}

impl Store {
    /// Read `path` (`None` = memory only). A missing file is empty; an unreadable one is kept
    /// aside as `<name>.bad` and the store starts empty (watchers re-baseline, nothing replays).
    /// Old files that still contain `items` load cleanly and drop them.
    #[must_use]
    pub fn load(path: Option<PathBuf>) -> Self {
        let (accounts, had_legacy_items) = path.as_deref().map(read).unwrap_or_default();
        Self {
            path,
            accounts,
            had_legacy_items,
        }
    }

    /// Whether the loaded state file contained legacy pending Attention `items` that were dropped.
    #[must_use]
    pub fn had_legacy_items(&self) -> bool {
        self.had_legacy_items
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
    /// it belongs to another server/login (then the old state and dedupe set are dropped).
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
}

fn read(path: &Path) -> (BTreeMap<String, AccountState>, bool) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (BTreeMap::new(), false),
        Err(e) => {
            tracing::warn!(target: "mail", path = %path.display(), "inbound state unreadable: {e}");
            return (BTreeMap::new(), false);
        }
    };
    match serde_json::from_slice::<RawFile>(&bytes) {
        Ok(f) => {
            let mut had_legacy = false;
            let accounts = f
                .accounts
                .into_iter()
                .map(|(k, v)| {
                    if v.items.is_some() {
                        had_legacy = true;
                    }
                    (
                        k,
                        AccountState {
                            identity: v.identity,
                            state: v.state,
                            seen: v.seen,
                        },
                    )
                })
                .collect();
            (accounts, had_legacy)
        }
        Err(e) => {
            tracing::warn!(target: "mail", path = %path.display(), "inbound state corrupt, starting over: {e}");
            let _ = std::fs::rename(path, path.with_extension("json.bad"));
            (BTreeMap::new(), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_survives_a_restart_and_resets_on_a_new_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        let mut s = Store::load(Some(path.clone()));
        assert!(!s.had_legacy_items());
        assert_eq!(s.resume_state("me", "jmap|https://a|me"), None);
        let a = s.account("me");
        a.state = Some("st-7".into());
        assert!(a.first_sight("m1"));
        s.save().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "inbound.json is owner-only");
        }

        let mut s = Store::load(Some(path.clone()));
        assert!(!s.had_legacy_items());
        assert_eq!(
            s.resume_state("me", "jmap|https://a|me").as_deref(),
            Some("st-7")
        );
        assert!(!s.account("me").first_sight("m1"), "dedupe set persisted");

        // Same name, other server: baseline again and drop the dedupe set.
        assert_eq!(s.resume_state("me", "jmap|https://b|me"), None);
        assert!(s.account("me").first_sight("m1"));

        assert!(s.retain_accounts(&[]));
    }

    #[test]
    fn old_inbound_json_with_pending_items_loads_and_strips_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail/inbound.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let legacy = serde_json::json!({
            "accounts": {
                "me": {
                    "identity": "jmap|https://a|me",
                    "state": "st-9",
                    "seen": ["m1", "m2"],
                    "items": [
                        {
                            "key": "mail:me:m1",
                            "account": "me",
                            "messages": [{
                                "id": "m1",
                                "mailbox": "inbox",
                                "from": "A <a@x.y>",
                                "subject": "s",
                                "preview": "p",
                                "received_ms": 1,
                                "arrived_ms": 2
                            }],
                            "count": 1,
                            "start_ms": 2,
                            "at_ms": 2
                        },
                        {
                            "key": "mail-burst:me:5",
                            "account": "me",
                            "messages": [],
                            "count": 12,
                            "start_ms": 5,
                            "at_ms": 10
                        }
                    ]
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        let mut s = Store::load(Some(path.clone()));
        assert!(s.had_legacy_items());
        assert_eq!(
            s.resume_state("me", "jmap|https://a|me").as_deref(),
            Some("st-9")
        );
        assert!(!s.account("me").first_sight("m1"), "dedupe set preserved");
        assert!(!s.account("me").first_sight("m2"), "dedupe set preserved");

        // Saving strips the legacy items field.
        s.save().unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(saved["accounts"]["me"].get("items").is_none());
        let s2 = Store::load(Some(path));
        assert!(!s2.had_legacy_items());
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
}
