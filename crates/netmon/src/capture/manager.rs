//! [`CaptureManager`]: coordinates active live captures across existing-access pcap and the
//! `theuth-netcapd` helper (design 251 Part C FC2, lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use formats_netcap::analysis::Flow;
use formats_netcap::live::{LiveAnalysis, LiveBucket, LiveConfig, LivePacket};
use netcap_proto::{
    Backend, Control, DLT_PKTAP, EventKind, Hello, Iface, MAX_CAPTURES, Message, PidMode, Start,
    Stream,
};

use crate::types::{HelperState, PidAttribution};

use super::client::{HelperClient, HelperPoll, HelperStopper};
use super::existing::{pick_default_iface, probe_existing_access};
use super::pcap_dl::{PcapBreaker, PcapHandle, PcapLib};
use super::ring::{CaptureRing, lookup_saved_capture, record_saved_capture};
use super::{
    CaptureRunningInfo, CaptureStartInfo, CaptureStartReq, CaptureStopInfo, DEFAULT_RING_FILE_BYTES,
    DEFAULT_SNAPLEN, HELPER_WISH_FILE, SavedCaptureRecord,
};

static WISH_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

enum CaptureBreaker {
    Pcap(PcapBreaker),
    Helper {
        stopper: HelperStopper,
        capture_id: u32,
    },
}

impl CaptureBreaker {
    fn trigger(&self) {
        match self {
            Self::Pcap(b) => b.breakloop(),
            Self::Helper {
                stopper,
                capture_id,
            } => stopper.send_stop(*capture_id),
        }
    }
}

struct ActiveCapture {
    capture_id: u32,
    name: Option<String>,
    backend: String,
    iface: String,
    pid_attribution: PidAttribution,
    started_at: i64,
    session_id: String,
    artifacts_root: PathBuf,
    stop_flag: Arc<AtomicBool>,
    packets: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    drops: Arc<AtomicU64>,
    analysis: Arc<Mutex<LiveAnalysis>>,
    breaker: CaptureBreaker,
    thread: Option<JoinHandle<Option<CaptureRing>>>,
}

struct ManagerState {
    next_id: u32,
    active: HashMap<u32, ActiveCapture>,
}

struct ReaderShared {
    stop_flag: Arc<AtomicBool>,
    packets: Arc<AtomicU64>,
    bytes: Arc<AtomicU64>,
    drops: Arc<AtomicU64>,
    analysis: Arc<Mutex<LiveAnalysis>>,
    duration_ms: Option<u64>,
    max_bytes: Option<u64>,
}

/// Manages concurrent live captures (at most `netcap_proto::MAX_CAPTURES`), helper probing,
/// and artifact lookup for `net_capture` and `net_flows`.
pub struct CaptureManager {
    data_dir: PathBuf,
    inner: Mutex<ManagerState>,
}

impl Drop for CaptureManager {
    fn drop(&mut self) {
        let active: Vec<ActiveCapture> = {
            let mut st = lock(&self.inner);
            st.active.drain().map(|(_, cap)| cap).collect()
        };
        for mut cap in active {
            cap.stop_flag.store(true, Ordering::SeqCst);
            cap.breaker.trigger();
            if let Some(handle) = cap.thread.take()
                && let Ok(Some(ring)) = handle.join()
            {
                ring.discard();
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn pid_attribution_from_mode(mode: PidMode) -> PidAttribution {
    match mode {
        PidMode::PerPacket => PidAttribution::PerPacket,
        PidMode::PerFlow => PidAttribution::PerFlow,
        PidMode::None => PidAttribution::None,
    }
}

fn pick_packet_backend(backends: &[Backend]) -> Option<Backend> {
    backends
        .iter()
        .find(|b| b.streams.contains(&Stream::Packets) && b.pid == PidMode::PerPacket)
        .or_else(|| {
            backends
                .iter()
                .find(|b| b.streams.contains(&Stream::Packets) && b.pid == PidMode::PerFlow)
        })
        .or_else(|| {
            backends
                .iter()
                .find(|b| b.streams.contains(&Stream::Packets))
        })
        .cloned()
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "capture".to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn should_stop(shared: &ReaderShared, started: Instant) -> bool {
    if shared.stop_flag.load(Ordering::Relaxed) {
        return true;
    }
    if let Some(limit_ms) = shared.duration_ms
        && started.elapsed() >= Duration::from_millis(limit_ms)
    {
        return true;
    }
    if let Some(limit_bytes) = shared.max_bytes
        && shared.bytes.load(Ordering::Relaxed) >= limit_bytes
    {
        return true;
    }
    false
}

fn run_pcap_reader(
    mut handle: PcapHandle,
    mut ring: CaptureRing,
    shared: ReaderShared,
) -> Option<CaptureRing> {
    let linktype = handle.datalink();
    let started = Instant::now();
    let mut last_evict = started;
    let mut last_stats = started;

    while !should_stop(&shared, started) {
        match handle.next_packet() {
            Ok(Some(raw)) => {
                let wire_bytes = u64::from(raw.orig_len).max(raw.data.len() as u64);
                let pkt = LivePacket {
                    ts_ns: raw.ts_ns,
                    iface: 0,
                    linktype,
                    orig_len: raw.orig_len,
                    pid: None,
                    comm: None,
                    data: raw.data,
                };
                {
                    let mut a = lock(&shared.analysis);
                    a.ingest(&pkt);
                    if last_evict.elapsed() >= Duration::from_secs(5) {
                        a.evict(pkt.ts_ns);
                        last_evict = Instant::now();
                    }
                }
                if let Err(e) = ring.push(&pkt) {
                    tracing::debug!("capture ring push failed: {e:#}");
                }
                shared.packets.fetch_add(1, Ordering::Relaxed);
                shared.bytes.fetch_add(wire_bytes, Ordering::Relaxed);
                if last_stats.elapsed() >= Duration::from_secs(1) {
                    let st = handle.stats();
                    shared
                        .drops
                        .store(st.drop.saturating_add(st.ifdrop), Ordering::Relaxed);
                    last_stats = Instant::now();
                }
            }
            Ok(None) => {
                if last_stats.elapsed() >= Duration::from_secs(1) {
                    let st = handle.stats();
                    shared
                        .drops
                        .store(st.drop.saturating_add(st.ifdrop), Ordering::Relaxed);
                    last_stats = Instant::now();
                }
            }
            Err(e) => {
                if !shared.stop_flag.load(Ordering::Relaxed) {
                    tracing::debug!("pcap capture reader ended: {e}");
                }
                break;
            }
        }
    }

    let final_stats = handle.stats();
    shared.drops.store(
        final_stats.drop.saturating_add(final_stats.ifdrop),
        Ordering::Relaxed,
    );
    Some(ring)
}

fn run_helper_reader(
    mut client: HelperClient,
    capture_id: u32,
    mut ring: CaptureRing,
    shared: ReaderShared,
) -> Option<CaptureRing> {
    let started = Instant::now();
    let mut last_evict = started;

    while !should_stop(&shared, started) {
        match client.poll_message() {
            Ok(HelperPoll::Message(Message::Frame(f))) => {
                if f.capture_id != capture_id {
                    continue;
                }
                let wire_bytes = u64::from(f.orig_len).max(f.data.len() as u64);
                let pkt = LivePacket {
                    ts_ns: f.ts_unix_ns,
                    iface: u32::from(f.iface_idx),
                    linktype: u32::from(f.linktype),
                    orig_len: f.orig_len,
                    pid: f.pid,
                    comm: (!f.comm.is_empty()).then_some(f.comm),
                    data: f.data,
                };
                {
                    let mut a = lock(&shared.analysis);
                    a.ingest(&pkt);
                    if last_evict.elapsed() >= Duration::from_secs(5) {
                        a.evict(pkt.ts_ns);
                        last_evict = Instant::now();
                    }
                }
                if let Err(e) = ring.push(&pkt) {
                    tracing::debug!("helper capture ring push failed: {e:#}");
                }
                shared.packets.fetch_add(1, Ordering::Relaxed);
                shared.bytes.fetch_add(wire_bytes, Ordering::Relaxed);
            }
            Ok(HelperPoll::Message(Message::Control(Control::Event(ev)))) => {
                if ev.capture_id != capture_id {
                    continue;
                }
                match ev.event {
                    EventKind::Started => {}
                    EventKind::Dropped => {
                        if let Some(n) = ev.detail.get("drops").and_then(|v| v.as_u64()) {
                            shared.drops.fetch_add(n, Ordering::Relaxed);
                        }
                    }
                    EventKind::Stopped | EventKind::Error => break,
                }
            }
            Ok(HelperPoll::Message(_)) | Ok(HelperPoll::Timeout) => {}
            Ok(HelperPoll::Eof) => break,
            Err(e) => {
                if !shared.stop_flag.load(Ordering::Relaxed) {
                    tracing::debug!("helper capture reader ended: {e}");
                }
                break;
            }
        }
    }

    if !shared.stop_flag.load(Ordering::Relaxed) {
        // Auto-stopped via duration_ms or max_bytes: politely tell helper to stop.
        client.stopper().send_stop(capture_id);
    }
    Some(ring)
}

impl CaptureManager {
    /// Construct a manager rooted at the engine `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            inner: Mutex::new(ManagerState {
                next_id: 1,
                active: HashMap::new(),
            }),
        }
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
        probe_existing_access()
    }

    /// List capturable interfaces (existing-access first, else helper).
    pub fn list_ifaces(&self) -> Result<(String, Vec<Iface>), String> {
        if let Ok(found) = super::existing::list_ifaces() {
            return Ok(found);
        }
        if let Ok((mut client, hello)) = HelperClient::connect() {
            let ifaces = client.list_ifaces()?;
            let backend = pick_packet_backend(&hello.backends)
                .map(|b| b.name)
                .unwrap_or_else(|| "helper".to_owned());
            return Ok((backend, ifaces));
        }
        Err("cannot list capture interfaces without capture access".into())
    }

    /// Start a live capture: prefers helper when running and `req.want_pid` is true (per-packet PIDs),
    /// otherwise tries existing-access first, then helper, else returns an actionable error.
    pub fn start(&self, req: CaptureStartReq) -> Result<CaptureStartInfo, String> {
        let capture_id = {
            let mut st = lock(&self.inner);
            if st.active.len() >= MAX_CAPTURES {
                return Err(format!(
                    "maximum concurrent captures ({MAX_CAPTURES}) already running"
                ));
            }
            let id = st.next_id;
            st.next_id = st.next_id.saturating_add(1);
            id
        };

        let mut cached_helper: Option<(HelperClient, Hello)> = None;
        if req.want_pid
            && let Ok((client, hello)) = HelperClient::connect()
        {
            if let Some(be) = hello
                .backends
                .iter()
                .find(|b| b.streams.contains(&Stream::Packets) && b.pid == PidMode::PerPacket)
                .cloned()
            {
                return self.start_with_helper(capture_id, req, client, be);
            }
            cached_helper = Some((client, hello));
        }

        let mut pcap_err: Option<String> = None;
        if probe_existing_access().is_some()
            && let Ok(lib) = PcapLib::load()
        {
            match self.start_with_pcap(capture_id, &req, lib) {
                Ok(info) => return Ok(info),
                Err(e) => pcap_err = Some(e),
            }
        }

        if let Some((client, hello)) = cached_helper.or_else(|| HelperClient::connect().ok())
            && let Some(be) = pick_packet_backend(&hello.backends)
        {
            return self.start_with_helper(capture_id, req, client, be);
        }

        if let Some(err) = pcap_err
            && err.starts_with("invalid BPF filter")
        {
            return Err(err);
        }

        Err("packet capture is not available on this machine".into())
    }

    fn start_with_pcap(
        &self,
        capture_id: u32,
        req: &CaptureStartReq,
        lib: PcapLib,
    ) -> Result<CaptureStartInfo, String> {
        let snaplen = if req.snaplen == 0 {
            DEFAULT_SNAPLEN
        } else {
            req.snaplen
        };
        let iface = match req
            .iface
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            Some(explicit) => explicit.to_owned(),
            None => {
                let ifaces = lib.list_ifaces()?;
                pick_default_iface(&ifaces)
                    .ok_or_else(|| "no capturable network interface found".to_owned())?
            }
        };
        let bpf = req
            .bpf
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let handle = lib.open_live(&iface, snaplen, bpf)?;
        let linktype = handle.datalink();
        let backend = lib.backend_name().to_owned();
        let breaker = CaptureBreaker::Pcap(handle.breaker());

        let ring = self.create_ring(capture_id, &iface, linktype, snaplen, req)?;
        let started_at = crate::actor::now_ms();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let packets = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let drops = Arc::new(AtomicU64::new(0));
        let analysis = Arc::new(Mutex::new(LiveAnalysis::new(LiveConfig::default())));

        let shared = ReaderShared {
            stop_flag: Arc::clone(&stop_flag),
            packets: Arc::clone(&packets),
            bytes: Arc::clone(&bytes),
            drops: Arc::clone(&drops),
            analysis: Arc::clone(&analysis),
            duration_ms: req.duration_ms,
            max_bytes: req.max_bytes,
        };

        let thread = std::thread::Builder::new()
            .name(format!("netmon-cap-{capture_id}"))
            .spawn(move || run_pcap_reader(handle, ring, shared))
            .map_err(|e| format!("failed to spawn capture thread: {e}"))?;

        let active = ActiveCapture {
            capture_id,
            name: req.name.clone(),
            backend: backend.clone(),
            iface: iface.clone(),
            pid_attribution: PidAttribution::SocketJoin,
            started_at,
            session_id: req.session_id.clone(),
            artifacts_root: req.artifacts_root.clone(),
            stop_flag,
            packets,
            bytes,
            drops,
            analysis,
            breaker,
            thread: Some(thread),
        };
        self.register_active(active)?;

        Ok(CaptureStartInfo {
            capture_id,
            backend,
            iface,
            pid_attribution: PidAttribution::SocketJoin,
            snaplen,
            started_at,
        })
    }

    fn start_with_helper(
        &self,
        capture_id: u32,
        req: CaptureStartReq,
        mut client: HelperClient,
        backend_info: Backend,
    ) -> Result<CaptureStartInfo, String> {
        let snaplen = if req.snaplen == 0 {
            DEFAULT_SNAPLEN
        } else {
            req.snaplen
        };
        let iface = match req
            .iface
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            Some(explicit) => explicit.to_owned(),
            None => {
                let ifaces = client.list_ifaces().unwrap_or_default();
                pick_default_iface(&ifaces).unwrap_or_else(|| "any".to_owned())
            }
        };
        let bpf = req
            .bpf
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let pid_attribution = pid_attribution_from_mode(backend_info.pid);
        let linktype = if backend_info.name == "pktap" {
            u32::from(DLT_PKTAP)
        } else {
            1
        };

        client.start(Start {
            capture_id,
            stream: Stream::Packets,
            iface: Some(iface.clone()),
            bpf,
            snaplen,
            want_pid: req.want_pid,
            backend: Some(backend_info.name.clone()),
        })?;

        let stopper = client.stopper();
        let breaker = CaptureBreaker::Helper {
            stopper,
            capture_id,
        };
        let ring = self.create_ring(capture_id, &iface, linktype, snaplen, &req)?;
        let started_at = crate::actor::now_ms();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let packets = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let drops = Arc::new(AtomicU64::new(0));
        let analysis = Arc::new(Mutex::new(LiveAnalysis::new(LiveConfig::default())));

        let shared = ReaderShared {
            stop_flag: Arc::clone(&stop_flag),
            packets: Arc::clone(&packets),
            bytes: Arc::clone(&bytes),
            drops: Arc::clone(&drops),
            analysis: Arc::clone(&analysis),
            duration_ms: req.duration_ms,
            max_bytes: req.max_bytes,
        };

        let thread = std::thread::Builder::new()
            .name(format!("netmon-cap-{capture_id}"))
            .spawn(move || run_helper_reader(client, capture_id, ring, shared))
            .map_err(|e| format!("failed to spawn helper capture thread: {e}"))?;

        let backend = backend_info.name;
        let active = ActiveCapture {
            capture_id,
            name: req.name,
            backend: backend.clone(),
            iface: iface.clone(),
            pid_attribution,
            started_at,
            session_id: req.session_id,
            artifacts_root: req.artifacts_root,
            stop_flag,
            packets,
            bytes,
            drops,
            analysis,
            breaker,
            thread: Some(thread),
        };
        self.register_active(active)?;

        Ok(CaptureStartInfo {
            capture_id,
            backend,
            iface,
            pid_attribution,
            snaplen,
            started_at,
        })
    }

    fn create_ring(
        &self,
        capture_id: u32,
        iface: &str,
        linktype: u32,
        snaplen: u32,
        req: &CaptureStartReq,
    ) -> Result<CaptureRing, String> {
        let capture_dir = crate::netmon_dir(&self.data_dir)
            .join("captures")
            .join(format!("cap-{capture_id}"));
        let ring_files = req.ring_files.max(1);
        let ring_file_bytes = if req.ring_file_bytes == 0 {
            DEFAULT_RING_FILE_BYTES
        } else {
            req.ring_file_bytes
        };
        CaptureRing::new(
            capture_dir,
            iface.to_owned(),
            linktype,
            snaplen,
            ring_files,
            ring_file_bytes,
        )
        .map_err(|e| format!("failed to initialize capture ring: {e:#}"))
    }

    fn register_active(&self, mut active: ActiveCapture) -> Result<(), String> {
        let mut st = lock(&self.inner);
        if st.active.len() >= MAX_CAPTURES {
            drop(st);
            active.stop_flag.store(true, Ordering::SeqCst);
            active.breaker.trigger();
            if let Some(handle) = active.thread.take()
                && let Ok(Some(ring)) = handle.join()
            {
                ring.discard();
            }
            return Err(format!(
                "maximum concurrent captures ({MAX_CAPTURES}) already running"
            ));
        }
        st.active.insert(active.capture_id, active);
        Ok(())
    }

    /// Stop a running capture (or the only running one if `capture_id` is `None`), saving its ring
    /// to a pcapng artifact and cleaning up temporary ring files.
    pub fn stop(&self, capture_id: Option<u32>) -> Result<CaptureStopInfo, String> {
        let mut cap = {
            let mut st = lock(&self.inner);
            match capture_id {
                Some(id) => st
                    .active
                    .remove(&id)
                    .ok_or_else(|| format!("no running capture matches capture_id {id}"))?,
                None => match st.active.len() {
                    0 => return Err("no running capture".into()),
                    1 => {
                        let only_id = *st.active.keys().next().expect("single capture");
                        st.active.remove(&only_id).expect("single capture")
                    }
                    _ => return Err("multiple captures are running; specify capture_id".into()),
                },
            }
        };

        cap.stop_flag.store(true, Ordering::SeqCst);
        cap.breaker.trigger();
        let ring = cap
            .thread
            .take()
            .and_then(|h| h.join().ok())
            .flatten();

        let ended_at = crate::actor::now_ms();
        let duration_ms = ended_at.saturating_sub(cap.started_at).max(0) as u64;
        let packets = cap.packets.load(Ordering::Relaxed);
        let bytes = cap.bytes.load(Ordering::Relaxed);
        let drops = cap.drops.load(Ordering::Relaxed);

        let mut artifact_id = None;
        let mut artifact_path = None;
        let mut artifact_bytes = 0u64;

        if let Some(ring) = ring {
            if ring.total_packets() > 0 {
                let id = format!("netcap-{}-{ended_at}", cap.capture_id);
                let display_name = cap.name.clone().unwrap_or_else(|| id.clone());
                let slug = sanitize_slug(&display_name);
                let session = if cap.session_id.is_empty() {
                    "default".to_owned()
                } else {
                    sanitize_slug(&cap.session_id)
                };
                let dest = cap
                    .artifacts_root
                    .join("netmon")
                    .join(session)
                    .join(format!("{slug}.pcapng"));
                match ring.finalize_to_pcapng(&dest) {
                    Ok((saved_packets, file_bytes)) => {
                        let path_str = dest.display().to_string();
                        let rec = SavedCaptureRecord {
                            artifact_id: id.clone(),
                            name: display_name,
                            path: path_str.clone(),
                            iface: cap.iface.clone(),
                            backend: cap.backend.clone(),
                            packets: saved_packets,
                            bytes,
                            created_at: ended_at,
                        };
                        if let Err(e) = record_saved_capture(&self.data_dir, rec) {
                            tracing::debug!("failed to record saved capture index: {e:#}");
                        }
                        artifact_id = Some(id);
                        artifact_path = Some(path_str);
                        artifact_bytes = file_bytes;
                    }
                    Err(e) => {
                        tracing::warn!("failed to finalize capture pcapng: {e:#}");
                    }
                }
            } else {
                ring.discard();
            }
        }

        Ok(CaptureStopInfo {
            capture_id: cap.capture_id,
            backend: cap.backend,
            iface: cap.iface,
            packets,
            bytes,
            drops,
            duration_ms,
            artifact_id,
            artifact_path,
            artifact_bytes,
        })
    }

    /// Currently running captures.
    pub fn status(&self) -> Vec<CaptureRunningInfo> {
        let st = lock(&self.inner);
        let mut out: Vec<CaptureRunningInfo> = st
            .active
            .values()
            .map(|cap| CaptureRunningInfo {
                capture_id: cap.capture_id,
                name: cap.name.clone(),
                backend: cap.backend.clone(),
                iface: cap.iface.clone(),
                pid_attribution: cap.pid_attribution,
                packets: cap.packets.load(Ordering::Relaxed),
                bytes: cap.bytes.load(Ordering::Relaxed),
                drops: cap.drops.load(Ordering::Relaxed),
                started_at: cap.started_at,
            })
            .collect();
        out.sort_by_key(|c| c.capture_id);
        out
    }

    /// Snapshot flows and 1-second buckets from a running capture (`None` = the only/newest running capture).
    pub fn live_flows(
        &self,
        capture_id: Option<u32>,
    ) -> Result<(String, Vec<Flow>, Vec<LiveBucket>), String> {
        let (backend, analysis) = {
            let st = lock(&self.inner);
            let cap = match capture_id {
                Some(id) => st.active.get(&id),
                None => st.active.values().max_by_key(|c| c.capture_id),
            };
            let Some(cap) = cap else {
                return Err("no active capture matches source".into());
            };
            (cap.backend.clone(), Arc::clone(&cap.analysis))
        };
        let guard = lock(&analysis);
        Ok((backend, guard.flows(), guard.buckets()))
    }

    /// Resolve a `net_flows` `source` argument (`artifact_id` or filesystem path) to an existing file path.
    pub fn resolve_artifact(&self, id_or_path: &str) -> Option<PathBuf> {
        let trimmed = id_or_path.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(rec) = lookup_saved_capture(&self.data_dir, trimmed) {
            let p = PathBuf::from(&rec.path);
            if p.is_file() {
                return Some(p);
            }
        }
        let direct = Path::new(trimmed);
        if direct.is_file() {
            Some(direct.to_path_buf())
        } else {
            None
        }
    }

    /// Write `<data_dir>/netmon/helper.json` (`{"desired": "enabled"|"disabled", "requested_at": <ms>}`).
    pub fn write_helper_wish(&self, desired: &str) -> anyhow::Result<PathBuf> {
        let dir = crate::netmon_dir(&self.data_dir);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(HELPER_WISH_FILE);
        let payload = serde_json::json!({
            "desired": desired,
            "requested_at": crate::actor::now_ms(),
        });
        let bytes = serde_json::to_vec_pretty(&payload)?;
        let seq = WISH_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
        std::fs::write(&tmp, &bytes)?;
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(path)
    }
}
