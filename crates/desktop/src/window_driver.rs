//! 240 §2.2: Private Unix domain socket window driver host inside `theuth-desktop`.
//!
//! - **macOS:** Always started during `desktop::configure` `.setup(...)` so `CGVirtualDisplay`,
//!   ScreenCaptureKit, and SkyLight run inside the signed `Theuth.app` bundle (`io.theuth.mac`)
//!   with access to the AppKit main-thread `CFRunLoop`.
//! - **Linux:** Started only on Wayland desktops (`WAYLAND_DISPLAY` set) so `xdg-desktop-portal`
//!   binds `restore_token`s to `theuth-desktop`'s `.desktop` app-id and uses GStreamer (`linux-gst`).
//!   On X11 desktops, `t` runs `winstream::LocalHost` in-process.
//!
//! Exposes `<data_dir>/window-driver.sock` (`0600`) + `<data_dir>/window-driver.json` (`0600`,
//! peer UID + 32-byte token verified by [`winstream::UdsServer`]).

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tauri::AppHandle;
use winstream::{Host, HostConfig, LocalHost, RestoreJournal, UdsServer};

/// Maximum time [`shutdown`] waits for streams to stop and windows to restore during app exit.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

struct ActiveDriver {
    server: Arc<UdsServer>,
}

static DRIVER: OnceLock<Mutex<Option<ActiveDriver>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<ActiveDriver>> {
    DRIVER.get_or_init(|| Mutex::new(None))
}

/// Start the private UDS window driver host if appropriate for this OS/session.
///
/// Safe to call once during `desktop::configure` `.setup(...)`; errors are logged
/// rather than fatal so the desktop shell continues even if binding fails.
pub fn start(app: &AppHandle) {
    #[cfg(target_os = "linux")]
    {
        let on_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if !on_wayland {
            tracing::debug!(
                "WAYLAND_DISPLAY not set; skipping desktop UDS window driver (t uses in-process X11 LocalHost)"
            );
            return;
        }
    }

    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        winstream::macos::register_main_thread_executor(Box::new(move |job| {
            if let Err(e) = handle.run_on_main_thread(job) {
                tracing::warn!(
                    error = %e,
                    "failed to dispatch CGVirtualDisplay work onto AppKit main thread"
                );
            }
        }));
    }

    #[cfg(not(target_os = "macos"))]
    let _ = app;

    let data_dir = crate::launch::data_dir();

    let host = match LocalHost::new(HostConfig::new(data_dir.clone())) {
        Ok(h) => Arc::new(h),
        Err(e) => {
            tracing::warn!(error = %e, "failed to initialize winstream::LocalHost in desktop app");
            return;
        }
    };

    // Startup crash-recovery sweep (§2.3): restore any windows left behind by a dead previous host.
    let journal = RestoreJournal::new(&data_dir);
    match journal.read_stale() {
        Ok(Some(stale)) => {
            tracing::info!(
                dead_pid = stale.host_pid,
                windows = stale.windows.len(),
                "sweeping orphaned window-pane-restore.json entries at desktop startup"
            );
            let sweep_host = Arc::clone(&host);
            let sweep_journal = journal.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = sweep_host.restore_orphaned(&stale.windows).await {
                    tracing::warn!(error = %e, "orphaned window restore sweep failed");
                }
                if let Err(e) = sweep_journal.clear() {
                    tracing::warn!(error = %e, "failed to clear stale restore journal");
                }
            });
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "failed to inspect window-pane-restore.json on startup");
        }
    }

    // Bind the UDS listener inside Tauri's Tokio runtime context.
    let host_dyn: Arc<dyn Host> = host;
    let bound = tauri::async_runtime::block_on(async move { UdsServer::bind(&data_dir, host_dyn) });

    match bound {
        Ok(server) => {
            tracing::info!(
                sock = %server.meta().sock.display(),
                pid = server.meta().pid,
                "started desktop UDS window driver"
            );
            let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ActiveDriver {
                server: Arc::new(server),
            });
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to bind desktop UDS window driver");
        }
    }
}

/// Synchronously stop all active window streams, restore moved windows, destroy
/// virtual displays, and remove `window-driver.sock` + `window-driver.json` +
/// `window-pane-restore.json` (§2.3).
///
/// Idempotent: safe to call from both `RunEvent::Exit` and `quit::on_exit`.
pub fn shutdown() {
    let taken = {
        let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let Some(active) = taken else {
        return;
    };

    #[cfg(target_os = "macos")]
    winstream::macos::vdisplay::begin_shutdown();

    tracing::info!("shutting down desktop UDS window driver");
    let res = tauri::async_runtime::block_on(async move {
        tokio::time::timeout(SHUTDOWN_TIMEOUT, active.server.shutdown()).await
    });
    match res {
        Ok(Ok(())) => {
            tracing::debug!("desktop UDS window driver shut down cleanly");
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "desktop UDS window driver shutdown error");
        }
        Err(_) => {
            tracing::warn!("desktop UDS window driver shutdown timed out after {SHUTDOWN_TIMEOUT:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_without_start_is_idempotent_noop() {
        shutdown();
        shutdown();
    }
}
