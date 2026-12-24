//! Live streaming accumulator over `formats-netcap` (design 251 Part C FC1, lane `L1-formats-live`).
//!
//! Frozen contract: lane `L1-formats-live` owns this file and replaces every `todo!()` body while
//! keeping all public items and signatures unchanged.

use std::path::Path;

use formats::FmtError;

use crate::analysis::{Flow, NCAT};
use crate::decode::Decoded;

/// Default maximum active flows tracked in memory for a live capture.
pub const MAX_LIVE_FLOWS: usize = 50_000;
/// Default rolling 1-second buckets retained in memory (10 minutes).
pub const MAX_LIVE_BUCKETS: usize = 600;
/// Default idle timeout before a flow is evicted from live tracking (5 minutes).
pub const DEFAULT_IDLE_FLOW_SECS: u64 = 300;

/// Bounds for [`LiveAnalysis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveConfig {
    /// Maximum concurrent active flows before oldest-idle eviction.
    pub max_flows: usize,
    /// Maximum 1-second throughput buckets retained.
    pub max_buckets: usize,
    /// Seconds of inactivity before a flow is eligible for eviction.
    pub idle_flow_secs: u64,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            max_flows: MAX_LIVE_FLOWS,
            max_buckets: MAX_LIVE_BUCKETS,
            idle_flow_secs: DEFAULT_IDLE_FLOW_SECS,
        }
    }
}

/// One 1-second rolling traffic bucket in [`LiveAnalysis`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBucket {
    /// Unix timestamp in whole seconds.
    pub sec: i64,
    /// Bytes per traffic category (`crate::analysis::CATS`).
    pub bytes: [u64; NCAT],
    /// Total packets in this second.
    pub packets: u64,
}

/// One live packet delivered by the capture backend or helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePacket {
    /// Capture timestamp, unix nanoseconds.
    pub ts_ns: u64,
    /// Interface index in the capture session.
    pub iface: u32,
    /// Link-layer type (`DataLink` u32, e.g. `1` Ethernet, `258` PKTAP).
    pub linktype: u32,
    /// Original on-wire length in bytes.
    pub orig_len: u32,
    /// Optional owning process id (when attributed outside PKTAP, e.g. socket join).
    pub pid: Option<u32>,
    /// Optional owning process command name.
    pub comm: Option<String>,
    /// Captured packet bytes.
    pub data: Vec<u8>,
}

/// Summary counters for [`LiveAnalysis`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveTotals {
    /// Total packets ingested.
    pub packets: u64,
    /// Total on-wire bytes ingested.
    pub bytes: u64,
    /// Currently tracked active flows.
    pub active_flows: usize,
    /// Flows evicted due to idle timeout or `max_flows` cap.
    pub evicted_flows: u64,
    /// Total TCP retransmissions observed.
    pub retransmissions: u64,
}

/// Windowed streaming flow and throughput accumulator for live packet captures.
#[derive(Debug)]
pub struct LiveAnalysis {
    cfg: LiveConfig,
    // Lane L1 may add private fields here as needed.
    _inner: crate::analysis::Analysis,
}

impl LiveAnalysis {
    /// Create a new live accumulator with `cfg`.
    pub fn new(cfg: LiveConfig) -> Self {
        let _ = cfg;
        todo!("lane L1-formats-live")
    }

    /// Current configuration.
    pub fn config(&self) -> LiveConfig {
        self.cfg
    }

    /// Decode and accumulate one live packet, updating active flows, process attribution,
    /// and rolling 1-second buckets. Returns the decoded packet.
    pub fn ingest(&mut self, _pkt: &LivePacket) -> Decoded {
        todo!("lane L1-formats-live")
    }

    /// Evict flows idle longer than `idle_flow_secs` relative to `now_ns` and trim buckets
    /// beyond `max_buckets`. Returns the number of evicted flows.
    pub fn evict(&mut self, _now_ns: u64) -> usize {
        todo!("lane L1-formats-live")
    }

    /// Snapshot of currently tracked flows (sorted by total bytes descending).
    pub fn flows(&self) -> Vec<Flow> {
        todo!("lane L1-formats-live")
    }

    /// Snapshot of currently retained 1-second buckets, oldest first.
    pub fn buckets(&self) -> Vec<LiveBucket> {
        todo!("lane L1-formats-live")
    }

    /// Aggregate counters.
    pub fn totals(&self) -> LiveTotals {
        todo!("lane L1-formats-live")
    }

    /// Access the underlying `Analysis` snapshot for compatibility with `formats-netcap` queries.
    pub fn analysis(&self) -> &crate::analysis::Analysis {
        &self._inner
    }

    /// Write `packets` on `ifaces` (`(name, linktype, snaplen)`) to a pcapng file at `path`
    /// using [`crate::capture::CapWriter`]. Returns the number of packets written.
    pub fn write_pcapng(
        _path: &Path,
        _ifaces: &[(String, u32, u32)],
        _packets: &[LivePacket],
    ) -> Result<u64, FmtError> {
        todo!("lane L1-formats-live")
    }
}
