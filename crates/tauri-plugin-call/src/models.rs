//! Shared action/event codes between Swift (`CallKitManager`) and Rust (`native`).

/// Native CallKit action codes delivered via the `OnActionCb` C-ABI callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum NativeCallAction {
    /// CallKit `provider(_:didActivate:)` configured `AVAudioSession` and started `AVAudioEngine`.
    AudioActivated = 1,
    /// CallKit `provider(_:didDeactivate:)` stopped `AVAudioEngine`.
    AudioDeactivated = 2,
    /// User ended the call from system CallKit UI (lock screen / Dynamic Island / CarPlay).
    UserEnded = 3,
    /// System mute toggled (`arg != 0` means muted; PCM is zeroed without stopping the engine).
    MuteChanged = 4,
    /// System hold toggled (`arg != 0` means held; e.g. incoming cellular/FaceTime interruption).
    HoldChanged = 5,
    /// CallKit failed to start the outgoing call or audio could not activate.
    CallFailed = 6,
}

impl NativeCallAction {
    /// Decode raw `i32` code from Swift FFI.
    pub fn from_raw(code: i32) -> Option<Self> {
        match code {
            1 => Some(Self::AudioActivated),
            2 => Some(Self::AudioDeactivated),
            3 => Some(Self::UserEnded),
            4 => Some(Self::MuteChanged),
            5 => Some(Self::HoldChanged),
            6 => Some(Self::CallFailed),
            _ => None,
        }
    }
}
