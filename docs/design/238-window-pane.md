# 238 — Live native window panes (`show_window`)

Status: planned (2026-12-04). Branch: `feat/window-pane`.

## 1. What and why

`show_window` lets an agent (or user) pull any live native desktop window on a macOS host into a workspace pane (`tile:window`), view it at low latency (10–35 ms), drive it directly with mouse, scroll, and keyboard, and have the pane's geometry drive the real native window's size — locally on the same Mac, remotely from the Web SPA or iOS app over the Link relay, or from another paired engine across the mesh.

Earlier exploration considered JPEG-over-JSON-RPC and global `enigo` injection, which suffers from high bandwidth (75–190 Mbps scrolling), same-Mac window occlusion/focus fighting, and cursor hijacking. This design replaces both with:

1. **On-demand private `CGVirtualDisplay`** (runtime-resolved, diagonal corner origin to avoid cursor traps, keeping the user's main display) so streamed windows are unoccluded, unconstrained by physical monitor bounds/Dock/menu bar, and automatically restored on close or crash.
2. **Per-app PID-routed SkyLight input (`SLEventPostToPid`)** by default (zero cursor hijack, zero front-process steal), plus a per-pane **"Take control"** toggle switching to global HID (`CGEventPost(kCGHIDEventTap)`) at virtual-display coordinates for Chromium/Electron HTML5 DnD, native `NSMenu` drags, Tk, LibreOffice VCL, and games.
3. **Zero-copy hardware video pipeline:** `screencapturekit 12.0.1` (`SCStream`) → `objc2-video-toolbox 0.3.2` (`VTCompressionSession`, H.264 default + HEVC `hvc1` negotiation, IP-only, 0 B-frames, `EnableLTR=false`, `RealTime`, `LowLatencyRateControl`) → binary frames over existing transports (loopback WS, iroh QUIC `ALPN_WINDOW`, Link Noise Mode 4) → WebCodecs `VideoDecoder` → `<canvas>`, with binary JPEG fallback when WebCodecs is unavailable.
4. **Dual host ownership:** one shared Rust driver crate (`crates/winstream`) hosted by the signed `theuth-desktop` `.app` when running (for main-thread `CFRunLoop`, macOS 15 TCC stability, and `SLPSPostEventRecordTo` bundle identity), with seamless fallback to running in-process inside the `t` daemon (`crates/computer`) on headless/remote machines.
5. **Owner-authenticated remote control** (`computer.remote_windows: allow | view_only | off`, default `allow`), with `theuth`'s own windows always refused and design 210 §7.2 (`guard_self` / `refuse_while_human_only`) enforced unconditionally.

Phase 1 ships strictly over existing transports; WebRTC (`str0m`) is explicitly out of scope.

---

## 2. Architecture & Crate / Module Placement

### 2.1 Why a dedicated crate `crates/winstream`

`crates/desktop` (the Tauri shell) intentionally does **not** depend on `crates/computer` (which pulls in `agent`, `browser`, `kameo`, `jsonrpsee`, `agent-desktop-*`, `enigo`, `arboard`). Placing the platform driver inside `crates/computer` would drag the entire engine graph into `theuth-desktop` or force code duplication.

Instead, we add a focused, engine-agnostic workspace crate **`crates/winstream`** (auto-included by `Cargo.toml`'s `members = ["crates/*"]`):

```text
                       ┌──────────────────────────────┐
                       │       crates/winstream       │  (zero engine deps; depends only on
                       │  vdisplay · skylight · ax    │   objc2-*, screencapturekit 12.0.1,
                       │  capture · encoder · jpeg    │   image, tokio, platform, serde)
                       │  protocol · restore · uds    │
                       └──────────┬──────────┬────────┘
                                  │          │
                   (macOS desktop)│          │(all targets; macOS full, other OS fallback)
                                  ▼          ▼
            ┌─────────────────────────┐  ┌────────────────────────────────┐
            │    crates/desktop       │  │        crates/computer         │
            │  src/window_driver.rs   │◄─┤  src/window_hub.rs (UDS client │
            │  (UDS host: preferred   │  │   → LocalHost fallback,        │
            │   when .app is running) │  │   loopback WS, mesh ALPN, ACL) │
            └─────────────────────────┘  │  src/show_window.rs (tool+evt) │
                                         │  src/rpc.rs (ScreensApi)       │
                                         └───────┬────────────────┬───────┘
                                                 │                │
                                 rt.extension    │                │ WindowAlpn / DialWindow
                                 (WindowBridge)  ▼                ▼
                                         ┌──────────────┐  ┌─────────────┐
                                         │ crates/link  │  │ crates/mesh │
                                         │ Mode 4 conn  │  │ ALPN_WINDOW │
                                         └──────────────┘  └─────────────┘
```

#### Exact module layout of `crates/winstream`
- `src/lib.rs`: Public API, `Host` async trait, `LocalHost` (in-process driver), `RemoteHost` (UDS proxy client), `WindowBridge` trait (registered in `runtime::Runtime::extension` by `computer` so `crates/link` opens window streams without depending on `computer`).
- `src/protocol.rs`: 32-byte binary frame header codec (`FrameHeader`, `FrameType`, `FrameFlags`), `VideoConfigPayload`, `ClientControlMsg`, `ServerControlMsg`, `CodecKind` (`Avc1`, `Hvc1`, `Jpeg`), `ControlMode` (`Pid`, `Hid`), `StreamConfig`, `WindowInfo`, `WindowResizeResult`.
- `src/restore.rs`: Persistent crash-recovery journal `<data_dir>/window-pane-restore.json` (atomic temp-write + rename, mode `0600` via `platform::files`), `SavedWindowFrame { cg_wid, pid, x, y, width, height, display_id }`, startup sweep + parent-PID exit watchdog.
- `src/uds.rs`: Private Unix domain socket host/client (`<data_dir>/window-driver.sock`, mode `0600`, `<data_dir>/window-driver.json` metadata `{ pid, sock, token, version }`, peer UID verification via `getpeereid`/`LOCAL_PEERPID`, length-prefixed JSON control + raw binary frame streaming).
- `src/macos/mod.rs`: macOS platform facade assembling the submodules below (`#[cfg(target_os = "macos")]`).
- `src/macos/vdisplay.rs`: Runtime-resolved `CGVirtualDisplay` (`AnyClass::get` + `respondsToSelector:` for `CGVirtualDisplayDescriptor`, `CGVirtualDisplaySettings`, `CGVirtualDisplayMode`, `CGVirtualDisplay`), diagonal origin `(main_w, main_h)` via `CGConfigureDisplayOrigin`, `keep_main` guard verifying `CGMainDisplayID()`, `-[SLWindowMirroringManager extend:]` online probe, generous default `3840×2160 @ 2x` HiDPI mode with dynamic `applySettings:` expansion, graceful `Unavailable` fallback to in-place mode.
- `src/macos/skylight.rs`: Runtime `dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight")` + `dlsym` loader (`SLSMainConnectionID`, `SLEventPostToPid`, `SLEventSetIntegerValueField`, `SLEventSetAuthenticationMessage`, `CGEventSetWindowLocation`, `SLSEventAuthenticationMessage` ObjC factory, `SLSFindWindowAndOwner`). Implements:
  - **PID-routed mode (default):** `MouseMoved` primer before `Down` and `ScrollWheel`; `CGEventSetWindowLocation` + fields `40=pid`, `51=wid`, `91=wid`, `92=wid`, `1=clickState`; **no** auth message on mouse events; AppKit activation (`CGEventType(13)`, `flags=0xC_0000`, `f52=SLSMainConnectionID()`, `f83=1`, `f40=pid`, `f51=wid`) + `(-1, -1)` decoy make-key press; keyboard events via `SLEventPostToPid` **with** `SLSEventAuthenticationMessage` attached; Unicode typing via `CGEventKeyboardSetUnicodeString` in ≤20 UTF-16 code-unit chunks; `FocusGuard` observer on `NSWorkspaceDidActivateApplicationNotification` to prevent self-activating apps from covering `theuth` on same-Mac use.
  - **HID mode ("Take control"):** `CGEventPost(kCGHIDEventTap)` + `CGAssociateMouseAndMouseCursorPosition` at virtual-display global coordinates `(vdisp_origin_x + win_x + wx, vdisp_origin_y + win_y + wy)`.
  - W3C DOM `code` → macOS `CGKeyCode` table + dangerous-chord refusal (`cmd+q`, `cmd+shift+q`, `cmd+opt+esc`, `ctrl+alt+del`).
- `src/macos/ax_resize.rs`: Direct `objc2-application-services` AX move/resize with `AXUIElementSetMessagingTimeout(1.0)`, `AXUIElementIsAttributeSettable` check, `AXEnhancedUserInterface` disable/restore RAII guard, Rectangle 3-step `Size → Position → Size` sequence, title-bar clamping, and post-move readback returning `{ requested_w, requested_h, actual_w, actual_h, clamped }`.
- `src/macos/capture.rs`: `screencapturekit 12.0.1` `SCStream` manager. Uses `SCContentFilter::create().with_display_including_applications(&vdisp, &[app])` with `source_rect` matched to the window's frame on the virtual display when the window is isolated on the virtual display (so native `NSMenu`/popovers/sheets within its bounds render seamlessly), and `SCContentFilter::create().with_desktop_independent_window(&sc_window)` when degraded to in-place mode or when two windows of the same app share the virtual display. Live `SCStream::update_configuration` on resize/scale/fps changes without stream teardown; zero-copy `CMSampleBuffer::image_buffer_ptr_borrowed()` handoff to `encoder.rs`.
- `src/macos/encoder.rs`: `objc2-video-toolbox 0.3.2` + `objc2-core-video 0.3.2` + `objc2-core-media 0.3.2` (~300 LOC wrapper). Configures `VTCompressionSession` with:
  - `kVTVideoEncoderSpecification_EnableLowLatencyRateControl = true` (falls back to standard RC if rejected)
  - `kVTCompressionPropertyKey_RealTime = true`
  - `kVTCompressionPropertyKey_AllowFrameReordering = false` (IP-only, 0 B-frames)
  - `kVTCompressionPropertyKey_EnableLTR = false` (prevents H.264 decoder freezes)
  - `kVTCompressionPropertyKey_AverageBitRate` (dynamic `VTSessionSetProperty` updates)
  - Per-frame `kVTEncodeFrameOptionKey_ForceKeyFrame = true` on join, resize, drop, or `request_idr`
  - Extracts native AVCC/HVCC 4-byte-length-prefixed NALs from `CMBlockBuffer` and `avcC`/`hvcC` extradata box from `CMFormatDescription` (`CMVideoFormatDescriptionGetH264ParameterSetAtIndex` / `CMVideoFormatDescriptionGetHEVCParameterSetAtIndex`).
  - Also includes CPU `CVPixelBuffer` BGRA→RGB→JPEG encoder (`image` crate `jpeg` feature, quality 75) when a subscriber negotiates `CodecKind::Jpeg`.
- `src/fallback.rs`: Non-macOS stub / `xcap::Window` polling JPEG fallback so workspace builds and tests pass cleanly on Linux/Windows/iOS targets.

### 2.2 Process Ownership & Desktop ↔ Engine Routing

Today (`crates/desktop/src/lib.rs`, `launch.rs`), `theuth-desktop` spawns `t --headless --data-dir <dir>` on a PTY (or attaches to a running `t` via `<data_dir>/engine.json` + `<data_dir>/token`); only the webview speaks JSON-RPC. There is no reverse binary channel from `t` back to `theuth-desktop`.

**Chosen mechanism: Authenticated private UDS in `<data_dir>` (mirrors `engine.json` + `token`):**
- On macOS, `theuth-desktop` starts `window_driver::start(&data_dir)` during `desktop::configure` (in `crates/desktop/src/lib.rs`).
- `window_driver` binds `<data_dir>/window-driver.sock` (`0600`), generates a 32-byte random hex token, and atomically writes `<data_dir>/window-driver.json` (`0600`, `{ "pid": u32, "sock": "...", "token": "...", "version": "..." }`).
- Because it runs inside the signed `Theuth.app` process:
  1. `CGVirtualDisplay` runs on the AppKit main-thread `CFRunLoop` (dispatched via `MainThreadMarker` / `app.run_on_main_thread`).
  2. `SLPSPostEventRecordTo` and macOS 15 TCC (`Accessibility`, `Screen Recording`) bind cleanly to `io.theuth.mac`.
  3. It stays live even when all webview windows are hidden in the menubar (e.g. remote iOS/Web SPA sessions while the Mac's UI is closed).
  4. It works whether `theuth-desktop` spawned `t` or attached to an existing `t --serve`.
- **Routing inside `crates/computer/src/window_hub.rs` (`WindowHub`):**
  1. On first active window open (or when refreshing driver state), `WindowHub` reads `<data_dir>/window-driver.json`, checks `kill(pid, 0) == 0`, connects to `window-driver.sock`, and sends the token handshake (verified alongside peer UID on the server).
  2. If reachable → `WindowHub` uses `winstream::RemoteHost` (delegating vdisplay, capture, VT encode, AX resize, and SkyLight input to `theuth-desktop`; receiving raw encoded binary frames over UDS at <0.2 ms latency).
  3. If absent/unreachable (headless Mac Mini, SSH `t --serve`, desktop app closed) → `WindowHub` instantiates `winstream::LocalHost` in-process inside `t` (spawning a dedicated Cocoa `CFRunLoop` thread for `CGVirtualDisplay`).
  4. **Never split-brain:** `WindowHub` holds one active `Arc<dyn winstream::Host>` generation at a time. Switching hosts only occurs when active window count drops to 0 (or after a driver crash triggers teardown and client reconnect).

### 2.3 Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> CreatingVDisplay: first window_open(wid)
    CreatingVDisplay --> MovingWindow: CGVirtualDisplay online\n(diagonal origin, keep_main)
    CreatingVDisplay --> StreamingInPlace: private class unavailable\n(degraded_inplace=true)
    MovingWindow --> Streaming: save frame to journal\nAX Size->Pos->Size move\nstart SCStream + VT encoder
    StreamingInPlace --> Streaming: start SCStream (desktopIndependentWindow)\n+ arm FocusGuard
    Streaming --> Resizing: window_resize(w, h)
    Resizing --> Streaming: AX resize + readback\nupdate SCStream config\nforce IDR + emit Geometry
    Streaming --> SwitchingMode: window_control_mode(pid|hid)
    SwitchingMode --> Streaming: update dispatcher\nemit Geometry
    Streaming --> ClosingWindow: last subscriber disconnects\nOR window_close OR target window died
    ClosingWindow --> Streaming: other panes still active\n(restore this window frame)
    ClosingWindow --> DestroyingVDisplay: last active window closed
    DestroyingVDisplay --> Idle: restore saved frame to original display\ndestroy CGVirtualDisplay\nclear restore journal
    Streaming --> CrashRecovery: host process SIGKILL / exit
    CrashRecovery --> Idle: macOS drops CGVirtualDisplay\nwatchdog or next boot reads\nwindow-pane-restore.json\nand restores frames via AX
```

#### Crash / Exit Restore Watchdog (Defense in Depth)
1. **Before moving any window** onto the virtual display, `winstream` atomically persists `SavedWindowFrame` into `<data_dir>/window-pane-restore.json` (with `host_pid`).
2. **Graceful exit:**
   - `theuth-desktop`: `RunEvent::Exit` and `quit::on_exit` synchronously call `window_driver::shutdown()` (stops streams, restores all windows to saved frames via AX, destroys `CGVirtualDisplay`, removes `window-driver.sock`, `window-driver.json`, and clears `window-pane-restore.json`).
   - `t` daemon: `rt.shutdown` cancellation runs `WindowHub::shutdown()` doing the same when hosting in-process.
3. **Unclean crash (`SIGKILL`, panic, power-off):**
   - Because `CGVirtualDisplay` is process-scoped in WindowServer, macOS immediately tears down the virtual display when the host dies and moves windows back onto the physical display (often at arbitrary fallback positions).
   - **Live watchdog in `t`:** When `t` delegates to `theuth-desktop`'s UDS host, `WindowHub` monitors the UDS connection + desktop `pid` (`kqueue` `EVFILT_PROC`/`NOTE_EXIT` or EOF). On unexpected desktop exit, `t` immediately reads `window-pane-restore.json`, restores every surviving window's exact original frame via AX, clears the journal, and emits `Closed { reason: "driver_exited" }` to viewers.
   - **Startup sweep:** Both `theuth-desktop` and `ComputerPlugin::start` check `window-pane-restore.json` on boot; if `host_pid` is no longer alive, they restore any surviving windows matching `(cg_wid, pid)` and remove the stale journal.

---

## 3. Exact Wire Contracts (Frozen for All Builder Lanes)

### 3.1 Agent Tool (`show_window`) & `WireEvent`

- **Crate:** `crates/computer/src/show_window.rs`, registered in `computer::tools::all` (`crates/computer/src/tools.rs`) and `"output"` category in `crates/tools/src/builtins.rs` (high-level `"interface"`).
- **Tool name:** `"show_window"`, `const DIRECT: bool = true`, `const RISK: Risk = Risk::Mutating`.
- **Args (`ShowWindowArgs`):**
  ```rust
  #[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
  pub struct ShowWindowArgs {
      /// Window identifier (`"w-<CGWindowID>"`, or `"<engine>:w-<CGWindowID>"`) from `computer_windows` / `window_list`.
      /// Optional if `app` or `title` unambiguously identifies one non-self window.
      pub window_id: Option<String>,
      /// Target mesh engine id or friendly name (overrides prefix in `window_id`; omitted = local engine).
      pub engine: Option<String>,
      /// Optional application name filter when resolving without `window_id` (case-insensitive substring).
      pub app: Option<String>,
      /// Optional window title filter or custom pane title override.
      pub title: Option<String>,
      /// Allow interactive input in the pane (default `true`).
      #[serde(default = "default_true")]
      pub interactive: bool,
  }
  ```
- **Self-window refusal:** Resolves target window on the target engine, checks `ax::is_self` + `OwnOrigins` (for browsers displaying theuth's web origins), and refuses with `"refused: cannot open theuth's own window in a pane"`.
- **Receipt line (first line of tool output, parsed by `WindowViewCard.tsx`):**
  ```text
  window view opened · <title> · tile window:<window_id>[?engine=<urlencoded_engine>&app=<urlencoded_app>&interactive=<true|false>]
  ```
- **`WireEvent` (`WindowViewOpened`):**
  - Topic: `"computer.window-view-opened"` (wire versioned `"computer.window-view-opened@1"`).
  - Declared in `ComputerPlugin::declare_wire` and republished in `crates/rpc-compose/src/client_mirror.rs`.
  - Exposure: `EventPolicy::Public` — field names intentionally avoid every `SENSITIVE` word in `wire_exposure.rs` (`key`, `token`, `secret`, `password`, `code`, `pin`, etc.).
  ```rust
  #[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
  #[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
  #[serde(tag = "type")]
  pub enum ComputerWindowEvent {
      WindowViewOpened {
          session: SessionId,
          call_id: String,
          window_id: String,
          title: String,
          app: String,
          #[serde(default, skip_serializing_if = "Option::is_none")]
          engine: Option<String>,
          interactive: bool,
      },
  }
  ```

### 3.2 JSON-RPC Methods (`ScreensApi` in `crates/computer/src/rpc.rs`)

All methods live on `ScreensApi` (`owner = "computer"`, `audience = "owner"`), enforce `rpc_core::owner(ext)?`, enforce `computer.remote_windows` policy for remote/forwarded callers, refuse `theuth`'s own windows, and enforce `guard_self` / `refuse_while_human_only` on all mutating calls. When `engine` names a paired mesh peer, unary RPCs forward via `agent::rpc_forward::engine_peer` + `call_peer` (`ALPN_RPC`).

| Method | Positional Params | Result Type | Notes |
|---|---|---|---|
| `window_list` | `app: Option<String>, engine: Option<String>` | `Vec<WindowSummary>` | Lists non-self visible/restorable windows. |
| `window_open` | `req: WindowOpenReq` | `WindowOpenReply` | Allocates a stream grant, ensures vdisplay + move + capture ready, returns loopback `ws_url` (for local WS clients) + initial geometry + negotiated codec. |
| `window_close` | `stream_id: String, engine: Option<String>` | `()` | Explicit teardown (closing the binary channel also tears down automatically). |
| `window_input` | `window_id: String, event: WindowInputEvent, engine: Option<String>` | `WindowInputReply` | Unary fallback / test / script input path; runs same policy + `guard_self` + dispatcher as binary `ClientControl`. |
| `window_resize` | `window_id: String, width: f64, height: f64, engine: Option<String>` | `WindowResizeReply` | Best-effort AX resize (`Size→Pos→Size`), updates `SCStream`, forces IDR, returns clamped actual size. |
| `window_focus` | `window_id: String, pop_out: Option<bool>, engine: Option<String>` | `()` | Raises/activates window; if `pop_out == Some(true)`, restores window back to main display and activates it. |
| `window_control_mode` | `window_id: String, mode: ControlMode, engine: Option<String>` | `ControlModeReply` | Switches pane between `"pid"` (default) and `"hid"` ("Take control"). |
| `window_request_idr` | `window_id: String, engine: Option<String>` | `()` | Forces immediate VideoToolbox IDR keyframe. |

#### Exact RPC Type Shapes (Rust + TS)

```ts
export type CodecKind = 'avc1' | 'hvc1' | 'jpeg'
export type ControlMode = 'pid' | 'hid'
export type RemoteWindowPolicy = 'allow' | 'view_only' | 'off'

export interface WindowBounds { x: number; y: number; width: number; height: number }

export interface WindowSummary {
  window_id: string        // "w-42"
  title: string
  app: string
  pid: number
  bounds: WindowBounds | null
  focused: boolean
  minimized: boolean
}

export interface WindowOpenReq {
  window_id: string
  engine?: string | null
  codecs: CodecKind[]      // ordered by client preference/capability, e.g. ["avc1", "hvc1", "jpeg"]
  prefer_hevc?: boolean    // opt-in when client prefers hvc1 over default avc1
  max_edge?: number | null // default 2560 local / 1440 remote
  fps?: number | null      // default 60 local / 30 remote
  scale?: number | null    // 1 or 2 (HiDPI backing scale; default 2 local, 1 remote)
}

export interface WindowOpenReply {
  stream_id: string
  /** Loopback binary WebSocket URL for local clients: `ws://127.0.0.1:<port>/window/<stream_id>?grant=<grant>`.
   *  Null when caller is remote (remote clients dial Noise Link Mode 4 instead). */
  ws_url: string | null
  codec: CodecKind
  width_px: number
  height_px: number
  logical_w: number
  logical_h: number
  scale: number
  title: string
  app: string
  interactive: boolean
  control_mode: ControlMode
  degraded_inplace: boolean
  driver_host: 'desktop' | 'engine' | 'fallback'
}

export interface KeyModifiers { shift: boolean; ctrl: boolean; alt: boolean; meta: boolean }

export type WindowInputEvent =
  | { kind: 'move'; x: number; y: number }
  | { kind: 'mouse_down'; x: number; y: number; button: 'left' | 'right' | 'middle'; click_count: number; modifiers: KeyModifiers }
  | { kind: 'mouse_up'; x: number; y: number; button: 'left' | 'right' | 'middle'; click_count: number; modifiers: KeyModifiers }
  | { kind: 'scroll'; x: number; y: number; dx: number; dy: number; pixel_delta: boolean; modifiers: KeyModifiers }
  | { kind: 'key_down'; dom_code: string; text?: string | null; modifiers: KeyModifiers; repeat?: boolean }
  | { kind: 'key_up'; dom_code: string; modifiers: KeyModifiers }
  | { kind: 'type_text'; text: string }
  | { kind: 'chord'; chord: string }

export interface WindowInputReply {
  ok: boolean
  occluded_by_self?: boolean
}

export interface WindowResizeReply {
  requested_w: number
  requested_h: number
  actual_w: number
  actual_h: number
  clamped: boolean
}

export interface ControlModeReply {
  mode: ControlMode
  degraded_inplace: boolean
}
```

### 3.3 Config Schema (`computer:` section in `crates/computer/src/lib.rs`)

```yaml
computer:
  enabled: true
  remote_windows: allow   # allow | view_only | off (default: allow)
  window_hevc: true       # permit HEVC negotiation when client supports hvc1 (default: true; H.264 remains default unless requested)
```

- Local peers (`!peer.remote()` && `ext.get::<Forwarded>().is_none()`): always allowed when `computer.enabled`.
- Authenticated remote owner devices (`peer.remote()` over Link Noise IK, or `Forwarded` from a paired mesh peer):
  - `allow` (default): full streaming + input + resize + control mode.
  - `view_only`: streaming allowed (`interactive: false`), `window_input`/`window_resize`/`window_focus`/`window_control_mode` refused with `"remote window input is disabled (view_only)"`.
  - `off`: `window_open`, `window_list`, Mode 4, and `ALPN_WINDOW` refused with `"remote windows are disabled"`.
- Share-link guests (`peer.guest().is_some()`): **always refused** (`UNAUTHORIZED`).

### 3.4 Binary Frame Wire Format (Shared Across Loopback WS, iroh QUIC, Link Mode 4, and UDS)

Every video/control message on the binary data plane uses a **32-byte fixed big-endian header** followed by `payload_len` bytes:

```text
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|  version (1)  |  frame_type   |             flags             |  0..4
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                            gop_id                             |  4..8
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                              seq                              |  8..12
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                         pts_us (hi)                           | 12..16
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                         pts_us (lo)                           | 16..20
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|           width_px            |           height_px           | 20..24
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|           logical_w           |           logical_h           | 24..28
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                          payload_len                          | 28..32
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                    payload (payload_len B)                    | 32..
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

- **`frame_type` (`u8`):**
  - `0x01` `VideoConfig`: `[codec_str_len: u8][codec_str: UTF-8][extradata: avcC or hvcC bytes]`. Sent before the first IDR and whenever encoder parameter sets or dimensions change.
  - `0x02` `VideoKey`: IDR keyframe access unit (AVCC/HVCC 4-byte length-prefixed NALs straight from VideoToolbox `CMBlockBuffer`).
  - `0x03` `VideoDelta`: P-frame access unit (0 B-frames, IP-only).
  - `0x04` `JpegFrame`: raw JPEG bytes (fallback when WebCodecs unavailable or non-macOS host).
  - `0x05` `Geometry`: UTF-8 JSON `{ "logical_w": f64, "logical_h": f64, "window_x": f64, "window_y": f64, "scale": f32, "clamped": bool, "title": string, "focused": bool, "control_mode": "pid"|"hid", "degraded_inplace": bool }`.
  - `0x06` `Closed`: UTF-8 JSON `{ "reason": string }` (`"window_closed" | "app_quit" | "driver_exited" | "revoked"`).
  - `0x07` `Error`: UTF-8 JSON `{ "message": string, "recoverable": bool }`.
  - `0x10` `ClientControl` (client → server on WS & Mode 4): UTF-8 JSON `ClientControlMsg` (see §3.5).
- **`flags` (`u16 BE`):**
  - `0x0001`: `CODEC_HEVC` (`0` = `avc1`, `1` = `hvc1`; ignored on `JpegFrame`)
  - `0x0002`: `HIDPI_2X` (backing scale > 1.0)
  - `0x0004`: `DEGRADED_INPLACE` (virtual display unavailable)
  - `0x0008`: `CONTROL_HID` (currently in HID "Take control" mode)
- **Max payload ceiling:** `8 MiB` (well within Link Noise `MAX_AUTH_MSG = 32 MiB` and WS limits; typical P-frames are 3–18 KiB and IDRs 40–150 KiB).

### 3.5 Control-Stream Messages (`ClientControlMsg`)

Used on the iroh `ALPN_WINDOW` bidirectional control stream (framed as `u32 BE len + UTF-8 JSON`) AND inside `frame_type = 0x10` frames on loopback WS and Link Mode 4 (so 60 Hz mouse moves and scroll wheels avoid JSON-RPC request/response round-trip overhead while executing the exact same `WindowHub` auth + `guard_self` + input pipeline):

```json
{ "op": "input", "event": { /* WindowInputEvent */ } }
{ "op": "resize", "width": 1024, "height": 768 }
{ "op": "focus", "pop_out": false }
{ "op": "control_mode", "mode": "hid" }
{ "op": "request_idr" }
{ "op": "quality", "max_edge": 1440, "fps": 30, "scale": 1 }
```

### 3.6 Codec Negotiation

1. Before opening the binary stream, the UI probes WebCodecs in `decoder.ts`:
   - Checks `window.isSecureContext && typeof VideoDecoder === 'function'`.
   - Probes `VideoDecoder.isConfigSupported({ codec: 'avc1.640028', hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })` (falling back to Main profile `'avc1.4D4028'`).
   - Probes `VideoDecoder.isConfigSupported({ codec: 'hvc1.1.6.L123.B0', hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })` (strictly `hvc1.*`, never `hev1.*`).
2. Client builds `codecs`: e.g. `['avc1', 'hvc1', 'jpeg']` (or `['hvc1', 'avc1', 'jpeg']` when `prefer_hevc` is true, e.g. remote Link or user preference; `['jpeg']` when WebCodecs is missing).
3. Server selects:
   - On macOS with VideoToolbox: **`avc1` by default** when `codecs` includes `'avc1'` (or **`hvc1`** if `prefer_hevc == true` AND `codecs` includes `'hvc1'` AND `cfg.window_hevc == true`); `'jpeg'` only if neither video codec is supported.
   - Off macOS (fallback host): `'jpeg'`.
4. Server emits `VideoConfig (0x01)` with exact RFC 6381 codec string (`avc1.640028` / `hvc1.1.6.L123.B0`) and raw `avcC`/`hvcC` bytes immediately before every new stream's first IDR and whenever dimensions or codec change.
5. **Sender-side backpressure (bounded to 3 frames):** Each subscriber's outbound channel holds at most **`MAX_QUEUED_FRAMES = 3`**. On overflow:
   - Drop queued `VideoDelta` frames (preserving `VideoConfig`/`Geometry`/`Closed`/`Error`).
   - On iroh QUIC, call `SendStream::reset(0u32.into())` on the stalled GOP's uni stream.
   - Step down `VTCompressionSession` `AverageBitRate` by `25%` (floor `500 kbps`; recover `+10%` per 2 s without drops) and force `ForceKeyFrame = true` on the next frame (incrementing `gop_id`).

### 3.7 Transport Matrix & How the UI Obtains a Binary Channel

| Environment | How UI detects it | Binary Channel | Underlying Engine Path |
|---|---|---|---|
| **Local macOS Desktop** (`theuth-desktop` Tauri WKWebView) | `client.loopback === true` | Calls `api.window_open(req)` → receives `ws_url` (`ws://127.0.0.1:<port>/window/<stream_id>?grant=<grant>`) → opens native `new WebSocket(ws_url)` (`binaryType = 'arraybuffer'`). CSP in `tauri.conf.json` already allows `ws://127.0.0.1:*`. | Local `WindowHub` loopback WS server (`127.0.0.1:0`, single-use 32-byte grant, 30 s TTL) → `theuth-desktop` UDS host (or local `t` fallback) — or, if `engine` is a remote paired peer, bridges directly over iroh `ALPN_WINDOW`. |
| **Web SPA via Relay** (Chrome / Safari / remote desktop browser) | `!client.loopback && client.linkEngine !== null` | Instantiates `new LinkWindowChannel(client.linkEngine, openReq)` (**Noise Link Mode 4**, `MODE_WINDOW = 4`, mirroring `LinkDesktopChannel` in `crates/desktop/ui/src/link/desktop-channel.ts`). | Connects to `/h/<engineId>` → Noise IK payload `[4]` → sends `WindowMode4Open` JSON → receives `WindowMode4Ack` (`{ ok: true, ...WindowOpenReply }` or `{ error }`) → pumps 32-byte-framed binary packets inside Noise records (`MAX_CHUNK = 65_518 B`, 3-frame bounded sender queue). If `engine` names another mesh peer, `crates/link` bridges to `ALPN_WINDOW`. |
| **iOS App** (Tauri iOS WKWebView connected to paired Mac) | Connected to remote Mac via `LinkTransport` (`!client.loopback && client.linkEngine !== null`) | Uses the **exact same `LinkWindowChannel` (Noise Mode 4)** as Web SPA. (Note: `ios_engine.rs` has no mesh transport; viewing a Mac from iOS always connects via `LinkTransport`. If a future iOS build enables mesh, `client.loopback === true` automatically takes the loopback WS path.) | Same Mode 4 path as Web SPA → decodes via hardware WebCodecs `VideoDecoder` (VideoToolbox on iOS 17/18/26 WKWebView) or binary JPEG fallback. |
| **Mesh Engine ↔ Engine** (Mac ↔ Mac, Linux ↔ Mac) | Caller passes `engine: "<mac-id>"` | Local UI still uses its normal loopback WS (or Mode 4 if Web SPA connected to a different front-door engine); engine transparently bridges to target peer over iroh QUIC **`ALPN_WINDOW = "theuth/window/1"`**. | `mesh::Net` `WindowGate` verifies `net.is_paired(&peer)` → dedicated `iroh::endpoint::Connection` with **1 bidi control stream** (`WindowMeshOpen`→`WindowMeshAck` + JSON `ClientControlMsg`/`ServerControlMsg`) + **1 uni stream per GOP** (reset on new GOP or overflow). |

#### Link Mode Number (`crates/link/src/conn.rs`)
Existing authenticated Noise IK mode bytes in `crates/link/src/conn.rs:515-529`:
- `0` = `run_api` (JSON-RPC)
- `1` = `run_acp` (ACP)
- `2` = guest handshake (`crates/link/src/conn.rs:158`)
- `3` = `run_desktop` (noVNC raw desktop tunnel)
- **`4` = `run_window` (NEW — authenticated owner sessions only, never guests!)**

Handshake on Mode 4 (mirrors `run_desktop` at `conn.rs:833-995`):
1. Client sends Noise IK msg1 with payload `[4]`. Unknown keys are rejected at `conn.rs:158` (since only modes `0 | 2` allow unknown keys).
2. Client sends 1 JSON record (`MAX_WINDOW_OPEN = 64 KiB`): `WindowOpenReq` (same struct as RPC `window_open`).
3. Engine resolves the `WindowBridge` registered on `rt.extension`, verifies `computer.remote_windows != off`, opens the local or mesh `ALPN_WINDOW` stream, and replies 1 JSON record: `{"ok": true, "reply": <WindowOpenReply>}` or `{"error": "<message>"}`.
4. Both sides pump raw binary frames (32-byte header + payload) inside Noise transport records (`splitRecords` / `Reassembler`). Engine enforces the 3-frame bounded outbound queue before encrypting into Noise records so slow WAN links drop delta frames instead of building TCP bufferbloat.

#### Mesh ALPN (`ALPN_WINDOW = "theuth/window/1"`)
- Constant `pub const ALPN_WINDOW: &str = "theuth/window/1";` in `crates/replica/src/lib.rs`.
- Registered in `crates/mesh/src/net.rs` via a dedicated `WindowGate` `ProtocolHandler` (exact mirror of `A2aGate` / `ContactAlpn` at `net.rs:60, 499, 602, 2236`), EXCEPT `WindowGate` admits **only paired family peers** (`net.is_paired(&peer) && !net.dropped(&peer)`).
- `mesh::Mesh` exposes `DialWindow(PeerId)` returning a dedicated `iroh::endpoint::Connection` opened with `ALPN_WINDOW` (not cached with `ALPN_RPC`, so closing a window pane closes its QUIC connection cleanly).
- Over that `Connection`:
  - **Stream 0 (client-opened bidi):** `u32 BE` length-prefixed JSON `WindowOpenReq` → `WindowMeshAck` (`{ ok, reply } | { error }`), then ongoing `ClientControlMsg` (client→server) and `Geometry`/`Closed`/`Error` (server→client).
  - **Uni streams (server-opened, 1 per GOP):** each uni stream carries a sequence of 32-byte-framed packets for one `gop_id`: optional `VideoConfig (0x01)` → `VideoKey (0x02)` → `VideoDelta (0x03)...` (or `JpegFrame (0x04)` if JPEG mode). When a new GOP begins or the sender's 3-frame queue overflows, the server calls `prev_send.reset(0u32.into())` and opens a fresh uni stream for the new IDR.

---

## 4. UI Component Design (`crates/desktop/ui`)

### 4.1 Tile Registration & Arrival
- **Tile kind:** `'window'` (`tile:window:<session>:<key>`, where `key = engine ? `${engine}:${windowId}` : windowId`).
- **`WindowProps`** in `crates/desktop/ui/src/components/tiles/open.ts`:
  ```ts
  export type WindowProps = {
    windowId: string
    title: string
    app: string
    engine?: string
    interactive?: boolean
  }
  export const openWindowTile = (host: string, props: WindowProps): string | null =>
    openTile({ kind: 'window', host, key: props.engine ? `${props.engine}:${props.windowId}` : props.windowId, props })
  ```
- **Registry (`registry.tsx`):** `window: lazyTile((tile) => (tile.props as WindowProps).title || (tile.props as WindowProps).app || 'Window', () => import('./kinds/window'), 'windowTile')` and `TILE_ICONS.window = AppWindow` (from `lucide-react`).
- **Event arrival (`tile-arrival.ts` + `App.tsx`):** `App.tsx` subscribes `on("computer.window-view-opened@1", "WindowViewOpened", (e) => windowViewOpened(e, visible(e.session)))`. When visible and `tileable(e.session)`, opens the tile beside the chat; on phones/non-tiling views, the transcript card is the entry point (matching `ptyViewOpened`).
- **Transcript card (`WindowViewCard.tsx` + `MessageTool.tsx`):** Dispatched on `tool.name === 'show_window'`. Parses the receipt line (`window view opened · <title> · tile window:<window_id>?...`), shows app + title + engine badge, and provides an **Open** button (opens tile on desktop/tablet, or full-screen modal/route on phones) so reopening works across reloads.

### 4.2 `WindowViewer` & WebCodecs Decoder (`components/window/`)
- **Decoder (`decoder.ts`):**
  - On `VideoConfig (0x01)`: parses `[codec_str_len][codec_str][extradata]`, creates/reconfigures `new VideoDecoder({ output, error })` with `{ codec: codecStr, description: extradata, hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true }`, marks `awaitingKey = true`.
  - On `VideoKey (0x02)`: resets `awaitingKey = false`, decodes `new EncodedVideoChunk({ type: 'key', timestamp: ptsUs, data: payload })`.
  - On `VideoDelta (0x03)`: if `awaitingKey` or `gopId < activeGopId`, silently drops (prevents WebCodecs decode errors after drops); otherwise decodes `type: 'delta'`.
  - In `output(frame: VideoFrame)`: draws `ctx.drawImage(frame, 0, 0, canvas.width, canvas.height)` and **immediately calls `frame.close()` in a `finally` block** (mandatory on macOS/iOS WebKit to prevent `IOSurface` pool exhaustion).
  - If `VideoDecoder` throws or `decodeQueueSize > 4`, resets decoder, sets `awaitingKey = true`, and sends `{ op: 'request_idr' }` (after 3 consecutive decoder errors, transparently reconnects requesting `codecs: ['jpeg']`).
  - On `JpegFrame (0x04)`: `createImageBitmap(new Blob([payload], { type: 'image/jpeg' }))` → `ctx.drawImage(bmp, ...)` → `bmp.close()`.
- **Letterbox & Exact Pointer Mapping:**
  - Canvas container uses CSS flex centering over a subtle matte background (`bg-neutral-950/90`).
  - Compute painted rect `(drawX, drawY, drawW, drawH)` inside the container using `object-contain` math against `(logicalW, logicalH)`:
    ```ts
    const scale = Math.min(containerW / logicalW, containerH / logicalH)
    const drawW = logicalW * scale
    const drawH = logicalH * scale
    const drawX = (containerW - drawW) / 2
    const drawY = (containerH - drawH) / 2
    ```
  - Pointer events outside `[drawX..drawX+drawW, drawY..drawY+drawH]` are ignored. Inside, map strictly to window-local logical points:
    ```ts
    const wx = ((clientX - rect.left - drawX) / drawW) * logicalW
    const wy = ((clientY - rect.top - drawY) / drawH) * logicalH
    ```
  - Pointer moves throttled to 60 Hz (`requestAnimationFrame`); wheel deltas coalesced per frame (`pixel_delta: e.deltaMode === 0`).
- **Pane Resize → Native Window Resize:**
  - `ResizeObserver` attached to the viewport container, **strictly gated by `isVisibleHost(el)`** (reused/exported from `TerminalViewer.tsx:85`) so inactive `[inert]` Trellis tabs never resize the real window.
  - Debounced **150 ms**, ignoring deltas `< 4 px` and containers `< 160×120`, only active when **"Sync size"** toggle is on (default `true` on desktop/tablet, `false` on narrow phone viewports to avoid multi-viewer resize fighting).
  - Sends `{ op: 'resize', width: Math.round(w), height: Math.round(h) }` (or `api.window_resize`). When the native app clamps (`clamped === true`), `WindowViewer` displays a compact badge (`800×600 · clamped`) in the tile header and letterboxes cleanly.
- **Tile Header Controls (`kinds/window.tsx`):**
  - Connection status dot + codec/FPS pill (e.g. `H.264 · 2×` or `HEVC` or `JPEG` + `in-place` warning tag if degraded).
  - **"Take control" toggle** (`pid` ↔ `hid`): highlighted amber pill when active with tooltip `"Using host hardware cursor for full DnD / toolkit compatibility"`. Disabled when `view_only` / `!interactive`.
  - **"Sync size" toggle** (resize native window to pane vs scale-to-fit).
  - **"Send Keys" dropdown** (mirrors `rfb.tsx:14-26`: `Esc`, `Cmd+Tab`, `Cmd+C`, `Cmd+V`, `Cmd+Z`, `Cmd+W`, `Ctrl+C`).
  - **"Pop out / Focus" button** (calls `window_focus(windowId, true, engine)` to bring the native window back onto the main monitor and activate it).
- **iOS / Touch UX:**
  - Single tap = left click; double tap = double click (`click_count: 2`); 450 ms long-press = right click; two-finger vertical/horizontal drag = `scroll`.
  - Keyboard toggle button in header focuses a hidden `<input autoCapitalize="off" autoCorrect="off" spellCheck={false}>` (`onInput` → `type_text`, `onKeyDown` for `Backspace`/`Enter`) paired with a compact touch modifier/special keybar (`Esc`, `Tab`, `Cmd`, `Ctrl`, `Alt`, `↑ ↓ ← →`), matching `TerminalViewer.tsx:112`.

---

## 5. Phased Build Plan (5 File-Disjoint Builder Lanes)

All lanes run inside `/Users/sky/Develop/skymoore/theuth-window-pane` on `feat/window-pane`. File ownership is **strictly disjoint** across all 5 lanes.

```text
Wave 1 (parallel):  Lane 1 (winstream + desktop host)  ║  Lane 4 (UI + Mode 4 client)
                         │                                      │
Wave 2 (parallel):  Lane 2 (computer + tools)  ║  Lane 3 (mesh ALPN + link Mode 4 + rpc-compose)
                         └──────────────────┬───────────────────┘
                                            ▼
Wave 3 (serial):    Lane 5 (wire schema snapshots, wire_exposure, TS bindings, full verification)
```

*(Lanes 2 and 3 can also begin in Wave 1 against the frozen §3 Rust signatures/traits, running final `cargo check` once Lane 1 lands `crates/winstream` + `Cargo.toml`.)*

---

### Lane 1 — Native Driver Crate & Desktop Host (`crates/winstream` + `crates/desktop`)

**Exact files owned:**
- `Cargo.toml` (add workspace deps: `winstream = { path = "crates/winstream" }`, `objc2-video-toolbox = { version = "0.3.2", ... }`, `objc2-core-video = { version = "0.3.2", ... }`, `objc2-core-media = { version = "0.3.2", ... }`; bump `screencapturekit` to `"12.0.1"`)
- `crates/winstream/Cargo.toml` *(new)*
- `crates/winstream/src/lib.rs` *(new)*
- `crates/winstream/src/protocol.rs` *(new)*
- `crates/winstream/src/restore.rs` *(new)*
- `crates/winstream/src/uds.rs` *(new)*
- `crates/winstream/src/macos/mod.rs` *(new)*
- `crates/winstream/src/macos/vdisplay.rs` *(new)*
- `crates/winstream/src/macos/skylight.rs` *(new)*
- `crates/winstream/src/macos/ax_resize.rs` *(new)*
- `crates/winstream/src/macos/capture.rs` *(new)*
- `crates/winstream/src/macos/encoder.rs` *(new)*
- `crates/winstream/src/fallback.rs` *(new)*
- `crates/desktop/Cargo.toml` (add macOS-only `winstream = { workspace = true }`)
- `crates/desktop/src/window_driver.rs` *(new)*
- `crates/desktop/src/lib.rs` (start `window_driver` in `desktop::configure`; call `window_driver::shutdown()` in `RunEvent::Exit`)
- `crates/desktop/src/quit.rs` (call `window_driver::shutdown()` in `on_exit` before daemon stop)

**What to implement:**
1. Full `winstream` binary frame encoder/decoder (§3.4) with unit tests covering header round-trip, flags, `VideoConfig` framing, and 8 MiB limit.
2. `restore.rs` journal (`window-pane-restore.json`) atomic save/remove/sweep with unit tests.
3. `uds.rs` UDS server (`LocalHost` wrapped on `window-driver.sock` + `window-driver.json` + peer UID + token auth) and `RemoteHost` client with loopback socket unit test.
4. macOS `vdisplay.rs` (runtime `CGVirtualDisplay` lookup, diagonal origin, `keep_main`, `SLWindowMirroringManager::extend:`, graceful `Unavailable` fallback), `ax_resize.rs` (`AXEnhancedUserInterface` toggle + `Size→Pos→Size` + readback), `skylight.rs` (`dlopen`/`dlsym` `SLEventPostToPid` + fields `40/51/91/92` + `CGEventSetWindowLocation` + activation type 13 subtype 1 + `(-1,-1)` decoy + `SLSEventAuthenticationMessage` on keys only + `FocusGuard` + HID escape hatch + W3C `dom_code`→`CGKeyCode` table + refused chords).
5. macOS `capture.rs` (`screencapturekit 12.0.1` `SCStream` + dynamic `update_configuration`) and `encoder.rs` (`objc2-video-toolbox 0.3.2` H.264/HEVC IP-only, 0 B-frames, `EnableLTR=false`, `RealTime`, `LowLatencyRateControl`, `ForceKeyFrame`, `avcC`/`hvcC` extraction + JPEG fallback).
6. `WindowBridge` trait in `winstream::lib` so `computer` and `link` communicate via `rt.extension` with zero cyclic deps.
7. `crates/desktop/src/window_driver.rs` hosting the UDS server inside `theuth-desktop` (dispatching `CGVirtualDisplay` creation/destruction onto AppKit's main thread via `app.run_on_main_thread`).

**Dependencies:** None (Wave 1).

**Check commands:**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p winstream -p desktop --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p winstream
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p winstream -p desktop --all-targets -- -D warnings
```

---

### Lane 2 — Engine Hub, `show_window` Tool & `ScreensApi` RPC (`crates/computer` + `crates/tools`)

**Exact files owned:**
- `crates/computer/Cargo.toml` (add `winstream`, `wire`, `replica`, `mesh`, `tokio-tungstenite`, `tokio-util`, `bytes`, `rand`, `hex`)
- `crates/computer/src/lib.rs` (add `RemoteWindowPolicy` + `window_hevc` to `ComputerConfig`, wire `WindowHub` into `Ctx`, startup restore-journal sweep, shutdown hook, `declare_wire` for `ComputerWindowEvent`)
- `crates/computer/src/tools.rs` (add `window_hub` to `Ctx`, register `ShowWindowTool` in `all()`, update `all_registers_computer_tools_then_native_with_their_risks`)
- `crates/computer/src/show_window.rs` *(new)* (`ShowWindowArgs`, `ComputerWindowEvent::WindowViewOpened`, `ShowWindowTool`, receipt formatting, unit tests)
- `crates/computer/src/window_hub.rs` *(new)* (`WindowHub`, UDS desktop-host probe + `LocalHost` fallback + desktop-exit crash watchdog, loopback binary WS server on `127.0.0.1:0` with single-use 32-byte grants, bounded 3-frame per-subscriber drop queue + VT bitrate step-down + IDR trigger, `WindowBridge` impl registered on `rt.extension`, `WindowAlpn` mesh server + `DialWindow` mesh client bridging bidi control + uni-per-GOP with `reset()` on drop, `ax::is_self`/`OwnOrigins` filter, `guard_self`/`refuse_while_human_only`, `RemoteWindowPolicy` enforcement)
- `crates/computer/src/rpc.rs` (add `window_list`, `window_open`, `window_close`, `window_input`, `window_resize`, `window_focus`, `window_control_mode`, `window_request_idr` to `ScreensApi` + `ScreensApiServer`, forwarding remote `engine` calls via `agent::rpc_forward`)
- `crates/tools/src/builtins.rs` (add `"show_window"` to the `"output"` category list)

**What to implement:**
- All §3.1–§3.6 engine logic, policy enforcement, host routing (`theuth-desktop` UDS → `t` `LocalHost`), loopback WS endpoint, and `ALPN_WINDOW` GOP-per-uni-stream pump.
- Unit tests for: `ShowWindowArgs` parsing & receipt formatting, `RemoteWindowPolicy` (`allow`/`view_only`/`off`) + guest rejection + `is_self`/`OwnOrigins` rejection, 3-frame bounded queue delta-drop & IDR trigger, and loopback WS grant auth (reject missing/wrong/reused grant).

**Dependencies:** Needs Lane 1's `winstream` crate (and Lane 3's `replica::ALPN_WINDOW` + `mesh::WindowAlpn`/`DialWindow` for the mesh bridge; can stub behind a `#[cfg]` or compile against Lane 1+3's frozen trait signatures).

**Check commands:**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p computer -p tools --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p computer
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p tools --lib -- builtins:: categories::
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p computer -p tools --all-targets -- -D warnings
```

---

### Lane 3 — Mesh `ALPN_WINDOW`, Link Noise Mode 4 & `rpc-compose` Wiring

**Exact files owned:**
- `crates/replica/src/lib.rs` (add `pub const ALPN_WINDOW: &str = "theuth/window/1";`)
- `crates/mesh/src/net.rs` (register `ALPN_WINDOW` on `Endpoint`/`Router` via `WindowGate` paired-peer-only `ProtocolHandler`, add `WindowAlpn` trait + `Net::set_window_handler` + `Net::dial_window(&self, peer: &PeerId) -> anyhow::Result<Connection>`)
- `crates/mesh/src/lib.rs` (expose `SetWindowHandler` and `DialWindow` actor messages on `Mesh`)
- `crates/link/Cargo.toml` (add `winstream = { workspace = true }`)
- `crates/link/src/conn.rs` (add mode `4 => run_window(c, &mut transport, &key, deadline).await` alongside mode 3 `run_desktop`; verify authenticated known peer only; open via `winstream::WindowBridge` from `c.ctx.rt`; enforce 3-frame bounded outbound queue before Noise encryption; unit tests for Mode 4 handshake, guest rejection, and delta-drop under backpressure)
- `crates/rpc-compose/src/acp.rs` (install `computer`'s `WindowAlpn` handler on `Mesh` beside `serve_desktop` at line 194)
- `crates/rpc-compose/src/client_mirror.rs` (add `computer::show_window::ComputerWindowEvent` to `republish!`)

**What to implement:**
- Raw `iroh::endpoint::Connection` plumbing for `ALPN_WINDOW` (paired peers only, dedicated connection per window session so uni-stream-per-GOP `reset()` works cleanly without affecting cached `ALPN_RPC` connections).
- Noise Link Mode 4 handler mirroring `run_desktop`, carrying 32-byte binary frames with bounded sender queue.
- `rpc-compose` wiring for both mesh accept and `WindowViewOpened` event mirroring.

**Dependencies:** Needs `winstream::WindowBridge` trait from Lane 1 (and `computer::window_hub::window_alpn_handler` from Lane 2 for `rpc-compose/src/acp.rs`).

**Check commands:**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p replica -p mesh -p link -p rpc-compose --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p mesh -p link -p rpc-compose --lib
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p replica -p mesh -p link -p rpc-compose --all-targets -- -D warnings
```

---

### Lane 4 — Desktop / Web / iOS UI (`crates/desktop/ui/src/**` excluding `src/rpc/bindings/**`)

**Exact files owned:**
- `crates/desktop/ui/src/link/window-channel.ts` *(new)* (Mode 4 Noise channel, `MODE_WINDOW = 4`, mirrors `desktop-channel.ts`, sends `WindowOpenReq`, waits for ack, pumps `ArrayBuffer` frames both ways)
- `crates/desktop/ui/src/link/window-channel.test.ts` *(new)*
- `crates/desktop/ui/src/components/window/wire.ts` *(new)* (frozen §3.2/§3.4 TypeScript types, 32-byte `DataView` header parser/serializer, typed `client.call` helpers so Lane 4 builds independently before Lane 5 regenerates `src/rpc/bindings/*`)
- `crates/desktop/ui/src/components/window/decoder.ts` *(new)* (`probeCodecs()`, WebCodecs `VideoDecoder` with `optimizeForLatency: true` + immediate `frame.close()` + `gopId` guard + auto-IDR/JPEG fallback)
- `crates/desktop/ui/src/components/window/decoder.test.ts` *(new)*
- `crates/desktop/ui/src/components/window/WindowViewer.tsx` *(new)* (channel selection loopback WS vs `LinkWindowChannel`, letterbox rect + pointer mapping, `ResizeObserver` gated by `isVisibleHost`, "Take control" toggle, "Sync size" toggle, Send Keys menu, Pop out / Focus, iOS touch gestures + hidden `<input>` soft keyboard + mobile keybar)
- `crates/desktop/ui/src/components/window/WindowViewer.test.ts` *(new)*
- `crates/desktop/ui/src/components/tiles/kinds/window.tsx` *(new)* (`windowTile` with `TileFrame`, `<Capability>`, `WindowViewer`, `popOutTile`)
- `crates/desktop/ui/src/components/chat/WindowViewCard.tsx` *(new)*
- `crates/desktop/ui/src/components/chat/WindowViewCard.test.ts` *(new)*
- `crates/desktop/ui/src/components/chat/requirements.ts` (add `windowRequirements`: `window_open`, `window_input`, `window_resize`, `window_focus`, `window_control_mode`)
- `crates/desktop/ui/src/components/tiles/open.ts` (add `WindowProps`, `openWindowTile`)
- `crates/desktop/ui/src/components/tiles/registry.tsx` (register `window` in `TILE_KINDS` and `TILE_ICONS`)
- `crates/desktop/ui/src/components/tiles/popout.test.ts` (add `window` sample + mock `WindowViewer`)
- `crates/desktop/ui/src/lib/tile-arrival.ts` (add `windowViewOpened`)
- `crates/desktop/ui/src/components/chat/MessageTool.tsx` (dispatch `tool.name === 'show_window'` → `<WindowViewCard>`)
- `crates/desktop/ui/src/App.tsx` (subscribe `on("computer.window-view-opened@1", "WindowViewOpened", ...)`)

**What to implement:**
- Complete §4 UI, decoder, Mode 4 channel, letterbox math, `isVisibleHost`-gated resize, Take-control toggle, iOS touch & soft-keyboard support, transcript card, and Vitest unit suite.

**Dependencies:** None (Wave 1 — codes directly to §3 frozen contract via `window/wire.ts`).

**Check commands:**
```bash
cd crates/desktop/ui && bun run check
cd crates/desktop/ui && bun run test -- src/link/window-channel.test.ts src/components/window/decoder.test.ts src/components/window/WindowViewer.test.ts src/components/chat/WindowViewCard.test.ts src/components/tiles/popout.test.ts
cd crates/desktop/ui && bun run test
cd crates/desktop/ui && bun run build
```

---

### Lane 5 — Generated Wire Fixtures, TS Bindings & Full Verification (Exclusive Owner)

**Exact files owned:**
- `Cargo.lock`
- `crates/theuth/tests/wire_exposure.txt`
- `crates/theuth/tests/fixtures/wire/openrpc-v1.json`
- `crates/theuth/tests/fixtures/wire/methods.json`
- `crates/theuth/tests/fixtures/wire/surface-catalog.json`
- `crates/theuth/tests/fixtures/wire/surface-catalog-compact.txt`
- `crates/theuth/tests/fixtures/wire/client-auxiliary.json`
- `bindings/**`
- `crates/desktop/ui/src/rpc/bindings/**`

**What to implement:**
1. After Lanes 1–4 land, regenerate wire schema snapshots, exposure snapshot, and TypeScript RPC bindings.
2. Verify zero sensitive-field lint violations in `wire_exposure.rs` and zero unintended diffs across unrelated wire domains.
3. Run full workspace Rust + UI verification gates.

**Dependencies:** Runs after Lanes 1, 2, 3, and 4 complete (Wave 3).

**Check commands:**
```bash
just wire-schema-accept
UPDATE_WIRE_EXPOSURE=1 CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p theuth --test wire_exposure
just ts-desktop
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p theuth -p desktop --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p theuth --test wire_schema_snapshot --test wire_exposure
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p winstream -p computer -p mesh -p link -p rpc-compose --lib
cd crates/desktop/ui && bun run check && bun run test && bun run build
```

---

## 6. Test Plan

### 6.1 Automated Tests
- **`winstream` unit tests:** 32-byte binary header encode/decode & malformed/oversized rejection; `avcC`/`hvcC` `VideoConfig` framing; `window-pane-restore.json` atomic write/load/stale-PID sweep; UDS server/client token + UID handshake + binary streaming; W3C `dom_code` → `CGKeyCode` & refused-chord filter; macOS-only `#[ignore]` hardware test exercising `CGVirtualDisplay` creation/teardown and `VTCompressionSession` encoding a synthetic `CVPixelBuffer` to verify valid `avcC` + IDR NALs.
- **`computer` unit tests:** `ShowWindowTool` argument resolution, self-window refusal (`ax::is_self`, `OwnOrigins`), receipt format, `RemoteWindowPolicy` (`allow`, `view_only`, `off`), `guard_self` / `refuse_while_human_only` blocking during pending `human_only` approvals, loopback WS single-use grant auth, and 3-frame bounded queue delta-drop + IDR trigger.
- **`link` & `mesh` unit tests:** Noise Mode 4 handshake, rejection of unauthenticated/guest keys, backpressure frame-drop behavior, and `ALPN_WINDOW` paired-peer gating + uni-stream-per-GOP reset semantics.
- **UI Vitest suite:** `window-channel.test.ts` (Noise Mode 4 handshake, chunk reassembly, error/close propagation), `decoder.test.ts` (`avc1`/`hvc1` probing, `gopId` drop recovery, `frame.close()` called on every frame, JPEG fallback), `WindowViewer.test.ts` (letterbox `object-contain` coordinate projection, gutter click ignore, `isVisibleHost` resize gating, 150 ms debounce, clamping badge, Take-control toggle), `WindowViewCard.test.ts` (receipt parsing), `popout.test.ts` (`window` tile pop-out).
- **Wire contract tests:** `wire_schema_snapshot` and `wire_exposure` in `crates/theuth`.

### 6.2 Manual End-to-End Smoke Test (macOS)
1. **Setup:** Open `TextEdit` with a blank document on the primary Mac monitor; note its screen position and size (e.g., `(120, 120, 640×480)`). Launch `theuth-desktop` (confirm `<data_dir>/window-driver.sock` exists).
2. **Open in pane:** Ask the agent to run `show_window` for TextEdit (or open via `window_list`). Verify:
   - `CGVirtualDisplay` appears in System Settings → Displays positioned diagonally; the Mac's primary display remains main and the local cursor cannot wander into it.
   - TextEdit moves off the primary monitor onto the virtual display and streams smoothly inside the `theuth` workspace pane with `H.264` badge.
   - `window-pane-restore.json` records TextEdit's original frame `(120, 120, 640×480)`.
3. **Drive via PID mode (default):** Click inside the TextEdit pane and type `"hello window pane"`, press Enter, select text, scroll. Verify:
   - Text appears live in TextEdit at ~15–30 ms latency.
   - `theuth` remains frontmost and the physical macOS cursor never jumps.
4. **Resize:** Drag the Trellis pane divider wider and narrower (and narrow below TextEdit's minimum width). Verify:
   - TextEdit resizes smoothly to match the pane; when clamped below minimum width, the pane shows the `clamped` badge and letterboxes cleanly with accurate click targeting.
5. **Take control (HID toggle):** Toggle **"Take control"** on, drag selected text inside TextEdit (or open a Chrome/Electron window and test HTML5 drag-and-drop), then toggle it back off.
6. **Close & restore:** Close the `window` tile pane. Verify:
   - TextEdit returns to its saved frame `(120, 120, 640×480)` on the main display.
   - The `CGVirtualDisplay` disappears from System Settings → Displays.
   - `window-pane-restore.json` is deleted.
7. **Crash-restore test:** Reopen TextEdit in a pane, then `kill -9` `theuth-desktop`. Verify `t`'s watchdog detects the exit, macOS removes the virtual display, and TextEdit is restored to its saved frame on the main display.
8. **Headless daemon fallback:** Quit `theuth-desktop`, start `t --serve`, connect from the Web SPA (or iOS app over Link relay), open TextEdit in a pane, type, resize, and close. Verify Mode 4 binary streaming, WebCodecs decode, `driver_host: "engine"`, and clean restore.
9. **Security checks:** Attempt `show_window` targeting `theuth` itself → refused. Trigger a `human_only` approval and attempt `window_input` → refused. Set `computer.remote_windows: view_only` and verify remote Web SPA streams video but rejects clicks/keys.

---

## 7. Risks & Mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| **Private macOS APIs (`CGVirtualDisplay`, `SkyLight`) breaking on a future macOS release** | High | Load every class via `AnyClass::get` + `respondsToSelector:` and every symbol via `dlopen`/`dlsym` (zero link-time private deps). Automatically degrade to in-place `SCContentFilter(desktopIndependentWindow:)` + `FocusGuard` if `CGVirtualDisplay` is absent, and to HID `CGEventPost` if `SLEventPostToPid` is absent. |
| **Window stranded on virtual display after crash** | High | Persist pre-stream frames in `<data_dir>/window-pane-restore.json` before moving; macOS destroys the virtual display on host death; both `t`'s live watchdog and next startup restore every surviving window's original frame via AX. |
| **Tauri `WKWebView` `isSecureContext` / WebCodecs quirks on macOS or iOS** | Medium | Enforce IP-only (0 B-frames), `EnableLTR=false`, `hvc1.*` (never `hev1`), `optimizeForLatency: true`, and immediate `frame.close()`. Probe `isSecureContext && VideoDecoder.isConfigSupported` upfront and transparently degrade to binary JPEG frames if unsupported or if decode errors recur. |
| **macOS 15 monthly Screen Recording TCC re-prompt & dev ad-hoc signature desync** | Medium | Host the driver in the signed `theuth-desktop` `.app` bundle when running (`io.theuth.mac`). Surface clear actionable System Settings guidance when `CGPreflightScreenCaptureAccess` or `AXIsProcessTrusted` returns false; keep view-only streaming working when only Accessibility is missing. |
| **TCP WebSocket HoL blocking on lossy cellular WAN (Web SPA / Mode 4)** | Medium | Keep `MAX_QUEUED_FRAMES = 3` at the sender before Noise encryption, drop delta frames + step down VT bitrate + force IDR on recovery, and default remote clients to `1×` scale / 30 fps / `1440` max edge (with HEVC opt-in saving ~30–40% bitrate). Mac↔Mac mesh uses iroh QUIC 1-uni-stream-per-GOP with `reset()` to eliminate inter-GOP HoL natively. |
| **Multi-viewer resize ping-pong** | Low–Medium | Gate `ResizeObserver` on `isVisibleHost(el)`, default "Sync size" off on phone viewports, and only emit `window_resize` when the pane is visible and size changes by ≥4 px after a 150 ms settle. |
| **Wire ABI / exposure test regressions** | Low | Isolate all generated fixtures/bindings in Lane 5; `WindowViewOpened` uses strictly non-sensitive field names and never leaks loopback grants or credentials. |
