//! Linux backend (lane `linuxhelper`): AF_PACKET capture under `cap_net_raw,cap_net_admin+ep`, spawned by the engine with `--stdio`.

use crate::server::CaptureBackend;

/// This OS's capture backend; `None` until implemented (the helper then answers with no backends).
pub fn backend() -> Option<Box<dyn CaptureBackend>> {
    None
}
