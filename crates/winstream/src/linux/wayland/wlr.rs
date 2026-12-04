//! Direct wlroots Wayland capture & virtual input backend (design 240 §2.0, §5):
//! - `ext-foreign-toplevel-list-v1` for programmatic window enumeration
//! - `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` (`wl_shm` memfd buffers) for
//!   zero-dialog per-window capture on Sway, Hyprland, and headless wlroots
//! - `zwlr_output_manager_v1` for output geometry/scale inspection
//! - `zwlr_virtual_pointer_v1` + `zwp_virtual_keyboard_v1` for direct HID input

use std::collections::HashMap;
use std::ffi::CString;
use std::io::Write as _;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_pointer::{Axis, ButtonState},
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options as CaptureOptions},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
use xkbcommon::xkb::{
    CONTEXT_NO_FLAGS, Context, KEYMAP_COMPILE_NO_FLAGS, KEYMAP_FORMAT_TEXT_V1, Keymap,
};

use crate::host::{
    HostError, HostPlatform, KeyModifiers, WindowId, WindowInfo, WindowInputEvent,
    WindowInputReply, check_input_allowed,
};
use crate::linux::encoder::{PixelFormat, RawFrame};
use crate::linux::x11::input::{
    EVDEV_KEY_LEFTALT, EVDEV_KEY_LEFTCTRL, EVDEV_KEY_LEFTMETA, EVDEV_KEY_LEFTSHIFT, XkbReverseMap,
    dom_code_to_evdev, mouse_button_to_evdev, parse_chord,
};

/// Result of probing wlroots direct Wayland protocol globals on the current display.
#[derive(Clone, Copy, Debug, Default)]
pub struct WlrSupport {
    /// Compositor advertises `ext_foreign_toplevel_list_v1`.
    pub has_toplevel_list: bool,
    /// Compositor advertises `ext_image_copy_capture_manager_v1` + `ext_foreign_toplevel_image_capture_source_manager_v1`.
    pub has_image_copy_capture: bool,
    /// Compositor advertises `zwlr_virtual_pointer_manager_v1`.
    pub has_virtual_pointer: bool,
    /// Compositor advertises `zwp_virtual_keyboard_manager_v1`.
    pub has_virtual_keyboard: bool,
    /// Compositor advertises `zwlr_output_manager_v1`.
    pub has_output_manager: bool,
}

impl WlrSupport {
    /// True when direct wlroots capture (without portal dialog) is available.
    #[must_use]
    pub const fn can_direct_capture(self) -> bool {
        self.has_toplevel_list && self.has_image_copy_capture
    }

    /// True when direct wlroots virtual pointer & keyboard input are available.
    #[must_use]
    pub const fn can_direct_input(self) -> bool {
        self.has_virtual_pointer || self.has_virtual_keyboard
    }
}

/// Probe advertised wlroots / `ext-*` globals on the active Wayland display.
#[must_use]
pub fn probe_wlr_support() -> WlrSupport {
    let Ok(conn) = Connection::connect_to_env() else {
        return WlrSupport::default();
    };
    let display = conn.display();
    let mut queue = conn.new_event_queue::<ProbeState>();
    let qh = queue.handle();
    let mut state = ProbeState::default();
    let _registry = display.get_registry(&qh, ());
    if queue.roundtrip(&mut state).is_err() {
        return WlrSupport::default();
    }
    state.support
}

#[derive(Default)]
struct ProbeState {
    support: WlrSupport,
    has_capture_mgr: bool,
    has_toplevel_src_mgr: bool,
}

impl Dispatch<WlRegistry, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _proxy: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            match interface.as_str() {
                "ext_foreign_toplevel_list_v1" => state.support.has_toplevel_list = true,
                "ext_image_copy_capture_manager_v1" => state.has_capture_mgr = true,
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.has_toplevel_src_mgr = true;
                }
                "zwlr_virtual_pointer_manager_v1" => state.support.has_virtual_pointer = true,
                "zwp_virtual_keyboard_manager_v1" => state.support.has_virtual_keyboard = true,
                "zwlr_output_manager_v1" => state.support.has_output_manager = true,
                _ => {}
            }
            state.support.has_image_copy_capture =
                state.has_capture_mgr && state.has_toplevel_src_mgr;
        }
    }
}

// ---------------------------------------------------------------------------
// Direct `ext-foreign-toplevel-list-v1` enumeration
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ToplevelEntry {
    identifier: String,
    title: String,
    app_id: String,
    closed: bool,
}

#[derive(Default)]
struct ListState {
    list_mgr: Option<ExtForeignToplevelListV1>,
    _output_mgr: Option<ZwlrOutputManagerV1>,
    handles: HashMap<wayland_client::backend::ObjectId, ToplevelEntry>,
    output_scale: f32,
}

impl Dispatch<WlRegistry, ()> for ListState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "ext_foreign_toplevel_list_v1" => {
                    state.list_mgr = Some(registry.bind::<ExtForeignToplevelListV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "zwlr_output_manager_v1" => {
                    state._output_mgr = Some(registry.bind::<ZwlrOutputManagerV1, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ListState {
    fn event(
        state: &mut Self,
        _proxy: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state
                .handles
                .insert(toplevel.id(), ToplevelEntry::default());
        }
    }

    event_created_child!(ListState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for ListState {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let entry = state.handles.entry(proxy.id()).or_default();
        match event {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => entry.title = title,
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => entry.app_id = app_id,
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                entry.identifier = identifier;
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => entry.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for ListState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrOutputManagerV1,
        _event: zwlr_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }

    event_created_child!(ListState, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for ListState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_output_head_v1::Event::Scale { scale } = event
            && scale > 0.0
            && state.output_scale <= 0.0
        {
            state.output_scale = scale as f32;
        }
    }

    event_created_child!(ListState, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for ListState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrOutputModeV1,
        _event: zwlr_output_mode_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

/// Enumerate top-level Wayland windows via `ext-foreign-toplevel-list-v1`.
pub fn list_toplevels(app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
    let conn = Connection::connect_to_env()
        .map_err(|e| HostError::Unavailable(format!("Wayland connect: {e}")))?;
    let display = conn.display();
    let mut queue = conn.new_event_queue::<ListState>();
    let qh = queue.handle();
    let mut state = ListState::default();
    let _reg = display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| HostError::Other(format!("Wayland registry roundtrip: {e}")))?;
    if state.list_mgr.is_none() {
        return Ok(Vec::new());
    }
    // Second roundtrip receives all initial toplevel handles and their title/app_id/identifier events.
    queue
        .roundtrip(&mut state)
        .map_err(|e| HostError::Other(format!("Wayland toplevel roundtrip: {e}")))?;
    if let Some(mgr) = state.list_mgr.take() {
        mgr.stop();
        mgr.destroy();
    }

    let scale = if state.output_scale > 0.0 {
        state.output_scale
    } else {
        1.0
    };
    let filter_lower = app_filter.map(str::to_ascii_lowercase);
    let mut out = Vec::new();
    for entry in state.handles.into_values() {
        if entry.closed || entry.identifier.is_empty() {
            continue;
        }
        let app = if entry.app_id.is_empty() {
            entry.title.clone()
        } else {
            entry.app_id.clone()
        };
        if let Some(ref f) = filter_lower
            && !app.to_ascii_lowercase().contains(f)
            && !entry.title.to_ascii_lowercase().contains(f)
        {
            continue;
        }
        // Sanitize identifier to characters allowed by `WindowId::Wayland`.
        let safe_id: String = entry
            .identifier
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        out.push(WindowInfo {
            window_id: WindowId::Wayland(safe_id),
            title: entry.title,
            app,
            pid: 0,
            bounds: None,
            focused: false,
            minimized: false,
            app_id: if entry.app_id.is_empty() {
                None
            } else {
                Some(entry.app_id)
            },
            display_id: None,
            scale,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Direct `ext-image-copy-capture-v1` per-toplevel capture thread
// ---------------------------------------------------------------------------

struct ShmFrameBuf {
    _fd: OwnedFd,
    pool: WlShmPool,
    buffer: WlBuffer,
    ptr: *mut u8,
    size: usize,
    width: u32,
    height: u32,
    format: ShmFormat,
}

impl ShmFrameBuf {
    fn create(
        shm: &WlShm,
        qh: &QueueHandle<CaptureState>,
        width: u32,
        height: u32,
        format: ShmFormat,
    ) -> Result<Self, HostError> {
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| HostError::Other("SHM stride overflow".to_owned()))?;
        let size = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| HostError::Other("SHM size overflow".to_owned()))?;
        let fd = create_memfd("theuth-wlr-frame", size)?;
        // SAFETY: mapping the freshly created memfd of `size` bytes.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED || ptr.is_null() {
            return Err(HostError::Io(std::io::Error::last_os_error()));
        }
        let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        Ok(Self {
            _fd: fd,
            pool,
            buffer,
            ptr: ptr.cast::<u8>(),
            size,
            width,
            height,
            format,
        })
    }

    fn copy_pixels(&self) -> Vec<u8> {
        // SAFETY: `self.ptr` points to `self.size` readable bytes.
        unsafe { std::slice::from_raw_parts(self.ptr, self.size).to_vec() }
    }
}

impl Drop for ShmFrameBuf {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        // SAFETY: matching `munmap` for the mapping created in `create`.
        unsafe {
            libc::munmap(self.ptr.cast::<libc::c_void>(), self.size);
        }
    }
}

#[derive(Default)]
struct CaptureState {
    shm: Option<WlShm>,
    _list_mgr: Option<ExtForeignToplevelListV1>,
    src_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
    cap_mgr: Option<ExtImageCopyCaptureManagerV1>,
    toplevels:
        HashMap<wayland_client::backend::ObjectId, (ExtForeignToplevelHandleV1, ToplevelEntry)>,
    buf_width: u32,
    buf_height: u32,
    shm_formats: Vec<ShmFormat>,
    constraints_ready: bool,
    stopped: bool,
    frame_ready: bool,
    frame_failed: bool,
}

impl Dispatch<WlRegistry, ()> for CaptureState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_shm" => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "ext_foreign_toplevel_list_v1" => {
                    state._list_mgr = Some(registry.bind::<ExtForeignToplevelListV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                    state.src_mgr = Some(
                        registry.bind::<ExtForeignToplevelImageCaptureSourceManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.cap_mgr = Some(registry.bind::<ExtImageCopyCaptureManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlShm, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wayland_client::protocol::wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShmPool, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlBuffer, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtImageCaptureSourceV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtImageCaptureSourceV1,
        _: wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureManagerV1,
        _: wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _proxy: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state
                .toplevels
                .insert(toplevel.id(), (toplevel, ToplevelEntry::default()));
        }
    }

    event_created_child!(CaptureState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let Some((_, entry)) = state.toplevels.get_mut(&proxy.id()) {
            match event {
                ext_foreign_toplevel_handle_v1::Event::Title { title } => entry.title = title,
                ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => entry.app_id = app_id,
                ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                    entry.identifier = identifier;
                }
                ext_foreign_toplevel_handle_v1::Event::Closed => entry.closed = true,
                _ => {}
            }
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _proxy: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.buf_width = width;
                state.buf_height = height;
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat { format } => {
                if let WEnum::Value(fmt) = format {
                    state.shm_formats.push(fmt);
                }
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                state.constraints_ready = true;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _proxy: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Ready => state.frame_ready = true,
            ext_image_copy_capture_frame_v1::Event::Failed { .. } => state.frame_failed = true,
            _ => {}
        }
    }
}

/// Active direct wlroots `ext-image-copy-capture-v1` capture thread.
pub struct WlrCapture {
    stop: Arc<AtomicBool>,
    /// Channel delivering captured [`RawFrame`]s.
    pub frames_rx: std_mpsc::Receiver<RawFrame>,
    thread: Option<JoinHandle<()>>,
}

impl WlrCapture {
    /// Start capturing a Wayland toplevel matching `target_id` (identifier or title/app match)
    /// via `ext-image-copy-capture-v1`.
    pub fn start(
        target_id: String,
        fallback_title: Option<String>,
        fps: u32,
    ) -> Result<(Self, u32, u32), HostError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let (frames_tx, frames_rx) = std_mpsc::sync_channel::<RawFrame>(2);
        let (init_tx, init_rx) = std_mpsc::channel::<Result<(u32, u32), HostError>>();

        let thread = thread::Builder::new()
            .name("winstream-wlr-cap".to_owned())
            .spawn(move || {
                run_wlr_capture(
                    &target_id,
                    fallback_title.as_deref(),
                    fps,
                    stop_worker,
                    frames_tx,
                    init_tx,
                );
            })
            .map_err(|e| HostError::Other(format!("spawn wlr capture thread: {e}")))?;

        match init_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok((w, h))) => Ok((
                Self {
                    stop,
                    frames_rx,
                    thread: Some(thread),
                },
                w,
                h,
            )),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(HostError::Unavailable(
                    "timed out initializing ext-image-copy-capture-v1".to_owned(),
                ))
            }
        }
    }

    /// Stop the wlroots capture thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WlrCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn choose_shm_format(formats: &[ShmFormat]) -> Option<(ShmFormat, PixelFormat)> {
    for &pref in &[
        ShmFormat::Xrgb8888,
        ShmFormat::Argb8888,
        ShmFormat::Xbgr8888,
        ShmFormat::Abgr8888,
    ] {
        if formats.contains(&pref) {
            let pf = match pref {
                ShmFormat::Xbgr8888 | ShmFormat::Abgr8888 => PixelFormat::Rgba,
                _ => PixelFormat::Bgra,
            };
            return Some((pref, pf));
        }
    }
    None
}

fn run_wlr_capture(
    target_id: &str,
    fallback_title: Option<&str>,
    fps: u32,
    stop: Arc<AtomicBool>,
    frames_tx: std_mpsc::SyncSender<RawFrame>,
    init_tx: std_mpsc::Sender<Result<(u32, u32), HostError>>,
) {
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            let _ = init_tx.send(Err(HostError::Unavailable(format!("Wayland connect: {e}"))));
            return;
        }
    };
    let display = conn.display();
    let mut queue = conn.new_event_queue::<CaptureState>();
    let qh = queue.handle();
    let mut state = CaptureState::default();
    let _reg = display.get_registry(&qh, ());
    if let Err(e) = queue.roundtrip(&mut state) {
        let _ = init_tx.send(Err(HostError::Other(format!("Wayland roundtrip: {e}"))));
        return;
    }
    if state.shm.is_none() || state.src_mgr.is_none() || state.cap_mgr.is_none() {
        let _ = init_tx.send(Err(HostError::Unavailable(
            "compositor lacks ext-image-copy-capture-v1 globals".to_owned(),
        )));
        return;
    }
    let _ = queue.roundtrip(&mut state);

    let chosen_handle = state
        .toplevels
        .values()
        .find(|(_, e)| !e.closed && e.identifier == target_id)
        .or_else(|| {
            fallback_title.and_then(|t| {
                state
                    .toplevels
                    .values()
                    .find(|(_, e)| !e.closed && !t.is_empty() && e.title == t)
            })
        })
        .map(|(h, _)| h.clone());

    let Some(handle) = chosen_handle else {
        let _ = init_tx.send(Err(HostError::WindowNotFound(format!(
            "Wayland toplevel wl-{target_id} not found"
        ))));
        return;
    };

    let src_mgr = state.src_mgr.as_ref().expect("checked");
    let cap_mgr = state.cap_mgr.as_ref().expect("checked");
    let source = src_mgr.create_source(&handle, &qh, ());
    let session = cap_mgr.create_session(&source, CaptureOptions::PaintCursors, &qh, ());
    if let Err(e) = queue.roundtrip(&mut state) {
        let _ = init_tx.send(Err(HostError::Other(format!(
            "ext-image-copy-capture constraints roundtrip: {e}"
        ))));
        session.destroy();
        source.destroy();
        return;
    }
    if state.stopped || !state.constraints_ready || state.buf_width == 0 || state.buf_height == 0 {
        let _ = init_tx.send(Err(HostError::Unavailable(
            "ext-image-copy-capture session reported zero dimensions".to_owned(),
        )));
        session.destroy();
        source.destroy();
        return;
    }
    let Some((shm_fmt, pixel_fmt)) = choose_shm_format(&state.shm_formats) else {
        let _ = init_tx.send(Err(HostError::Unavailable(
            "no compatible 32-bit wl_shm format advertised by ext-image-copy-capture".to_owned(),
        )));
        session.destroy();
        source.destroy();
        return;
    };

    let _ = init_tx.send(Ok((state.buf_width, state.buf_height)));

    let mut shm_buf: Option<ShmFrameBuf> = None;
    let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(fps.clamp(1, 120)));
    let start = Instant::now();

    while !stop.load(Ordering::Acquire) && !state.stopped {
        let tick = Instant::now();
        let w = state.buf_width;
        let h = state.buf_height;
        if w == 0 || h == 0 {
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        let needs_alloc = shm_buf
            .as_ref()
            .is_none_or(|b| b.width != w || b.height != h || b.format != shm_fmt);
        if needs_alloc {
            let shm = state.shm.as_ref().expect("checked");
            match ShmFrameBuf::create(shm, &qh, w, h, shm_fmt) {
                Ok(buf) => shm_buf = Some(buf),
                Err(e) => {
                    tracing::warn!(error = %e, "wlr SHM buffer alloc failed");
                    break;
                }
            }
        }

        let buf = shm_buf.as_ref().expect("allocated");
        state.frame_ready = false;
        state.frame_failed = false;

        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&buf.buffer);
        frame.damage_buffer(0, 0, w as i32, h as i32);
        frame.capture();

        while !state.frame_ready
            && !state.frame_failed
            && !state.stopped
            && !stop.load(Ordering::Acquire)
        {
            if queue.blocking_dispatch(&mut state).is_err() {
                state.stopped = true;
                break;
            }
        }
        frame.destroy();

        if state.frame_ready {
            let raw = RawFrame {
                width: w,
                height: h,
                stride: w * 4,
                format: pixel_fmt,
                data: buf.copy_pixels(),
                pts_us: start.elapsed().as_micros() as u64,
                logical_w: f64::from(w),
                logical_h: f64::from(h),
            };
            let _ = frames_tx.try_send(raw);
        }

        let elapsed = tick.elapsed();
        if elapsed < frame_interval {
            thread::sleep(frame_interval - elapsed);
        }
    }

    drop(shm_buf);
    session.destroy();
    source.destroy();
}

// ---------------------------------------------------------------------------
// Direct wlroots virtual pointer (`zwlr_virtual_pointer_v1`) + virtual keyboard (`zwp_virtual_keyboard_v1`)
// ---------------------------------------------------------------------------

enum WlrInputCmd {
    Event {
        event: WindowInputEvent,
        window_origin: (f64, f64),
        screen_extent: (u32, u32),
        reply: std_mpsc::Sender<Result<WindowInputReply, HostError>>,
    },
    Shutdown,
}

/// Direct wlroots virtual pointer + virtual keyboard input dispatcher.
pub struct WlrVirtualInput {
    cmd_tx: std_mpsc::Sender<WlrInputCmd>,
    thread: Option<JoinHandle<()>>,
}

impl WlrVirtualInput {
    /// Connect to Wayland and bind `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1`.
    pub fn connect() -> Result<Self, HostError> {
        let (cmd_tx, cmd_rx) = std_mpsc::channel::<WlrInputCmd>();
        let (init_tx, init_rx) = std_mpsc::channel::<Result<(), HostError>>();

        let thread = thread::Builder::new()
            .name("winstream-wlr-input".to_owned())
            .spawn(move || {
                run_wlr_input(cmd_rx, init_tx);
            })
            .map_err(|e| HostError::Other(format!("spawn wlr input thread: {e}")))?;

        match init_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(Self {
                cmd_tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = cmd_tx.send(WlrInputCmd::Shutdown);
                let _ = thread.join();
                Err(HostError::Unavailable(
                    "timed out binding wlroots virtual input".to_owned(),
                ))
            }
        }
    }

    /// Dispatch a [`WindowInputEvent`] through wlroots virtual pointer/keyboard protocols.
    pub fn send_input(
        &self,
        event: WindowInputEvent,
        window_origin: (f64, f64),
        screen_extent: (u32, u32),
    ) -> Result<WindowInputReply, HostError> {
        check_input_allowed(&event, HostPlatform::LinuxWayland)?;
        let (tx, rx) = std_mpsc::channel();
        self.cmd_tx
            .send(WlrInputCmd::Event {
                event,
                window_origin,
                screen_extent,
                reply: tx,
            })
            .map_err(|_| HostError::Unavailable("wlr virtual input thread stopped".to_owned()))?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| HostError::Unavailable("wlr virtual input timed out".to_owned()))?
    }

    /// Stop the virtual input thread.
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(WlrInputCmd::Shutdown);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WlrVirtualInput {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Default)]
struct InputBindState {
    seat: Option<WlSeat>,
    vptr_mgr: Option<ZwlrVirtualPointerManagerV1>,
    vkb_mgr: Option<ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<WlRegistry, ()> for InputBindState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.vptr_mgr = Some(registry.bind::<ZwlrVirtualPointerManagerV1, _, _>(
                        name,
                        version.min(2),
                        qh,
                        (),
                    ));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.vkb_mgr = Some(registry.bind::<ZwpVirtualKeyboardManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for InputBindState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for InputBindState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerManagerV1,
        _: wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrVirtualPointerV1, ()> for InputBindState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerV1,
        _: wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for InputBindState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpVirtualKeyboardV1, ()> for InputBindState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn run_wlr_input(
    cmd_rx: std_mpsc::Receiver<WlrInputCmd>,
    init_tx: std_mpsc::Sender<Result<(), HostError>>,
) {
    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            let _ = init_tx.send(Err(HostError::Unavailable(format!("Wayland connect: {e}"))));
            return;
        }
    };
    let display = conn.display();
    let mut queue = conn.new_event_queue::<InputBindState>();
    let qh = queue.handle();
    let mut state = InputBindState::default();
    let _reg = display.get_registry(&qh, ());
    if let Err(e) = queue.roundtrip(&mut state) {
        let _ = init_tx.send(Err(HostError::Other(format!("Wayland roundtrip: {e}"))));
        return;
    }

    let vptr = state
        .vptr_mgr
        .as_ref()
        .map(|mgr| mgr.create_virtual_pointer(state.seat.as_ref(), &qh, ()));
    let vkb = state
        .vkb_mgr
        .as_ref()
        .zip(state.seat.as_ref())
        .map(|(mgr, seat)| mgr.create_virtual_keyboard(seat, &qh, ()));

    if vptr.is_none() && vkb.is_none() {
        let _ = init_tx.send(Err(HostError::Unavailable(
            "compositor lacks zwlr_virtual_pointer_v1 and zwp_virtual_keyboard_v1".to_owned(),
        )));
        return;
    }

    // Upload a standard US evdev XKB keymap to the virtual keyboard if present.
    let xkb_ctx = Context::new(CONTEXT_NO_FLAGS);
    let keymap = Keymap::new_from_names(
        &xkb_ctx,
        "evdev",
        "",
        "us",
        "",
        None,
        KEYMAP_COMPILE_NO_FLAGS,
    );
    let xkb_map = keymap
        .as_ref()
        .map(XkbReverseMap::from_keymap)
        .unwrap_or_default();
    if let (Some(kb), Some(km)) = (&vkb, &keymap) {
        let mut km_str = km.get_as_string(KEYMAP_FORMAT_TEXT_V1);
        km_str.push('\0');
        if let Ok(fd) = create_memfd_with_bytes("theuth-wlr-keymap", km_str.as_bytes()) {
            kb.keymap(KEYMAP_FORMAT_TEXT_V1, fd.as_fd(), km_str.len() as u32);
        }
    }
    let _ = conn.flush();
    let _ = init_tx.send(Ok(()));

    let start = Instant::now();
    let mut active_mods: u32 = 0;

    let set_mods = |kb: &Option<ZwpVirtualKeyboardV1>, mods: KeyModifiers, slot: &mut u32| {
        let mut mask = 0u32;
        if mods.shift {
            mask |= 1 << 0; // Shift
        }
        if mods.ctrl {
            mask |= 1 << 2; // Control
        }
        if mods.alt {
            mask |= 1 << 3; // Mod1 / Alt
        }
        if mods.meta {
            mask |= 1 << 6; // Mod4 / Super
        }
        if mask != *slot {
            *slot = mask;
            if let Some(k) = kb {
                k.modifiers(mask, 0, 0, 0);
            }
        }
    };

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WlrInputCmd::Shutdown => break,
            WlrInputCmd::Event {
                event,
                window_origin,
                screen_extent,
                reply,
            } => {
                let ts = start.elapsed().as_millis() as u32;
                let (ext_w, ext_h) = (screen_extent.0.max(1), screen_extent.1.max(1));
                let abs_xy = |wx: f64, wy: f64| -> (u32, u32) {
                    let gx = (window_origin.0 + wx).round().clamp(0.0, f64::from(ext_w)) as u32;
                    let gy = (window_origin.1 + wy).round().clamp(0.0, f64::from(ext_h)) as u32;
                    (gx, gy)
                };

                match event {
                    WindowInputEvent::Move { x, y } => {
                        if let Some(p) = &vptr {
                            let (gx, gy) = abs_xy(x, y);
                            p.motion_absolute(ts, gx, gy, ext_w, ext_h);
                            p.frame();
                        }
                    }
                    WindowInputEvent::MouseDown {
                        x,
                        y,
                        button,
                        modifiers,
                        ..
                    } => {
                        set_mods(&vkb, modifiers, &mut active_mods);
                        if let Some(p) = &vptr {
                            let (gx, gy) = abs_xy(x, y);
                            p.motion_absolute(ts, gx, gy, ext_w, ext_h);
                            p.button(ts, mouse_button_to_evdev(button), ButtonState::Pressed);
                            p.frame();
                        }
                    }
                    WindowInputEvent::MouseUp {
                        x,
                        y,
                        button,
                        modifiers,
                        ..
                    } => {
                        set_mods(&vkb, modifiers, &mut active_mods);
                        if let Some(p) = &vptr {
                            let (gx, gy) = abs_xy(x, y);
                            p.motion_absolute(ts, gx, gy, ext_w, ext_h);
                            p.button(ts, mouse_button_to_evdev(button), ButtonState::Released);
                            p.frame();
                        }
                    }
                    WindowInputEvent::Scroll {
                        x,
                        y,
                        dx,
                        dy,
                        pixel_delta,
                        modifiers,
                    } => {
                        set_mods(&vkb, modifiers, &mut active_mods);
                        if let Some(p) = &vptr {
                            let (gx, gy) = abs_xy(x, y);
                            p.motion_absolute(ts, gx, gy, ext_w, ext_h);
                            if dy.abs() > f64::EPSILON {
                                if pixel_delta {
                                    p.axis(ts, Axis::VerticalScroll, dy);
                                } else {
                                    p.axis_discrete(
                                        ts,
                                        Axis::VerticalScroll,
                                        dy * 15.0,
                                        dy.round() as i32,
                                    );
                                }
                            }
                            if dx.abs() > f64::EPSILON {
                                if pixel_delta {
                                    p.axis(ts, Axis::HorizontalScroll, dx);
                                } else {
                                    p.axis_discrete(
                                        ts,
                                        Axis::HorizontalScroll,
                                        dx * 15.0,
                                        dx.round() as i32,
                                    );
                                }
                            }
                            p.frame();
                        }
                    }
                    WindowInputEvent::KeyDown {
                        dom_code,
                        text,
                        modifiers,
                        ..
                    } => {
                        set_mods(&vkb, modifiers, &mut active_mods);
                        if let Some(kb) = &vkb {
                            if let Some(evdev) = dom_code_to_evdev(&dom_code) {
                                kb.key(ts, evdev, 1);
                            } else if let Some(txt) = text {
                                type_text_vkb(kb, &xkb_map, ts, &txt);
                            }
                        }
                    }
                    WindowInputEvent::KeyUp {
                        dom_code,
                        modifiers,
                    } => {
                        set_mods(&vkb, modifiers, &mut active_mods);
                        if let (Some(kb), Some(evdev)) = (&vkb, dom_code_to_evdev(&dom_code)) {
                            kb.key(ts, evdev, 0);
                        }
                    }
                    WindowInputEvent::TypeText { text } => {
                        if let Some(kb) = &vkb {
                            type_text_vkb(kb, &xkb_map, ts, &text);
                        }
                    }
                    WindowInputEvent::Chord { chord } => {
                        if let (Some(kb), Some((mods, key_tok))) = (&vkb, parse_chord(&chord))
                            && let Some((evdev, needs_shift)) = xkb_map.lookup_chord_key(&key_tok)
                        {
                            let mut effective = mods;
                            if needs_shift {
                                effective.shift = true;
                            }
                            let mod_keys = [
                                (effective.ctrl, EVDEV_KEY_LEFTCTRL),
                                (effective.alt, EVDEV_KEY_LEFTALT),
                                (effective.meta, EVDEV_KEY_LEFTMETA),
                                (effective.shift, EVDEV_KEY_LEFTSHIFT),
                            ];
                            for &(on, code) in &mod_keys {
                                if on {
                                    kb.key(ts, code, 1);
                                }
                            }
                            set_mods(&vkb, effective, &mut active_mods);
                            kb.key(ts, evdev, 1);
                            kb.key(ts, evdev, 0);
                            set_mods(&vkb, KeyModifiers::default(), &mut active_mods);
                            for &(on, code) in mod_keys.iter().rev() {
                                if on {
                                    kb.key(ts, code, 0);
                                }
                            }
                        }
                    }
                }
                let _ = conn.flush();
                let _ = reply.send(Ok(WindowInputReply {
                    ok: true,
                    occluded_by_self: None,
                }));
            }
        }
    }

    if let Some(p) = vptr {
        p.destroy();
    }
    if let Some(k) = vkb {
        k.destroy();
    }
    let _ = conn.flush();
}

fn type_text_vkb(kb: &ZwpVirtualKeyboardV1, xkb_map: &XkbReverseMap, ts: u32, text: &str) {
    for ch in text.chars() {
        let Some((evdev, needs_shift)) = xkb_map.lookup_char(ch) else {
            continue;
        };
        if needs_shift {
            kb.key(ts, EVDEV_KEY_LEFTSHIFT, 1);
            kb.modifiers(1, 0, 0, 0);
        }
        kb.key(ts, evdev, 1);
        kb.key(ts, evdev, 0);
        if needs_shift {
            kb.modifiers(0, 0, 0, 0);
            kb.key(ts, EVDEV_KEY_LEFTSHIFT, 0);
        }
    }
}

fn create_memfd(name: &str, size: usize) -> Result<OwnedFd, HostError> {
    let cname = CString::new(name).unwrap_or_else(|_| CString::new("theuth").expect("valid"));
    // SAFETY: `memfd_create` creates an anonymous RAM-backed file descriptor.
    let raw = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(HostError::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: `raw` is a newly created valid file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: resizing the anonymous memfd.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } < 0 {
        return Err(HostError::Io(std::io::Error::last_os_error()));
    }
    Ok(fd)
}

fn create_memfd_with_bytes(name: &str, bytes: &[u8]) -> Result<OwnedFd, HostError> {
    let fd = create_memfd(name, bytes.len())?;
    let dup = fd.try_clone().map_err(HostError::Io)?;
    let mut file = std::fs::File::from(dup);
    file.write_all(bytes).map_err(HostError::Io)?;
    Ok(fd)
}
