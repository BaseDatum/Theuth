//! On-demand macOS `CGVirtualDisplay` manager (design 240 §2.1, §5).
//!
//! Resolves every private Objective-C class (`CGVirtualDisplayDescriptor`,
//! `CGVirtualDisplayMode`, `CGVirtualDisplaySettings`, `CGVirtualDisplay`, and
//! `SLWindowMirroringManager`) dynamically at runtime via `AnyClass::get` and
//! `respondsToSelector:` with zero link-time private dependencies. If any symbol
//! is absent or creation fails, returns [`VDisplayError::Unavailable`] so the
//! macOS host degrades seamlessly to in-place streaming.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_core_foundation::{CFRunLoop, CGPoint, CGRect, CGSize, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGBeginDisplayConfiguration, CGCancelDisplayConfiguration, CGCompleteDisplayConfiguration,
    CGConfigureDisplayMirrorOfDisplay, CGConfigureDisplayOrigin, CGConfigureOption,
    CGDirectDisplayID, CGDisplayBounds, CGDisplayConfigRef, CGDisplayIsInMirrorSet, CGError,
    CGGetActiveDisplayList, CGMainDisplayID, kCGNullDirectDisplay,
};
use objc2_foundation::{NSArray, NSString};

/// Default generous virtual display logical width in points.
pub const DEFAULT_VDISP_LOGICAL_W: u32 = 3840;
/// Default generous virtual display logical height in points.
pub const DEFAULT_VDISP_LOGICAL_H: u32 = 2160;
/// Maximum logical width we will attempt to expand the virtual display to.
const MAX_VDISP_LOGICAL_W: u32 = 5120;
/// Maximum logical height we will attempt to expand the virtual display to.
const MAX_VDISP_LOGICAL_H: u32 = 2880;
/// Default refresh rate in Hz.
const DEFAULT_REFRESH_HZ: f64 = 60.0;
/// How long to wait for WindowServer to report the newly created display active.
const ONLINE_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
const ONLINE_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long to wait inside [`VirtualDisplay::destroy`] for WindowServer and the
/// in-process CoreGraphics display table to unregister the destroyed virtual display.
const DESTROY_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const DESTROY_SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
const DESTROY_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Error returned when virtual display creation or reconfiguration fails.
#[derive(Debug, thiserror::Error)]
pub enum VDisplayError {
    /// Private `CGVirtualDisplay` classes or selectors are unavailable on this OS build.
    #[error("CGVirtualDisplay unavailable: {0}")]
    Unavailable(String),
    /// Display configuration failed after creation.
    #[error("virtual display configuration failed: {0}")]
    Configure(String),
}

/// Callback type for dispatching work onto the host's AppKit main thread
/// (registered by `theuth-desktop` via `app.run_on_main_thread`).
pub type MainThreadRunner = Box<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

static MAIN_THREAD_RUNNER: OnceLock<MainThreadRunner> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Mark that the hosting application's main run loop is shutting down (`RunEvent::Exit`)
/// so virtual display teardown executes directly instead of dispatching back to a blocked
/// AppKit main thread.
pub fn begin_shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
}

/// Register a host main-thread executor (e.g. Tauri's `AppHandle::run_on_main_thread`)
/// so `CGVirtualDisplay` creation and settings updates execute on the AppKit main thread.
///
/// If never registered (e.g. headless `t` daemon), `vdisplay` automatically spawns a
/// dedicated `CFRunLoop` worker thread.
pub fn register_main_thread_executor(runner: MainThreadRunner) {
    let _ = MAIN_THREAD_RUNNER.set(runner);
}

/// Dedicated `CFRunLoop` worker used when no AppKit main-thread executor is registered
/// (headless `t --serve` or unit tests).
struct RunLoopWorker {
    tx: mpsc::Sender<Box<dyn FnOnce() + Send>>,
}

impl RunLoopWorker {
    fn spawn() -> Result<Self, VDisplayError> {
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        thread::Builder::new()
            .name("winstream-vdisplay-rl".to_owned())
            .spawn(move || {
                loop {
                    let mut disconnected = false;
                    loop {
                        match rx.try_recv() {
                            Ok(job) => autoreleasepool(|_| job()),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
                    if disconnected {
                        break;
                    }
                    // Pump the thread's CFRunLoop briefly so WindowServer / GCD callbacks
                    // attached to this thread's run loop are serviced.
                    autoreleasepool(|_| {
                        // SAFETY: `kCFRunLoopDefaultMode` is a valid CFRunLoopMode constant.
                        unsafe {
                            let mode = kCFRunLoopDefaultMode;
                            CFRunLoop::run_in_mode(mode, 0.02, true);
                        }
                    });
                    match rx.recv_timeout(Duration::from_millis(15)) {
                        Ok(job) => autoreleasepool(|_| job()),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|e| {
                VDisplayError::Unavailable(format!(
                    "failed to spawn winstream-vdisplay-rl thread: {e}"
                ))
            })?;
        Ok(Self { tx })
    }

    fn global() -> Result<&'static Self, VDisplayError> {
        static WORKER: OnceLock<Result<RunLoopWorker, String>> = OnceLock::new();
        WORKER
            .get_or_init(|| Self::spawn().map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| VDisplayError::Unavailable(e.clone()))
    }

    fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, VDisplayError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Box::new(move || {
                let _ = reply_tx.send(f());
            }))
            .map_err(|_| {
                VDisplayError::Unavailable("winstream-vdisplay-rl worker channel closed".to_owned())
            })?;
        reply_rx.recv().map_err(|_| {
            VDisplayError::Unavailable(
                "winstream-vdisplay-rl worker exited without replying".to_owned(),
            )
        })
    }
}

fn run_with_runner<T: Send + 'static>(
    runner: &MainThreadRunner,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, VDisplayError> {
    let (tx, rx) = mpsc::sync_channel(1);
    runner(Box::new(move || {
        autoreleasepool(|_| {
            let _ = tx.send(f());
        });
    }));
    rx.recv().map_err(|_| {
        VDisplayError::Unavailable(
            "main-thread virtual display task dropped without replying".to_owned(),
        )
    })
}

/// Execute `f` on the AppKit main thread if an executor was registered (or directly if we
/// are already on the main thread), otherwise on the dedicated `CFRunLoop` worker thread.
fn run_on_display_thread<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, VDisplayError> {
    if MainThreadMarker::new().is_some() || SHUTTING_DOWN.load(Ordering::SeqCst) {
        return Ok(autoreleasepool(|_| f()));
    }
    if let Some(runner) = MAIN_THREAD_RUNNER.get() {
        return run_with_runner(runner, f);
    }
    RunLoopWorker::global()?.run(f)
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
}

/// Owned serial libdispatch queue passed to `CGVirtualDisplayDescriptor.dispatchQueue`.
struct SerialQueue(*mut c_void);

// SAFETY: libdispatch queues are thread-safe reference-counted objects.
unsafe impl Send for SerialQueue {}
unsafe impl Sync for SerialQueue {}

impl SerialQueue {
    fn new(label: &CStr) -> Option<Self> {
        // SAFETY: `label` is a valid NUL-terminated C string; null attr = serial queue.
        let ptr = unsafe { dispatch_queue_create(label.as_ptr(), ptr::null()) };
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for SerialQueue {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was created by `dispatch_queue_create`.
            unsafe { dispatch_release(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}

/// Sendable wrapper for a retained `CGVirtualDisplay` Objective-C object.
///
/// Always releases the underlying object inside an `autoreleasepool` so any
/// autoreleased temporaries allocated inside `-[CGVirtualDisplay dealloc]` are
/// drained immediately regardless of which thread drops it.
struct SendObj(Option<Retained<AnyObject>>);

impl SendObj {
    fn new(obj: Retained<AnyObject>) -> Self {
        Self(Some(obj))
    }

    fn as_ref(&self) -> &AnyObject {
        self.0.as_deref().expect("SendObj accessed after drop")
    }

    fn clone_retained(&self) -> Self {
        Self(Some(
            self.0.as_ref().expect("SendObj cloned after drop").clone(),
        ))
    }
}

impl Drop for SendObj {
    fn drop(&mut self) {
        if let Some(obj) = self.0.take() {
            autoreleasepool(|_| {
                drop(obj);
            });
        }
    }
}

// SAFETY: `CGVirtualDisplay` is only mutated via `run_on_display_thread`, and releasing
// an ObjC object is thread-safe (we also drop it on the display thread).
unsafe impl Send for SendObj {}

/// Snapshot of the active virtual display geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VirtualDisplayInfo {
    /// `CGDirectDisplayID` assigned by WindowServer.
    pub display_id: CGDirectDisplayID,
    /// Global logical origin X (placed diagonally beyond physical monitors).
    pub origin_x: f64,
    /// Global logical origin Y (placed diagonally beyond physical monitors).
    pub origin_y: f64,
    /// Logical width in points.
    pub logical_w: f64,
    /// Logical height in points.
    pub logical_h: f64,
    /// Backing scale factor (`2.0` for HiDPI, `1.0` otherwise).
    pub scale: f32,
}

impl VirtualDisplayInfo {
    /// Convert this virtual display's global logical frame into a [`crate::host::WindowBounds`].
    #[must_use]
    pub const fn as_window_bounds(&self) -> crate::host::WindowBounds {
        crate::host::WindowBounds {
            x: self.origin_x,
            y: self.origin_y,
            width: self.logical_w,
            height: self.logical_h,
        }
    }
}

/// Live on-demand macOS `CGVirtualDisplay`.
///
/// Dropping this handle releases the `CGVirtualDisplay` on the display thread,
/// causing WindowServer to remove the virtual monitor immediately.
pub struct VirtualDisplay {
    obj: Mutex<Option<SendObj>>,
    queue: Mutex<Option<SerialQueue>>,
    info: Mutex<VirtualDisplayInfo>,
    orig_main_display: CGDirectDisplayID,
    hi_dpi: AtomicBool,
}

impl VirtualDisplay {
    /// Probe whether the private `CGVirtualDisplay` runtime classes exist on this macOS build.
    #[must_use]
    pub fn classes_available() -> bool {
        AnyClass::get(c"CGVirtualDisplayDescriptor").is_some()
            && AnyClass::get(c"CGVirtualDisplayMode").is_some()
            && AnyClass::get(c"CGVirtualDisplaySettings").is_some()
            && AnyClass::get(c"CGVirtualDisplay").is_some()
    }

    /// Create a new virtual display positioned diagonally past the main/active displays,
    /// keeping the user's primary display as `CGMainDisplayID()`.
    pub fn create() -> Result<Self, VDisplayError> {
        if !Self::classes_available() {
            return Err(VDisplayError::Unavailable(
                "CGVirtualDisplay private classes not present in CoreGraphics".to_owned(),
            ));
        }

        // Pull fresh display topology from WindowServer before querying active displays
        // (essential in headless `t` where no main-thread AppKit CFRunLoop drains
        // SkyLight display-reconfiguration notifications).
        refresh_cg_display_table();

        let orig_main = CGMainDisplayID();
        if orig_main == 0 {
            return Err(VDisplayError::Unavailable(
                "CGMainDisplayID returned 0 (no active WindowServer session)".to_owned(),
            ));
        }
        let (diag_x, diag_y) = compute_diagonal_origin(orig_main);

        let queue = SerialQueue::new(c"io.theuth.winstream.vdisplay").ok_or_else(|| {
            VDisplayError::Unavailable("dispatch_queue_create returned null".to_owned())
        })?;
        let queue_ptr = queue.as_ptr() as usize;

        let created = run_on_display_thread(move || create_on_thread(queue_ptr))??;
        let (obj, display_id, logical_w, logical_h, is_hidpi) = created;

        // Wait for WindowServer and CoreGraphics' in-process display table to include
        // `display_id` in `CGGetActiveDisplayList`. Do NOT rely on `CGDisplayIsOnline`
        // alone: for an unregistered display ID, CoreGraphics returns `0xffffffff` which
        // converts to `true` as `bool`, skipping the wait and causing `CGConfigureDisplayOrigin`
        // to fail with `kCGErrorIllegalArgument` (1001).
        let deadline = Instant::now() + ONLINE_WAIT_TIMEOUT;
        while !active_display_list_contains(display_id) {
            refresh_cg_display_table();
            if active_display_list_contains(display_id) || Instant::now() >= deadline {
                break;
            }
            thread::sleep(ONLINE_POLL_INTERVAL);
        }

        // Best-effort probe of `-[SLWindowMirroringManager extend:]` to ensure extended desktop
        // rather than mirrored output when available on this macOS version.
        probe_mirroring_manager_extend(display_id);

        // Place diagonally at `(diag_x, diag_y)` while keeping `orig_main` at `(0, 0)`.
        if let Err(err) = configure_diagonal_and_keep_main(display_id, orig_main, diag_x, diag_y) {
            let _ = run_on_display_thread(move || {
                drop(obj);
            });
            drop(queue);
            let _ = wait_until_display_gone(
                DESTROY_SHUTDOWN_WAIT_TIMEOUT,
                DESTROY_POLL_INTERVAL,
                || active_display_list_contains(display_id),
                refresh_cg_display_table,
            );
            return Err(err);
        }

        let bounds = CGDisplayBounds(display_id);
        let actual_w = if bounds.size.width > 1.0 {
            bounds.size.width
        } else {
            f64::from(logical_w)
        };
        let actual_h = if bounds.size.height > 1.0 {
            bounds.size.height
        } else {
            f64::from(logical_h)
        };
        let actual_x = bounds.origin.x;
        let actual_y = bounds.origin.y;

        let info = VirtualDisplayInfo {
            display_id,
            origin_x: actual_x,
            origin_y: actual_y,
            logical_w: actual_w,
            logical_h: actual_h,
            scale: if is_hidpi { 2.0 } else { 1.0 },
        };
        tracing::info!(
            display_id,
            origin_x = info.origin_x,
            origin_y = info.origin_y,
            logical_w = info.logical_w,
            logical_h = info.logical_h,
            scale = info.scale,
            "created macOS CGVirtualDisplay"
        );

        Ok(Self {
            obj: Mutex::new(Some(obj)),
            queue: Mutex::new(Some(queue)),
            info: Mutex::new(info),
            orig_main_display: orig_main,
            hi_dpi: AtomicBool::new(is_hidpi),
        })
    }

    /// Current geometry and scale of this virtual display.
    #[must_use]
    pub fn info(&self) -> VirtualDisplayInfo {
        let mut info = *self.info.lock().unwrap_or_else(|e| e.into_inner());
        let bounds = CGDisplayBounds(info.display_id);
        if bounds.size.width > 1.0 && bounds.size.height > 1.0 {
            info.origin_x = bounds.origin.x;
            info.origin_y = bounds.origin.y;
            info.logical_w = bounds.size.width;
            info.logical_h = bounds.size.height;
        }
        info
    }

    /// `CGDirectDisplayID` of this virtual display.
    #[must_use]
    pub fn display_id(&self) -> CGDirectDisplayID {
        self.info
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .display_id
    }

    /// Dynamically expand the virtual display via `applySettings:` if a window resize
    /// exceeds its current logical dimensions.
    pub fn ensure_size(&self, min_w: f64, min_h: f64) -> Result<VirtualDisplayInfo, VDisplayError> {
        let cur = self.info();
        if min_w <= cur.logical_w && min_h <= cur.logical_h {
            return Ok(cur);
        }

        let target_w = (min_w.ceil() as u32)
            .max(cur.logical_w as u32)
            .min(MAX_VDISP_LOGICAL_W);
        let target_h = (min_h.ceil() as u32)
            .max(cur.logical_h as u32)
            .min(MAX_VDISP_LOGICAL_H);
        let want_hidpi = self.hi_dpi.load(Ordering::Relaxed);

        // Clone a retained reference under the lock so concurrent `destroy()` cannot
        // release `CGVirtualDisplay` while `apply_display_settings` is queued/running.
        let display_obj = {
            let guard = self.obj.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref send_obj) = *guard else {
                return Err(VDisplayError::Unavailable(
                    "virtual display already destroyed".to_owned(),
                ));
            };
            send_obj.clone_retained()
        };

        let applied = run_on_display_thread(move || {
            let res = apply_display_settings(display_obj.as_ref(), target_w, target_h, want_hidpi);
            drop(display_obj);
            res
        })??;

        if !applied {
            return Ok(self.info());
        }

        // Re-verify diagonal placement & main display invariant after mode switch.
        let (diag_x, diag_y) =
            compute_diagonal_origin_excluding(self.orig_main_display, cur.display_id);
        let _ = configure_diagonal_and_keep_main(
            cur.display_id,
            self.orig_main_display,
            diag_x,
            diag_y,
        );

        let bounds = CGDisplayBounds(cur.display_id);
        let mut guard = self.info.lock().unwrap_or_else(|e| e.into_inner());
        if bounds.size.width > 1.0 && bounds.size.height > 1.0 {
            guard.origin_x = bounds.origin.x;
            guard.origin_y = bounds.origin.y;
            guard.logical_w = bounds.size.width;
            guard.logical_h = bounds.size.height;
        } else {
            guard.logical_w = f64::from(target_w);
            guard.logical_h = f64::from(target_h);
        }
        Ok(*guard)
    }

    /// Explicitly tear down the virtual display now and wait for WindowServer and the
    /// in-process CoreGraphics display table to unregister it.
    pub fn destroy(&self) {
        let taken = self.obj.lock().unwrap_or_else(|e| e.into_inner()).take();
        let taken_queue = self.queue.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(obj) = taken {
            let display_id = self.display_id();
            if let Err(e) = run_on_display_thread(move || {
                drop(obj);
            }) {
                tracing::warn!(
                    display_id,
                    error = %e,
                    "failed to destroy CGVirtualDisplay on display thread; dropped on caller thread"
                );
            }
            drop(taken_queue);

            let wait_timeout = if SHUTTING_DOWN.load(Ordering::SeqCst) {
                DESTROY_SHUTDOWN_WAIT_TIMEOUT
            } else {
                DESTROY_WAIT_TIMEOUT
            };
            match wait_until_display_gone(
                wait_timeout,
                DESTROY_POLL_INTERVAL,
                || active_display_list_contains(display_id),
                refresh_cg_display_table,
            ) {
                Some(elapsed) => {
                    tracing::info!(
                        display_id,
                        elapsed_ms = elapsed.as_millis() as u64,
                        "destroyed macOS CGVirtualDisplay"
                    );
                }
                None => {
                    tracing::warn!(
                        display_id,
                        timeout_ms = wait_timeout.as_millis() as u64,
                        "CGVirtualDisplay released but still listed in CGGetActiveDisplayList after timeout"
                    );
                }
            }
        } else {
            drop(taken_queue);
        }
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn check_selector(obj: &AnyObject, selector: Sel, name: &str) -> Result<(), VDisplayError> {
    // SAFETY: `respondsToSelector:` is an NSObject method present on every Objective-C object.
    let ok: Bool = unsafe { msg_send![obj, respondsToSelector: selector] };
    if ok.as_bool() {
        Ok(())
    } else {
        Err(VDisplayError::Unavailable(format!(
            "missing selector {name}"
        )))
    }
}

fn create_on_thread(
    queue_ptr: usize,
) -> Result<(SendObj, CGDirectDisplayID, u32, u32, bool), VDisplayError> {
    let desc_cls = AnyClass::get(c"CGVirtualDisplayDescriptor").ok_or_else(|| {
        VDisplayError::Unavailable("missing CGVirtualDisplayDescriptor".to_owned())
    })?;
    let disp_cls = AnyClass::get(c"CGVirtualDisplay")
        .ok_or_else(|| VDisplayError::Unavailable("missing CGVirtualDisplay".to_owned()))?;

    // Try high-capacity 7680x4320 backing (3840x2160 @ 2x HiDPI) first, then fall back
    // to 3840x2160 backing (1920x1080 @ 2x HiDPI, or 3840x2160 @ 1x).
    let profiles: [(u32, u32, u32, u32, bool); 3] = [
        (
            DEFAULT_VDISP_LOGICAL_W * 2,
            DEFAULT_VDISP_LOGICAL_H * 2,
            DEFAULT_VDISP_LOGICAL_W,
            DEFAULT_VDISP_LOGICAL_H,
            true,
        ),
        (3840, 2160, 1920, 1080, true),
        (
            DEFAULT_VDISP_LOGICAL_W,
            DEFAULT_VDISP_LOGICAL_H,
            DEFAULT_VDISP_LOGICAL_W,
            DEFAULT_VDISP_LOGICAL_H,
            false,
        ),
    ];

    let mut last_err = "no compatible virtual display profile succeeded".to_owned();

    for (max_px_w, max_px_h, mode_w, mode_h, hidpi) in profiles {
        // SAFETY: `CGVirtualDisplayDescriptor` is a runtime-checked ObjC class inheriting NSObject.
        let desc: Option<Retained<AnyObject>> = unsafe {
            let raw: *mut AnyObject = msg_send![desc_cls, alloc];
            if raw.is_null() {
                None
            } else {
                let init: *mut AnyObject = msg_send![raw, init];
                Retained::from_raw(init)
            }
        };
        let Some(desc) = desc else {
            return Err(VDisplayError::Unavailable(
                "CGVirtualDisplayDescriptor alloc/init returned nil".to_owned(),
            ));
        };

        check_selector(&desc, sel!(setName:), "setName:")?;
        check_selector(&desc, sel!(setMaxPixelsWide:), "setMaxPixelsWide:")?;
        check_selector(&desc, sel!(setMaxPixelsHigh:), "setMaxPixelsHigh:")?;
        check_selector(&desc, sel!(setSizeInMillimeters:), "setSizeInMillimeters:")?;

        let name = NSString::from_str("Theuth Window Pane");
        // SAFETY: Selectors verified above with `respondsToSelector:`.
        // Verified against CoreGraphics runtime encodings:
        // - `setMaxPixelsWide:` / `setMaxPixelsHigh:` -> `v20@0:8I16` (`u32`)
        // - `setQueue:` / `setDispatchQueue:` -> `v24@0:8@16` (`*mut AnyObject`, dispatch_queue_t)
        unsafe {
            let () = msg_send![&*desc, setName: &*name];
            let () = msg_send![&*desc, setMaxPixelsWide: max_px_w];
            let () = msg_send![&*desc, setMaxPixelsHigh: max_px_h];
            // ~27-inch physical dimensions so macOS picks crisp HiDPI scaling.
            let () = msg_send![&*desc, setSizeInMillimeters: CGSize::new(600.0, 338.0)];

            if queue_ptr != 0 {
                let has_queue: Bool = msg_send![&*desc, respondsToSelector: sel!(setQueue:)];
                if has_queue.as_bool() {
                    let () = msg_send![&*desc, setQueue: queue_ptr as *mut AnyObject];
                } else {
                    let has_dq: Bool =
                        msg_send![&*desc, respondsToSelector: sel!(setDispatchQueue:)];
                    if has_dq.as_bool() {
                        let () = msg_send![&*desc, setDispatchQueue: queue_ptr as *mut AnyObject];
                    }
                }
            }
            let has_vendor: Bool = msg_send![&*desc, respondsToSelector: sel!(setVendorID:)];
            if has_vendor.as_bool() {
                let () = msg_send![&*desc, setVendorID: 0x5448u32];
            }
            let has_product: Bool = msg_send![&*desc, respondsToSelector: sel!(setProductID:)];
            if has_product.as_bool() {
                let () = msg_send![&*desc, setProductID: 0x0240u32];
            }
            let has_serial: Bool = msg_send![&*desc, respondsToSelector: sel!(setSerialNum:)];
            if has_serial.as_bool() {
                let () = msg_send![&*desc, setSerialNum: 0x0001u32];
            }
            // Standard sRGB chromaticity coordinates (same values Apple & DeskPad use).
            let has_wp: Bool = msg_send![&*desc, respondsToSelector: sel!(setWhitePoint:)];
            if has_wp.as_bool() {
                let () = msg_send![&*desc, setWhitePoint: CGPoint::new(0.3127, 0.3290)];
                let () = msg_send![&*desc, setRedPrimary: CGPoint::new(0.6400, 0.3300)];
                let () = msg_send![&*desc, setGreenPrimary: CGPoint::new(0.3000, 0.6000)];
                let () = msg_send![&*desc, setBluePrimary: CGPoint::new(0.1500, 0.0600)];
            }
        }

        // SAFETY: `CGVirtualDisplay` is verified via `AnyClass::get`.
        let disp: Option<Retained<AnyObject>> = unsafe {
            let raw: *mut AnyObject = msg_send![disp_cls, alloc];
            if raw.is_null() {
                None
            } else {
                let has_init: Bool = msg_send![raw, respondsToSelector: sel!(initWithDescriptor:)];
                if !has_init.as_bool() {
                    let () = msg_send![raw, release];
                    return Err(VDisplayError::Unavailable(
                        "CGVirtualDisplay missing initWithDescriptor:".to_owned(),
                    ));
                }
                let init: *mut AnyObject = msg_send![raw, initWithDescriptor: &*desc];
                Retained::from_raw(init)
            }
        };

        let Some(disp) = disp else {
            last_err = format!(
                "CGVirtualDisplay initWithDescriptor returned nil for {max_px_w}x{max_px_h}"
            );
            continue;
        };

        check_selector(&disp, sel!(displayID), "displayID")?;
        check_selector(&disp, sel!(applySettings:), "applySettings:")?;

        match apply_display_settings(&disp, mode_w, mode_h, hidpi) {
            Ok(true) => {
                // SAFETY: `displayID` selector verified above.
                let display_id: CGDirectDisplayID = unsafe { msg_send![&*disp, displayID] };
                if display_id != 0 {
                    return Ok((SendObj::new(disp), display_id, mode_w, mode_h, hidpi));
                }
                last_err = format!("CGVirtualDisplay.displayID returned 0 for {mode_w}x{mode_h}");
            }
            Ok(false) => {
                last_err = format!("applySettings returned NO for {mode_w}x{mode_h} hidpi={hidpi}");
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    Err(VDisplayError::Unavailable(last_err))
}

fn apply_display_settings(
    display_obj: &AnyObject,
    primary_w: u32,
    primary_h: u32,
    hidpi: bool,
) -> Result<bool, VDisplayError> {
    let mode_cls = AnyClass::get(c"CGVirtualDisplayMode")
        .ok_or_else(|| VDisplayError::Unavailable("missing CGVirtualDisplayMode".to_owned()))?;
    let settings_cls = AnyClass::get(c"CGVirtualDisplaySettings")
        .ok_or_else(|| VDisplayError::Unavailable("missing CGVirtualDisplaySettings".to_owned()))?;

    // Offer the requested primary mode plus common fallback modes.
    let mut candidates = vec![(primary_w, primary_h)];
    for &(w, h) in &[(2560u32, 1440u32), (1920, 1080), (1440, 900)] {
        if w <= primary_w && h <= primary_h && !candidates.contains(&(w, h)) {
            candidates.push((w, h));
        }
    }

    let mut modes: Vec<Retained<AnyObject>> = Vec::with_capacity(candidates.len());
    for (w, h) in candidates {
        // SAFETY: `CGVirtualDisplayMode` verified via `AnyClass::get`; checking selector before init.
        let mode: Option<Retained<AnyObject>> = unsafe {
            let raw: *mut AnyObject = msg_send![mode_cls, alloc];
            if raw.is_null() {
                None
            } else {
                let has_sel: Bool =
                    msg_send![raw, respondsToSelector: sel!(initWithWidth:height:refreshRate:)];
                if !has_sel.as_bool() {
                    let () = msg_send![raw, release];
                    return Err(VDisplayError::Unavailable(
                        "CGVirtualDisplayMode missing initWithWidth:height:refreshRate:".to_owned(),
                    ));
                }
                // Verified runtime encoding: `initWithWidth:height:refreshRate:` -> `@32@0:8I16I20d24` (`u32`, `u32`, `f64`).
                let init: *mut AnyObject = msg_send![
                    raw,
                    initWithWidth: w,
                    height: h,
                    refreshRate: DEFAULT_REFRESH_HZ
                ];
                Retained::from_raw(init)
            }
        };
        if let Some(m) = mode {
            modes.push(m);
        }
    }
    if modes.is_empty() {
        return Err(VDisplayError::Unavailable(
            "failed to allocate any CGVirtualDisplayMode".to_owned(),
        ));
    }

    // SAFETY: `CGVirtualDisplaySettings` verified via `AnyClass::get`.
    let settings: Option<Retained<AnyObject>> = unsafe {
        let raw: *mut AnyObject = msg_send![settings_cls, alloc];
        if raw.is_null() {
            None
        } else {
            let init: *mut AnyObject = msg_send![raw, init];
            Retained::from_raw(init)
        }
    };
    let Some(settings) = settings else {
        return Err(VDisplayError::Unavailable(
            "CGVirtualDisplaySettings alloc/init returned nil".to_owned(),
        ));
    };

    check_selector(&settings, sel!(setHiDPI:), "setHiDPI:")?;
    check_selector(&settings, sel!(setModes:), "setModes:")?;

    let mode_ptrs: Vec<*const AnyObject> = modes.iter().map(Retained::as_ptr).collect();
    // SAFETY: `NSArray::arrayWithObjects:count:` copies the retained references from `mode_ptrs`.
    let ns_modes: Retained<NSArray<AnyObject>> = unsafe {
        let array_cls = AnyClass::get(c"NSArray")
            .ok_or_else(|| VDisplayError::Unavailable("missing NSArray".to_owned()))?;
        let raw: *mut NSArray<AnyObject> = msg_send![
            array_cls,
            arrayWithObjects: mode_ptrs.as_ptr(),
            count: mode_ptrs.len()
        ];
        Retained::retain(raw)
            .ok_or_else(|| VDisplayError::Unavailable("NSArray creation failed".to_owned()))?
    };

    let hidpi_val: u32 = u32::from(hidpi);
    // SAFETY: Selectors `setHiDPI:`, `setModes:`, and `applySettings:` are verified above.
    let applied: Bool = unsafe {
        let () = msg_send![&*settings, setHiDPI: hidpi_val];
        let () = msg_send![&*settings, setModes: &*ns_modes];
        msg_send![display_obj, applySettings: &*settings]
    };

    Ok(applied.as_bool())
}

/// Gracefully probe `-[SLWindowMirroringManager extend:]` if SkyLight exposes it.
/// Never fails stream creation if the private class or selector is absent.
fn probe_mirroring_manager_extend(display_id: CGDirectDisplayID) {
    let Some(cls) = AnyClass::get(c"SLWindowMirroringManager") else {
        tracing::debug!(
            display_id,
            "SLWindowMirroringManager not loaded; skipping probe"
        );
        return;
    };
    // SAFETY: Probing `respondsToSelector:` before invoking any private selector.
    unsafe {
        let has_shared: Bool = msg_send![cls, respondsToSelector: sel!(sharedManager)];
        if !has_shared.as_bool() {
            return;
        }
        let mgr: *mut AnyObject = msg_send![cls, sharedManager];
        if mgr.is_null() {
            return;
        }
        let has_extend: Bool = msg_send![mgr, respondsToSelector: sel!(extend:)];
        tracing::debug!(
            display_id,
            has_extend = has_extend.as_bool(),
            "probed SLWindowMirroringManager"
        );
    }
}

/// Compute a diagonal origin `(max_x, max_y)` touching only the bottom-right corner
/// of existing active displays so the hardware cursor cannot casually cross into it.
fn compute_diagonal_origin(orig_main: CGDirectDisplayID) -> (i32, i32) {
    compute_diagonal_origin_excluding(orig_main, kCGNullDirectDisplay)
}

fn compute_diagonal_origin_excluding(
    orig_main: CGDirectDisplayID,
    exclude: CGDirectDisplayID,
) -> (i32, i32) {
    let main_bounds = CGDisplayBounds(orig_main);
    let mut max_x = main_bounds.origin.x + main_bounds.size.width;
    let mut max_y = main_bounds.origin.y + main_bounds.size.height;

    let mut ids = [0u32; 32];
    let mut count = 0u32;
    // SAFETY: `ids` has capacity 32; `count` receives the written count.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err == CGError::Success {
        for &id in &ids[..(count as usize).min(ids.len())] {
            if id == exclude {
                continue;
            }
            let b: CGRect = CGDisplayBounds(id);
            let right = b.origin.x + b.size.width;
            let bottom = b.origin.y + b.size.height;
            if right > max_x {
                max_x = right;
            }
            if bottom > max_y {
                max_y = bottom;
            }
        }
    }

    (max_x.round() as i32, max_y.round() as i32)
}

/// Place `vdisp_id` diagonally at `(origin_x, origin_y)`, ensure it is unmirrored,
/// and enforce the `keep_main` invariant so `orig_main` remains `CGMainDisplayID()`.
fn configure_diagonal_and_keep_main(
    vdisp_id: CGDirectDisplayID,
    orig_main: CGDirectDisplayID,
    origin_x: i32,
    origin_y: i32,
) -> Result<(), VDisplayError> {
    apply_display_origin(vdisp_id, orig_main, origin_x, origin_y)?;

    // `keep_main` guard: if macOS promoted the new display to main, re-anchor `orig_main` at (0, 0).
    let current_main = CGMainDisplayID();
    if current_main != orig_main {
        tracing::warn!(
            orig_main,
            current_main,
            vdisp_id,
            "CGVirtualDisplay displaced main display; restoring orig_main to (0, 0)"
        );
        apply_display_origin(vdisp_id, orig_main, origin_x, origin_y)?;
    }

    Ok(())
}

fn apply_display_origin(
    vdisp_id: CGDirectDisplayID,
    orig_main: CGDirectDisplayID,
    origin_x: i32,
    origin_y: i32,
) -> Result<(), VDisplayError> {
    let mut cfg: CGDisplayConfigRef = ptr::null_mut();
    // SAFETY: `cfg` receives a display configuration handle committed or cancelled below.
    let err = unsafe { CGBeginDisplayConfiguration(&mut cfg) };
    if err != CGError::Success || cfg.is_null() {
        return Err(VDisplayError::Configure(format!(
            "CGBeginDisplayConfiguration failed: {err:?}"
        )));
    }

    // Ensure the virtual display is extended, never mirroring a physical screen.
    if CGDisplayIsInMirrorSet(vdisp_id) {
        // SAFETY: `cfg` is a live display configuration handle.
        let _ = unsafe { CGConfigureDisplayMirrorOfDisplay(cfg, vdisp_id, kCGNullDirectDisplay) };
    }

    // Keep the user's primary display anchored at (0, 0) so it stays `CGMainDisplayID()`.
    // SAFETY: `cfg` is a live display configuration handle.
    let err_main = unsafe { CGConfigureDisplayOrigin(cfg, orig_main, 0, 0) };
    let err_virt = unsafe { CGConfigureDisplayOrigin(cfg, vdisp_id, origin_x, origin_y) };
    if err_main != CGError::Success || err_virt != CGError::Success {
        // SAFETY: Cancel on failure.
        let _ = unsafe { CGCancelDisplayConfiguration(cfg) };
        return Err(VDisplayError::Configure(format!(
            "CGConfigureDisplayOrigin failed: main={err_main:?}, vdisp={err_virt:?}"
        )));
    }

    // SAFETY: Commits and frees `cfg`.
    let err_done = unsafe { CGCompleteDisplayConfiguration(cfg, CGConfigureOption::ForSession) };
    if err_done != CGError::Success {
        return Err(VDisplayError::Configure(format!(
            "CGCompleteDisplayConfiguration failed: {err_done:?}"
        )));
    }
    Ok(())
}

/// Synchronously refresh CoreGraphics' in-process display table from WindowServer.
///
/// Once AppKit (`NSWorkspace` / `FocusGuard`) and `ScreenCaptureKit` initialize in a process
/// whose main thread is not pumping an AppKit `CFRunLoop` (such as headless `t --serve`, CLI
/// harnesses, or unit tests), SkyLight caches `CGGetActiveDisplayList` / `CGDisplayIsOnline`
/// in-process and expects main-runloop display reconfiguration notifications to invalidate it.
/// Committing an empty `CGDisplayConfigRef` for the session synchronously pulls the current
/// display list from WindowServer (~1–2 ms) without altering display geometry or emitting
/// external reconfiguration callbacks.
pub(crate) fn refresh_cg_display_table() {
    let mut cfg: CGDisplayConfigRef = ptr::null_mut();
    // SAFETY: `cfg` receives a session display configuration handle committed below.
    let err = unsafe { CGBeginDisplayConfiguration(&mut cfg) };
    if err == CGError::Success && !cfg.is_null() {
        // SAFETY: Committing an empty configuration frees `cfg` and refreshes SkyLight's
        // in-process display table from WindowServer.
        let _ = unsafe { CGCompleteDisplayConfiguration(cfg, CGConfigureOption::ForSession) };
    }
}

fn active_display_list_contains(display_id: CGDirectDisplayID) -> bool {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    // SAFETY: `ids` has capacity 32; `count` receives the active display count.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success {
        return false;
    }
    ids[..(count as usize).min(ids.len())].contains(&display_id)
}

/// Poll until `is_present()` returns `false` (or `timeout` elapses), invoking `refresh()`
/// whenever the display is still reported present so stale in-process CoreGraphics display
/// caches cannot mask teardown.
fn wait_until_display_gone(
    timeout: Duration,
    poll_interval: Duration,
    mut is_present: impl FnMut() -> bool,
    mut refresh: impl FnMut(),
) -> Option<Duration> {
    let start = Instant::now();
    if !is_present() {
        return Some(start.elapsed());
    }
    loop {
        refresh();
        if !is_present() {
            return Some(start.elapsed());
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return None;
        }
        let remaining = timeout.saturating_sub(elapsed);
        thread::sleep(poll_interval.min(remaining));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_origin_is_positive_when_display_exists() {
        let main = CGMainDisplayID();
        if main != 0 {
            let (x, y) = compute_diagonal_origin(main);
            assert!(
                x > 0 && y > 0,
                "expected positive diagonal origin, got ({x}, {y})"
            );
        }
    }

    #[test]
    fn descriptor_and_mode_objc_encodings_match_runtime_abi_and_set_queue() {
        // Regression test for hosts #1: under debug_assertions, objc2 0.6 validates ObjC
        // method type encodings at runtime against CoreGraphics (`I` for u32 widths/heights,
        // `@` for dispatch_queue_t on `setQueue:`).
        if !VirtualDisplay::classes_available() {
            return;
        }
        autoreleasepool(|_| {
            let desc_cls = AnyClass::get(c"CGVirtualDisplayDescriptor").unwrap();
            let mode_cls = AnyClass::get(c"CGVirtualDisplayMode").unwrap();
            let settings_cls = AnyClass::get(c"CGVirtualDisplaySettings").unwrap();
            let queue = SerialQueue::new(c"io.theuth.winstream.vdisplay.test").unwrap();

            // SAFETY: Runtime-verified ObjC classes and selectors.
            unsafe {
                let raw_desc: *mut AnyObject = msg_send![desc_cls, alloc];
                let init_desc: *mut AnyObject = msg_send![raw_desc, init];
                let desc: Retained<AnyObject> = Retained::from_raw(init_desc).unwrap();
                let () = msg_send![&*desc, setMaxPixelsWide: 3840u32];
                let () = msg_send![&*desc, setMaxPixelsHigh: 2160u32];
                let () = msg_send![&*desc, setSizeInMillimeters: CGSize::new(600.0, 338.0)];

                let has_set_queue: Bool = msg_send![&*desc, respondsToSelector: sel!(setQueue:)];
                assert!(
                    has_set_queue.as_bool(),
                    "CGVirtualDisplayDescriptor should expose setQueue:"
                );
                let () = msg_send![&*desc, setQueue: queue.as_ptr() as *mut AnyObject];
                let got_queue: *mut AnyObject = msg_send![&*desc, queue];
                assert_eq!(got_queue.cast::<c_void>(), queue.as_ptr());

                let raw_mode: *mut AnyObject = msg_send![mode_cls, alloc];
                let init_mode: *mut AnyObject = msg_send![
                    raw_mode,
                    initWithWidth: 1920u32,
                    height: 1080u32,
                    refreshRate: 60.0f64
                ];
                let mode: Retained<AnyObject> = Retained::from_raw(init_mode).expect(
                    "CGVirtualDisplayMode initWithWidth:height:refreshRate: should succeed",
                );
                let w: u32 = msg_send![&*mode, width];
                let h: u32 = msg_send![&*mode, height];
                assert_eq!((w, h), (1920, 1080));

                let raw_settings: *mut AnyObject = msg_send![settings_cls, alloc];
                let init_settings: *mut AnyObject = msg_send![raw_settings, init];
                let settings: Retained<AnyObject> = Retained::from_raw(init_settings).unwrap();
                let () = msg_send![&*settings, setHiDPI: 1u32];
            }
        });
    }

    #[test]
    fn run_loop_worker_and_runner_return_err_without_panicking() {
        // Regression test for security #5: closed worker / dropped runner returns Err, never panics.
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let dead_worker = RunLoopWorker { tx };
        let res = dead_worker.run(|| 42u32);
        assert!(matches!(res, Err(VDisplayError::Unavailable(_))));

        let dropping_runner: MainThreadRunner = Box::new(|job| {
            drop(job);
        });
        let runner_res = run_with_runner(&dropping_runner, || 42u32);
        assert!(matches!(runner_res, Err(VDisplayError::Unavailable(_))));
    }

    #[test]
    fn run_loop_worker_executes_jobs_with_autoreleasepool_and_retained_clone_survives_clear() {
        // Regression test for hosts #2 + security #1: RunLoopWorker wraps jobs in autoreleasepool,
        // and cloning a Retained<AnyObject> under a lock keeps the object alive even if the slot
        // is concurrently cleared before the worker runs.
        let worker = RunLoopWorker::spawn().expect("spawn RunLoopWorker");
        let slot: Mutex<Option<SendObj>> = Mutex::new(Some(SendObj::new(
            Retained::into_super(NSString::from_str("vdisplay-clone-test")).into(),
        )));

        let cloned = {
            let guard = slot.lock().unwrap();
            guard.as_ref().unwrap().clone_retained()
        };
        // Simulate concurrent `destroy()` taking and dropping the original slot.
        drop(slot.lock().unwrap().take());

        let len = worker
            .run(move || {
                // Allocate an autoreleased NSArray inside the worker job too.
                let arr_cls = AnyClass::get(c"NSArray").unwrap();
                let ptr: *const AnyObject = cloned.as_ref();
                // SAFETY: `cloned` wraps an `NSString`, valid as an NSArray element.
                let count: usize = unsafe {
                    let raw: *mut NSArray<AnyObject> = msg_send![
                        arr_cls,
                        arrayWithObjects: &ptr as *const *const AnyObject,
                        count: 1usize
                    ];
                    msg_send![raw, count]
                };
                drop(cloned);
                count
            })
            .expect("worker job should succeed");
        assert_eq!(len, 1);
    }

    #[test]
    fn wait_until_display_gone_handles_immediate_stale_refresh_and_timeout() {
        // Immediate disappearance does not call refresh unnecessarily.
        let mut refreshes = 0usize;
        let gone = wait_until_display_gone(
            Duration::from_millis(200),
            Duration::from_millis(5),
            || false,
            || refreshes += 1,
        );
        assert!(gone.is_some());
        assert_eq!(refreshes, 0);

        // Stale in-process cache clears once `refresh` runs twice.
        let present = AtomicBool::new(true);
        let mut refresh_count = 0usize;
        let gone_after_refresh = wait_until_display_gone(
            Duration::from_millis(200),
            Duration::from_millis(5),
            || present.load(Ordering::SeqCst),
            || {
                refresh_count += 1;
                if refresh_count >= 2 {
                    present.store(false, Ordering::SeqCst);
                }
            },
        );
        assert!(gone_after_refresh.is_some());
        assert_eq!(refresh_count, 2);

        // Bounded timeout when the display remains present.
        let mut stuck_refreshes = 0usize;
        let timed_out = wait_until_display_gone(
            Duration::from_millis(20),
            Duration::from_millis(5),
            || true,
            || stuck_refreshes += 1,
        );
        assert!(timed_out.is_none());
        assert!(stuck_refreshes >= 1);
    }

    #[test]
    fn main_thread_runner_and_worker_both_release_send_obj_on_drop() {
        // Verify both execution paths (registered MainThreadRunner and RunLoopWorker) drop
        // `SendObj` cleanly inside an autoreleasepool.
        let obj1 = SendObj::new(Retained::into_super(NSString::from_str("runner-drop")).into());
        let executed = std::sync::Arc::new(AtomicBool::new(false));
        let executed_clone = std::sync::Arc::clone(&executed);
        let runner: MainThreadRunner = Box::new(move |job| {
            executed_clone.store(true, Ordering::SeqCst);
            job();
        });
        run_with_runner(&runner, move || {
            drop(obj1);
        })
        .expect("runner drop should succeed");
        assert!(executed.load(Ordering::SeqCst));

        let obj2 = SendObj::new(Retained::into_super(NSString::from_str("worker-drop")).into());
        let worker = RunLoopWorker::spawn().expect("spawn worker");
        worker
            .run(move || {
                drop(obj2);
            })
            .expect("worker drop should succeed");
    }

    /// Hardware integration test exercising live `CGVirtualDisplay` creation and teardown.
    /// Run manually on a desktop macOS session:
    /// `cargo test -p winstream --lib -- --ignored vdisplay_create_and_teardown`
    #[test]
    #[ignore = "requires an active macOS WindowServer session"]
    fn vdisplay_create_and_teardown() {
        let orig_main = CGMainDisplayID();
        assert_ne!(orig_main, 0);
        let vdisp = VirtualDisplay::create().expect("create CGVirtualDisplay");
        let info = vdisp.info();
        assert_ne!(info.display_id, 0);
        assert_ne!(info.display_id, orig_main);
        assert_eq!(
            CGMainDisplayID(),
            orig_main,
            "main display must be preserved"
        );
        assert!(info.origin_x >= 1.0 && info.origin_y >= 1.0);
        assert!(info.logical_w >= 1000.0 && info.logical_h >= 600.0);
        assert!(
            active_display_list_contains(info.display_id),
            "virtual display {} should appear in CGGetActiveDisplayList while active",
            info.display_id
        );
        vdisp.destroy();
        assert!(
            !active_display_list_contains(info.display_id),
            "virtual display {} should already be gone from CGGetActiveDisplayList when destroy() returns",
            info.display_id
        );
    }
}
