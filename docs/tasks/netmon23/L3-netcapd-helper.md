# Lane L3 — Privileged helper `theuth-netcapd`, desktop `SMAppService` install & Settings UI

> **Worker rules:**
> - **Do NOT run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or `npm`/`bun`.** Write clean, complete, warning-free Rust & TypeScript code and tests only; the integrator compiles and tests all lanes together.
> - **Edit or create ONLY your OWNED files.** Never edit `crates/netcapd/Cargo.toml`, `crates/netcapd/src/{lib,main,server}.rs`, `crates/desktop/src/lib.rs`, `crates/desktop/src/netcap/mod.rs`, `crates/desktop/ui/src/components/settings/Network.tsx`, or `scripts/package-macos.sh` — all shared registrations are already written in the frozen contract.
> - **Do not ask questions.** Every platform decision, IPC shape, and literal UI string is frozen below.

## Goal

Implement the opt-in privileged capture helper (`theuth-netcapd`) and desktop installation/approval UX:
1. Peer authentication (`crates/netcapd/src/auth.rs`): `LOCAL_PEERCRED` on macOS, `SO_PEERCRED` on Linux, `GetNamedPipeClientProcessId` + client SID check on Windows. Never serve an unchecked peer.
2. Dynamic `libpcap`/`Npcap` loader inside `netcapd` (`crates/netcapd/src/pcap_sys.rs`) and per-OS capture backends:
   - macOS (`crates/netcapd/src/macos/mod.rs`): `pktap` (`pktap,<iface>` / `pktap,all`, `DLT_PKTAP = 258`, `PidMode::PerPacket`) + `bpf` (`<iface>`, `PidMode::None`).
   - Linux (`crates/netcapd/src/linux/mod.rs`): `af_packet` via dynamic `libpcap.so` (`--stdio`).
   - Windows (`crates/netcapd/src/windows/mod.rs` + `pipe.rs`): named-pipe server (`\\.\pipe\theuth-netcapd`) with owner-only security descriptor + client SID check; dynamic Npcap (`wpcap.dll`) + `pktmon.exe` fallback backend.
3. Desktop native helper install/status/uninstall (`crates/desktop/src/netcap/{macos,linux,windows}.rs`) + macOS LaunchDaemon plist (`crates/desktop/netcapd/com.basedatum.theuth.netcapd.plist`):
   - macOS: `SMAppService.daemonServiceWithPlistName:` (`com.basedatum.theuth.netcapd.plist`) via raw `objc2::msg_send!` (same pattern as `crates/desktop/src/companion/login_item.rs`), with a clean `unavailable` fallback when running outside a bundled `.app`.
   - Linux: `pkexec` install/remove of `/usr/local/libexec/theuth/theuth-netcapd` + `setcap cap_net_raw,cap_net_admin+ep`.
   - Windows: status probe of `\\.\pipe\theuth-netcapd` and `sc.exe` query/install/delete helpers with clean `unavailable` fallback when helper binary is not bundled.
4. Settings → Network → This machine UI (`crates/desktop/ui/src/components/settings/NetcapSection.tsx` + `NetcapSection.test.tsx`).

## OWNED files (create or edit ONLY these)

- `crates/netcapd/src/auth.rs`
- `crates/netcapd/src/pcap_sys.rs`
- `crates/netcapd/src/pipe.rs`
- `crates/netcapd/src/macos/mod.rs`
- `crates/netcapd/src/linux/mod.rs`
- `crates/netcapd/src/windows/mod.rs`
- `crates/desktop/src/netcap/macos.rs`
- `crates/desktop/src/netcap/linux.rs`
- `crates/desktop/src/netcap/windows.rs`
- `crates/desktop/netcapd/com.basedatum.theuth.netcapd.plist`
- `crates/desktop/ui/src/components/settings/NetcapSection.tsx`
- `crates/desktop/ui/src/components/settings/NetcapSection.test.tsx` (create new test file)

## Files you may read

- `docs/design/251-netmon.md` (Part A A1.4, C4; Part C D2-1, D2-3, D2-4, FC3)
- `crates/netcap-proto/src/lib.rs`
- `crates/netcapd/Cargo.toml`
- `crates/netcapd/src/lib.rs`
- `crates/netcapd/src/main.rs`
- `crates/netcapd/src/server.rs`
- `crates/desktop/src/companion/login_item.rs` (exact `SMAppService` `objc2::msg_send!` pattern!)
- `crates/desktop/src/netcap/mod.rs`
- `crates/desktop/ui/src/components/settings/Network.tsx`
- `crates/desktop/ui/src/components/settings/shared.tsx`
- `crates/desktop/ui/src/components/settings/Network.test.ts` (for Vitest/RTL testing conventions)

## Frozen contract

### `crates/netcapd/src/auth.rs`
Keep `AuthError`, `PeerCheck`, `UidCheck { pub allow_uid: Option<u32> }` (unix), and `SidCheck` (windows).
- **macOS (`#[cfg(target_os = "macos")]`)**:
  - Call `libc::getpeereid(conn.as_raw_fd(), &mut euid, &mut egid)` (backed by `LOCAL_PEERCRED` in XNU).
  - Allow if:
    1. `euid == 0` (root), OR
    2. `self.allow_uid == Some(euid)`, OR
    3. `self.allow_uid.is_none()` AND (`euid == console_uid()` where `console_uid` is `stat("/dev/console").st_uid` when `> 0`, OR `uid_in_group(euid, "admin")`, OR `uid_in_group(euid, "access_bpf")`).
  - Otherwise return `Err(AuthError::Denied(format!("uid {euid} is not permitted")))`.
- **Linux (`#[cfg(target_os = "linux")]`)**:
  - Call `libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred, &mut len)` (`libc::ucred`).
  - Allow if `cred.uid == 0` OR `self.allow_uid == Some(cred.uid)` OR (`self.allow_uid.is_none()` && `cred.uid == unsafe { libc::geteuid() }`).
  - Otherwise return `Err(AuthError::Denied(format!("uid {} is not permitted", cred.uid)))`.
- **Windows (`#[cfg(windows)]`)**:
  - `SidCheck` calls `GetNamedPipeClientProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `OpenProcessToken` → `GetTokenInformation(TokenUser)` and verifies the client SID equals the current user SID or `SYSTEM` (or configured SID); deny otherwise.

### `crates/netcapd/src/macos/mod.rs`
- `pub fn backend() -> Option<Box<dyn CaptureBackend>>` returns `Some(Box::new(MacosBackend::new(lib)))` when `crate::pcap_sys::PcapLib::load()` succeeds, else `None`.
- `hello_backends()` returns two backends:
  1. `Backend { name: "pktap".into(), streams: vec![Stream::Packets], pid: PidMode::PerPacket }`
  2. `Backend { name: "bpf".into(), streams: vec![Stream::Packets], pid: PidMode::None }`
- `start(&mut self, req: &Start, sink: Sink)`:
  - Reject non-`Stream::Packets` with `Err("macos helper only supports packets stream".into())`.
  - Choose backend: if `req.backend.as_deref() == Some("pktap")` or (`req.backend.is_none()` && `req.want_pid`), open `format!("pktap,{iface}")` (where `iface = req.iface.as_deref().filter(|s| *s != "auto").unwrap_or("all")`), falling back to plain `iface` if `pktap,` fails (e.g. when running non-root in tests).
  - Spawn a capture thread sending `EventKind::Started`, streaming `Message::Frame(Frame { ts_unix_ns, capture_id, linktype, iface_idx: 0, orig_len, pid: None, comm: String::new(), data })` (remember: for `DLT_PKTAP = 258`, the engine decodes `pid`/`comm` directly from the PKTAP header!), and sending `EventKind::Stopped` on exit.
  - Track running captures in `HashMap<u32, RunningCap>` with `Arc<AtomicBool>` stop flag + atomic `packets`/`bytes`/`drops` counters + `JoinHandle`. `stop(capture_id)` sets the flag, calls `breakloop()`, joins the thread, and returns `Ok(())` (or `Err(format!("no capture {capture_id}"))`).

### `crates/netcapd/src/linux/mod.rs`
- `pub fn backend() -> Option<Box<dyn CaptureBackend>>` returns `Some(Box::new(LinuxBackend::new(lib)))` when `PcapLib::load()` succeeds, else `None`.
- `hello_backends()` returns `[Backend { name: "af_packet".into(), streams: vec![Stream::Packets], pid: PidMode::None }]`.
- Supports `iface = None | Some("auto")` → `"any"` (Linux SLL/SLL2 cooked capture) or named interface; same threaded capture lifecycle as macOS.

### `crates/netcapd/src/windows/mod.rs` & `crates/netcapd/src/pipe.rs`
- `windows::backend()`: if `PcapLib::load()` succeeds, exposes `Backend { name: "npcap", streams: [Stream::Packets], pid: PidMode::None }`; always exposes `Backend { name: "pktmon", streams: [Stream::Packets], pid: PidMode::None }` (when `Pktmonapi.dll` or `pktmon.exe` is present in `%SystemRoot%\System32`).
- `pipe::serve_pipe(name, backend)`: on Windows, creates `\\.\pipe\<name>` via `CreateNamedPipeW`, waits for client via `ConnectNamedPipe`, validates client via `auth::SidCheck::default().check(...)`, wraps the pipe handle, runs `server::serve`, and disconnects cleanly. On non-Windows, returns `Err("--pipe is Windows only; use --socket or --stdio".into())`.

### `crates/desktop/src/netcap/{macos,linux,windows}.rs`
All three return `crate::netcap::NetcapHelperStatus` (defined in `crates/desktop/src/netcap/mod.rs` with `DBIP_ATTRIBUTION = "IP geolocation by DB-IP.com"` and `MACOS_PLIST_NAME = "com.basedatum.theuth.netcapd.plist"`).
- **macOS (`macos.rs`)**:
  - Check whether the current app bundle contains `Contents/Library/LaunchDaemons/com.basedatum.theuth.netcapd.plist` (locate via `std::env::current_exe()` → `../Library/LaunchDaemons/com.basedatum.theuth.netcapd.plist`).
  - If the plist is NOT in the bundle (e.g. `cargo run` dev build outside `.app`), still check if `/var/run/theuth-netcapd.sock` exists (if so, return `state: "running"` or `"enabled"` with `can_install: false`), otherwise return `NetcapHelperStatus::unavailable("Packet capture helper requires the signed macOS app bundle. Existing BPF access (ChmodBPF) works without it.")`.
  - When bundled: call `SMAppService` using raw `objc2::msg_send!` (exact same pattern as `crates/desktop/src/companion/login_item.rs`):
    - `#[link(name = "ServiceManagement", kind = "framework")] unsafe extern "C" {}`
    - `msg_send![class!(SMAppService), daemonServiceWithPlistName: &*NSString::from_str(MACOS_PLIST_NAME)]`
    - Map `SMAppServiceStatus`: `0 -> "not_installed"`, `1 -> if socket_exists { "running" } else { "enabled" }`, `2 -> "requires_approval"`, `3 -> "unavailable"`, `_ -> "unavailable"`.
    - `install()` calls `-registerAndReturnError:` (treating `kSMErrorAlreadyRegistered = 11` as success!) and returns updated `status()`.
    - `uninstall()` calls `-unregisterAndReturnError:` and returns updated `status()`.
    - `open_login_items()` launches `open x-apple.systempreferences:com.apple.LoginItems-Settings.extension` via `std::process::Command::new("open")` (fallback: `SMAppService openSystemSettingsLoginItems` if available).
- **Linux (`linux.rs`)**:
  - `status()`: check `/usr/local/libexec/theuth/theuth-netcapd` existence; if present return `state: "enabled"`, `can_install: true`; else check `pkexec` availability and return `state: "not_installed"`, `can_install: pkexec_exists`.
  - `install()` / `uninstall()`: invoke `pkexec` to install/setcap or remove `/usr/local/libexec/theuth/theuth-netcapd` (locating sibling `theuth-netcapd` next to `current_exe()`); if sibling binary is absent return `NetcapHelperStatus::unavailable(...)`.
- **Windows (`windows.rs`)**:
  - `status()`: check `\\.\pipe\theuth-netcapd` existence (`state: "running"`) else `sc.exe query TheuthNetcap` (`state: "enabled"` or `"not_installed"`).
  - `install()` / `uninstall()`: locate sibling `theuth-netcapd.exe`; if absent return `NetcapHelperStatus::unavailable(...)`; otherwise run elevated `sc.exe create/start` or `sc.exe stop/delete` and return updated `status()`.

### `crates/desktop/ui/src/components/settings/NetcapSection.tsx`
Exact literal strings (DO NOT drift):
- Section title: `"Network capture"`
- Row label: `"Packet capture helper"`
- Primary install button: `"Enable packet capture"`
- Approval button (when `state === 'requires_approval'`): `"Open Login Items"`
- Remove button (when `state === 'enabled' || state === 'running' || state === 'outdated'`): `"Remove helper"`
- Attribution footer: `"IP geolocation by DB-IP.com"`
- Non-Tauri fallback detail: `"Packet capture helper is managed in the desktop app."`
- Uses `@tauri-apps/api/core` `invoke` ONLY when `typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window`; otherwise gracefully renders `state: 'unavailable'` with the fallback text (never throws in jsdom/web!).
- Exports `NetcapSection`, `NetcapHelperStatus`, `NetcapHelperState`, `DBIP_ATTRIBUTION`.
- Accepts an optional prop `invokeOverride?: <T>(cmd: string) => Promise<T>` (defaulting to Tauri `invoke`) so `NetcapSection.test.tsx` can unit-test every state cleanly!

## Required tests

1. In `crates/netcapd/src/auth.rs` (`#[cfg(all(test, unix))]`):
   - `uid_check_allows_matching_uid_and_denies_other_uid`: over `UnixStream::pair()`, assert `UidCheck { allow_uid: Some(current_euid) }.check(&a)` is `Ok(())`, and `UidCheck { allow_uid: Some(current_euid.wrapping_add(1).max(1)) }.check(&a)` (when non-root) is `Err(AuthError::Denied(_))`.
2. In `crates/netcapd/src/macos/mod.rs` (`#[cfg(test)]`):
   - `hello_backends_advertises_pktap_and_bpf`: verify `hello_backends()` lists `"pktap"` (`PidMode::PerPacket`) and `"bpf"` (`PidMode::None`), and rejects `Stream::EtwDns`.
3. In `crates/desktop/ui/src/components/settings/NetcapSection.test.tsx`:
   - Test rendering in `not_installed` (shows `"Enable packet capture"` and invokes `netcap_helper_install`), `requires_approval` (shows `"Open Login Items"` and invokes `netcap_open_login_items`), `running` (shows `"Remove helper"` and invokes `netcap_helper_uninstall`), `unavailable` (shows clean fallback without install button), and verifies `"IP geolocation by DB-IP.com"` is always rendered.

## Acceptance criteria

- Zero `todo!()` remaining in any owned file.
- `crates/netcapd` keeps minimal dependencies (`netcap-proto`, `serde_json`, `libc` on unix, `windows-sys` on windows — no tokio, no network client).
- No hardcoded usernames, home paths, or machine names anywhere (not in Rust, not in plist, not in TS).
- `com.basedatum.theuth.netcapd.plist` is valid Apple XML plist matching `BundleProgram = Contents/Library/HelperTools/theuth-netcapd` and `--socket /var/run/theuth-netcapd.sock`.
- Only the 12 OWNED files are modified/created.
