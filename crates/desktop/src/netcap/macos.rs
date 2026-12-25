//! macOS `SMAppService.daemon` registration for `theuth-netcapd` (design 251 Part C D2-3 & FC3,
//! lane `L3-netcapd-helper`).

use std::process::Command;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSError, NSString};

use super::{DBIP_ATTRIBUTION, MACOS_PLIST_NAME, NetcapHelperStatus};

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

/// `SMErrors.h`: `kSMErrorAlreadyRegistered = 11`.
const K_SM_ERROR_ALREADY_REGISTERED: isize = 11;
const SOCKET_PATH: &str = "/var/run/theuth-netcapd.sock";
const LOGIN_ITEMS_URL: &str = "x-apple.systempreferences:com.apple.LoginItems-Settings.extension";

fn bundled_plist_exists() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(macos_dir) = exe.parent() else {
        return false;
    };
    let Some(contents_dir) = macos_dir.parent() else {
        return false;
    };
    contents_dir
        .join("Library")
        .join("LaunchDaemons")
        .join(MACOS_PLIST_NAME)
        .is_file()
}

fn socket_exists() -> bool {
    std::fs::symlink_metadata(SOCKET_PATH).is_ok()
}

fn daemon_service() -> Retained<AnyObject> {
    let name = NSString::from_str(MACOS_PLIST_NAME);
    // SAFETY: `+[SMAppService daemonServiceWithPlistName:]` takes an NSString and returns an instance.
    unsafe { msg_send![class!(SMAppService), daemonServiceWithPlistName: &*name] }
}

/// Query `SMAppService.daemonServiceWithPlistName:` + `/var/run/theuth-netcapd.sock` reachability.
/// Returns clean `unavailable` when not running from a signed `.app` bundle containing the plist.
pub fn status() -> NetcapHelperStatus {
    let has_socket = socket_exists();
    if !bundled_plist_exists() {
        if has_socket {
            return NetcapHelperStatus {
                state: "running".into(),
                os: "macos".into(),
                can_install: false,
                detail: "Packet capture helper socket is active at /var/run/theuth-netcapd.sock."
                    .into(),
                attribution: DBIP_ATTRIBUTION.into(),
            };
        }
        return NetcapHelperStatus::unavailable(
            "Packet capture helper requires the signed macOS app bundle. Existing BPF access (ChmodBPF) works without it.",
        );
    }

    let svc = daemon_service();
    // SAFETY: `-[SMAppService status]` returns an NSInteger (`SMAppServiceStatus`).
    let raw: isize = unsafe { msg_send![&*svc, status] };
    match raw {
        0 => NetcapHelperStatus {
            state: "not_installed".into(),
            os: "macos".into(),
            can_install: true,
            detail: "Enable the opt-in background helper for full packet capture with per-packet process names.".into(),
            attribution: DBIP_ATTRIBUTION.into(),
        },
        1 => {
            let (state, detail) = if has_socket {
                ("running", "Packet capture helper is running.")
            } else {
                (
                    "enabled",
                    "Packet capture helper is enabled and ready to accept connections.",
                )
            };
            NetcapHelperStatus {
                state: state.into(),
                os: "macos".into(),
                can_install: true,
                detail: detail.into(),
                attribution: DBIP_ATTRIBUTION.into(),
            }
        }
        2 => NetcapHelperStatus {
            state: "requires_approval".into(),
            os: "macos".into(),
            can_install: true,
            detail: "Approve the packet capture helper in System Settings → General → Login Items & Extensions.".into(),
            attribution: DBIP_ATTRIBUTION.into(),
        },
        _ => NetcapHelperStatus::unavailable(
            "Packet capture helper plist was not found in the macOS app bundle.",
        ),
    }
}

/// Register `com.basedatum.theuth.netcapd.plist` via `SMAppService.daemon`.
pub fn install() -> Result<NetcapHelperStatus, String> {
    if !bundled_plist_exists() {
        return Ok(status());
    }
    let svc = daemon_service();
    // SAFETY: `-[SMAppService registerAndReturnError:]` returns BOOL with an NSError out-param.
    let res: Result<(), Retained<NSError>> = unsafe { msg_send![&*svc, registerAndReturnError: _] };
    match res {
        Ok(()) => {
            tracing::info!("netcap: launchd daemon registered");
            Ok(status())
        }
        Err(e) if e.code() == K_SM_ERROR_ALREADY_REGISTERED => {
            tracing::debug!("netcap: launchd daemon already registered");
            Ok(status())
        }
        Err(e) => {
            let after = status();
            if matches!(
                after.state.as_str(),
                "requires_approval" | "enabled" | "running"
            ) {
                tracing::warn!(
                    "netcap: launchd daemon register returned {} (state={})",
                    e.localizedDescription(),
                    after.state
                );
                return Ok(after);
            }
            Err(format!(
                "failed to register packet capture helper: {}",
                e.localizedDescription()
            ))
        }
    }
}

/// Unregister `com.basedatum.theuth.netcapd.plist` via `SMAppService.daemon`.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    if !bundled_plist_exists() {
        return Ok(status());
    }
    let svc = daemon_service();
    // SAFETY: `-[SMAppService unregisterAndReturnError:]` returns BOOL with an NSError out-param.
    let res: Result<(), Retained<NSError>> =
        unsafe { msg_send![&*svc, unregisterAndReturnError: _] };
    match res {
        Ok(()) => {
            tracing::info!("netcap: launchd daemon unregistered");
            Ok(status())
        }
        Err(e) => Err(format!(
            "failed to unregister packet capture helper: {}",
            e.localizedDescription()
        )),
    }
}

/// Open System Settings → General → Login Items & Extensions.
pub fn open_login_items() -> Result<(), String> {
    if Command::new("open")
        .arg(LOGIN_ITEMS_URL)
        .status()
        .is_ok_and(|st| st.success())
    {
        return Ok(());
    }
    // SAFETY: `+[SMAppService openSystemSettingsLoginItems]` is a macOS 13+ class method with no args.
    unsafe {
        let _: () = msg_send![class!(SMAppService), openSystemSettingsLoginItems];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// A dev/test binary is not inside a signed `.app`, so `SMAppService` is never touched: status and
    /// install both answer a clean `unavailable` (unless a helper socket is already up on this machine).
    #[test]
    fn unbundled_run_reports_unavailable_without_touching_smappservice() {
        assert!(!super::bundled_plist_exists());
        if super::socket_exists() {
            return;
        }
        let s = super::status();
        assert_eq!(s.state, "unavailable");
        assert!(!s.can_install);
        assert!(s.detail.contains("signed macOS app bundle"), "{}", s.detail);
        assert_eq!(super::install(), Ok(s));
    }
}
