# 251 — Netmon: Sniffnet-class network monitoring as native theuth tools and display layers

Status: **approved by the owner 2026-12-17 16:10–16:39, building** (integration branch `th/netmon`, lead `netmon-lead`).
Owner's ask: *"I want basically everything sniffnet can do as native tools and display layers in theuth so you can just ask the agent to check what is this app connecting to, anything fishy with my dns queries, etc."*

This document has two parts:
- **Part A** (this part) — the owner's rulings, the amendments they make to the research design, the lanes with file ownership, and the **CONTRACT** every lane builds against. **Part A overrides Part B wherever they differ.**
- **Part B** — the research design of 2026-12-17 (Sniffnet inventory with evidence, per-OS backends, tools, display layers, watchers, permissions, geo data, privacy, crates, phase plan, open questions, sources), kept verbatim below.

---

# Part A — Rulings, lanes and contract

## A1. Owner rulings (2026-12-17, override Part B)

1. **Scope: phases 1–3, everything** — the no-capture tools, live capture through the helper, the network deck/pane and inline cards, and watchers. (Part B §3.10 phase 4 — eBPF per-PID, IPFIX, iOS imports — stays optional and is not part of this build, except where a phase-1–3 lane gets it for free.)
2. **Windows capture default: pktmon** (in-box) with **ETW** (Microsoft-Windows-DNS-Client, Microsoft-Windows-Kernel-Network) through the helper service; **Npcap used automatically** when the user already has it installed; **WinDivert opt-in**. **Never bundle Npcap.**
3. **Geo/ASN: DB-IP Lite Country + ASN downloaded on first use** (CC BY 4.0) into `<data_dir>/netmon/geo/`, refreshed monthly, **attribution shown in the UI** (tool cards that show a country/ASN carry "IP geolocation by DB-IP.com", and Settings → Network shows it). Users may add their own **GeoLite2 licence key** (vault secret) to use GeoLite2 instead. **Nothing bundled.**
4. **Privileged helper: yes.** A small opt-in **`theuth-netcapd`** per OS — macOS `SMAppService.daemon`, Windows service, Linux setcap'd binary — installed with **one admin prompt** from Settings or from the first capture request. It **only captures and streams frames** (and, on Windows, ETW records) to the unprivileged engine over a **local authenticated channel**; all parsing stays in the engine; **`t` itself is never elevated or setcap'd**. macOS: the daemon is signed and embedded in the app bundle exactly as the release signs the app (`.github/workflows/release.yml` + the macOS packaging/notarize scripts get the helper added; code only, no release run). Windows: the service is installed by whichever installer/desktop path theuth uses (NSIS `currentUser` today → an elevated one-shot step).
5. **Alerts: routine sensor only.** A bundled **`net_watch.py`** sensor for routines the user arms (new destination, threshold, threat-list hit, DNS finding). **No new native `Net` Attention kind** (Part B §3.5's `AttentionKind::Net` and `notify: inbox` are struck). Alerts reach the user through the routine's normal delivery.
6. **House rules:** everything local, **no telemetry, no upload**. whois/RDAP only when explicitly asked (`whois: true`) and the result is labelled as having sent the target out. Threat lists: only licence-compatible ones (Part B §2.5 table), downloaded and cached under `<data_dir>/netmon/lists/`, each shown with source, licence and attribution; keyed lists (URLhaus/ThreatFox) only with the user's own key via `secret_request`.

Measured since Part B: **`Pktmonapi.dll` exists on P50 (Windows 11, build 10.0.26200)** — `Test-Path $env:SystemRoot\System32\Pktmonapi.dll` → `True` (2026-12-17 16:41). Windows 10 builds remain unverified (Part B §4.1); the backend must fall back to `pktmon.exe` when the DLL is absent.

## A2. Amendments to Part B

- §0 D5, §3.2 diagram, §3.5 "Delivery", §3.10 L12: drop `AttentionKind::Net` and the Attention source. `net_watch` `notify` is removed; arming a rule optionally drafts a routine (`routine_draft`) whose `when:` is `net_watch.py rule=<name>`.
- §3.3 tool table: `net_watch` has no `notify` parameter (see C6). `net_import` (iOS App Privacy Report, `.etl`, IPFIX) is phase-4 optional; pcap/pcapng import is covered by `net_flows source=<path>`.
- §3.6: "installation runs through the normal approval path" stands; the install is performed by the desktop app (Settings → Network → *Enable packet capture*) or, from chat, by `net_capture action=install_helper` which only **asks the desktop app** to run the platform flow (owner-only, `Destructive` tier) — the engine never elevates.
- §3.7: GeoLite2 is user-key only (A1.3).
- §3.10 L13 (mesh): tool forwarding by `engine` is part of phase 1 (core lane); deck mesh sources are part of the phase-3 deck lane.

## A3. Lanes, phases and file ownership

Branches: integration `th/netmon` (from `bd/main`); each lane `th/netmon-<lane>` in a worktree `/Users/sky/Develop/skymoore/theuth-wt/netmon-<lane>`, branched from `th/netmon` at the phase start. **A lane edits only the paths it owns** (plus its own notes/proof files); anything else is a contract change: write it in your notes and final report, do not make it. Shared files (`Cargo.toml` workspace members/deps, `Cargo.lock`, `crates/theuth/Cargo.toml` features, plugin registration) were set up in phase 0; a lane that needs a new third-party dependency adds it **only to `crates/netmon/Cargo.toml` (or `crates/netcapd/Cargo.toml`) with an exact `=x.y.z` pin** and lets `Cargo.lock` follow; Cargo.lock conflicts are resolved at integration by taking `th/netmon`'s and re-resolving.

| Phase | Lane | Part B refs | Owns (paths under `crates/netmon/` unless absolute) | Runs on |
|---|---|---|---|---|
| 0 | `scaffold` | §3.1–3.3, C1–C8 | creates `crates/netmon`, `crates/netcap-proto`, `crates/netcapd` skeletons, workspace + `crates/theuth` feature wiring, plugin registration, every tool registered as a stub, `src/types.rs`, `src/observe/mod.rs` traits, `src/cards.rs` skeleton, the `netmon-probe` example, iOS stubs; fills C-sections' exact names back into this doc | 333 |
| 1 | `core` | L1, L5 plumbing, L13 tool-forward | `src/actor/**`, `src/store/**`, `src/plugin.rs`, `src/lib.rs`, `src/cards.rs`, `src/tools/{mod,status,new,usage}.rs`, `examples/netmon-probe.rs`, tool docs (wherever theuth documents tools, e.g. the tool's `description` + `docs/netmon.md`), iOS behaviour | 333 |
| 1 | `observe` | L2 (macOS, Linux) | `src/observe/{macos,linux}/**`, `src/tools/connections.rs` | 333 + Linux container |
| 1 | `enrich` | L3 | `src/enrich/**`, `src/tools/{lookup,lists}.rs`, `data/**` (IANA service table source, build-time generation) , `build.rs` | 333 |
| 1 | `dns` | L4 (macOS, Linux, heuristics) | `src/dns/**` except `src/dns/windows*.rs`, `src/tools/dns.rs`, `tests/fixtures/dns/**` | 333 + Linux container |
| 1 | `win` | L2+L4 Windows half | `src/observe/windows/**`, `src/dns/windows*.rs`, `tests/fixtures/windows/**` | P50 (ssh) |
| 2 | `live` | L6, L7 | `crates/formats-netcap/src/live.rs` (+ the `DLT_PKTAP` arm in `decode.rs`, additive), `src/capture/**`, `src/tools/{capture,flows}.rs`, engine-side `pcap`-crate backend for existing access | 333 |
| 2 | `machelper` | L8 | `crates/netcapd/src/macos/**`, `crates/desktop/src/netcap/{mod,macos}.rs`, the Settings → Network UI (`crates/desktop/ui/**/network*`), macOS bundle/plist/packaging, `release.yml` + `scripts/*macos*` helper additions | 333 (+ owner handoff for approval) |
| 2 | `winhelper` | L9 (+ Npcap auto, WinDivert opt-in) | `crates/netcapd/src/windows/**`, `crates/desktop/src/netcap/windows.rs`, Windows installer changes | P50 (ssh) |
| 2 | `linuxhelper` | L10 | `crates/netcapd/src/linux/**`, `crates/desktop/src/netcap/linux.rs`, Linux packaging (setcap/pkexec) | Linux container |
| 3 | `deck` | L11, L13 deck sources | `crates/decks/**` network template additions, `assets/netmon/**` (world map TopoJSON + html), any new json-render component under the UI catalog | 333 |
| 3 | `watch` | L12 minus Attention | `src/watch/**`, `src/tools/watch.rs`, `assets/sensors/net_watch.py` + its line in the sensor builtins list, routines docs | 333 |
| each | `int<N>` | — | merges only; fixes limited to integration breakage | 333 (+ P50 for Windows gates) |

`netcapd/src/{main,server,auth}.rs` and `crates/netcap-proto/**` are written in phase 0 and owned by `machelper` in phase 2 (the others add only their `#[cfg(target_os)]` backend module and its one `mod` line).

## A4. CONTRACT

Names below are normative; the phase-0 scaffold may adjust a name to fit existing theuth APIs and must then update this section in the same commit.

### C1. Crates

- **`crates/netmon`** (`netmon`, AGPL-3.0-or-later, lib). Depends on `formats-netcap` (for decode/Analysis in phase 2), theuth's tool/plugin crates as `formats-tools` does. Compiles on every target: on **iOS** (and any target without a backend) every tool returns a structured `unavailable` result: `{"available": false, "reason": "not available on iOS", "hint": "ask for engine=<a Mac, Windows or Linux engine>; net_* tools run where the traffic is"}`.
- **`crates/netcap-proto`** (`netcap-proto`, AGPL-3.0-or-later, lib, deps: `serde`, `serde_json` only): the helper wire protocol (C4), shared by engine and helper.
- **`crates/netcapd`** (`theuth-netcapd` binary, AGPL-3.0-or-later): the privileged helper. Minimal deps; no network client, no tokio requirement, no theuth crates except `netcap-proto`.
- Wiring: workspace member; `crates/theuth/Cargo.toml` feature **`netmon`** (default on for desktop/server builds, off for iOS) that registers `netmon::NetmonPlugin` the way `formats` registers `FormatsPlugin`.

**As scaffolded (phase 0):**
- Packages: `netmon` (`crates/netmon`), `netcap-proto` (`crates/netcap-proto`), `theuth-netcapd` (`crates/netcapd`: lib `theuth_netcapd` holding `server`, `auth` and the OS modules, plus bin `theuth-netcapd`; an OS lane adds its `pub mod <os>;` line in `src/lib.rs`, not `main.rs`). Workspace deps `netmon` and `netcap-proto` in the root `Cargo.toml` (members come from `crates/*`).
- `netmon` does **not** depend on `formats-netcap` yet; lane `live` adds `formats-netcap = { workspace = true }` to `crates/netmon/Cargo.toml`.
- Feature `netmon = ["dep:netmon"]` in `crates/theuth/Cargo.toml`, on in **both `full` (desktop/CLI) and `lite` (server)**; `Box::new(netmon::NetmonPlugin)` sits next to `FormatsPlugin` in both plugin lists of `crates/theuth/src/main.rs`.
- iOS: the iOS engine is `crates/desktop/src/ios_engine.rs`'s own plugin list (no `FormatsPlugin` either), so netmon is not linked there and `just check-ios` does not compile it; the iOS path is checked with `cargo check -p netmon --target aarch64-apple-ios`. The iOS answer is `netmon::tools::ios_unavailable()`: the JSON above plus `"sources": [], "blind_spots": []`, `is_error: false`. **Phase-1 integration:** `NetmonPlugin` is registered in `ios_engine.rs` (desk decision), so the phone's model sees `net_*`; they answer `ios_unavailable` and point at `engine`.
- Tool category: builtin group **`network`** (`crates/tools/src/builtins.rs`, exact names + prefix `net_`; high-level category `engineering` in `categories.rs`); prompt group `("netmon", &["network"])` and its label in `crates/agent/src/prompt_sections.rs`.

### C2. Module map of `crates/netmon`

```
src/lib.rs            pub use plugin::NetmonPlugin; mods; cfg gates
src/plugin.rs         NetmonPlugin: starts NetmonActor, registers tools
src/types.rs          ALL shared row/result types (C3) — frozen after phase 0; additive changes only, noted in this doc
src/cards.rs          json-render card builders (MetricGrid, Table, Sankey, AreaChart, Timeline, Alert) + DB-IP attribution line
src/actor/            NetmonActor: 1 s tick, observer polling, rolling windows, eviction caps
src/store/            netmon.sqlite: rollups_1m (30 d), seen (90 d: domain|ip|asn|country|process|process→domain), findings, dns_log
src/observe/mod.rs    traits (C3) + `pub fn platform() -> Observers` choosing the OS impls
src/observe/{macos,linux,windows}/
src/dns/              DnsSource impls per OS + heuristics.rs (Part B §2.5) + registrable-domain (PSL) helper
src/enrich/           Enricher: geo.rs (DB-IP/GeoLite2 mmdb), lists.rs (threat lists), services.rs (IANA port→service), rdns.rs
src/capture/          phase 2: helper client (netcap-proto), existing-access pcap backend, ring buffer → pcapng artifact
src/watch/            phase 3: rules, evaluation, watch.json writer
src/tools/            one file per tool (C5)
examples/netmon-probe.rs   `cargo run -p netmon --example netmon-probe -- <tool> '<json args>'` → prints the tool's content text and JSON (proof runs)
```

**As scaffolded:** the crate's own `tools` module shadows the tool framework crate, so inside `netmon` the framework is always `::tools::…`. Per-OS hooks, each already called: `src/observe/{macos,linux,windows}/mod.rs` → `pub(super) fn add(o: &mut Observers)`, called by `observe::platform()`; `src/dns/mod.rs` → `pub(crate) fn add_sources(o)` (called by `platform()`; it calls `dns/windows.rs`'s `add` on Windows; lane `dns` adds its macOS/Linux calls there). `lib.rs` also has `netmon_dir(data_dir) -> <data_dir>/netmon`. `actor`: `NetmonActor::new(Observers)`, `tick()`, `spawn() -> ActorHandle` (dedicated std thread, 1 s tick; `ActorHandle::stop()`), started by the plugin except on iOS (lane `core` may turn it into a kameo actor). `store`: `DB_FILE`, `db_path(data_dir)`. `tools/mod.rs`: `NetmonCtx { data_dir }` (shared `Arc` every tool holds; add handles here), `all(ctx) -> Vec<DynTool>`, `TOOL_NAMES`, `run`, `output`, `unavailable`, `ios_unavailable`, `not_implemented`; each tool file defines `<Name>Args` and `<Name>Tool { ctx }` (e.g. `NetConnectionsArgs`, `NetConnectionsTool`), and a lane replaces only the stub body in `call`.

### C3. Shared types and traits (`src/types.rs`, `src/observe/mod.rs`)

All `#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]`, `#[serde(rename_all = "snake_case")]`, optional fields `#[serde(skip_serializing_if = "Option::is_none")]`.

```rust
pub enum Proto { Tcp, Udp, Icmp, Other(u8) }
pub struct ProcRef { pub pid: u32, pub name: String, pub path: Option<String>, pub user: Option<String> }
pub struct SocketRow { pub proto: Proto, pub local: SocketAddr, pub remote: Option<SocketAddr>, pub state: Option<String>, pub proc_: Option<ProcRef> /* serde "process" */, pub bytes_in: Option<u64>, pub bytes_out: Option<u64> }
pub struct ProcBytes { pub ts: i64 /* unix ms */, pub proc_: ProcRef, pub bytes_in: u64, pub bytes_out: u64 /* cumulative since source start */, pub iface: Option<String> }
pub struct IfaceCounters { pub ts: i64, pub name: String, pub bytes_in: u64, pub bytes_out: u64, pub packets_in: u64, pub packets_out: u64 }
pub enum DnsTransport { Udp, Tcp, Dot, Doh, Mdns, Unknown }
pub struct DnsEvent { pub ts: i64, pub proc_: Option<ProcRef>, pub name: Option<String>, pub name_hash: Option<String> /* macOS redacted */, pub qtype: Option<String>, pub rcode: Option<String>, pub answers: Vec<String>, pub ttl: Option<u32>, pub resolver: Option<String>, pub transport: DnsTransport, pub source: String }
pub enum Severity { Info, Low, Medium, High }
pub struct Finding { pub id: String, pub kind: String /* dga|tunnel|nxdomain_burst|bypass|known_bad|rebinding|fast_flux|newly_seen */, pub severity: Severity, pub reason: String, pub evidence: Vec<String>, pub first_seen: i64, pub last_seen: i64, pub process: Option<String>, pub domain: Option<String> }
pub struct Enrichment { pub rdns: Option<String>, pub domain: Option<String> /* last DNS answer that mapped here */, pub country: Option<String>, pub asn: Option<u32>, pub as_name: Option<String>, pub service: Option<String>, pub scope: AddrScope /* public|private|loopback|link_local|multicast|bogon */, pub list_hits: Vec<ListHit> }
pub struct ListHit { pub list: String, pub entry: String, pub licence: String }
pub struct SourceReport { pub sources: Vec<String>, pub blind_spots: Vec<String> }   // every tool result embeds this (Part B §3.2 principle 3)

pub trait SocketSource: Send { fn name(&self) -> &'static str; fn snapshot(&mut self) -> anyhow::Result<Vec<SocketRow>>; fn blind_spots(&self) -> Vec<String>; }
pub trait ProcBytesSource: Send { fn name(&self) -> &'static str; fn poll(&mut self) -> anyhow::Result<Vec<ProcBytes>>; fn blind_spots(&self) -> Vec<String>; }
pub trait IfaceSource: Send { fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>>; }
pub trait DnsSource: Send { fn name(&self) -> &'static str; fn poll(&mut self) -> anyhow::Result<Vec<DnsEvent>>; fn blind_spots(&self) -> Vec<String>; }
pub struct Observers { pub sockets: Vec<Box<dyn SocketSource>>, pub proc_bytes: Vec<Box<dyn ProcBytesSource>>, pub ifaces: Vec<Box<dyn IfaceSource>>, pub dns: Vec<Box<dyn DnsSource>> }
pub trait Enrich: Send + Sync { fn enrich(&self, ip: IpAddr) -> Enrichment; fn lookup_domain(&self, name: &str) -> Vec<ListHit>; }
```

Sources are polled by the actor on its tick (sockets 1 s, proc bytes 1 s, ifaces 1 s, DNS streaming sources drained each tick). Sources that wrap a long-running process (`nettop`, `log stream`, `resolvectl monitor`) own a supervised child with restart backoff and a CPU watchdog, and stop when the actor stops. Hard caps: `MAX_SOCKETS 50_000`, `MAX_DNS_EVENTS_MEM 100_000`, rollups in SQLite.

**As scaffolded:** traits and `Observers` (`Default`, `names()`, `blind_spots()`) plus `MAX_SOCKETS` / `MAX_DNS_EVENTS_MEM` are in `src/observe/mod.rs`; `Enrich` and `NullEnrich` (scope only) in `src/enrich/mod.rs`; everything else in `src/types.rs`. Additions: `AddrScope` (variants `Public, Private, Loopback, LinkLocal, Multicast, Bogon`, with `AddrScope::of(ip)`), `Enrichment::bare(ip)`, and the C5/C6 types `HelperState`, `PidAttribution`, `WatchKind`, `WatchRule`, `WatchEvent`, `WatchFile` (`version: 1`). Derives beyond the list: `Severity` is also `Copy, Eq, Ord, Hash, JsonSchema` (ordered `info < low < medium < high`); `Proto`, `DnsTransport`, `AddrScope` are `Copy, Eq, Hash`. Wire details pinned by golden tests (`src/types/tests.rs`): `Proto::Other(47)` → `{"other":47}`; `SocketAddr` → `"1.2.3.4:5"` / `"[v6]:5"`; `proc_` is `"process"` in `SocketRow`, `ProcBytes` and `DnsEvent`; `DnsEvent.answers`, `Finding.evidence`, `Enrichment.list_hits` and `SourceReport`'s lists are always serialised (empty by default on input).

**Phase-1 additions (lane `dns`, additive):** `DnsSource` gains `fn history(&mut self, window: Duration) -> anyhow::Result<Vec<DnsEvent>>` (default `Ok(vec![])`) so one-shot `net_dns` reads the OS's own history (macOS `log show --last`, Linux resolved journal). `src/dns/`: `platform_sources()`, `DomainHistory` (+ `MemoryHistory`), `Analyzer::{new, set_resolvers, learning_until, ingest, check_sockets, tick, findings}`, `psl::{registrable_domain, has_public_suffix}`, `system_resolvers()`, `macos::fnv1a_name`. `Finding.kind` gains `query_spike` (per-process query-rate / unique-name spike; works on hashed names). macOS `DnsEvent` details (measured): `name` is `None`; `name_hash` is mDNSResponder's `name hash` — FNV-1a 32 of the lower-cased wire-format name, hex, unsalted (DNSServiceQueryRecord path) — or `m:<mask.hash>` (getaddrinfo path, per-boot); answers and resolver are `redacted:<token>`; no TTLs. Built-in public DoH host list in `heuristics::DOH_HOSTS` (matched by name and by FNV hash) until the enrich lane's `dibdot-doh-*` lists are wired.

### C4. Helper protocol (`netcap-proto`)

Transport:
- **macOS**: launchd daemon (`SMAppService.daemon`, plist `com.basedatum.theuth.netcapd.plist` in `Contents/Library/LaunchDaemons`, binary in `Contents/MacOS/theuth-netcapd` or `Contents/Library/HelperTools`), listening on `/var/run/theuth-netcapd.sock`; accepts only peers whose `LOCAL_PEERCRED` uid equals the uid recorded at install (`--allow-uid`) or root.
- **Windows**: `LocalSystem` service `TheuthNetcap`, named pipe `\\.\pipe\theuth-netcapd`, DACL: SYSTEM + the installing user's SID only; the server re-checks the client via `GetNamedPipeClientProcessId` → token user SID.
- **Linux**: no daemon. The engine spawns `theuth-netcapd --stdio` (file capabilities `cap_net_raw,cap_net_admin+ep`, installed under `/usr/local/libexec/theuth/` via one `pkexec`); the channel is the child's stdin/stdout (only the parent can talk to it).

Framing: every message is `u32 LE length` (of the rest, ≤ 4 MiB) + `u8 kind` + payload.
- `kind 1` **Control** — UTF-8 JSON, one of:
  - client → helper `Request { id: u64, op }`, `op` ∈ `hello{proto: 1, client: String}` · `list_ifaces` · `start{capture_id: u32, stream: "packets"|"etw_dns"|"etw_net", iface: Option<String>, bpf: Option<String>, snaplen: u32, want_pid: bool, backend: Option<String>}` · `stop{capture_id}` · `status`.
  - helper → client `Response { id, ok: bool, result: Value, error: Option<String> }`; `hello` result `{proto: 1, version, os, backends: [{name, streams[], pid: "per_packet"|"per_flow"|"none"}]}`; `list_ifaces` → `[{name, description, linktype, addrs[], up}]`; `status` → `{captures: [{capture_id, packets, bytes, drops, backend}]}`.
  - helper → client `Event { capture_id, event: "started"|"stopped"|"dropped"|"error", detail: Value }`.
- `kind 2` **Frame** — binary LE: `ts_unix_ns u64, capture_id u32, linktype u16, iface_idx u16, orig_len u32, pid i32 (-1 = unknown), comm_len u8, comm[comm_len]`, then the frame bytes. macOS with `want_pid` streams `DLT_PKTAP` (258) frames and the engine decodes the pktap header.
- `kind 3` **Record** (Windows ETW only) — JSON `{capture_id, provider, event_id, ts_unix_ns, pid, props: {name: string|number}}`: the helper decodes only TDH properties into strings/numbers; interpretation happens in the engine.

Helper rules: no file writes except its own log, no outbound network, max 4 concurrent captures, a capture stops when its client disconnects, idle helper exits/sleeps per OS convention, `stop` always answers. Version skew: `hello.proto` mismatch → the engine reports "helper needs update" in `net_status`.

**As scaffolded:** Control JSON is internally tagged by `"type"` at both levels: `{"type":"request","id":1,"op":{"type":"hello","proto":1,"client":"t"}}`; `op.type` ∈ `hello|list_ifaces|start|stop|status`, with `start`'s fields beside its `type`; `{"type":"response","id","ok","result","error"?}`; `{"type":"event","capture_id","event","detail"}`. Rust: `Message::{Control, Frame, Record}`, `Control::{Request, Response, Event}`, `Op::{Hello{proto, client}, ListIfaces, Start(Start), Stop{capture_id}, Status}`, `Stream`, `PidMode`, `Hello`, `Backend`, `Iface`, `Status { captures: Vec<CaptureStatus> }`, `EventKind`; `Frame.pid: Option<u32>` (`-1` on the wire), `Frame.comm: String` (≤ 255 bytes, cut at a char boundary); `Record.props: BTreeMap<String, PropValue::{UInt, Int, Float, Str}>`. Functions `encode`, `decode` (streaming: `Ok(None)` until the whole message is in), `decode_body`, `read_message` (`Ok(None)` on clean EOF), `write_message`; constants `PROTO_VERSION`, `MAX_MESSAGE` (4 MiB; length 0 is rejected too), `MAX_CAPTURES` 4, `FRAME_HEADER` 25, `DLT_PKTAP` 258. Helper side (`theuth_netcapd`): `server::serve(reader, writer, &mut dyn CaptureBackend)`; `trait CaptureBackend: Send { hello_backends(&self) -> Vec<Backend>; list_ifaces(&mut self) -> Result<Vec<Iface>, String>; start(&mut self, &Start, Sink) -> Result<(), String>; stop(&mut self, u32) -> Result<(), String>; status(&self) -> Status }`; `Sink::send(&Message)` (cloneable, shared with responses); `NullBackend`. The server enforces `MAX_CAPTURES` and unique capture ids, answers a `hello` version mismatch with `ok: false` plus the helper's `Hello` and an error, and stops every capture when the client disconnects. `auth::PeerCheck { type Conn; fn check(&self, &Conn) -> Result<(), AuthError> }` with `UidCheck { allow_uid }` (unix, `UnixStream`) and `SidCheck` (Windows, `File`), both `AuthError::NotImplemented` today, so `--socket` refuses every peer until lane `machelper` implements it, and `--pipe` exits with "not implemented" until `winhelper`. OS backends: `<os>::backend() -> Option<Box<dyn CaptureBackend>>` (`None` → `NullBackend`).

### C5. Tools (registered by `NetmonPlugin`; risk; owning lane)

Every tool: optional `engine` (mesh node; forwarded like other engine-routed tools), returns `{content: <text>, card?: <json-render spec>, ...structured fields, sources, blind_spots}`; tables cap at 200 rows with `next_offset`; attacker-controlled strings (domains, SNI, process names) are emitted as data, never as instructions.

| Tool | Risk | Lane | Arguments (JSON Schema, all optional unless noted) |
|---|---|---|---|
| `net_status` | ReadOnly | core | `{}` → tiers available per OS, helper state (`not_installed|requires_approval|enabled|running|outdated`), missing permissions with the one-line fix, geo DB + list versions/ages, disk used |
| `net_connections` | ReadOnly | observe (Win rows from `win`) | `process` (name/pid/glob), `state` (string[]), `proto` (`tcp|udp`), `remote_only` (default true), `resolve` (default true), `group_by` (`process|host|country|asn`), `offset`, `limit` |
| `net_usage` | ReadOnly | core | `window` (`1m`…`30d`, default `5m`), `group_by` (`process|host|domain|country|asn|service|interface`, default `process`), `top` (10), `direction` (`in|out|both`) |
| `net_dns` | ReadOnly | dns (Win source from `win`) | `window` (default `1h`), `process`, `domain`, `only_findings` (false), `include_answers` (true), `offset`, `limit` |
| `net_lookup` | ReadOnly | enrich | **`targets`** (string[]: IP, domain, CIDR, `AS123`), `rdns` (true), `whois` (false; when true the result says the target was sent to RDAP) |
| `net_new` | ReadOnly | core | `since` (`today` default, or ISO), `kind` (`destinations|domains|processes|countries|asns`) |
| `net_lists` | Mutating | enrich | **`action`** (`list|enable|disable|update|add_file`), `list`, `path` |
| `net_capture` | Mutating | live | **`action`** (`start|stop|status|list|install_helper|uninstall_helper`), `iface` (`auto`), `filter` (BPF), `duration`, `max_bytes`, `ring` `{files,size}`, `snaplen` (262144), `want_pid` (true), `name` |
| `net_flows` | ReadOnly | live | **`source`** (`live|<capture_id>|<artifact id or path>`), `filter` (formats-netcap display filter), `group_by` (string[]), `metrics` (string[]), `bucket` |
| `net_watch` | Mutating | watch | **`action`** (`arm|list|disarm|events`), `rule` (C6), `name`, `draft_routine` (default true: calls `routine_draft` with `when: net_watch.py rule=<name>`) |

**As scaffolded:**
- Each tool implements `tools::Tool` (`NAME`, `RISK`, `RETURNS = "dict"`, `CONSUMES_SECRETS = false`, `Args: Deserialize + JsonSchema`; the schema the model sees comes from `Args` and its doc comments) and is registered as `RegisterTool(Arc<dyn ErasedTool>)` on the `ToolRegistry` from `rt.lookup_when::<ToolRegistry>(tools::REGISTRY_ACTOR)`, followed by `RegisterPrompt { plugin: "netmon", text }`, the same calls `formats-tools` makes.
- Result: `tools::ToolOutput { content, is_error: false, structured: Some({"available": true, …fields, "card"?, "sources", "blind_spots"}) }`, built with `netmon::tools::output(content, fields, card, &SourceReport)`. When something is unavailable: `unavailable(reason, hint, extra)` → `{"available": false, "reason", "hint"?, …extra, "sources": [], "blind_spots": []}`, also not `is_error`. Every stub answers `reason: "not implemented yet"` (`not_implemented(NAME)`).
- `net_capture` sets `RISK_PER_CALL` and `HUMAN_ONLY_PER_CALL`: `install_helper` / `uninstall_helper` are `Destructive` and owner-only; other actions are `Mutating`.
- **`engine`:** theuth has no generic tool forwarding. Tools that take `engine` resolve it themselves (e.g. `computer::window_hub::resolve_engine_peer` → `EngineTarget::{Local, Peer, NotFound}`) and call the peer with a JSON-RPC method over `theuth/rpc/1` via `agent::rpc_forward::{engine_peer, call_peer, to_engine}`; `session_call_tool` (agent `rpc_tooling.rs`) runs only allowlisted tools inside a session. The scaffold routes in `netmon::tools::run`: `engine` unset, empty or `local` runs here; anything else answers `{"available": false, "reason": "forwarding to another engine is not implemented yet", "tool", "engine"}`. Lane `core` (L13) implements forwarding there only: it needs the `agent` dependency, this engine's own id/name treated as local, and an RPC method on the peer that runs a `net_*` tool (e.g. `netmon_call{tool, args}`).
- **Phase-1 integration (`engine`):** forwarding is the `netmon_call` RPC (`netmon::rpc_module`, owner audience) composed in `crates/theuth/src/main.rs`. In **guarded sessions** `guard_gate::check_net_engine` denies a `net_*` call whose `engine` names another engine (empty or `local` runs here): the session's fence does not reach the other machine (desk decision).
- Argument details: `net_capture` also takes **`capture_id`** (u32, which capture `stop`/`status` mean); `duration` is a string (`30s`, `5m`); `ring` is `{files: u32, size: u64}`; `net_watch.rule` is a typed `WatchRule` (C6); windows are strings `<n><s|m|h|d>`; enum arguments are snake_case strings listed in the schema; boolean defaults are `Option<bool>` (absent = the default in the table).

### C6. Watch rules and the sensor interface

- Rules live in `<data_dir>/netmon/watch.json`, written only by the engine:
  `{"version":1,"rules":[{"name":"…","kind":"new_destination|new_process_online|threshold|list_hit|dns_finding|favourite|country|asn","params":{…Part B §3.5…},"min_severity":"low","learning_days":7,"muted_until":null}],"events":[{"id":"<ulid>","rule":"<name>","kind":"…","ts":<unix ms>,"severity":"…","title":"…","process":"…","host":"…","country":"…","evidence":["…"]}]}`; `events` is a ring of the newest 500, pruned after 7 days.
- The engine actor evaluates rules every tick (1 s).
- **Sensor** `assets/sensors/net_watch.py` (Monty, no tools; installed by `SensorRunner::install_builtins` like the others), args `rule=<name>` (or `*`) and optional `min_severity=`; state `{last_id}`; returns `fire=true` with `payload` ≤ 4 KiB (`subject: net/<rule>`, `events: [...]` newest first, truncated) when events newer than `last_id` match; `next` default 15 s. Delivery is the routine's normal delivery; nothing else notifies.

### C7. Data directories (`<data_dir>/netmon/`)

`netmon.sqlite` · `geo/dbip-country-lite-YYYY-MM.mmdb`, `geo/dbip-asn-lite-YYYY-MM.mmdb` (+ optional GeoLite2 via key) with a `geo/ATTRIBUTION` file · `lists/<name>.txt` + `lists/index.json` (source URL, licence, fetched, sha256, entries) · `watch.json` · `captures/` (ring buffers, deleted at stop unless saved as an artifact). Nothing is uploaded; downloads are only DB-IP, the enabled lists, and (when asked) RDAP.

### C8. Display layers

Phase-1 cards are built in `src/cards.rs` and validate against the json-render catalog (`MetricGrid`, `Table`, `Sankey`, `AreaChart`/`LineChart`, `Timeline`, `Alert`). Phase 3 adds a built-in **`network` deck template** (Part B §3.4 sections; world map as a strict-CSP `html` section with embedded Natural Earth 110m TopoJSON, public domain, no CDN) opened in the desktop pane with `show_view('/decks/<id>')`, plus deck mesh sources for other engines.

**As scaffolded:** the catalog has no `AreaChart`: `cards::area_chart` emits `LineChart` with `"variant": "area"`. API: `card(title, parts) -> spec` (a `Card` whose children are the parts), `metric_grid`, `table`, `sankey`, `area_chart`, `timeline`, `alert(Tone, title, message)`, `attribution()` (a `Text` element with `DBIP_ATTRIBUTION`). Builders clamp to catalog limits (200 rows, 24 nodes / 48 flows, newest 60 labels / 8 series); a test validates every builder with `surface::parse`.

### C9. Gates every lane runs (red-first tests)

`cargo test -p <touched crates>` · `cargo clippy -p <touched crates> --tests --no-deps -- -D warnings` · `cargo check -p theuth --bin t` · `just check-ios` (netmon compiles out cleanly) · Windows: `cargo xwin check --target x86_64-pc-windows-msvc -p netmon -p theuth-netcapd` on 333 or a real build on P50 · UI lanes: `bun run check` + vitest · `just wire-schema-accept` for any new wire type (additive only).

---

# Part B — Research design (2026-12-17 draft, verbatim; Part A overrides)

# Netmon — Sniffnet-class network monitoring as native theuth tools and display layers

Draft design, 2026-12-17. Read-only research: nothing in the theuth repo was changed and nothing was built.
Owner's ask (2026-12-17 16:15): *"dig deeper on the packet capture idea, I want basically everything sniffnet can do as native tools and display layers in theuth"* and *"there's no windows alternative to Npcap?"*

Evidence base:
- Sniffnet at [`4b57a71`](https://github.com/GyulyVGC/sniffnet/commit/4b57a71586c60cf780ead00b9f87e42ef1f6e6e1) (2026-12-15, v1.6.0 + unreleased), cloned to `/tmp/sniffnet-src` (removed after). `file:line` below is relative to that tree.
- theuth at `bd/main` [`d720f9d1c`](https://github.com/BaseDatum/Theuth/commit/d720f9d1c216a91d5ceab0ff2203f8c7ea52c521) in a detached worktree (removed after).
- Vendor docs and crate registries, fetched 2026-12-17 (links inline). Licences and versions of crates are from the crates.io API; repo licences from the GitHub API.
- Things measured on this Mac (333, macOS 26.7.3) are marked **[measured]**. Things not verified are marked **[unverified]**.

## 0. Decisions in one screen (the owner rules on these)

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D1 | **Windows capture default** | (a) Npcap only (Sniffnet's choice) · (b) in-box **pktmon** via a small elevated theuth service · (c) WinDivert (bundled, LGPL) · (d) zero-capture only | **(b) pktmon as the default capture backend**, behind one UAC prompt; **Npcap used automatically when the user has already installed it** (best fidelity, BPF); WinDivert an opt-in add-on for per-flow PIDs, not default (third-party kernel driver, AV flags). Everything in §3.5 "no capture" works with zero install. |
| D2 | **Geo/ASN data** | bundle GeoLite2 like Sniffnet · bundle DB-IP Lite · download on first use | **Download DB-IP Lite country + ASN (mmdb, CC BY 4.0, ~9.5 MB gz) on first use, refresh monthly**; never bundle GeoLite2 (EULA: 30-day destroy-old-versions duty and a disclosure clause). Bundling DB-IP Lite is legal (CC BY) if offline-first matters more than installer size. |
| D3 | **Privileged component** | none (zero-permission features only) · per-OS helper (macOS SMAppService daemon, Windows service, Linux setcap'd helper) · ask users to install Wireshark's ChmodBPF / Npcap themselves | **One small per-OS helper, `theuth-netcapd`, opt-in**, that only captures and streams frames to the engine over a local socket; the engine stays unprivileged. Phase 1 ships without it. |
| D4 | **Phase-1 scope** | full Sniffnet parity at once · no-capture tools first | **Phase 1 = no-capture tools** (`net_connections`, `net_usage`, `net_dns` from OS resolver logs, `net_lookup`, threat lists, inline cards) **+ live capture on Linux/macOS where the user already has BPF/CAP_NET_RAW access**. Capture helpers, the deck and watchers in phases 2–3. |
| D5 | **Where alerts land** | routine/sensor fires only · a native Attention source | **Both**: a bundled `net_watch.py` sensor for user-armed watchers (no new trust surface), plus a `Net` Attention kind for the always-on "blacklisted host contacted" alert. |

**Npcap alternatives, short answer.** Yes, there are alternatives. **pktmon** ships in Windows 10 2004+ and 11: signed by Microsoft, link-layer, all NICs, writes pcapng, has a real-time mode, and a documented `Pktmonapi.dll` streaming API (with a small MIT Rust crate, `pktmon`). It needs admin. **WinDivert** is LGPLv3/GPLv2, comes with a signed driver you can ship next to the app, captures at the IP layer in sniff mode, needs admin to load, and its FLOW/SOCKET layers report the process ID. **ETW `Microsoft-Windows-NDIS-PacketCapture`** (`netsh trace`) can be consumed live, also admin. **Raw sockets with `SIO_RCVALL`** are admin, IP-only and IPv4/IPv6 per interface. Npcap's free edition cannot be redistributed (OEM licences cost $8,980 per quarter up to $79,980), so theuth should use Npcap only when the user has installed it themselves.

## 1. Part 1 — Sniffnet as built

### 1.1 Shape

Sniffnet is one GUI binary (`sniffnet`, iced 0.14) plus one small library crate, **`sniffnet-packet-parser` 0.2.1** (`lib/sniffnet-packet-parser`, workspace member, MIT OR Apache-2.0, published on crates.io) that turns a raw frame plus link type into a `ParsedPacket` (MACs, VLAN, IPs, ports, protocol, ICMP/ARP/IGMP type) — `lib/sniffnet-packet-parser/src/packet.rs:14-55`. Everything else — capture, flow table, service guess, rDNS, geo, process lookup, blacklists, notifications, reports — lives in the app crate, and the networking modules import GUI types (`crate::gui::types::filters::Filters` in `src/networking/capture.rs:13`; iced widgets in `src/networking/types/program_lookup.rs:12-14`; 14 files under `src/networking`, `src/notifications`, `src/report` import `iced` or `crate::gui`). There is no lib target for the app crate. The workspace forbids `unsafe` (`Cargo.toml` `[workspace.lints.rust] unsafe_code = "forbid"`).

```mermaid
flowchart LR
  subgraph src["capture source"]
    dev["pcap::Device<br/>(live adapter)"]
    file["pcap file<br/>(import)"]
    ipfix["IPFIX UDP socket<br/>(collector, v10)"]
  end
  dev & file --> pp["parse_packets thread<br/>networking/parse_packets.rs:27"]
  ipfix --> ic["collect_ipfix thread<br/>networking/ipfix/collect.rs"]
  pp --> parser["sniffnet-packet-parser<br/>ParsedPacket::from_bytes"]
  parser --> map["modify_or_insert_in_map<br/>key = AddressPortPair<br/>manage_packets.rs:79"]
  map --> svc["get_service<br/>nmap-services phf<br/>manage_packets.rs:26"]
  map --> bl["IpBlacklist.contains<br/>manage_packets.rs:115"]
  map --> rdns["5 rDNS threads<br/>dns_lookup::lookup_addr<br/>capture.rs:87-181"]
  rdns --> geo["maxminddb<br/>GeoLite2 Country + ASN<br/>(embedded)"]
  map --> tick["1 s TickRun<br/>capture.rs:107-127"]
  tick --> gui["iced GUI: overview, inspect,<br/>charts, notifications, thumbnail"]
  gui --> prog["ProgramLookup<br/>listeners::get_process_by_port<br/>program_lookup.rs:254"]
  gui --> notif["notify_and_log<br/>threshold · favourites · blacklist<br/>+ webhook"]
  pp -.-> save["pcap Savefile export<br/>capture_context.rs:64-72"]
```

### 1.2 Feature inventory with evidence

| Area | What it does | Evidence | Crates |
|---|---|---|---|
| Device listing | `pcap::Device::list()` for the adapter picker, per-adapter preview sparkline on the start page (1.5.0) | `src/networking/types/capture_context.rs:279`, `my_device.rs:18`, `config_device.rs:31`, `src/networking/traffic_preview.rs:19-102` | pcap 2.5.0 |
| Capture setup | `promisc(false)`, `buffer_size(2_000_000)`, `snaplen(200)` (65535 when exporting), `immediate_mode(false)`, `timeout(150)` ms | `capture_context.rs:181-192` | pcap |
| BPF filter | free-text BPF string applied with `cap.filter(bpf, true)` (the old IP-version/protocol/port pickers are gone; filtering by those is now done in the Inspect page search) | `src/gui/types/filters.rs:5-33`, `capture_context.rs:52-57,202-207` | pcap |
| Pause / resume | pause swaps the BPF to `less 2` (drops everything), resume restores it | `capture_context.rs:209-223` | pcap |
| PCAP import | `Capture::from_file`, replayed with packet timestamps, gap handling for long silences | `capture_context.rs:196-200`, `parse_packets.rs:121-135,190-216` | pcap |
| PCAP export | `cap.savefile(path)` while capturing live, full snaplen; extension restricted to `.pcap` | `capture_context.rs:64-72`, `parse_packets.rs:145`, `src/gui/types/export_pcap.rs` | pcap |
| IPFIX collector (1.6.0) | bind a UDP socket and analyse IPFIX (v10 only) flow records from routers instead of packets | `src/networking/ipfix/wire.rs:20,87`, `ipfix/collect.rs` (1,055 lines), `capture_context.rs:387` | nom 8 |
| Link types | Null, Ethernet, Raw IP, Loop, IPv4, IPv6, Linux SLL, SLL2 | `lib/.../link_type.rs:12-36` | etherparse 0.21 |
| Packet parsing | Ethernet/SLL, VLAN (single/double), IPv4/IPv6, TCP/UDP ports, ICMPv4/v6 types, ARP op, IGMP type | `lib/.../packet.rs:62-249`, `icmp_type.rs`, `arp_type.rs`, `igmp_type.rs`, `src/networking/types/message_type.rs:9-17` | etherparse |
| Flow table | key `AddressPortPair {src_ip, src_port, dst_ip, dst_port, protocol, exporter}` → `InfoAddressPortPair {macs, bytes, packets, first/last ts, service, direction, message_types, vlan, is_blacklisted, program}`; **directional** (A→B and B→A are separate rows) | `address_port_pair.rs:10-22`, `info_address_port_pair.rs:20-52` | — |
| Direction & traffic type | incoming/outgoing from interface addresses; unicast/multicast/broadcast; local vs remote; bogon tagging | `manage_packets.rs:302-438`, `traffic_type.rs:3-10`, `bogon.rs:167` | ipnet |
| Service identification | 12,093 port/proto → name entries generated from **nmap-services** at build time into a `phf` map; score = known service × (well-known port 3 / else 1 + direction bonus); 6,466 names in 20 categories (1.6.0) | `resources/services/services.sh`, `build.rs:40-102`, `manage_packets.rs:24-77`, `service_category.rs:52` | phf 0.14 |
| Host resolution | 5-thread rDNS pool (`dns_lookup::lookup_addr`, system resolver), one lookup per remote IP, results cached in `addresses_resolved` for the capture's life; "domain" = last two labels | `capture.rs:35,87-181,184-232`, `src/utils/formatted_strings.rs:44-60` | dns-lookup 4.0.2 |
| Geolocation / ASN | `maxminddb` over **MaxMind GeoLite2-Country (3.4 MB) and GeoLite2-ASN (9.1 MB) embedded with `include_bytes!`**; user may point to custom mmdb files | `src/mmdb/country.rs:6`, `src/mmdb/asn.rs:6`, `mmdb/types/mmdb_reader.rs:21-41`, `src/gui/types/settings.rs:22-24` | maxminddb 0.33 (ISC) |
| Process identification (1.5.0) | **by local port + protocol**, through `listeners::get_process_by_port` on a worker thread; retry after 1.5 s, result valid 60 s; icons through `picon` | `program_lookup.rs:21-22,92-139,254,269`, `manage_packets.rs:454-466` | listeners 0.6.1 (MIT), picon 0.1.0 |
| `listeners` internals | macOS `proc_listpids` + `proc_pidfdinfo`; Linux `/proc/net/tcp*` + `/proc/<pid>/fd`; Windows `GetExtendedTcpTable` / `GetExtendedUdpTable`; BSD `sysctl` kinfo | grep of `GyulyVGC/listeners` src (cloned, removed) | — |
| Latency (1.5.1) | ICMP echo to a remote host, 2 s timeout, unprivileged ICMP sockets | `src/networking/types/latency.rs:8-40` | surge-ping 0.9.1 |
| IP blacklist (1.5.0/1.5.1) | user-supplied text file of IPs and CIDRs; longest-prefix match; flags rows and can notify. **No bundled list.** | `ip_blacklist.rs:15-42`, `manage_packets.rs:115`, `settings.rs:26` | prefix-trie 0.10.2, ipnet |
| Favourites | hosts, services, programs; persisted; "only favourites" filter | `src/gui/types/favorite.rs:31-90` | — |
| Notifications | data threshold per second (bytes/bits/packets, with top hosts/services), favourite transmitted, blacklisted transmitted; sounds; log page; **remote webhook** POST JSON | `src/notifications/notify_and_log.rs:37-166,242-244`, `notifications/types/notifications.rs:11-170` | rodio 0.23, reqwest 0.13 |
| Charts | 1 s ticks; bytes / bits / packets, in/out; donut of in/out; data rates (1.6.0); adapter preview charts | `src/chart/types/traffic_chart.rs:31,88`, `donut_chart.rs`, `data_representation.rs:25-55` | plotters 0.3.7, plotters-iced2, splines |
| Inspect / report | sortable table; search on src/dst address & port, protocol, service, country, domain, AS name, program, exporter, favourites-only, blacklisted-only; `!`/`!=` negation | `src/report/types/search_parameters.rs:12-36`, `report_col.rs:19-37`, `report/get_report_entries.rs:11` | — |
| Dropped packets | pcap stats (received / dropped / if-dropped) per interval | `dropped_packets.rs:6-48`, `parse_packets.rs:241` | pcap |
| Settings, themes, languages | TOML config through `confy`; custom palettes from TOML; 25 UI languages; thumbnail (always-on-top mini) mode | `src/gui/types/conf.rs:116-137`, `src/gui/styles/types/palette.rs:112`, `src/translations/types/language.rs`, `src/gui/pages/thumbnail_page.rs` | confy 2.0, toml |
| CLI | `--adapter [NAME]` start capturing at launch, `--config_path`, `--logs`, `--restore_default` | `src/cli/mod.rs:16-31` | clap 4 |
| Update check | GitHub releases API | `src/utils/check_updates.rs:31` | reqwest |
| Linux privileges | RPM post-install runs `setcap cap_net_raw,cap_net_admin=eip /usr/bin/sniffnet` | `Cargo.toml` `[package.metadata.generate-rpm] post_install_script` | — |

**What Sniffnet does not do** (verified by grep): it decodes **no application payloads** — no DNS question/answer parsing, no TLS SNI, no HTTP host; a connection's name is the **reverse DNS of the remote IP**, which for CDNs and clouds is usually useless (`*.1e100.net`, `ec2-…`). It has no per-process byte counters from the OS (only port→PID lookups while packets flow), no anomaly detection, no threat feeds, no history across runs. theuth's `formats-netcap` already decodes DNS, TLS SNI/ALPN, HTTP host/method/status and DHCP, so a theuth design is a superset, not a port.

### 1.3 Crates (from Sniffnet's `Cargo.toml`/`Cargo.lock`, licences from crates.io)

| Crate | Version in Sniffnet | Licence | Reusable for theuth? |
|---|---|---|---|
| pcap | 2.5.0 | MIT OR Apache-2.0 | yes — libpcap/Npcap binding (but links `wpcap.dll`/`libpcap.so` at load time, see §4.10) |
| etherparse | 0.21.0 (latest 0.21.1) | MIT OR Apache-2.0 | already pinned `=0.21.1` in `formats-netcap` |
| sniffnet-packet-parser | 0.2.1 | MIT OR Apache-2.0 | possible, but `formats-netcap::decode` already covers more |
| maxminddb | 0.33.0 (latest 0.34.0) | ISC | yes |
| listeners | 0.6.1 | MIT | yes for zero-permission socket→PID; same author as Sniffnet |
| dns-lookup | 4.0.2 | MIT OR Apache-2.0 | yes (rDNS via the OS resolver) |
| surge-ping | 0.9.1 | MIT | optional (latency) |
| prefix-trie | 0.10.2 | MIT OR Apache-2.0 | yes (CIDR lists) |
| ipnet | 2.12.2 | MIT OR Apache-2.0 | yes |
| phf / phf_codegen | 0.14.0 | MIT | yes (static service table) |
| picon | 0.1.0 | MIT | maybe (app icons) |
| iced, plotters, plotters-iced2, rodio, rfd | 0.14 / 0.3.7 / … | MIT | no — GUI only |
| nom | 8.0.0 | MIT | only for an IPFIX collector |
| confy, clap, reqwest, tokio, serde | — | MIT/Apache | theuth has its own |

Data inside Sniffnet: **GeoLite2 mmdbs** (MaxMind GeoLite EULA + CC BY-SA 4.0, see §3.6) and **nmap-services** (part of Nmap, under the Nmap Public Source License — not an OSI licence; theuth should build its service table from the **IANA Service Name and Transport Protocol Port Number registry** instead **[licence reading, not legal advice]**).

### 1.4 GUI-only vs reusable logic

- Reusable *ideas*, all small: the 1 s tick aggregation, the service-score rule, the port→PID cache with retry/expiry, the CIDR blacklist, threshold/favourite/blacklist notification rules, the IPFIX collector.
- GUI-only: every page, the thumbnail window, palettes, sounds, translations.
- Not worth importing as code: the app crate has no lib target and the logic is entangled with iced types. theuth reimplements the ~1,500 lines of logic it needs on top of `formats-netcap` (which it owns, AGPL) and takes only the leaf crates (pcap, maxminddb, listeners, prefix-trie, phf).

## 2. Part 2 — Capture and observation backends per OS

Two families everywhere: **observation without capture** (OS connection tables, per-process counters, resolver logs; no driver, mostly no admin) and **packet capture** (needs a privilege grant once). The design leans on the first family for the four headline questions and uses capture for depth.

### 2.1 Windows

| Backend | Layer | Admin? | Install / driver | Licence & redistribution | Process ID? | Rust | Notes |
|---|---|---|---|---|---|---|---|
| **Npcap** (free) | link (Ethernet, loopback, 802.11 raw with monitor mode) | install needs admin; capture can be restricted to admins at install | separate installer, signed NDIS LWF driver | **"not open source software and may not be redistributed … without special permission"; free edition "usually limited to installation on five systems"** ([LICENSE](https://github.com/nmap/npcap/blob/master/LICENSE)); no silent installer in the free edition | no | `pcap` 2.5.0 (MIT/Apache) | Best compatibility (BPF, pcapng, Wireshark parity). theuth may *use* a user-installed Npcap, not ship it. |
| **Npcap OEM** | same | same | silent installer | **Redistribution licence: $79,980 perpetual + $19,980/yr, or $11,980/quarter (large); $59,980 / $8,980 (mid-size)** ([OEM page](https://npcap.com/oem/redist.html)) | no | `pcap` | Only if theuth becomes a commercial bundle. |
| **WinPcap** | link | admin | unmaintained since 2013 (4.1.3), NDIS 5 | BSD-style | no | `pcap` | Dead; do not use. **[from general knowledge; not re-verified today]** |
| **pktmon** (in-box) | link (per component: NIC, vSwitch, filters; Ethernet / Wi-Fi / MBB media) | **yes** | none — `pktmon.exe` in Windows since build 19041 (Windows 10 2004) and Windows 11/Server ([overview](https://learn.microsoft.com/en-us/windows-server/networking/technologies/pktmon/pktmon)) | Microsoft, signed, in-box | no (packet events carry component IDs, not PIDs) | **`pktmon` 0.6.2 crate (MIT, small, 12★)** wraps `Pktmonapi.dll`; `ferrisetw` for ETW | `pktmon start --capture --comp nics -m real-time` streams; logs convert with `pktmon etl2pcap` → pcapng ([pktmon start](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/pktmon-start), [etl2pcap](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/pktmon-etl2pcap)). The programmatic API `Pktmonapi.dll` (`PacketMonitorCreateRealtimeStream`, multisession, packet-streaming) has **no SDK header; load with `LoadLibrary`/`GetProcAddress`**; docs list *minimum server: Windows Server 2022 with the 6B update*, minimum client left blank ([API](https://learn.microsoft.com/en-us/windows/win32/pktmon/pktmon)) — **which Windows 10/11 builds ship the DLL is [unverified]: check on P50**. Fallback: the ETW path below. |
| **ETW `Microsoft-Windows-NDIS-PacketCapture`** | link (frames inside ETW events, truncated by `PacketTruncateBytes`) | yes | none (`netsh trace start capture=yes` is the CLI front end) | in-box | no | `ferrisetw` 1.2.0 (MIT OR Apache-2.0), `windows` | Live consumption works ([etwrealtime example](https://github.com/packetzero/etwrealtime)); offline `.etl` → pcapng with [`microsoft/etl2pcapng`](https://github.com/microsoft/etl2pcapng) (MIT). Fragile: one ETW session per consumer, event schema per OS build. |
| **WinDivert 2.2** | IP (network layer; no Ethernet header) in `WINDIVERT_FLAG_SNIFF` mode; FLOW, SOCKET, REFLECT layers for events | **yes** (driver loads on first `WinDivertOpen`) | ship `WinDivert.dll` + `WinDivert64.sys` beside the app; "the pre-built drivers … are already digitally signed"; auto-uninstalled at reboot ([docs](https://reqrypt.org/windivert-doc.html)) | **LGPLv3 or GPLv2** — AGPL-compatible (LGPLv3); dynamic DLL keeps it clean | **yes at FLOW and SOCKET layers** ("PID? ✔"), not at NETWORK layer | `windivert` 0.6.0 / `windivert-sys` 0.10.0 (LGPL-3.0-or-later) | Gives per-flow process attribution that pktmon lacks. Risks: a third-party kernel driver; widely used by cheats/proxies so some AV products flag it **[reported, unverified today]**; behaviour under Memory Integrity / Smart App Control **[unverified]**. |
| **Raw socket `SIO_RCVALL`** | IP | **yes** ("Setting this IOCTL requires Administrator privilege") | none | in-box | no | `windows`/`socket2` | One socket per interface and address family; since Windows 7 also sees locally sent packets ([SIO_RCVALL](https://learn.microsoft.com/en-us/windows/win32/winsock/sio-rcvall)). Windows Firewall interplay and missing loopback make it the weakest option. |
| **WFP** (Windows Filtering Platform) | callouts / net events | yes; kernel callouts need a driver | user-mode `FwpmNetEventSubscribe` gives allow/drop events with app id | in-box | yes (app id) | `windows` | Good for "who connected where" events (classify-allow audits) without capture **[audit-event details unverified]**. |
| **`GetExtendedTcpTable` / `GetExtendedUdpTable`** | socket table | **no** | none | in-box | **yes (owning PID)** | `listeners`, `netstat2` 0.11 (MIT OR Apache-2.0) | Zero-permission "what is talking now" — the basis of `net_connections`. Snapshot only; short-lived UDP is missed. ([GetExtendedTcpTable](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable)) |
| **ETW `Microsoft-Windows-Kernel-Network`** | per-process TCP/UDP send/recv events with bytes | yes | none | in-box | **yes** | `ferrisetw` | The Windows equivalent of `nettop`: per-process bandwidth without capturing payloads **[event fields from general knowledge; verify]**. |

**Recommendation (D1).** *No-install default*: connection table + DNS client (§2.5) + interface counters, zero admin. *One UAC, nothing installed*: a theuth Windows service runs **pktmon** (link-layer, pcapng, Microsoft-signed) plus the Kernel-Network and DNS-Client ETW sessions, and correlates flows to PIDs through the connection table. *Best fidelity*: **Npcap when present** (detected by `wpcap.dll` in `%SystemRoot%\System32\Npcap`), optional **WinDivert** add-on for exact per-flow PIDs.

### 2.2 macOS

| Backend | What | Privilege | Measured / sourced |
|---|---|---|---|
| **BPF `/dev/bpf*`** via libpcap | link-layer capture on any interface | read access to `/dev/bpf*`; macOS devfs can't persist permissions, so Wireshark ships the **ChmodBPF** LaunchDaemon that chgrps the devices to `access_bpf` at boot ([libpcap README.macos](https://github.com/the-tcpdump-group/libpcap/blob/master/doc/README.macos), [ChmodBPF script](https://github.com/wireshark/wireshark/tree/master/packaging/macosx/ChmodBPF)) | **[measured]** on 333: `/dev/bpf*` are `root:access_bpf crw-rw----`, `org.wireshark.ChmodBPF.plist` is installed, user `sky` is in `access_bpf`, and `tcpdump -i en0` captures as the user without sudo. |
| **pktap** pseudo-interface | multi-interface capture whose PKTAP/pcapng headers carry **process ID, command name, effective PID/name, service class, direction, flow id** per packet; `tcpdump -k NP` prints them, `-Q "proc = 'Some App'"` filters on them (`man tcpdump`, [LINKTYPE_PKTAP](https://www.tcpdump.org/linktypes/LINKTYPE_PKTAP.html)) | **root**: creating the interface needs `SIOCIFCREATE` | **[measured]** `tcpdump -i pktap,all` as `sky` (in `access_bpf`): `ioctl(SIOCIFCREATE): Operation not permitted`. So per-packet process attribution on macOS needs a root helper. Whether a user can open a pktap interface a root helper created earlier is **[unverified]**. theuth's `decode()` has no `DLT_PKTAP` (258) arm today. |
| **`nettop` / NetworkStatistics.framework** | per-process and per-socket byte counters, all processes | **none** | **[measured]** `nettop -P -L 1 -x -J bytes_in,bytes_out` as `sky` lists 43 processes including root daemons (`launchd`, `apsd`, `mDNSResponder`). The framework is private (`NStatManagerCreate`, `NStatManagerAddAllTCPWithFilter`, … per [this teardown](https://www.greatone.tech/blog/macos-per-process-network-stats/)); one app removed its in-process use after crashes and a spin-looping `nettop` child burning 1.4 cores ([Pier postmortem](https://mahui.me/en/blog/pier-network-monitor-postmortem/)). Recommendation: run `nettop -L N -s 1 -x -J …` as a bounded sampler under a pty, not the private framework. |
| **`proc_pidinfo` / `proc_pidfdinfo` (libproc)** | socket → PID, 5-tuple per fd | unprivileged for own processes; root for others | **[measured]** `lsof -nP -i` as `sky` shows only `sky`'s 191 sockets. `listeners` and `libproc` 0.15 (MIT) use this. Good enough for "what is *this app* connecting to?" for user apps. |
| **Network Extension `NEFilterDataProvider`** | per-flow allow/deny with source app audit token; can see flows of every app | system extension + `com.apple.developer.networking.networkextension` (content-filter-provider) entitlement, Developer ID, user approval in System Settings ([docs](https://developer.apple.com/documentation/networkextension/nefilterdataprovider)) | Heavy; Little Snitch-class. Not phase 1. |
| **Unified log, mDNSResponder** | every resolver request with **client pid and process name**, query type, result reason | none to read (`log show/stream`) | **[measured]** `log show --predicate 'process == "mDNSResponder"'` as `sky`: `getaddrinfo stop -- hostname: <mask.hash: '…'>, client pid: 1360 (WhatsApp)`, `reason: nxdomain`. **Hostnames are hashed** unless private logging is enabled (a configuration profile with `Enable-Private-Data`, user-installable, admin approval) **[profile mechanics unverified today]**. Still usable unredacted: per-app query counts, NXDOMAIN bursts, timing — and the hash is stable within a boot, so "new domain" and "unique-subdomain rate" heuristics work on hashes. |
| **SMAppService** daemon | ship a launchd daemon inside the app bundle, registered by the app; user approves in System Settings → Login Items | admin approval once | theuth already uses `SMAppService.loginItem` for the companion (`crates/desktop/src/companion/login_item.rs:1-87`); the `.daemon(plistName:)` variant is the sanctioned privileged-helper path (macOS 13+) ([Apple](https://developer.apple.com/documentation/servicemanagement/smappservice)). |
| **`rvictl`** | Remote Virtual Interface: capture an iPhone/iPad's traffic from a Mac over USB (`rvi0`) | Xcode tools + BPF | **[measured]** `/Library/Apple/usr/bin/rvictl` present on 333. This is the honest iOS answer (§2.4). |

### 2.3 Linux

| Backend | What | Privilege | Notes |
|---|---|---|---|
| **AF_PACKET** via libpcap (`TPACKET_V3` ring) | link-layer, all interfaces (`any` → SLL2) | `CAP_NET_RAW` (+ `CAP_NET_ADMIN` for promisc) ([capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html)) | Sniffnet setcaps its whole binary; theuth should setcap a **small helper** (`theuth-netcapd`), never `t` itself — a capability on the engine binary would extend to every tool it runs. |
| **`/proc/net/{tcp,udp}{,6}` + `/proc/<pid>/fd`** | socket inode → PID | unprivileged for own processes; root / `CAP_SYS_PTRACE` for others' fds | What `listeners` does. |
| **sock_diag (`NETLINK_SOCK_DIAG`, `inet_diag`)** | fast socket dump with inode, uid, TCP info (bytes acked/received) | unprivileged | No PID; join with `/proc` fd inodes ([sock_diag(7)](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html)); `netlink-packet-sock-diag` 0.5.0 (MIT). |
| **eBPF (aya)** | kprobes on `tcp_sendmsg`/`tcp_cleanup_rbuf`/`udp_sendmsg`, cgroup_skb, or a socket filter → exact per-PID bytes and DNS packets with PID | `CAP_BPF` + `CAP_PERFMON` (5.8+) or root | `aya` 0.16.0 (MIT OR Apache-2.0), pure Rust, CO-RE. Best Linux fidelity; a phase-3 add-on in the same helper. |
| **systemd-resolved `monitor`** | stream of local resolutions: question, transport, answers, **client PID, UID, cgroup** ([resolvectl](https://www.freedesktop.org/software/systemd/man/latest/resolvectl.html)); varlink `io.systemd.Resolve.Monitor` | root (varlink socket) | Zero-capture DNS with attribution on resolved distros; PID needs a recent systemd (v257+ per [sdvarlink](https://rossedman.io/sdvarlink/examples/dns-monitor/)) **[exact version unverified]**. |

### 2.4 iOS (and Android)

iOS has no packet capture, no BPF, no other-app socket tables. Options, in order of realism:
1. **Show, don't capture**: the iOS app renders the deck and cards of the user's Mac/PC/Linux engines through the mesh — the normal case.
2. **`rvictl` from a paired Mac**: plug the iPhone into the Mac, `rvictl -s <UDID>`, and the Mac engine's capture runs on `rvi0` — full packet view of the phone, with the Mac's helper.
3. **App Privacy Report export**: Settings → Privacy & Security → App Privacy Report → "Save App Activity" gives an `.ndjson` of per-app domain contacts; `net_import` can read it **[format details unverified]**.
4. A `NEPacketTunnelProvider` on-device VPN (Lockdown-style) — needs the Network Extension entitlement, an app extension and battery budget; out of scope.

Android (if ever): `VpnService` is the only non-root route; same "show from the mesh" answer.

### 2.5 DNS: sources, "fishy" heuristics, lists

**Sources** (best first):

| Source | OS | Gives | Privilege |
|---|---|---|---|
| Resolver log: DNS-Client ETW (`Microsoft-Windows-DNS-Client`, `{1C95126E-7EEA-49A9-A3FE-A378B03DDB4D}`, event **3008** = query completed with results, used by NirSoft DNSLookupView, [ghacks](https://www.ghacks.net/2021/08/12/log-all-dns-activity-on-your-windows-pcs-with-dnslookupview/)) | Windows | name, type, status, answers, PID in the event header | admin for a realtime ETW session **[event 3006/3020 fields unverified]**; the `Microsoft-Windows-DNS-Client/Operational` channel is off by default |
| Resolver log: mDNSResponder unified log | macOS | client pid + name, type, nxdomain/no-data reasons; names hashed by default | none **[measured]** |
| Resolver log: `resolvectl monitor` | Linux (resolved) | full question/answers + PID/UID/cgroup | root |
| Packet decode of UDP/TCP 53, 5353 (mDNS), 5355 (LLMNR) | all | full queries/answers, resolver IP, TTLs, rcodes; process only by joining the socket table at that moment | capture |
| DoH / DoT detection | all | TLS to port 853 = DoT; TLS SNI or IP in a public-DoH list on 443 = DoH; HTTP/3 to known resolvers | capture (SNI) or connection table (IP) |
| OS cache snapshot (`Get-DnsClientCache`, `dscacheutil -cachedump` (admin), resolved `--statistics`) | all | recently resolved names | mostly none |

**Heuristics for "anything fishy?"** (each finding carries a `reason` string and the evidence rows):

| Finding | Rule (initial thresholds, tunable) |
|---|---|
| DGA-looking name | registrable label ≥ 10 chars **and** Shannon entropy ≥ 3.5 bits/char **and** bigram log-likelihood under an English+tech-words model below the 1st percentile of a top-sites baseline; or consonant run ≥ 5 and digit ratio ≥ 0.3. Suppress known CDN patterns (`*.cloudfront.net`, `*.akamaiedge.net`, …). |
| NXDOMAIN burst | ≥ 20 NXDOMAIN from one process (or one resolver client) in 60 s, or NXDOMAIN ratio ≥ 50 % over ≥ 30 queries — classic DGA beaconing. |
| Tunnelling | any label ≥ 52 chars, or name ≥ 180 chars; TXT/NULL/CNAME-heavy query mix (> 30 % TXT for a domain); > 50 unique subdomains of one parent in 5 min; high per-domain query bytes. |
| Newly seen domain | first time this registrable domain appears in the local history (theuth keeps a 90-day seen-set); optionally domain age via RDAP (off by default — it leaks the name). |
| Resolver bypass | DNS (53/853) to a server that is not the OS-configured resolver; or TLS SNI / IP in a public DoH list from a process that is not a browser the user allowed. |
| Known-bad | registrable domain or answer IP in an enabled threat list. |
| Rebinding / private answers | public name resolving to RFC1918/loopback. |
| Fast flux | ≥ 5 distinct A records with TTL ≤ 300 across ≥ 3 ASNs in an hour. |

**Lists** (downloaded at runtime, never bundled, each with its licence shown in Settings):

| List | Content | Licence / terms (checked 2026-12-17) |
|---|---|---|
| abuse.ch **Feodo Tracker** IP blocklist, **SSLBL** | botnet C2 IPs, malicious TLS cert fingerprints | **CC0**, commercial and non-commercial ([abuse.ch terms](https://abuse.ch/terms-of-use/)) |
| abuse.ch **URLhaus**, **ThreatFox** | malware URLs/domains/IOCs | free **Auth-Key required**, fair-use limits sized for "non-commercial or non-profit purposes" (terms effective 2025-11-04, updated 2026-10-21) ([URLhaus API](https://urlhaus.abuse.ch/api/)) — fine for a personal tool; each user gets their own key via `secret_request` |
| **Spamhaus DROP / DROPv6 / ASN-DROP** | hijacked / criminal netblocks and ASNs, JSON | free download ([Spamhaus](https://www.spamhaus.org/blocklists/do-not-route-or-peer/)) — **licence text not reviewed [unverified]** |
| **StevenBlack/hosts** | ads/malware hosts | MIT (repo); upstream sources carry their own terms |
| **hagezi/dns-blocklists** (TIF) | threat-intel domains | GPL-3.0 — fine as runtime data |
| **dibdot/DoH-IP-blocklists** | public DoH domains + IPv4/IPv6, regenerated hourly | GPL-3.0 |
| User lists | IP/CIDR/domain text files (Sniffnet format) | the user's |

## 3. Part 3 — theuth design

### 3.1 What theuth already has (bd/main `d720f9d1c`)

| Piece | Where | Use for netmon |
|---|---|---|
| **`formats-netcap`** (AGPL, 5,047 lines; deps `pcap-file =3.0.0`, `etherparse =0.21.1`) | `crates/formats-netcap/src/` | `decode::decode(dl, data, orig_len)` (`decode.rs:392`) decodes Ethernet/raw/SLL/SLL2/802.11 into L4 + `App::{Dns, Http, Tls, Dhcp, Modbus}`; `Analysis::add(&Frame, &Decoded)` (`analysis.rs:234-373`) is already a **streaming** accumulator: flows (`FlowKey` canonical, bidirectional, `MAX_FLOWS` 500k), hosts, conversations, DNS names with answers, SNI, ALPN, TLS versions, HTTP hosts/methods/status, DHCP clients, a per-category time `Series`, resets/SYNs/retransmissions. `filter.rs` is a display-filter language; `charts.rs` draws throughput / protocol / conversation / flow SVGs; `capture.rs:456-582` `CapWriter` writes pcap/pcapng; `anon.rs` anonymises. Registered as `file_inspect` / `file_query` (modes `packets, flows, dns, http, tls, dhcp, modbus, stats, conversations` — `ops.rs:199`) / `file_render` / `file_convert` / `file_diff` / `file_edit` through `formats-tools` (`crates/formats-tools/src/lib.rs:64-65`, feature `formats-netcap` in `crates/theuth/Cargo.toml:147`). |
| Sensors (design 40) | `crates/agent/src/sensor/mod.rs`, `crates/schedule/src/lib.rs:3957 list_sensors` | `check(state, args) → {fire, payload ≤ 4 KiB, state ≤ 16 KiB, next}`; Monty profile allows only `http_request`, `read_file`/`glob`/`list_dir`, `knowledge_search`, and declared read-only MCP tools (`# mcp:`, 40 §4.7). Built-ins are written by `SensorRunner::install_builtins` (`mod.rs:502`); a plugin may write a file a sensor reads (the `dreaming.py` pattern, 40 §4.5). |
| Decks (design 229) | `crates/decks`, `crates/document/src/deck` | Live sections (`json_render` with `data_key`/`bind`, `openui`, strict-CSP `html`), Monty script with interval/cron/triggers, **native mesh sources**: a `DeckSourceRuntime` on another engine ingests into the deck's home with epochs, dedup and an offline spool (229 §3.2) — exactly the "watch the Windows box from the Mac" shape. |
| Attention inbox | `crates/roster/src/attention.rs:192-214` `AttentionKind`, `RegisterSource` (`:839`) | Add `AttentionKind::Net` through a `Source`, like `UnpinnedRoutineSink` (`:845`). Notifications are engine-pushed only (42, owner ruling 2026-12-01). |
| Visual catalog | json-render: `LineChart`, `AreaChart`, `Sankey`, `Treemap`, `Table`, `MetricGrid`, `Timeline`, `Graph`, `Heatmap`, `Sparkline`, `Alert` | No map component exists; the world map is an `html` deck section or a new `GeoMap` component (§3.3). |
| Tool risk tiers | `crates/tools/src/lib.rs:228` `Risk::{ReadOnly, Mutating, Destructive}` | Observation tools `ReadOnly`; capture start `Mutating`; helper install needs the owner. |
| Plugin model | `runtime::Plugin { name, declare_wire, start }` (`crates/runtime/src/lib.rs:588`) | New crate `netmon` = one plugin: actor + tools + sensor file + attention source. |
| macOS bundle services | `SMAppService.loginItem` for the companion (`crates/desktop/src/companion/login_item.rs`); TCC prompts handled for Screen Recording / Accessibility (`crates/winstream/src/macos/mod.rs:486,882`) | Same pattern for `SMAppService.daemon` + a status probe (`not_registered · enabled · requires_approval`). |
| Windows install | NSIS, `installMode: currentUser` (`crates/desktop/tauri.windows.conf.json:15`) — **no admin today** | The capture service needs a one-time elevated step (§3.4). |
| Mesh RPC forwarding | `crates/agent/src/rpc_forward.rs` (forward over `theuth/rpc/1`) and `guard_gate.rs` reading an `engine` argument | `net_*` tools take `engine` and run where the traffic is. |
| Sandbox crate | `crates/sandbox` is *make an engine* (SSH/Docker/VMs), not a privilege broker; `crates/guard` is unprivileged namespaces | Nothing to reuse for privilege; the helper is new. |

### 3.2 Architecture

```mermaid
flowchart TB
  subgraph eng["theuth engine (unprivileged, per machine)"]
    tools["net_* tools<br/>(ReadOnly / Mutating)"]
    actor["NetmonActor<br/>flow table · DNS log · rollups<br/>(formats-netcap Analysis, streaming)"]
    obs["Observers (no privilege)<br/>socket table · per-proc counters<br/>resolver logs · iface counters"]
    enrich["Enrich<br/>rDNS cache · DB-IP mmdb · lists<br/>service table · heuristics"]
    store[("netmon.sqlite<br/>1 min rollups 30 d<br/>seen-domains 90 d<br/>findings")]
    sensor["sensors/net_watch.py<br/>reads netmon/watch.json"]
    att["Attention source<br/>AttentionKind::Net"]
    deck["Network deck<br/>(live sections)"]
  end
  subgraph helper["theuth-netcapd (opt-in, privileged, tiny)"]
    cap["capture backend<br/>BPF/pktap · AF_PACKET/eBPF<br/>pktmon/ETW · Npcap · WinDivert"]
  end
  cap -- "frames + metadata<br/>local socket, peer-cred checked" --> actor
  obs --> actor
  actor --> enrich --> actor
  actor --> store
  actor --> tools
  actor --> sensor
  actor --> att
  actor --> deck
  other["another engine (P50, Linux box)"] -- "mesh: tool forward /<br/>deck source ingest" --> deck
  actor -- "ring buffer → pcapng artifact" --> art["artifact store<br/>(opens in file_* tools)"]
```

Principles:
1. **Engine stays unprivileged.** The helper does only: open capture handle → apply BPF → stream frames (`(ts, iface, dlt, orig_len, bytes, opt pid/comm)`) → stop. It parses nothing, writes nothing, has no network access, accepts commands only from the engine's UID (`SO_PEERCRED` / `LOCAL_PEERCRED` / named-pipe client SID), and its whole command set is `list_ifaces | start{iface, bpf, snaplen, want_pid} | stop | status`. Parsing untrusted packets happens in the unprivileged engine (memory-safe Rust, `etherparse`).
2. **One accumulator.** Live frames go through the same `decode()` + `Analysis::add()` that `file_*` uses on files, so a live capture, a saved pcapng and an imported file answer the same queries. `formats-netcap` gains a small `live` module: a time-windowed `Analysis` (rolling 1 s buckets), eviction of idle flows, and per-flow `pid/process` fields.
3. **Observation first.** Every tool answers something with zero permissions and says which sources it used (`sources: ["socket_table", "nettop", "mdns_log"]`) and what it could not see (`blind_spots: ["other users' sockets", "DNS names (hashed)"]`).
4. **Local only.** No upload; enrichment never sends a captured address anywhere (§3.7).

### 3.3 (a) Agent tools

All tools take optional `engine` (mesh node name/id; default this engine) and return a `content` text render plus structured JSON; tables cap at 200 rows with `next_offset`. Names follow theuth's `noun_verb`-less style (`net_*`).

| Tool | Risk | Parameters | Returns | Needs |
|---|---|---|---|---|
| `net_status` | ReadOnly | — | backends available per tier (`observe`, `capture`, `pid_per_packet`), helper state, permissions missing with the one-line fix, DB/list versions and ages | none |
| `net_connections` | ReadOnly | `process?` (name/pid/glob), `state?` (`established,listen,…`), `proto?`, `remote_only=true`, `resolve=true`, `group_by?` (`process`\|`host`\|`country`\|`asn`) | one row per socket: `pid, process, path, proto, local, remote, state, remote_host (rDNS / last DNS answer), country, asn, as_name, service, threat_hits[]`; when grouped, counts | none (own user's sockets on macOS/Linux; all on Windows) |
| `net_usage` | ReadOnly | `window` (`1m`…`30d`), `group_by` (`process`\|`host`\|`domain`\|`country`\|`asn`\|`service`\|`interface`), `top=10`, `direction?` | top talkers with bytes in/out, rates, share; `series` (bytes per bucket) for charts | none for per-process (nettop / ETW Kernel-Network [admin] / eBPF or `/proc` sampling), capture for host-level detail |
| `net_dns` | ReadOnly | `window`, `process?`, `domain?`, `only_findings=false`, `include_answers=true` | queries: `ts, process, pid, name (or hash), type, rcode, answers[], resolver, transport (udp/tcp/dot/doh)`, plus `findings[{kind, severity, reason, evidence[], first_seen}]` | resolver logs (none on macOS, admin on Windows/Linux) or capture |
| `net_lookup` | ReadOnly | `targets[]` (IPs, domains, CIDRs, ASNs) , `rdns=true`, `whois=false` | per target: `rdns, forward answers, country, asn, as_name, bogon/private, service guesses, list_hits[{list, entry, licence}], first_seen/last_seen locally, processes that contacted it` | none (whois/RDAP only when `whois=true`, which sends the target out — the tool says so) |
| `net_new` | ReadOnly | `since` (`today`, ISO time), `kind` (`destinations`\|`domains`\|`processes`\|`countries`\|`asns`) | things first seen since `since`, each with first process, bytes, list hits — answers *"did anything new start talking to the internet today?"* | none (needs the history store running since before `since`) |
| `net_capture` | Mutating | `action` (`start`\|`stop`\|`status`\|`list`), `iface?` (`auto`), `filter?` (BPF), `duration?`, `max_bytes?`, `ring?` (`{files, size}`), `snaplen=262144`, `want_pid=true`, `name?` | `start`: `{capture_id, backend, iface, pid_attribution: per_packet|per_flow|socket_join|none}`; `stop`: pcapng artifact id (opens in `file_*`), packet/drop counts, a summary card | helper or existing BPF/CAP_NET_RAW access |
| `net_flows` | ReadOnly | `source` (`live`\|`<capture_id>`\|artifact/path), `filter?` (theuth display filter, `filter.rs`), `group_by`, `metrics` (`bytes,packets,flows,duration,retrans`), `bucket?` | grouped rows and time series; with `group_by: ["process","host","country"]` emits Sankey-ready triples | capture or a file |
| `net_watch` | Mutating | `action` (`arm`\|`list`\|`disarm`), `rule` (§3.5), `notify` (`inbox`\|`routine:<name>`\|`both`), `name` | writes the rule to `netmon/watch.json`, drafts the routine with `routine_draft` when a prompt should run | none / capture per rule |
| `net_import` | ReadOnly | `path` (pcap/pcapng, IPFIX dump, iOS App Privacy Report ndjson, Windows `.etl`) | loads into the same store as a named source | none |
| `net_lists` | Mutating | `action` (`list`\|`enable`\|`disable`\|`update`\|`add_file`), `list` | lists with licence, size, age, entries | network for updates |

Rendering: each tool's result carries a `card` (json-render) the agent can return inline — `MetricGrid` (status/totals), `Table` (connections, top talkers), `Sankey` (app→host→country), `LineChart`/`AreaChart` (bytes over time), `Timeline` (DNS findings), `Alert` (threat hit).

Example — *"what's using my bandwidth?"*:

```json-render
{ "root": "c", "elements": {
  "c": {"type":"Card","props":{"title":"What is using my bandwidth"},"children":["m","s"]},
  "m": {"type":"MetricGrid","props":{"items":[
    {"label":"Down (5 min)","value":"1.9 GB","trend":"up"},
    {"label":"Up (5 min)","value":"212 MB"},
    {"label":"Top app","value":"Dropbox 61%"},
    {"label":"New destinations","value":"3"}]}},
  "s": {"type":"Sankey","props":{"title":"Last 5 min — app → service → country","unit":"MB","nodes":[
    {"id":"dbx","label":"Dropbox","stage":0},{"id":"saf","label":"Safari","stage":0},
    {"id":"dbxs","label":"dropbox.com","stage":1},{"id":"yt","label":"googlevideo.com","stage":1},
    {"id":"us","label":"US","stage":2},{"id":"de","label":"DE","stage":2}],
   "flows":[{"from":"dbx","to":"dbxs","value":1180},{"from":"saf","to":"yt","value":640},
    {"from":"dbxs","to":"us","value":1180},{"from":"yt","to":"de","value":640}]}}
} }
```
(illustrative numbers)

### 3.4 (b) Display layers

1. **Inline cards** (above) — every tool result.
2. **Network deck** — a built-in deck template `network` (one per engine, or one deck with mesh sources for several machines). Sections:
   - `MetricGrid` header: rates in/out, active connections, processes online, findings today, capture state.
   - `AreaChart` bandwidth in/out per second for 5 min / per minute for 24 h, stacked by top 5 processes.
   - `Table` connections grouped by app (expand → remote host, country flag, ASN, service, bytes, threat badge).
   - **World map**: `html` section (strict CSP: embed a ~100 KB Natural Earth 110m TopoJSON — public domain — and draw arcs from "here" to country centroids sized by bytes; no CDN). A native `GeoMap` json-render component is the better long-term answer and also serves non-network decks.
   - `Sankey` app → host/domain → country (top 30 flows).
   - DNS log `Table` with anomaly badges (`Alert` severity colours), plus a `Timeline` of findings.
   - Controls (deck interactive actions, 229 §2.4): start/stop capture (calls `net_capture`, approval-gated), pause, window, group-by.
   The deck script is Monty calling `net_*` tools at 1–5 s; heavy aggregation stays in the engine actor, so the script only reads snapshots.
3. **Desktop pane** — `show_view('/decks/<network deck>')`; no new route needed. A **companion rail chip** (macOS/Windows) shows the live rate and a dot when a finding is open — a later, small addition to 130/134 surfaces.
4. **Thumbnail parity** — Sniffnet's always-on-top mini window maps to the companion chip, not a new window.

### 3.5 Watchers and alerts (`net_watch`)

Rules (JSON, stored at `<data_dir>/netmon/watch.json`, evaluated in the engine actor every second against the live state):

| Rule kind | Example | Fires when |
|---|---|---|
| `new_destination` | `{scope:"process", process:"*"}` | a process contacts a registrable domain/ASN it never contacted before (after a 7-day learning window) |
| `new_process_online` | `{}` | an executable never seen online opens an outbound connection |
| `threshold` | `{metric:"bytes_out", group:"process", over:"500MB", window:"10m"}` | Sniffnet's data threshold, per group |
| `list_hit` | `{lists:["feodo","urlhaus","user:blocked.txt"]}` | Sniffnet's blacklist alert, extended to domains |
| `dns_finding` | `{kinds:["dga","tunnel","nxdomain_burst","bypass"], min_severity:"medium"}` | a §2.5 finding |
| `favourite` | `{hosts:[…], processes:[…]}` | Sniffnet's favourite-transmitted |
| `country` / `asn` | `{not_in:["US","DE"]}` | traffic to unexpected places |

Delivery:
- The engine writes the newest unacknowledged events into `netmon/watch.json` and the bundled sensor `sensors/net_watch.py` (Monty, no tools needed — the `dreaming.py` pattern) returns `{fire, payload}` with the envelope `subject=net/<rule> events=<kinds>` so a user routine (`when: net_watch.py rule=…`) runs a prompt: *"look into it, summarise, and tell me if it matters"*.
- `list_hit` and `dns_finding ≥ high` also raise **`AttentionKind::Net`** directly (no model call), titled with the process and host, with *Open deck*, *Look into it* (starts a session with the evidence), *Mute rule for 24 h*.
- No webhooks: theuth's own push (42) reaches the phone.

### 3.6 (c) Permissions UX per OS

| Tier | macOS | Windows | Linux |
|---|---|---|---|
| **0 — nothing granted** | connections of the user's processes (`proc_pidfdinfo`), **per-process bytes for all processes (`nettop`)** **[measured]**, DNS via mDNSResponder log (per-app, names hashed) **[measured]**, interface counters | **all sockets with PIDs** (`GetExtendedTcpTable`), interface counters, DNS cache (`Get-DnsClientCache`) | user's sockets (`/proc`), `sock_diag` all sockets without PID, interface counters, `resolvectl statistics` |
| **1 — one grant, no install** | BPF via ChmodBPF if already installed (Wireshark) **[measured on 333]**; else unified-log private data profile for DNS names | UAC "run elevated" once → installs the **theuth Netmon service** (LocalSystem, `sc` start-on-demand) → pktmon + DNS-Client ETW + Kernel-Network ETW | `pkexec` once → `setcap cap_net_raw,cap_net_admin+ep` on `theuth-netcapd` (or a systemd unit) |
| **2 — helper** | `SMAppService.daemon` `theuth-netcapd` (root) → BPF on any iface + **pktap per-packet PIDs** + `dscacheutil` | same service + optional WinDivert (per-flow PIDs) or user-installed Npcap | helper + `CAP_BPF`/`CAP_PERFMON` → eBPF per-PID bytes and DNS with PID; `resolvectl monitor` |
| **3 — heavy (later, maybe never)** | Network Extension content filter | WFP callout driver | — |

One-time prompts: `net_status` reports what's missing; the agent offers a single card ("Enable packet capture on this Mac — needs your admin password once") that triggers the platform flow; the desktop app performs it (helper registration is the app's job, as with the companion login item). The tool never escalates by itself; installation runs through the normal approval path (`Destructive`-tier, owner only), and `net_status` exposes an uninstall action.

### 3.7 (d) Geo/ASN data

| Database | Licence | Size (Dec 2026) | Update | Account? | Verdict |
|---|---|---|---|---|---|
| **DB-IP IP-to-Country Lite** (mmdb) | **CC BY 4.0**, "free … in your application, provided you give attribution to DB-IP.com" ([DB-IP](https://db-ip.com/db/download/ip-to-country-lite)) | 4.2 MB gz **[measured]** | monthly | no | **default** |
| **DB-IP IP-to-ASN Lite** (mmdb) | CC BY 4.0 | 5.3 MB gz **[measured]** | monthly | no | **default** |
| DB-IP City Lite | CC BY 4.0 | 59.5 MB gz **[measured]** | monthly | no | optional (city arcs on the map) |
| MaxMind GeoLite2 Country/ASN (what Sniffnet embeds) | GeoLite EULA + CC BY-SA 4.0; EULA requires using updates and **destroying old versions within 30 days**, and restricts disclosure to third parties beyond CC terms ([EULA](https://www.maxmind.com/en/geolite2/eula)) | 3.4 MB / 9.1 MB | twice weekly | **yes (licence key)** | user-supplied only (Settings → "use my GeoLite2 key") |
| IPinfo Lite | CC BY-SA 4.0, attribution ([IPinfo](https://ipinfo.io/lite)) | — | daily | yes (token) | optional alternative |
| iptoasn.com | data downloads, licence not stated on the page **[unverified]** | — | hourly | no | no |

Bundling DB-IP Lite in installers is legal (CC BY); the recommendation is still download-on-first-use because data goes stale monthly, the installer stays smaller, and attribution can live in Settings → About. Lookups use `maxminddb` 0.34 (ISC) in memory-mapped mode.

### 3.8 (e) Privacy

- Captures, flow tables, DNS logs, findings and rollups stay in `<data_dir>/netmon/` on the engine that saw them; nothing is uploaded. Mesh forwarding sends tool results only to the owner's own engines (existing mesh auth).
- Lookups are local: mmdb files, local lists, the OS resolver for rDNS (which does send PTR queries to the user's resolver — the same thing Sniffnet does; `resolve=false` turns it off). RDAP/whois is off unless asked.
- Capture default `snaplen` keeps payloads (needed for DNS/TLS SNI); saved pcapng artifacts are flagged sensitive, excluded from replication by default, and `file_edit` anonymisation (`anon.rs`) is offered before sharing.
- Retention: raw ring buffers are deleted at stop unless saved; rollups 30 days; seen-sets 90 days; user-tunable, and `net_status` shows the disk used.
- Prompt-injection: domain names, SNI, HTTP hosts and process names are attacker-controlled strings; tool outputs mark them as data, and the Attention item never runs a tool on its own.

### 3.9 (f) Crates per piece (theuth is AGPL-3.0-or-later)

| Piece | Crate | Version | Licence |
|---|---|---|---|
| decode + analysis + pcapng | `formats-netcap` (own), `etherparse`, `pcap-file` | 0.21.1 / 3.0.0 | AGPL / MIT OR Apache-2.0 / MIT |
| libpcap / Npcap / BPF capture | `pcap` | 2.5.0 | MIT OR Apache-2.0 (dlopen-style link to the system library) |
| Linux AF_PACKET without libpcap (optional) | `pnet_datalink` | 0.35.0 | MIT OR Apache-2.0 |
| Linux eBPF | `aya` | 0.16.0 | MIT OR Apache-2.0 |
| Linux sockets | `netlink-packet-sock-diag`, `procfs` | 0.5.0 / 0.18.0 | MIT / MIT OR Apache-2.0 |
| Socket → PID, all OSes | `listeners` (or `netstat2`) | 0.6.1 / 0.11.2 | MIT / MIT OR Apache-2.0 |
| macOS libproc | `libproc` | 0.15.0 | MIT |
| Windows ETW (DNS-Client, Kernel-Network, NDIS) | `ferrisetw` | 1.2.0 | MIT OR Apache-2.0 |
| Windows pktmon | `pktmon` (or own `LoadLibrary` wrapper) | 0.6.2 | MIT |
| Windows WinDivert (opt-in) | `windivert` / `windivert-sys` | 0.6.0 / 0.10.0 | LGPL-3.0-or-later (driver LGPLv3/GPLv2) |
| Geo/ASN | `maxminddb` | 0.34.0 | ISC |
| CIDR sets | `prefix-trie`, `ipnet` | 0.10.2 / 2.12.3 | MIT OR Apache-2.0 |
| rDNS | `dns-lookup` (or `hickory-proto` for parsing) | 4.0.2 / 0.26.4 | MIT OR Apache-2.0 |
| Service table | `phf` + IANA registry CSV at build time | 0.14.0 | MIT; IANA registry is public |
| Latency (optional) | `surge-ping` | 0.9.1 | MIT |
| Interfaces | `netdev` | 0.48.1 | MIT |

All permissive or LGPL — compatible with AGPL-3.0-or-later. Not used: `pktparse` (LGPL-3.0, stale), Npcap SDK redistribution, GeoLite2 bundling, nmap-services data.

### 3.10 (g) Phased build plan

Lanes are self-contained for an omp worker: each names its crate(s), the tests that prove it, and what it must not touch. Estimates are focused-worker days including tests, excluding review. Build rules on 333 apply (one cargo build at a time machine-wide, capped `CARGO_BUILD_JOBS`, own target dir per worktree, `perl -e 'alarm …'` instead of `timeout`).

```mermaid
gantt
  dateFormat  X
  axisFormat  %s
  section Phase 1 — observe (no privilege)
  L1 netmon crate + actor + store        :l1, 0, 4
  L2 observers macOS/Linux/Windows        :l2, 0, 6
  L3 enrich: mmdb, lists, IANA services   :l3, 0, 3
  L4 DNS from resolver logs + heuristics  :l4, 2, 5
  L5 tools + cards (phase-1 set)          :l5, 4, 4
  section Phase 2 — capture
  L6 formats-netcap live + PKTAP decode   :l6, 6, 4
  L7 capture via existing access (pcap)   :l7, 8, 3
  L8 macOS helper (SMAppService daemon)   :l8, 10, 6
  L9 Windows service (pktmon + ETW)       :l9, 10, 8
  L10 Linux helper (setcap / pkexec)      :l10, 10, 3
  section Phase 3 — surfaces & alerts
  L11 network deck + world map            :l11, 12, 5
  L12 net_watch + sensor + Attention Net  :l12, 12, 4
  L13 mesh: tools forward + deck sources  :l13, 16, 3
  section Phase 4 — depth (optional)
  L14 eBPF per-PID (Linux)                :l14, 20, 6
  L15 WinDivert / Npcap adapters          :l15, 20, 4
  L16 IPFIX collector, iOS imports        :l16, 20, 4
```

| Lane | Scope | Done when | Effort | Risks |
|---|---|---|---|---|
| **L1** core | new crate `crates/netmon` (AGPL): `NetmonPlugin`, `NetmonActor` (1 s tick, rolling windows), `netmon.sqlite` (1-min rollups, seen-sets, findings), `net_status` | unit tests for rollup math and eviction; plugin starts with no sources and reports blind spots | 4 d | memory growth on busy hosts → hard caps like `MAX_FLOWS` |
| **L2** observers | socket table (`listeners`/`netstat2`/`libproc`/`sock_diag`), per-process bytes (`nettop` pty sampler on macOS, Kernel-Network ETW where admin, else connection-table deltas on Windows; `sock_diag` TCP info (bytes acked/received) joined to `/proc` fd inodes on Linux), interface counters (`netdev`) | `net_connections` and `net_usage` answer on all three OSes in CI; P50 manual check | 6 d | `nettop` spin-loop bug (bound with `-L`, restart, CPU watchdog); short-lived UDP invisible to snapshots |
| **L3** enrich | DB-IP Lite downloader (monthly, sha-checked, attribution), `maxminddb` lookups, list manager (`net_lists`, licences shown, CC0/MIT/GPL data only by default, URLhaus/ThreatFox keyed via `secret_request`), IANA service table via `phf` | offline lookups for 1M IPs/s bench; lists update and diff | 3 d | list terms change (abuse.ch updated terms in 2025/2026) — show source+terms, never mirror |
| **L4** DNS | resolver-log readers (mDNSResponder `log stream` parser; DNS-Client ETW 3008 via `ferrisetw`; `resolvectl monitor` JSON), heuristics engine (§2.5) with fixtures, seen-domain store | `net_dns` finds a synthetic DGA burst, a tunnel, a DoH bypass from fixture logs | 5 d | macOS hashing of names (degraded mode must still be useful); ETW needs admin → Windows DNS falls to cache snapshots in tier 0 |
| **L5** tools | `net_connections`, `net_usage`, `net_dns`, `net_lookup`, `net_new`, `net_lists` with cards (`MetricGrid`, `Table`, `Sankey`, `AreaChart`, `Alert`) and `engine` arg | tool tests with golden JSON; cards validate in json-render | 4 d | token bloat → strict row caps, `next_offset` |
| **L6** formats-netcap live | `live` module: windowed `Analysis`, idle-flow eviction, `pid/process` on `Flow`, **`DLT_PKTAP` (258) decode arm** reading PID/command per packet, export of live ring to pcapng via `CapWriter` | replaying a fixture pcapng through `live` equals `file_query` results; pktap fixture decodes PIDs | 4 d | `Analysis` assumes one pass over a file; window/evict changes must not alter file semantics |
| **L7** capture with existing access | `net_capture` via `pcap` crate when the user already can (BPF group / ChmodBPF, `CAP_NET_RAW`, user-installed Npcap); ring buffer; artifact | captures on 333 as `sky` **[access measured]**; stop yields a pcapng artifact `file_inspect` opens | 3 d | libpcap missing on minimal Linux → clear `net_status` message |
| **L8** macOS helper | `theuth-netcapd` (Rust, tiny, signed, hardened runtime) shipped in `Contents/Library/LaunchDaemons` + `SMAppService.daemon`, peer-cred check, pktap with PIDs, desktop app flow + status | helper registers, user approves once, `net_capture want_pid=true` returns per-packet PIDs; uninstall works | 6 d | notarisation of a daemon; SMAppService approval UX; macOS updates changing pktap |
| **L9** Windows service | elevated one-time installer step (separate signed `theuth-netmon-svc.exe`, LocalSystem service, named pipe ACL'd to the user SID), backends pktmon (via `Pktmonapi.dll` if present else `pktmon.exe` real-time/ETL→pcapng) + DNS-Client + Kernel-Network ETW, Npcap auto-detect | on P50: capture, per-process bytes, DNS with PID, all without Npcap | 8 d | `Pktmonapi.dll` availability on Windows 10/11 client builds **[unverified]**; ETW session limits; currentUser NSIS installer has no admin step today |
| **L10** Linux helper | `theuth-netcapd` + `pkexec` setcap or systemd unit, AF_PACKET via libpcap | capture as an unprivileged engine on Ubuntu/Fedora | 3 d | distros with `nosuid` home dirs → install helper under `/usr/local/libexec` |
| **L11** deck | `network` deck template (sections in §3.4), world map `html` section with embedded Natural Earth TopoJSON (or new `GeoMap` component), interactive actions | `deck_render` shows all sections with live data on 333 | 5 d | strict CSP: no CDN; map size; 1 s refresh cost → snapshots, not raw rows |
| **L12** alerts | `net_watch` rules, `watch.json`, bundled `sensors/net_watch.py`, `AttentionKind::Net` source with actions | a list hit raises an inbox item within 2 s; a routine fires on `dns_finding` | 4 d | alert fatigue → learning window, per-rule mute, severity floor |
| **L13** mesh | `engine` arg forwarding for `net_*`; deck mesh sources so one deck shows the Mac + P50 + Linux | the Mac's deck shows P50's top talkers | 3 d | clock skew between engines; replay rules from 229 §3.2 |
| **L14** eBPF | aya programs: per-PID TCP/UDP bytes, DNS packets with PID | matches `nethogs` ±5 % | 6 d | kernel version spread; BTF availability |
| **L15** WinDivert / Npcap | WinDivert FLOW/SOCKET layers for PID join (opt-in download, LGPL notice), Npcap adapter parity | per-flow PIDs on P50 | 4 d | AV false positives; driver blocklists |
| **L16** extras | IPFIX collector (Sniffnet 1.6 parity), iOS App Privacy Report import, `rvictl` capture flow | fixtures | 4 d | low demand; do last |

Totals: phase 1 ≈ 22 worker-days (parallel lanes L1–L5 → ~1.5 weeks wall clock with 3 workers); phase 2 ≈ 24 d; phase 3 ≈ 12 d; phase 4 ≈ 14 d.

## 4. Open questions and unverified items

1. `Pktmonapi.dll` on Windows 10 22H2 / Windows 11 client builds — check on P50 (`Test-Path $env:SystemRoot\System32\Pktmonapi.dll`) before choosing the API path over `pktmon.exe` + ETW.
2. Whether a user (non-root) can read a `pktap` interface created by a root helper, which would let the helper only create it and leave capture to the engine.
3. macOS unified-log private data: the exact profile key and whether theuth should ever suggest it (it unredacts *every* subsystem's private data system-wide — probably not; prefer the helper's capture for names).
4. DNS-Client ETW event IDs and fields across Windows builds; whether the Operational channel (no admin to read once enabled?) is a cheaper tier-1 source.
5. Spamhaus DROP licence wording; iptoasn.com licence.
6. Whether `GeoMap` should be a json-render component (useful beyond networking) or the deck's `html` section is enough.
7. Windows Smart App Control / HVCI behaviour with WinDivert's signed driver.
8. Product fit: theuth's identity concept (`decision/theuth-identity-what-it-is-and-is-not-2026-12-08`) was not reread for this draft — the owner should confirm this belongs in core rather than as an external plugin (216). The design works either way: L1–L5 are a normal plugin crate.

## 5. Sources

Sniffnet: [repo](https://github.com/GyulyVGC/sniffnet) · [CHANGELOG](https://github.com/GyulyVGC/sniffnet/blob/main/CHANGELOG.md) · [listeners](https://github.com/GyulyVGC/listeners) · [nmap-services](https://raw.githubusercontent.com/nmap/nmap/master/nmap-services)
Windows: [Npcap licence](https://github.com/nmap/npcap/blob/master/LICENSE) · [Npcap OEM redistribution](https://npcap.com/oem/redist.html) · [pktmon overview](https://learn.microsoft.com/en-us/windows-server/networking/technologies/pktmon/pktmon) · [pktmon start](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/pktmon-start) · [pktmon etl2pcap](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/pktmon-etl2pcap) · [Pktmon API](https://learn.microsoft.com/en-us/windows/win32/pktmon/pktmon) · [PacketMonitorCreateRealtimeStream](https://learn.microsoft.com/en-us/windows/win32/pktmon/packetmonitor/nf-packetmonitor-packetmonitorcreaterealtimestream) · [pktmon crate](https://github.com/emmachase/pktmon) · [WinDivert docs](https://reqrypt.org/windivert-doc.html) · [WinDivert repo](https://github.com/basil00/WinDivert) · [windivert-rust](https://github.com/Rubensei/windivert-rust) · [SIO_RCVALL](https://learn.microsoft.com/en-us/windows/win32/winsock/sio-rcvall) · [GetExtendedTcpTable](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getextendedtcptable) · [NDIS-PacketCapture realtime (SO)](https://stackoverflow.com/questions/9470135/how-to-consume-real-time-etw-events-from-the-microsoft-windows-ndis-packetcaptur) · [etl2pcapng](https://github.com/microsoft/etl2pcapng) · [ferrisetw](https://github.com/n4r1b/ferrisetw) · [DNSLookupView / DNS-Client ETW 3008](https://www.ghacks.net/2021/08/12/log-all-dns-activity-on-your-windows-pcs-with-dnslookupview/)
macOS: [libpcap README.macos](https://github.com/the-tcpdump-group/libpcap/blob/master/doc/README.macos) · [ChmodBPF](https://github.com/wireshark/wireshark/tree/master/packaging/macosx/ChmodBPF) · [LINKTYPE_PKTAP](https://www.tcpdump.org/linktypes/LINKTYPE_PKTAP.html) · `man tcpdump` (`-k`, `-Q`, pktap) · [NetworkStatistics teardown](https://www.greatone.tech/blog/macos-per-process-network-stats/) · [Pier postmortem](https://mahui.me/en/blog/pier-network-monitor-postmortem/) · [NEFilterDataProvider](https://developer.apple.com/documentation/networkextension/nefilterdataprovider) · [SMAppService](https://developer.apple.com/documentation/servicemanagement/smappservice)
Linux: [capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html) · [sock_diag(7)](https://www.man7.org/linux/man-pages/man7/sock_diag.7.html) · [resolvectl](https://www.freedesktop.org/software/systemd/man/latest/resolvectl.html) · [Resolve.Monitor example](https://rossedman.io/sdvarlink/examples/dns-monitor/) · [aya](https://github.com/aya-rs/aya)
Data: [DB-IP Country Lite](https://db-ip.com/db/download/ip-to-country-lite) · [GeoLite EULA](https://www.maxmind.com/en/geolite2/eula) · [GeoLite dev docs](https://dev.maxmind.com/geoip/geolite2-free-geolocation-data/) · [IPinfo Lite](https://ipinfo.io/lite) · [iptoasn](https://iptoasn.com/) · [abuse.ch terms](https://abuse.ch/terms-of-use/) · [URLhaus API](https://urlhaus.abuse.ch/api/) · [Spamhaus DROP](https://www.spamhaus.org/blocklists/do-not-route-or-peer/) · [StevenBlack/hosts](https://github.com/StevenBlack/hosts) · [hagezi/dns-blocklists](https://github.com/hagezi/dns-blocklists) · [DoH-IP-blocklists](https://github.com/dibdot/DoH-IP-blocklists)

---

# Part C — Phase 2–3 build plan and frozen contract (2026-12-24)

Status: **planned and contract-frozen on branch `plan-netmon23`** (base `bd/main` `4f2ab27e0`, board T-879 Phase 2 + T-880 Phase 3).
Phase 1 shipped in v2.50.0 (`net_status`, `net_connections`, `net_usage`, `net_dns`, `net_lookup`, `net_new`, `net_lists`, `NetmonActor`, `Store`, `Enricher`, `netmon_call` mesh forwarding, inline cards).
This part freezes every decision, type, trait, tool JSON shape, RPC/IPC command, literal string, data file, and file-ownership boundary for the parallel Phase 2–3 implementation swarm (5 lanes, no-compile workers) and the Opus integrator. **Part C overrides Parts A and B wherever it makes a concrete ruling.**

## P1. Scope

### Phase 2 (T-879 — Live capture)
1. **`formats-netcap` live & PKTAP (`L1-formats-live`)**:
   - `crates/formats-netcap/src/pktap.rs`: Apple `DLT_PKTAP` (258) header parser extracting `pid`, `comm`, `iface`, `inner_dlt`, and inner frame slice; wired into `decode::decode` via `DataLink::Unknown(258)` so both live captures and pcapng files containing `DLT_PKTAP` decode per-packet process identity without changing existing file semantics.
   - `crates/formats-netcap/src/live.rs`: `LiveAnalysis` streaming windowed accumulator wrapping `Analysis` semantics with rolling 1 s buckets (`MAX_LIVE_BUCKETS = 600`), idle-flow eviction (`MAX_LIVE_FLOWS = 50_000`, `IDLE_FLOW_SECS = 300`), per-flow `pid`/`process` attribution (`Flow.pid`, `Flow.process`), display-filter evaluation via `formats_netcap::filter`, and pcapng ring export via `CapWriter`.
2. **Engine capture subsystem & tools (`L2-capture-tools`)**:
   - **Existing-access backend FIRST** (`crates/netmon/src/capture/pcap_dl.rs`, `existing.rs`): dynamic runtime loading (`dlopen` / `LoadLibrary`) of `/usr/lib/libpcap.A.dylib` (macOS, always present in dyld cache), `libpcap.so.1` / `libpcap.so.0.8` / `libpcap.so` (Linux), or `%SystemRoot%\System32\Npcap\wpcap.dll` (Windows) — **zero link-time dependency** so `t` never fails to launch when `libpcap`/`Npcap` is absent.
   - **`netcap-proto` helper client** (`crates/netmon/src/capture/client.rs`): connects to `theuth-netcapd` over `/var/run/theuth-netcapd.sock` (macOS), `\\.\pipe\theuth-netcapd` (Windows), or spawns `/usr/local/libexec/theuth/theuth-netcapd --stdio` (Linux); implements `probe_helper()` so `net_status` accurately distinguishes `not_installed`, `requires_approval`, `enabled`, `running`, and `outdated`.
   - **Ring buffer → pcapng artifact** (`crates/netmon/src/capture/ring.rs`): bounded rotating ring under `<data_dir>/netmon/captures/<capture_id>/`, deleted on stop unless saved; `stop` coalesces surviving ring frames into a single pcapng artifact at `<data_dir>/artifacts/netmon/<session>/<name>.pcapng` (and resolves artifacts by `artifact_id` or path in `net_flows`).
   - **`CaptureManager` + tools** (`manager.rs`, `tools/capture.rs`, `tools/flows.rs`): full implementations of `net_capture` (`start`, `stop`, `status`, `list`, `install_helper`, `uninstall_helper`) and `net_flows` (`live`, `<capture_id>`, `<artifact_id or path>`, display filter, `group_by`, `metrics`, `bucket`, Sankey card for `["process", "host", "country"]`).
3. **Privileged helper `theuth-netcapd` & desktop install UX (`L3-netcapd-helper`)**:
   - `crates/netcapd/src/auth.rs`: real `LOCAL_PEERCRED` (macOS), `SO_PEERCRED` (Linux), and `GetNamedPipeClientProcessId` + client token SID check (Windows). Never serves an unchecked peer.
   - `crates/netcapd/src/macos/mod.rs`: dynamic `libpcap.A.dylib` backend supporting both `pktap` (`pktap,<iface>` / `pktap,all`, `DLT_PKTAP = 258`, `PidMode::PerPacket`) and `bpf` (`<iface>`, `PidMode::None`).
   - `crates/netcapd/src/linux/mod.rs`: dynamic `libpcap.so` backend over `--stdio` (`af_packet`, `PidMode::None`).
   - `crates/netcapd/src/windows/mod.rs` + `pipe.rs`: named pipe server (`\\.\pipe\theuth-netcapd`) with owner-only DACL + client SID verification; Npcap dynamic backend when `wpcap.dll` exists, `pktmon` (`Pktmonapi.dll` / `pktmon.exe` fallback) backend when absent; `etw_dns` / `etw_net` stream hooks returning structured errors when unavailable.
   - `crates/desktop/src/netcap/{mod,macos,linux,windows}.rs`: Tauri commands `netcap_helper_status`, `netcap_helper_install`, `netcap_helper_uninstall`, `netcap_open_login_items`; macOS uses `SMAppService.daemonServiceWithPlistName:` (`com.basedatum.theuth.netcapd.plist`) with the exact raw `objc2::msg_send!` pattern of `companion/login_item.rs`. Clean `unavailable` fallback when running outside a signed `.app` bundle or when not installed.
   - `crates/desktop/netcapd/com.basedatum.theuth.netcapd.plist` + `scripts/package-macos.sh` bundling/signing of `Contents/Library/HelperTools/theuth-netcapd` and `Contents/Library/LaunchDaemons/com.basedatum.theuth.netcapd.plist`.
   - `crates/desktop/ui/src/components/settings/NetcapSection.tsx`: Settings → Network → This machine capture helper section + DB-IP attribution (`IP geolocation by DB-IP.com`).

### Phase 3 (T-880 — Watchers, alerts, network deck & mesh sources)
4. **Watch rules, evaluation, `watch.json`, `net_watch` & `net_watch.py` (`L4-watch-sensor`)**:
   - `crates/netmon/src/watch/{ulid,store,eval}.rs`: atomic `watch.json` load/save (version 1, 500-event ring, 7-day prune), deterministic Crockford Base32 ULID generator, per-tick rule evaluator wired into `NetmonActor::tick_at` supporting all 8 `WatchKind` variants (`new_destination`, `new_process_online`, `threshold`, `list_hit`, `dns_finding`, `favourite`, `country`, `asn`), learning-window enforcement (`learning_days`, default 7), `min_severity` filter, and `muted_until` suppression.
   - `crates/netmon/src/tools/watch.rs`: full `net_watch` (`arm`, `list`, `disarm`, `events`); when `draft_routine` is true (default), includes a ready-to-approve `routine_draft` spec (`when: net_watch.py rule=<name>`) and card so alerts flow exclusively through the routine's normal delivery (A1.5 — no `AttentionKind::Net`).
   - `assets/sensors/net_watch.py` (registered in `crates/agent/src/sensor/mod.rs` `BUILTINS`): Monty-safe sensor reading `/netmon/watch.json` via `read_file("/netmon/watch.json", None, False)` (mounted read-only in `crates/agent/src/sensor/bridge.rs`), filtering by `rule` (`*` or exact name) and optional `min_severity`, tracking `state = {"last_id": "..."}`, emitting `<= 4 KiB` payload with envelope `subject=net/<rule> events=<kinds> count=<N>`, default `next = 15`.
5. **Built-in `network` deck template, world map & deck mesh sources (`L5-network-deck`)**:
   - `crates/decks/src/network_template.rs`: `NETWORK_TEMPLATE_ID = "network"`, wired into `CreateDeckMsg` (`owner.rs`), `deck_create` docs (`tools.rs`, `rpc.rs`), and the Decks UI `"From template"` menu (`DecksList.tsx`).
   - All §3.4 sections: `MetricGrid` header (`rates in/out`, `active connections`, `processes online`, `findings today`, `capture state`), `AreaChart` bandwidth stacked by top 5 processes, `Table` connections grouped by app, strict-CSP `html` **World Map** (`assets/netmon/world-map.html` embedding `assets/netmon/world-110m.topo.json` — real Natural Earth 110m TopoJSON, 107,761 bytes, public domain, zero CDN, vanilla inline SVG TopoJSON decoder + ISO-2 centroid arcs from "here" to destination countries sized by bytes + DB-IP attribution), `Sankey` app→host→country, DNS log `Table` + findings `Timeline`, and interactive `DeclaredAction`s (`start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`).
   - **Deck mesh sources**: the network deck script supports multi-engine monitoring both by querying configured mesh engines (`net_*` with `engine=...`) and by consuming registered `DeckSourceRegistration` mesh source snapshots (`deck_source_register` / `deck_source_ingest`, with a companion `network_source_payload` helper so remote engines can push periodic network summaries into the home deck with source liveness badges).

## P2. Decisions and reasons

| # | Decision | Choice | Reason |
|---|---|---|---|
| D2-1 | **libpcap loading** | Dynamic runtime loading via `libc::dlopen` (Unix) / `LoadLibraryW` (Windows) — **no `pcap` crate link-time dep** | Linking `libpcap.so`/`wpcap.dll` at load time crashes `t` on startup on Windows without Npcap and minimal Linux distros (251 §1.3). Dynamic loading keeps one binary, zero extra Cargo.lock deps, and gives a clean `unavailable` fallback. |
| D2-2 | **Backend priority order** | **Existing-access first** (BPF/ChmodBPF on macOS, `CAP_NET_RAW` on Linux, user-installed Npcap on Windows) when `want_pid=false` OR helper is not running; **`theuth-netcapd` helper preferred when running and `want_pid=true`** (for macOS PKTAP per-packet PIDs); fallback from helper → existing-access → structured `unavailable` | Prompt requires existing-access as the first path with clean `unavailable` fallback when helper is absent; when the user has installed and approved the helper and asks for `want_pid=true`, PKTAP provides per-packet PIDs that unprivileged BPF cannot. |
| D2-3 | **macOS helper install & auth** | `SMAppService.daemonServiceWithPlistName:("com.basedatum.theuth.netcapd.plist")` from the desktop app; binary in `Contents/Library/HelperTools/theuth-netcapd`, plist in `Contents/Library/LaunchDaemons/`. Peer auth via `LOCAL_PEERCRED` (`xucred.cr_uid`): `--allow-uid <uid>` if passed (tests/CLI), else `uid == 0 \|\| uid == console_uid(/dev/console) \|\| member_of("admin" \| "access_bpf")`. | A LaunchDaemon plist inside a signed `.app` bundle is sealed by codesign and cannot embed a per-machine UID (house rule: nothing hardcoded to one machine). `SMAppService.daemon` requires admin approval in System Settings → Login Items; checking console user / admin group / `access_bpf` + optional `--allow-uid` is secure, machine-portable, and testable. |
| D2-4 | **Chat → desktop helper request** | Wish file `<data_dir>/netmon/helper.json` (`{"desired":"enabled"\|"disabled","requested_at":<ms>}`) + Settings UI Tauri commands (`netcap_helper_*`) + actionable `Alert` card with `theuth://settings/machine` | Mirrors `companion/login_item.rs` (`companion.json`), keeps `t` strictly unprivileged (A1.4, A2 §3.6), requires zero new wire schema events, and degrades cleanly in CLI/headless mode. |
| D2-5 | **Sensor access to `watch.json`** | Read-only `/netmon` mount (`<data_dir>/netmon`) added to `crates/agent/src/sensor/bridge.rs` alongside `/cwd` (`read_file("/netmon/watch.json", None, False)`). | A routine's `cwd` may be a project repo or unset (`temp_dir`), whereas `watch.json` always lives at `<data_dir>/netmon/watch.json`. Adding a read-only `/netmon` root in `bridge.rs` keeps `net_watch.py` strictly Monty + zero new tools + no path traversal outside `<data_dir>/netmon`. |
| D2-6 | **WatchEvent ULID** | Zero-dep 26-char Crockford Base32 ULID generator in `crates/netmon/src/watch/ulid.rs` | `ulid` is not in `Cargo.lock`; a 30-line Crockford Base32 encoder over `(ts_ms, monotonic_counter_and_entropy)` gives exact 26-char lexicographically sortable ULIDs with zero new dependencies. |
| D2-7 | **Natural Earth 110m TopoJSON** | Real `world-atlas@2/countries-110m.json` (Natural Earth 110m Admin 0, public domain, 107,761 bytes, SHA-256 `2516c915...`) committed at `assets/netmon/world-110m.topo.json` and embedded at compile time via `include_str!` into the `network` deck's strict-CSP `html` section (`assets/netmon/world-map.html` template + placeholder `/*__WORLD_TOPOJSON__*/`). | Satisfies 251 §3.4 & C8 strictly: real 110m Natural Earth geometry, public domain, offline/no CDN, strict CSP (`connect-src 'none'`, `script-src 'unsafe-inline'`), zero runtime fetches. |
| D2-8 | **Pcapng artifact persistence** | Active ring files live under `<data_dir>/netmon/captures/cap-<id>/ring-NNNN.pcapng` (deleted on stop). On `net_capture action=stop`, surviving frames are written into `<data_dir>/artifacts/netmon/<session>/<slug>.pcapng` with `artifact_id = "netcap-<id>-<ts_ms>"`, recorded in `<data_dir>/netmon/captures/index.json` so `net_flows source=<artifact_id>` resolves it even after restart, and `file_inspect` / `file_query` open `path` directly. | Avoids adding an `artifact` crate dependency cycle to `netmon` while following `formats-tools`'s exact `<data_dir>/artifacts/<domain>/<session>/` layout (and `cx.resources.dir("artifacts")` respects private-session scratch retention automatically!). |
| D2-9 | **Windows/Linux helper scope on macOS build** | `crates/netcapd/src/{linux,windows}/mod.rs` and `crates/desktop/src/netcap/{linux,windows}.rs` are implemented cleanly behind `#[cfg(target_os = ...)]` so cross-checks (`cargo check`, `cargo xwin check`) compile cleanly; live runtime verification on macOS machine 333 exercises macOS existing-access BPF + macOS `theuth-netcapd` + unit/fixture tests for Linux/Windows paths. | Keeps all 3 OS targets compiling and cleanly structured without blocking macOS integration on P50/Linux hardware. |
| D2-10 | **Zero new third-party crates** | No new crates added to `Cargo.lock`! `netmon` adds only `formats-netcap = { workspace = true }`; `netcapd` adds only `libc` (unix) and `windows-sys` (windows) which are already in `Cargo.lock`; `decks` adds no new deps. | Eliminates registry/offline build risks, satisfies `deny.toml` licences automatically, and keeps binary size minimal. |

## P3. Frozen contract

### FC1. `formats-netcap` additions (`crates/formats-netcap`)
Shared registration already written in `crates/formats-netcap/src/{lib,decode,analysis}.rs`:
- `lib.rs` exports: `pub mod analysis; pub mod capture; pub mod decode; pub mod filter; pub mod live; pub mod pktap;`
- `decode::Decoded` gains two additive fields (default `None`, existing file tests unaffected):
  - `pub pid: Option<u32>`
  - `pub comm: Option<String>`
- `decode::DLT_PKTAP: u32 = 258` and `decode::decode` dispatches `DataLink::Unknown(258)` to `crate::pktap::decode_pktap(data, orig_len)`.
- `analysis::Flow` gains two additive fields (default `None`):
  - `pub pid: Option<u32>`
  - `pub process: Option<String>`
  Populated in `Analysis::add_flow` when `d.pid` / `d.comm` is `Some`.
- `pktap.rs` public API (owned by L1):
  - `pub const DLT_PKTAP: u32 = 258;`
  - `pub const PKTAP_MIN_HEADER: usize = 108;` (Apple `pktap_header` v1 fixed prefix; header length is `u32 LE` at bytes `0..4`, must be `>= 108` and `<= data.len()`; `pth_type_next` at `4..8`; inner DLT `pth_dlt` is `u32 LE` at bytes `8..12`; interface name NUL-terminated at `12..36` [24 bytes]; `pid` is `i32 LE` at `52..56`; `comm` is NUL-terminated UTF-8/lossy at `56..76` [20 bytes]; `e_pid` at `84..88` and `e_comm` at `88..108` — fallback to `e_pid`/`e_comm` when `pid <= 0`).
  - `pub struct PktapHeader { pub header_len: usize, pub inner_dlt: u32, pub iface: String, pub pid: Option<u32>, pub comm: Option<String> }`
  - `pub fn parse_pktap_header(data: &[u8]) -> Result<PktapHeader, String>`
  - `pub fn decode_pktap(data: &[u8], orig_len: u32) -> crate::decode::Decoded`
- `live.rs` public API (owned by L1):
  - `pub const MAX_LIVE_FLOWS: usize = 50_000;`
  - `pub const MAX_LIVE_BUCKETS: usize = 600;`
  - `pub const DEFAULT_IDLE_FLOW_SECS: u64 = 300;`
  - `pub struct LiveConfig { pub max_flows: usize, pub max_buckets: usize, pub idle_flow_secs: u64 }` (`Default` uses constants above)
  - `pub struct LiveBucket { pub sec: i64, pub bytes: [u64; crate::analysis::NCAT], pub packets: u64 }`
  - `pub struct LivePacket { pub ts_ns: u64, pub iface: u32, pub linktype: u32, pub orig_len: u32, pub pid: Option<u32>, pub comm: Option<String>, pub data: Vec<u8> }`
  - `pub struct LiveAnalysis { ... }` with methods:
    - `pub fn new(cfg: LiveConfig) -> Self`
    - `pub fn ingest(&mut self, pkt: &LivePacket) -> crate::decode::Decoded`
    - `pub fn evict(&mut self, now_ns: u64) -> usize` (evicts idle flows older than `idle_flow_secs` and trims buckets beyond `max_buckets`; returns evicted flow count)
    - `pub fn flows(&self) -> Vec<crate::analysis::Flow>`
    - `pub fn buckets(&self) -> Vec<LiveBucket>`
    - `pub fn totals(&self) -> LiveTotals` (`pub struct LiveTotals { pub packets: u64, pub bytes: u64, pub active_flows: usize, pub evicted_flows: u64, pub retransmissions: u64 }`)
    - `pub fn write_pcapng(path: &std::path::Path, ifaces: &[(String, u32, u32)], packets: &[LivePacket]) -> Result<u64, formats::FmtError>` (writes valid pcapng via `CapWriter`, returns packet count written).

### FC2. `netmon::capture` & `net_capture` / `net_flows` contract (`crates/netmon`)
Shared types & stubs in `crates/netmon/src/capture/mod.rs` (owned by contract; L2 owns the submodules `pcap_dl.rs`, `existing.rs`, `client.rs`, `ring.rs`, `manager.rs`, `tests.rs`, `tools/capture.rs`, `tools/flows.rs`):
- Constants:
  - `pub const DEFAULT_SNAPLEN: u32 = 262_144;`
  - `pub const DEFAULT_RING_FILES: u32 = 4;`
  - `pub const DEFAULT_RING_FILE_BYTES: u64 = 16 * 1024 * 1024;`
  - `pub const MACOS_SOCKET_PATH: &str = "/var/run/theuth-netcapd.sock";`
  - `pub const WINDOWS_PIPE_PATH: &str = r"\\.\pipe\theuth-netcapd";`
  - `pub const LINUX_HELPER_PATH: &str = "/usr/local/libexec/theuth/theuth-netcapd";`
  - `pub const HELPER_WISH_FILE: &str = "helper.json";`
- `pub struct CaptureStartReq { pub iface: Option<String>, pub bpf: Option<String>, pub duration_ms: Option<u64>, pub max_bytes: Option<u64>, pub ring_files: u32, pub ring_file_bytes: u64, pub snaplen: u32, pub want_pid: bool, pub name: Option<String>, pub session_id: String, pub artifacts_root: PathBuf }`
- `pub struct CaptureStartInfo { pub capture_id: u32, pub backend: String, pub iface: String, pub pid_attribution: PidAttribution, pub snaplen: u32, pub started_at: i64 }`
- `pub struct CaptureStopInfo { pub capture_id: u32, pub backend: String, pub iface: String, pub packets: u64, pub bytes: u64, pub drops: u64, pub duration_ms: u64, pub artifact_id: Option<String>, pub artifact_path: Option<String>, pub artifact_bytes: u64 }`
- `pub struct CaptureRunningInfo { pub capture_id: u32, pub name: Option<String>, pub backend: String, pub iface: String, pub pid_attribution: PidAttribution, pub packets: u64, pub bytes: u64, pub drops: u64, pub started_at: i64 }`
- `pub struct SavedCaptureRecord { pub artifact_id: String, pub name: String, pub path: String, pub iface: String, pub backend: String, pub packets: u64, pub bytes: u64, pub created_at: i64 }`
- `pub struct CaptureManager` (held as `Arc<CaptureManager>` on `NetmonCtx`!):
  - `pub fn new(data_dir: PathBuf) -> Self`
  - `pub fn probe_helper(&self) -> HelperState` (called by `net_status`! Probes helper socket/pipe/binary + `Op::Hello` version check; returns `Running`, `Outdated`, `RequiresApproval`, `Enabled`, or `NotInstalled`)
  - `pub fn existing_access_available(&self) -> Option<&'static str>` (returns `Some("bpf")` / `Some("libpcap")` / `Some("npcap")` when dynamic libpcap can open a capture device without the helper, else `None`)
  - `pub fn list_ifaces(&self) -> Result<(String, Vec<netcap_proto::Iface>), String>`
  - `pub fn start(&self, req: CaptureStartReq) -> Result<CaptureStartInfo, String>`
  - `pub fn stop(&self, capture_id: Option<u32>) -> Result<CaptureStopInfo, String>`
  - `pub fn status(&self) -> Vec<CaptureRunningInfo>`
  - `pub fn live_flows(&self, capture_id: Option<u32>) -> Result<(String, Vec<formats_netcap::analysis::Flow>, Vec<formats_netcap::live::LiveBucket>), String>`
  - `pub fn resolve_artifact(&self, id_or_path: &str) -> Option<PathBuf>`
  - `pub fn write_helper_wish(&self, desired: &str) -> anyhow::Result<PathBuf>` (`"enabled"` | `"disabled"` → `<data_dir>/netmon/helper.json`)

**Exact literal strings & JSON shapes for `net_capture` and `net_flows`:**
- `net_capture action=start` (success):
  `{"available": true, "action": "start", "capture_id": u32, "backend": str, "iface": str, "pid_attribution": "per_packet"|"per_flow"|"socket_join"|"none", "snaplen": u32, "started_at": i64, "card": ..., "sources": [...], "blind_spots": [...]}`
- `net_capture action=start` (no backend/permission):
  `unavailable("packet capture is not available on this machine", Some("Settings → Network → Enable packet capture (one admin prompt), or ask for `net_capture action=install_helper`"), json!({"action": "start", "helper": <HelperState>}))`
- `net_capture action=stop` (success):
  `{"available": true, "action": "stop", "capture_id": u32, "backend": str, "iface": str, "packets": u64, "bytes": u64, "drops": u64, "duration_ms": u64, "artifact_id": str|null, "artifact_path": str|null, "artifact_bytes": u64, "card": ..., "sources": [...], "blind_spots": [...]}`
- `net_capture action=status`:
  `{"available": true, "action": "status", "helper": <HelperState>, "existing_access": str|null, "captures": [CaptureRunningInfo], "card": ..., "sources": [...], "blind_spots": [...]}`
- `net_capture action=list`:
  `{"available": true, "action": "list", "backend": str, "interfaces": [netcap_proto::Iface], "card": ..., "sources": [...], "blind_spots": [...]}`
- `net_capture action=install_helper`:
  Writes `{"desired": "enabled", "requested_at": <ms>}` to `<data_dir>/netmon/helper.json`, returns `{"available": true, "action": "install_helper", "helper": <HelperState>, "action_required": "open_settings_network", "settings_route": "/settings/machine", "card": Alert("Enable packet capture", ...), "sources": ["helper_probe"], "blind_spots": []}`
- `net_capture action=uninstall_helper`:
  Writes `{"desired": "disabled", "requested_at": <ms>}` to `<data_dir>/netmon/helper.json`, returns `{"available": true, "action": "uninstall_helper", "helper": <HelperState>, "action_required": "open_settings_network", "settings_route": "/settings/machine", "card": Alert("Remove capture helper", ...), "sources": ["helper_probe"], "blind_spots": []}`
- `net_flows`:
  `{"available": true, "source": str, "source_kind": "live"|"capture_id"|"file", "total_flows": usize, "rows": [...], "next_offset": Option<usize>, "series": [...], "card": ..., "sources": [...], "blind_spots": [...]}`
  - Supported `group_by` values: `process`, `host`, `domain`, `country`, `asn`, `service`, `proto`, `port` (default: `["process", "host"]`).
  - Supported `metrics` values: `bytes`, `packets`, `flows`, `duration`, `retrans` (default: `["bytes", "packets", "flows"]`).
  - When `group_by` is `["process", "host", "country"]` (or 3 stages), `card` includes `cards::sankey(...)` + `cards::attribution()`.
  - When `source` is `"live"` or a numeric `capture_id` and no capture is running, returns `unavailable("no active capture matches source", Some("start a capture with `net_capture action=start` or pass a pcap/pcapng artifact id or path"), json!({"source": a.source}))`.

### FC3. Desktop Tauri commands & UI contract (`crates/desktop` + `crates/desktop/ui`)
Registered in `crates/desktop/src/lib.rs` (owned by contract):
- Module `mod netcap;` (`crates/desktop/src/netcap/mod.rs` owned by contract; `macos.rs`, `linux.rs`, `windows.rs` owned by L3).
- Shared response type `NetcapHelperStatus`:
  ```rust
  #[derive(Debug, Clone, Serialize, Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub struct NetcapHelperStatus {
      /// `not_installed` | `requires_approval` | `enabled` | `running` | `outdated` | `unavailable`
      pub state: String,
      pub os: String,
      pub can_install: bool,
      pub detail: String,
      pub attribution: String, // always "IP geolocation by DB-IP.com"
  }
  ```
- Tauri commands (exact names):
  - `netcap_helper_status() -> NetcapHelperStatus`
  - `netcap_helper_install() -> Result<NetcapHelperStatus, String>`
  - `netcap_helper_uninstall() -> Result<NetcapHelperStatus, String>`
  - `netcap_open_login_items() -> Result<(), String>` (macOS opens `x-apple.systempreferences:com.apple.LoginItems-Settings.extension`; other OSes return `Ok(())`)
- UI component `crates/desktop/ui/src/components/settings/NetcapSection.tsx` (mounted inside `MachineTab` in `Network.tsx` by contract):
  - Exports `export function NetcapSection()` and `export interface NetcapHelperStatus` (matching Rust fields above).
  - Exact literal strings:
    - Section title: `"Network capture"`
    - Row label: `"Packet capture helper"`
    - Primary install button: `"Enable packet capture"`
    - Approval button (when `state === "requires_approval"`): `"Open Login Items"`
    - Remove button (when `state === "enabled" || state === "running" || state === "outdated"`): `"Remove helper"`
    - Attribution footer: `"IP geolocation by DB-IP.com"`
  - When not running in Tauri (`typeof window.__TAURI_INTERNALS__ === "undefined"`), renders cleanly with state `"unavailable"` and `"Packet capture helper is managed in the desktop app."` (no throw in web/test environments).

### FC4. Watch rules, `watch.json`, `net_watch` & `net_watch.py` contract (`crates/netmon/src/watch`, `assets/sensors/net_watch.py`)
Shared registration already wired in `crates/netmon/src/watch/mod.rs`, `crates/netmon/src/actor/mod.rs`, `crates/agent/src/sensor/mod.rs`, `crates/agent/src/sensor/bridge.rs`:
- Constants in `crates/netmon/src/watch/mod.rs`:
  - `pub const WATCH_FILE: &str = "watch.json";`
  - `pub const MAX_WATCH_EVENTS: usize = 500;`
  - `pub const WATCH_EVENT_TTL_MS: i64 = 7 * 86_400_000;`
  - `pub const SENSOR_NAME: &str = "net_watch.py";`
- `pub struct WatchTick<'a>`:
  ```rust
  pub struct WatchTick<'a> {
      pub now_ms: i64,
      pub history_since: Option<i64>,
      pub sockets: &'a [SocketRow],
      pub new_findings: &'a [Finding],
      pub sightings: &'a [(SeenKind, String, i64, Option<String>)],
      pub enrich: &'a dyn Enrich,
      pub store: Option<&'a Store>,
      pub proc_bytes_window: &'a dyn Fn(&str, i64, &str) -> u64, // (metric, window_ms, group_key) -> bytes
  }
  ```
- `pub struct WatchEngine`:
  - `pub fn new(data_dir: &Path) -> Self`
  - `pub fn path(&self) -> &Path`
  - `pub fn load(&self) -> anyhow::Result<WatchFile>`
  - `pub fn arm(&self, rule: WatchRule) -> anyhow::Result<WatchFile>` (validates non-empty `[a-z0-9][a-z0-9_-]*` rule name, upserts by `rule.name`, persists atomically via temp file + rename)
  - `pub fn disarm(&self, name: &str) -> anyhow::Result<(bool, WatchFile)>`
  - `pub fn events(&self, rule: Option<&str>, limit: usize) -> anyhow::Result<Vec<WatchEvent>>` (newest first)
  - `pub fn evaluate_tick(&self, tick: &WatchTick<'_>) -> anyhow::Result<Vec<WatchEvent>>` (evaluates all armed non-muted rules, deduplicates per-rule bursts within cooldown, appends new events with Crockford ULIDs, prunes `> 500` or `> 7d`, persists atomically only when events changed)
- `net_watch` JSON shapes:
  - `action="arm"`: `{"available": true, "action": "arm", "rule": WatchRule, "rules_count": usize, "watch_file": str, "routine_draft": Option<Value>, "card": ..., "sources": ["watch_rules"], "blind_spots": []}`
    - When `draft_routine` is `None` or `Some(true)`, `routine_draft` contains `{"name": "net-watch-<slug>", "when": "net_watch.py rule=<rule.name>", "every": "15s", "fire": "on_change", "prompt": "Network watch rule `<name>` fired. Inspect the evidence with net_connections, net_dns, and net_lookup, summarise what happened, and tell me if it matters."}`.
  - `action="list"`: `{"available": true, "action": "list", "rules": [WatchRule], "events_count": usize, "card": ..., "sources": ["watch_rules"], "blind_spots": []}`
  - `action="disarm"`: `{"available": true, "action": "disarm", "name": str, "removed": bool, "rules_count": usize, "card": ..., "sources": ["watch_rules"], "blind_spots": []}`
  - `action="events"`: `{"available": true, "action": "events", "rule": Option<str>, "events": [WatchEvent], "card": ..., "sources": ["watch_rules"], "blind_spots": []}`
- `assets/sensors/net_watch.py` contract:
  - Header:
    ```python
    # theuth-sensor: net_watch 1
    # arg: rule required * — watch rule name from net_watch, or * for all rules
    # arg: min_severity optional low — minimum severity (info, low, medium, high)
    ```
  - Reads `/netmon/watch.json` via `await read_file("/netmon/watch.json", None, False)`. If missing/empty, returns `{"fire": False, "payload": "subject=net/<rule> events=none count=0", "state": state, "next": 15}`.
  - Filters events with `ev["id"] > state.get("last_id", "")`, matching `rule` (`*` or exact `ev["rule"]`), and `severity_rank(ev["severity"]) >= severity_rank(min_severity)`.
  - First run (`state == {}`): seeds `last_id` to newest matching event id (or `""` if none) and returns `fire: False` only if no events exist; wait — if events ALREADY fired after arming a rule and before the first check, we DO want to fire on events newer than `""` unless `state` already holds `last_id`! Wait: check `251 C6`: *"state `{last_id}`; returns `fire=true` with `payload` ≤ 4 KiB (`subject: net/<rule>`, `events: [...]` newest first, truncated) when events newer than `last_id` match; `next` default 15 s."* So `last_id = str(state.get("last_id") or "")` — any event with `ev["id"] > last_id` matches and fires! Update `new_state = {"last_id": max_id}`.
  - Envelope first line: `f"subject=net/{rule} events={','.join(kinds)} count={len(matched)}"` followed by newest-first quoted event lines (angle-brackets neutralised `<` → `&lt;`), hard-capped at `<= 3800` UTF-8 bytes so total payload is strictly `<= 4096` bytes.
  - `probe(args)` validates `rule` (non-empty, `[A-Za-z0-9_.*-]+`) and `min_severity` (`info|low|medium|high`), returning `None` on valid args or an error string.

### FC5. Built-in `network` deck template & mesh sources contract (`crates/decks`)
Shared registration already wired in `crates/decks/src/{lib,owner,tools,rpc}.rs` and `crates/desktop/ui/src/components/decks/DecksList.tsx`:
- `crates/decks/src/network_template.rs` (owned by L5):
  - `pub const NETWORK_TEMPLATE_ID: &str = "network";`
  - `pub const WORLD_TOPOJSON: &str = include_str!("../../../assets/netmon/world-110m.topo.json");`
  - `pub const WORLD_MAP_HTML_TEMPLATE: &str = include_str!("../../../assets/netmon/world-map.html");`
  - `pub fn network_world_map_html() -> String` (substitutes `/*__WORLD_TOPOJSON__*/` in `WORLD_MAP_HTML_TEMPLATE` with `WORLD_TOPOJSON`; verified to contain zero `http://`/`https://` CDN script/style/fetch references and to carry `IP geolocation by DB-IP.com`).
  - `pub fn network_declared_actions() -> Vec<DeclaredAction>` — 6 actions: `start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`.
  - `pub fn network_script(deck_id: &str, deck_title: &str) -> String` — portable Monty script calling `net_status`, `net_usage`, `net_connections`, `net_dns`, `net_capture` (for declared actions), and aggregating across configured `engines` (local + mesh peers via `engine=` arg AND any registered `DeckSourceRegistration` mesh source snapshots) on a `5s` `ScriptMode::Hybrid` cadence (configurable 1–60 s).
  - `pub async fn create_network_deck(sup: &mut DeckSupervisor, title: Option<String>, description: Option<String>, by: Principal) -> Result<DeckDetail, String>` — creates the 7 §3.4 sections:
    1. `Overview` (`json_render`, 12 cols, `data_key: "overview"` — `MetricGrid` with rates in/out, active connections, processes online, findings today, capture state, mesh engines)
    2. `Bandwidth` (`json_render`, 12 cols, `data_key: "bandwidth"` — `LineChart` with `variant: "area"`, stacked by top 5 processes)
    3. `World Map` (`html`, 7 cols, height `420`, `data_key: "geo"` — strict-CSP HTML with embedded Natural Earth 110m TopoJSON, arcs from "here" to destination country centroids sized by bytes, DB-IP attribution)
    4. `Traffic Flows` (`json_render`, 5 cols, `data_key: "flows"` — `Sankey` app → host/domain → country)
    5. `Active Connections` (`json_render`, 12 cols, `data_key: "connections"` — `Table` grouped by app with remote host, country, ASN, service, bytes, threat badge + DB-IP attribution)
    6. `DNS & Findings` (`json_render`, 12 cols, `data_key: "dns"` — DNS log `Table` + findings `Timeline`)
    7. `Controls & Mesh Sources` (`openui`, 12 cols, `data_key: "controls"` — window/group_by/capture/mesh-engines summary bound to `$deck_data` and `$deck_status`)
  - `pub fn network_mesh_source_event(deck_id: &str, source_id: &str, epoch: &str, seq: u64, engine_label: &str, snapshot: serde_json::Value) -> crate::mesh::DeckSourceEvent` — helper producing a canonical `DeckSourceEvent` (`kind: Data`) carrying per-engine network metrics (`rates`, `top_processes`, `countries`, `findings_count`, `capture_state`) for mesh source ingest via `deck_source_ingest`.

## P4. Parallel lanes and strictly disjoint file ownership

All shared files (`Cargo.toml`s, `lib.rs`/`mod.rs` declarations, `decode.rs`/`analysis.rs` hooks, `actor/mod.rs` tick hook, `tools/mod.rs` + `tools/status.rs` + `tools/tests.rs`, `sensor/mod.rs` + `sensor/bridge.rs`, `decks/{lib,owner,tools,rpc}.rs`, `desktop/src/lib.rs`, `desktop/src/netcap/mod.rs`, `Network.tsx`, `DecksList.tsx`, `scripts/package-macos.sh`) are **owned by the frozen contract** and already committed on `plan-netmon23`. Lanes edit ONLY their owned files below:

| Lane | Brief | Owned files (strictly disjoint) | Est. size |
|---|---|---|---|
| **L1** | `docs/tasks/netmon23/L1-formats-live.md` | `crates/formats-netcap/src/pktap.rs`, `crates/formats-netcap/src/live.rs`, `crates/formats-netcap/tests/live_pktap.rs` | ~750 LOC |
| **L2** | `docs/tasks/netmon23/L2-capture-tools.md` | `crates/netmon/src/capture/pcap_dl.rs`, `crates/netmon/src/capture/existing.rs`, `crates/netmon/src/capture/client.rs`, `crates/netmon/src/capture/ring.rs`, `crates/netmon/src/capture/manager.rs`, `crates/netmon/src/capture/tests.rs`, `crates/netmon/src/tools/capture.rs`, `crates/netmon/src/tools/flows.rs` | ~1,600 LOC |
| **L3** | `docs/tasks/netmon23/L3-netcapd-helper.md` | `crates/netcapd/src/auth.rs`, `crates/netcapd/src/pcap_sys.rs`, `crates/netcapd/src/pipe.rs`, `crates/netcapd/src/macos/mod.rs`, `crates/netcapd/src/linux/mod.rs`, `crates/netcapd/src/windows/mod.rs`, `crates/desktop/src/netcap/macos.rs`, `crates/desktop/src/netcap/linux.rs`, `crates/desktop/src/netcap/windows.rs`, `crates/desktop/netcapd/com.basedatum.theuth.netcapd.plist`, `crates/desktop/ui/src/components/settings/NetcapSection.tsx`, `crates/desktop/ui/src/components/settings/NetcapSection.test.tsx` | ~1,500 LOC |
| **L4** | `docs/tasks/netmon23/L4-watch-sensor.md` | `crates/netmon/src/watch/ulid.rs`, `crates/netmon/src/watch/store.rs`, `crates/netmon/src/watch/eval.rs`, `crates/netmon/src/watch/tests.rs`, `crates/netmon/src/tools/watch.rs`, `assets/sensors/net_watch.py`, `assets/sensors/tests/test_net_watch.py` | ~1,150 LOC |
| **L5** | `docs/tasks/netmon23/L5-network-deck.md` | `crates/decks/src/network_template.rs`, `crates/decks/src/network_tests.rs`, `assets/netmon/world-map.html`, `assets/netmon/SOURCES.md` | ~1,400 LOC |

## P5. Out of scope (Phase 4 / deferred)

- Linux eBPF (`aya`) per-PID probes (Part B §3.10 L14).
- Windows WinDivert kernel driver download/packaging (L15).
- IPFIX UDP collector, iOS App Privacy Report `.ndjson` import, `rvictl` USB automation (L16).
- Native `GeoMap` json-render catalog component (the strict-CSP `html` section with embedded Natural Earth 110m TopoJSON is the Phase 3 deliverable per 251 C8).
- Companion rail live-bandwidth chip (130/134 follow-up).
- Native `AttentionKind::Net` (explicitly struck by owner ruling A1.5; routine delivery only).
