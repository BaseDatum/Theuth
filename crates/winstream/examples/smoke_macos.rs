//! macOS end-to-end smoke harness for design 240 (`crates/winstream`).
//!
//! Exercises [`winstream::LocalHost`] / [`winstream::Host`] exactly as `WindowHub`
//! uses it: window discovery, stream open, frame consumption, AX resize, SkyLight/HID
//! input injection, forced IDR keyframe, stream close, window frame restoration, and
//! `CGVirtualDisplay` teardown.
//!
//! Run manually on a desktop macOS session (moves/resizes the target window and
//! restores it on close or timeout):
//! ```bash
//! cargo run -p winstream --example smoke_macos -- --app TextEdit --seconds 4
//! ```

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "smoke_macos: macOS only (requires macOS ScreenCaptureKit, VideoToolbox, and Accessibility)"
    );
    println!(
        "{}",
        serde_json::json!({
            "ok": false,
            "error": "macOS only",
        })
    );
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    macos_smoke::run()
}

#[cfg(target_os = "macos")]
mod macos_smoke {
    use std::fmt::Display;
    use std::io::{self, Write as _};
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use objc2_core_graphics::{CGError, CGGetActiveDisplayList};
    use serde::Serialize;
    use tokio::sync::mpsc;
    use winstream::{
        ClosedPayload, CodecKind, EncoderBackend, ErrorPayload, Frame, FrameType, GeometryPayload,
        Host, HostConfig, KeyModifiers, LocalHost, MouseButton, StreamConfig, VideoConfigPayload,
        WindowBounds, WindowId, WindowInputEvent, WindowOpenReply, WindowOpenReq,
        WindowResizeResult,
    };

    const HARD_TIMEOUT: Duration = Duration::from_secs(60);
    const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);
    const INITIAL_MEDIA_TIMEOUT: Duration = Duration::from_secs(3);
    const IDR_TIMEOUT: Duration = Duration::from_secs(2);
    const VDISPLAY_TEARDOWN_TIMEOUT: Duration = Duration::from_secs(3);
    const RESTORE_POLL_TIMEOUT: Duration = Duration::from_secs(1);
    const TEARDOWN_POLL_INTERVAL: Duration = Duration::from_millis(50);
    const RESTORE_TOLERANCE_PT: f64 = 4.0;
    const TARGET_RESIZE_W: f64 = 900.0;
    const TARGET_RESIZE_H: f64 = 620.0;

    struct CliArgs {
        app: String,
        seconds: f64,
        data_dir: Option<PathBuf>,
        no_vdisplay: bool,
        type_text: String,
    }

    impl Default for CliArgs {
        fn default() -> Self {
            Self {
                app: "TextEdit".to_owned(),
                seconds: 4.0,
                data_dir: None,
                no_vdisplay: false,
                type_text: "hello from theuth".to_owned(),
            }
        }
    }

    enum ParseOutcome {
        Run(CliArgs),
        Help,
    }

    fn print_usage() {
        println!(
            "Usage: smoke_macos [OPTIONS]\n\
             \n\
             Options:\n\
               --app <substring>    Target application name substring (default: \"TextEdit\")\n\
               --seconds <n>        Seconds to consume video frames (default: 4)\n\
               --data-dir <path>    Directory for window-pane-restore.json (default: temp dir)\n\
               --no-vdisplay        Disable virtual display if supported by HostConfig\n\
               --type <text>        Text to send via TypeText (default: \"hello from theuth\")\n\
               -h, --help           Show this help message"
        );
    }

    fn parse_args() -> Result<ParseOutcome, String> {
        let mut args = CliArgs::default();
        let mut iter = std::env::args().skip(1);

        while let Some(arg) = iter.next() {
            if arg == "-h" || arg == "--help" {
                return Ok(ParseOutcome::Help);
            }
            if arg == "--no-vdisplay" {
                args.no_vdisplay = true;
                continue;
            }

            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v.to_owned())),
                None => (arg.as_str(), None),
            };

            let take_value = |iter: &mut std::iter::Skip<std::env::Args>,
                              flag: &str,
                              inline: Option<String>|
             -> Result<String, String> {
                match inline {
                    Some(v) => Ok(v),
                    None => iter
                        .next()
                        .ok_or_else(|| format!("missing value for {flag}")),
                }
            };

            match flag {
                "--app" => {
                    args.app = take_value(&mut iter, flag, inline_val)?;
                    if args.app.is_empty() {
                        return Err("--app must not be empty".to_owned());
                    }
                }
                "--seconds" => {
                    let raw = take_value(&mut iter, flag, inline_val)?;
                    let secs = raw
                        .parse::<f64>()
                        .map_err(|_| format!("invalid --seconds value {raw:?}"))?;
                    if !secs.is_finite() || secs < 0.0 {
                        return Err(format!(
                            "--seconds must be a finite non-negative number, got {raw:?}"
                        ));
                    }
                    args.seconds = secs;
                }
                "--data-dir" => {
                    let raw = take_value(&mut iter, flag, inline_val)?;
                    if raw.is_empty() {
                        return Err("--data-dir must not be empty".to_owned());
                    }
                    args.data_dir = Some(PathBuf::from(raw));
                }
                "--type" => {
                    args.type_text = take_value(&mut iter, flag, inline_val)?;
                }
                other => {
                    return Err(format!(
                        "unknown argument: {other:?} (pass --help for usage)"
                    ));
                }
            }
        }

        Ok(ParseOutcome::Run(args))
    }

    fn log_step(start: Instant, msg: impl Display) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let elapsed = start.elapsed().as_secs_f64();
        println!(
            "[{}.{:03} +{elapsed:06.3}s] {msg}",
            now.as_secs(),
            now.subsec_millis()
        );
        let _ = io::stdout().flush();
    }

    fn active_display_ids() -> Result<Vec<u32>, String> {
        let mut ids = [0u32; 32];
        let mut count = 0u32;
        // SAFETY: `ids` has capacity 32; `count` receives the active display count.
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if err != CGError::Success {
            return Err(format!("CGGetActiveDisplayList failed: {err:?}"));
        }
        Ok(ids[..(count as usize).min(ids.len())].to_vec())
    }

    #[derive(Debug, Clone, Serialize)]
    struct ReportConfig {
        app_filter: String,
        seconds: f64,
        data_dir: String,
        no_vdisplay_requested: bool,
        no_vdisplay_supported: bool,
        type_text: String,
    }

    #[derive(Debug, Clone, Serialize)]
    struct TargetWindowReport {
        window_id: String,
        app: String,
        title: String,
        pid: u32,
        original_bounds: WindowBounds,
    }

    #[derive(Debug, Clone, Default, Serialize)]
    struct FrameCounts {
        video_config: u64,
        video_key: u64,
        video_delta: u64,
        jpeg_frame: u64,
        geometry: u64,
        error: u64,
        closed: u64,
    }

    #[derive(Debug, Clone, Default, Serialize)]
    struct SmokeChecks {
        window_found: bool,
        stream_opened: bool,
        initial_media_within_3s: bool,
        stream_not_closed_early: bool,
        no_fatal_error_frames: bool,
        resize_called: bool,
        input_click: bool,
        input_type: bool,
        idr_keyframe_within_2s: bool,
        stream_closed: bool,
        restored_to_original_frame: bool,
        vdisplay_gone: bool,
    }

    impl SmokeChecks {
        fn all_passed(&self) -> bool {
            self.window_found
                && self.stream_opened
                && self.initial_media_within_3s
                && self.stream_not_closed_early
                && self.no_fatal_error_frames
                && self.resize_called
                && self.input_click
                && self.input_type
                && self.idr_keyframe_within_2s
                && self.stream_closed
                && self.restored_to_original_frame
                && self.vdisplay_gone
        }
    }

    #[derive(Debug, Clone, Serialize)]
    struct SmokeReport {
        ok: bool,
        elapsed_ms: u64,
        timed_out: bool,
        error: Option<String>,
        config: ReportConfig,
        target_window: Option<TargetWindowReport>,
        stream_meta: Option<WindowOpenReply>,
        frames: FrameCounts,
        first_video_config_codec: Option<String>,
        first_video_config_extradata_bytes: Option<usize>,
        first_keyframe_bytes: Option<usize>,
        first_jpeg_bytes: Option<usize>,
        last_error_frame: Option<String>,
        last_closed_reason: Option<String>,
        resize_result: Option<WindowResizeResult>,
        input_click_ok: Option<bool>,
        input_type_ok: Option<bool>,
        idr_latency_ms: Option<u64>,
        idr_keyframe_bytes: Option<usize>,
        displays_before: Vec<u32>,
        displays_during: Vec<u32>,
        displays_after: Vec<u32>,
        vdisplay_gone_ms: Option<u64>,
        close_stream_ms: Option<u64>,
        after_bounds: Option<WindowBounds>,
        restore_delta_pt: Option<[f64; 4]>,
        checks: SmokeChecks,
    }

    impl SmokeReport {
        fn new(config: ReportConfig) -> Self {
            Self {
                ok: false,
                elapsed_ms: 0,
                timed_out: false,
                error: None,
                config,
                target_window: None,
                stream_meta: None,
                frames: FrameCounts::default(),
                first_video_config_codec: None,
                first_video_config_extradata_bytes: None,
                first_keyframe_bytes: None,
                first_jpeg_bytes: None,
                last_error_frame: None,
                last_closed_reason: None,
                resize_result: None,
                input_click_ok: None,
                input_type_ok: None,
                idr_latency_ms: None,
                idr_keyframe_bytes: None,
                displays_before: Vec::new(),
                displays_during: Vec::new(),
                displays_after: Vec::new(),
                vdisplay_gone_ms: None,
                close_stream_ms: None,
                after_bounds: None,
                restore_delta_pt: None,
                checks: SmokeChecks {
                    stream_not_closed_early: true,
                    no_fatal_error_frames: true,
                    ..SmokeChecks::default()
                },
            }
        }
    }

    struct StreamState {
        effective_codec: CodecKind,
        closed_early: bool,
    }

    fn record_frame(
        start: Instant,
        report_lock: &Arc<Mutex<SmokeReport>>,
        stream_state: &mut StreamState,
        frame: &Frame,
    ) {
        let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
        match frame.header.frame_type {
            FrameType::VideoConfig => {
                rep.frames.video_config += 1;
                match VideoConfigPayload::decode(&frame.payload) {
                    Ok(cfg) => {
                        if rep.first_video_config_codec.is_none() {
                            log_step(
                                start,
                                format!(
                                    "received first VideoConfig: codec={} extradata={}B ({}x{})",
                                    cfg.codec,
                                    cfg.extradata.len(),
                                    frame.header.width_px,
                                    frame.header.height_px
                                ),
                            );
                            rep.first_video_config_codec = Some(cfg.codec);
                            rep.first_video_config_extradata_bytes = Some(cfg.extradata.len());
                        }
                    }
                    Err(e) => {
                        log_step(
                            start,
                            format!("warning: malformed VideoConfig payload: {e}"),
                        );
                    }
                }
            }
            FrameType::VideoKey => {
                rep.frames.video_key += 1;
                if rep.first_keyframe_bytes.is_none() {
                    rep.first_keyframe_bytes = Some(frame.payload.len());
                    log_step(
                        start,
                        format!(
                            "received first VideoKey: gop={} seq={} size={}B ({}x{} logical={}x{})",
                            frame.header.gop_id,
                            frame.header.seq,
                            frame.payload.len(),
                            frame.header.width_px,
                            frame.header.height_px,
                            frame.header.logical_w,
                            frame.header.logical_h
                        ),
                    );
                }
            }
            FrameType::VideoDelta => {
                rep.frames.video_delta += 1;
            }
            FrameType::JpegFrame => {
                rep.frames.jpeg_frame += 1;
                if rep.first_jpeg_bytes.is_none() {
                    rep.first_jpeg_bytes = Some(frame.payload.len());
                    log_step(
                        start,
                        format!(
                            "received first JpegFrame: seq={} size={}B ({}x{})",
                            frame.header.seq,
                            frame.payload.len(),
                            frame.header.width_px,
                            frame.header.height_px
                        ),
                    );
                }
            }
            FrameType::Geometry => {
                rep.frames.geometry += 1;
                if let Ok(geom) = serde_json::from_slice::<GeometryPayload>(&frame.payload)
                    && geom.capabilities.encoder == EncoderBackend::Jpeg
                    && stream_state.effective_codec != CodecKind::Jpeg
                {
                    log_step(start, "Geometry reported runtime fallback to JPEG encoder");
                    stream_state.effective_codec = CodecKind::Jpeg;
                }
            }
            FrameType::Error => {
                rep.frames.error += 1;
                match serde_json::from_slice::<ErrorPayload>(&frame.payload) {
                    Ok(err_payload) => {
                        log_step(
                            start,
                            format!(
                                "received Error frame (recoverable={}): {}",
                                err_payload.recoverable, err_payload.message
                            ),
                        );
                        rep.last_error_frame = Some(err_payload.message);
                        if !err_payload.recoverable {
                            rep.checks.no_fatal_error_frames = false;
                        }
                    }
                    Err(e) => {
                        log_step(start, format!("received unparseable Error frame: {e}"));
                        rep.checks.no_fatal_error_frames = false;
                    }
                }
            }
            FrameType::Closed => {
                rep.frames.closed += 1;
                let reason = serde_json::from_slice::<ClosedPayload>(&frame.payload)
                    .map(|p| p.reason)
                    .unwrap_or_else(|_| "unknown".to_owned());
                log_step(start, format!("received Closed frame: reason={reason}"));
                rep.last_closed_reason = Some(reason);
                rep.checks.stream_not_closed_early = false;
                stream_state.closed_early = true;
            }
            FrameType::ClientControl => {}
        }
    }

    fn is_initial_media_ready(
        report_lock: &Arc<Mutex<SmokeReport>>,
        effective_codec: CodecKind,
    ) -> bool {
        let rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
        match effective_codec {
            CodecKind::Jpeg => rep.frames.jpeg_frame > 0,
            CodecKind::Avc1 | CodecKind::Hvc1 => {
                rep.frames.video_config > 0 && rep.frames.video_key > 0
            }
        }
    }

    fn drain_pending_frames(
        start: Instant,
        report_lock: &Arc<Mutex<SmokeReport>>,
        stream_state: &mut StreamState,
        frames: &mut mpsc::Receiver<Frame>,
    ) {
        while let Ok(frame) = frames.try_recv() {
            record_frame(start, report_lock, stream_state, &frame);
        }
    }

    async fn run_smoke_sequence(
        start: Instant,
        args: &CliArgs,
        host: Arc<dyn Host>,
        report_lock: Arc<Mutex<SmokeReport>>,
        active_stream_id: Arc<Mutex<Option<String>>>,
    ) -> Result<(), String> {
        // Step 1: Capture baseline display list.
        let displays_before = active_display_ids()?;
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.displays_before = displays_before.clone();
        }
        log_step(
            start,
            format!(
                "step 1: host ready (platform={:?}, driver_host={:?}, active_displays={:?})",
                host.platform(),
                host.driver_host(),
                displays_before
            ),
        );

        // Step 2: list_windows and pick first non-minimized window whose app contains --app.
        log_step(
            start,
            format!(
                "step 2: listing windows matching app substring {:?}",
                args.app
            ),
        );
        let windows = host
            .list_windows(Some(&args.app))
            .await
            .map_err(|e| format!("list_windows failed: {e}"))?;
        let needle = args.app.to_ascii_lowercase();
        let target = windows
            .into_iter()
            .find(|w| !w.minimized && w.app.to_ascii_lowercase().contains(&needle))
            .ok_or_else(|| {
                format!(
                    "no non-minimized window found whose app contains {:?}",
                    args.app
                )
            })?;
        let orig_bounds = target.bounds.ok_or_else(|| {
            format!(
                "selected window {} ({:?}) has no bounds",
                target.window_id, target.title
            )
        })?;

        log_step(
            start,
            format!(
                "step 2: selected window id={} app={:?} title={:?} pid={} bounds=({:.1}, {:.1}, {:.1}x{:.1})",
                target.window_id,
                target.app,
                target.title,
                target.pid,
                orig_bounds.x,
                orig_bounds.y,
                orig_bounds.width,
                orig_bounds.height
            ),
        );
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.target_window = Some(TargetWindowReport {
                window_id: target.window_id.to_string(),
                app: target.app.clone(),
                title: target.title.clone(),
                pid: target.pid,
                original_bounds: orig_bounds,
            });
            rep.checks.window_found = true;
        }

        // Step 3: open_stream with codecs [Avc1, Jpeg], fps 30, max_edge 1440.
        log_step(
            start,
            format!(
                "step 3: opening stream for {} (codecs=[avc1, jpeg], fps=30, max_edge=1440)",
                target.window_id
            ),
        );
        let open_req = WindowOpenReq {
            window_id: target.window_id.to_string(),
            engine: None,
            codecs: vec![CodecKind::Avc1, CodecKind::Jpeg],
            prefer_hevc: false,
            max_edge: Some(1440),
            fps: Some(30),
            scale: None,
        };
        let stream_cfg = StreamConfig::from_req(&open_req, false, true);
        let opened = host
            .open_stream(&target.window_id, stream_cfg)
            .await
            .map_err(|e| format!("open_stream failed: {e}"))?;

        let stream_id = opened.meta.stream_id.clone();
        {
            let mut guard = active_stream_id.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(stream_id.clone());
        }

        let open_reply = opened
            .meta
            .clone()
            .into_open_reply(None, true, host.driver_host());
        let displays_during = active_display_ids().unwrap_or_default();
        let used_vdisplay = !open_reply.degraded_inplace;
        log_step(
            start,
            format!(
                "step 3: StreamMeta/WindowOpenReply: stream_id={} codec={:?} encoder={:?} control_mode={:?} degraded_inplace={} dims={}x{} logical={:.1}x{:.1} scale={} capabilities={:?} active_displays={:?}",
                open_reply.stream_id,
                open_reply.codec,
                open_reply.capabilities.encoder,
                open_reply.control_mode,
                open_reply.degraded_inplace,
                open_reply.width_px,
                open_reply.height_px,
                open_reply.logical_w,
                open_reply.logical_h,
                open_reply.scale,
                open_reply.capabilities,
                displays_during
            ),
        );
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.stream_meta = Some(open_reply.clone());
            rep.displays_during = displays_during.clone();
            rep.checks.stream_opened = true;
        }

        let mut frames = opened.frames;
        let mut stream_state = StreamState {
            effective_codec: open_reply.codec,
            closed_early: false,
        };

        // Step 4: Consume frames for --seconds; enforce VideoConfig+VideoKey (or JpegFrame) within 3 s.
        let consume_dur = Duration::from_secs_f64(args.seconds);
        let consume_start = Instant::now();
        let consume_deadline = consume_start + consume_dur;
        let first_media_deadline = consume_start + INITIAL_MEDIA_TIMEOUT;
        log_step(
            start,
            format!(
                "step 4: consuming frames for {:.2}s (startup media deadline: 3s)",
                args.seconds
            ),
        );

        let mut initial_media_ok = false;
        let mut step4_err: Option<String> = None;

        loop {
            let now = Instant::now();
            if !initial_media_ok
                && is_initial_media_ready(&report_lock, stream_state.effective_codec)
            {
                initial_media_ok = true;
                let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                rep.checks.initial_media_within_3s = true;
            }
            if !initial_media_ok && now >= first_media_deadline {
                step4_err = Some(format!(
                    "no initial {:?} media (VideoConfig+VideoKey or JpegFrame) arrived within {}s",
                    stream_state.effective_codec,
                    INITIAL_MEDIA_TIMEOUT.as_secs()
                ));
                break;
            }
            if now >= consume_deadline || stream_state.closed_early {
                break;
            }

            let wait_until = if initial_media_ok {
                consume_deadline
            } else {
                consume_deadline.min(first_media_deadline)
            };

            match tokio::time::timeout_at(tokio::time::Instant::from_std(wait_until), frames.recv())
                .await
            {
                Ok(Some(frame)) => {
                    record_frame(start, &report_lock, &mut stream_state, &frame);
                }
                Ok(None) => {
                    log_step(start, "step 4: frame channel closed unexpectedly");
                    let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                    rep.checks.stream_not_closed_early = false;
                    stream_state.closed_early = true;
                    step4_err = Some("frame stream channel closed prematurely".to_owned());
                    break;
                }
                Err(_) => {
                    // Timeout reached; re-evaluate loop exit conditions on next iteration.
                }
            }
        }

        if !initial_media_ok && is_initial_media_ready(&report_lock, stream_state.effective_codec) {
            initial_media_ok = true;
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.checks.initial_media_within_3s = true;
        }
        if !initial_media_ok && step4_err.is_none() {
            step4_err = Some(format!(
                "no initial {:?} media (VideoConfig+VideoKey or JpegFrame) arrived during consume window",
                stream_state.effective_codec
            ));
        }

        {
            let rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            log_step(
                start,
                format!(
                    "step 4: counts config={} key={} delta={} jpeg={} geometry={} error={} closed={} first_codec={:?} first_key_bytes={:?}",
                    rep.frames.video_config,
                    rep.frames.video_key,
                    rep.frames.video_delta,
                    rep.frames.jpeg_frame,
                    rep.frames.geometry,
                    rep.frames.error,
                    rep.frames.closed,
                    rep.first_video_config_codec,
                    rep.first_keyframe_bytes
                ),
            );
        }

        if let Some(err) = step4_err {
            return Err(err);
        }

        // Step 5: resize_window -> click centre + TypeText -> request_idr + confirm VideoKey within 2 s.
        log_step(
            start,
            format!(
                "step 5a: resizing {} to {:.0}x{:.0}",
                target.window_id, TARGET_RESIZE_W, TARGET_RESIZE_H
            ),
        );
        let resize_res = host
            .resize_window(&target.window_id, TARGET_RESIZE_W, TARGET_RESIZE_H)
            .await
            .map_err(|e| format!("resize_window failed: {e}"))?;
        log_step(
            start,
            format!(
                "step 5a: WindowResizeResult requested={:.1}x{:.1} actual={:.1}x{:.1} clamped={}",
                resize_res.requested_w,
                resize_res.requested_h,
                resize_res.actual_w,
                resize_res.actual_h,
                resize_res.clamped
            ),
        );
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.resize_result = Some(resize_res);
            rep.checks.resize_called = true;
        }

        let cx = if resize_res.actual_w > 1.0 {
            resize_res.actual_w * 0.5
        } else {
            TARGET_RESIZE_W * 0.5
        };
        let cy = if resize_res.actual_h > 1.0 {
            resize_res.actual_h * 0.5
        } else {
            TARGET_RESIZE_H * 0.5
        };

        log_step(
            start,
            format!("step 5b: sending left click at window centre ({cx:.1}, {cy:.1})"),
        );
        let move_reply = host
            .send_input(&target.window_id, WindowInputEvent::Move { x: cx, y: cy })
            .await
            .map_err(|e| format!("send_input(Move) failed: {e}"))?;
        let down_reply = host
            .send_input(
                &target.window_id,
                WindowInputEvent::MouseDown {
                    x: cx,
                    y: cy,
                    button: MouseButton::Left,
                    click_count: 1,
                    modifiers: KeyModifiers::default(),
                },
            )
            .await
            .map_err(|e| format!("send_input(MouseDown) failed: {e}"))?;
        tokio::time::sleep(Duration::from_millis(30)).await;
        let up_reply = host
            .send_input(
                &target.window_id,
                WindowInputEvent::MouseUp {
                    x: cx,
                    y: cy,
                    button: MouseButton::Left,
                    click_count: 1,
                    modifiers: KeyModifiers::default(),
                },
            )
            .await
            .map_err(|e| format!("send_input(MouseUp) failed: {e}"))?;
        let click_ok = move_reply.ok && down_reply.ok && up_reply.ok;
        log_step(
            start,
            format!(
                "step 5b: click result ok={click_ok} (move={}, down={}, up={}, occluded={:?})",
                move_reply.ok, down_reply.ok, up_reply.ok, down_reply.occluded_by_self
            ),
        );
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.input_click_ok = Some(click_ok);
            rep.checks.input_click = click_ok;
        }

        tokio::time::sleep(Duration::from_millis(50)).await;
        log_step(
            start,
            format!("step 5c: sending TypeText {:?}", args.type_text),
        );
        let type_reply = host
            .send_input(
                &target.window_id,
                WindowInputEvent::TypeText {
                    text: args.type_text.clone(),
                },
            )
            .await
            .map_err(|e| format!("send_input(TypeText) failed: {e}"))?;
        log_step(
            start,
            format!("step 5c: TypeText result ok={}", type_reply.ok),
        );
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.input_type_ok = Some(type_reply.ok);
            rep.checks.input_type = type_reply.ok;
        }

        // Drain already-queued frames before issuing request_idr so we observe a fresh keyframe.
        drain_pending_frames(start, &report_lock, &mut stream_state, &mut frames);

        log_step(
            start,
            format!(
                "step 5d: requesting IDR on {} (timeout 2s)",
                target.window_id
            ),
        );
        let idr_sent_at = Instant::now();
        host.request_idr(&target.window_id)
            .await
            .map_err(|e| format!("request_idr failed: {e}"))?;

        let idr_deadline = idr_sent_at + IDR_TIMEOUT;
        let mut idr_confirmed = false;
        while Instant::now() < idr_deadline && !stream_state.closed_early {
            match tokio::time::timeout_at(
                tokio::time::Instant::from_std(idr_deadline),
                frames.recv(),
            )
            .await
            {
                Ok(Some(frame)) => {
                    record_frame(start, &report_lock, &mut stream_state, &frame);
                    let matched = match stream_state.effective_codec {
                        CodecKind::Jpeg => frame.header.frame_type == FrameType::JpegFrame,
                        CodecKind::Avc1 | CodecKind::Hvc1 => {
                            frame.header.frame_type == FrameType::VideoKey
                        }
                    };
                    if matched {
                        let latency_ms = idr_sent_at.elapsed().as_millis() as u64;
                        log_step(
                            start,
                            format!(
                                "step 5d: confirmed fresh {:?} after request_idr in {latency_ms}ms (gop={} seq={} size={}B)",
                                frame.header.frame_type,
                                frame.header.gop_id,
                                frame.header.seq,
                                frame.payload.len()
                            ),
                        );
                        let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                        rep.idr_latency_ms = Some(latency_ms);
                        rep.idr_keyframe_bytes = Some(frame.payload.len());
                        rep.checks.idr_keyframe_within_2s = true;
                        idr_confirmed = true;
                        break;
                    }
                }
                Ok(None) => {
                    log_step(start, "step 5d: frame channel closed while waiting for IDR");
                    let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                    rep.checks.stream_not_closed_early = false;
                    break;
                }
                Err(_) => break,
            }
        }
        if !idr_confirmed {
            log_step(
                start,
                "step 5d: FAIL: no new VideoKey arrived within 2s of request_idr",
            );
        }

        // Step 6: close_stream, poll up to 3 s for virtual display teardown, and check restored bounds (4 pt tolerance).
        log_step(start, format!("step 6: closing stream {stream_id}"));
        {
            let mut guard = active_stream_id.lock().unwrap_or_else(|e| e.into_inner());
            guard.take();
        }
        let close_started_at = Instant::now();
        host.close_stream(&stream_id)
            .await
            .map_err(|e| format!("close_stream failed: {e}"))?;
        let close_stream_ms = close_started_at.elapsed().as_millis() as u64;
        let close_returned_at = Instant::now();
        drop(frames);
        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.checks.stream_closed = true;
            rep.close_stream_ms = Some(close_stream_ms);
        }
        log_step(
            start,
            format!(
                "step 6: close_stream returned in {close_stream_ms}ms; polling up to {}s for virtual display teardown and window restore",
                VDISPLAY_TEARDOWN_TIMEOUT.as_secs()
            ),
        );

        verify_restore_and_displays(
            start,
            close_started_at,
            close_returned_at,
            &host,
            &target.window_id,
            orig_bounds,
            used_vdisplay,
            &displays_before,
            &displays_during,
            &report_lock,
        )
        .await?;

        log_step(start, "step 6: calling host.shutdown()");
        if let Err(e) = host.shutdown().await {
            log_step(
                start,
                format!("warning: host.shutdown() returned error: {e}"),
            );
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_restore_and_displays(
        start: Instant,
        close_started_at: Instant,
        close_returned_at: Instant,
        host: &Arc<dyn Host>,
        target_id: &WindowId,
        orig_bounds: WindowBounds,
        used_vdisplay: bool,
        displays_before: &[u32],
        displays_during: &[u32],
        report_lock: &Arc<Mutex<SmokeReport>>,
    ) -> Result<(), String> {
        let added_during: Vec<u32> = displays_during
            .iter()
            .copied()
            .filter(|id| !displays_before.contains(id))
            .collect();

        // Poll up to 3 s after close_stream for the virtual display to disappear.
        let mut displays_after: Vec<u32>;
        let mut vdisplay_gone_ms: Option<u64> = None;
        let vdisplay_gone_ok = if used_vdisplay {
            let poll_deadline = close_returned_at + VDISPLAY_TEARDOWN_TIMEOUT;
            let mut ok = false;
            let mut lingering: Vec<u32>;
            loop {
                displays_after = active_display_ids()?;
                lingering = added_during
                    .iter()
                    .copied()
                    .filter(|id| displays_after.contains(id))
                    .collect();
                if displays_after.len() <= displays_before.len() && lingering.is_empty() {
                    ok = true;
                    vdisplay_gone_ms = Some(close_returned_at.elapsed().as_millis() as u64);
                    break;
                }
                if Instant::now() >= poll_deadline {
                    break;
                }
                tokio::time::sleep(TEARDOWN_POLL_INTERVAL).await;
            }
            let total_ms = close_started_at.elapsed().as_millis() as u64;
            let verdict = if ok { "PASS" } else { "FAIL" };
            let timing = match vdisplay_gone_ms {
                Some(post_ms) => format!("post_close={post_ms}ms, total={total_ms}ms"),
                None => format!(
                    "timed_out_after={}ms",
                    VDISPLAY_TEARDOWN_TIMEOUT.as_millis()
                ),
            };
            log_step(
                start,
                format!(
                    "step 6: {verdict}: virtual display gone ({timing}; before={} {:?}, during={} {:?}, after={} {:?}, lingering={:?})",
                    displays_before.len(),
                    displays_before,
                    displays_during.len(),
                    displays_during,
                    displays_after.len(),
                    displays_after,
                    lingering
                ),
            );
            ok
        } else {
            displays_after = active_display_ids()?;
            log_step(
                start,
                format!(
                    "step 6: PASS: no virtual display used (degraded_inplace=true; displays before={} after={})",
                    displays_before.len(),
                    displays_after.len()
                ),
            );
            true
        };

        // Poll briefly (up to 1 s) for window bounds to settle back to the original frame.
        let restore_deadline = Instant::now() + RESTORE_POLL_TIMEOUT;
        let mut after_bounds: Option<WindowBounds>;
        let mut restored_ok;
        let mut delta: Option<[f64; 4]>;
        loop {
            let after_windows = host
                .list_windows(None)
                .await
                .map_err(|e| format!("post-close list_windows failed: {e}"))?;
            let after_win = after_windows
                .into_iter()
                .find(|w| &w.window_id == target_id);
            after_bounds = after_win.as_ref().and_then(|w| w.bounds);

            if let Some(b) = after_bounds {
                let dx = (b.x - orig_bounds.x).abs();
                let dy = (b.y - orig_bounds.y).abs();
                let dw = (b.width - orig_bounds.width).abs();
                let dh = (b.height - orig_bounds.height).abs();
                let ok = dx <= RESTORE_TOLERANCE_PT
                    && dy <= RESTORE_TOLERANCE_PT
                    && dw <= RESTORE_TOLERANCE_PT
                    && dh <= RESTORE_TOLERANCE_PT;
                restored_ok = ok;
                delta = Some([dx, dy, dw, dh]);
                if ok || Instant::now() >= restore_deadline {
                    break;
                }
            } else {
                restored_ok = false;
                delta = None;
                if Instant::now() >= restore_deadline {
                    break;
                }
            }
            tokio::time::sleep(TEARDOWN_POLL_INTERVAL).await;
        }

        match (after_bounds, delta) {
            (Some(b), Some([dx, dy, dw, dh])) => {
                let verdict = if restored_ok { "PASS" } else { "FAIL" };
                log_step(
                    start,
                    format!(
                        "step 6: {verdict}: restored to original frame (orig=({:.1}, {:.1}, {:.1}x{:.1}), after=({:.1}, {:.1}, {:.1}x{:.1}), delta=({dx:.1}, {dy:.1}, {dw:.1}, {dh:.1}), tol={RESTORE_TOLERANCE_PT:.1}pt)",
                        orig_bounds.x,
                        orig_bounds.y,
                        orig_bounds.width,
                        orig_bounds.height,
                        b.x,
                        b.y,
                        b.width,
                        b.height
                    ),
                );
            }
            _ => {
                log_step(
                    start,
                    format!(
                        "step 6: FAIL: restored to original frame (window {target_id} missing or bounds unavailable after close)"
                    ),
                );
            }
        }

        {
            let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
            rep.after_bounds = after_bounds;
            rep.restore_delta_pt = delta;
            rep.displays_after = displays_after;
            rep.vdisplay_gone_ms = vdisplay_gone_ms;
            rep.checks.restored_to_original_frame = restored_ok;
            rep.checks.vdisplay_gone = vdisplay_gone_ok;
        }

        Ok(())
    }

    async fn emergency_cleanup(
        start: Instant,
        host: &Arc<dyn Host>,
        active_stream_id: &Arc<Mutex<Option<String>>>,
    ) {
        let pending_stream = {
            let mut guard = active_stream_id.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        let cleanup = async {
            if let Some(sid) = pending_stream {
                log_step(
                    start,
                    format!("cleanup: closing active stream {sid} to restore window"),
                );
                if let Err(e) = host.close_stream(&sid).await {
                    log_step(start, format!("cleanup: close_stream error: {e}"));
                }
            }
            log_step(
                start,
                "cleanup: running host.shutdown() to restore windows and tear down vdisplay",
            );
            if let Err(e) = host.shutdown().await {
                log_step(start, format!("cleanup: host.shutdown() error: {e}"));
            }
        };

        if tokio::time::timeout(CLEANUP_TIMEOUT, cleanup)
            .await
            .is_err()
        {
            log_step(
                start,
                format!(
                    "cleanup: timed out after {}s waiting for window restore/shutdown",
                    CLEANUP_TIMEOUT.as_secs()
                ),
            );
        }
    }

    pub fn run() -> ExitCode {
        let start = Instant::now();
        let args = match parse_args() {
            Ok(ParseOutcome::Help) => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            Ok(ParseOutcome::Run(args)) => args,
            Err(err) => {
                eprintln!("smoke_macos: {err}");
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": false,
                        "error": err,
                    })
                );
                return ExitCode::FAILURE;
            }
        };

        let temp_dir_guard = if args.data_dir.is_none() {
            match tempfile::tempdir() {
                Ok(dir) => Some(dir),
                Err(e) => {
                    let msg = format!("failed to create temp data dir: {e}");
                    eprintln!("smoke_macos: {msg}");
                    println!("{}", serde_json::json!({ "ok": false, "error": msg }));
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };

        let data_dir = args.data_dir.clone().unwrap_or_else(|| {
            temp_dir_guard
                .as_ref()
                .expect("tempdir created")
                .path()
                .to_path_buf()
        });

        let report_cfg = ReportConfig {
            app_filter: args.app.clone(),
            seconds: args.seconds,
            data_dir: data_dir.display().to_string(),
            no_vdisplay_requested: args.no_vdisplay,
            no_vdisplay_supported: false,
            type_text: args.type_text.clone(),
        };

        log_step(
            start,
            format!(
                "step 1: starting macOS smoke harness (app={:?}, seconds={}, data_dir={}, hard_timeout={}s)",
                args.app,
                args.seconds,
                data_dir.display(),
                HARD_TIMEOUT.as_secs()
            ),
        );
        if args.no_vdisplay {
            log_step(
                start,
                "step 1: note: --no-vdisplay requested, but HostConfig does not currently expose a macOS CGVirtualDisplay disable toggle; proceeding with default macOS HostConfig",
            );
        }

        let mut host_cfg = HostConfig::new(data_dir);
        if args.no_vdisplay {
            host_cfg.windows_vdd_auto = false;
        }

        let report_lock = Arc::new(Mutex::new(SmokeReport::new(report_cfg)));
        let host: Arc<dyn Host> = match LocalHost::new(host_cfg) {
            Ok(h) => Arc::new(h),
            Err(e) => {
                let msg = format!("LocalHost::new failed: {e}");
                log_step(start, format!("fatal: {msg}"));
                let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                rep.elapsed_ms = start.elapsed().as_millis() as u64;
                rep.error = Some(msg);
                println!(
                    "{}",
                    serde_json::to_string(&*rep).unwrap_or_else(|_| "{\"ok\":false}".to_owned())
                );
                return ExitCode::FAILURE;
            }
        };

        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let msg = format!("failed to build tokio runtime: {e}");
                log_step(start, format!("fatal: {msg}"));
                let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                rep.elapsed_ms = start.elapsed().as_millis() as u64;
                rep.error = Some(msg);
                println!(
                    "{}",
                    serde_json::to_string(&*rep).unwrap_or_else(|_| "{\"ok\":false}".to_owned())
                );
                return ExitCode::FAILURE;
            }
        };

        let active_stream_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let ok = rt.block_on(async {
            let smoke_fut = run_smoke_sequence(
                start,
                &args,
                Arc::clone(&host),
                Arc::clone(&report_lock),
                Arc::clone(&active_stream_id),
            );

            let run_outcome: Result<(), (bool, String)> = tokio::select! {
                res = smoke_fut => res.map_err(|e| (false, e)),
                () = tokio::time::sleep(HARD_TIMEOUT) => {
                    Err((
                        true,
                        format!("hard overall timeout ({}s) exceeded", HARD_TIMEOUT.as_secs()),
                    ))
                }
                _ = tokio::signal::ctrl_c() => {
                    Err((false, "interrupted by Ctrl-C".to_owned()))
                }
            };

            if let Err((timed_out, msg)) = run_outcome {
                log_step(start, format!("error: {msg}"));
                {
                    let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                    rep.timed_out = timed_out;
                    rep.error = Some(msg);
                }
                emergency_cleanup(start, &host, &active_stream_id).await;
            }

            let final_rep = {
                let mut rep = report_lock.lock().unwrap_or_else(|e| e.into_inner());
                rep.elapsed_ms = start.elapsed().as_millis() as u64;
                rep.ok = !rep.timed_out && rep.error.is_none() && rep.checks.all_passed();
                rep.clone()
            };

            let json = serde_json::to_string(&final_rep).unwrap_or_else(|_| {
                "{\"ok\":false,\"error\":\"json serialization failed\"}".to_owned()
            });
            println!("{json}");
            let _ = io::stdout().flush();
            final_rep.ok
        });

        // Bounded runtime shutdown ensures a wedged blocking thread cannot hang process exit.
        rt.shutdown_timeout(Duration::from_secs(2));
        drop(temp_dir_guard);

        if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}
