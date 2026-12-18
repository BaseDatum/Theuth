//! macOS backend (lane `machelper`): BPF / pktap capture, the `SMAppService.daemon` launchd service on `/var/run/theuth-netcapd.sock`.

use crate::server::CaptureBackend;

/// This OS's capture backend; `None` until implemented (the helper then answers with no backends).
pub fn backend() -> Option<Box<dyn CaptureBackend>> {
    None
}
