//! [`CaptureManager`]: coordinates active live captures across existing-access pcap and the
//! `theuth-netcapd` helper (design 251 Part C FC2, lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::path::PathBuf;

use formats_netcap::analysis::Flow;
use formats_netcap::live::LiveBucket;
use netcap_proto::Iface;

use crate::types::HelperState;

use super::{CaptureRunningInfo, CaptureStartInfo, CaptureStartReq, CaptureStopInfo};

/// Manages concurrent live captures (at most `netcap_proto::MAX_CAPTURES`), helper probing,
/// and artifact lookup for `net_capture` and `net_flows`.
pub struct CaptureManager {
    data_dir: PathBuf,
}

impl CaptureManager {
    /// Construct a manager rooted at the engine `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Engine data dir.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Probe the privileged helper's state for `net_status` and `net_capture`.
    pub fn probe_helper(&self) -> HelperState {
        super::client::probe_helper(&self.data_dir)
    }

    /// Check whether existing-access packet capture is available without the helper.
    pub fn existing_access_available(&self) -> Option<&'static str> {
        super::existing::probe_existing_access()
    }

    /// List capturable interfaces (existing-access first, else helper).
    pub fn list_ifaces(&self) -> Result<(String, Vec<Iface>), String> {
        todo!("lane L2-capture-tools")
    }

    /// Start a live capture: prefers helper when running and `req.want_pid` is true (per-packet PIDs),
    /// otherwise tries existing-access first, then helper, else returns an actionable error.
    pub fn start(&self, _req: CaptureStartReq) -> Result<CaptureStartInfo, String> {
        todo!("lane L2-capture-tools")
    }

    /// Stop a running capture (or the only running one if `capture_id` is `None`), saving its ring
    /// to a pcapng artifact and cleaning up temporary ring files.
    pub fn stop(&self, _capture_id: Option<u32>) -> Result<CaptureStopInfo, String> {
        todo!("lane L2-capture-tools")
    }

    /// Currently running captures.
    pub fn status(&self) -> Vec<CaptureRunningInfo> {
        todo!("lane L2-capture-tools")
    }

    /// Snapshot flows and 1-second buckets from a running capture (`None` = the only/newest running capture).
    pub fn live_flows(
        &self,
        _capture_id: Option<u32>,
    ) -> Result<(String, Vec<Flow>, Vec<LiveBucket>), String> {
        todo!("lane L2-capture-tools")
    }

    /// Resolve a `net_flows` `source` argument (`artifact_id` or filesystem path) to an existing file path.
    pub fn resolve_artifact(&self, _id_or_path: &str) -> Option<PathBuf> {
        todo!("lane L2-capture-tools")
    }

    /// Write `<data_dir>/netmon/helper.json` (`{"desired": "enabled"|"disabled", "requested_at": <ms>}`).
    pub fn write_helper_wish(&self, _desired: &str) -> anyhow::Result<PathBuf> {
        todo!("lane L2-capture-tools")
    }
}
