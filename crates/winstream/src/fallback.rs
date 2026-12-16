//! Unsupported-platform stub [`Host`] implementation (design 240 §2.1, §5).
//!
//! Used on targets without a native desktop window driver (iOS, Android, BSDs)
//! and temporarily by placeholder platform modules before Lanes 1b/2/3 land.

use async_trait::async_trait;

use crate::host::{
    CapturePermissionState, ControlMode, ControlModeReply, DisplayDescriptor, DriverHostKind, Host,
    HostError, HostPlatform, OpenedStream, StreamConfig, WindowId, WindowInfo, WindowInputEvent,
    WindowInputReply, WindowResizeResult,
};

/// Stub [`Host`] that returns [`HostError::UnsupportedPlatform`] for all live operations.
#[derive(Clone, Debug)]
pub struct UnsupportedHost {
    platform: HostPlatform,
    reason: String,
}

impl UnsupportedHost {
    /// Create a stub host reporting `platform` and `reason`.
    #[must_use]
    pub fn new(platform: HostPlatform, reason: impl Into<String>) -> Self {
        Self {
            platform,
            reason: reason.into(),
        }
    }

    fn err(&self) -> HostError {
        HostError::UnsupportedPlatform(self.reason.clone())
    }
}

#[async_trait]
impl Host for UnsupportedHost {
    fn driver_host(&self) -> DriverHostKind {
        DriverHostKind::Fallback
    }

    fn platform(&self) -> HostPlatform {
        self.platform
    }

    async fn list_windows(&self, _app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        Err(self.err())
    }

    async fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, HostError> {
        Ok(Vec::new())
    }

    async fn capture_permission(&self, _prompt: bool) -> Result<CapturePermissionState, HostError> {
        Ok(CapturePermissionState {
            capture_granted: false,
            input_granted: false,
            reason: Some(self.reason.clone()),
        })
    }

    async fn open_stream(
        &self,
        _window_id: &WindowId,
        _config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        Err(self.err())
    }

    async fn close_stream(&self, _stream_id: &str) -> Result<(), HostError> {
        Err(self.err())
    }

    async fn send_input(
        &self,
        _window_id: &WindowId,
        _event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        Err(self.err())
    }

    async fn resize_window(
        &self,
        _window_id: &WindowId,
        _width: f64,
        _height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        Err(self.err())
    }

    async fn focus_window(&self, _window_id: &WindowId, _pop_out: bool) -> Result<(), HostError> {
        Err(self.err())
    }

    async fn set_control_mode(
        &self,
        _window_id: &WindowId,
        _mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        Err(self.err())
    }

    async fn request_idr(&self, _window_id: &WindowId) -> Result<(), HostError> {
        Err(self.err())
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        Ok(())
    }
}
