//! Linux X11 + Wayland native window streaming host driver (design 240 §2.0, §2.1, §5).
//!
//! Runtime session detection selects between:
//! - [`wayland::WaylandHost`] when `WAYLAND_DISPLAY` is set (or `XDG_SESSION_TYPE=wayland`)
//! - [`x11::X11Host`] on X11 desktops, `Xvfb`, and Debian+XFCE `Xtigervnc :1` sandbox VMs

pub mod encoder;
pub mod wayland;
pub mod x11;

use async_trait::async_trait;

use crate::host::{
    ControlMode, ControlModeReply, DriverHostKind, Host, HostConfig, HostError, HostPlatform,
    OpenedStream, QualityUpdate, StreamConfig, WindowId, WindowInfo, WindowInputEvent,
    WindowInputReply, WindowResizeResult,
};
use crate::restore::SavedWindowFrame;

/// Detected Linux display server session kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxSessionKind {
    /// Native Wayland session (`WAYLAND_DISPLAY` or `XDG_SESSION_TYPE=wayland`).
    Wayland,
    /// X11 session (`DISPLAY` set, X11 desktop / `Xvfb` / `Xtigervnc :1`).
    X11,
}

/// Pure environment-based Linux session detection (`WAYLAND_DISPLAY` / `XDG_SESSION_TYPE` / `DISPLAY`).
#[must_use]
pub fn detect_session_from_env(
    wayland_display: Option<&str>,
    xdg_session_type: Option<&str>,
    display: Option<&str>,
) -> Option<LinuxSessionKind> {
    let has_wayland = wayland_display.is_some_and(|s| !s.trim().is_empty());
    let has_x11 = display.is_some_and(|s| !s.trim().is_empty());
    let session_type = xdg_session_type.map(|s| s.trim().to_ascii_lowercase());

    if has_wayland {
        return Some(LinuxSessionKind::Wayland);
    }
    match session_type.as_deref() {
        Some("wayland") => Some(LinuxSessionKind::Wayland),
        Some("x11") if has_x11 => Some(LinuxSessionKind::X11),
        _ if has_x11 => Some(LinuxSessionKind::X11),
        _ => None,
    }
}

/// Detect the active Linux display session from process environment variables.
#[must_use]
pub fn detect_session() -> Option<LinuxSessionKind> {
    let wl = std::env::var("WAYLAND_DISPLAY").ok();
    let xdg = std::env::var("XDG_SESSION_TYPE").ok();
    let disp = std::env::var("DISPLAY").ok();
    detect_session_from_env(wl.as_deref(), xdg.as_deref(), disp.as_deref())
}

enum LinuxBackend {
    Wayland(wayland::WaylandHost),
    X11(x11::X11Host),
}

/// Runtime-dispatched Linux [`Host`] supporting both X11 and Wayland sessions.
pub struct LinuxHost {
    inner: LinuxBackend,
}

impl LinuxHost {
    /// Construct the Linux window host driver, auto-detecting Wayland vs X11 at runtime.
    pub fn new(config: HostConfig) -> Result<Self, HostError> {
        let Some(kind) = detect_session() else {
            return Err(HostError::Unavailable(
                "neither WAYLAND_DISPLAY nor DISPLAY is set; for systemd --user units run \
                 `systemctl --user import-environment DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS`"
                    .to_owned(),
            ));
        };

        match kind {
            LinuxSessionKind::Wayland => match wayland::WaylandHost::new(config.clone()) {
                Ok(wl) => Ok(Self {
                    inner: LinuxBackend::Wayland(wl),
                }),
                Err(wl_err) => {
                    if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
                        tracing::warn!(
                            error = %wl_err,
                            "Wayland host init failed; falling back to X11 DISPLAY"
                        );
                        Ok(Self {
                            inner: LinuxBackend::X11(x11::X11Host::new(config)?),
                        })
                    } else {
                        Err(wl_err)
                    }
                }
            },
            LinuxSessionKind::X11 => Ok(Self {
                inner: LinuxBackend::X11(x11::X11Host::new(config)?),
            }),
        }
    }
}

#[async_trait]
impl Host for LinuxHost {
    fn driver_host(&self) -> DriverHostKind {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.driver_host(),
            LinuxBackend::X11(h) => h.driver_host(),
        }
    }

    fn platform(&self) -> HostPlatform {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.platform(),
            LinuxBackend::X11(h) => h.platform(),
        }
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.list_windows(app_filter).await,
            LinuxBackend::X11(h) => h.list_windows(app_filter).await,
        }
    }

    async fn list_displays(&self) -> Result<Vec<crate::host::DisplayDescriptor>, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.list_displays().await,
            LinuxBackend::X11(h) => h.list_displays().await,
        }
    }

    async fn capture_permission(
        &self,
        prompt: bool,
    ) -> Result<crate::host::CapturePermissionState, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.capture_permission(prompt).await,
            LinuxBackend::X11(h) => h.capture_permission(prompt).await,
        }
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.open_stream(window_id, config).await,
            LinuxBackend::X11(h) => h.open_stream(window_id, config).await,
        }
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.close_stream(stream_id).await,
            LinuxBackend::X11(h) => h.close_stream(stream_id).await,
        }
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.send_input(window_id, event).await,
            LinuxBackend::X11(h) => h.send_input(window_id, event).await,
        }
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.resize_window(window_id, width, height).await,
            LinuxBackend::X11(h) => h.resize_window(window_id, width, height).await,
        }
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.focus_window(window_id, pop_out).await,
            LinuxBackend::X11(h) => h.focus_window(window_id, pop_out).await,
        }
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.set_control_mode(window_id, mode).await,
            LinuxBackend::X11(h) => h.set_control_mode(window_id, mode).await,
        }
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.request_idr(window_id).await,
            LinuxBackend::X11(h) => h.request_idr(window_id).await,
        }
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.update_quality(window_id, quality).await,
            LinuxBackend::X11(h) => h.update_quality(window_id, quality).await,
        }
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.restore_orphaned(entries).await,
            LinuxBackend::X11(h) => h.restore_orphaned(entries).await,
        }
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        match &self.inner {
            LinuxBackend::Wayland(h) => h.shutdown().await,
            LinuxBackend::X11(h) => h.shutdown().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_detection_handles_wayland_x11_and_headless() {
        assert_eq!(
            detect_session_from_env(Some("wayland-0"), Some("wayland"), Some(":0")),
            Some(LinuxSessionKind::Wayland)
        );
        assert_eq!(
            detect_session_from_env(None, Some("wayland"), None),
            Some(LinuxSessionKind::Wayland)
        );
        assert_eq!(
            detect_session_from_env(None, Some("x11"), Some(":1")),
            Some(LinuxSessionKind::X11)
        );
        assert_eq!(
            detect_session_from_env(Some(""), None, Some(":1")),
            Some(LinuxSessionKind::X11)
        );
        assert_eq!(detect_session_from_env(None, None, None), None);
    }
}
