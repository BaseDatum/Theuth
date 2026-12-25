# Integration & Verification Guide — Netmon Phases 2 & 3 (macOS Machine 333)

This guide is for the integrator (Opus) merging lanes `L1-formats-live` through `L5-network-deck` onto the integration branch and landing on `main`.

## 0. Build rules on macOS machine 333

- **One cargo build at a time machine-wide**; cap parallelism (`CARGO_BUILD_JOBS=4`) and keep a clean target dir.
- **No `timeout` binary on macOS**: use `perl -e 'alarm 120; exec @ARGV' -- <cmd>` when bounding long-running commands.
- Merge order (zero expected conflicts — owned files are strictly disjoint, shared files were pre-wired in the contract commit):
  1. `L1-formats-live` (`formats-netcap`)
  2. `L2-capture-tools` (`netmon` capture + `net_capture` / `net_flows`)
  3. `L3-netcapd-helper` (`theuth-netcapd` + `desktop` netcap + `NetcapSection.tsx`)
  4. `L4-watch-sensor` (`netmon` watch + `net_watch` + `net_watch.py`)
  5. `L5-network-deck` (`decks` `network` template + `world-map.html`)

## 1. Compile & test gates (exact commands)

Run these in order after merging all 5 lanes:

```bash
# 1. Phase 2 — formats-netcap (PKTAP decode + LiveAnalysis + pcapng roundtrip)
CARGO_BUILD_JOBS=4 cargo test -p formats-netcap
CARGO_BUILD_JOBS=4 cargo clippy -p formats-netcap --tests --no-deps -- -D warnings

# 2. Phase 2 — netcap-proto + theuth-netcapd (framing, LOCAL_PEERCRED auth, macOS backend)
CARGO_BUILD_JOBS=4 cargo test -p netcap-proto -p theuth-netcapd
CARGO_BUILD_JOBS=4 cargo clippy -p netcap-proto -p theuth-netcapd --tests --no-deps -- -D warnings

# 3. Phase 2 & 3 — netmon (existing-access pcap, helper client, ring->pcapng, net_capture, net_flows, watch rules, net_watch)
CARGO_BUILD_JOBS=4 cargo test -p netmon
CARGO_BUILD_JOBS=4 cargo clippy -p netmon --tests --no-deps -- -D warnings

# 4. Phase 3 — net_watch.py Monty sensor (Python unittest + Rust sensor runtime)
python3 -m unittest discover -s assets/sensors/tests -v
CARGO_BUILD_JOBS=4 cargo test -p agent sensor

# 5. Phase 3 — built-in `network` Deck template + world map + mesh sources
CARGO_BUILD_JOBS=4 cargo test -p decks network
CARGO_BUILD_JOBS=4 cargo clippy -p decks --tests --no-deps -- -D warnings

# 6. Full engine binary + desktop crate + iOS compile-out check
CARGO_BUILD_JOBS=4 cargo check -p theuth --bin t
CARGO_BUILD_JOBS=4 cargo check -p theuth-desktop
CARGO_BUILD_JOBS=4 cargo check -p netmon --target aarch64-apple-ios

# 7. Cross-target compile check for Windows (if cargo-xwin is installed on 333)
# cargo xwin check --target x86_64-pc-windows-msvc -p netmon -p theuth-netcapd

# 8. Desktop UI typecheck + unit tests (NetcapSection + DecksList + Network settings)
(cd crates/desktop/ui && bun run check && bun run test -- NetcapSection Network DecksList)

# 9. macOS plist syntax check
plutil -lint crates/desktop/netcapd/com.basedatum.theuth.netcapd.plist
```

## 2. Live end-to-end demonstration on macOS machine 333

Machine 333 has ChmodBPF (`access_bpf`) granted to the user on `/dev/bpf*`, so the existing-access backend works **without** installing the privileged helper, and `theuth-netcapd` can be verified standalone over a user-owned temp unix socket.

### Demo A — `net_status` + existing-access `net_capture` → pcapng artifact → `net_flows`

```bash
# 1. Check status (shows capture tier available via BPF / helper state not_installed)
cargo run -p netmon --example netmon-probe -- net_status '{}'

# 2. List capturable interfaces via dynamic libpcap.A.dylib (existing-access path)
cargo run -p netmon --example netmon-probe -- net_capture '{"action":"list"}'
```

Expected output for `net_capture action=list`:
- `available: true`, `backend: "bpf"`, `interfaces` includes `en0` (`up: true`) and `lo0`, `sources: ["capture:bpf"]`.

Live capture + artifact demo (run via a short Rust integration probe or live `t` session because `netmon-probe` is one-shot per invocation):
- In a running `t` engine session (or a `net_capture` + `net_flows` test with a real 2-second capture on `en0` while running `curl -sI https://example.com >/dev/null`):
  1. `net_capture {"action":"start","iface":"auto","duration":"5s","want_pid":false,"name":"smoke-333"}`
     - Expected: `{"available":true,"action":"start","capture_id":1,"backend":"bpf","iface":"en0","pid_attribution":"socket_join","snaplen":262144,...}`
  2. `net_flows {"source":"live","group_by":["process","host","country"]}`
     - Expected: `{"available":true,"source":"live","source_kind":"live","total_flows":>=1,"rows":[...],"card":{"root":"card",...}}` with `Sankey` element and `"IP geolocation by DB-IP.com"`.
  3. `net_capture {"action":"stop","capture_id":1}`
     - Expected: `{"available":true,"action":"stop","capture_id":1,"packets":>=1,"artifact_id":"netcap-1-...","artifact_path":".../artifacts/netmon/.../smoke-333.pcapng","artifact_bytes":>0,...}`
  4. Verify saved pcapng opens in BOTH `net_flows` and `file_inspect`:
     - `net_flows {"source":"<artifact_id>","filter":"tcp || dns"}` → returns grouped flows from the saved pcapng.
     - Temporary ring directory `<data_dir>/netmon/captures/cap-1/` is deleted after `stop`.

### Demo B — `theuth-netcapd` unix socket & `LOCAL_PEERCRED` auth

```bash
# Start helper on a temporary user socket permitting current uid
UID_NOW="$(id -u)"
SOCK="/tmp/theuth-netcapd-smoke.sock"
rm -f "$SOCK"
target/debug/theuth-netcapd --socket "$SOCK" --allow-uid "$UID_NOW" &
HELPER_PID=$!
sleep 0.5
# Send netcap-proto Hello + ListIfaces + Status (or run the netmon client test against $SOCK)
# Kill cleanly afterwards:
kill "$HELPER_PID" 2>/dev/null || true
rm -f "$SOCK"
```

Expected:
- Peer with matching UID receives `Hello { proto: 1, os: "macos", backends: [{name: "pktap", pid: "per_packet"}, {name: "bpf", pid: "none"}] }`.
- Peer with non-matching UID is refused with `AuthError::Denied` before any message is read.

### Demo C — `net_watch` + `watch.json` + `net_watch.py` sensor

```bash
# 1. Arm a rule (writes <data_dir>/netmon/watch.json and returns a routine_draft)
cargo run -p netmon --example netmon-probe -- net_watch '{
  "action": "arm",
  "rule": {
    "name": "watch-feodo",
    "kind": "list_hit",
    "params": {"lists": ["feodo"]},
    "min_severity": "medium",
    "learning_days": 0
  }
}'
```

Expected output:
- `available: true`, `action: "arm"`, `rules_count: 1`, `routine_draft.when == "net_watch.py rule=watch-feodo min_severity=medium"`.
- `<data_dir>/netmon/watch.json` exists with `"version": 1`.
- When an event fires (verified in `actor_tick_evaluates_watch_rules_and_writes_watch_json` and `test_net_watch.py`), `net_watch.py` returns `fire: True` with `payload` starting `subject=net/watch-feodo events=list_hit count=1` and updates `state.last_id` so the next poll returns `fire: False`.

### Demo D — Built-in `network` Deck template & World Map

- Call `deck_create(template="network")` (via RPC or UI *Decks → From template → Network monitor*):
  - Creates 7 sections: `Overview`, `Bandwidth`, `World Map`, `Traffic Flows`, `Active Connections`, `DNS & Findings`, `Controls & Mesh Sources`.
  - `World Map` renders the embedded Natural Earth 110m map offline under strict CSP (`connect-src 'none'`, zero network requests in DevTools Network tab) with `IP geolocation by DB-IP.com`.
  - Approving script rev 1 starts 5 s live updates populating all 7 sections; `set_engines` action adds a paired mesh engine (e.g. `["local", "<peer>"]`).

## 3. Known risks & watchpoints for the integrator

1. **Darwin `struct pktap_header` offsets (`L1`)**:
   - Apple's `net/pktap.h` has `pth_length` (`0..4`), `pth_type_next` (`4..8`), `pth_dlt` (`8..12`), `pth_ifname` (`12..36`, 24 bytes), `pth_flags` (`36..40`), `pth_protocol_family` (`40..44`), `pth_frame_pre_length` (`44..48`), `pth_frame_post_length` (`48..52`), `pth_pid` (`52..56`), `pth_comm` (`56..76`, 20 bytes), `pth_svc` (`76..80`), `pth_flowid` (`80..84` — or in newer SDKs `pth_epid` at `84..88`, `pth_ecomm` at `88..108`, total 108 bytes). **Verify against the local macOS SDK header** (`/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include/net/pktap.h` or `xcrun --show-sdk-path`) if available on 333, and if `pth_comm` is 20 bytes vs `MAXCOMLEN+1` (17 bytes + padding), adjust `pktap.rs` offsets to match the live `tcpdump -i pktap,en0 -w /tmp/sample.pcapng -c 5` capture on 333!
2. **Dynamic `libpcap` `struct pcap_pkthdr` layout on 64-bit macOS vs Linux vs Windows (`L2`, `L3`)**:
   - On 64-bit macOS (arm64): `struct timeval { tv_sec: i64 (8 bytes), tv_usec: i32 (4 bytes), _pad: i32 (4 bytes) }` → `pcap_pkthdr` is 24 bytes (`caplen` at offset 16, `len` at offset 20). Notice `suseconds_t` on macOS is `i32` (4 bytes + 4 bytes struct padding), whereas on 64-bit Linux `suseconds_t` is `i64` (8 bytes, no padding — still 24 bytes total, `caplen` at 16, `len` at 20!). On Windows (Npcap): `tv_sec: i32`, `tv_usec: i32` → `pcap_pkthdr` is 16 bytes (`caplen` at 8, `len` at 12). Double-check both `crates/netmon/src/capture/pcap_dl.rs` and `crates/netcapd/src/pcap_sys.rs` use `libc::timeval` on Unix and `[i32; 2]` on Windows!
3. **`SMAppService.daemon` requires a signed `.app` bundle (`L3`)**:
   - Running `cargo tauri dev` (unbundled binary) cannot register a `LaunchDaemons` plist with `SMAppService` — `macos::status()` MUST return `unavailable` cleanly in unbundled dev runs. Full `SMAppService` approval is tested on a packaged `theuth.app` from `./scripts/package-macos.sh`.
4. **`crates/agent/src/sensor/bridge.rs` `/netmon` mount when `<data_dir>/netmon` does not exist yet**:
   - In `bridge.rs`, `/netmon` is mounted only when `data_dir.join("netmon").is_dir()`, and `Bridge::rooted()` canonicalizes `<data_dir>/netmon`. Before any rule is armed, `read_file("/netmon/watch.json", None, False)` returns an error which `net_watch.py` catches cleanly (`fire: False`). Verify `crates/agent` sensor tests still pass 100% without regression.
5. **Existing `crates/netmon/src/tools/tests.rs` & `status.rs` tests**:
   - `tools/tests.rs` was updated in the contract commit to expect Phase 2–3 tools to return real results (not `"not implemented yet"`). After merging L2 and L4, verify `core_and_phase23_tools_answer_with_sources` passes cleanly on macOS!
6. **Deck `network_script` Monty type-check (`L5`)**:
   - Run `deck_script_check` (or a unit test calling the Deck runtime's `check_script`) on `network_script(...)` to verify zero Monty type errors and clean dry-run execution with stubbed `net_*` tools.
7. **Antimeridian polygon wrap in `world-map.html` (`L5`)**:
   - Visually inspect `World Map` in a real Deck pane to confirm Fiji (`id: "242"`) and Chukotka/Russia (`id: "643"`) do not draw horizontal lines across the SVG canvas when crossing ±180° longitude.

---

## Integration result (2026-12-24)

Integrator: omp Opus 5.5, worktree `theuth-integ-1224`, on top of bd/main e1ba7af5e (imsg), machine 333 (macOS 26 arm64, user in
`access_bpf`, no passwordless sudo). Merged `plan-netmon23` ae8fd5fcc, then `netmon23-l1` 610e57a55, `-l2` 558b419a3, `-l3` 311b15ced,
`-l4` 18d21501c, `-l5` bade8052c (clean merges, no `todo!()` left; the stale "Frozen contract" module notes are gone).

### Bugs found and fixed during integration

- **PKTAP never decoded (L1)**: pcap-file 3 maps link type 258 to `DataLink::PKTAP`, not `DataLink::Unknown(258)`, so
  `decode.rs`'s `Unknown(DLT_PKTAP)` arms never matched and real PKTAP frames lost their pid/comm. The arms now match `DataLink::PKTAP`. The tests that built
  `DataLink::Unknown(258)` by hand (a value pcap-file never produces) now use `DataLink::from(DLT_PKTAP)`, and the roundtrip expects `PKTAP`.
- **Saved `.pcapng` unreadable by macOS tools (L2/formats)**: with no source section, `CapWriter` fell back to pcap-file's default
  big-endian SHB. Legal, but Apple's `tcpdump` (libpcap 1.10.1) read 0 packets from it. It now writes host byte order (like the pcap path).
  The live roundtrip test asserts the byte-order magic. After the fix, `tcpdump -r` reads all 2732 packets of a live artifact.
- **`iface: auto` captured the wrong NIC (L2)**: it preferred the name `en0`, but on 333 the default route is Ethernet `en14` (Wi-Fi `en0` is
  also up), so a capture saw only multicast. `pick_default_iface` now picks the interface holding the default route's local address
  (a connected UDP socket, which sends nothing) and falls back to the name heuristics. New test
  `pick_default_iface_follows_the_default_route_over_name_preference`.
- **Network deck script crashed under Monty (L5)**: `del bw_series_map[name]` / `del caps[eng]` (Monty's parser has no `del`) raised
  `NotImplementedError` on the first real collect, found by `deck_script_check`. Both are now `.pop(key, None)`. The portability test rejects `del`,
  and the deck test runs the real `ScriptCheckMsg` dry run (with `--features inproc-monty`, like the frontpage tests).
- **desktop did not compile (L3)**: `netcap::` commands were added to the handler list but not to the inner `mod desktop` imports.
- **Windows netcapd did not compile (L3)**: `ConnectNamedPipe` needs windows-sys `Win32_System_IO`; the feature is enabled now. The pipe stays
  synchronous (null `OVERLAPPED`). Verified with `cargo xwin check/clippy --target x86_64-pc-windows-msvc -p theuth-netcapd`.
- L2's hand-declared kernel32 `LoadLibraryW/GetProcAddress/FreeLibrary` are replaced by windows-sys `Win32_System_LibraryLoader` (as
  netcapd already does). `pcap_pkthdr` ABI pinned by compile-time asserts in `netmon/src/capture/pcap_dl.rs` and `netcapd/src/pcap_sys.rs`:
  24 bytes with `caplen` at 16 on 64-bit Unix (macOS `timeval` = i64 + i32 + 4 padding), 16 bytes with `caplen` at 8 on Windows (Npcap).
- Tests that disagreed with main: `agent::sensor::tests::install_builtins_fresh_update_user_edited` now lists `net_watch.py`
  (L4 added it to `BUILTINS`); the network deck test now expects `script_ref.mode == None` while rev 1 is only pending
  (`build_detail` derives `mode` from the active script; the pending rev's `ScriptMode::Hybrid` is still asserted).
- Clippy `-D warnings`: collapsible ifs (netcapd macOS + Windows, desktop), the dead `not_implemented`, `chunks_exact` → `as_chunks`, a redundant cast, a unit-struct `default()`.
- New desktop test `netcap::macos::tests::unbundled_run_reports_unavailable_without_touching_smappservice`.

### `pktap_header` layout

`net/pktap.h` is not in any installed SDK (it is private to xnu; `xcrun --show-sdk-path` → no file), so the layout was checked against xnu's
struct and libpcap's public `pktap_header`. `pth_ifname[24]` is at 12, `pth_pid` at 52, `pth_comm[MAXCOMLEN+1 = 17]` at 56 padded to 76
(libpcap reads it as `pkt_cmdname[20]`), `pth_svc` at 76, `pth_epid` at 84, `pth_ecomm` at 88 padded to 108. L1's offsets match; the doc comment now
gives the real field sizes. **A real PKTAP capture needs root** (`tcpdump -i pktap,en0` → `SIOCIFCREATE: Operation not permitted`), which is
the helper's job and is owed by the owner (below).

### Checks

| Check | Result |
|---|---|
| `cargo test -p formats-netcap` | 2 + 5 + 10 passed |
| `cargo test -p netcap-proto -p theuth-netcapd` | 6 + 4 + 1 passed |
| `cargo test -p netmon` | 138 passed, 2 ignored |
| `python3 -m unittest discover -s assets/sensors/tests` | 67 OK (includes `test_net_watch`) |
| `cargo test -p agent --lib sensor` | 17 passed |
| `cargo test -p agent --lib` | 2114 passed, 1 failed: the pre-existing date bomb `acp_child::tests::agy_acp_reuses_live_session_for_usage_only_when_advertised`, untouched here |
| `cargo test -p decks` / `--features inproc-monty network` | 45 / 5 passed |
| `cargo test -p desktop --lib netcap` | 1 passed |
| `cargo test -p formats-tools` | 6 passed |
| `cargo clippy --tests --no-deps -D warnings` on formats-netcap, netcap-proto, theuth-netcapd, netmon, decks (± inproc-monty), agent, desktop | clean |
| `cargo xwin check` + `clippy -D warnings --target x86_64-pc-windows-msvc -p theuth-netcapd` | clean |
| `cargo xwin check -p netmon` (Windows) | **blocked**: a transitive dependency (`rav1d` via `tools` → `imagecodecs-modern`) needs `nasm`, which is not installed on 333 |
| `cargo check -p theuth --bin t`, `cargo check -p netmon --target aarch64-apple-ios`, `just check-ios` | ok |
| wire tests `wire_exposure` + `wire_schema_snapshot` | 4 + 1 passed; no fixture change (netmon adds no RPC/wire types) |
| `bun run check` | 0 errors |
| vitest NetcapSection + Network | 2 files, 64 passed |
| vitest whole desktop UI | 964/966 files, 7775/7777. The failures are `PluginSurface json-render` (also fails on bd/main) and `rpc/capabilities.test.ts` (a timeout under the concurrent build; 3/3 passed alone) |
| `plutil -lint com.basedatum.theuth.netcapd.plist` | OK |

### Live demonstration (isolated engine `--data-dir /tmp/netmon-demo-*`, RPC 127.0.0.1:47671, tools through `netmon_call`)

**A. Capture → pcapng → flows**
- `net_status`: `capture: available via BPF access you already have (ChmodBPF / access_bpf)`, `process_per_packet: missing via the helper
  (not installed)`, DB-IP country/ASN 2026-12 loaded, feodo list on.
- `net_capture {"action":"list"}` → `available: true, backend: bpf, sources: [capture:bpf]`, 29 interfaces (`en14`, `en0`, … up).
- `net_capture {"action":"start","iface":"auto","duration":"60s","want_pid":true,"name":"smoke-333"}` →
  `{available: true, capture_id: 1, backend: bpf, iface: en14, pid_attribution: socket_join, snaplen: 262144}`.
- During curl to example.com / models.dev / github.com / wikipedia.org, `net_flows {"source":"live","group_by":["process","host","country"]}` →
  `total_flows: 129`, with rows such as `models.dev US 2.88 MB`, `github.com CH`, `www.wikipedia.org NL`, `antigravity → 172.217.113.4 US`,
  `t → 160.79.104.10 US`, `WinBox → 192.168.8.1 private`. The card has a `Sankey` and "IP geolocation by DB-IP.com".
- `net_capture {"action":"status"}` lists the active capture (name, iface en14, packets, bytes, drops 0).
- `net_capture {"action":"stop","capture_id":1}` → `packets: 5227, artifact_id: netcap-1-…, artifact_path: …/artifacts/netmon/<session>/smoke-333.pcapng,
  artifact_bytes: 6767132`. The ring dir `netmon/captures/cap-1/` was removed, and a stale `cap-2/` left by a killed engine was cleaned up too.
- `net_flows {"source":"netcap-1-…","filter":"tcp || dns"}` → `source_kind: file, total_flows: 132`. `file` says `pcapng capture file`,
  and after the byte-order fix `tcpdump -r` reads every packet (2732/2732 on the re-run artifact).

**B. `theuth-netcapd` on a user socket**: `--socket /tmp/integ1224/netcapd.sock --allow-uid 501` →
`hello → {ok: true, result: {proto: 1, os: "macos", version: "2.50.4", backends: [{name: pktap, pid: per_packet}, {name: bpf, pid: none}]}}`,
`list_ifaces` → the real interfaces with addresses, `status → {captures: []}`. With `--allow-uid 777` the connection is closed before
any message, and the helper logs `peer refused: uid 501 is not permitted`.

**C. Watch rules**: `net_watch arm watch-feodo (list_hit, medium)` → `rules_count: 1`,
`routine_draft.when == "net_watch.py rule=watch-feodo min_severity=medium"`, `netmon/watch.json` `version: 1`. A `new_process_online` rule
fired on real traffic: `[medium] new-proc: New process online: trustd`, written to `watch.json` with a ULID id. Running `net_watch.py`
on that file (with `read_file` mapped to `<data_dir>/netmon`, the same mount the sensor bridge provides): poll 1 `fire: True`, payload
`subject=net/new-proc events=new_process_online count=1 …`, `state.last_id` advanced; poll 2 `fire: False`; the feodo rule `events=none`.

**D. Network deck**: `deck_create(template="network")` → 7 sections (Overview, Bandwidth, World Map, Traffic Flows, Active Connections,
DNS & Findings, Controls & Mesh Sources) with a pending hybrid 5 s rev 1. `deck_script_check` → `ok: true`, no type errors, every section
`bound` (each json_render `data_key` carries a full spec; the map takes live frames; controls binds `$deck_data`), and the frame has all 7 keys.
After `deck_script_approve` and `run_once`: snapshot stored, `consecutive_failures: 0`, `bind_report` all `bound`. In the deck UI (Vite + headless
Chromium): Overview 754 KB/s down, 739 KB/s up, 193 connections, 13 processes; Bandwidth top-5 chart; Traffic Flows Sankey; World Map with
"6 countries · 174 flows · 174 KB" and arcs from the US to Europe. **No antimeridian wrap lines** (Chukotka, Fiji and Antarctica draw cleanly; rings
break their path on >180° jumps). The iframe is `sandbox="allow-scripts"` with the host CSP `default-src 'none'; connect-src 'none'; …`, and a
full reload makes **zero** external requests.

**Helper install (SMAppService)**: in the browser build, Settings › Network › "Packet capture helper … Unavailable"; in a dev/test binary,
`macos::status()` and `install()` return `unavailable` ("requires the signed macOS app bundle") without touching SMAppService (unit test).

### Owed by the owner

1. Package and sign `theuth.app` (`scripts/package-macos.sh` embeds `theuth-netcapd` and `Contents/Library/LaunchDaemons/com.basedatum.theuth.netcapd.plist`),
   then Settings → Network → Enable packet capture and approve the daemon in System Settings → General → Login Items & Extensions.
2. With the helper running, capture once on `pktap` (`net_capture start` with `want_pid: true`) to confirm per-packet pid/comm on real
   PKTAP frames. That is the one live check of the PKTAP offsets that needs root.
3. Windows: `cargo xwin check -p netmon` needs `nasm` on the build host (for `rav1d`). Known Windows limits per L3: the netcapd named
   pipe is synchronous (one client at a time), and `pktmon.exe` streams no L2 frames.
