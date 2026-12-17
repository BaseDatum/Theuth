//! Direct C-ABI FFI bridge between Rust (`ios_call`) and Swift (`CallKitManager`).
//!
//! Because both crates link statically into the iOS app binary, audio PCM
//! capture, Opus playback, CallKit control actions, and `NWPathMonitor` network
//! transitions flow directly in-process with **zero `WKWebView` dependency**.

use std::ffi::{CStr, CString, c_char, c_void};

use crate::models::NativeCallAction;

/// Swift → Rust audio callback: 100 ms 16 kHz mono i16 LE PCM + heard-prefix cursor.
pub type OnAudioCb = unsafe extern "C" fn(
    ctx: *mut c_void,
    pcm_ptr: *const u8,
    pcm_len: usize,
    played_seq: i32,
    played_speech: *const c_char,
);

/// Swift → Rust CallKit action callback (`NativeCallAction` raw code + boolean/extra arg).
pub type OnActionCb = unsafe extern "C" fn(ctx: *mut c_void, action: i32, arg: i32);

/// Swift → Rust `NWPathMonitor` network path transition callback (`satisfied`: 1 or 0).
pub type OnNetworkChangeCb = unsafe extern "C" fn(ctx: *mut c_void, satisfied: i32);

/// Swift → Rust currently-playing utterance callback (`speech_id` NULL when idle; `cut`: 1 on flush).
pub type OnPlayingCb = unsafe extern "C" fn(ctx: *mut c_void, speech_id: *const c_char, cut: i32);

unsafe extern "C" {
    fn theuth_call_register_callbacks(
        ctx: *mut c_void,
        on_audio: OnAudioCb,
        on_action: OnActionCb,
        on_network: OnNetworkChangeCb,
        on_playing: OnPlayingCb,
    );
    fn theuth_call_start_outgoing(handle_name: *const c_char) -> i32;
    fn theuth_call_report_connected();
    fn theuth_call_end();
    fn theuth_call_end_remote();
    fn theuth_call_set_muted(muted: i32);
    fn theuth_call_speech_start(speech_id: *const c_char);
    fn theuth_call_speech_audio(
        speech_id: *const c_char,
        seq: u32,
        opus_ptr: *const u8,
        opus_len: usize,
    );
    fn theuth_call_speech_finish(speech_id: *const c_char, ok: i32);
    fn theuth_call_speech_flush();
    fn theuth_call_play_cue(wav_ptr: *const u8, wav_len: usize, gain: f32, looping: i32);
    fn theuth_call_stop_cue_loop(fade_ms: u32);
    fn theuth_call_stop_cues();
}

/// Register the process-wide Rust callbacks with the Swift `CallKitManager`.
///
/// # Safety
/// `ctx` must remain valid for the lifetime of the process (or until replaced),
/// and all callback pointers must be thread-safe (`Send + Sync`).
pub unsafe fn register_callbacks(
    ctx: *mut c_void,
    on_audio: OnAudioCb,
    on_action: OnActionCb,
    on_network: OnNetworkChangeCb,
    on_playing: OnPlayingCb,
) {
    unsafe {
        theuth_call_register_callbacks(ctx, on_audio, on_action, on_network, on_playing);
    }
}

/// Request a new outgoing CallKit call for `handle_name`. Returns `true` if accepted.
pub fn start_outgoing(handle_name: &str) -> bool {
    let Ok(c_name) = CString::new(handle_name) else {
        return false;
    };
    unsafe { theuth_call_start_outgoing(c_name.as_ptr()) != 0 }
}

/// Report the outgoing CallKit call as connected (starts the lock-screen/Dynamic Island timer).
pub fn report_connected() {
    unsafe { theuth_call_report_connected() };
}

/// End the active CallKit call from the app side (composer "End talk").
pub fn end_call() {
    unsafe { theuth_call_end() };
}

/// Report that the remote engine ended the call (`TalkFinished` / unrecoverable disconnect).
pub fn end_call_remote() {
    unsafe { theuth_call_end_remote() };
}

/// Synchronize mute state with CallKit (`CXSetMutedCallAction`).
pub fn set_muted(muted: bool) {
    unsafe { theuth_call_set_muted(i32::from(muted)) };
}

/// Enqueue a new spoken utterance in the FIFO Opus playback queue.
pub fn speech_start(speech_id: &str) {
    if let Ok(c_id) = CString::new(speech_id) {
        unsafe { theuth_call_speech_start(c_id.as_ptr()) };
    }
}

/// Feed one 80 ms Opus packet for `speech_id` at sequence `seq`.
pub fn speech_audio(speech_id: &str, seq: u32, opus_bytes: &[u8]) {
    if opus_bytes.is_empty() {
        return;
    }
    if let Ok(c_id) = CString::new(speech_id) {
        unsafe {
            theuth_call_speech_audio(c_id.as_ptr(), seq, opus_bytes.as_ptr(), opus_bytes.len());
        }
    }
}

/// Mark `speech_id` synthesis complete (`ok == true` lets buffered tail play out).
pub fn speech_finish(speech_id: &str, ok: bool) {
    if let Ok(c_id) = CString::new(speech_id) {
        unsafe { theuth_call_speech_finish(c_id.as_ptr(), i32::from(ok)) };
    }
}

/// Cut all buffered playback immediately (barge-in `Flush`).
pub fn speech_flush() {
    unsafe { theuth_call_speech_flush() };
}

/// Play a 48 kHz mono 16-bit PCM WAV call cue through the shared TTS mixer (VPIO AEC reference).
pub fn play_cue(wav_bytes: &[u8], gain: f32, looping: bool) {
    if wav_bytes.is_empty() {
        return;
    }
    unsafe {
        theuth_call_play_cue(
            wav_bytes.as_ptr(),
            wav_bytes.len(),
            gain,
            i32::from(looping),
        );
    }
}

/// Stop any active looping call cue with a `fade_ms` fade-out ramp (0 = immediate).
pub fn stop_cue_loop(fade_ms: u32) {
    unsafe { theuth_call_stop_cue_loop(fade_ms) };
}

/// Stop all call cue playback immediately.
pub fn stop_cues() {
    unsafe { theuth_call_stop_cues() };
}

/// Decode an optional C string from Swift callbacks.
///
/// # Safety
/// `ptr` must be either null or a valid NUL-terminated UTF-8 C string.
pub unsafe fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// Decode raw action code into [`NativeCallAction`].
pub fn decode_action(raw: i32) -> Option<NativeCallAction> {
    NativeCallAction::from_raw(raw)
}
