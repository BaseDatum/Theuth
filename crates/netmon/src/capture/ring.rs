//! Bounded rotating capture ring buffer → saved pcapng artifact (design 251 C7, Part C D2-8,
//! lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::path::{Path, PathBuf};

use formats_netcap::live::LivePacket;

use super::SavedCaptureRecord;

/// Rotating ring buffer storing captured frames in `<capture_dir>/ring-NNNN.pcapng` files,
/// keeping at most `max_files` files of up to `max_file_bytes` each.
pub struct CaptureRing {
    _dir: PathBuf,
    _max_files: u32,
    _max_file_bytes: u64,
}

impl CaptureRing {
    /// Create a ring buffer under `capture_dir` (created if needed).
    pub fn new(
        capture_dir: PathBuf,
        iface_name: String,
        linktype: u32,
        snaplen: u32,
        max_files: u32,
        max_file_bytes: u64,
    ) -> anyhow::Result<Self> {
        let _ = (capture_dir, iface_name, linktype, snaplen, max_files, max_file_bytes);
        todo!("lane L2-capture-tools")
    }

    /// Append one captured packet, rotating and pruning oldest ring files when needed.
    pub fn push(&mut self, _pkt: &LivePacket) -> anyhow::Result<()> {
        todo!("lane L2-capture-tools")
    }

    /// Total wire bytes written across all packets pushed so far.
    pub fn total_bytes(&self) -> u64 {
        todo!("lane L2-capture-tools")
    }

    /// Total packets pushed so far.
    pub fn total_packets(&self) -> u64 {
        todo!("lane L2-capture-tools")
    }

    /// Coalesce surviving ring files into one pcapng file at `dest_path`, then remove the temporary ring directory.
    /// Returns `(packets_saved, file_bytes)`.
    pub fn finalize_to_pcapng(self, _dest_path: &Path) -> anyhow::Result<(u64, u64)> {
        todo!("lane L2-capture-tools")
    }

    /// Delete the temporary ring directory without saving.
    pub fn discard(self) {
        todo!("lane L2-capture-tools")
    }
}

/// Record one saved capture artifact in `<data_dir>/netmon/captures/index.json` (atomic write).
pub fn record_saved_capture(_data_dir: &Path, _rec: SavedCaptureRecord) -> anyhow::Result<()> {
    todo!("lane L2-capture-tools")
}

/// Look up a saved capture artifact path by `artifact_id` in `<data_dir>/netmon/captures/index.json`.
pub fn lookup_saved_capture(_data_dir: &Path, _artifact_id: &str) -> Option<SavedCaptureRecord> {
    todo!("lane L2-capture-tools")
}
