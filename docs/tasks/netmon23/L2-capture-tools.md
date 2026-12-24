# Lane L2 — Engine capture subsystem (`pcap_dl`, existing-access, helper client, ring → pcapng) & `net_capture` / `net_flows`

> **Worker rules:**
> - **Do NOT run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or `npm`/`bun`.** Write clean, complete, warning-free Rust code and tests only; the integrator compiles and tests all lanes together.
> - **Edit or create ONLY your OWNED files.** Never edit `capture/mod.rs`, `tools/mod.rs`, `tools/status.rs`, `tools/tests.rs`, `Cargo.toml`, or any file owned by another lane.
> - **Do not ask questions.** Every design decision and JSON/string contract is frozen below.

## Goal

Implement Phase 2's engine-side live capture pipeline and tools in `crates/netmon`:
1. Dynamic runtime `libpcap` / `Npcap` loader (`pcap_dl.rs`) with **zero link-time dependency** so `t` always launches even when `libpcap`/`Npcap` is absent.
2. **Existing-access backend FIRST** (`existing.rs`): macOS BPF (`ChmodBPF`/`access_bpf`), Linux `CAP_NET_RAW`, Windows user-installed Npcap.
3. **`netcap-proto` helper client** (`client.rs`): connects to `theuth-netcapd` (macOS unix socket, Windows named pipe, Linux `--stdio` child) and implements `probe_helper()` for `net_status`.
4. **Bounded rotating ring buffer → pcapng artifact** (`ring.rs`) + `index.json` artifact lookup.
5. **`CaptureManager`** (`manager.rs`) coordinating up to `netcap_proto::MAX_CAPTURES` (4) concurrent captures, feeding `formats_netcap::live::LiveAnalysis` + `CaptureRing`, enforcing `duration_ms` and `max_bytes` stop limits.
6. **`net_capture`** (`tools/capture.rs`) and **`net_flows`** (`tools/flows.rs`) full tool implementations with json-render cards and unit tests (`capture/tests.rs`).

## OWNED files (create or edit ONLY these)

- `crates/netmon/src/capture/pcap_dl.rs`
- `crates/netmon/src/capture/existing.rs`
- `crates/netmon/src/capture/client.rs`
- `crates/netmon/src/capture/ring.rs`
- `crates/netmon/src/capture/manager.rs`
- `crates/netmon/src/capture/tests.rs`
- `crates/netmon/src/tools/capture.rs`
- `crates/netmon/src/tools/flows.rs`

## Files you may read

- `docs/design/251-netmon.md` (Part A C4–C5, C8; Part C P1, D2-1, D2-2, D2-4, D2-8, FC2)
- `crates/netmon/src/capture/mod.rs`
- `crates/netmon/src/types.rs`
- `crates/netmon/src/cards.rs`
- `crates/netmon/src/tools/mod.rs`
- `crates/netmon/src/tools/status.rs`
- `crates/netmon/src/tools/connections.rs` (for card/pagination/enrichment style)
- `crates/netmon/src/tools/usage.rs` (for window parsing / formatting style)
- `crates/netcap-proto/src/lib.rs`
- `crates/formats-netcap/src/live.rs`
- `crates/formats-netcap/src/filter.rs`
- `crates/formats-netcap/src/capture.rs`
- `crates/formats-netcap/src/analysis.rs`

## Frozen contract (DO NOT change public names, types, or literal strings)

All shared types and constants live in `crates/netmon/src/capture/mod.rs` (read it first).
Keep all public method signatures in `pcap_dl.rs`, `existing.rs`, `client.rs`, `ring.rs`, `manager.rs`, and keep `NetCaptureArgs`, `CaptureAction`, `Ring`, `NetCaptureTool`, `NetFlowsArgs`, `NetFlowsTool` intact in `tools/capture.rs` and `tools/flows.rs`.

### Exact literal strings & JSON shapes

1. `net_capture action=start` (success):
   ```json
   {
     "available": true,
     "action": "start",
     "capture_id": 1,
     "backend": "bpf",
     "iface": "en0",
     "pid_attribution": "socket_join",
     "snaplen": 262144,
     "started_at": 1735000000000,
     "card": { ... },
     "sources": ["capture:bpf"],
     "blind_spots": [...]
   }
   ```
2. `net_capture action=start` (unavailable — no existing access and helper not running):
   Call `super::unavailable("packet capture is not available on this machine", Some("Settings → Network → Enable packet capture (one admin prompt), or ask for `net_capture action=install_helper`"), json!({"action": "start", "helper": helper_state}))`.
3. `net_capture action=stop` (success):
   `{"available": true, "action": "stop", "capture_id": ..., "backend": ..., "iface": ..., "packets": ..., "bytes": ..., "drops": ..., "duration_ms": ..., "artifact_id": ..., "artifact_path": ..., "artifact_bytes": ..., "card": ..., "sources": [...], "blind_spots": [...]}`.
   When no matching capture is running, return `super::unavailable("no running capture matches capture_id", Some("call `net_capture action=status` to see active captures"), json!({"action": "stop"}))`.
4. `net_capture action=status`:
   `{"available": true, "action": "status", "helper": helper_state, "existing_access": Option<&str>, "captures": [CaptureRunningInfo], "card": ..., "sources": ["helper_probe"], "blind_spots": [...]}`.
5. `net_capture action=list`:
   On success: `{"available": true, "action": "list", "backend": backend, "interfaces": [Iface], "card": ..., "sources": [format!("capture:{backend}")], "blind_spots": []}`.
   On unavailable: `super::unavailable("cannot list capture interfaces without capture access", Some("Settings → Network → Enable packet capture (one admin prompt), or ask for `net_capture action=install_helper`"), json!({"action": "list", "helper": helper_state}))`.
6. `net_capture action=install_helper`:
   Write `<data_dir>/netmon/helper.json` with `{"desired": "enabled", "requested_at": <unix_ms>}`.
   Return `super::output(...)` with fields:
   `{"action": "install_helper", "helper": helper_state, "action_required": "open_settings_network", "settings_route": "/settings/machine", "wish_path": path_str}` and card `cards::card("Enable packet capture", vec![cards::alert(Tone::Info, "Enable packet capture", "Open Settings → Network → This machine and click Enable packet capture (one admin prompt). On macOS, approve theuth in System Settings → Login Items.")])`.
7. `net_capture action=uninstall_helper`:
   Write `<data_dir>/netmon/helper.json` with `{"desired": "disabled", "requested_at": <unix_ms>}`.
   Return `super::output(...)` with fields:
   `{"action": "uninstall_helper", "helper": helper_state, "action_required": "open_settings_network", "settings_route": "/settings/machine", "wish_path": path_str}` and card `cards::card("Remove capture helper", vec![cards::alert(Tone::Warning, "Remove capture helper", "Open Settings → Network → This machine and click Remove helper.")])`.
8. `net_flows`:
   - `source` = `"live"` → query active capture via `ctx.capture.live_flows(None)`.
   - `source` parses as `u32` → query active capture via `ctx.capture.live_flows(Some(id))`.
   - Otherwise → resolve via `ctx.capture.resolve_artifact(&a.source)` (checks `index.json` first, then literal existing file path) and read pcap/pcapng via `formats_netcap::capture::read_capture` + `formats_netcap::decode::decode` + `formats_netcap::analysis::Analysis` (or `LiveAnalysis`).
   - Apply optional `a.filter` using `formats_netcap::filter::parse` (if parse fails, return `ToolOutput::err(format!("net_flows: invalid filter: {e}"))` or clean error).
   - Default `group_by`: `["process", "host"]`. Supported fields: `process`, `host`, `domain`, `country`, `asn`, `service`, `proto`, `port`.
   - Default `metrics`: `["bytes", "packets", "flows"]`. Supported metrics: `bytes`, `packets`, `flows`, `duration`, `retrans`.
   - Enrich each flow's remote IP with `ctx.enrich.enrich(ip)` + `ctx.handle.as_ref().and_then(|h| h.dns_name(&ip))` + `crate::enrich::services::lookup(...)`.
   - When `group_by` has 3 stages (e.g. `["process", "host", "country"]`), build a `cards::sankey("Traffic flows", "KB", &nodes, &flows)` + `cards::attribution()` in the card! Always include `cards::attribution()` whenever `country` or `asn` is in `group_by`.
   - Structured JSON: `{"available": true, "source": a.source, "source_kind": "live"|"capture_id"|"file", "total_flows": usize, "rows": [...], "next_offset": Option<usize>, "series": [...], "card": ..., "sources": [...], "blind_spots": [...]}` (cap `rows` at 200).
   - When `source` is `"live"` or numeric `capture_id` and no matching capture is running:
     `super::unavailable("no active capture matches source", Some("start a capture with `net_capture action=start` or pass a pcap/pcapng artifact id or path"), json!({"source": a.source}))`.
   - When `source` is a file/artifact that cannot be found:
     `super::unavailable("capture source not found", Some("pass `live`, an active capture id, an artifact id from `net_capture action=stop`, or a readable pcap/pcapng file path"), json!({"source": a.source}))`.

## Step-by-step work

### 1. `pcap_dl.rs` — Dynamic libpcap/Npcap loader
- On `#[cfg(unix)]`: use `libc::dlopen` + `libc::dlsym` + `libc::dlclose`.
  - macOS candidate paths: `["/usr/lib/libpcap.A.dylib", "libpcap.dylib"]`.
  - Linux candidate paths: `["libpcap.so.1", "libpcap.so.0.8", "libpcap.so"]`.
- On `#[cfg(windows)]`: use `windows_sys::Win32::System::LibraryLoader::{LoadLibraryW, GetProcAddress, FreeLibrary}` loading `r"C:\Windows\System32\Npcap\wpcap.dll"` (and `"wpcap.dll"` fallback).
- On `#[cfg(target_os = "ios")]` or other targets: `PcapLib::load()` immediately returns `Err("libpcap is not available on this platform".into())`.
- Resolve C symbols: `pcap_findalldevs`, `pcap_freealldevs`, `pcap_create`, `pcap_set_snaplen`, `pcap_set_promisc`, `pcap_set_timeout`, `pcap_set_buffer_size`, `pcap_set_immediate_mode`, `pcap_activate`, `pcap_compile`, `pcap_setfilter`, `pcap_freecode`, `pcap_datalink`, `pcap_next_ex`, `pcap_stats`, `pcap_breakloop`, `pcap_close`, `pcap_geterr`.
- Define C-ABI `#[repr(C)]` structs carefully per target (`pcap_if_t`, `pcap_addr_t`, `pcap_pkthdr` — watch `timeval` field sizes: `tv_sec: libc::time_t`, `tv_usec: libc::suseconds_t` on Unix; `i32`/`i32` on Windows!, `bpf_program`, `pcap_stat`).
- In `open_live`: `pcap_create` → `pcap_set_snaplen(snaplen)` → `pcap_set_promisc(0)` → `pcap_set_timeout(150)` → `pcap_set_buffer_size(2_000_000)` → `pcap_set_immediate_mode(1)` → `pcap_activate` (if `< 0`, read `pcap_geterr`, close, return `Err`). If `bpf` is `Some(expr)` and non-empty: `pcap_compile(..., optimize=1, netmask=0xffffffff)` → `pcap_setfilter` → `pcap_freecode`.
- Guard `PcapHandle` `Drop` with `pcap_close` and `PcapLib` `Drop` with `dlclose`/`FreeLibrary` (keep an `Arc<LibHandle>` inside `PcapHandle` so the shared library stays loaded as long as any handle exists!). Make `PcapHandle: Send`.

### 2. `existing.rs` — Existing-access backend (first path)
- `probe_existing_access()`:
  - On `target_os = "ios"`: return `None`.
  - On `macos`: check `/dev/bpf0`..`/dev/bpf15` openability (`Ok` or `EBUSY` = 16 means BPF access is granted, e.g. ChmodBPF / `access_bpf`) AND `PcapLib::load().is_ok()` → `Some("bpf")`.
  - On `windows`: check `PcapLib::load().is_ok()` → `Some("npcap")`.
  - On `linux`: load `PcapLib` and check `list_ifaces().is_ok_and(|v| !v.is_empty())` AND test whether `/proc/self/status` `CapEff` has `CAP_NET_RAW` (bit 13, `0x2000`) or `geteuid() == 0` → `Some("libpcap")`.
- `pick_default_iface(ifaces: &[Iface])`:
  - Prefer first interface that is `up`, not loopback (`name != "lo"`, `name != "lo0"`), has at least one non-link-local IPv4/IPv6 addr; prefer `en0`/`eth0`/`wlan0` if present; fall back to first `up` interface, then first interface.

### 3. `client.rs` — `theuth-netcapd` client
- On macOS: connect `std::os::unix::net::UnixStream::connect(MACOS_SOCKET_PATH)` with 2 s read/write timeout for `hello`.
- On Linux: spawn `Command::new(LINUX_HELPER_PATH).arg("--stdio").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())`.
- On Windows: open `WINDOWS_PIPE_PATH` (`std::fs::OpenOptions::new().read(true).write(true).open(WINDOWS_PIPE_PATH)`).
- Perform `Op::Hello { proto: PROTO_VERSION, client: format!("netmon {}", env!("CARGO_PKG_VERSION")) }` handshake using `netcap_proto::{write_message, read_message}`.
- `probe_helper(data_dir)`:
  - Try `HelperClient::connect()`:
    - If `Ok((_, hello))` and `hello.proto == PROTO_VERSION` → `HelperState::Running`.
    - If `Err` indicates protocol mismatch → `HelperState::Outdated`.
  - If connect failed:
    - On macOS: if `MACOS_SOCKET_PATH` exists → `HelperState::Enabled`; else if `<data_dir>/netmon/helper.json` has `"desired": "enabled"` → `HelperState::RequiresApproval`; else `HelperState::NotInstalled`.
    - On Linux: if `LINUX_HELPER_PATH` exists → `HelperState::Enabled`; else `HelperState::NotInstalled`.
    - On Windows: if `Path::new(WINDOWS_PIPE_PATH).exists()` → `HelperState::Enabled`; else `HelperState::NotInstalled`.

### 4. `ring.rs` — Ring buffer → pcapng artifact
- Store rotating files `ring-0000.pcapng`, `ring-0001.pcapng`, … inside `capture_dir` using `formats_netcap::live::LiveAnalysis::write_pcapng` (flush per-file packet chunk when `current_bytes >= max_file_bytes` or on `finalize_to_pcapng`, keeping at most `max_files` files on disk by deleting oldest `ring-NNNN.pcapng` files).
- On `finalize_to_pcapng(dest_path)`: flush current chunk, read packets in chronological order across surviving ring files via `formats_netcap::capture::read_capture`, write combined pcapng to `dest_path` (create parent dirs), remove `capture_dir`, return `(packets_saved, file_size_bytes)`.
- `record_saved_capture` & `lookup_saved_capture`: atomic write (temp + rename) of JSON array of `SavedCaptureRecord` (capped at newest 200 records) in `<data_dir>/netmon/captures/index.json`.

### 5. `manager.rs` — `CaptureManager`
- Hold `inner: Mutex<ManagerState>` with `next_id: u32` (starts at 1) and `active: HashMap<u32, ActiveCapture>`.
- Enforce `active.len() < netcap_proto::MAX_CAPTURES` (4).
- Backend selection in `start(req)`:
  1. If `req.want_pid` and `HelperClient::connect()` succeeds with a backend supporting `PidMode::PerPacket` (e.g. macOS `pktap`) → use helper (`PidAttribution::PerPacket`).
  2. Else try existing-access `PcapLib::load()` (`open_live`) FIRST → `PidAttribution::SocketJoin` (engine can join against `NetmonHandle::sockets()`).
  3. Else try `HelperClient::connect()` (any packet backend) → `PidAttribution::from_mode(...)`.
  4. Else return `Err("packet capture is not available on this machine".into())`.
- Spawn a dedicated `std::thread::Builder::new().name(format!("netmon-cap-{id}"))` reader thread per capture that:
  - Reads packets from `PcapHandle` or `HelperClient`, updates `Arc<Mutex<LiveAnalysis>>`, pushes into `CaptureRing`, increments atomic counters (`packets`, `bytes`, `drops`).
  - Stops automatically when `stop_flag` is set, OR when `duration_ms` elapses, OR when `max_bytes` is reached.
- `stop(capture_id)`:
  - If `capture_id` is `None`: if `active.len() == 1`, stop that one; if `active.len() > 1`, return `Err("multiple captures are running; specify capture_id".into())`; if empty, return `Err("no running capture".into())`.
  - Set `stop_flag`, call `breakloop` (for pcap) or `Op::Stop` (for helper), join thread, finalize ring into `<artifacts_root>/netmon/<session_id>/<slug>.pcapng`, record in `index.json`, return `CaptureStopInfo`.
- `write_helper_wish(desired)`:
  - Create `<data_dir>/netmon`, atomically write `helper.json` with `{"desired": desired, "requested_at": now_ms}`.

### 6. `tools/capture.rs` & `tools/flows.rs`
- Replace `super::not_implemented(Self::NAME)` in both tools with full implementations matching the exact JSON shapes above.
- Keep `NetCaptureTool::risk_for` (`Destructive` for `InstallHelper`/`UninstallHelper`, `Mutating` otherwise) and `human_only_for` unchanged.
- In `tools/capture.rs`, parse `a.duration` using `super::window_ms` (converted to `u64`), pass `cx.session.to_string()` and `cx.resources.dir("artifacts")` into `CaptureStartReq`.
- Build clean json-render cards (`cards::card`, `cards::metric_grid`, `cards::table`, `cards::sankey`, `cards::alert`, `cards::attribution`) that validate against `surface::parse`.

### 7. Tests in `crates/netmon/src/capture/tests.rs`
Write thorough offline/deterministic tests (never requiring root or live NIC traffic):
1. `ring_rotates_and_finalizes_to_valid_pcapng`: push packets exceeding `max_file_bytes` across > `max_files` rotations, assert old ring files are deleted, `finalize_to_pcapng` produces a readable pcapng with surviving packets, and temporary capture dir is deleted.
2. `saved_capture_index_roundtrip_and_resolve`: `record_saved_capture` + `lookup_saved_capture` + `CaptureManager::resolve_artifact`.
3. `pick_default_iface_prefers_up_non_loopback`: verify `lo0` is skipped in favor of `en0` with IPv4 addr.
4. `net_capture_helper_wish_and_status_card_validates`: invoke `NetCaptureTool` with `status`, `install_helper`, `uninstall_helper`; verify `helper.json` content, exact JSON fields, and `surface::parse(&card)`.
5. `net_flows_reads_pcapng_file_groups_and_builds_sankey`: write a synthetic pcapng via `LiveAnalysis::write_pcapng` with 2 flows (DNS + TLS), invoke `NetFlowsTool` with `source = path`, `group_by = ["process", "host", "country"]`, verify rows, DB-IP attribution, and `surface::parse(&card)`.
6. `net_flows_live_without_active_capture_returns_unavailable`: invoke `NetFlowsTool` with `source = "live"` when no capture is running; verify `available: false`, `reason == "no active capture matches source"`.
7. `helper_client_speaks_netcap_proto_over_unix_socket`: (unix-only test) spin up a mock `UnixListener` serving `netcap_proto::Op::Hello` / `ListIfaces` / `Status` in a temp dir, verify framing roundtrip (helper client framing helper tested directly).

## Acceptance criteria

- Zero `todo!()` remaining in any owned file.
- Zero link-time dependency on `libpcap` or `wpcap.dll` (100% dynamic `dlopen`/`LoadLibraryW`).
- Every card validates with `surface::parse`.
- Only the 8 OWNED files are modified/created.
