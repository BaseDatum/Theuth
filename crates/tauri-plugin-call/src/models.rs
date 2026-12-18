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
    /// Headset / AirPods `MPRemoteCommandCenter` command; `arg` is a [`RemoteCommand`] code.
    RemoteCommand = 7,
}

/// Headset / AirPods remote command (248 Brief me), the `arg` of [`NativeCallAction::RemoteCommand`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum RemoteCommand {
    /// Single press on most headsets.
    TogglePlayPause = 1,
    /// Explicit play.
    Play = 2,
    /// Explicit pause.
    Pause = 3,
    /// Double press.
    NextTrack = 4,
}

impl RemoteCommand {
    /// Decode the raw `arg` from Swift FFI.
    pub fn from_raw(code: i32) -> Option<Self> {
        match code {
            1 => Some(Self::TogglePlayPause),
            2 => Some(Self::Play),
            3 => Some(Self::Pause),
            4 => Some(Self::NextTrack),
            _ => None,
        }
    }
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
            7 => Some(Self::RemoteCommand),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_command_codes_match_swift() {
        assert_eq!(
            NativeCallAction::from_raw(7),
            Some(NativeCallAction::RemoteCommand)
        );
        assert_eq!(
            (1..=4).map(RemoteCommand::from_raw).collect::<Vec<_>>(),
            vec![
                Some(RemoteCommand::TogglePlayPause),
                Some(RemoteCommand::Play),
                Some(RemoteCommand::Pause),
                Some(RemoteCommand::NextTrack),
            ]
        );
        assert_eq!(RemoteCommand::from_raw(0), None);
        assert_eq!(RemoteCommand::from_raw(5), None);
    }
}
