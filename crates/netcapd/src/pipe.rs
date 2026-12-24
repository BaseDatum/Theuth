//! Windows named-pipe server (`\\.\pipe\<name>`) for `theuth-netcapd`
//! (design 251 C4, Part C FC3, lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use crate::server::CaptureBackend;

/// Listen on `\\.\pipe\<name>` (Windows) and serve authenticated clients one at a time.
/// On non-Windows targets returns `"--pipe is Windows only; use --socket or --stdio"`.
pub fn serve_pipe(_name: &str, _backend: &mut dyn CaptureBackend) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        Err("--pipe is Windows only; use --socket or --stdio".into())
    }
    #[cfg(windows)]
    {
        todo!("lane L3-netcapd-helper")
    }
}
