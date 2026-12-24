//! Desktop privileged capture helper management (design 251 A1.4, A2 §3.6, Part C FC3).
//!
//! Shared contract file: owned by the frozen contract; lane `L3-netcapd-helper` owns
//! `macos.rs`, `linux.rs`, and `windows.rs`.

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Mandatory DB-IP attribution string shown in Settings → Network (251 A1.3).
pub const DBIP_ATTRIBUTION: &str = "IP geolocation by DB-IP.com";

/// LaunchDaemon plist name bundled in `Contents/Library/LaunchDaemons/` on macOS.
pub const MACOS_PLIST_NAME: &str = "com.basedatum.theuth.netcapd.plist";

/// Status returned by `netcap_helper_status`, `netcap_helper_install`, and `netcap_helper_uninstall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct NetcapHelperStatus {
    /// `not_installed` | `requires_approval` | `enabled` | `running` | `outdated` | `unavailable`.
    pub state: String,
    /// `macos` | `windows` | `linux`.
    pub os: String,
    /// Whether this desktop app build can trigger install/approval on this OS.
    pub can_install: bool,
    /// Plain-language status explanation or next step.
    pub detail: String,
    /// Always `"IP geolocation by DB-IP.com"`.
    pub attribution: String,
}

impl NetcapHelperStatus {
    /// Build a clean `unavailable` fallback status.
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            state: "unavailable".into(),
            os: std::env::consts::OS.into(),
            can_install: false,
            detail: detail.into(),
            attribution: DBIP_ATTRIBUTION.into(),
        }
    }
}

/// Current state of `theuth-netcapd` on this machine.
#[tauri::command]
pub async fn netcap_helper_status() -> NetcapHelperStatus {
    #[cfg(target_os = "macos")]
    {
        macos::status()
    }
    #[cfg(target_os = "linux")]
    {
        linux::status()
    }
    #[cfg(target_os = "windows")]
    {
        windows::status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        NetcapHelperStatus::unavailable("packet capture helper is not supported on this platform")
    }
}

/// Trigger the OS-native opt-in install/registration of `theuth-netcapd` (one admin prompt).
#[tauri::command]
pub async fn netcap_helper_install() -> Result<NetcapHelperStatus, String> {
    #[cfg(target_os = "macos")]
    {
        macos::install()
    }
    #[cfg(target_os = "linux")]
    {
        linux::install()
    }
    #[cfg(target_os = "windows")]
    {
        windows::install()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(NetcapHelperStatus::unavailable(
            "packet capture helper is not supported on this platform",
        ))
    }
}

/// Unregister / remove `theuth-netcapd`.
#[tauri::command]
pub async fn netcap_helper_uninstall() -> Result<NetcapHelperStatus, String> {
    #[cfg(target_os = "macos")]
    {
        macos::uninstall()
    }
    #[cfg(target_os = "linux")]
    {
        linux::uninstall()
    }
    #[cfg(target_os = "windows")]
    {
        windows::uninstall()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(NetcapHelperStatus::unavailable(
            "packet capture helper is not supported on this platform",
        ))
    }
}

/// Open the OS approval panel (macOS System Settings → Login Items & Extensions); no-op on other OSes.
#[tauri::command]
pub async fn netcap_open_login_items() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::open_login_items()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}
