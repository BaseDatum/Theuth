//! macOS `SMAppService.daemon` registration for `theuth-netcapd` (design 251 Part C D2-3 & FC3,
//! lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use super::NetcapHelperStatus;

/// Query `SMAppService.daemonServiceWithPlistName:` + `/var/run/theuth-netcapd.sock` reachability.
/// Returns clean `unavailable` when not running from a signed `.app` bundle containing the plist.
pub fn status() -> NetcapHelperStatus {
    todo!("lane L3-netcapd-helper")
}

/// Register `com.basedatum.theuth.netcapd.plist` via `SMAppService.daemon`.
pub fn install() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}

/// Unregister `com.basedatum.theuth.netcapd.plist` via `SMAppService.daemon`.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    todo!("lane L3-netcapd-helper")
}

/// Open System Settings → General → Login Items & Extensions.
pub fn open_login_items() -> Result<(), String> {
    todo!("lane L3-netcapd-helper")
}
