//! Port of `crates/desktop/ui/src/lib/outbox.ts`.
//!
//! Writes made while the RPC connection is lost (`ConnState::Reconnecting` /
//! `ConnState::Closed` after having connected) wait here in memory and release
//! in FIFO order once `s.conn == ConnState::Open`.

use crate::rpc::ConnState;

/// Timeout for a send's ack while the connection is open (15 s, `Composer.tsx` `SEND_TIMEOUT_MS`).
pub const SEND_TIMEOUT_SECS: f64 = 15.0;

/// One composer write waiting for the connection to return.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldWrite {
    pub id: String,
    /// Draft key (`""` for NewChat, session id for Session).
    pub draft_key: String,
    /// Preview text shown in the "Waiting for the connection" status row.
    pub preview: String,
    /// Target session id (`None` = NewChat).
    pub session: Option<String>,
    /// Full message body to send once reconnected.
    pub body: String,
    /// Attached file paths to send once reconnected.
    pub files: Vec<String>,
    /// Client input id reused for deduplication (`70 SEND-NEVER-LOSES`).
    pub client_id: String,
    /// Whether this send was an interject (`Cmd/Ctrl+Enter`).
    pub interject: bool,
    /// Whether this send was queued as a steer while a turn was running.
    pub was_running: bool,
}

/// In-memory outbox holding offline composer sends until the socket reopens.
#[derive(Clone, Debug, Default)]
pub struct Outbox {
    /// Whether the connection has ever reached `ConnState::Open` in this run
    /// (cold-start sends fail immediately rather than holding, matching `connectionLost`).
    pub ever_opened: bool,
    pub held: Vec<HeldWrite>,
}

impl Outbox {
    /// Observe the current connection state; returns `true` if held writes are now ready to drain.
    pub fn sync_conn(&mut self, conn: ConnState) -> bool {
        if matches!(conn, ConnState::Open) {
            self.ever_opened = true;
            return !self.held.is_empty();
        }
        false
    }

    /// True when the connection was previously open and is currently down (`connectionLost`).
    pub fn connection_lost(&self, conn: ConnState) -> bool {
        self.ever_opened && !matches!(conn, ConnState::Open)
    }

    /// Enqueue a write to wait until `ConnState::Open`.
    pub fn push(&mut self, write: HeldWrite) {
        self.held.push(write);
    }

    /// All held writes belonging to `draft_key`.
    pub fn held_of<'a>(&'a self, draft_key: &'a str) -> Vec<&'a HeldWrite> {
        self.held
            .iter()
            .filter(|h| h.draft_key == draft_key)
            .collect()
    }

    /// Discard every held write matching `draft_key` ("Discard" button on the status strip).
    pub fn discard_for(&mut self, draft_key: &str) -> Vec<HeldWrite> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.held.len());
        for item in self.held.drain(..) {
            if item.draft_key == draft_key {
                removed.push(item);
            } else {
                kept.push(item);
            }
        }
        self.held = kept;
        removed
    }

    /// Drain all held writes in FIFO order once the connection is open again.
    pub fn drain_ready(&mut self) -> Vec<HeldWrite> {
        std::mem::take(&mut self.held)
    }
}
