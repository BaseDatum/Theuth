//! Existing-access capture backend (first path, design 251 Part C D2-2, lane `L2-capture-tools`):
//! uses BPF devices the user can already read (macOS ChmodBPF / `access_bpf`), Linux `CAP_NET_RAW`,
//! or user-installed Windows Npcap (`wpcap.dll`) without requiring `theuth-netcapd`.
//!
//! Frozen contract: lane `L2-capture-tools` owns this file.

use netcap_proto::Iface;

/// Probe whether this unprivileged process can open a capture device via existing OS access.
/// Returns `Some("bpf" | "libpcap" | "npcap")` when usable, else `None`.
pub fn probe_existing_access() -> Option<&'static str> {
    todo!("lane L2-capture-tools")
}

/// List interfaces visible to the existing-access backend.
pub fn list_ifaces() -> Result<(String, Vec<Iface>), String> {
    todo!("lane L2-capture-tools")
}

/// Pick the best default interface when `iface` is `None` or `"auto"`.
pub fn pick_default_iface(ifaces: &[Iface]) -> Option<String> {
    let _ = ifaces;
    todo!("lane L2-capture-tools")
}
