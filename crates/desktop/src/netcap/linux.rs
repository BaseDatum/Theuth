//! Linux `pkexec` + `setcap` helper management for `theuth-netcapd` (design 251 Part C FC3,
//! lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{DBIP_ATTRIBUTION, NetcapHelperStatus};

const INSTALLED_DIR: &str = "/usr/local/libexec/theuth";
const INSTALLED_HELPER: &str = "/usr/local/libexec/theuth/theuth-netcapd";
const HELPER_BIN_NAME: &str = "theuth-netcapd";

fn pkexec_available() -> bool {
    if Path::new("/usr/bin/pkexec").is_file() {
        return true;
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join("pkexec").is_file())
}

fn bundled_helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(HELPER_BIN_NAME);
    candidate.is_file().then_some(candidate)
}

/// Probe `/usr/local/libexec/theuth/theuth-netcapd` presence and `pkexec` availability.
pub fn status() -> NetcapHelperStatus {
    if Path::new(INSTALLED_HELPER).is_file() {
        return NetcapHelperStatus {
            state: "enabled".into(),
            os: "linux".into(),
            can_install: true,
            detail: format!("Packet capture helper is installed at {INSTALLED_HELPER}."),
            attribution: DBIP_ATTRIBUTION.into(),
        };
    }

    let can_install = pkexec_available();
    let detail = if can_install {
        "Enable the opt-in packet capture helper (pkexec + setcap cap_net_raw,cap_net_admin+ep)."
            .into()
    } else {
        "pkexec was not found on PATH; install polkit or grant cap_net_raw,cap_net_admin+ep to theuth-netcapd manually."
            .into()
    };

    NetcapHelperStatus {
        state: "not_installed".into(),
        os: "linux".into(),
        can_install,
        detail,
        attribution: DBIP_ATTRIBUTION.into(),
    }
}

/// Install `theuth-netcapd` under `/usr/local/libexec/theuth/` with `cap_net_raw,cap_net_admin+ep` via `pkexec`.
pub fn install() -> Result<NetcapHelperStatus, String> {
    let Some(src) = bundled_helper_path() else {
        return Ok(NetcapHelperStatus::unavailable(
            "Packet capture helper binary (theuth-netcapd) is not bundled beside this executable.",
        ));
    };
    if !pkexec_available() {
        return Err("pkexec is not available on this machine".into());
    }

    let out = Command::new("pkexec")
        .arg("/bin/sh")
        .arg("-euc")
        .arg("install -d -m 0755 \"$1\" && install -m 0755 \"$2\" \"$3\" && setcap cap_net_raw,cap_net_admin+ep \"$3\"")
        .arg("_")
        .arg(INSTALLED_DIR)
        .arg(&src)
        .arg(INSTALLED_HELPER)
        .output()
        .map_err(|e| format!("failed to launch pkexec: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("pkexec install failed with status {}", out.status)
        } else {
            format!("pkexec install failed: {stderr}")
        });
    }

    Ok(status())
}

/// Remove `/usr/local/libexec/theuth/theuth-netcapd` via `pkexec`.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    if !Path::new(INSTALLED_HELPER).exists() {
        return Ok(status());
    }
    if !pkexec_available() {
        return Err("pkexec is not available on this machine".into());
    }

    let out = Command::new("pkexec")
        .args(["rm", "-f", INSTALLED_HELPER])
        .output()
        .map_err(|e| format!("failed to launch pkexec: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("pkexec remove failed with status {}", out.status)
        } else {
            format!("pkexec remove failed: {stderr}")
        });
    }

    Ok(status())
}
