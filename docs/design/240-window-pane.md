# 240 — Live native window panes (`show_window`)

Status: built (2026-12-04), branch feat/window-pane.

## 1. What and why

`show_window` lets an agent (or user) pull any live native desktop window on a **macOS, Windows 10/11, or Linux** host (X11 desktops, Wayland compositors, headless Linux servers, and Debian+XFCE `Xtigervnc` sandbox VMs) into a workspace pane (`tile:window`), view it at low latency (10–35 ms), drive it directly with mouse, scroll, and keyboard, and have the pane's geometry drive the real native window's size — locally on the same machine, remotely from the Web SPA or iOS app over the Link relay, or from another paired engine across the mesh.

Earlier exploration considered JPEG-over-JSON-RPC and global `enigo` injection, which suffers from high bandwidth (75–190 Mbps scrolling), same-machine window occlusion/focus fighting, and cursor hijacking. This design replaces both with a single cross-platform `crates/winstream` host trait and binary wire protocol:

1. **Zero-copy hardware video pipeline with unified framing:**
   - **macOS:** `screencapturekit 12.0.1` (`SCStream`) → `objc2-video-toolbox 0.3.2` (`VTCompressionSession`, H.264 default + HEVC `hvc1` opt-in, IP-only, 0 B-frames, `EnableLTR=false`, `RealTime`, `LowLatencyRateControl`).
   - **Windows 10/11:** direct `windows 0.62` **Windows.Graphics.Capture (WGC)** on a shared `ID3D11Device` (`BGRA_SUPPORT | VIDEO_SUPPORT`, multithread-protected) → GPU `ID3D11VideoContext::VideoProcessorBlt` (BGRA→NV12) → **Media Foundation Async Hardware MFT** via `IMFDXGIDeviceManager` (routing transparently to NVENC, AMD AMF, Intel QSV, and Qualcomm ARM64), with optional `openh264` CPU H.264 fallback for GPU-less VMs.
   - **Linux:** `x11rb` (`XComposite` `NameWindowPixmap` + `XDamage` + `MIT-SHM`) on X11/sandbox VMs, or `ashpd` `ScreenCast` portal → `pipewire` (DMA-BUF/MemFd) + `ext-image-copy-capture-v1` (wlroots) on Wayland → **GStreamer** (VA-API/NVENC behind Cargo feature `linux-gst`, enabled in `theuth-desktop`, optional in `t`) → unconditional **`openh264`** CPU H.264 fallback (zero system media deps for `t --headless` and sandbox VMs).
   - One shared pure-Rust **Annex-B → AVCC/HVCC + `avcC`/`hvcC` framer** (`crates/winstream/src/avcc.rs`) normalizes Windows MF, Linux GStreamer raw paths, and `openh264` into the exact same 32-byte binary frame stream over existing transports (loopback WS, iroh QUIC `ALPN_WINDOW`, Link Noise Mode 4) → WebCodecs `VideoDecoder` → `<canvas>`, with binary **JPEG** fallback last when WebCodecs is unavailable.
2. **Virtual display & occlusion strategy per OS:**
   - **macOS:** On-demand private `CGVirtualDisplay` (runtime-resolved, diagonal corner origin, keeping the user's main display) so streamed windows are unoccluded and unconstrained by monitor bounds, restored automatically on close or crash.
   - **Windows:** In-place WGC capture by default (WGC natively captures windows cleanly even when occluded behind `theuth`, zero driver install required), plus opt-in parking on an **already-installed** `VirtualDrivers/Virtual-Display-Driver` (IddCx 1.11, MIT) over `\\.\pipe\MTTVirtualDisplayPipe` (`computer.windows_vdd: auto | off`; `theuth` never installs a driver).
   - **Linux:** In-place `XComposite` on X11 (unoccluded while mapped; `Xtigervnc :1` sandbox VMs are already virtual); on Wayland, portal `VIRTUAL` / Mutter `RecordVirtual` / wlroots headless outputs where the window can be moved programmatically (KDE KWin `/Scripting`, Sway, Hyprland), else in-place portal `WINDOW` capture (compositor streams surface unoccluded).
3. **Honest capability-driven input & resize:**
   - A single `WindowCapabilities` object (`background_input`, `resize`, `virtual_display`, `take_control`, `encoder`, `platform`) is sent in `WindowOpenReply` and every `Geometry (0x05)` update.
   - macOS defaults to PID-routed SkyLight input (`SLEventPostToPid`, zero cursor hijack) with an opt-in **"Take control"** HID toggle (`CGEventPost(kCGHIDEventTap)`). Windows uses best-effort `PostMessageW` for classic Win32 windows and auto-promotes Chromium/Electron/UWP/games to HID (`SendInput`, `background_input: false`). Linux X11 (`XTest`) and Wayland (`RemoteDesktop` `ConnectToEIS` → `reis` `libei`, or wlroots virtual pointer/keyboard) have `background_input: false` and default cleanly to take-control (HID), which the UI surfaces explicitly.
4. **OS-appropriate host process placement:**
   - **macOS:** Signed `theuth-desktop` `.app` preferred over private UDS (`getpeereid`), with seamless `t` daemon `LocalHost` fallback on headless/remote Macs.
   - **Windows:** In-process `LocalHost` inside `t.exe` is **primary** (runs in interactive Session 1+ via Task Scheduler `onlogon` task; refuses Session 0; named pipe reserved only if a helper is added later).
   - **Linux:** `theuth-desktop` preferred on Wayland desktops over UDS (`SO_PEERCRED`) so `xdg-desktop-portal` binds `restore_token`s to its `.desktop` app-id; in-process `LocalHost` inside `t` for X11 desktops, headless servers, and Debian+XFCE `Xtigervnc` sandbox VMs.
5. **Owner-authenticated remote control** (`computer.remote_windows: allow | view_only | off`, default `allow`), with `theuth`'s own windows always refused and design 210 §7.2 (`guard_self` / `refuse_while_human_only`) enforced unconditionally.

Phase 1 ships strictly over existing transports; WebRTC (`str0m`) is explicitly out of scope.

---

## 2. Architecture & Crate / Module Placement

### 2.0 Platform matrix

| Dimension | macOS | Windows | Linux X11 | Linux Wayland |
|---|---|---|---|---|
| **Capture** | `screencapturekit` `SCStream` (display+app on vdisplay, or `desktopIndependentWindow`) | WGC (`CreateForWindow` + `CreateFreeThreaded`) on shared `ID3D11Device` (`BGRA_SUPPORT \| VIDEO_SUPPORT`, multithread); captures occluded in place | `x11rb` `XComposite` (`NameWindowPixmap`) + `XDamage` + `MIT-SHM`; captures mapped occluded windows | `ashpd` `ScreenCast` portal → `pipewire` (DMA-BUF / MemFd); `ext-image-copy-capture-v1` on wlroots |
| **Encode** | VideoToolbox (`VTCompressionSession`, `avc1` default, `hvc1` opt-in) → JPEG | Media Foundation async HW MFT (`IMFDXGIDeviceManager`, GPU `VideoProcessorBlt` BGRA→NV12, NVENC/AMF/QSV/Qualcomm) + `avcc.rs` → optional `openh264` → JPEG | GStreamer VA-API/NVENC (`linux-gst` feature) → unconditional `openh264` + `avcc.rs` → JPEG | GStreamer VA-API/NVENC (`linux-gst`, PipeWire DMA-BUF) → unconditional `openh264` + `avcc.rs` → JPEG |
| **Background input** | Default: `SLEventPostToPid` (no cursor hijack / focus steal) | Best-effort `PostMessageW` (classic Win32); auto-promotes Chromium/Electron/UWP/games to HID (`background_input: false`) | Unsupported (`XSendEvent` ignored by modern toolkits; `background_input: false`, defaults to HID) | Unsupported by protocol (`background_input: false`, defaults to HID / seat cursor) |
| **Take control** | Opt-in toggle: `CGEventPost(kCGHIDEventTap)` at vdisplay coords | Default for Chromium/UWP/games, toggle for Win32: `SendInput` (`MOUSEEVENTF_VIRTUALDESK` + scan codes) | Default (forced): `x11rb` `XTest` + `xkbcommon` | Default (forced): `RemoteDesktop` `ConnectToEIS` → `reis` (`libei`); `zwlr_virtual_pointer_v1` + `zwp_virtual_keyboard_v1` on wlroots |
| **Resize** | AX `Size→Pos→Size` + `AXEnhancedUserInterface` guard + readback | `SetWindowPos` + `DWMWA_EXTENDED_FRAME_BOUNDS` border compensation + Per-Monitor V2 DPI | EWMH `_NET_MOVERESIZE_WINDOW` + `ConfigureWindow` (+ RandR expand in Xvnc VMs) | Sway (`swayipc-async`), Hyprland IPC, KDE (KWin `/Scripting` via `zbus`); unsupported on stock GNOME (`resize: false`) |
| **Virtual display** | On-demand private `CGVirtualDisplay` (diagonal origin, `keep_main`); in-place fallback | Default in-place WGC; opt-in already-installed `VirtualDrivers/Virtual-Display-Driver` via `\\.\pipe\MTTVirtualDisplayPipe` (`windows_vdd: auto\|off`, never self-installed) | In-place `XComposite` (no parking); `Xtigervnc :1` sandbox VMs are already virtual | Portal `VIRTUAL` / Mutter `RecordVirtual` / wlr `create_output` where window can be moved (KDE/Sway/Hyprland); else in-place `WINDOW` |
| **Consent** | Screen Recording + Accessibility TCC (`io.theuth.mac`) | None for Medium-IL; UIPI blocks High-IL (Admin) windows; best-effort borderless WGC; UAC/lock emits recoverable error | None inside user `DISPLAY`/`XAUTHORITY` session | `xdg-desktop-portal` picker (`wl-pick`) once + single-use rotated `restore_token` (`persist_mode = 2`) in `window-portal-tokens.json` |
| **Host process** | `theuth-desktop` `.app` preferred (UDS `getpeereid`); `t` `LocalHost` fallback | In-process `LocalHost` in `t.exe` primary (Task Scheduler logon task, Session 1+; refuses Session 0; named pipe only if helper added later) | In-process `LocalHost` in `t` primary (X11 desktops, headless servers, `Xtigervnc` sandbox VMs) | `theuth-desktop` preferred on Wayland desktop (UDS `SO_PEERCRED`, `.desktop` app-id + `restore_token` binding); `t` fallback for headless |

### 2.1 Why a dedicated crate `crates/winstream`

`crates/desktop` (the Tauri shell) intentionally does **not** depend on `crates/computer` (which pulls in `agent`, `browser`, `kameo`, `jsonrpsee`, `agent-desktop-*`, `enigo`, `arboard`). Placing the platform driver inside `crates/computer` would drag the entire engine graph into `theuth-desktop` or force code duplication.

Instead, we add a focused, engine-agnostic workspace crate **`crates/winstream`** (auto-included by `Cargo.toml`'s `members = ["crates/*"]`):

```text
                       ┌────────────────────────────────────────┐
                       │            crates/winstream            │  (zero engine deps; per-OS cfg:
                       │  lib · host · frame · avcc · restore   │   macos: objc2-*, screencapturekit;
                       │  macos/ · windows/ · linux/{x11,wl}/   │   windows: windows 0.62, [openh264];
                       │  uds (cfg(unix)) · fallback (stub)     │   linux: x11rb, ashpd, pipewire,
                       └────────────┬──────────────┬────────────┘   reis, [gstreamer], openh264)
                                    │              │
                  (macOS + Wayland  │              │ (all targets; primary in-process on
                   desktop app UDS) │              │  Windows, Linux X11, headless & VMs)
                                    ▼              ▼
            ┌─────────────────────────┐  ┌────────────────────────────────┐
            │    crates/desktop       │  │        crates/computer         │
            │  src/window_driver.rs   │◄─┤  src/window_hub.rs (UDS client │
            │  (UDS host: macOS +     │  │   → LocalHost fallback,        │
            │   Linux Wayland)        │  │   loopback WS, mesh ALPN, ACL) │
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
- `src/lib.rs`: Public API, re-exports, `LocalHost` (platform dispatcher to `macos`, `windows`, `linux`, or `fallback`), `RemoteHost` (`#[cfg(unix)]` UDS proxy client), and `WindowBridge` trait (registered in `runtime::Runtime::extension` by `computer` so `crates/link` opens window streams without depending on `computer`).
- `src/host.rs`: Cross-platform `Host` async trait, `WindowCapabilities`, `EncoderBackend`, `HostPlatform`, `WindowId` grammar parser/formatter (`w-<CGWindowID>`, `hwnd-<hex>`, `x11-<xid>`, `wl-<id>`, `wl-pick`), `ControlMode` (`Pid`, `Hid`), `StreamConfig`, `WindowInfo`, `WindowResizeResult`, `WindowInputEvent`, `KeyModifiers`, and shared refused-chord policy.
- `src/frame.rs`: 32-byte binary frame header codec (`FrameHeader`, `FrameType`, `FrameFlags`), `VideoConfigPayload`, `GeometryPayload`, `ClosedPayload`, `ErrorPayload`, `ClientControlMsg`, `ServerControlMsg`, `CodecKind` (`Avc1`, `Hvc1`, `Jpeg`), and 8 MiB payload limit validation.
- `src/avcc.rs`: Shared pure-Rust Annex-B (`00 00 00 01` / `00 00 01`) → 4-byte big-endian length-prefixed AVCC/HVCC access-unit converter and ISO 14496-15 `avcC` / `hvcC` extradata box builder (synthesized from SPS/PPS[/VPS] NALs). Shared by Windows Media Foundation, Linux GStreamer raw/Annex-B paths, and `openh264` on both Linux and Windows so the §3.4 wire format and `decoder.ts` stay 100% identical across all OSes.
- `src/restore.rs`: Persistent crash-recovery journal `<data_dir>/window-pane-restore.json` (atomic temp-write + rename, mode `0600` via `platform::files`), `SavedWindowFrame { native_wid: u64, pid: u32, x: f64, y: f64, width: f64, height: f64, display_id: u64, was_minimized: bool, vdd_activated: bool }`, startup sweep + parent-PID exit watchdog. On Windows, `native_wid` is `HWND as u64`: startup/crash sweep MUST verify `GetWindowThreadProcessId(hwnd) == pid` before restoring (because `HWND`s are recycled) and reset VDD display count if `vdd_activated == true`.
- `src/uds.rs`: `#[cfg(unix)]` private Unix domain socket host/client (`<data_dir>/window-driver.sock`, mode `0600`, `<data_dir>/window-driver.json` metadata `{ pid, sock, token, version }`, peer UID verification via `getpeereid`/`LOCAL_PEERPID` on macOS and `SO_PEERCRED` via `tokio::net::UnixStream::peer_cred()` on Linux, length-prefixed JSON control + raw binary frame streaming). Not compiled on Windows in Phase 1 (a `tokio::net::windows::named_pipe` transport at `\\.\pipe\theuth-window-driver-<user_sid>` is reserved only if a separate desktop or elevated `uiAccess` helper is introduced later).
- `src/macos/` (`#[cfg(target_os = "macos")]`):
  - `mod.rs`: macOS platform facade assembling the submodules below.
  - `vdisplay.rs`: Runtime-resolved `CGVirtualDisplay` (`AnyClass::get` + `respondsToSelector:` for `CGVirtualDisplayDescriptor`, `CGVirtualDisplaySettings`, `CGVirtualDisplayMode`, `CGVirtualDisplay`), diagonal origin `(main_w, main_h)` via `CGConfigureDisplayOrigin`, `keep_main` guard verifying `CGMainDisplayID()`, `-[SLWindowMirroringManager extend:]` online probe, generous default `3840×2160 @ 2x` HiDPI mode with dynamic `applySettings:` expansion, graceful `Unavailable` fallback to in-place mode.
  - `skylight.rs`: Runtime `dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight")` + `dlsym` loader (`SLSMainConnectionID`, `SLEventPostToPid`, `SLEventSetIntegerValueField`, `SLEventSetAuthenticationMessage`, `CGEventSetWindowLocation`, `SLSEventAuthenticationMessage` ObjC factory, `SLSFindWindowAndOwner`). Implements:
    - **PID-routed mode (default):** `MouseMoved` primer before `Down` and `ScrollWheel`; `CGEventSetWindowLocation` + fields `40=pid`, `51=wid`, `91=wid`, `92=wid`, `1=clickState`; **no** auth message on mouse events; AppKit activation (`CGEventType(13)`, `flags=0xC_0000`, `f52=SLSMainConnectionID()`, `f83=1`, `f40=pid`, `f51=wid`) + `(-1, -1)` decoy make-key press; keyboard events via `SLEventPostToPid` **with** `SLSEventAuthenticationMessage` attached; Unicode typing via `CGEventKeyboardSetUnicodeString` in ≤20 UTF-16 code-unit chunks; `FocusGuard` observer on `NSWorkspaceDidActivateApplicationNotification` to prevent self-activating apps from covering `theuth` on same-Mac use.
    - **HID mode ("Take control"):** `CGEventPost(kCGHIDEventTap)` + `CGAssociateMouseAndMouseCursorPosition` at virtual-display global coordinates `(vdisp_origin_x + win_x + wx, vdisp_origin_y + win_y + wy)`.
    - W3C DOM `code` → macOS `CGKeyCode` table + dangerous-chord refusal (`cmd+q`, `cmd+shift+q`, `cmd+opt+esc`, `ctrl+alt+del`).
  - `ax_resize.rs`: Direct `objc2-application-services` AX move/resize with `AXUIElementSetMessagingTimeout(1.0)`, `AXUIElementIsAttributeSettable` check, `AXEnhancedUserInterface` disable/restore RAII guard, Rectangle 3-step `Size → Position → Size` sequence, title-bar clamping, and post-move readback returning `{ requested_w, requested_h, actual_w, actual_h, clamped }`.
  - `capture.rs`: `screencapturekit 12.0.1` `SCStream` manager. Uses `SCContentFilter::create().with_display_including_applications(&vdisp, &[app])` with `source_rect` matched to the window's frame on the virtual display when the window is isolated on the virtual display (so native `NSMenu`/popovers/sheets within its bounds render seamlessly), and `SCContentFilter::create().with_desktop_independent_window(&sc_window)` when degraded to in-place mode or when two windows of the same app share the virtual display. Live `SCStream::update_configuration` on resize/scale/fps changes without stream teardown; zero-copy `CMSampleBuffer::image_buffer_ptr_borrowed()` handoff to `encoder.rs`.
  - `encoder.rs`: `objc2-video-toolbox 0.3.2` + `objc2-core-video 0.3.2` + `objc2-core-media 0.3.2` (~300 LOC wrapper). Configures `VTCompressionSession` with `EnableLowLatencyRateControl = true` (falls back to standard RC if rejected), `RealTime = true`, `AllowFrameReordering = false` (IP-only, 0 B-frames), `EnableLTR = false`, dynamic `AverageBitRate`, and per-frame `ForceKeyFrame = true` on join/resize/drop/`request_idr`. Extracts native AVCC/HVCC 4-byte-length-prefixed NALs from `CMBlockBuffer` and `avcC`/`hvcC` extradata box from `CMFormatDescription`. Includes CPU `CVPixelBuffer` BGRA→RGB→JPEG fallback (`image` crate `jpeg` feature, quality 75).
- `src/windows/` (`#[cfg(target_os = "windows")]`):
  - `mod.rs`: Windows 10/11 platform facade. Refuses Session 0 (`ProcessIdToSessionId(GetCurrentProcessId()) == 0`), runs UIPI target integrity preflight (`OpenProcessToken` + `GetTokenInformation(TokenIntegrityLevel)`), and checks `IsIconic(hwnd)` (restoring via `ShowWindow(hwnd, SW_SHOWNOACTIVATE)` and recording `was_minimized: true` in `restore.rs`).
  - `capture.rs`: Direct `windows 0.62` WGC manager (`IGraphicsCaptureItemInterop::CreateForWindow`, `Direct3D11CaptureFramePool::CreateFreeThreaded`) on a shared `ID3D11Device` created with `D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT` and `ID3D10Multithread::SetMultithreadProtected(true)`. Runtime-probes `ApiInformation::IsPropertyPresent` for `IsCursorCaptureEnabled`, `IsBorderRequired` (best-effort `GraphicsCaptureAccess::RequestAccessAsync(Borderless)` + `SetIsBorderRequired(false)`), `IncludeSecondaryWindows` (Win11 24H2+), and `MinUpdateInterval`. Rebuilds pool via `Recreate` on resize; subscribes to `Closed` and `WTSRegisterSessionNotification` (`WTS_SESSION_LOCK` / `UNLOCK`) + `OpenInputDesktop` check to emit recoverable lock/UAC `Error` frames and resume with an IDR on unlock.
  - `encoder.rs`: Zero-copy D3D11 + Media Foundation async HW encoder (`windows 0.62`):
    - GPU `ID3D11VideoContext::VideoProcessorBlt` converts captured BGRA `ID3D11Texture2D` → NV12 (handling resize and even-dimension alignment), wrapped with `MFCreateDXGISurfaceBuffer`.
    - `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER)` selects vendor H.264/HEVC HW MFT (NVENC, AMD AMF, Intel QSV, Qualcomm ARM64) and binds `IMFDXGIDeviceManager` via `MFT_MESSAGE_SET_D3D_MANAGER`.
    - `ICodecAPI`: `CODECAPI_AVLowLatencyMode = VARIANT_TRUE`, `CODECAPI_AVEncMPVDefaultBPictureCount = 0`, `CODECAPI_AVEncCommonMeanBitRate` (dynamic updates on backpressure), `CODECAPI_AVEncVideoForceKeyFrame = 1`.
    - Async `IMFMediaEventGenerator` loop (`METransformNeedInput` / `METransformHaveOutput`), converting Annex-B output + `MF_MT_MPEG_SEQUENCE_HEADER` through shared `avcc.rs` into AVCC/HVCC access units and `avcC`/`hvcC` `VideoConfig` payloads.
    - Fallback ladder: Media Foundation HW MFT → optional `openh264` CPU H.264 (`sw-openh264` Cargo feature for GPU-less Windows VMs, via `avcc.rs`) → `image` JPEG.
  - `input.rs`:
    - Background mode (`ControlMode::Pid`): best-effort `PostMessageW` (`WM_MOUSEMOVE`, `WM_L/R/MBUTTONDOWN/UP`, `WM_MOUSEWHEEL/HWHEEL`, `WM_KEYDOWN/UP`, `WM_CHAR`) via `ScreenToClient` / `ChildWindowFromPointEx` for classic Win32 windows. A window-class classifier marks Chromium/Electron (`Chrome_WidgetWin_*`), UWP/WinUI (`ApplicationFrameWindow`), Firefox (`MozillaWindowClass`), and Raw Input/DirectInput games with `capabilities.background_input = false` and defaults them immediately to `ControlMode::Hid`.
    - HID mode (`ControlMode::Hid`): direct Win32 `SendInput` (`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` normalized over `SM_XVIRTUALSCREEN..SM_CXVIRTUALSCREEN` & `SM_YVIRTUALSCREEN..SM_CYVIRTUALSCREEN` to `0..65535`; `MOUSEEVENTF_WHEEL`/`HWHEEL`; `KEYEVENTF_SCANCODE` + `KEYEVENTF_EXTENDEDKEY` + `KEYEVENTF_UNICODE`; W3C `dom_code` → Set-1 scan code table; refuses `ctrl+alt+del` and `win+l`).
    - `FocusGuard`: `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` observer when streaming in-place.
  - `resize.rs`: Per-Monitor V2 DPI-aware move/resize (`SetWindowPos` with `SWP_NOZORDER | SWP_NOACTIVATE`), compensating invisible DWM shadow/resize borders via live `GetWindowRect - DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)`, `ShowWindow(SW_SHOWNOACTIVATE)` for minimized/maximized states, `GetDpiForWindow(hwnd) / 96.0` scale reporting, and post-move readback clamping.
  - `vdisplay.rs`: Optional integration with an **already-installed** `VirtualDrivers/Virtual-Display-Driver` (IddCx 1.11, MIT). Controlled by `computer.windows_vdd: auto | off` (`theuth` **never** bundles or installs a driver). Probes `\\.\pipe\MTTVirtualDisplayPipe`; if absent or `off`, returns `Unavailable` and streams in-place (`degraded_inplace = true`, `capabilities.virtual_display = false`, still unoccluded via WGC). If present and `auto`, sends `SETDISPLAYCOUNT 1` + `RELOAD_DRIVER`, positions the virtual display diagonally at `(main_w, main_h)` via `SetDisplayConfig` (keeping the primary monitor), records `vdd_activated = true` in `restore.rs`, and resets `SETDISPLAYCOUNT 0` on last-pane close or crash sweep.
- `src/linux/` (`#[cfg(target_os = "linux")]`):
  - `mod.rs`: Runtime session detection (`WAYLAND_DISPLAY` / `XDG_SESSION_TYPE` / `DISPLAY`) selecting `x11::X11Host` or `wayland::WaylandHost`.
  - `encoder.rs`: Tiered encoder shared by X11 and Wayland:
    1. **GStreamer HW** (gated behind Cargo feature **`linux-gst`** — enabled by default in `crates/desktop`, optional in headless `t`): `gstreamer` / `gstreamer-video` / `gstreamer-app` / `gstreamer-allocators 0.25` driving VA-API (`vah264lpenc`/`vah264enc`/`vah265enc`) or NVENC (`nvh264enc`/`nvh265enc`) with zero-copy `pipewiresrc` DMA-BUF on Wayland or `appsrc` on X11, `h264parse`/`h265parse` (`stream-format=avc`/`hvc1`, or `avcc.rs` if raw Annex-B), dynamic bitrate + `GstForceKeyUnit` IDR.
    2. **CPU H.264 via `openh264 0.9`** (compiled **unconditionally** on Linux, zero external system media libs, `UsageType::ScreenContentRealTime`, `force_intra_frame()`, framed via shared `avcc.rs`) — primary encoder in minimal `t --headless` servers and Debian+XFCE `Xtigervnc` sandbox VMs.
    3. **JPEG** (`image` crate `jpeg` feature) when the client lacks WebCodecs.
  - `x11/mod.rs`: `X11Host` (X11 desktops, `Xvfb`, and `Xtigervnc :1` sandbox VMs). Reports `platform: "linux-x11"`, `background_input: false`, `virtual_display: false` (in-place `XComposite` is already unoccluded while mapped; `:1` in sandbox VMs is already virtual).
  - `x11/capture.rs`: `x11rb 0.14` `XComposite` (`RedirectAutomatic` + `NameWindowPixmap`) + `XDamage` + `MIT-SHM` (`GetImage` fallback). Un-minimizes target windows via `_NET_WM_STATE` before capture (preventing `BadMatch` on unmapped windows).
  - `x11/ewmh.rs`: EWMH `_NET_CLIENT_LIST`, `_NET_WM_PID`, `_NET_WM_NAME`, `WM_CLASS`, `_NET_MOVERESIZE_WINDOW` + `ConfigureWindow` + geometry readback, `_NET_ACTIVE_WINDOW`, `_NET_WM_STATE`, and RandR mode expansion on `Xtigervnc` sandbox VMs when a pane exceeds the default `1440×900` mode.
  - `x11/input.rs`: `x11rb` `XTest` (`xtest::fake_input`) + `xkbcommon 0.9` W3C `dom_code` → X11 keycode/keysym translation + refused-chord filter (`ctrl+alt+del`, etc.).
  - `wayland/mod.rs`: `WaylandHost` + compositor detection (GNOME/Mutter, KDE/KWin, Sway, Hyprland, generic wlroots). Reports `platform: "linux-wayland"`, `background_input: false`, `resize: true` on Sway/Hyprland/KDE and `false` on stock GNOME.
  - `wayland/portal.rs`: `ashpd` (`0.13` matching workspace `zbus 5.19`, or `0.14` with `zbus 6`) combined `ScreenCast` + `RemoteDesktop` session (`persist_mode = 2` on `RemoteDesktop.SelectDevices`, single-use rotated `restore_token` atomically persisted to `<data_dir>/window-portal-tokens.json`, mode `0600`, overridable via `computer.linux_portal_tokens`). Handles `"wl-pick"` interactive window selection and optional `source_type = VIRTUAL (4)` (or direct `org.gnome.Mutter.ScreenCast.RecordVirtual` over `zbus` for unattended headless GNOME) when the compositor supports moving windows onto the virtual output.
  - `wayland/pipewire.rs`: `pipewire 0.10` + `libspa` dedicated `MainLoop` thread consuming `SPA_DATA_DmaBuf` / `SPA_DATA_MemFd` buffers from portal/Mutter/KWin node IDs.
  - `wayland/eis.rs`: Pure-Rust `reis 0.7` (`libei`) client speaking over `RemoteDesktop.ConnectToEIS()` FD with region `mapping-id` routing + `xkbcommon` keymap translation.
  - `wayland/wlr.rs`: Direct wlroots path (`wayland-protocols 0.32` `ext-image-copy-capture-v1` + `ext-foreign-toplevel-list-v1`, `wayland-protocols-wlr` `zwlr_output_manager_v1` + `zwlr_virtual_pointer_v1`, `wayland-protocols-misc` `zwp_virtual_keyboard_v1`) for Sway/Hyprland/headless wlroots without portal dialogs.
  - `wayland/wm.rs`: Compositor window-management adapters: Sway (`swayipc-async 3`), Hyprland (IPC socket), and KDE/KWin (`zbus` `org.kde.KWin /Scripting` ephemeral JS for resize + virtual-output move).
- `src/fallback.rs`: **Unsupported-platform stub only** (`#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]`, e.g. iOS/Android/BSD targets compiling `winstream` solely for wire/protocol types). Returns explicit `UnsupportedPlatform` errors; does not run an `xcap` JPEG polling loop.

### 2.2 Process Ownership & Desktop ↔ Engine Routing

Today (`crates/desktop/src/lib.rs`, `launch.rs`), `theuth-desktop` spawns `t --headless --data-dir <dir>` on a PTY (or attaches to a running `t` via `<data_dir>/engine.json` + `<data_dir>/token`); only the webview speaks JSON-RPC. Because each OS has different display-server security and session-lifecycle rules, host placement is tailored per OS while exposing the exact same `Arc<dyn winstream::Host>` contract inside `WindowHub`:

- **macOS (`theuth-desktop` UDS preferred → `t` `LocalHost` fallback):**
  - `theuth-desktop` starts `window_driver::start(&data_dir)` during `desktop::configure` (in `crates/desktop/src/lib.rs`), binding `<data_dir>/window-driver.sock` (`0600`), generating a 32-byte random hex token, and atomically writing `<data_dir>/window-driver.json` (`0600`, `{ "pid": u32, "sock": "...", "token": "...", "version": "..." }`). Peer UID is verified via `getpeereid`/`LOCAL_PEERPID`.
  - Running inside the signed `Theuth.app` bundle gives us: (1) AppKit main-thread `CFRunLoop` for `CGVirtualDisplay` (`app.run_on_main_thread`); (2) stable `io.theuth.mac` TCC identity for `Accessibility`, `Screen Recording`, and `SLPSPostEventRecordTo`; (3) liveness even when all webview windows are hidden in the menubar; (4) compatibility whether `theuth-desktop` spawned `t` or attached to `t --serve`.
  - When `theuth-desktop` is absent/closed (headless Mac Mini, SSH `t --serve`), `WindowHub` instantiates `winstream::LocalHost` in-process inside `t` (spawning a dedicated Cocoa `CFRunLoop` thread for `CGVirtualDisplay`).
- **Windows (`t.exe` in-process `LocalHost` primary; Session 0 refused):**
  - Unlike macOS, Windows WGC (`CreateFreeThreaded`) and Media Foundation run on background MTA threads with no GUI main-thread requirement, and `crates/platform/src/service.rs` installs `t.exe` as a per-user **Task Scheduler `onlogon` task** in interactive **Session 1+** (Medium IL).
  - Therefore, **`WindowHub` uses in-process `winstream::LocalHost` inside `t.exe` as primary** (`driver_host: "engine"`), eliminating an IPC hop and keeping remote panes alive when `theuth-desktop.exe` is closed. `theuth-desktop.exe` does **not** start `window_driver` on Windows in Phase 1.
  - A Windows Named Pipe transport (`tokio::net::windows::named_pipe`, `\\.\pipe\theuth-window-driver-<user_sid>`, owner-only DACL + 32-byte token) is reserved **only** if a separate desktop or elevated `uiAccess="true"` helper process is added in a future phase.
  - **Refuse Session 0:** If `t.exe` is ever manually run as a Session 0 Windows Service, `LocalHost` detects `ProcessIdToSessionId(GetCurrentProcessId()) == 0` at init and refuses with an actionable error recommending the interactive logon task (Session 0 has no DWM compositor, WGC, user HWNDs, or `SendInput`).
- **Linux (`theuth-desktop` UDS preferred on Wayland desktop → `t` `LocalHost` for X11 / headless / sandbox VMs):**
  - On a **Wayland desktop** (`WAYLAND_DISPLAY` set and `theuth-desktop` running), `theuth-desktop` hosts `window_driver` over `<data_dir>/window-driver.sock` (`#[cfg(unix)]`, verifying peer UID via **`SO_PEERCRED`** / `UnixStream::peer_cred()` + 32-byte token). Hosting in `theuth-desktop` ensures `xdg-desktop-portal` binds `restore_token`s to `theuth-desktop`'s `.desktop` app-id and anchors the modal picker to its `WindowIdentifier` (and pulls in system GStreamer via `linux-gst` without bloating `t`).
  - On **X11 desktops, headless Linux servers, SSH `t --serve`, and Debian+XFCE `Xtigervnc` sandbox VMs** (or headless Wayland without `theuth-desktop`), `WindowHub` runs `winstream::LocalHost` in-process inside `t` (`driver_host: "engine"`), inheriting `DISPLAY`, `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR`, and `DBUS_SESSION_BUS_ADDRESS`. (Linux has no AppKit main-thread `CFRunLoop` requirement: `pipewire` runs on its own `MainLoop` thread and `x11rb` is thread-safe. For `systemd --user` units, import graphical env vars via `systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS`.)
- **Routing inside `crates/computer/src/window_hub.rs` (`WindowHub`):**
  1. On Unix (`#[cfg(unix)]`), when `theuth-desktop` is preferred (macOS always; Linux when `WAYLAND_DISPLAY` is set), `WindowHub` reads `<data_dir>/window-driver.json`, verifies `kill(pid, 0) == 0`, connects to `window-driver.sock`, and completes the token + peer-UID handshake → `winstream::RemoteHost` (`driver_host: "desktop"`).
  2. Otherwise (Windows primary, Linux X11/headless/sandbox VMs, or macOS/Wayland when `theuth-desktop` is absent) → `WindowHub` instantiates `winstream::LocalHost` in-process (`driver_host: "engine"`).
  3. **Never split-brain:** `WindowHub` holds one active `Arc<dyn winstream::Host>` generation at a time. Switching hosts only occurs when active window count drops to 0 (or after a driver crash triggers teardown and client reconnect).

### 2.3 Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> CreatingVDisplay: first window_open(wid)
    CreatingVDisplay --> MovingWindow: virtual display online\n(macOS CGVirtualDisplay / Win VDD / Wayland virtual output)
    CreatingVDisplay --> StreamingInPlace: in-place default or unavailable\n(Win WGC / X11 XComposite / GNOME Wayland / macOS fallback)
    MovingWindow --> Streaming: save frame to journal\nmove window to virtual display\nstart capture + HW/SW encoder
    StreamingInPlace --> Streaming: start per-window capture\n+ arm FocusGuard (where supported)
    Streaming --> Resizing: window_resize(w, h)
    Resizing --> Streaming: OS resize + readback\nupdate capture/encoder\nforce IDR + emit Geometry
    Streaming --> SwitchingMode: window_control_mode(pid|hid)
    SwitchingMode --> Streaming: update dispatcher (clamped to hid if !background_input)\nemit Geometry
    Streaming --> ClosingWindow: last subscriber disconnects\nOR window_close OR target window died
    ClosingWindow --> Streaming: other panes still active\n(restore this window frame)
    ClosingWindow --> DestroyingVDisplay: last active window closed
    DestroyingVDisplay --> Idle: restore saved frame & minimized state\nteardown virtual display (or VDD SETDISPLAYCOUNT 0)\nclear restore journal
    Streaming --> CrashRecovery: host process SIGKILL / exit
    CrashRecovery --> Idle: watchdog or next boot reads\nwindow-pane-restore.json\nrestores frames (+ VDD reset on Win)
```

#### Crash / Exit Restore Watchdog (Defense in Depth)
1. **Before moving or un-minimizing any window**, `winstream` atomically persists `SavedWindowFrame` into `<data_dir>/window-pane-restore.json` (with `host_pid`, `native_wid`, `pid`, `was_minimized`, and `vdd_activated`).
2. **Graceful exit:**
   - `theuth-desktop` (macOS / Linux): `RunEvent::Exit` and `quit::on_exit` synchronously call `window_driver::shutdown()` (stops streams, restores all windows to saved frames, destroys `CGVirtualDisplay` / wlroots headless output, removes `window-driver.sock`, `window-driver.json`, and clears `window-pane-restore.json`).
   - `t` daemon (all OSes): `rt.shutdown` cancellation runs `WindowHub::shutdown()` doing the same when hosting in-process (including `SETDISPLAYCOUNT 0` over `\\.\pipe\MTTVirtualDisplayPipe` on Windows when `vdd_activated == true`).
3. **Unclean crash (`SIGKILL`, panic, power-off):**
   - On macOS, `CGVirtualDisplay` is process-scoped in WindowServer and disappears immediately; on Windows, `VirtualDrivers/Virtual-Display-Driver` monitors **persist** after a crash until reset over its named pipe.
   - **Live watchdog in `t` (Unix UDS hosts):** When `t` delegates to `theuth-desktop`'s UDS host, `WindowHub` monitors the UDS connection + desktop `pid` (`kqueue` `EVFILT_PROC`/`NOTE_EXIT` on macOS, `pidfd`/EOF on Linux). On unexpected desktop exit, `t` immediately reads `window-pane-restore.json`, restores surviving windows, clears the journal, and emits `Closed { reason: "driver_exited" }` to viewers.
   - **Startup sweep (all OSes):** Both `theuth-desktop` and `ComputerPlugin::start` check `window-pane-restore.json` on boot; if `host_pid` is no longer alive, they restore surviving windows matching `(native_wid, pid)` (verifying `GetWindowThreadProcessId(hwnd) == pid` on Windows against `HWND` recycling), reset VDD `SETDISPLAYCOUNT 0` if `vdd_activated == true`, and remove the stale journal.

---

## 3. Exact Wire Contracts (Frozen for All Builder Lanes)

### 3.1 Agent Tool (`show_window`) & `WireEvent`

- **Crate:** `crates/computer/src/show_window.rs`, registered in `computer::tools::all` (`crates/computer/src/tools.rs`) and `"output"` category in `crates/tools/src/builtins.rs` (high-level `"interface"`).
- **Tool name:** `"show_window"`, `const DIRECT: bool = true`, `const RISK: Risk = Risk::Mutating`.
- **Window ID grammar (canonical across RPC, events, and tiles):**
  - **macOS:** `"w-<CGWindowID>"` (decimal `u32`, e.g. `"w-42"`)
  - **Windows:** `"hwnd-<hex>"` (lowercase hex `HWND`, e.g. `"hwnd-1a04f2"`)
  - **Linux X11:** `"x11-<xid>"` (X11 window ID, e.g. `"x11-2400007"`)
  - **Linux Wayland:** `"wl-<id>"` (compositor/portal window id, e.g. `"wl-12"`) plus `"wl-pick"` sentinel to invoke the interactive `xdg-desktop-portal` window picker when the compositor cannot pre-enumerate windows (e.g. stock GNOME).
  - Any `window_id` in `ShowWindowArgs` may carry an optional `"<engine>:"` prefix (e.g. `"p50:hwnd-1a04f2"`, `"lab:x11-2400007"`).
- **Args (`ShowWindowArgs`):**
  ```rust
  #[derive(Clone, Debug, Deserialize, schemars::JsonSchema)]
  pub struct ShowWindowArgs {
      /// Window identifier (`"w-<CGWindowID>"`, `"hwnd-<hex>"`, `"x11-<xid>"`, `"wl-<id>"`, or `"wl-pick"`,
      /// optionally prefixed with `"<engine>:"`) from `computer_windows` / `window_list`.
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
| `window_list` | `app: Option<String>, engine: Option<String>` | `Vec<WindowSummary>` | Lists non-self visible/restorable windows. May return `[]` on stock GNOME Wayland (UI offers **"Pick a window…"** via `"wl-pick"`). |
| `window_open` | `req: WindowOpenReq` | `WindowOpenReply` | Allocates a stream grant, prepares capture/vdisplay, returns loopback `ws_url` (local WS clients) + initial geometry + negotiated codec + unified `capabilities`. |
| `window_close` | `stream_id: String, engine: Option<String>` | `()` | Explicit teardown (closing the binary channel also tears down automatically). |
| `window_input` | `window_id: String, event: WindowInputEvent, engine: Option<String>` | `WindowInputReply` | Unary fallback / test / script input path; runs same policy + `guard_self` + dispatcher as binary `ClientControl`. |
| `window_resize` | `window_id: String, width: f64, height: f64, engine: Option<String>` | `WindowResizeReply` | Best-effort resize (macOS AX `Size→Pos→Size`, Windows `SetWindowPos`+DWM, X11 EWMH, Wayland Sway/Hyprland/KWin), updates capture, forces IDR, returns clamped actual size. When `capabilities.resize === false` (e.g. GNOME Wayland), returns `{ requested_w, requested_h, actual_w, actual_h, clamped: true }` without erroring. |
| `window_focus` | `window_id: String, pop_out: Option<bool>, engine: Option<String>` | `()` | Raises/activates window; if `pop_out == Some(true)`, restores window back to main display and activates it. |
| `window_control_mode` | `window_id: String, mode: ControlMode, engine: Option<String>` | `ControlModeReply` | Switches pane between `"pid"` (background) and `"hid"` ("Take control"). When `capabilities.background_input === false`, stays clamped to `"hid"` rather than silently claiming background input works. |
| `window_request_idr` | `window_id: String, engine: Option<String>` | `()` | Forces immediate IDR keyframe on the active video encoder (VideoToolbox / Media Foundation / GStreamer / `openh264`). |

#### Exact RPC Type Shapes (Rust + TS)

```ts
export type CodecKind = 'avc1' | 'hvc1' | 'jpeg'
export type ControlMode = 'pid' | 'hid'
export type RemoteWindowPolicy = 'allow' | 'view_only' | 'off'

export type EncoderBackend =
  | 'videotoolbox'
  | 'mediafoundation'
  | 'vaapi'
  | 'nvenc'
  | 'openh264'
  | 'jpeg'

export type HostPlatform =
  | 'macos'
  | 'windows'
  | 'linux-x11'
  | 'linux-wayland'

/** Single unified capability object carried in BOTH WindowOpenReply and Geometry (0x05).
 *  Drives all platform-specific UI affordances without per-OS special-casing. */
export interface WindowCapabilities {
  /** True when per-window background input works without moving the host hardware cursor
   *  (macOS SLEventPostToPid; Windows PostMessageW on classic Win32).
   *  False on Linux X11/Wayland, Windows Chromium/Electron/UWP/games, or macOS fallback —
   *  when false, the pane defaults to control_mode: 'hid' (Take control) and says so. */
  background_input: boolean
  /** True when the host can programmatically resize the target window
   *  (macOS AX, Windows SetWindowPos, X11 EWMH, Wayland Sway/Hyprland/KDE; false on stock GNOME Wayland). */
  resize: boolean
  /** True when virtual display parking is available/active (macOS CGVirtualDisplay,
   *  Windows with installed VDD + windows_vdd=auto, Wayland Sway/Hyprland/KDE virtual output). */
  virtual_display: boolean
  /** True when global HID ("Take control") input is available on this session. */
  take_control: boolean
  /** Active encoder backend serving this stream. */
  encoder: EncoderBackend
  /** Target host display platform (drives OS-appropriate shortcuts/copy in UI). */
  platform: HostPlatform
}

export interface WindowBounds { x: number; y: number; width: number; height: number }

export interface WindowSummary {
  window_id: string        // "w-42" | "hwnd-1a04f2" | "x11-2400007" | "wl-12"
  title: string
  app: string
  pid: number
  bounds: WindowBounds | null
  focused: boolean
  minimized: boolean
}

export interface WindowOpenReq {
  window_id: string        // platform ID or "wl-pick" on Wayland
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
  control_mode: ControlMode       // defaults to 'hid' whenever !capabilities.background_input
  degraded_inplace: boolean
  capabilities: WindowCapabilities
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
  capabilities: WindowCapabilities
}
```

### 3.3 Config Schema (`computer:` section in `crates/computer/src/lib.rs`)

```yaml
computer:
  enabled: true
  remote_windows: allow       # allow | view_only | off (default: allow)
  window_hevc: true           # permit HEVC negotiation when client & host HW support hvc1 (default: true; H.264 remains default unless requested)
  windows_vdd: auto           # auto (use an already-installed VirtualDrivers/Virtual-Display-Driver over \\.\pipe\MTTVirtualDisplayPipe if present) | off (always in-place WGC); never installs a driver
  linux_portal_tokens: null   # optional file path override for Linux Wayland portal restore_token store (default: <data_dir>/window-portal-tokens.json, mode 0600)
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
  - `0x02` `VideoKey`: IDR keyframe access unit (AVCC/HVCC 4-byte length-prefixed NALs — native from VideoToolbox or GStreamer `stream-format=avc/hvc1`, or converted from Annex-B via shared `avcc.rs` for Windows Media Foundation and `openh264`).
  - `0x03` `VideoDelta`: P-frame access unit (0 B-frames, IP-only).
  - `0x04` `JpegFrame`: raw JPEG bytes (fallback when WebCodecs is unavailable or all video encoders fail).
  - `0x05` `Geometry`: UTF-8 JSON `{ "logical_w": f64, "logical_h": f64, "window_x": f64, "window_y": f64, "scale": f32, "clamped": bool, "title": string, "focused": bool, "control_mode": "pid"|"hid", "degraded_inplace": bool, "capabilities": WindowCapabilities }`.
  - `0x06` `Closed`: UTF-8 JSON `{ "reason": string }` (`"window_closed" | "app_quit" | "driver_exited" | "revoked"`).
  - `0x07` `Error`: UTF-8 JSON `{ "message": string, "recoverable": bool }` (e.g. Windows UAC Secure Desktop / `WTS_SESSION_LOCK`, Wayland portal re-consent needed, UIPI blocked).
  - `0x10` `ClientControl` (client → server on WS & Mode 4): UTF-8 JSON `ClientControlMsg` (see §3.5).
- **`flags` (`u16 BE`):**
  - `0x0001`: `CODEC_HEVC` (`0` = `avc1`, `1` = `hvc1`; ignored on `JpegFrame`)
  - `0x0002`: `HIDPI_2X` (backing scale > 1.0)
  - `0x0004`: `DEGRADED_INPLACE` (streaming in-place without a virtual display)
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
   - Probes `VideoDecoder.isConfigSupported({ codec: 'avc1.640028', hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })` (falling back to Main profile `'avc1.4D4028'` and Baseline `'avc1.42E028'` for `openh264`).
   - Probes `VideoDecoder.isConfigSupported({ codec: 'hvc1.1.6.L123.B0', hardwareAcceleration: 'prefer-hardware', optimizeForLatency: true })` (strictly `hvc1.*`, never `hev1.*`).
2. Client builds `codecs`: e.g. `['avc1', 'hvc1', 'jpeg']` (or `['hvc1', 'avc1', 'jpeg']` when `prefer_hevc` is true, e.g. remote Link or user preference; `['jpeg']` when WebCodecs is missing).
3. Server selects per OS encoder tier (reporting the chosen backend in `capabilities.encoder`):
   - **macOS (`videotoolbox`):** **`avc1` by default** when `codecs` includes `'avc1'`, or **`hvc1`** if `prefer_hevc && codecs.contains('hvc1') && cfg.window_hevc`.
   - **Windows (`mediafoundation` → optional `openh264`):** **`avc1` by default** on Media Foundation async HW MFT (`MFTEnumEx` on the shared D3D11 device, BGRA→NV12 via `VideoProcessorBlt`), or **`hvc1`** when `prefer_hevc && codecs.contains('hvc1') && cfg.window_hevc` AND a hardware HEVC MFT probes cleanly. On GPU-less Windows VMs without a HW MFT, falls back to optional `openh264` (`avc1`-only) if compiled with `sw-openh264`.
   - **Linux (`vaapi` / `nvenc` → `openh264`):** When built with Cargo feature **`linux-gst`** (enabled in `crates/desktop`, optional in `t`) and GStreamer probes a hardware encoder (`vah264lpenc`/`vah264enc`/`vah265enc` or `nvh264enc`/`nvh265enc`), selects `avc1` by default (or `hvc1` when `prefer_hevc && cfg.window_hevc` and HW HEVC is available). Otherwise falls back automatically to **`openh264`** (compiled unconditionally on Linux, zero external media deps, `avc1`-only — covering headless servers and Debian+XFCE sandbox VMs).
   - **JPEG last (`jpeg`):** Selected only when the client omits video codecs (`codecs: ['jpeg']`, e.g. WebKitGTK < 2.44 or missing GStreamer decoder plugins) or all video encoders fail to initialize.
4. **Shared Annex-B → AVCC/HVCC framing (`crates/winstream/src/avcc.rs`):** Windows Media Foundation, `openh264` (Linux + Windows), and any raw Annex-B GStreamer output pass through `avcc.rs`, which rewrites start-code NALs into 4-byte BE length-prefixed AVCC/HVCC access units and builds standard ISO 14496-15 `avcC`/`hvcC` extradata boxes. Server emits `VideoConfig (0x01)` with exact RFC 6381 codec string (`avc1.640028` / `avc1.42E028` / `hvc1.1.6.L123.B0`) and raw `avcC`/`hvcC` bytes immediately before every new stream's first IDR and whenever dimensions or codec change.
5. **Sender-side backpressure (bounded to 3 frames):** Each subscriber's outbound channel holds at most **`MAX_QUEUED_FRAMES = 3`**. On overflow:
   - Drop queued `VideoDelta` frames (preserving `VideoConfig`/`Geometry`/`Closed`/`Error`).
   - On iroh QUIC, call `SendStream::reset(0u32.into())` on the stalled GOP's uni stream.
   - Step down active encoder bitrate by `25%` (`VTCompressionSession` `AverageBitRate`, Media Foundation `ICodecAPI` `CODECAPI_AVEncCommonMeanBitRate`, GStreamer encoder `bitrate` property, or `openh264` bitrate; floor `500 kbps`; recover `+10%` per 2 s without drops) and force an IDR keyframe on the next frame (incrementing `gop_id`).

### 3.7 Transport Matrix & How the UI Obtains a Binary Channel

| Environment | How UI detects it | Binary Channel | Underlying Engine Path |
|---|---|---|---|
| **Local Desktop** (`theuth-desktop` on macOS WKWebView, Windows WebView2, Linux WebKitGTK) | `client.loopback === true` | Calls `api.window_open(req)` → receives `ws_url` (`ws://127.0.0.1:<port>/window/<stream_id>?grant=<grant>`) → opens native `new WebSocket(ws_url)` (`binaryType = 'arraybuffer'`). CSP in `tauri.conf.json` already allows `ws://127.0.0.1:*`. | Local `WindowHub` loopback WS server (`127.0.0.1:0`, single-use 32-byte grant, 30 s TTL) → `theuth-desktop` UDS host (macOS / Linux Wayland) or in-process `t` `LocalHost` (Windows / Linux X11 / headless) — or, if `engine` is a remote paired peer, bridges directly over iroh `ALPN_WINDOW`. |
| **Web SPA via Relay** (Chrome / Safari / Edge / remote desktop browser) | `!client.loopback && client.linkEngine !== null` | Instantiates `new LinkWindowChannel(client.linkEngine, openReq)` (**Noise Link Mode 4**, `MODE_WINDOW = 4`, mirroring `LinkDesktopChannel` in `crates/desktop/ui/src/link/desktop-channel.ts`). | Connects to `/h/<engineId>` → Noise IK payload `[4]` → sends `WindowMode4Open` JSON → receives `WindowMode4Ack` (`{ ok: true, ...WindowOpenReply }` or `{ error }`) → pumps 32-byte-framed binary packets inside Noise records (`MAX_CHUNK = 65_518 B`, 3-frame bounded sender queue). If `engine` names another mesh peer, `crates/link` bridges to `ALPN_WINDOW`. |
| **iOS App** (Tauri iOS WKWebView connected to paired Mac/Win/Linux host) | Connected to remote host via `LinkTransport` (`!client.loopback && client.linkEngine !== null`) | Uses the **exact same `LinkWindowChannel` (Noise Mode 4)** as Web SPA. (Note: `ios_engine.rs` has no mesh transport; viewing a remote host from iOS always connects via `LinkTransport`. If a future iOS build enables mesh, `client.loopback === true` automatically takes the loopback WS path.) | Same Mode 4 path as Web SPA → decodes via hardware WebCodecs `VideoDecoder` (VideoToolbox on iOS 17/18/26 WKWebView) or binary JPEG fallback. |
| **Mesh Engine ↔ Engine** (Mac ↔ Mac, Mac ↔ Windows P50, Mac ↔ Linux / Sandbox VM) | Caller passes `engine: "<peer-id>"` | Local UI still uses its normal loopback WS (or Mode 4 if Web SPA connected to a different front-door engine); engine transparently bridges to target peer over iroh QUIC **`ALPN_WINDOW = "theuth/window/1"`**. | `mesh::Net` `WindowGate` verifies `net.is_paired(&peer)` → dedicated `iroh::endpoint::Connection` with **1 bidi control stream** (`WindowMeshOpen`→`WindowMeshAck` + JSON `ClientControlMsg`/`ServerControlMsg`) + **1 uni stream per GOP** (reset on new GOP or overflow). |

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
- **Client WebView Decode Notes (macOS WKWebView, Windows WebView2, Linux WebKitGTK):**
  - **macOS / iOS WKWebView:** Native VideoToolbox WebCodecs (`avc1` + `hvc1`); requires `EnableLTR=false`, `hvc1.*` (never `hev1`), and immediate `frame.close()`.
  - **Windows WebView2 (Edge/Chromium):** `avc1` (H.264) is universally supported (hardware Media Foundation decode + software fallback). `hvc1` (HEVC) requires GPU hardware HEVC decode **and** Microsoft Store/OEM **HEVC Video Extensions** — `probeCodecs()` handles this automatically. Modern Chromium/WebView2 treats `http://tauri.localhost` as a potentially trustworthy secure context (`window.isSecureContext === true`); if an older runtime ever reports `false`, set `app.windows[*].useHttpsScheme: true` in `crates/desktop/tauri.conf.json` or let `decoder.ts` drop seamlessly to binary JPEG.
  - **Linux WebKitGTK:** WebCodecs `VideoDecoder` is enabled by default in WebKitGTK ≥ 2.44 (GStreamer-backed; `prefer-hardware` wired in 2.48+, Skia GPU path in 2.46+), and `http://tauri.localhost` satisfies `window.isSecureContext`. On WebKitGTK < 2.44 (e.g. Ubuntu 22.04 / Debian 12) or systems without H.264 GStreamer decoder plugins, `probeCodecs()` automatically falls back to `codecs: ['jpeg']`. Linux desktop packages (`.deb`/`.rpm`/AppImage) should list `gstreamer1.0-plugins-good`, `gstreamer1.0-plugins-bad`, and recommend `gstreamer1.0-libav` + `gstreamer1.0-vaapi` (`gst-plugin-va`) so WebKitGTK resolves hardware/software `avc1` decode cleanly.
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
  - Debounced **150 ms**, ignoring deltas `< 4 px` and containers `< 160×120`, only active when `capabilities.resize === true` AND **"Sync size"** toggle is on (default `true` on desktop/tablet, `false` on narrow phone viewports to avoid multi-viewer resize fighting).
  - Sends `{ op: 'resize', width: Math.round(w), height: Math.round(h) }` (or `api.window_resize`). When the native app clamps (`clamped === true`), `WindowViewer` displays a compact badge (`800×600 · clamped`) in the tile header and letterboxes cleanly.
- **Capability-Driven Tile Header Controls (`kinds/window.tsx`):**
  All controls read from the unified `capabilities: WindowCapabilities` object (initialized from `WindowOpenReply.capabilities` and kept current via `Geometry (0x05)`):
  - **Connection status dot + codec/encoder pill** (e.g. `H.264 · 2×` or `HEVC` or `JPEG` with `capabilities.encoder` in tooltip, plus subtle `in-place` tag when `!capabilities.virtual_display` / `degraded_inplace`).
  - **"Take control" control (`pid` ↔ `hid`):**
    - When `capabilities.background_input === true` (macOS default, Windows classic Win32): interactive toggle (`pid` ↔ `hid`), highlighted amber when `hid` is active with tooltip `"Using host hardware cursor for full DnD / toolkit compatibility"`. Disabled when `!interactive || !capabilities.take_control`.
    - When `capabilities.background_input === false` (Linux X11/Wayland, Windows Chromium/Electron/UWP/games, or macOS without SkyLight): the pane defaults to `control_mode: 'hid'` and **hides/replaces the toggle** with a read-only amber indicator (**`Take control (HID)`** / **`Seat cursor`** on same-machine sessions; subtle/muted on remote/VM sessions where no local human shares the cursor) with tooltip explaining that the host platform or app requires hardware-cursor input.
  - **"Sync size" toggle** (resize native window to pane vs scale-to-fit): when `capabilities.resize === false` (e.g. stock GNOME Wayland), rendered **disabled** with tooltip `"Window resize is restricted by this compositor/host"` and the canvas letterboxes to the window's native size.
  - **"Pick a window…" action (Wayland):** when `window_list` returns empty on a `linux-wayland` host (e.g. stock GNOME where programmatic window listing is unavailable) — or in the window picker sheet on Wayland — render a **"Pick a window…"** button that calls `window_open({ window_id: "wl-pick", ... })` to invoke the OS `xdg-desktop-portal` picker and persist its rotated `restore_token`.
  - **OS-appropriate "Send Keys" dropdown** (mirrors `rfb.tsx:14-26`, branched on `capabilities.platform`):
    - `macos`: `Esc`, `Cmd+Tab`, `Cmd+C`, `Cmd+V`, `Cmd+Z`, `Cmd+W`, `Ctrl+C`.
    - `windows`: `Esc`, `Alt+Tab`, `Ctrl+C`, `Ctrl+V`, `Ctrl+Z`, `Ctrl+W`, `Alt+F4`.
    - `linux-x11` / `linux-wayland`: `Esc`, `Alt+Tab`, `Ctrl+C`, `Ctrl+V`, `Ctrl+Z`, `Ctrl+W`.
  - **"Pop out / Focus" button** (calls `window_focus(windowId, true, engine)` to bring the native window back onto the main monitor and activate it).
- **iOS / Touch UX:**
  - Single tap = left click; double tap = double click (`click_count: 2`); 450 ms long-press = right click; two-finger vertical/horizontal drag = `scroll`.
  - Keyboard toggle button in header focuses a hidden `<input autoCapitalize="off" autoCorrect="off" spellCheck={false}>` (`onInput` → `type_text`, `onKeyDown` for `Backspace`/`Enter`) paired with a compact touch modifier/special keybar (`Esc`, `Tab`, `Cmd`/`Ctrl` per `capabilities.platform`, `Alt`, `↑ ↓ ← →`), matching `TerminalViewer.tsx:112`.

---

## 5. Phased Build Plan (7 File-Disjoint Builder Lanes)

All lanes run inside `/Users/sky/Develop/skymoore/theuth-window-pane` on `feat/window-pane`. File ownership is **strictly disjoint** across all 7 lanes.

```text
Wave 0 (serial):    Lane 1a — Core contract commit (`Cargo.toml`, `crates/winstream/Cargo.toml`,
                              `crates/winstream/src/{lib,host,frame,avcc,restore,uds,fallback}.rs`)
                         │
                         ├──► Lane 1b (macOS driver `src/macos/**` + `crates/desktop`)        [check: local macOS]
                         ├──► Lane 2  (Windows host `src/windows/**`)                         [check: P50 Windows host]
Wave 1 (parallel):       ├──► Lane 3  (Linux X11 + Wayland host `src/linux/**`)               [check: sandbox VM / Linux mesh]
                         ├──► Lane 4  (Engine hub + `show_window` + RPC `crates/computer`)    [check: local macOS]
                         ├──► Lane 5  (Mesh `ALPN_WINDOW` + Link Mode 4 + `rpc-compose`)      [check: local macOS]
                         └──► Lane 6  (Desktop / Web / iOS UI `crates/desktop/ui/src/**`)     [check: local bun]
                                                     │
                                                     ▼
Wave 3 (serial):    Lane 7 — Generated wire fixtures, TS bindings, `Cargo.lock` & cross-OS verification (exclusive)
```

*(Note: Lane 6 can start even before Wave 0 against the frozen §3 contract via `window/wire.ts`. Lanes 4 and 5 can code against Wave 0's `crates/winstream` contract in parallel, running their final joint `cargo check` once Lane 5's `replica::ALPN_WINDOW` / `mesh::WindowAlpn` symbols and Lane 4's `window_alpn_handler` land.)*

**Per-OS verification hosts (important):**
- **macOS lanes (1a, 1b, 4, 5, 6, 7):** check locally on the macOS dev machine.
- **Windows lane (Lane 2):** `cargo check --target x86_64-pc-windows-msvc` cannot run on macOS without the MSVC SDK, and `cargo-xwin` is **not** installed on this macOS dev host (`rustup target list --installed` has no Windows target). Therefore Lane 2 **must** run its `cargo check -p winstream --all-targets`, `cargo test -p winstream`, and `cargo clippy` checks directly on the **P50 Windows host** (e.g. syncing the branch or pushing/fetching to P50).
- **Linux lane (Lane 3):** no Linux Rust target is installed on the macOS dev host; run checks inside the **Debian+XFCE sandbox VM** (default build without `linux-gst` to prove zero-GStreamer headless compilation) and/or a **Linux mesh node** (with `--features linux-gst` where `libgstreamer-1.0-dev` is present).

---

### Lane 1 — Core Contract & macOS Driver + Desktop UDS Host (`crates/winstream` core + `src/macos/**` + `crates/desktop`)

Split into **two commits** so the cross-platform contract lands first and unblocks Lanes 2–5 immediately:

#### Lane 1a — Wave 0 Contract Commit *(landed FIRST)*

**Exact files owned:**
- `Cargo.toml` (add workspace deps: `winstream = { path = "crates/winstream" }`, `objc2-video-toolbox = { version = "0.3.2", ... }`, `objc2-core-video = { version = "0.3.2", ... }`, `objc2-core-media = { version = "0.3.2", ... }`; bump `screencapturekit` to `"12.0.1"`)
- `crates/winstream/Cargo.toml` *(new — declares all platform-conditional dep tables and features upfront so Lanes 2 & 3 never need to touch `Cargo.toml`)*:
  - Shared: `tokio`, `serde`, `serde_json`, `anyhow`, `thiserror`, `tracing`, `image` (`jpeg`), `platform`, `bytes`, `rand`, `hex`.
  - `[features]`: `linux-gst = ["dep:gstreamer", "dep:gstreamer-video", "dep:gstreamer-app", "dep:gstreamer-allocators"]`, `sw-openh264 = ["dep:openh264"]`.
  - `[target.'cfg(target_os = "macos")'.dependencies]`: `screencapturekit = "12.0.1"`, `objc2`, `objc2-foundation`, `objc2-core-graphics`, `objc2-core-video = "0.3.2"`, `objc2-core-media = "0.3.2"`, `objc2-video-toolbox = "0.3.2"`, `objc2-application-services`, `objc2-app-kit`.
  - `[target.'cfg(target_os = "windows")'.dependencies]`: `windows = { version = "0.62", features = ["Foundation", "Foundation_Metadata", "Graphics_Capture", "Graphics_DirectX", "Graphics_DirectX_Direct3D11", "Win32_Devices_Display", "Win32_Foundation", "Win32_Graphics_Direct3D", "Win32_Graphics_Direct3D11", "Win32_Graphics_Dwm", "Win32_Graphics_Dxgi", "Win32_Graphics_Dxgi_Common", "Win32_Graphics_Gdi", "Win32_Media_MediaFoundation", "Win32_Security", "Win32_Storage_FileSystem", "Win32_System_Com", "Win32_System_Ole", "Win32_System_StationsAndDesktops", "Win32_System_Threading", "Win32_System_Variant", "Win32_System_WinRT", "Win32_System_WinRT_Direct3D11", "Win32_System_WinRT_Graphics_Capture", "Win32_UI_Accessibility", "Win32_UI_HiDpi", "Win32_UI_Input_KeyboardAndMouse", "Win32_UI_WindowsAndMessaging"] }`, `openh264 = { version = "0.9", optional = true }`.
  - `[target.'cfg(target_os = "linux")'.dependencies]`: `x11rb = { version = "0.14", features = ["composite", "damage", "shm", "randr", "xtest", "xfixes", "xkb"] }`, `ashpd = "0.13"` *(shares `zbus 5.19` in lock)*, `zbus = "5"`, `pipewire = "0.10"`, `reis = "0.7"`, `xkbcommon = "0.9"`, `openh264 = "0.9"` *(unconditional on Linux)*, `wayland-client = "0.31"`, `wayland-protocols = { version = "0.32", features = ["client", "staging"] }`, `wayland-protocols-wlr = { version = "0.3", features = ["client"] }`, `wayland-protocols-misc = { version = "0.3", features = ["client"] }`, `swayipc-async = "3"`, `gstreamer = { version = "0.25", optional = true }`, `gstreamer-video = { version = "0.25", optional = true }`, `gstreamer-app = { version = "0.25", optional = true }`, `gstreamer-allocators = { version = "0.25", optional = true }`.
- `crates/winstream/src/lib.rs` *(new — public re-exports, `LocalHost` platform dispatch, `#[cfg(unix)] RemoteHost`, `WindowBridge` trait)*
- `crates/winstream/src/host.rs` *(new — `Host` async trait, `WindowCapabilities`, `EncoderBackend`, `HostPlatform`, `WindowId` parser/formatter, `ControlMode`, `StreamConfig`, `WindowInfo`, `WindowResizeResult`, `WindowInputEvent`, shared dangerous-chord filter)*
- `crates/winstream/src/frame.rs` *(new — 32-byte binary frame header codec, `FrameType`, `FrameFlags`, `VideoConfigPayload`, `GeometryPayload`, `ClosedPayload`, `ErrorPayload`, `ClientControlMsg`, `ServerControlMsg`, `CodecKind`, 8 MiB ceiling)*
- `crates/winstream/src/avcc.rs` *(new — shared pure-Rust Annex-B → 4-byte BE AVCC/HVCC converter + ISO 14496-15 `avcC`/`hvcC` extradata builder from SPS/PPS[/VPS])*
- `crates/winstream/src/restore.rs` *(new — atomic `<data_dir>/window-pane-restore.json` with `SavedWindowFrame { native_wid, pid, x, y, width, height, display_id, was_minimized, vdd_activated }`)*
- `crates/winstream/src/uds.rs` *(new — `#[cfg(unix)]` UDS server/client with `getpeereid`/`LOCAL_PEERPID` on macOS and `SO_PEERCRED` via `peer_cred()` on Linux)*
- `crates/winstream/src/fallback.rs` *(new — unsupported-platform stub only)*
- Minimal placeholder `crates/winstream/src/{macos,windows,linux}/mod.rs` delegating to `fallback::UnsupportedHost` so `lib.rs` compiles on all targets immediately, then handed off exclusively to Lanes 1b, 2, and 3.

#### Lane 1b — Wave 1 macOS Driver & Unix Desktop UDS Host

**Exact files owned:**
- `crates/winstream/src/macos/mod.rs`
- `crates/winstream/src/macos/vdisplay.rs` *(new)*
- `crates/winstream/src/macos/skylight.rs` *(new)*
- `crates/winstream/src/macos/ax_resize.rs` *(new)*
- `crates/winstream/src/macos/capture.rs` *(new)*
- `crates/winstream/src/macos/encoder.rs` *(new)*
- `crates/desktop/Cargo.toml` (add `#[cfg(any(target_os = "macos", target_os = "linux"))]` `winstream = { workspace = true }`, enabling `winstream/linux-gst` on Linux desktop)
- `crates/desktop/src/window_driver.rs` *(new — UDS host compiled on `#[cfg(any(target_os = "macos", target_os = "linux"))]`; runs `CGVirtualDisplay` on AppKit main thread on macOS; on Linux starts when `WAYLAND_DISPLAY` is set)*
- `crates/desktop/src/lib.rs` (start `window_driver` in `desktop::configure`; call `window_driver::shutdown()` in `RunEvent::Exit`)
- `crates/desktop/src/quit.rs` (call `window_driver::shutdown()` in `on_exit` before daemon stop)

**Check commands (local macOS):**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p winstream -p desktop --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p winstream
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p winstream -p desktop --all-targets -- -D warnings
```

---

### Lane 2 — Windows 10/11 Host (`crates/winstream/src/windows/**`)

**Exact files owned:**
- `crates/winstream/src/windows/mod.rs`
- `crates/winstream/src/windows/capture.rs` *(new)*
- `crates/winstream/src/windows/encoder.rs` *(new)*
- `crates/winstream/src/windows/input.rs` *(new)*
- `crates/winstream/src/windows/resize.rs` *(new)*
- `crates/winstream/src/windows/vdisplay.rs` *(new)*

**What to implement:**
1. `mod.rs`: `WindowsHost` implementing `winstream::Host`, `hwnd-<hex>` window IDs, Session 0 refusal (`ProcessIdToSessionId == 0`), UIPI integrity-level preflight (`GetTokenInformation(TokenIntegrityLevel)`), `IsIconic` → `SW_SHOWNOACTIVATE` restore tracking (`was_minimized`).
2. `capture.rs`: Shared `ID3D11Device` (`D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT` + `ID3D10Multithread::SetMultithreadProtected(true)`), WGC `CreateForWindow` + `CreateFreeThreaded`, runtime `ApiInformation::IsPropertyPresent` probes (`IsCursorCaptureEnabled`, `IsBorderRequired` + best-effort `RequestAccessAsync(Borderless)`, `IncludeSecondaryWindows`, `MinUpdateInterval`), `Recreate` on resize, `WTS_SESSION_LOCK`/`UNLOCK` + UAC `OpenInputDesktop` watcher.
3. `encoder.rs`: GPU `ID3D11VideoContext::VideoProcessorBlt` (BGRA→NV12) + `MFCreateDXGISurfaceBuffer` → Media Foundation async HW MFT (`MFTEnumEx` + `IMFDXGIDeviceManager` + `ICodecAPI` low-latency / 0 B-frames / dynamic bitrate / `ForceKeyFrame` + `IMFMediaEventGenerator` loop) → shared `avcc.rs` (`avcC`/`hvcC` + 4-byte AVCC/HVCC NALs), with `#[cfg(feature = "sw-openh264")]` SW H.264 fallback and `image` JPEG last.
4. `input.rs`: `PostMessageW` background input for classic Win32 + window-class classifier (`Chrome_WidgetWin_*`, `ApplicationFrameWindow`, `MozillaWindowClass`, games → `capabilities.background_input = false`, default `ControlMode::Hid`); direct Win32 `SendInput` (`MOUSEEVENTF_VIRTUALDESK`, `KEYEVENTF_SCANCODE`/`EXTENDEDKEY`/`UNICODE`, W3C `dom_code` → Set-1 scan codes, `ctrl+alt+del`/`win+l` refused); `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` `FocusGuard`.
5. `resize.rs`: Per-Monitor V2 DPI (`GetDpiForWindow / 96.0`), `SetWindowPos(SWP_NOZORDER | SWP_NOACTIVATE)` with dynamic `GetWindowRect - DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` border compensation and post-move readback.
6. `vdisplay.rs`: Optional already-installed `VirtualDrivers/Virtual-Display-Driver` over `\\.\pipe\MTTVirtualDisplayPipe` (`SETDISPLAYCOUNT 1` / `RELOAD_DRIVER` / `SetDisplayConfig` diagonal placement when `windows_vdd == auto`; `SETDISPLAYCOUNT 0` on close/crash sweep; never installs a driver).

**Dependencies:** Wave 0 (Lane 1a contract commit). Runs in parallel with Lanes 1b, 3, 4, 5, 6.

**Check commands (run on P50 Windows host — `cargo xwin` / MSVC SDK are not present on macOS):**
```powershell
cargo check -p winstream --all-targets
cargo test -p winstream
cargo clippy -p winstream --all-targets -- -D warnings
```

---

### Lane 3 — Linux X11 + Wayland Host (`crates/winstream/src/linux/**`)

**Exact files owned:**
- `crates/winstream/src/linux/mod.rs`
- `crates/winstream/src/linux/encoder.rs` *(new)*
- `crates/winstream/src/linux/x11/mod.rs` *(new)*
- `crates/winstream/src/linux/x11/capture.rs` *(new)*
- `crates/winstream/src/linux/x11/ewmh.rs` *(new)*
- `crates/winstream/src/linux/x11/input.rs` *(new)*
- `crates/winstream/src/linux/wayland/mod.rs` *(new)*
- `crates/winstream/src/linux/wayland/portal.rs` *(new)*
- `crates/winstream/src/linux/wayland/pipewire.rs` *(new)*
- `crates/winstream/src/linux/wayland/eis.rs` *(new)*
- `crates/winstream/src/linux/wayland/wlr.rs` *(new)*
- `crates/winstream/src/linux/wayland/wm.rs` *(new)*

**What to implement:**
1. `mod.rs`: Runtime session selection (`WAYLAND_DISPLAY` / `XDG_SESSION_TYPE` / `DISPLAY`) → `X11Host` or `WaylandHost`.
2. `encoder.rs`: Tiered encoder — `#[cfg(feature = "linux-gst")]` GStreamer (`pipewiresrc`/`appsrc` → VA-API `vah264lpenc`/`vah264enc`/`vah265enc` or NVENC `nvh264enc`/`nvh265enc` → `h264parse`/`h265parse`, dynamic bitrate + `GstForceKeyUnit` IDR) → unconditional `openh264` (`UsageType::ScreenContentRealTime`, `force_intra_frame()`, framed via shared `avcc.rs`) → `image` JPEG last.
3. `x11/**`: `x11-<xid>` window IDs, `x11rb` `XComposite` (`RedirectAutomatic` + `NameWindowPixmap`) + `XDamage` + `MIT-SHM`, EWMH list/resize/focus/un-minimize + RandR expansion for `Xtigervnc :1` sandbox VMs, `XTest` + `xkbcommon` W3C `dom_code` mapping (`capabilities: { background_input: false, resize: true, virtual_display: false, take_control: true, platform: "linux-x11" }`).
4. `wayland/**`: `wl-<id>` + `wl-pick` sentinel; `ashpd` combined `ScreenCast` + `RemoteDesktop` (`persist_mode = 2` on `RemoteDesktop.SelectDevices`, atomic single-use `restore_token` rotation in `<data_dir>/window-portal-tokens.json` or `computer.linux_portal_tokens`); `pipewire` DMA-BUF/MemFd capture thread; `reis` (`libei`) over `ConnectToEIS()` FD; wlroots direct `ext-image-copy-capture-v1` + `zwlr_output_manager_v1` + wlr virtual pointer/keyboard; compositor adapters (`swayipc-async`, Hyprland socket, KWin `/Scripting` via `zbus`, Mutter `RecordVirtual` headless) setting `capabilities.resize` and `capabilities.virtual_display` accurately per compositor.

**Dependencies:** Wave 0 (Lane 1a contract commit). Runs in parallel with Lanes 1b, 2, 4, 5, 6.

**Check commands (run in the Debian sandbox VM or a Linux mesh node):**
```bash
# Headless / sandbox VM check (no system GStreamer required — proves openh264-only build)
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 cargo check -p winstream --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 cargo test -p winstream

# Linux desktop check (on a Linux mesh node with libgstreamer-1.0-dev installed)
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 cargo check -p winstream --features linux-gst --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=4 cargo clippy -p winstream --features linux-gst --all-targets -- -D warnings
```

---

### Lane 4 — Engine Hub, `show_window` Tool & `ScreensApi` RPC (`crates/computer` + `crates/tools`)

**Exact files owned:**
- `crates/computer/Cargo.toml` (add `winstream`, `wire`, `replica`, `mesh`, `tokio-tungstenite`, `tokio-util`, `bytes`, `rand`, `hex`)
- `crates/computer/src/lib.rs` (add `RemoteWindowPolicy`, `window_hevc`, `windows_vdd`, and `linux_portal_tokens` to `ComputerConfig`; wire `WindowHub` into `Ctx`, startup restore-journal sweep, shutdown hook, `declare_wire` for `ComputerWindowEvent`)
- `crates/computer/src/tools.rs` (add `window_hub` to `Ctx`, register `ShowWindowTool` in `all()`, update `all_registers_computer_tools_then_native_with_their_risks`)
- `crates/computer/src/show_window.rs` *(new)* (`ShowWindowArgs`, `ComputerWindowEvent::WindowViewOpened`, `ShowWindowTool`, receipt formatting, unit tests)
- `crates/computer/src/window_hub.rs` *(new)* (`WindowHub`, per-OS host routing — Unix UDS desktop-host probe on macOS & Wayland desktop → `LocalHost` fallback, `LocalHost` primary on Windows & Linux X11/headless/VMs, Unix desktop-exit crash watchdog, loopback binary WS server on `127.0.0.1:0` with single-use 32-byte grants, bounded 3-frame per-subscriber drop queue + encoder bitrate step-down + IDR trigger, `WindowBridge` impl registered on `rt.extension`, `WindowAlpn` mesh server + `DialWindow` mesh client bridging bidi control + uni-per-GOP with `reset()` on drop, `ax::is_self`/`OwnOrigins` filter, `guard_self`/`refuse_while_human_only`, `RemoteWindowPolicy` enforcement, unified `WindowCapabilities` plumbing)
- `crates/computer/src/rpc.rs` (add `window_list`, `window_open`, `window_close`, `window_input`, `window_resize`, `window_focus`, `window_control_mode`, `window_request_idr` to `ScreensApi` + `ScreensApiServer`, forwarding remote `engine` calls via `agent::rpc_forward`)
- `crates/tools/src/builtins.rs` (add `"show_window"` to the `"output"` category list)

**What to implement:**
- All §3.1–§3.6 engine logic, policy enforcement, per-OS host routing, loopback WS endpoint, and `ALPN_WINDOW` GOP-per-uni-stream pump.
- Unit tests for: `ShowWindowArgs` parsing across all window ID grammars (`w-`, `hwnd-`, `x11-`, `wl-`, `wl-pick`) & receipt formatting, `RemoteWindowPolicy` (`allow`/`view_only`/`off`) + guest rejection + `is_self`/`OwnOrigins` rejection, `WindowCapabilities` propagation + `control_mode` clamping to `hid` when `!background_input`, 3-frame bounded queue delta-drop & IDR trigger, and loopback WS grant auth (reject missing/wrong/reused grant).

**Dependencies:** Wave 0 (Lane 1a contract commit); final mesh-bridge check joins with Lane 5's `replica::ALPN_WINDOW` + `mesh::WindowAlpn`/`DialWindow`.

**Check commands (local macOS):**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p computer -p tools --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p computer
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p tools --lib -- builtins:: categories::
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p computer -p tools --all-targets -- -D warnings
```

---

### Lane 5 — Mesh `ALPN_WINDOW`, Link Noise Mode 4 & `rpc-compose` Wiring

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

**Dependencies:** Wave 0 (`winstream::WindowBridge` from Lane 1a); `rpc-compose/src/acp.rs` joins with `computer::window_hub::window_alpn_handler` from Lane 4.

**Check commands (local macOS):**
```bash
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo check -p replica -p mesh -p link -p rpc-compose --all-targets
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo test -p mesh -p link -p rpc-compose --lib
CARGO_INCREMENTAL=0 CARGO_BUILD_JOBS=6 cargo clippy -p replica -p mesh -p link -p rpc-compose --all-targets -- -D warnings
```

---

### Lane 6 — Desktop / Web / iOS UI (`crates/desktop/ui/src/**` excluding `src/rpc/bindings/**`)

**Exact files owned:**
- `crates/desktop/ui/src/link/window-channel.ts` *(new)* (Mode 4 Noise channel, `MODE_WINDOW = 4`, mirrors `desktop-channel.ts`, sends `WindowOpenReq`, waits for ack, pumps `ArrayBuffer` frames both ways)
- `crates/desktop/ui/src/link/window-channel.test.ts` *(new)*
- `crates/desktop/ui/src/components/window/wire.ts` *(new)* (frozen §3.2/§3.4 TypeScript types including `WindowCapabilities`, 32-byte `DataView` header parser/serializer, typed `client.call` helpers so Lane 6 builds independently before Lane 7 regenerates `src/rpc/bindings/*`)
- `crates/desktop/ui/src/components/window/decoder.ts` *(new)* (`probeCodecs()`, WebCodecs `VideoDecoder` with `optimizeForLatency: true` + immediate `frame.close()` + `gopId` guard + auto-IDR/JPEG fallback, covering WKWebView, WebView2, and WebKitGTK)
- `crates/desktop/ui/src/components/window/decoder.test.ts` *(new)*
- `crates/desktop/ui/src/components/window/WindowViewer.tsx` *(new)* (channel selection loopback WS vs `LinkWindowChannel`, letterbox rect + pointer mapping, `ResizeObserver` gated by `isVisibleHost` & `capabilities.resize`, capability-driven Take-control toggle vs read-only HID/Seat-cursor badge, disabled Sync-size tooltip when `!capabilities.resize`, `"Pick a window…"` Wayland action (`wl-pick`), OS-appropriate Send Keys menu by `capabilities.platform`, Pop out / Focus, iOS touch gestures + hidden `<input>` soft keyboard + mobile keybar)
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
- Complete §4 capability-driven UI, decoder, Mode 4 channel, letterbox math, `isVisibleHost`-gated resize, Wayland `"Pick a window…"` flow, OS-appropriate Send Keys menu, iOS touch & soft-keyboard support, transcript card, and Vitest unit suite.

**Dependencies:** None (Wave 1 — codes directly to §3 frozen contract via `window/wire.ts`).

**Check commands (local):**
```bash
cd crates/desktop/ui && bun run check
cd crates/desktop/ui && bun run test -- src/link/window-channel.test.ts src/components/window/decoder.test.ts src/components/window/WindowViewer.test.ts src/components/chat/WindowViewCard.test.ts src/components/tiles/popout.test.ts
cd crates/desktop/ui && bun run test
cd crates/desktop/ui && bun run build
```

---

### Lane 7 — Generated Wire Fixtures, TS Bindings & Full Verification (Exclusive Owner — Last)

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
1. After Lanes 1–6 land, regenerate `Cargo.lock`, wire schema snapshots, exposure snapshot, and TypeScript RPC bindings.
2. Verify zero sensitive-field lint violations in `wire_exposure.rs` and zero unintended diffs across unrelated wire domains.
3. Run full workspace Rust + UI verification gates locally on macOS, plus final `cargo check -p winstream -p computer --all-targets` on P50 (Windows) and in the Debian sandbox VM / Linux mesh node (Linux).

**Dependencies:** Runs strictly LAST after Lanes 1–6 complete (Wave 3).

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
- **`winstream` shared unit tests (all OSes):**
  - 32-byte binary header encode/decode (`frame.rs`) & malformed/oversized (>8 MiB) rejection.
  - Shared `avcc.rs` tests: Annex-B 3-byte & 4-byte start-code splitting → 4-byte BE AVCC/HVCC access units, ISO 14496-15 `avcC` box synthesis from SPS+PPS, and `hvcC` box synthesis from VPS+SPS+PPS.
  - `WindowId` grammar round-trip & validation (`w-<u32>`, `hwnd-<hex>`, `x11-<xid>`, `wl-<id>`, `wl-pick`) and `WindowCapabilities` serialization / default-to-HID invariants.
  - `window-pane-restore.json` atomic write/load/stale-PID sweep (including `was_minimized` and `vdd_activated` flags).
  - `#[cfg(unix)]` UDS server/client token + peer UID (`getpeereid` / `SO_PEERCRED`) handshake + binary streaming.
- **Per-OS `winstream` tests:**
  - **macOS:** W3C `dom_code` → `CGKeyCode` & refused-chord filter; `#[ignore]` hardware test exercising `CGVirtualDisplay` creation/teardown and `VTCompressionSession` encoding a synthetic `CVPixelBuffer` to verify valid `avcC` + IDR NALs.
  - **Windows (run on P50):** W3C `dom_code` → Set-1 scan code & refused-chord filter; window-class classifier (`Chrome_WidgetWin_1`, `ApplicationFrameWindow` → `background_input: false`); `DWMWA_EXTENDED_FRAME_BOUNDS` inset math; Session 0 rejection logic; `#[ignore]` GPU test verifying shared `ID3D11Device` (`BGRA_SUPPORT | VIDEO_SUPPORT` + multithread) + `VideoProcessorBlt` BGRA→NV12 + Media Foundation HW MFT producing valid `avcC` + IDR via `avcc.rs`.
  - **Linux (run in sandbox VM / Linux mesh node):** `openh264` synthetic BGRA frame → `avcc.rs` valid `avcC` + IDR NALs; `xkbcommon` W3C `dom_code` mapping; Wayland `window-portal-tokens.json` atomic single-use token rotation; `#[ignore]` X11 integration test under `Xvfb`/`Xtigervnc :1` exercising `x11rb` EWMH list/resize + `XComposite` capture.
- **`computer` unit tests:** `ShowWindowTool` argument resolution across all window ID grammars, self-window refusal (`ax::is_self`, `OwnOrigins`), receipt format, `RemoteWindowPolicy` (`allow`, `view_only`, `off`), `windows_vdd` / `linux_portal_tokens` config parsing, `guard_self` / `refuse_while_human_only` blocking during pending `human_only` approvals, loopback WS single-use grant auth, and 3-frame bounded queue delta-drop + IDR trigger.
- **`link` & `mesh` unit tests:** Noise Mode 4 handshake, rejection of unauthenticated/guest keys, backpressure frame-drop behavior, and `ALPN_WINDOW` paired-peer gating + uni-stream-per-GOP reset semantics.
- **UI Vitest suite:** `window-channel.test.ts` (Noise Mode 4 handshake, chunk reassembly, error/close propagation), `decoder.test.ts` (`avc1`/`hvc1` probing, `gopId` drop recovery, `frame.close()` called on every frame, JPEG fallback), `WindowViewer.test.ts` (letterbox `object-contain` coordinate projection, gutter click ignore, `isVisibleHost` resize gating, 150 ms debounce, clamping badge, capability-driven Take-control toggle vs read-only HID badge when `!background_input`, disabled Sync-size tooltip when `!resize`, Wayland `"Pick a window…"` `wl-pick` button, OS-specific Send Keys menus for `macos` / `windows` / `linux-*`), `WindowViewCard.test.ts` (receipt parsing), `popout.test.ts` (`window` tile pop-out).
- **Wire contract tests:** `wire_schema_snapshot` and `wire_exposure` in `crates/theuth`.

### 6.2 Manual End-to-End Smoke Tests

#### 6.2.1 macOS
1. **Setup:** Open `TextEdit` with a blank document on the primary Mac monitor; note its screen position and size (e.g., `(120, 120, 640×480)`). Launch `theuth-desktop` (confirm `<data_dir>/window-driver.sock` exists).
2. **Open in pane:** Ask the agent to run `show_window` for TextEdit (or open via `window_list`). Verify:
   - `CGVirtualDisplay` appears in System Settings → Displays positioned diagonally; the Mac's primary display remains main and the local cursor cannot wander into it.
   - TextEdit moves off the primary monitor onto the virtual display and streams smoothly inside the `theuth` workspace pane with `H.264` (`videotoolbox`) badge and `capabilities: { background_input: true, resize: true, virtual_display: true, take_control: true, platform: "macos" }`.
   - `window-pane-restore.json` records TextEdit's original frame `(120, 120, 640×480)`.
3. **Drive via PID mode (default):** Click inside the TextEdit pane and type `"hello window pane"`, press Enter, select text, scroll. Verify text appears at ~15–30 ms latency while `theuth` remains frontmost and the physical macOS cursor never jumps.
4. **Resize:** Drag the Trellis pane divider wider and narrower (and narrow below TextEdit's minimum width). Verify smooth resize, `clamped` badge when clamped, and accurate click targeting.
5. **Take control (HID toggle):** Toggle **"Take control"** on, drag selected text inside TextEdit (or open a Chrome/Electron window and test HTML5 drag-and-drop), then toggle it back off.
6. **Close & restore:** Close the `window` tile pane. Verify TextEdit returns to `(120, 120, 640×480)` on the main display, `CGVirtualDisplay` disappears, and `window-pane-restore.json` is deleted.
7. **Crash-restore test:** Reopen TextEdit in a pane, then `kill -9` `theuth-desktop`. Verify `t`'s watchdog detects the exit, macOS removes the virtual display, and TextEdit is restored to its saved frame.
8. **Headless daemon fallback:** Quit `theuth-desktop`, start `t --serve`, connect from Web SPA or iOS app over Link relay, open TextEdit, type, resize, and close (`driver_host: "engine"`).
9. **Security checks:** Attempt `show_window` targeting `theuth` itself → refused. Trigger a `human_only` approval and attempt `window_input` → refused. Set `computer.remote_windows: view_only` and verify remote Web SPA streams video but rejects clicks/keys.

#### 6.2.2 Windows 10/11 (P50 Host)
1. **Session & placement:** Confirm `t.exe` is running via the Task Scheduler `onlogon` task in interactive Session 1+ (`driver_host: "engine"`). Verify starting `LocalHost` in Session 0 fails fast with the diagnostic error.
2. **Classic Win32 in-place occluded capture (`Notepad`):** Open Notepad (`hwnd-<hex>`), cover it completely with `theuth-desktop` (WebView2) or another window. Verify:
   - WGC captures live unoccluded pixels at 30–60 fps encoded via Media Foundation async HW MFT (`capabilities: { background_input: true, resize: true, virtual_display: false, take_control: true, encoder: "mediafoundation", platform: "windows" }`).
   - `PostMessageW` typing works without moving the hardware cursor; toggling **"Take control"** switches to `SendInput`.
   - Dragging the pane divider resizes Notepad smoothly via `SetWindowPos` + `DWMWA_EXTENDED_FRAME_BOUNDS` without invisible-border shrinkage across 100%/150%/200% DPI monitors.
3. **Chromium/Electron / UWP auto-promotion (`Edge` / `Chrome`):** Open a Chromium window (`Chrome_WidgetWin_1`). Verify `capabilities.background_input === false`, `control_mode === "hid"` automatically, UI shows the read-only Take-control badge, `SendInput` clicks/keys/scroll work cleanly, and the Send Keys menu offers Windows shortcuts (`Alt+Tab`, `Ctrl+C`, `Ctrl+V`, `Alt+F4`).
4. **Minimized, UIPI & Lock Screen:**
   - Minimize Notepad before `show_window`: verify `SW_SHOWNOACTIVATE` restores it for capture and re-minimizes it on pane close.
   - Target an elevated Admin PowerShell window: verify explicit UIPI error rather than black frames or silent dropped clicks.
   - Lock the workstation (`Win+L`): verify recoverable lock/UAC `Error` banner in the pane and automatic resume + fresh IDR on unlock.
5. **Opt-in Virtual-Display-Driver (if installed on P50 with `windows_vdd: auto`):** Verify `\\.\pipe\MTTVirtualDisplayPipe` adds 1 diagonal virtual monitor, moves the window there (`capabilities.virtual_display: true`), and resets `SETDISPLAYCOUNT 0` both on normal close and on startup sweep after `taskkill /F /IM t.exe`.
6. **Cross-mesh:** From a Mac `theuth-desktop`, run `show_window` targeting P50 (`engine: "p50"`) and confirm smooth `ALPN_WINDOW` streaming + input.

#### 6.2.3 Linux (X11 Sandbox VM, X11 Desktop & GNOME/KDE/Sway Wayland)
1. **X11 Sandbox VM (`Debian + XFCE + Xtigervnc :1` — Day-1 Linux smoke test):** Boot sandbox VM (`lab`), launch `xfce4-terminal` or `firefox-esr`, and open it from a Mac `theuth-desktop` pane over `ALPN_WINDOW` (`show_window{ engine: "lab", app: "xfce4-terminal" }`). Verify:
   - `driver_host: "engine"`, `window_id: "x11-<xid>"`, `capabilities: { background_input: false, resize: true, virtual_display: false, take_control: true, encoder: "openh264", platform: "linux-x11" }`.
   - `x11rb` `XComposite` + `XDamage` + `MIT-SHM` capture and zero-GStreamer `openh264` `avc1` streaming at 30–60 fps.
   - `XTest` + `xkbcommon` typing/clicking/scrolling, EWMH pane-driven resize (and RandR expansion if resized past `1440×900`), Linux Send Keys menu (`Ctrl+C`/`Alt+Tab`), and clean teardown.
2. **Linux X11 desktop:** Open a window, cover it completely with `theuth-desktop`, verify `XCompositeNameWindowPixmap` keeps streaming live unoccluded pixels. Verify GStreamer VA-API/NVENC (`--features linux-gst`) `avc1` + `hvc1` encode, WebKitGTK WebCodecs decode, and graceful JPEG fallback when H.264 GStreamer decode plugins are disabled via `GST_PLUGIN_FEATURE_RANK`.
3. **Linux Wayland (GNOME + KDE Plasma 6 + Sway):**
   - Confirm `theuth-desktop` hosts `<data_dir>/window-driver.sock` (`SO_PEERCRED`) and `capabilities.platform === "linux-wayland"`, `capabilities.background_input === false`.
   - **GNOME:** Confirm empty `window_list` offers **"Pick a window…"** (`wl-pick`), portal picker opens anchored to `theuth-desktop`, `restore_token` is atomically written and rotated on second open (reopening without a second prompt), PipeWire capture + `ConnectToEIS` → `reis` input work, and `capabilities.resize === false` disables **"Sync size"** with tooltip while letterboxing cleanly.
   - **KDE Plasma 6:** Confirm portal `WINDOW` capture + `reis` input, KWin `/Scripting` resize (`capabilities.resize === true`), and optional portal `VIRTUAL` monitor parking + KWin move + cleanup on close.
   - **Sway / Hyprland:** Confirm direct wlroots `ext-image-copy-capture-v1` + `swayipc` resize + `create_output` headless parking and cleanup on crash.

---

## 7. Risks & Mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| **Private macOS APIs (`CGVirtualDisplay`, `SkyLight`) breaking on a future macOS release** | High | Load every class via `AnyClass::get` + `respondsToSelector:` and every symbol via `dlopen`/`dlsym` (zero link-time private deps). Automatically degrade to in-place `SCContentFilter(desktopIndependentWindow:)` + `FocusGuard` if `CGVirtualDisplay` is absent, and to HID `CGEventPost` (`capabilities.background_input: false`) if `SLEventPostToPid` is absent. |
| **Window stranded on virtual display after crash (macOS)** | High | Persist pre-stream frames in `<data_dir>/window-pane-restore.json` before moving; macOS destroys the virtual display on host death; both `t`'s live watchdog and next startup restore every surviving window's original frame via AX. |
| **Windows UIPI blocking elevated (Admin) windows & UAC Secure Desktop** | High | Preflight `GetTokenInformation(TokenIntegrityLevel)` on `window_open` and return an explicit actionable error for High-IL targets rather than black frames or silent dropped clicks. Monitor `WTS_SESSION_LOCK`/desktop switches to surface recoverable lock/UAC status and force IDR on unlock. Refuse Session 0 at `LocalHost` init. Document Phase 2 signed `Program Files` `uiAccess="true"` helper path. |
| **Windows `PostMessageW` failing on Chromium/Electron/UWP/games** | High | Classify incompatible window classes (`Chrome_WidgetWin_*`, `ApplicationFrameWindow`, `MozillaWindowClass`, Raw Input games), report `capabilities.background_input: false`, default those panes to `ControlMode::Hid` (`SendInput`), and display a clear read-only Take-control badge. |
| **Windows yellow WGC capture border** | Low–Medium | Probe `ApiInformation::IsPropertyPresent("IsBorderRequired")`, call `GraphicsCaptureAccess::RequestAccessAsync(Borderless)` and `SetIsBorderRequired(false)` best-effort; treat denial (Win10 2104 or locked-down policies without MSIX `graphicsCaptureWithoutBorder`) as non-fatal — the border is local-only and never appears in captured textures. |
| **Windows orphaned Virtual-Display-Driver monitor after crash** | Medium | Virtual display parking is strictly opt-in (`computer.windows_vdd: auto \| off`; `theuth` never installs a driver; in-place WGC already captures occluded windows). When VDD is activated, persist `vdd_activated: true` in `window-pane-restore.json` so graceful shutdown and startup crash sweep verify `GetWindowThreadProcessId(hwnd) == pid`, restore frames, and send `SETDISPLAYCOUNT 0` over `\\.\pipe\MTTVirtualDisplayPipe`. |
| **Windows DWM invisible border shrinking & multi-DPI drift** | Medium | Always run Per-Monitor V2 DPI awareness and compute `GetWindowRect - DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` dynamically before every `SetWindowPos`, plus post-move readback for exact letterbox/pointer alignment. |
| **Linux Wayland (and modern X11) lacking reliable background per-window input** | High | Explicitly modeled via `capabilities.background_input: false`, defaulting to HID (`XTest` on X11, `ConnectToEIS` → `reis` or wlroots virtual input on Wayland). Zero UX impact on remote/sandbox VM sessions; clear read-only `Seat cursor` / Take-control badge locally. Agents retain `agent-desktop-linux` (AT-SPI) for headless semantic actions. |
| **Linux GNOME Wayland blocking programmatic window listing & resize** | Medium | Expose `capabilities.resize: false` so the UI disables **"Sync size"** with an explanatory tooltip and letterboxes cleanly; offer **"Pick a window…"** (`wl-pick`) when `window_list` is empty. KDE uses KWin `/Scripting` and Sway/Hyprland use native IPC for full resize parity. |
| **Linux Wayland `restore_token` rotation / invalidation** | Medium | Portal `restore_token`s are single-use and tied to caller `.desktop` app-id + `(app_id, title)`. Atomically persist every rotated token immediately on `Start()` into `<data_dir>/window-portal-tokens.json` (`0600`), host the UDS driver inside `theuth-desktop` on Wayland desktops, and transparently reopen the portal picker if a stale token is rejected. |
| **System GStreamer absent in minimal Linux / headless `t` builds (and WebKitGTK decode plugins)** | Medium | Gate `gstreamer-rs` behind Cargo feature `linux-gst` (enabled in `crates/desktop`, optional in `t`) and compile `openh264` unconditionally on Linux so headless `t` and Debian+XFCE sandbox VMs always deliver low-bandwidth H.264 with zero external media deps. Recommend `gstreamer1.0-libav` + `gstreamer1.0-vaapi` in Linux packages; `probeCodecs()` falls back seamlessly to binary JPEG if unavailable. |
| **WebView `isSecureContext` / WebCodecs quirks (WKWebView, WebView2, WebKitGTK)** | Medium | Enforce IP-only (0 B-frames), `EnableLTR=false`, `hvc1.*` (never `hev1`), `optimizeForLatency: true`, and immediate `frame.close()`. Probe `isSecureContext && VideoDecoder.isConfigSupported` upfront across WKWebView, Edge WebView2 (HEVC requires HEVC Video Extensions), and WebKitGTK (requires ≥ 2.44 + GStreamer plugins), transparently degrading to binary JPEG if unsupported or if decode errors recur. |
| **macOS 15 monthly Screen Recording TCC re-prompt & dev ad-hoc signature desync** | Medium | Host the driver in the signed `theuth-desktop` `.app` bundle when running (`io.theuth.mac`). Surface clear actionable System Settings guidance when `CGPreflightScreenCaptureAccess` or `AXIsProcessTrusted` returns false; keep view-only streaming working when only Accessibility is missing. |
| **TCP WebSocket HoL blocking on lossy cellular WAN (Web SPA / Mode 4)** | Medium | Keep `MAX_QUEUED_FRAMES = 3` at the sender before Noise encryption, drop delta frames + step down active encoder bitrate + force IDR on recovery, and default remote clients to `1×` scale / 30 fps / `1440` max edge (with HEVC opt-in saving ~30–40% bitrate). Engine↔Engine mesh uses iroh QUIC 1-uni-stream-per-GOP with `reset()` to eliminate inter-GOP HoL natively. |
| **Multi-viewer resize ping-pong** | Low–Medium | Gate `ResizeObserver` on `isVisibleHost(el)` and `capabilities.resize`, default "Sync size" off on phone viewports, and only emit `window_resize` when the pane is visible and size changes by ≥4 px after a 150 ms settle. |
| **Wire ABI / exposure test regressions** | Low | Isolate all generated fixtures/bindings in Lane 7; `WindowViewOpened` uses strictly non-sensitive field names and never leaks loopback grants, portal tokens, or credentials. |

---

## 8. As built

Implemented across 7 builder lanes on `feat/window-pane` (2026-12-04). Notable deviations and integration notes relative to §§2–5:

- **Core contract & macOS / Desktop UDS (Lanes 1a, 1b — `20cbc1117`, `0c370a415`, `ac4e03f04`):**
  - Exported a late-bound `winstream::WindowBridgeSlot` for `runtime::Runtime::extension` so `crates/link` can look up the bridge registered during `ComputerPlugin` startup without a crate dependency cycle.
  - Added `winstream::macos::vdisplay::begin_shutdown()` invoked from `theuth-desktop`'s exit path (`RunEvent::Exit` / `quit::on_exit`) so virtual-display teardown runs inline instead of dispatching onto a stopping AppKit main run loop.
- **Windows 10/11 host (Lane 2 — `ad6cd7153`):**
  - Added an intermediate Media Foundation synchronous software MFT fallback tier (Microsoft H.264 Encoder) and stall-detection fallback between async hardware MFTs and optional `sw-openh264` / JPEG.
  - Declared minimal local `extern "system"` FFI bindings for `kernel32!ProcessIdToSessionId` and `wtsapi32!WTS{,Un}RegisterSessionNotification` instead of adding `Win32_System_RemoteDesktop` to `crates/winstream/Cargo.toml`.
- **Linux X11 + Wayland host (Lane 3 — `7c5388cf0`, `d008e6b16`):**
  - Implemented `xdg-desktop-portal` (`RemoteDesktop`, `ScreenCast`, `Request`, `Session`) directly over `zbus 5` rather than through `ashpd`, and did not need `gstreamer-allocators`. Lane 7 removed both unused dependencies from `crates/winstream/Cargo.toml` and resolved Linux-only warnings (`missing_docs` on `x11rb::atom_manager!` in `src/linux/x11/ewmh.rs` and unused `codec` when `linux-gst` is disabled in `src/linux/encoder.rs`).
- **Engine hub, `show_window` tool & `ScreensApi` RPCs (Lane 4 — `03e156dff`):**
  - Implemented `WindowHub`, `ShowWindowTool`, all 8 `window_*` RPCs, loopback WS single-use grant server, 3-frame bounded backpressure queue with bitrate step-down/IDR recovery, `WindowBridge`, and `computer::window_hub::window_alpn_handler()`. Lane 7 resolved clippy lints in `window_hub.rs` (`explicit_auto_deref`, `collapsible_if`, `result_large_err` on the `tokio_tungstenite::accept_hdr_async` callback, and `bool_assert_comparison`).
- **Mesh `ALPN_WINDOW`, Link Mode 4 & `rpc-compose` (Lane 5 — `745f01e8c`, `f65274263`, `1c890d480`):**
  - Added `replica::ALPN_WINDOW`, paired-peer-only `WindowGate` + `DialWindow` on `mesh::Mesh`, Noise Mode 4 `run_window` (and a standalone `link::conn::window_alpn_handler` exercised by `link` tests via `WindowBridgeSlot`), while `rpc-compose/src/acp.rs` wires `computer::window_hub::window_alpn_handler()` onto `Mesh` and `client_mirror.rs` republishes `ComputerWindowEvent`.
- **UI & generated wire bindings (Lanes 6, 7 — `84cee6bf3`..`4462812a9` + Lane 7):**
  - `components/window/wire.ts` retains the 32-byte binary frame codec and generic RPC helpers; once Lane 7 regenerated wire fixtures (`openrpc-v1.json`, `methods.json`, `wire_exposure.txt`) and TS bindings (`just ts-desktop`), `requirements.ts` (`windowRequirements`) and `App.tsx` (`on("computer.window-view-opened@1", "WindowViewOpened", ...)`) were updated from temporary casts to the generated typed bindings, with `rpc/topics.ts` admitting `computer.window-view-opened@1` automatically from generated `TOPICS`.
  - Cross-OS live runtime smoke tests on P50 (Windows) and Linux containers/VMs remain manual verification per §6.2; macOS host verification, wire snapshot/exposure tests, UI typecheck/build/unit suites, and Rust checks/tests/clippy passed in Lane 7.
