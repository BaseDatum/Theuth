# Lane L1 — `formats-netcap` live streaming accumulator & `DLT_PKTAP` decoder

> **Worker rules:**
> - **Do NOT run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or `npm`/`bun`.** Write clean, complete, warning-free Rust code and tests only; the integrator compiles and tests all lanes together.
> - **Edit or create ONLY your OWNED files.** Never edit `lib.rs`, `decode.rs`, `analysis.rs`, `Cargo.toml`, or any file owned by another lane — all shared registrations are already written in the frozen contract.
> - **Do not ask questions.** Every design decision is frozen below.

## Goal

Implement Phase 2's packet-level foundation in `crates/formats-netcap`:
1. `DLT_PKTAP` (258) header parser and decoder so macOS per-packet process metadata (`pid`, `comm`, inner DLT, interface name) decodes seamlessly through `formats_netcap::decode::decode`.
2. `LiveAnalysis`: a bounded, windowed streaming accumulator over `formats_netcap::analysis::Analysis` semantics with 1-second rolling buckets, idle-flow eviction, per-flow `pid`/`process` attribution, and pcapng ring export via `CapWriter`.

## OWNED files (create or edit ONLY these)

- `crates/formats-netcap/src/pktap.rs` (currently contract stub with `todo!()`)
- `crates/formats-netcap/src/live.rs` (currently contract stub with `todo!()`)
- `crates/formats-netcap/tests/live_pktap.rs` (create new integration test file)

## Files you may read

- `docs/design/251-netmon.md` (Part A C1–C4 and Part C FC1)
- `crates/formats-netcap/src/lib.rs`
- `crates/formats-netcap/src/decode.rs`
- `crates/formats-netcap/src/analysis.rs`
- `crates/formats-netcap/src/capture.rs`
- `crates/formats-netcap/src/filter.rs`
- `crates/formats-netcap/Cargo.toml`

## Frozen contract (DO NOT change public item names, field names, or signatures)

In `crates/formats-netcap/src/pktap.rs`:
- `pub const DLT_PKTAP: u32 = 258;`
- `pub const PKTAP_MIN_HEADER: usize = 108;`
- `pub struct PktapHeader { pub header_len: usize, pub inner_dlt: u32, pub iface: String, pub pid: Option<u32>, pub comm: Option<String> }`
- `pub fn parse_pktap_header(data: &[u8]) -> Result<PktapHeader, String>`
- `pub fn decode_pktap(data: &[u8], orig_len: u32) -> crate::decode::Decoded`

In `crates/formats-netcap/src/live.rs`:
- `pub const MAX_LIVE_FLOWS: usize = 50_000;`
- `pub const MAX_LIVE_BUCKETS: usize = 600;`
- `pub const DEFAULT_IDLE_FLOW_SECS: u64 = 300;`
- `pub struct LiveConfig { pub max_flows: usize, pub max_buckets: usize, pub idle_flow_secs: u64 }` (+ `Default`)
- `pub struct LiveBucket { pub sec: i64, pub bytes: [u64; crate::analysis::NCAT], pub packets: u64 }`
- `pub struct LivePacket { pub ts_ns: u64, pub iface: u32, pub linktype: u32, pub orig_len: u32, pub pid: Option<u32>, pub comm: Option<String>, pub data: Vec<u8> }`
- `pub struct LiveTotals { pub packets: u64, pub bytes: u64, pub active_flows: usize, pub evicted_flows: u64, pub retransmissions: u64 }`
- `pub struct LiveAnalysis` with methods:
  - `pub fn new(cfg: LiveConfig) -> Self`
  - `pub fn config(&self) -> LiveConfig`
  - `pub fn ingest(&mut self, pkt: &LivePacket) -> crate::decode::Decoded`
  - `pub fn evict(&mut self, now_ns: u64) -> usize`
  - `pub fn flows(&self) -> Vec<crate::analysis::Flow>`
  - `pub fn buckets(&self) -> Vec<LiveBucket>`
  - `pub fn totals(&self) -> LiveTotals`
  - `pub fn analysis(&self) -> &crate::analysis::Analysis`
  - `pub fn write_pcapng(path: &std::path::Path, ifaces: &[(String, u32, u32)], packets: &[LivePacket]) -> Result<u64, formats::FmtError>`

Already wired in shared files (do NOT touch):
- `decode::Decoded` has `pub pid: Option<u32>` and `pub comm: Option<String>`.
- `decode::decode` dispatches `DataLink::Unknown(crate::pktap::DLT_PKTAP)` to `crate::pktap::decode_pktap(data, orig_len)`.
- `analysis::Flow` has `pub pid: Option<u32>` and `pub process: Option<String>`, populated in `Analysis::add_flow`.

## Step-by-step work

### 1. Implement `crates/formats-netcap/src/pktap.rs`
Follow Apple's Darwin `net/pktap.h` `struct pktap_header` (all integer fields little-endian):
- Minimum length check: if `data.len() < 4`, return `Err("pktap header truncated (< 4 bytes)".into())`.
- `header_len = u32::from_le_bytes(data[0..4]) as usize`.
- Validate `header_len >= PKTAP_MIN_HEADER` (108) and `header_len <= data.len()`; otherwise return descriptive `Err(...)`.
- Parse fields from standard Darwin `pktap_header`:
  - `pth_type_next` (`u32 LE` at `4..8`): `1` (`PTH_TYPE_PACKET`) means an inner packet follows; `0` means metadata-only (no inner packet).
  - `pth_dlt` (`u32 LE` at `8..12`): inner link type (`1` Ethernet, `0` NULL, `12` RAW, etc.).
  - `pth_ifname` (`[u8; 24]` at `12..36`): NUL-terminated UTF-8 (lossy, trimmed).
  - `pth_pid` (`i32 LE` at `52..56`): if `> 0`, `Some(pid as u32)`, else `None`.
  - `pth_comm` (`[u8; 20]` at `56..76`): NUL-terminated UTF-8 (lossy, trimmed); `None` if empty.
  - Effective process fallback (when `header_len >= 108`):
    - `pth_epid` (`i32 LE` at `84..88`): if `pid.is_none()` and `epid > 0`, use `Some(epid as u32)`.
    - `pth_ecomm` (`[u8; 20]` at `88..108`): if `comm.is_none()` and non-empty, use `Some(ecomm)`.
- In `decode_pktap(data: &[u8], orig_len: u32) -> Decoded`:
  - Call `parse_pktap_header(data)`. On error, return `Decoded` with `stack: vec!["pktap"]`, `malformed: Some(err)`.
  - Compute inner slice `&data[hdr.header_len..]` and `inner_orig_len = orig_len.saturating_sub(hdr.header_len as u32)`.
  - If `inner.is_empty()`, return `Decoded` with `stack: vec!["pktap"]`, `pid: hdr.pid`, `comm: hdr.comm`.
  - Convert `hdr.inner_dlt` to `pcap_file::DataLink::from(hdr.inner_dlt)` (avoid infinite recursion if `hdr.inner_dlt == DLT_PKTAP` → return malformed `"nested pktap header"`).
  - Call `let mut d = crate::decode::decode(inner_dl, inner, inner_orig_len);`.
  - Shift `d.payload_off += hdr.header_len`, `d.ip_off = d.ip_off.map(|o| o + hdr.header_len)`, `d.l4_off = d.l4_off.map(|o| o + hdr.header_len)`.
  - Prepend `"pktap"` to `d.stack` (`d.stack.insert(0, "pktap")`).
  - Set `d.pid = hdr.pid` and `d.comm = hdr.comm`.
  - Return `d`.

### 2. Implement `crates/formats-netcap/src/live.rs`
- Keep `LiveAnalysis` storing:
  - `cfg: LiveConfig`
  - `inner: crate::analysis::Analysis` (updated via `inner.add(&frame, &decoded)`)
  - `buckets: std::collections::BTreeMap<i64, LiveBucket>` keyed by unix second `(pkt.ts_ns / 1_000_000_000) as i64`
  - `next_index: u64` (monotonic frame index starting at 0)
  - `evicted_flows: u64`
- In `ingest(&mut self, pkt: &LivePacket) -> Decoded`:
  - Build `dl = pcap_file::DataLink::from(pkt.linktype)`.
  - Call `let mut d = crate::decode::decode(dl, &pkt.data, pkt.orig_len);`.
  - If `d.pid.is_none()` and `pkt.pid.is_some()`, set `d.pid = pkt.pid`.
  - If `d.comm.is_none()` and `pkt.comm.is_some()`, set `d.comm = pkt.comm.clone()`.
  - Construct `crate::capture::Frame { index: self.next_index, ts: Duration::from_nanos(pkt.ts_ns), iface: pkt.iface, linktype: dl, orig_len: pkt.orig_len, data: pkt.data.clone(), comments: Vec::new() }`, increment `self.next_index`.
  - Call `self.inner.add(&frame, &d)`.
  - Update 1-second bucket at `sec = (pkt.ts_ns / 1_000_000_000) as i64`: `cat = crate::analysis::category(&d)`, `bucket.bytes[cat] += u64::from(pkt.orig_len)`, `bucket.packets += 1`.
  - Trim oldest buckets if `self.buckets.len() > self.cfg.max_buckets.max(1)`.
  - If `self.inner.flows.len() > self.cfg.max_flows.max(1)`: evict the oldest-`last` flows down to `self.cfg.max_flows`, incrementing `self.evicted_flows`.
  - Return `d`.
- In `evict(&mut self, now_ns: u64) -> usize`:
  - `now_dur = Duration::from_nanos(now_ns)`.
  - `cutoff = now_dur.saturating_sub(Duration::from_secs(self.cfg.idle_flow_secs))`.
  - Remove flows from `self.inner.flows` where `flow.last < cutoff`; increment `self.evicted_flows` by removed count.
  - Also trim buckets older than `(now_ns / 1_000_000_000) as i64 - self.cfg.max_buckets as i64` and enforce `buckets.len() <= self.cfg.max_buckets`.
  - Return number of flows evicted in this call.
- In `flows(&self) -> Vec<Flow>`:
  - Clone `self.inner.flows.values().cloned()`, sort by `b.total_bytes().cmp(&a.total_bytes()).then_with(|| a.id.cmp(&b.id))`.
- In `buckets(&self) -> Vec<LiveBucket>`:
  - `self.buckets.values().cloned().collect()` (already oldest-first via `BTreeMap`).
- In `totals(&self) -> LiveTotals`:
  - Return `LiveTotals { packets: self.inner.packets, bytes: self.inner.bytes, active_flows: self.inner.flows.len(), evicted_flows: self.evicted_flows, retransmissions: self.inner.retransmissions }`.
- In `write_pcapng(path: &Path, ifaces: &[(String, u32, u32)], packets: &[LivePacket]) -> Result<u64, FmtError>`:
  - Build a `crate::capture::Meta` with `Kind::PcapNg` and one `crate::capture::Iface` per entry in `ifaces` (defaulting to one Ethernet interface `("any", 1, 262144)` if `ifaces` is empty), setting nanosecond timestamp resolution (`InterfaceTsResolution::from_u8(9)`) and interface name (`InterfaceDescriptionOption::IfName`).
  - Open `CapWriter::create(path, Kind::PcapNg, &meta, WriteOpts { keep_metadata: true })?`.
  - Write each `LivePacket` as a `crate::capture::Frame` (ensuring `iface` is clamped to valid interface index), finish writer, return count written.
  - Inspect `crates/formats-netcap/src/capture.rs` carefully for exact `CapWriter::write` / `CapWriter::finish` / `Meta` / `Iface` field names and method signatures so there are zero compile errors!

### 3. Write tests in `crates/formats-netcap/tests/live_pktap.rs`
Write comprehensive unit/integration tests covering:
1. `pktap_decodes_ethernet_ipv4_tcp_with_pid_and_comm`: build a synthetic 108-byte PKTAP header (`inner_dlt = 1`, `iface = "en0"`, `pid = 4242`, `comm = "curl"`) prepended to a real Ethernet + IPv4 + TCP SYN frame; assert `decode(DataLink::Unknown(258), ...)` yields `stack == ["pktap", "eth", "ipv4", "tcp"]`, `pid == Some(4242)`, `comm == Some("curl")`, correct IPs/ports, and shifted `ip_off`/`l4_off`.
2. `pktap_falls_back_to_effective_pid_and_rejects_truncated_or_nested`: verify `pid = -1, epid = 777, ecomm = "Safari"` extracts `Some(777)` / `Some("Safari")`; verify `< 108` bytes and nested `inner_dlt = 258` set `malformed.is_some()` without panicking.
3. `live_analysis_tracks_flows_with_pid_and_evicts_idle`: ingest PKTAP packets for 2 flows at `t = 10s` and `t = 400s`, call `evict(400s)` with `idle_flow_secs = 300`, assert flow 1 is evicted (`evicted_flows == 1`), flow 2 remains with its `pid`/`process`, and `buckets()` respects `max_buckets`.
4. `live_write_pcapng_roundtrips_through_read_capture`: call `LiveAnalysis::write_pcapng` to a `tempfile::tempdir()`, read the written pcapng back with `formats_netcap::capture::read_capture`, assert packet count, linktype, timestamps, and decoded IPs/ports match 100%.

## Acceptance criteria

- Zero `todo!()` remaining in `pktap.rs` or `live.rs`.
- Zero `unsafe` code.
- Zero warnings under `clippy --tests --no-deps -- -D warnings` (watch unused imports, needless clones, doc comments if missing).
- Existing `formats-netcap` file tests remain untouched and unaffected.
- Only the 3 OWNED files modified/created.
