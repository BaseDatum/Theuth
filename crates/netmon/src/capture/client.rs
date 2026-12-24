//! Client for `theuth-netcapd` over `netcap-proto` (design 251 C4, Part C FC2, lane `L2-capture-tools`).
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use std::path::Path;

use netcap_proto::{Hello, Iface, Message, Start, Status};

use crate::types::HelperState;

/// Connected client speaking `netcap-proto` to `theuth-netcapd`.
pub struct HelperClient {
    _private: (),
}

/// Probe `theuth-netcapd` on this machine (checks socket/pipe/binary presence, connects, sends `Op::Hello`,
/// checks `PROTO_VERSION`). Never panics; returns `HelperState::NotInstalled` when absent.
pub fn probe_helper(_data_dir: &Path) -> HelperState {
    todo!("lane L2-capture-tools")
}

impl HelperClient {
    /// Connect to this OS's `theuth-netcapd` and complete the `hello` handshake.
    pub fn connect() -> Result<(Self, Hello), String> {
        todo!("lane L2-capture-tools")
    }

    /// Request interface list (`Op::ListIfaces`).
    pub fn list_ifaces(&mut self) -> Result<Vec<Iface>, String> {
        todo!("lane L2-capture-tools")
    }

    /// Start a capture (`Op::Start`).
    pub fn start(&mut self, _req: Start) -> Result<(), String> {
        todo!("lane L2-capture-tools")
    }

    /// Stop a capture (`Op::Stop`).
    pub fn stop(&mut self, _capture_id: u32) -> Result<(), String> {
        todo!("lane L2-capture-tools")
    }

    /// Query helper capture status (`Op::Status`).
    pub fn status(&mut self) -> Result<Status, String> {
        todo!("lane L2-capture-tools")
    }

    /// Read the next unsolicited frame, record, or control event.
    pub fn next_message(&mut self) -> Result<Option<Message>, String> {
        todo!("lane L2-capture-tools")
    }
}
