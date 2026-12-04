//! Optional integration with an **already-installed**
//! `VirtualDrivers/Virtual-Display-Driver` (IddCx 1.11, MIT) over
//! `\\.\pipe\MTTVirtualDisplayPipe` (design 240 §2.0, §2.1, §5).
//!
//! `theuth` **never** bundles or installs a virtual display driver. When
//! `computer.windows_vdd` is `auto` and `\\.\pipe\MTTVirtualDisplayPipe` is
//! reachable, this module can add 1 virtual monitor positioned diagonally off
//! the primary monitor (`(main_w, main_h)`) so streamed windows park cleanly
//! off-screen, and resets `SETDISPLAYCOUNT 0` on last-pane close or crash sweep.
//! When the pipe is absent or disabled, callers degrade cleanly to in-place WGC
//! capture (which still captures occluded windows on Windows 10/11).

use std::ffi::OsStr;
use std::io::Write;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_ALLOW_CHANGES,
    SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, GENERIC_WRITE, LPARAM, POINTL, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::core::{BOOL, PCWSTR};

use crate::host::HostError;
use crate::windows::resize::RectI32;

/// Named pipe exposed by an already-installed `VirtualDrivers/Virtual-Display-Driver` service.
pub const VDD_PIPE_NAME: &str = r"\\.\pipe\MTTVirtualDisplayPipe";

/// How long to wait for Windows to surface the new virtual monitor after `RELOAD_DRIVER`.
const VDD_ONLINE_TIMEOUT: Duration = Duration::from_secs(3);
const VDD_POLL_INTERVAL: Duration = Duration::from_millis(150);

/// Snapshot of a physical/virtual display monitor enumerated via `EnumDisplayMonitors`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorSnapshot {
    /// Monitor handle (`HMONITOR as u64`).
    pub display_id: u64,
    /// Full monitor rectangle in virtual-desktop physical pixels.
    pub rect: RectI32,
    /// Work-area rectangle in virtual-desktop physical pixels.
    pub work_rect: RectI32,
    /// True if this is the primary Windows monitor (`MONITORINFOF_PRIMARY`).
    pub primary: bool,
}

/// Active virtual display allocation backed by an already-installed VDD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveVdd {
    /// Display ID (`HMONITOR as u64`) of the newly activated virtual monitor.
    pub display_id: u64,
    /// Physical rectangle of the virtual monitor after diagonal placement.
    pub rect: RectI32,
}

/// Compute the diagonal top-left origin `(main_right, main_bottom)` for placing a
/// virtual display off the corner of the primary monitor (keeps primary at `(0, 0)`
/// and prevents accidental cursor wander along shared edges).
#[must_use]
pub const fn compute_diagonal_origin(primary_rect: RectI32) -> (i32, i32) {
    (primary_rect.right, primary_rect.bottom)
}

/// Enumerate all active Windows monitors via `EnumDisplayMonitors`.
#[must_use]
pub fn enumerate_monitors() -> Vec<MonitorSnapshot> {
    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _clip: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `lparam` points to the stack-owned `Vec<MonitorSnapshot>` below.
        let out = unsafe { &mut *(lparam.0 as *mut Vec<MonitorSnapshot>) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info.cbSize` is initialized before calling `GetMonitorInfoW`.
        if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
            out.push(MonitorSnapshot {
                display_id: hmon.0 as usize as u64,
                rect: RectI32::from(info.rcMonitor),
                work_rect: RectI32::from(info.rcWork),
                primary: (info.dwFlags & 1) != 0, // MONITORINFOF_PRIMARY = 0x1
            });
        }
        BOOL(1)
    }

    let mut monitors: Vec<MonitorSnapshot> = Vec::new();
    // SAFETY: Passing valid callback and stack pointer to `EnumDisplayMonitors`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM((&raw mut monitors) as isize),
        );
    }
    monitors
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Send a single control command line to `\\.\pipe\MTTVirtualDisplayPipe`.
///
/// Returns `Ok(())` if the pipe exists and accepted the command, or `Err(HostError::Unavailable)`
/// when the Virtual-Display-Driver is not installed or its pipe is closed.
pub fn send_vdd_command(command: &str) -> Result<(), HostError> {
    let wide = to_wide_null(VDD_PIPE_NAME);
    // SAFETY: Opening existing named pipe with `CreateFileW`.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| {
        HostError::Unavailable(format!(
            "Virtual-Display-Driver pipe {VDD_PIPE_NAME} unavailable: {e}"
        ))
    })?;

    let payload = if command.ends_with('\n') {
        command.as_bytes().to_vec()
    } else {
        let mut buf = Vec::with_capacity(command.len() + 1);
        buf.extend_from_slice(command.as_bytes());
        buf.push(b'\n');
        buf
    };

    // SAFETY: `handle` is an exclusively owned Win32 pipe handle from `CreateFileW`; `File` closes it on drop.
    let mut pipe_file = unsafe { std::fs::File::from_raw_handle(handle.0) };
    pipe_file
        .write_all(&payload)
        .and_then(|()| pipe_file.flush())
        .map_err(|e| HostError::Other(format!("VDD pipe write {command:?} failed: {e}")))?;

    debug!(command = %command.trim(), written = payload.len(), "sent Windows VDD pipe command");
    Ok(())
}

/// Probe whether an already-installed Virtual-Display-Driver pipe is listening.
#[must_use]
pub fn is_vdd_available() -> bool {
    let wide = to_wide_null(VDD_PIPE_NAME);
    // SAFETY: Non-creating probe against existing named pipe.
    match unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    } {
        Ok(handle) => {
            // SAFETY: Closing probe handle immediately.
            unsafe {
                let _ = CloseHandle(handle);
            }
            true
        }
        Err(_) => false,
    }
}

/// Activate 1 virtual monitor on an already-installed Virtual-Display-Driver and
/// position it diagonally at `(main_w, main_h)` while keeping the primary monitor.
///
/// Returns `Ok(None)` when the driver is not installed or fails to bring a new monitor online
/// within [`VDD_ONLINE_TIMEOUT`] so the caller degrades cleanly to in-place WGC capture.
pub fn activate_vdd() -> Result<Option<ActiveVdd>, HostError> {
    if !is_vdd_available() {
        return Ok(None);
    }

    let before = enumerate_monitors();
    let primary_rect = before
        .iter()
        .find(|m| m.primary)
        .or_else(|| before.first())
        .map(|m| m.rect)
        .unwrap_or(RectI32 {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        });

    if let Err(err) = send_vdd_command("SETDISPLAYCOUNT 1") {
        debug!(%err, "VDD SETDISPLAYCOUNT 1 unavailable; falling back to in-place WGC");
        return Ok(None);
    }
    if let Err(err) = send_vdd_command("RELOAD_DRIVER") {
        warn!(%err, "VDD RELOAD_DRIVER failed; resetting VDD count and falling back to in-place WGC");
        let _ = reset_vdd();
        return Ok(None);
    }

    let deadline = Instant::now() + VDD_ONLINE_TIMEOUT;
    let mut new_monitor: Option<MonitorSnapshot> = None;

    while Instant::now() < deadline {
        let current = enumerate_monitors();
        if let Some(found) = current
            .iter()
            .find(|m| !m.primary && !before.iter().any(|b| b.display_id == m.display_id))
        {
            new_monitor = Some(*found);
            break;
        }
        std::thread::sleep(VDD_POLL_INTERVAL);
    }

    let Some(mut vmon) = new_monitor else {
        warn!("VDD did not expose a new monitor within timeout; resetting and using in-place WGC");
        let _ = reset_vdd();
        return Ok(None);
    };

    let (diag_x, diag_y) = compute_diagonal_origin(primary_rect);
    if let Err(err) = position_monitor_diagonally(vmon.rect, diag_x, diag_y) {
        warn!(%err, "SetDisplayConfig diagonal placement failed; using VDD default position");
    } else {
        // Re-read monitor coordinates after SetDisplayConfig.
        let after = enumerate_monitors();
        if let Some(updated) = after
            .iter()
            .find(|m| m.display_id == vmon.display_id)
            .or_else(|| {
                after
                    .iter()
                    .find(|m| !m.primary && !before.iter().any(|b| b.display_id == m.display_id))
            })
        {
            vmon = *updated;
        }
    }

    info!(
        display_id = vmon.display_id,
        left = vmon.rect.left,
        top = vmon.rect.top,
        width = vmon.rect.width(),
        height = vmon.rect.height(),
        "activated already-installed Windows Virtual-Display-Driver monitor"
    );

    Ok(Some(ActiveVdd {
        display_id: vmon.display_id,
        rect: vmon.rect,
    }))
}

/// Reset the Virtual-Display-Driver back to 0 virtual displays (`SETDISPLAYCOUNT 0` + `RELOAD_DRIVER`).
///
/// Safe to call unconditionally during last-pane close or crash-recovery sweep; ignores absence
/// of the VDD pipe.
pub fn reset_vdd() -> Result<(), HostError> {
    if !is_vdd_available() {
        return Ok(());
    }
    send_vdd_command("SETDISPLAYCOUNT 0")?;
    let _ = send_vdd_command("RELOAD_DRIVER");
    info!("reset Windows Virtual-Display-Driver to SETDISPLAYCOUNT 0");
    Ok(())
}

/// Reposition the newly added monitor's source mode to `(diag_x, diag_y)` via `SetDisplayConfig`,
/// leaving the primary monitor untouched at `(0, 0)`.
fn position_monitor_diagonally(
    current_rect: RectI32,
    diag_x: i32,
    diag_y: i32,
) -> Result<(), HostError> {
    let mut num_paths: u32 = 0;
    let mut num_modes: u32 = 0;

    // SAFETY: Querying display config buffer sizes with valid out-pointers.
    let err = unsafe {
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes)
    };
    if err != ERROR_SUCCESS {
        return Err(HostError::Other(format!(
            "GetDisplayConfigBufferSizes failed: {err:?}"
        )));
    }

    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];

    // SAFETY: Calling `QueryDisplayConfig` with slices sized by `GetDisplayConfigBufferSizes`.
    let err = unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(HostError::Other(format!(
            "QueryDisplayConfig failed: {err:?}"
        )));
    }
    paths.truncate(num_paths as usize);
    modes.truncate(num_modes as usize);

    let mut updated = false;
    for mode in &mut modes {
        if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            // SAFETY: Discriminant `DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE` selects `sourceMode`.
            let src = unsafe { &mut mode.Anonymous.sourceMode };
            if src.position.x == current_rect.left && src.position.y == current_rect.top {
                src.position = POINTL {
                    x: diag_x,
                    y: diag_y,
                };
                updated = true;
                break;
            }
        }
    }

    if !updated {
        return Err(HostError::Other(
            "could not locate VDD source mode in QueryDisplayConfig output".to_owned(),
        ));
    }

    // Apply in-memory without `SDC_SAVE_TO_DATABASE` so an unclean crash never permanently
    // mutates the user's saved Windows display topology.
    // SAFETY: Passing slices returned by `QueryDisplayConfig` with one updated source position.
    let status = unsafe {
        SetDisplayConfig(
            Some(&paths),
            Some(&modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };
    if status != ERROR_SUCCESS.0 as i32 {
        return Err(HostError::Other(format!(
            "SetDisplayConfig failed with status {status}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagonal_origin_places_virtual_monitor_at_primary_corner() {
        let primary = RectI32 {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(compute_diagonal_origin(primary), (2560, 1440));
    }

    #[test]
    fn vdd_pipe_name_matches_spec() {
        assert_eq!(VDD_PIPE_NAME, r"\\.\pipe\MTTVirtualDisplayPipe");
    }
}
