//! Live streaming accumulator over `formats-netcap` (design 251 Part C FC1, lane `L1-formats-live`).
//!
//! Frozen contract: lane `L1-formats-live` owns this file and replaces every `todo!()` body while
//! keeping all public items and signatures unchanged.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use formats::FmtError;
use pcap_file::pcapng::blocks::interface_description::{
    InterfaceDescriptionBlock, InterfaceDescriptionOption, InterfaceTsResolution,
};
use pcap_file::DataLink;

use crate::analysis::{Analysis, Flow, FlowKey, NCAT};
use crate::capture::{CapWriter, Frame, Iface, Kind, Meta, WriteOpts};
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
    inner: Analysis,
    buckets: BTreeMap<i64, LiveBucket>,
    next_index: u64,
    evicted_flows: u64,
}

impl LiveAnalysis {
    /// Create a new live accumulator with `cfg`.
    pub fn new(cfg: LiveConfig) -> Self {
        Self {
            cfg,
            inner: Analysis::default(),
            buckets: BTreeMap::new(),
            next_index: 0,
            evicted_flows: 0,
        }
    }

    /// Current configuration.
    pub fn config(&self) -> LiveConfig {
        self.cfg
    }

    /// Decode and accumulate one live packet, updating active flows, process attribution,
    /// and rolling 1-second buckets. Returns the decoded packet.
    pub fn ingest(&mut self, pkt: &LivePacket) -> Decoded {
        let dl = DataLink::from(pkt.linktype);
        let mut d = crate::decode::decode(dl, &pkt.data, pkt.orig_len);
        if d.pid.is_none() {
            d.pid = pkt.pid;
        }
        if d.comm.is_none() {
            d.comm.clone_from(&pkt.comm);
        }

        let frame = Frame {
            index: self.next_index,
            ts: Duration::from_nanos(pkt.ts_ns),
            iface: pkt.iface,
            linktype: dl,
            orig_len: pkt.orig_len,
            data: &pkt.data,
            comments: Vec::new(),
        };
        self.next_index = self.next_index.saturating_add(1);
        self.inner.add(&frame, &d);

        let sec = (pkt.ts_ns / 1_000_000_000) as i64;
        let cat = crate::analysis::category(&d);
        let bucket = self.buckets.entry(sec).or_insert_with(|| LiveBucket {
            sec,
            bytes: [0; NCAT],
            packets: 0,
        });
        bucket.bytes[cat] += u64::from(pkt.orig_len);
        bucket.packets += 1;

        let max_buckets = self.cfg.max_buckets.max(1);
        while self.buckets.len() > max_buckets {
            self.buckets.pop_first();
        }

        let max_flows = self.cfg.max_flows.max(1);
        if self.inner.flows.len() > max_flows {
            let excess = self.inner.flows.len() - max_flows;
            let mut by_age: Vec<(Duration, usize, FlowKey)> = self
                .inner
                .flows
                .iter()
                .map(|(k, f)| (f.last, f.id, *k))
                .collect();
            by_age.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (_, _, key) in by_age.into_iter().take(excess) {
                if self.inner.flows.remove(&key).is_some() {
                    self.evicted_flows += 1;
                }
            }
        }

        d
    }

    /// Evict flows idle longer than `idle_flow_secs` relative to `now_ns` and trim buckets
    /// beyond `max_buckets`. Returns the number of evicted flows.
    pub fn evict(&mut self, now_ns: u64) -> usize {
        let now_dur = Duration::from_nanos(now_ns);
        let cutoff = now_dur.saturating_sub(Duration::from_secs(self.cfg.idle_flow_secs));
        let before = self.inner.flows.len();
        self.inner.flows.retain(|_, flow| flow.last >= cutoff);
        let removed = before - self.inner.flows.len();
        self.evicted_flows += removed as u64;

        let max_buckets = self.cfg.max_buckets.max(1);
        let now_sec = (now_ns / 1_000_000_000) as i64;
        let min_sec = now_sec.saturating_sub(max_buckets as i64);
        self.buckets.retain(|&sec, _| sec >= min_sec);
        while self.buckets.len() > max_buckets {
            self.buckets.pop_first();
        }

        removed
    }

    /// Snapshot of currently tracked flows (sorted by total bytes descending).
    pub fn flows(&self) -> Vec<Flow> {
        let mut out: Vec<Flow> = self.inner.flows.values().cloned().collect();
        out.sort_by(|a, b| {
            b.total_bytes()
                .cmp(&a.total_bytes())
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// Snapshot of currently retained 1-second buckets, oldest first.
    pub fn buckets(&self) -> Vec<LiveBucket> {
        self.buckets.values().cloned().collect()
    }

    /// Aggregate counters.
    pub fn totals(&self) -> LiveTotals {
        LiveTotals {
            packets: self.inner.packets,
            bytes: self.inner.bytes,
            active_flows: self.inner.flows.len(),
            evicted_flows: self.evicted_flows,
            retransmissions: self.inner.retransmissions,
        }
    }

    /// Access the underlying `Analysis` snapshot for compatibility with `formats-netcap` queries.
    pub fn analysis(&self) -> &Analysis {
        &self.inner
    }

    /// Write `packets` on `ifaces` (`(name, linktype, snaplen)`) to a pcapng file at `path`
    /// using [`crate::capture::CapWriter`]. Returns the number of packets written.
    pub fn write_pcapng(
        path: &Path,
        ifaces: &[(String, u32, u32)],
        packets: &[LivePacket],
    ) -> Result<u64, FmtError> {
        let interfaces: Vec<Iface> = if ifaces.is_empty() {
            vec![build_iface("any", 1, 262_144)]
        } else {
            ifaces
                .iter()
                .map(|(name, linktype, snaplen)| build_iface(name, *linktype, *snaplen))
                .collect()
        };

        let meta = Meta {
            kind: Kind::PcapNg,
            pcap_header: None,
            sections: Vec::new(),
            first_shb: None,
            interfaces,
            name_records: 0,
            other_blocks: 0,
            read_error: None,
            packets: 0,
        };

        let mut writer = CapWriter::create(
            path,
            Kind::PcapNg,
            &meta,
            WriteOpts {
                keep_metadata: true,
            },
        )?;

        let max_iface = meta.interfaces.len() - 1;
        let mut written = 0u64;
        for (idx, pkt) in packets.iter().enumerate() {
            let iface_idx = (pkt.iface as usize).min(max_iface) as u32;
            let fr = Frame {
                index: idx as u64,
                ts: Duration::from_nanos(pkt.ts_ns),
                iface: iface_idx,
                linktype: meta.interfaces[iface_idx as usize].linktype,
                orig_len: pkt.orig_len,
                data: &pkt.data,
                comments: Vec::new(),
            };
            if writer.write(&meta, &fr, &pkt.data)? {
                written += 1;
            }
        }
        writer.finish()?;
        Ok(written)
    }
}

fn build_iface(name: &str, linktype: u32, snaplen: u32) -> Iface {
    let dl = DataLink::from(linktype);
    let mut idb = InterfaceDescriptionBlock::new(dl, snaplen);
    if !name.is_empty() {
        idb.options
            .push(InterfaceDescriptionOption::IfName(Cow::Owned(
                name.to_string(),
            )));
    }
    if let Ok(r) = InterfaceTsResolution::from_u8(9) {
        idb.options.push(InterfaceDescriptionOption::IfTsResol(r));
    }
    Iface {
        linktype: dl,
        snaplen,
        section: 0,
        name: (!name.is_empty()).then(|| name.to_string()),
        description: None,
        os: None,
        hardware: None,
        filter: None,
        speed: None,
        comments: Vec::new(),
        tsresol: "1e-9 s".into(),
        stats: None,
        idb,
    }
}
