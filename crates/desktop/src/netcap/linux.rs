//! Linux `pkexec` + `setcap` helper management for `theuth-netcapd` (design 251 Part C FC3,
//! lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use super::NetcapHelperStatus;

/// Probe `/usr/local/libexec/theuth/theuth-netcapd` presence and file capabilities.
pub fn status() -> NetcapHelperStatus {
    todo!("lane L3-netcapd-helper")
}

/// Install `theuth-netcapd` under `/usr/local/libexec/theuth/` with `cap_net_raw,cap_net_admin+ep` via `pkexec`.
pub fn install() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}

/// Remove `/usr/local/libexec/theuth/theuth-netcapd` via `pkexec`.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}
