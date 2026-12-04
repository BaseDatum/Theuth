//! Link/connect supervisor, inbound messages → agent asks, agent events →
//! outbound text / reactions / typing for WhatsApp.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtime::{Runtime, SessionId};

use crate::transport::WhatsAppTransport;
use crate::{WhatsAppConfig, WhatsAppStatus};

/// Pause between an expired QR session and a fresh reconnect.
pub const LINK_CHAIN_PAUSE: Duration = Duration::from_secs(3);
/// After this many unscanned link cycles in a row, rotate at [`LINK_SLOW_PAUSE`].
pub const MAX_FAST_LINK_ATTEMPTS: u32 = 10;
/// Slow rotation cadence once nobody is scanning.
pub const LINK_SLOW_PAUSE: Duration = Duration::from_secs(300);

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

/// One bound thread persisted in `<data_dir>/whatsapp/threads.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    /// The live session; `None` when bound to an agent that has no desk yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// The contact's resolved LID JID, when seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lid: Option<String>,
    /// The roster agent this contact addressed; `None` = theuth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `agent`'s title, the outbound prefix (`"<Title> — "`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_title: Option<String>,
    /// The task the thread's messages are appended to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// Contact → live session, persisted at `<data_dir>/whatsapp/threads.json`.
#[derive(Debug)]
pub struct Threads {
    #[allow(dead_code)]
    path: PathBuf,
    map: BTreeMap<String, Thread>,
}

impl Threads {
    /// Reads the file; missing or corrupt → empty.
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("whatsapp").join("threads.json");
        let map = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, Thread>>(&bytes).ok())
            .unwrap_or_default();
        Self { path, map }
    }

    /// Every session binding.
    #[must_use]
    pub fn all(&self) -> Vec<(String, SessionId)> {
        self.map
            .iter()
            .filter_map(|(n, t)| Some((n.clone(), t.session?)))
            .collect()
    }
}

/// Control handle the `"whatsapp"` actor uses. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    _private: (),
}

impl Handle {
    /// The current QR payload (starting the linking phase if needed), or
    /// `Err("already linked as <number>")`.
    pub async fn link(&self) -> Result<String, String> {
        todo!("implemented in channel milestone")
    }

    /// The current [`WhatsAppStatus`] snapshot.
    pub async fn status(&self) -> WhatsAppStatus {
        todo!("implemented in channel milestone")
    }

    /// Adds `number` to the live allowlist.
    pub async fn allow(&self, _number: String) -> Result<(), String> {
        todo!("implemented in channel milestone")
    }

    /// Removes `number` from the live allowlist.
    pub async fn remove_allowed(&self, _number: String) -> Result<(), String> {
        todo!("implemented in channel milestone")
    }

    /// Stops the pump, unlinks and deletes `wa.db`, publishes `Unlinked` and
    /// re-enters the linking phase. Threads are kept.
    pub async fn unlink(&self) -> Result<(), String> {
        todo!("implemented in channel milestone")
    }
}

/// Spawns the supervisor under `rt.shutdown`; returns immediately.
pub fn spawn(
    _transport: Arc<dyn WhatsAppTransport>,
    _cfg: WhatsAppConfig,
    _rt: Runtime,
) -> Handle {
    todo!("implemented in channel milestone")
}
