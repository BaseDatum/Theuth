//! Apple on-device speech recognition shim (`docs/design/247-apple-speech-stt.md`).
//!
//! Wraps the Swift `VoiceAppleShim` static library (FluidAudio `AudioConverter`/`AudioStream`
//! plus Apple's `SpeechAnalyzer`/`SpeechTranscriber` on macOS 26+ / iOS 26+).
//!
//! Strictly on-device: never sends audio to Apple's servers. On non-Apple targets, older OS
//! versions (< macOS 26 / iOS 26), or locales without an installed on-device speech model,
//! [`status`] reports `available == false` with a visible human-readable `reason` so callers
//! fall back to the existing backend.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// On-device readiness snapshot for Apple's speech recognizer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// True iff on-device `SpeechAnalyzer` is ready to transcribe right now.
    pub available: bool,
    /// Resolved locale identifier (e.g. `en_US`) when supported/installed.
    pub locale: Option<String>,
    /// Host OS name and version (e.g. `macOS 26.7.3` or `iOS 26.0`).
    pub os_version: String,
    /// Visible explanation when `available == false`.
    pub reason: Option<String>,
}

/// Result of a whole-clip, file, or finalized streaming transcription.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// Punctuated, cased text (trimmed).
    pub text: String,
    /// Duration of the input audio in milliseconds.
    pub duration_ms: u64,
    /// Locale identifier used for recognition.
    pub locale: String,
}

/// True when the Apple Swift shim is compiled into this target (`macos` or `ios`).
pub const fn compiled() -> bool {
    cfg!(any(target_os = "macos", target_os = "ios"))
}

/// Query on-device Apple speech availability for `locale` (`None` = system locale).
pub fn status(locale: Option<&str>) -> Status {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        ffi::status(locale)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = locale;
        Status {
            available: false,
            locale: None,
            os_version: std::env::consts::OS.to_owned(),
            reason: Some("Apple speech recognition requires macOS 26 or iOS 26".into()),
        }
    }
}

/// Convenience helper returning `None` when ready, or the visible unavailable reason.
pub fn unavailable_reason(locale: Option<&str>) -> Option<String> {
    let st = status(locale);
    if st.available {
        None
    } else {
        Some(
            st.reason
                .unwrap_or_else(|| "Apple on-device speech recognition is unavailable".into()),
        )
    }
}

/// Transcribe mono f32 PCM at `sample_rate` Hz on-device.
pub fn transcribe_pcm(
    pcm: &[f32],
    sample_rate: u32,
    locale: Option<&str>,
) -> anyhow::Result<Transcript> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        ffi::transcribe_pcm(pcm, sample_rate, locale)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = (pcm, sample_rate, locale);
        anyhow::bail!("Apple speech recognition requires macOS 26 or iOS 26")
    }
}

/// Transcribe an audio file at `path` (`wav`, `m4a`, `caf`, `aac`, `mp3`, …) on-device.
/// Decoded and resampled through FluidAudio's `AudioConverter`.
pub fn transcribe_file(path: &Path, locale: Option<&str>) -> anyhow::Result<Transcript> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        ffi::transcribe_file(path, locale)
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = (path, locale);
        anyhow::bail!("Apple speech recognition requires macOS 26 or iOS 26")
    }
}

/// Live streaming on-device transcription session (`FluidAudio.AudioStream` + Apple `SpeechAnalyzer`).
pub struct AppleStream {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    inner: ffi::StreamInner,
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    _stub: (),
}

impl AppleStream {
    /// Open a streaming session expecting mono f32 PCM at `sample_rate` Hz.
    /// `on_result(text, is_final)` is called from an internal Swift concurrency thread as volatile
    /// partials (`is_final == false`) and finalized segments (`is_final == true`) arrive.
    pub fn open<F>(sample_rate: u32, locale: Option<&str>, on_result: F) -> anyhow::Result<Self>
    where
        F: Fn(String, bool) + Send + Sync + 'static,
    {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            Ok(Self {
                inner: ffi::StreamInner::open(sample_rate, locale, Box::new(on_result))?,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            let _ = (sample_rate, locale, on_result);
            anyhow::bail!("Apple speech recognition requires macOS 26 or iOS 26")
        }
    }

    /// Push mono f32 PCM samples at the stream's `sample_rate`.
    pub fn push(&mut self, pcm: &[f32]) -> anyhow::Result<()> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            self.inner.push(pcm)
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            let _ = pcm;
            anyhow::bail!("Apple speech recognition requires macOS 26 or iOS 26")
        }
    }

    /// Flush remaining buffered audio, finalize `SpeechAnalyzer`, and return the full transcript.
    pub fn finish(self) -> anyhow::Result<Transcript> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            self.inner.finish()
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            anyhow::bail!("Apple speech recognition requires macOS 26 or iOS 26")
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod ffi {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::path::Path;
    use std::ptr;

    use serde::Deserialize;

    use super::{Status, Transcript};

    type StreamCallbackFn =
        unsafe extern "C" fn(ctx: *mut c_void, text: *const c_char, is_final: i32);

    unsafe extern "C" {
        fn theuth_apple_stt_free_string(ptr: *mut c_char);
        fn theuth_apple_stt_status(locale: *const c_char) -> *mut c_char;
        fn theuth_apple_stt_transcribe_pcm(
            samples: *const f32,
            count: usize,
            sample_rate: u32,
            locale: *const c_char,
        ) -> *mut c_char;
        fn theuth_apple_stt_transcribe_file(
            path: *const c_char,
            locale: *const c_char,
        ) -> *mut c_char;
        fn theuth_apple_stt_stream_open(
            sample_rate: u32,
            locale: *const c_char,
            callback: Option<StreamCallbackFn>,
            ctx: *mut c_void,
            err_out: *mut *mut c_char,
        ) -> *mut c_void;
        fn theuth_apple_stt_stream_push(
            handle: *mut c_void,
            samples: *const f32,
            count: usize,
        ) -> i32;
        fn theuth_apple_stt_stream_finish(handle: *mut c_void) -> *mut c_char;
        fn theuth_apple_stt_stream_close(handle: *mut c_void);
    }

    #[derive(Deserialize)]
    struct WireTranscript {
        #[serde(default)]
        text: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        locale: String,
        #[serde(default)]
        error: Option<String>,
    }

    /// Take ownership of a C string allocated by Swift and free it immediately.
    unsafe fn take_string(ptr: *mut c_char) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let s = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { theuth_apple_stt_free_string(ptr) };
        s
    }

    fn optional_cstr(s: Option<&str>) -> anyhow::Result<Option<CString>> {
        match s {
            Some(v) if !v.is_empty() => Ok(Some(CString::new(v)?)),
            _ => Ok(None),
        }
    }

    fn parse_transcript(json: &str) -> anyhow::Result<Transcript> {
        let wire: WireTranscript = serde_json::from_str(json)
            .map_err(|e| anyhow::anyhow!("decode VoiceAppleShim transcript JSON: {e}: {json}"))?;
        if let Some(err) = wire.error {
            anyhow::bail!("{err}");
        }
        Ok(Transcript {
            text: wire.text,
            duration_ms: wire.duration_ms,
            locale: wire.locale,
        })
    }

    pub fn status(locale: Option<&str>) -> Status {
        let c_loc = optional_cstr(locale).ok().flatten();
        let ptr = c_loc.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let raw = unsafe { take_string(theuth_apple_stt_status(ptr)) };
        serde_json::from_str(&raw).unwrap_or_else(|e| Status {
            available: false,
            locale: None,
            os_version: std::env::consts::OS.to_owned(),
            reason: Some(format!("failed to decode Apple speech status: {e}")),
        })
    }

    pub fn transcribe_pcm(
        pcm: &[f32],
        sample_rate: u32,
        locale: Option<&str>,
    ) -> anyhow::Result<Transcript> {
        let c_loc = optional_cstr(locale)?;
        let loc_ptr = c_loc.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let ptr = if pcm.is_empty() {
            ptr::null()
        } else {
            pcm.as_ptr()
        };
        let raw = unsafe {
            take_string(theuth_apple_stt_transcribe_pcm(
                ptr,
                pcm.len(),
                sample_rate,
                loc_ptr,
            ))
        };
        parse_transcript(&raw)
    }

    pub fn transcribe_file(path: &Path, locale: Option<&str>) -> anyhow::Result<Transcript> {
        let path_str = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("non-UTF-8 audio path: {}", path.display()))?;
        let c_path = CString::new(path_str)?;
        let c_loc = optional_cstr(locale)?;
        let loc_ptr = c_loc.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let raw =
            unsafe { take_string(theuth_apple_stt_transcribe_file(c_path.as_ptr(), loc_ptr)) };
        parse_transcript(&raw)
    }

    type BoxedHandler = Box<dyn Fn(String, bool) + Send + Sync + 'static>;

    struct CallbackBox {
        handler: BoxedHandler,
    }

    unsafe extern "C" fn stream_callback_trampoline(
        ctx: *mut c_void,
        text: *const c_char,
        is_final: i32,
    ) {
        if ctx.is_null() || text.is_null() {
            return;
        }
        let cb = unsafe { &*(ctx as *const CallbackBox) };
        if let Ok(s) = unsafe { CStr::from_ptr(text) }.to_str() {
            (cb.handler)(s.to_owned(), is_final != 0);
        }
    }

    pub struct StreamInner {
        handle: *mut c_void,
        ctx: *mut CallbackBox,
    }

    // SAFETY: The underlying Swift `AppleSpeechStreamSession` is `Sendable` and thread-safe,
    // and `CallbackBox` holds a `Send + Sync` handler freed only after `theuth_apple_stt_stream_close`.
    unsafe impl Send for StreamInner {}

    impl StreamInner {
        pub fn open(
            sample_rate: u32,
            locale: Option<&str>,
            handler: BoxedHandler,
        ) -> anyhow::Result<Self> {
            let c_loc = optional_cstr(locale)?;
            let loc_ptr = c_loc.as_ref().map_or(ptr::null(), |s| s.as_ptr());
            let ctx = Box::into_raw(Box::new(CallbackBox { handler }));
            let mut err_ptr: *mut c_char = ptr::null_mut();
            let handle = unsafe {
                theuth_apple_stt_stream_open(
                    sample_rate,
                    loc_ptr,
                    Some(stream_callback_trampoline),
                    ctx as *mut c_void,
                    &mut err_ptr,
                )
            };
            if handle.is_null() {
                // SAFETY: `ctx` was never stored because open failed.
                let _ = unsafe { Box::from_raw(ctx) };
                let err = unsafe { take_string(err_ptr) };
                anyhow::bail!(
                    "{}",
                    if err.is_empty() {
                        "failed to open Apple SpeechAnalyzer stream".to_owned()
                    } else {
                        err
                    }
                );
            }
            Ok(Self { handle, ctx })
        }

        pub fn push(&mut self, pcm: &[f32]) -> anyhow::Result<()> {
            if pcm.is_empty() {
                return Ok(());
            }
            let rc = unsafe { theuth_apple_stt_stream_push(self.handle, pcm.as_ptr(), pcm.len()) };
            anyhow::ensure!(rc == 0, "Apple speech stream push failed (rc={rc})");
            Ok(())
        }

        pub fn finish(mut self) -> anyhow::Result<Transcript> {
            let raw = unsafe { take_string(theuth_apple_stt_stream_finish(self.handle)) };
            // Close before dropping `ctx` so no late Swift callback can observe freed memory.
            unsafe {
                theuth_apple_stt_stream_close(self.handle);
                self.handle = ptr::null_mut();
                if !self.ctx.is_null() {
                    let _ = Box::from_raw(self.ctx);
                    self.ctx = ptr::null_mut();
                }
            }
            parse_transcript(&raw)
        }
    }

    impl Drop for StreamInner {
        fn drop(&mut self) {
            unsafe {
                if !self.handle.is_null() {
                    theuth_apple_stt_stream_close(self.handle);
                    self.handle = ptr::null_mut();
                }
                if !self.ctx.is_null() {
                    let _ = Box::from_raw(self.ctx);
                    self.ctx = ptr::null_mut();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;

    fn bundled_sample_wav() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("swift/Tests/VoiceAppleShimTests/Resources/sample.wav")
    }

    fn normalize(s: &str) -> String {
        s.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn unsupported_locale_reports_visible_reason_without_server_fallback() {
        let st = status(Some("la"));
        assert!(
            !st.available,
            "Latin should not be available on-device: {st:?}"
        );
        let reason = st.reason.as_deref().unwrap_or("");
        assert!(!reason.is_empty(), "expected non-empty reason: {st:?}");
        let err = transcribe_pcm(&vec![0.0; 1600], 16_000, Some("la")).unwrap_err();
        assert!(!format!("{err:#}").is_empty());
    }

    #[test]
    fn transcribes_bundled_audio_file_and_stream_on_device() {
        let st = status(Some("en_US"));
        if !st.available {
            eprintln!("skipped: Apple SpeechAnalyzer en_US unavailable here: {st:?}");
            return;
        }
        let wav = bundled_sample_wav();
        assert!(wav.is_file(), "missing bundled fixture {}", wav.display());

        // 1. Whole-file transcription through FluidAudio AudioConverter + SpeechAnalyzer.
        let t = transcribe_file(&wav, Some("en_US")).unwrap();
        assert!(t.duration_ms > 1000, "{t:?}");
        let norm = normalize(&t.text);
        assert!(
            norm.contains("deploy") && norm.contains("image"),
            "unexpected file transcript: {t:?}"
        );

        // 2. Decode WAV PCM (skip 44-byte canonical PCM header) and test both PCM + streaming APIs.
        let raw = std::fs::read(&wav).unwrap();
        let data_pos = raw
            .windows(4)
            .position(|w| w == b"data")
            .expect("WAV data chunk")
            + 8;
        let pcm: Vec<f32> = raw[data_pos..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| i16::from_le_bytes(c) as f32 / i16::MAX as f32)
            .collect();

        let t_pcm = transcribe_pcm(&pcm, 16_000, Some("en_US")).unwrap();
        let pcm_norm = normalize(&t_pcm.text);
        assert!(
            pcm_norm.contains("deploy") && pcm_norm.contains("image"),
            "unexpected PCM transcript: {t_pcm:?}"
        );

        // 3. Streaming transcription through FluidAudio AudioStream + SpeechAnalyzer.
        let updates: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let u2 = updates.clone();
        let mut stream = AppleStream::open(16_000, Some("en_US"), move |text, is_final| {
            u2.lock().unwrap().push((text, is_final));
        })
        .unwrap();
        for chunk in pcm.chunks(1600) {
            stream.push(chunk).unwrap();
        }
        let t_stream = stream.finish().unwrap();
        let stream_norm = normalize(&t_stream.text);
        assert!(
            stream_norm.contains("deploy") && stream_norm.contains("image"),
            "unexpected stream transcript: {t_stream:?} updates={:?}",
            updates.lock().unwrap()
        );
    }
}
