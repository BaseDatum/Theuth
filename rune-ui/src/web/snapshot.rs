//! Offscreen [`super::web_snapshot`] implementation producing PNG bytes without blocking the UI
//! thread and without requiring any visible web view.
//!
//! macOS pipeline:
//! 1. Caller enqueues a snapshot request from any thread via [`web_snapshot`].
//! 2. Dispatches a pump to AppKit's main queue (`_dispatch_main_q`) and wakes Rune's poll loop.
//! 3. Main thread creates a hidden offscreen borderless `NSWindow` (`alpha = 0`,
//!    `ignoresMouseEvents = true`, positioned offscreen) and attaches a `wry::WebView` with
//!    `BackgroundThrottlingPolicy::Disabled` and the `is_snapshot = true` bootstrap probe
//!    (`document.fonts.ready` + double `requestAnimationFrame` -> `snapshot_ready` IPC).
//! 4. Once settled (or after a 1.5 s post-load fallback), resizes the offscreen window/webview to
//!    the target `(width, height)`, waits 50 ms for WebKit to commit the resized frame, and calls
//!    `WKWebView::takeSnapshotWithConfiguration_completionHandler`.
//! 5. Extracts the thread-safe `Retained<CGImage>` on the main thread, immediately tears down the
//!    offscreen `WebView` + `NSWindow` + protocol token, and spawns a worker thread to draw the
//!    `CGImage` into RGBA (`CGBitmapContextCreate` + `CGContext::draw_image`), unpremultiply alpha,
//!    encode PNG via `png::Encoder`, and invoke the caller's `done` callback.

#[cfg(not(target_os = "macos"))]
use super::WebSpec;

#[cfg(target_os = "macos")]
pub use macos::{pump_main_thread, snapshot_blocking_on_main, web_snapshot};

#[cfg(not(target_os = "macos"))]
pub fn pump_main_thread() {}

#[cfg(not(target_os = "macos"))]
pub fn snapshot_blocking_on_main(
    _spec: &WebSpec,
    _width: f32,
    _scale: f32,
    _timeout_secs: f64,
) -> Result<Vec<u8>, String> {
    Err("web_snapshot offscreen capture is currently only implemented on macOS".to_owned())
}

#[cfg(not(target_os = "macos"))]
pub fn web_snapshot(
    _spec: &WebSpec,
    _width: f32,
    _scale: f32,
    done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) {
    std::thread::spawn(move || {
        done(Err(
            "web_snapshot offscreen capture is currently only implemented on macOS".to_owned(),
        ));
    });
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::ffi::c_void;
    use std::ptr::{NonNull, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit::{NSBackingStoreType, NSImage, NSWindow, NSWindowStyleMask};
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        CGInterpolationQuality,
    };
    use objc2_foundation::{NSError, NSNumber, NSPoint, NSRect, NSSize};
    use objc2_web_kit::{WKSnapshotConfiguration, WKWebView};
    use wry::dpi::{LogicalPosition, LogicalSize};
    use wry::raw_window_handle::{
        AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
    };
    use wry::{
        BackgroundThrottlingPolicy, NewWindowResponse, PageLoadEvent, Rect, WebView,
        WebViewBuilder, WebViewExtMacOS,
    };

    use super::super::host;
    use super::super::ipc::{self, DecodedIpc};
    use super::super::protocol;
    use super::super::theme;
    use super::super::{WebHeight, WebSource, WebSpec};

    /// Maximum concurrently active offscreen snapshot web views.
    const MAX_CONCURRENT_SNAPSHOTS: usize = 2;
    /// Maximum logical dimension (points) allowed for a snapshot viewport.
    const MAX_LOGICAL_DIM: f32 = 4096.0;
    /// Maximum output PNG pixel dimension along either axis.
    const MAX_PIXEL_DIM: usize = 4096;
    /// Fallback delay after `PageLoadEvent::Finished` if the JS probe never reports `snapshot_ready`.
    const POST_LOAD_FALLBACK: Duration = Duration::from_millis(1500);
    /// Delay after resizing the offscreen webview so WebKit commits the resized frame before capture.
    const RESIZE_SETTLE_DELAY: Duration = Duration::from_millis(50);
    /// Hard wall-clock timeout per snapshot so `done` is guaranteed to fire.
    const HARD_TIMEOUT: Duration = Duration::from_secs(10);

    unsafe extern "C" {
        static _dispatch_main_q: u8;
        fn dispatch_async_f(
            queue: *const u8,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    extern "C" fn dispatch_pump_trampoline(_ctx: *mut c_void) {
        pump_main_thread();
    }

    fn schedule_pump() {
        host::wake();
        // SAFETY: `_dispatch_main_q` is libdispatch's process-lifetime main queue and
        // `dispatch_pump_trampoline` ignores its null context pointer.
        unsafe {
            dispatch_async_f(
                &raw const _dispatch_main_q,
                null_mut(),
                dispatch_pump_trampoline,
            );
        }
    }

    type DoneFn = Box<dyn FnOnce(Result<Vec<u8>, String>) + Send + 'static>;

    struct SnapshotRequest {
        id: u64,
        spec: WebSpec,
        width: f32,
        scale: f32,
        dark: bool,
        done: DoneFn,
    }

    enum SnapshotEvent {
        Ready {
            id: u64,
            height: f32,
        },
        PageFinished {
            id: u64,
        },
        CaptureReady {
            id: u64,
        },
        CaptureDone {
            id: u64,
            result: Result<Retained<CGImage>, String>,
        },
        Timeout {
            id: u64,
        },
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    static PENDING_REQUESTS: OnceLock<Mutex<VecDeque<SnapshotRequest>>> = OnceLock::new();
    static SNAPSHOT_EVENTS: OnceLock<Mutex<VecDeque<SnapshotEvent>>> = OnceLock::new();

    fn pending_requests() -> &'static Mutex<VecDeque<SnapshotRequest>> {
        PENDING_REQUESTS.get_or_init(|| Mutex::new(VecDeque::new()))
    }

    fn snapshot_events() -> &'static Mutex<VecDeque<SnapshotEvent>> {
        SNAPSHOT_EVENTS.get_or_init(|| Mutex::new(VecDeque::new()))
    }

    fn push_event(ev: SnapshotEvent) {
        let mut q = snapshot_events().lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(ev);
        drop(q);
        schedule_pump();
    }

    /// Enqueue an offscreen PNG snapshot of `spec` at `width` logical px (scaled by `scale`).
    pub fn web_snapshot(
        spec: &WebSpec,
        width: f32,
        scale: f32,
        done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
    ) {
        let width = if width.is_finite() && width >= 1.0 {
            width.min(MAX_LOGICAL_DIM)
        } else {
            800.0
        };
        let scale = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.5, 4.0)
        } else {
            2.0
        };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let req = SnapshotRequest {
            id,
            spec: spec.clone(),
            width,
            scale,
            dark: host::last_dark(),
            done: Box::new(done),
        };
        let mut q = pending_requests().lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(req);
        drop(q);
        schedule_pump();
    }

    #[derive(Clone, Copy)]
    enum JobPhase {
        Loading { load_fallback_scheduled: bool },
        Settling { target_height: f32 },
        Capturing { target_height: f32 },
    }

    struct ActiveJob {
        window: Retained<NSWindow>,
        webview: Option<WebView>,
        page_token: Option<String>,
        spec_height: WebHeight,
        width: f32,
        scale: f32,
        transparent: bool,
        phase: JobPhase,
        done: Option<DoneFn>,
        _timeout_cancel: SyncSender<()>,
        fallback_cancel: Option<SyncSender<()>>,
        settle_cancel: Option<SyncSender<()>>,
    }

    impl ActiveJob {
        fn teardown(&mut self) {
            // Drop `WebView` before closing its host `NSWindow` so `removeFromSuperview` sees a
            // valid superview, then close/order-out the offscreen window and free its token.
            self.webview = None;
            self.window.orderOut(None);
            self.window.close();
            if let Some(tok) = self.page_token.take() {
                protocol::drop_token(&tok);
            }
            self.fallback_cancel = None;
            self.settle_cancel = None;
        }
    }

    impl Drop for ActiveJob {
        fn drop(&mut self) {
            if self.webview.is_some() || self.page_token.is_some() {
                self.teardown();
            }
            if let Some(done) = self.done.take() {
                let _ = std::thread::Builder::new()
                    .name("theuth-web-snap-drop".into())
                    .spawn(move || {
                        done(Err("web_snapshot cancelled before completion".to_owned()));
                    });
            }
        }
    }

    thread_local! {
        static ACTIVE_JOBS: RefCell<HashMap<u64, ActiveJob>> = RefCell::new(HashMap::new());
    }

    /// Drive offscreen snapshot state transitions on the AppKit main thread.
    pub fn pump_main_thread() {
        let has_events = !snapshot_events()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        let has_pending = !pending_requests()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if !has_events && !has_pending {
            return;
        }

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };

        // 1. Drain snapshot lifecycle events (IPC ready, load finished, settle timer, capture done, timeout).
        let events: Vec<SnapshotEvent> = {
            let mut q = snapshot_events().lock().unwrap_or_else(|e| e.into_inner());
            q.drain(..).collect()
        };

        for ev in events {
            match ev {
                SnapshotEvent::Ready { id, height } => {
                    ACTIVE_JOBS.with(|cell| {
                        let mut jobs = cell.borrow_mut();
                        let Some(job) = jobs.get_mut(&id) else {
                            return;
                        };
                        if !matches!(job.phase, JobPhase::Loading { .. }) {
                            return;
                        }
                        let target_height = resolve_target_height(job.spec_height, height, job.scale);
                        job.window
                            .setContentSize(NSSize::new(f64::from(job.width), f64::from(target_height)));
                        if let Some(wv) = &job.webview {
                            let _ = wv.set_bounds(Rect {
                                position: LogicalPosition::new(0.0, 0.0).into(),
                                size: LogicalSize::new(
                                    f64::from(job.width),
                                    f64::from(target_height),
                                )
                                .into(),
                            });
                        }
                        job.fallback_cancel = None;
                        job.phase = JobPhase::Settling { target_height };
                        job.settle_cancel = Some(spawn_timer(RESIZE_SETTLE_DELAY, move || {
                            push_event(SnapshotEvent::CaptureReady { id });
                        }));
                    });
                }
                SnapshotEvent::PageFinished { id } => {
                    ACTIVE_JOBS.with(|cell| {
                        let mut jobs = cell.borrow_mut();
                        let Some(job) = jobs.get_mut(&id) else {
                            return;
                        };
                        if let JobPhase::Loading {
                            load_fallback_scheduled: false,
                        } = job.phase
                        {
                            job.phase = JobPhase::Loading {
                                load_fallback_scheduled: true,
                            };
                            let fallback_h = initial_height(job.spec_height);
                            job.fallback_cancel =
                                Some(spawn_timer(POST_LOAD_FALLBACK, move || {
                                    push_event(SnapshotEvent::Ready {
                                        id,
                                        height: fallback_h,
                                    });
                                }));
                        }
                    });
                }
                SnapshotEvent::CaptureReady { id } => {
                    ACTIVE_JOBS.with(|cell| {
                        let mut jobs = cell.borrow_mut();
                        let Some(job) = jobs.get_mut(&id) else {
                            return;
                        };
                        let JobPhase::Settling { target_height } = job.phase else {
                            return;
                        };
                        job.settle_cancel = None;
                        job.phase = JobPhase::Capturing { target_height };
                        if let Some(wv) = &job.webview {
                            let wk = wv.webview();
                            start_wk_snapshot(mtm, id, &wk, job.width, target_height, job.scale);
                        } else {
                            push_event(SnapshotEvent::CaptureDone {
                                id,
                                result: Err("offscreen webview disappeared before capture".to_owned()),
                            });
                        }
                    });
                }
                SnapshotEvent::CaptureDone { id, result } => {
                    let finished = ACTIVE_JOBS.with(|cell| {
                        let mut jobs = cell.borrow_mut();
                        let mut job = jobs.remove(&id)?;
                        let target_height = match job.phase {
                            JobPhase::Capturing { target_height }
                            | JobPhase::Settling { target_height } => target_height,
                            JobPhase::Loading { .. } => initial_height(job.spec_height),
                        };
                        let width = job.width;
                        let scale = job.scale;
                        let opaque = !job.transparent;
                        let done = job.done.take();
                        job.teardown();
                        Some((width, target_height, scale, opaque, done))
                    });

                    if let Some((width, target_height, scale, opaque, Some(done))) = finished {
                        match result {
                            Ok(cg_image) => {
                                let out_w = ((width * scale).round() as usize)
                                    .clamp(1, MAX_PIXEL_DIM);
                                let out_h = ((target_height * scale).round() as usize)
                                    .clamp(1, MAX_PIXEL_DIM);
                                let spawned = std::thread::Builder::new()
                                    .name("theuth-web-snap-encode".into())
                                    .spawn(move || {
                                        let encoded = encode_cg_image_png(
                                            &cg_image,
                                            out_w,
                                            out_h,
                                            opaque,
                                        );
                                        done(encoded);
                                    });
                                if let Err(err) = spawned {
                                    eprintln!("[web] failed to spawn snapshot encoder thread: {err}");
                                }
                            }
                            Err(err) => {
                                let _ = std::thread::Builder::new()
                                    .name("theuth-web-snap-err".into())
                                    .spawn(move || done(Err(err)));
                            }
                        }
                    }
                }
                SnapshotEvent::Timeout { id } => {
                    let timed_out = ACTIVE_JOBS.with(|cell| {
                        let mut jobs = cell.borrow_mut();
                        let mut job = jobs.remove(&id)?;
                        let done = job.done.take();
                        job.teardown();
                        done
                    });
                    if let Some(done) = timed_out {
                        let _ = std::thread::Builder::new()
                            .name("theuth-web-snap-timeout".into())
                            .spawn(move || {
                                done(Err("web_snapshot timed out waiting for page".to_owned()));
                            });
                    }
                }
            }
        }

        // 2. Start queued snapshot requests up to `MAX_CONCURRENT_SNAPSHOTS`.
        loop {
            let active_count = ACTIVE_JOBS.with(|cell| cell.borrow().len());
            if active_count >= MAX_CONCURRENT_SNAPSHOTS {
                break;
            }
            let next_req = {
                let mut q = pending_requests().lock().unwrap_or_else(|e| e.into_inner());
                q.pop_front()
            };
            let Some(req) = next_req else {
                break;
            };
            start_job(mtm, req);
        }
    }

    fn start_job(mtm: MainThreadMarker, req: SnapshotRequest) {
        let SnapshotRequest {
            id,
            spec,
            width,
            scale,
            dark,
            done,
        } = req;

        let init_h = initial_height(spec.height);
        let content_rect = NSRect::new(
            NSPoint::new(-20_000.0, -20_000.0),
            NSSize::new(f64::from(width), f64::from(init_h)),
        );

        // SAFETY: `mtm` proves we are on the AppKit main thread; `NSWindow` is initialized as an
        // offscreen, invisible, non-interactive borderless backing window.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                content_rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setAlphaValue(0.0);
        window.setIgnoresMouseEvents(true);
        // SAFETY: `Retained<NSWindow>` owns the window's release; disabling AppKit's extra
        // release-on-close avoids double-free when `close()` is called before drop.
        unsafe { window.setReleasedWhenClosed(false) };
        window.orderBack(None);

        let Some(content_view) = window.contentView() else {
            window.orderOut(None);
            window.close();
            let _ = std::thread::Builder::new()
                .name("theuth-web-snap-err".into())
                .spawn(move || done(Err("offscreen NSWindow has no contentView".to_owned())));
            return;
        };

        let ns_view_ptr = NonNull::from(&*content_view).cast::<c_void>();
        let handle = OffscreenWindowHandle {
            ns_view: ns_view_ptr,
        };

        let (page_token, url) =
            host::prepare_source(&spec.source, dark, spec.transparent, spec.themed);
        let init_js = theme::init_script(spec.sandbox, spec.themed, spec.transparent, dark, true);
        let allow_remote = matches!(spec.source, WebSource::Url(_));

        let bg_rgba = if spec.transparent {
            (0, 0, 0, 0)
        } else if dark {
            (0x12, 0x10, 0x0e, 0xff)
        } else {
            (0xe8, 0xdc, 0xc8, 0xff)
        };

        let built = WebViewBuilder::new()
            .with_bounds(Rect {
                position: LogicalPosition::new(0.0, 0.0).into(),
                size: LogicalSize::new(f64::from(width), f64::from(init_h)).into(),
            })
            .with_transparent(spec.transparent)
            .with_background_color(bg_rgba)
            .with_visible(true)
            .with_focused(false)
            .with_background_throttling(BackgroundThrottlingPolicy::Disabled)
            .with_initialization_script(init_js)
            .with_asynchronous_custom_protocol(
                protocol::SCHEME.to_owned(),
                protocol::handle_async_request,
            )
            .with_ipc_handler(move |ipc_req| {
                if let DecodedIpc::SnapshotReady { height } =
                    ipc::decode_ipc(ipc_req.body(), spec.sandbox)
                {
                    push_event(SnapshotEvent::Ready { id, height });
                }
            })
            .with_on_page_load_handler(move |event, _url| {
                if matches!(event, PageLoadEvent::Finished) {
                    push_event(SnapshotEvent::PageFinished { id });
                }
            })
            .with_navigation_handler(move |target_url| {
                let lower = target_url.trim().to_ascii_lowercase();
                protocol::is_page_url(&target_url)
                    || lower == "about:blank"
                    || lower.starts_with("about:srcdoc")
                    || lower.starts_with("data:")
                    || lower.starts_with("blob:")
                    || (allow_remote && ipc::is_http_url(&target_url))
            })
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_url(&url)
            .build_as_child(&handle);

        match built {
            Ok(webview) => {
                let timeout_cancel = spawn_timer(HARD_TIMEOUT, move || {
                    push_event(SnapshotEvent::Timeout { id });
                });
                let job = ActiveJob {
                    window,
                    webview: Some(webview),
                    page_token,
                    spec_height: spec.height,
                    width,
                    scale,
                    transparent: spec.transparent,
                    phase: JobPhase::Loading {
                        load_fallback_scheduled: false,
                    },
                    done: Some(done),
                    _timeout_cancel: timeout_cancel,
                    fallback_cancel: None,
                    settle_cancel: None,
                };
                ACTIVE_JOBS.with(|cell| {
                    cell.borrow_mut().insert(id, job);
                });
            }
            Err(err) => {
                if let Some(tok) = page_token {
                    protocol::drop_token(&tok);
                }
                window.orderOut(None);
                window.close();
                let msg = format!("failed to create offscreen snapshot webview: {err}");
                let _ = std::thread::Builder::new()
                    .name("theuth-web-snap-err".into())
                    .spawn(move || done(Err(msg)));
            }
        }
    }

    fn start_wk_snapshot(
        mtm: MainThreadMarker,
        id: u64,
        wk: &WKWebView,
        width: f32,
        height: f32,
        scale: f32,
    ) {
        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(width), f64::from(height)),
        );
        // Request at least `width * scale` points (capped at `MAX_PIXEL_DIM`) so even on 1x
        // displays WebKit renders crisp vector text at the requested target pixel density.
        let snap_width = (f64::from(width) * f64::from(scale)).clamp(1.0, MAX_PIXEL_DIM as f64);

        // SAFETY: `mtm` proves main thread; `NSRect` has the same ABI layout as `CGRect`.
        let config = unsafe {
            let cfg = WKSnapshotConfiguration::new(mtm);
            let _: () = msg_send![&*cfg, setRect: rect];
            cfg.setSnapshotWidth(Some(&NSNumber::new_f64(snap_width)));
            cfg.setAfterScreenUpdates(true);
            cfg
        };

        let block = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
            // SAFETY: WebKit invokes this completion handler once on the main thread with valid
            // or null Objective-C object pointers for the duration of the callback.
            let result = match unsafe { (image.as_ref(), error.as_ref()) } {
                (_, Some(err)) => Err(format!(
                    "WKWebView snapshot failed: {}",
                    err.localizedDescription()
                )),
                (Some(img), None) => {
                    unsafe { img.CGImageForProposedRect_context_hints(null_mut(), None, None) }
                        .ok_or_else(|| "WKWebView snapshot returned an image with no CGImage".to_owned())
                }
                (None, None) => Err("WKWebView snapshot returned no image".to_owned()),
            };
            push_event(SnapshotEvent::CaptureDone { id, result });
        });

        // SAFETY: WebKit copies the completion block and calls it once on the main thread.
        unsafe {
            wk.takeSnapshotWithConfiguration_completionHandler(Some(&config), &block);
        }
    }

    /// Draw `image` into an `out_w × out_h` RGBA8 bitmap, unpremultiply alpha, and encode PNG.
    /// Runs on a worker thread (never on the UI thread).
    fn encode_cg_image_png(
        image: &CGImage,
        out_w: usize,
        out_h: usize,
        opaque: bool,
    ) -> Result<Vec<u8>, String> {
        let mut rgba = vec![0u8; out_w * out_h * 4];
        let space = CGColorSpace::new_device_rgb()
            .ok_or_else(|| "failed to create RGB CGColorSpace".to_owned())?;
        // SAFETY: `rgba` is `out_h` rows of `out_w * 4` bytes and outlives `context`, which is
        // dropped before `rgba` is read or mutated.
        let context = unsafe {
            CGBitmapContextCreate(
                rgba.as_mut_ptr().cast(),
                out_w,
                out_h,
                8,
                out_w * 4,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .ok_or_else(|| "failed to create CGBitmapContext for snapshot".to_owned())?;
        CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
        CGContext::draw_image(
            Some(&context),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(out_w as f64, out_h as f64),
            ),
            Some(image),
        );
        drop(context);

        straighten_rgba(&mut rgba, opaque);

        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, out_w as u32, out_h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("PNG header encode failed: {e}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| format!("PNG image encode failed: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("PNG finish failed: {e}"))?;
        Ok(out)
    }

    /// Convert premultiplied RGBA (from CoreGraphics) into straight RGBA (for PNG).
    /// When `opaque == true`, partial edge-filter alpha is promoted to 255 (matching
    /// `crates/desktop/src/web_rules.rs:straighten`); when `opaque == false` (transparent
    /// snapshots), the true straight alpha channel is preserved.
    fn straighten_rgba(rgba: &mut [u8], opaque: bool) {
        for px in rgba.chunks_exact_mut(4) {
            let a = u32::from(px[3]);
            if a == 0 || a == 255 {
                continue;
            }
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
            if opaque {
                px[3] = 255;
            }
        }
    }

    fn initial_height(height: WebHeight) -> f32 {
        match height {
            WebHeight::Fixed(h) => h.clamp(1.0, MAX_LOGICAL_DIM),
            WebHeight::Content { min, max } => {
                let lo = min.max(1.0);
                let hi = max.unwrap_or(MAX_LOGICAL_DIM).clamp(lo, MAX_LOGICAL_DIM);
                240.0_f32.clamp(lo, hi)
            }
            WebHeight::Fill => 600.0,
        }
    }

    fn resolve_target_height(height: WebHeight, measured: f32, scale: f32) -> f32 {
        let max_logical_for_scale = (MAX_PIXEL_DIM as f32 / scale.max(0.5)).min(MAX_LOGICAL_DIM);
        let measured = if measured.is_finite() && measured >= 1.0 {
            measured
        } else {
            240.0
        };
        match height {
            WebHeight::Fixed(h) => h.clamp(1.0, max_logical_for_scale),
            WebHeight::Content { min, max } => {
                let lo = min.max(1.0).min(max_logical_for_scale);
                let hi = max
                    .unwrap_or(max_logical_for_scale)
                    .clamp(lo, max_logical_for_scale);
                measured.clamp(lo, hi)
            }
            WebHeight::Fill => measured.clamp(120.0, max_logical_for_scale),
        }
    }

    fn spawn_timer(delay: Duration, on_fire: impl FnOnce() + Send + 'static) -> SyncSender<()> {
        let (tx, rx) = mpsc::sync_channel::<()>(0);
        let _ = std::thread::Builder::new()
            .name("theuth-web-snap-timer".into())
            .spawn(move || {
                if matches!(rx.recv_timeout(delay), Err(RecvTimeoutError::Timeout)) {
                    on_fire();
                }
            });
        tx
    }

    struct OffscreenWindowHandle {
        ns_view: NonNull<c_void>,
    }

    impl HasWindowHandle for OffscreenWindowHandle {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(self.ns_view));
            // SAFETY: `ns_view` points to the live `NSWindow`'s contentView for the duration of
            // `WebViewBuilder::build_as_child`.
            Ok(unsafe { WindowHandle::borrow_raw(raw) })
        }
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
    }

    /// Blocking single-shot `web_snapshot` runner for CLI verification (`--snap-diagrams`).
    /// Must be called on the macOS main thread. Initializes `NSApplication` and pumps
    /// `CFRunLoopDefaultMode` until the real offscreen `WKWebView` snapshot completes.
    pub fn snapshot_blocking_on_main(
        spec: &WebSpec,
        width: f32,
        scale: f32,
        timeout_secs: f64,
    ) -> Result<Vec<u8>, String> {
        let Some(_mtm) = MainThreadMarker::new() else {
            return Err("snapshot_blocking_on_main must run on the main thread".to_owned());
        };
        // Ensure AppKit's shared NSApplication exists so NSWindow + WKWebView can load & paint.
        if let Some(cls) = objc2::runtime::AnyClass::get(c"NSApplication") {
            let app: *mut objc2::runtime::AnyObject = unsafe { msg_send![cls, sharedApplication] };
            if !app.is_null() {
                // ActivationPolicy::Accessory (1) keeps no Dock icon / no focus steal.
                let _: bool = unsafe { msg_send![app, setActivationPolicy: 1_isize] };
            }
        }

        let (tx, rx) = mpsc::channel();
        web_snapshot(spec, width, scale, move |res| {
            let _ = tx.send(res);
        });

        let deadline = std::time::Instant::now() + Duration::from_secs_f64(timeout_secs.max(1.0));
        loop {
            pump_main_thread();
            match rx.try_recv() {
                Ok(res) => return res,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("web_snapshot channel disconnected".to_owned());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if std::time::Instant::now() >= deadline {
                return Err("web_snapshot timed out waiting for WKWebView".to_owned());
            }
            unsafe {
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, 0);
            }
        }
    }
}
