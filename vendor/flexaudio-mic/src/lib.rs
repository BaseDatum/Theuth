//! flexaudio-mic — cross-platform microphone input backend using cpal.
//!
//! [`CpalMicBackend`] implements [`CaptureBackend`]. It reads raw interleaved `f32` frames
//! from an input device through cpal and pushes them to [`RawSink`] without blocking. It is
//! tested mainly on Linux/ALSA, but works on any OS supported by cpal.
//!
//! # Keep `cpal::Stream` on its owner thread because it is `!Send`
//! [`CaptureBackend`] requires `Send`, but [`cpal::Stream`] is `!Send` and cannot be stored
//! directly in the backend struct. [`start`](CpalMicBackend::start) spawns a thread that
//! builds and plays the stream, then parks until signaled to stop. That thread drops the
//! stream on shutdown, stopping capture. The struct stores only `Send` values (a stop flag,
//! [`JoinHandle`], and the cached format).
//!
//! ```no_run
//! use flexaudio_mic::CpalMicBackend;
//! use flexaudio_core::{CaptureBackend, RawSink, raw_ring};
//!
//! // Default input device (device_id = None). To choose a specific device, use
//! // `CpalMicBackend::new(Some("device name".into()))` (id = device name).
//! let mut backend = CpalMicBackend::new(None);
//! let (rate, channels) = backend.native_format();
//! let (prod, _cons) = raw_ring(rate as usize * channels as usize); // one second of audio
//! let sink = RawSink::new(prod, rate, channels);
//! backend.start(sink).unwrap();
//! // ... pop raw frames from _cons ...
//! backend.stop();
//! ```

#![warn(missing_docs)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, SampleFormat};

use flexaudio_core::backend::{CaptureBackend, RawSink};
use flexaudio_core::clock::monotonic_now_ns;
use flexaudio_core::types::{DeviceInfo, Error, Event, Result, SourceKind};
use flexaudio_core::{ErrorContext, ErrorGroup, Operation};

mod capture_owner;

mod callback_mailbox;
mod input_config;
#[cfg(target_os = "macos")]
mod mac_permission;
#[cfg(any(target_os = "macos", test))]
mod mac_policy;
mod permission;
#[cfg(target_os = "windows")]
mod windows_permission;
#[cfg(any(target_os = "windows", test))]
mod windows_policy;

#[cfg(windows)]
mod windows_keeper;

/// Fallback format `(48000 Hz, mono)` returned by
/// [`native_format`](CpalMicBackend::native_format) when no input device is available.
/// If no device exists at `start`, return [`Error::DeviceNotFound`].
const FALLBACK_FORMAT: (u32, u16) = (48_000, 1);

/// The only entry point that returns cpal's default host.
///
/// On Windows, cpal 0.16's process-wide WASAPI enumerator depends on the COM lifetime of the
/// STA thread that first creates it. Initialize the enumerator through a keeper before
/// returning the host, preventing a short-lived caller thread from becoming the first
/// creator. Other OSes skip the keeper and return `cpal::default_host()` as before.
fn cpal_default_host(purpose: permission::Purpose) -> Result<cpal::Host> {
    permission::query_after_preflight(
        || permission::preflight(purpose),
        || {
            #[cfg(windows)]
            windows_keeper::ensure()?;
            Ok(cpal::default_host())
        },
    )
}

/// Microphone input capture backend using cpal.
///
/// Reads raw interleaved `f32` frames from the default input device (`device_id = None`) or
/// from a device selected by name (`device_id = Some(id)`), then sends them to [`RawSink`].
/// See the module docs for details.
///
/// This type is `Send`. It stores only a stop flag, [`JoinHandle`], cached format, and
/// device_id; the `!Send` [`cpal::Stream`] stays on its owner thread.
pub struct CpalMicBackend {
    /// Stop signal for the owner thread. When `true`, it drops the stream and exits.
    stop_flag: Arc<AtomicBool>,
    /// Handle to the thread that owns the cpal stream (`Some` after start).
    handle: Option<JoinHandle<()>>,
    /// Native format queried and cached by `new`.
    native: (u32, u16),
    /// ID (device name) of the selected input device. `None` uses the default input device.
    device_id: Option<String>,
    /// Control-thread teardown notifications; callbacks never query consent.
    events: mpsc::Receiver<Event>,
    event_tx: mpsc::Sender<Event>,
    /// A retained terminal failure prevents restarting this backend instance.
    terminal_error: Option<Error>,
    /// Runtime failures are materialized on the control thread, never the callback.
    callback_errors: Arc<callback_mailbox::CallbackMailbox>,
    shutdown_result: Option<Result<()>>,
    pending_events: VecDeque<Event>,
}

impl CpalMicBackend {
    /// Create a microphone backend.
    ///
    /// `device_id`:
    /// - `None` → default input device (`host.default_input_device()`).
    /// - `Some(id)` → unique device in `host.input_devices()` where `device_name(device)? == id`
    ///   (id is a device name returned by [`list_devices`]).
    ///
    /// Query and cache the selected device's native format without requesting consent.
    /// This legacy infallible constructor retains any query failure as a terminal
    /// error and event; `start` returns that cause before opening capture. A failed
    /// query leaves a compatibility placeholder in `native_format`, never a format
    /// used for capture. Prefer [`try_new`](Self::try_new) for checked discovery
    /// after consent. macOS undecided or denied access fails before native queries.
    pub fn new(device_id: Option<String>) -> Self {
        // Preserve the existing nonprompting Windows capability check and fallback.
        #[cfg(target_os = "windows")]
        let purpose = permission::Purpose::Capture;
        #[cfg(not(target_os = "windows"))]
        let purpose = permission::Purpose::Enumeration;
        let queried = query_native_format(device_id.as_deref(), purpose);
        Self::from_query_result(device_id, queried)
    }

    /// Check OS microphone permission before discovering the device format.
    ///
    /// macOS prompts only when the main bundle declares a nonempty microphone
    /// usage description. Undecided consent without that metadata fails before
    /// querying the input format; grant access to the responsible host app or
    /// launch from an app bundle with that usage description, then retry. Windows checks
    /// the public microphone capability; unsupported queries defer to capture.
    /// A refused explicit prompt returns [`Error::PermissionDenied`]. An unanswered
    /// prompt returns an actionable [`Error::Backend`] after at most 30 seconds,
    /// without querying HAL or treating the unanswered prompt as a denial.
    pub fn try_new(device_id: Option<String>) -> Result<Self> {
        let native = query_native_format(device_id.as_deref(), permission::Purpose::Capture)?;
        Ok(Self::with_format(device_id, native))
    }

    fn from_query_result(device_id: Option<String>, queried: Result<(u32, u16)>) -> Self {
        match queried {
            Ok(native) => Self::with_format(device_id, native),
            Err(error) => {
                // The legacy constructor cannot return Result. Its placeholder
                // format is never used for capture: retain the cause before start.
                let mut backend = Self::with_format(device_id, FALLBACK_FORMAT);
                backend.terminal_error = Some(error.clone());
                backend
                    .pending_events
                    .push_back(Event::TerminalError { error });
                backend
            }
        }
    }

    fn with_format(device_id: Option<String>, native: (u32, u16)) -> Self {
        let (event_tx, events) = mpsc::channel();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let callback_errors = Arc::new(callback_mailbox::CallbackMailbox::new(stop_flag.clone()));
        Self {
            stop_flag,
            handle: None,
            native,
            device_id,
            events,
            event_tx,
            terminal_error: None,
            callback_errors,
            shutdown_result: None,
            pending_events: VecDeque::new(),
        }
    }

    fn teardown(&mut self) -> Result<()> {
        if let Some(result) = &self.shutdown_result {
            return result.clone();
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        let result = match self.handle.take() {
            Some(handle) => {
                handle.thread().unpark();
                handle.join().map_err(|_| {
                    Error::Backend("microphone capture owner panicked".into())
                        .with_context(ErrorContext::new(Operation::Join))
                })
            }
            None => Ok(()),
        };
        if let Err(error) = &result {
            let _ = self.event_tx.send(Event::ShutdownError {
                error: error.clone(),
            });
        }
        self.reconcile_events();
        self.shutdown_result = Some(result.clone());
        result
    }

    fn retain_terminal(&mut self, event: &Event) {
        if self.terminal_error.is_none() {
            self.terminal_error = match event {
                Event::PermissionDenied { permission, detail } => Some(Error::PermissionDenied {
                    permission: *permission,
                    detail: detail.clone(),
                }),
                Event::TerminalError { error } => Some(error.clone()),
                _ => None,
            };
        }
    }

    fn reconcile_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.retain_terminal(&event);
            self.pending_events.push_back(event);
        }
        if let Some(error) = self.callback_errors.take() {
            // cpal 0.18 (theuth patch): one `cpal::Error`; non-fatal kinds never reach the
            // mailbox (see `build_stream`'s error callback).
            let error = match error {
                callback_mailbox::CallbackFailure::Native(error)
                    if error.kind() == cpal::ErrorKind::DeviceNotAvailable =>
                {
                    Error::DeviceLost
                }
                callback_mailbox::CallbackFailure::Native(error) => {
                    Error::Backend(format!("microphone capture failed: {error}"))
                }
                callback_mailbox::CallbackFailure::Panicked => Error::Backend(
                    "microphone data callback panicked; reopen the stream and retry".into(),
                ),
            };
            let event = Event::TerminalError { error };
            self.retain_terminal(&event);
            self.pending_events.push_back(event);
        }
    }
}

/// The device's human-readable name, the selector `device_id` matches. cpal 0.18 (theuth patch)
/// dropped `Device::name()`; `description().name()` carries the same text.
fn device_name(device: &Device) -> std::result::Result<String, cpal::Error> {
    device.description().map(|d| d.name().to_owned())
}

impl Default for CpalMicBackend {
    fn default() -> Self {
        Self::new(None)
    }
}

/// Resolve the input device for `device_id` from the cpal host.
///
/// - `None` → `host.default_input_device()` (or [`Error::DeviceNotFound`] if unavailable).
/// - `Some(id)` → Return the unique name match, or reject ambiguous selection.
///
/// Query failures return Backend; DeviceNotFound means a complete lookup had no match.
fn resolve_input_device(host: &cpal::Host, device_id: Option<&str>) -> Result<Device> {
    match device_id {
        None => host.default_input_device().ok_or(Error::DeviceNotFound),
        Some(id) => {
            let devices = host.input_devices().map_err(|error| {
                input_config::query_failure("enumerate microphone devices", error)
            })?;
            let mut selected = None;
            for device in devices {
                let name = device_name(&device).map_err(|error| {
                    input_config::query_failure("query microphone device name", error)
                })?;
                if name == id {
                    if selected.is_some() {
                        return Err(Error::AmbiguousDeviceName);
                    }
                    selected = Some(device);
                }
            }
            selected.ok_or(Error::DeviceNotFound)
        }
    }
}

/// Query the selected input device's native format without fabricating a fallback.
/// Consent, host, selection, and configuration failures retain their typed cause.
fn query_native_format(
    device_id: Option<&str>,
    purpose: permission::Purpose,
) -> Result<(u32, u16)> {
    let host = cpal_default_host(purpose)?;
    let device = resolve_input_device(&host, device_id)?;
    flexaudio_core::inventory::require_device_format(input_config::discover(
        || {
            device.default_input_config().map_err(|error| {
                input_config::query_failure("query microphone input configuration", error)
            })
        },
        |config| (config.sample_rate(), config.channels()),
    ))
}

/// Enumerate input (microphone) devices, for the microphone portion of `devices()`.
///
/// Walk `host.input_devices()` and convert each device to [`DeviceInfo`]:
/// - `id` / `name`: cpal has no persistent device ID, so use the device name for both. The
///   index can change after reconnecting, while the name remains the same for the same setup.
/// - `sample_rate` / `channels`: from `default_input_config()`. For devices whose config
///   cannot be read: retain the entry with format_available=false and 0/0.
///   Apply the same positive-rate and channel-count validation as capture setup.
/// - `source_kind = Mic` / `is_loopback = false`.
/// - `is_default`: `true` when the name matches `host.default_input_device()`.
///
/// Return an empty `Vec` only after a successful query found no devices.
/// IDs may collide when multiple devices share a name, but cpal provides no more stable key,
/// so this is accepted.
/// macOS enumeration never prompts: undecided consent returns an actionable Backend
/// error before CPAL/HAL queries; denied/restricted access returns PermissionDenied.
/// Windows enumeration does not consult microphone capture capability; discovery
/// keeps its native query behavior independently of capture consent.
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    list_devices_with_namespaces()
        .map(|devices| devices.into_iter().map(|entry| entry.device).collect())
}

/// Enumerate CPAL microphone name selectors with their provider provenance.
/// IDs and discovery failures follow [`list_devices`]; the namespace describes
/// the selector domain and does not guarantee unique or persistent IDs.
pub fn list_devices_with_namespaces() -> Result<Vec<flexaudio_core::NamespacedDevice>> {
    let host = cpal_default_host(permission::Purpose::Enumeration)?;

    let default_name = host
        .default_input_device()
        .map(|device| device_name(&device))
        .and_then(std::result::Result::ok);
    let devices = host
        .input_devices()
        .map_err(|error| input_config::query_failure("enumerate microphone devices", error))?;

    let mut out = Vec::new();
    for device in devices {
        // CPAL exposes no separate ID; an unreadable identity cannot be selected.
        let Ok(name) = device_name(&device) else { continue };
        let format = input_config::discover(
            || {
                device.default_input_config().map_err(|error| {
                    input_config::query_failure("query microphone input configuration", error)
                })
            },
            |config| (config.sample_rate(), config.channels()),
        );
        out.push(microphone_device(name, format, default_name.as_deref()));
    }
    Ok(out)
}

fn microphone_device(
    name: String,
    format: Result<(u32, u16)>,
    default_name: Option<&str>,
) -> flexaudio_core::NamespacedDevice {
    let (sample_rate, channels, format_available) =
        flexaudio_core::inventory::device_format(format);
    let is_default = default_name == Some(name.as_str());
    flexaudio_core::NamespacedDevice::new(
        DeviceInfo {
            id: name.clone(),
            name,
            source_kind: SourceKind::Mic,
            sample_rate,
            channels,
            format_available,
            is_loopback: false,
            is_default,
        },
        flexaudio_core::DeviceIdNamespace::CpalDeviceName,
    )
}

#[cfg(test)]
mod namespace_tests {
    use super::*;

    #[test]
    fn microphone_enumeration_assigns_cpal_namespace_to_duplicate_names() {
        let entries = [Ok((44_100, 1)), Err(Error::DeviceLost)].map(|format| {
            microphone_device("duplicate input".into(), format, Some("duplicate input"))
        });
        for entry in &entries {
            assert_eq!(
                entry.id_namespace,
                flexaudio_core::DeviceIdNamespace::CpalDeviceName
            );
            assert_eq!(entry.device.id, "duplicate input");
            assert_eq!(entry.device.name, "duplicate input");
            assert_eq!(entry.device.source_kind, SourceKind::Mic);
            assert!(entry.device.is_default);
        }
        assert!(entries[0].device.format_available);
        assert!(!entries[1].device.format_available);
    }
}

impl CaptureBackend for CpalMicBackend {
    fn native_format(&self) -> (u32, u16) {
        input_config::sink_format(self.native)
    }

    fn start(&mut self, sink: RawSink) -> Result<()> {
        self.reconcile_events();
        if let Some(error) = self.terminal_error.as_ref() {
            return Err(error.clone());
        }
        // Do nothing if the owner thread is already alive (safe for repeated start calls).
        if self.handle.is_some() {
            return Ok(());
        }
        // Each owner receives a fresh stop flag and callback mailbox, so old
        // callback failures cannot close PCM on a later generation.
        self.stop_flag = Arc::new(AtomicBool::new(false));
        self.callback_errors = Arc::new(callback_mailbox::CallbackMailbox::new(
            self.stop_flag.clone(),
        ));

        let stop_flag = self.stop_flag.clone();
        // cpal::Device is !Send, so pass only the device_id string and resolve it on the thread.
        let device_id = self.device_id.clone();
        // Compare the device's real native format on the owner thread even when >2 channels
        // are advertised to the sink as downmixed mono.
        let advertised_native = self.native;
        let callback_errors = self.callback_errors.clone();
        // Ready channel reports build/play success or failure from the owner thread to start().
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

        let handle = thread::Builder::new()
            .name("flexaudio-mic-cpal".into())
            .spawn(move || {
                capture_owner::run(
                    sink,
                    device_id,
                    advertised_native,
                    stop_flag,
                    ready_tx,
                    callback_errors,
                );
            })
            .map_err(|e| {
                self.stop_flag.store(true, Ordering::SeqCst);
                flexaudio_core::spawn_error("CPAL microphone capture owner", e)
            })?;
        self.handle = Some(handle);
        let previous_shutdown = self.shutdown_result.take();

        // Wait for the owner thread to build and play the stream.
        let readiness = ready_rx.recv().unwrap_or_else(|_| {
            Err(
                Error::Backend("cpal mic thread exited before reporting readiness".into())
                    .with_context(ErrorContext::new(Operation::Start)),
            )
        });
        match readiness {
            Ok(()) => Ok(()),
            Err(e) => {
                let cleanup = self.teardown();
                if let Error::NativeFormatChanged { actual, .. } = &e {
                    self.native = *actual;
                }
                if previous_shutdown.is_some() {
                    self.shutdown_result = previous_shutdown;
                }
                match cleanup {
                    Ok(()) => Err(e),
                    Err(cleanup) => Err(Error::Multiple(ErrorGroup::new(e, cleanup, Vec::new()))),
                }
            }
        }
    }

    fn stop(&mut self) {
        let _ = self.teardown();
    }

    fn stop_checked(&mut self) -> Result<()> {
        self.teardown()
    }

    fn poll_event(&mut self) -> Option<Event> {
        self.reconcile_events();
        self.pending_events.pop_front()
    }
}

impl Drop for CpalMicBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Maximum expected block duration (seconds) used to preallocate scratch for RT conversion callbacks.
///
/// Estimate the maximum frames per callback as native sample rate × channels × this duration,
/// then allocate during stream setup. Hardware blocks are usually a few to tens of ms, so a
/// one-second allocation avoids growth (and RT allocation) during steady state. If a larger
/// block arrives, [`fill_scratch`] grows once with `reserve` and retains that capacity without
/// panicking.
const MAX_SCRATCH_SECONDS: usize = 1;

/// In RT callbacks for conversion paths (I16/U16/I32), convert interleaved input into the
/// preallocated scratch buffer.
///
/// `scratch` is allocated for the maximum block size during stream setup. In steady state,
/// `clear` + `push` stay within capacity and do not reallocate. If `n` exceeds capacity, grow
/// once with `reserve` and retain that capacity. Apply `convert` to each sample.
#[inline]
fn fill_scratch<T: Copy>(scratch: &mut Vec<f32>, data: &[T], convert: impl Fn(T) -> f32) {
    let n = data.len();
    // reserve is a no-op within capacity; grow once only when capacity is exceeded.
    if n > scratch.capacity() {
        scratch.reserve(n - scratch.capacity());
    }
    scratch.clear();
    for &s in data {
        scratch.push(convert(s));
    }
}

/// Convert interleaved `channels`-channel input into `scratch` for [`RawSink`].
///
/// For 1- and 2-channel devices, samples pass through unchanged via [`fill_scratch`].
/// For devices with more than 2 channels, each captured frame is downmixed to mono by an
/// equal-weight average of all channels. Some arrays carry silent or echo-reference
/// channels, and the equal average is a deliberate, simple choice.
///
/// Uses the preallocated `scratch` buffer without allocating in steady-state RT callbacks.
#[inline]
fn fill_scratch_for_sink<T: Copy>(
    scratch: &mut Vec<f32>,
    data: &[T],
    channels: usize,
    convert: impl Fn(T) -> f32,
) {
    if channels <= 2 {
        fill_scratch(scratch, data, convert);
        return;
    }
    let frames = data.len() / channels;
    if frames > scratch.capacity() {
        scratch.reserve(frames - scratch.capacity());
    }
    scratch.clear();
    let denom = channels as f32;
    for frame in data.chunks_exact(channels) {
        let mut sum = 0.0f32;
        for &s in frame {
            sum += convert(s);
        }
        scratch.push(sum / denom);
    }
}

/// Build (but do not yet play) an input stream for the device selected by `device_id`.
/// `device_id = None` selects the default input device. Return [`Error::DeviceNotFound`] if
/// no device matches.
///
/// Select a callback for each sample format: pass F32 through directly for 1–2 channels,
/// downmix >2-channel frames to mono in the callback scratch, and convert I16/U16/I32
/// to `f32` in `[-1.0, 1.0]` before sending to [`RawSink::push`]. Every buffer is delivered;
/// discarding leading buffers by amplitude was unproved and dropped real audio.
fn build_stream(
    sink: RawSink,
    device_id: Option<&str>,
    advertised_native: (u32, u16),
    stop_flag: Arc<AtomicBool>,
    callback_errors: Arc<callback_mailbox::CallbackMailbox>,
) -> Result<cpal::Stream> {
    let host = cpal_default_host(permission::Purpose::Capture)?;
    // None selects default; Some must uniquely match an advertised CPAL name.
    let device = resolve_input_device(&host, device_id)?;

    // The same checked configuration is passed to CPAL below. Never feed a sink
    // configured from a fallback or stale device format with different samples.
    let supported = input_config::checked_for_sink(
        || {
            device.default_input_config().map_err(|error| {
                input_config::query_failure("query microphone input configuration", error)
            })
        },
        |config| (config.sample_rate(), config.channels()),
        advertised_native,
        (sink.native_rate(), sink.native_channels()),
    )?;
    let sample_format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let device_channels = usize::from(config.channels);
    let sink_channels = usize::from(input_config::sink_channels(config.channels));

    let native_errors = callback_errors.clone();
    // cpal 0.18 (theuth patch) reports xruns, refused real-time priority and an automatic
    // reroute to a new default device through the error callback; the stream keeps running
    // after each, as it did under 0.16 (which reported none of them), so they never end capture.
    let err_fn = move |error: cpal::Error| {
        if !matches!(
            error.kind(),
            cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied | cpal::ErrorKind::DeviceChanged
        ) {
            native_errors.record(error);
        }
    };

    // Preallocate conversion/downmix scratch for the maximum block size the callback writes
    // into `RawSink` (native sample rate × sink_channels × MAX_SCRATCH_SECONDS). This avoids
    // first-use/growth allocations in RT callbacks during steady state (xrun risk).
    let scratch_cap = (config.sample_rate as usize)
        .saturating_mul(sink_channels)
        .saturating_mul(MAX_SCRATCH_SECONDS)
        .max(1);

    // Move the sink into the callback. Non-F32 formats and >2-channel F32 capture the scratch.
    //
    // cpal data callbacks cross an FFI (C ABI) boundary, where a panic could cause undefined
    // behavior. The shared guard records unexpected panics in the lock-free mailbox,
    // closes PCM and lets the owner publish a typed terminal error outside the callback.
    let stream = match sample_format {
        SampleFormat::F32 if device_channels > 2 => {
            let mut sink = sink;
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| s);
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::F32 => {
            let mut sink = sink;
            device.build_input_stream(
                config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        // Already interleaved f32 (1 or 2 channels).
                        sink.push(data, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let mut sink = sink;
            // Conversion/downmix scratch, preallocated for the maximum block size to avoid growth in RT.
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[i16], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| {
                            s as f32 / -(i16::MIN as f32)
                        });
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let mut sink = sink;
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[u16], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        // Map u16 [0, 65535] to [-1, 1) around midpoint 32768.
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| {
                            (s as f32 - 32_768.0) / 32_768.0
                        });
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I32 => {
            let mut sink = sink;
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[i32], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| {
                            s as f32 / -(i32::MIN as f32)
                        });
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        // cpal 0.18 ranks F64, I32 and I24 above I16 for the default config (theuth patch).
        SampleFormat::F64 => {
            let mut sink = sink;
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[f64], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| s as f32);
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I24 => {
            let mut sink = sink;
            let mut scratch: Vec<f32> = Vec::with_capacity(scratch_cap);
            device.build_input_stream(
                config,
                move |data: &[cpal::I24], _: &cpal::InputCallbackInfo| {
                    callback_errors.guard(|| {
                        if stop_flag.load(Ordering::SeqCst) {
                            return;
                        }
                        fill_scratch_for_sink(&mut scratch, data, device_channels, |s| {
                            cpal::Sample::to_sample::<f32>(s)
                        });
                        sink.push(&scratch, monotonic_now_ns());
                    });
                },
                err_fn,
                None,
            )
        }
        _ => {
            return Err(Error::UnsupportedFormat(
                "microphone sample encoding is unsupported".into(),
            ));
        }
    };

    stream.map_err(|e| Error::Backend(format!("build_input_stream: {e}")))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
}
