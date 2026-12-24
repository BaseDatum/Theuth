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
