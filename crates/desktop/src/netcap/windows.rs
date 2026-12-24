//! Windows `TheuthNetcap` service management (design 251 Part C FC3, lane `L3-netcapd-helper`).
//!
//! Frozen contract: lane `L3-netcapd-helper` owns this file.

use std::path::PathBuf;
use std::process::Command;

use super::{DBIP_ATTRIBUTION, NetcapHelperStatus};

const PIPE_PATH: &str = r"\\.\pipe\theuth-netcapd";
const SERVICE_NAME: &str = "TheuthNetcap";
const HELPER_BIN_NAME: &str = "theuth-netcapd.exe";

fn pipe_exists() -> bool {
    std::fs::metadata(PIPE_PATH).is_ok()
}

fn bundled_helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join(HELPER_BIN_NAME);
    candidate.is_file().then_some(candidate)
}

fn sc_query_state() -> Option<&'static str> {
    let out = Command::new("sc.exe")
        .args(["query", SERVICE_NAME])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if stdout.contains("RUNNING") {
        Some("running")
    } else {
        Some("enabled")
    }
}

fn run_elevated_cmd(cmd_line: &str) -> Result<(), String> {
    let escaped = cmd_line.replace('\'', "''");
    let ps = format!(
        "$p = Start-Process -FilePath 'cmd.exe' -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '/c', '{escaped}'; exit $p.ExitCode"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .output()
        .map_err(|e| format!("failed to launch elevated helper command: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("elevated service command failed with status {}", out.status)
        } else {
            format!("elevated service command failed: {stderr}")
        });
    }
    Ok(())
}

/// Probe `\\.\pipe\theuth-netcapd` and `TheuthNetcap` service registration.
pub fn status() -> NetcapHelperStatus {
    if pipe_exists() {
        return NetcapHelperStatus {
            state: "running".into(),
            os: "windows".into(),
            can_install: true,
            detail: "TheuthNetcap service is running.".into(),
            attribution: DBIP_ATTRIBUTION.into(),
        };
    }

    if let Some(state) = sc_query_state() {
        let detail = if state == "running" {
            "TheuthNetcap service is running."
        } else {
            "TheuthNetcap service is installed and ready to start."
        };
        return NetcapHelperStatus {
            state: state.into(),
            os: "windows".into(),
            can_install: true,
            detail: detail.into(),
            attribution: DBIP_ATTRIBUTION.into(),
        };
    }

    if bundled_helper_path().is_none() {
        return NetcapHelperStatus::unavailable(
            "Packet capture helper binary (theuth-netcapd.exe) is not bundled beside this executable.",
        );
    }

    NetcapHelperStatus {
        state: "not_installed".into(),
        os: "windows".into(),
        can_install: true,
        detail: "Enable the opt-in TheuthNetcap Windows service for packet capture (one UAC prompt)."
            .into(),
        attribution: DBIP_ATTRIBUTION.into(),
    }
}

/// Trigger one-shot UAC elevated registration of the `TheuthNetcap` service.
pub fn install() -> Result<NetcapHelperStatus, String> {
    let Some(helper) = bundled_helper_path() else {
        return Ok(NetcapHelperStatus::unavailable(
            "Packet capture helper binary (theuth-netcapd.exe) is not bundled beside this executable.",
        ));
    };

    let helper_str = helper.to_string_lossy();
    let create_and_start = format!(
        "(sc.exe query {SERVICE_NAME} >nul 2>&1 || sc.exe create {SERVICE_NAME} binPath= \"\\\"{helper_str}\\\" --pipe theuth-netcapd\" start= demand DisplayName= \"Theuth Packet Capture Helper\") && sc.exe start {SERVICE_NAME}"
    );
    run_elevated_cmd(&create_and_start)?;
    Ok(status())
}

/// Remove the `TheuthNetcap` service.
pub fn uninstall() -> Result<NetcapHelperStatus, String> {
    if !pipe_exists() && sc_query_state().is_none() {
        return Ok(status());
    }
    let stop_and_delete =
        format!("sc.exe stop {SERVICE_NAME} >nul 2>&1 & sc.exe delete {SERVICE_NAME}");
    run_elevated_cmd(&stop_and_delete)?;
    Ok(status())
}
