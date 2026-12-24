//! Windows `TheuthNetcap` service management (design 251 Part C FC3, lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use super::NetcapHelperStatus;

/// Probe `\\.\pipe\theuth-netcapd` and `TheuthNetcap` service registration.
pub fn status() -> NetcapHelperStatus {
    todo!("lane L3-netcapd-helper")
}

/// Trigger one-shot UAC elevated registration of the `TheuthNetcap` service.
pub fn install() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}

/// Remove the `TheuthNetcap` service.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}
