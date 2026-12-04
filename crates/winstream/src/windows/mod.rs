//! Windows 10/11 native window streaming driver placeholder (replaced by Lane 2).

use async_trait::async_trait;

use crate::fallback::UnsupportedHost;
use crate::host::{
    ControlMode, ControlModeReply, DriverHostKind, Host, HostConfig, HostError, HostPlatform,
    OpenedStream, QualityUpdate, StreamConfig, WindowId, WindowInfo, WindowInputEvent,
    WindowInputReply, WindowResizeResult,
};
use crate::restore::SavedWindowFrame;

/// Windows 10/11 [`Host`] driver (Wave 0 placeholder delegating to [`UnsupportedHost`] until Lane 2 lands).
pub struct WindowsHost {
    inner: UnsupportedHost,
}

impl WindowsHost {
    /// Construct the Windows window host driver.
    pub fn new(_config: HostConfig) -> Result<Self, HostError> {
        Ok(Self {
            inner: UnsupportedHost::new(
                HostPlatform::Windows,
                "Windows window driver not yet implemented (Lane 2)",
            ),
        })
    }
}

#[async_trait]
impl Host for WindowsHost {
    fn driver_host(&self) -> DriverHostKind {
        self.inner.driver_host()
    }

    fn platform(&self) -> HostPlatform {
        self.inner.platform()
    }

    async fn list_windows(&self, app_filter: Option<&str>) -> Result<Vec<WindowInfo>, HostError> {
        self.inner.list_windows(app_filter).await
    }

    async fn open_stream(
        &self,
        window_id: &WindowId,
        config: StreamConfig,
    ) -> Result<OpenedStream, HostError> {
        self.inner.open_stream(window_id, config).await
    }

    async fn close_stream(&self, stream_id: &str) -> Result<(), HostError> {
        self.inner.close_stream(stream_id).await
    }

    async fn send_input(
        &self,
        window_id: &WindowId,
        event: WindowInputEvent,
    ) -> Result<WindowInputReply, HostError> {
        self.inner.send_input(window_id, event).await
    }

    async fn resize_window(
        &self,
        window_id: &WindowId,
        width: f64,
        height: f64,
    ) -> Result<WindowResizeResult, HostError> {
        self.inner.resize_window(window_id, width, height).await
    }

    async fn focus_window(&self, window_id: &WindowId, pop_out: bool) -> Result<(), HostError> {
        self.inner.focus_window(window_id, pop_out).await
    }

    async fn set_control_mode(
        &self,
        window_id: &WindowId,
        mode: ControlMode,
    ) -> Result<ControlModeReply, HostError> {
        self.inner.set_control_mode(window_id, mode).await
    }

    async fn request_idr(&self, window_id: &WindowId) -> Result<(), HostError> {
        self.inner.request_idr(window_id).await
    }

    async fn update_quality(
        &self,
        window_id: &WindowId,
        quality: QualityUpdate,
    ) -> Result<(), HostError> {
        self.inner.update_quality(window_id, quality).await
    }

    async fn restore_orphaned(&self, entries: &[SavedWindowFrame]) -> Result<(), HostError> {
        self.inner.restore_orphaned(entries).await
    }

    async fn shutdown(&self) -> Result<(), HostError> {
        self.inner.shutdown().await
    }
}
