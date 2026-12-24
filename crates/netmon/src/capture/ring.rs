//! Bounded rotating capture ring buffer → saved pcapng artifact (design 251 C7, Part C D2-8,
//! lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use formats_netcap::capture::read_capture;
use formats_netcap::live::{LiveAnalysis, LivePacket};

use super::SavedCaptureRecord;

/// Maximum entries retained in `<data_dir>/netmon/captures/index.json`.
const MAX_INDEX_RECORDS: usize = 200;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Rotating ring buffer storing captured frames in `<capture_dir>/ring-NNNN.pcapng` files,
/// keeping at most `max_files` files of up to `max_file_bytes` each.
pub struct CaptureRing {
    dir: PathBuf,
    iface_name: String,
    linktype: u32,
    snaplen: u32,
    max_files: u32,
    max_file_bytes: u64,
    pending: Vec<LivePacket>,
    pending_bytes: u64,
    next_seq: u32,
    files: VecDeque<PathBuf>,
    total_bytes: u64,
    total_packets: u64,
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
        std::fs::create_dir_all(&capture_dir)?;
        Ok(Self {
            dir: capture_dir,
            iface_name,
            linktype,
            snaplen,
            max_files: max_files.max(1),
            max_file_bytes: max_file_bytes.max(1),
            pending: Vec::new(),
            pending_bytes: 0,
            next_seq: 0,
            files: VecDeque::new(),
            total_bytes: 0,
            total_packets: 0,
        })
    }

    /// Append one captured packet, rotating and pruning oldest ring files when needed.
    pub fn push(&mut self, pkt: &LivePacket) -> anyhow::Result<()> {
        let pkt_bytes = u64::from(pkt.orig_len).max(pkt.data.len() as u64);
        self.pending.push(pkt.clone());
        self.pending_bytes = self.pending_bytes.saturating_add(pkt_bytes);
        self.total_bytes = self.total_bytes.saturating_add(pkt_bytes);
        self.total_packets = self.total_packets.saturating_add(1);
        if self.pending_bytes >= self.max_file_bytes {
            self.flush_chunk()?;
        }
        Ok(())
    }

    fn flush_chunk(&mut self) -> anyhow::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(format!("ring-{:04}.pcapng", self.next_seq));
        self.next_seq = self.next_seq.saturating_add(1);
        let ifaces = [(self.iface_name.clone(), self.linktype, self.snaplen)];
        LiveAnalysis::write_pcapng(&path, &ifaces, &self.pending)
            .map_err(|e| anyhow::anyhow!("failed to write ring file {}: {e}", path.display()))?;
        self.pending.clear();
        self.pending_bytes = 0;
        self.files.push_back(path);
        while self.files.len() > self.max_files as usize {
            if let Some(old) = self.files.pop_front() {
                let _ = std::fs::remove_file(&old);
            }
        }
        Ok(())
    }

    /// Total wire bytes written across all packets pushed so far.
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Total packets pushed so far.
    pub fn total_packets(&self) -> u64 {
        self.total_packets
    }

    /// Coalesce surviving ring files into one pcapng file at `dest_path`, then remove the temporary ring directory.
    /// Returns `(packets_saved, file_bytes)`.
    pub fn finalize_to_pcapng(mut self, dest_path: &Path) -> anyhow::Result<(u64, u64)> {
        self.flush_chunk()?;
        let mut packets = Vec::new();
        for ring_file in &self.files {
            if !ring_file.exists() {
                continue;
            }
            read_capture(ring_file, None, |_meta, fr| {
                let ts_ns = fr.ts.as_nanos().min(u128::from(u64::MAX)) as u64;
                packets.push(LivePacket {
                    ts_ns,
                    iface: fr.iface,
                    linktype: u32::from(fr.linktype),
                    orig_len: fr.orig_len,
                    pid: None,
                    comm: None,
                    data: fr.data.to_vec(),
                });
                Ok(true)
            })
            .map_err(|e| anyhow::anyhow!("failed to read ring file {}: {e}", ring_file.display()))?;
        }
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let ifaces = [(self.iface_name.clone(), self.linktype, self.snaplen)];
        let written = LiveAnalysis::write_pcapng(dest_path, &ifaces, &packets).map_err(|e| {
            anyhow::anyhow!(
                "failed to finalize capture pcapng {}: {e}",
                dest_path.display()
            )
        })?;
        let file_bytes = std::fs::metadata(dest_path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_dir_all(&self.dir);
        Ok((written, file_bytes))
    }

    /// Delete the temporary ring directory without saving.
    pub fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn index_path(data_dir: &Path) -> PathBuf {
    crate::netmon_dir(data_dir)
        .join("captures")
        .join(super::CAPTURE_INDEX_FILE)
}

fn load_index(path: &Path) -> Vec<SavedCaptureRecord> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Record one saved capture artifact in `<data_dir>/netmon/captures/index.json` (atomic write).
pub fn record_saved_capture(data_dir: &Path, rec: SavedCaptureRecord) -> anyhow::Result<()> {
    let path = index_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut records = load_index(&path);
    records.retain(|r| r.artifact_id != rec.artifact_id);
    records.push(rec);
    if records.len() > MAX_INDEX_RECORDS {
        let drop_n = records.len() - MAX_INDEX_RECORDS;
        records.drain(..drop_n);
    }
    let json = serde_json::to_vec_pretty(&records)?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
    std::fs::write(&tmp, &json)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

/// Look up a saved capture artifact path by `artifact_id` in `<data_dir>/netmon/captures/index.json`.
pub fn lookup_saved_capture(data_dir: &Path, artifact_id: &str) -> Option<SavedCaptureRecord> {
    let path = index_path(data_dir);
    load_index(&path)
        .into_iter()
        .rev()
        .find(|r| r.artifact_id == artifact_id)
}
