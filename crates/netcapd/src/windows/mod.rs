//! Windows backend (lane `winhelper`): pktmon (`Pktmonapi.dll`, `pktmon.exe` fallback), ETW DNS-Client / Kernel-Network records, Npcap when installed, WinDivert opt-in; the `TheuthNetcap` service on `\\.\pipe\theuth-netcapd`.

use crate::server::CaptureBackend;

/// This OS's capture backend; `None` until implemented (the helper then answers with no backends).
pub fn backend() -> Option<Box<dyn CaptureBackend>> {
    None
}
