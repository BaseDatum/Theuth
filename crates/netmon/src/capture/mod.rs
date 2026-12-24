//! Live capture (phase 2, design 251 Part C FC2): the existing-access dynamic `libpcap`/`wpcap.dll` backend
//! (first path), the `theuth-netcapd` client over `netcap-proto`, the bounded ring buffer → pcapng artifact
//! writer, and [`CaptureManager`].
//!
//! Shared contract file: owned by the frozen contract; lane `L2-capture-tools` owns the submodules
//! (`pcap_dl`, `existing`, `client`, `ring`, `manager`, `tests`) and `tools/{capture,flows}.rs`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::types::PidAttribution;

pub mod client;
pub mod existing;
pub mod manager;
pub mod pcap_dl;
pub mod ring;

#[cfg(test)]
mod tests;

pub use manager::CaptureManager;

/// Default capture snaplen in bytes (full frame for DNS/TLS SNI/HTTP decoding).
pub const DEFAULT_SNAPLEN: u32 = 262_144;
/// Default number of rotating ring files kept while a capture runs.
pub const DEFAULT_RING_FILES: u32 = 4;
/// Default byte cap per ring file (16 MiB).
pub const DEFAULT_RING_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Default macOS launchd helper unix socket path.
pub const MACOS_SOCKET_PATH: &str = "/var/run/theuth-netcapd.sock";
/// Default Windows helper named pipe path.
pub const WINDOWS_PIPE_PATH: &str = r"\\.\pipe\theuth-netcapd";
/// Default Linux installed helper binary path (`setcap cap_net_raw,cap_net_admin+ep`).
pub const LINUX_HELPER_PATH: &str = "/usr/local/libexec/theuth/theuth-netcapd";
/// Wish file written under `<data_dir>/netmon/` by `net_capture action=install_helper|uninstall_helper`
/// (same pattern as `<data_dir>/companion.json`).
pub const HELPER_WISH_FILE: &str = "helper.json";
/// Saved capture index file under `<data_dir>/netmon/captures/`.
pub const CAPTURE_INDEX_FILE: &str = "index.json";

/// Normalized request to start one live packet capture.
#[derive(Debug, Clone)]
pub struct CaptureStartReq {
    /// Interface name (`None` or `"auto"` picks the default non-loopback up interface).
    pub iface: Option<String>,
    /// Optional BPF filter expression.
    pub bpf: Option<String>,
    /// Optional automatic stop duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Optional automatic stop byte cap.
    pub max_bytes: Option<u64>,
    /// Number of ring files to keep (`>= 1`).
    pub ring_files: u32,
    /// Maximum bytes per ring file.
    pub ring_file_bytes: u64,
    /// Capture snaplen in bytes.
    pub snaplen: u32,
    /// Prefer per-packet process attribution (macOS PKTAP via helper) when available.
    pub want_pid: bool,
    /// Optional human-readable capture name for the saved pcapng artifact.
    pub name: Option<String>,
    /// Calling session id string (used under `<artifacts_root>/netmon/<session_id>/`).
    pub session_id: String,
    /// Root artifacts directory (`cx.resources.dir("artifacts")`).
    pub artifacts_root: PathBuf,
}

/// Information returned when a capture starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CaptureStartInfo {
    /// Assigned capture id.
    pub capture_id: u32,
    /// Backend name (`bpf`, `libpcap`, `npcap`, `pktap`, `af_packet`, `pktmon`).
    pub backend: String,
    /// Resolved interface name.
    pub iface: String,
    /// How packets are attributed to processes.
    pub pid_attribution: PidAttribution,
    /// Effective snaplen.
    pub snaplen: u32,
    /// Start timestamp, unix ms.
    pub started_at: i64,
}

/// Information returned when a capture stops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CaptureStopInfo {
    /// Stopped capture id.
    pub capture_id: u32,
    /// Backend that ran the capture.
    pub backend: String,
    /// Interface that was captured.
    pub iface: String,
    /// Packets delivered.
    pub packets: u64,
    /// Wire bytes delivered.
    pub bytes: u64,
    /// Kernel + helper drops.
    pub drops: u64,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
    /// Saved pcapng artifact id (`netcap-<id>-<ts_ms>`), when frames were saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    /// Absolute path to the saved pcapng file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    /// Size of the saved pcapng file in bytes.
    pub artifact_bytes: u64,
}

/// Status snapshot of one currently running capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CaptureRunningInfo {
    /// Capture id.
    pub capture_id: u32,
    /// Optional user-provided name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Backend name.
    pub backend: String,
    /// Interface name.
    pub iface: String,
    /// Process attribution mode.
    pub pid_attribution: PidAttribution,
    /// Packets delivered so far.
    pub packets: u64,
    /// Wire bytes delivered so far.
    pub bytes: u64,
    /// Packets dropped so far.
    pub drops: u64,
    /// Start timestamp, unix ms.
    pub started_at: i64,
}

/// Persisted entry in `<data_dir>/netmon/captures/index.json` so `net_flows source=<artifact_id>`
/// resolves saved captures across restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SavedCaptureRecord {
    /// Artifact id (`netcap-<id>-<ts_ms>`).
    pub artifact_id: String,
    /// Human-readable name.
    pub name: String,
    /// Absolute path to the pcapng file.
    pub path: String,
    /// Captured interface.
    pub iface: String,
    /// Capture backend.
    pub backend: String,
    /// Packet count in the saved pcapng.
    pub packets: u64,
    /// Wire bytes counted.
    pub bytes: u64,
    /// Creation timestamp, unix ms.
    pub created_at: i64,
}
