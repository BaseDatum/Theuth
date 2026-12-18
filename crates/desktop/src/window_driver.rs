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
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};
use winstream::{Host, HostConfig, LocalHost, RestoreJournal, UdsServer};

/// Maximum time [`shutdown`] waits for streams to stop and windows to restore during app exit.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Default global shortcut that releases HID ("Take control") back to background mode for every
/// active window session from any application (`⌃⌥⎋` on macOS).
pub const RELEASE_HID_SHORTCUT: &str = "Ctrl+Alt+Escape";

struct ActiveDriver {
    server: Arc<UdsServer>,
    app: AppHandle,
    release_shortcut: Option<Shortcut>,
}

static DRIVER: OnceLock<Mutex<Option<ActiveDriver>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<ActiveDriver>> {
    DRIVER.get_or_init(|| Mutex::new(None))
}

/// Register the global [`RELEASE_HID_SHORTCUT`] (`Ctrl+Alt+Escape`) so the user can drop
/// Take Control (HID) back to background mode from any application.
fn register_release_shortcut(app: &AppHandle, server: &Arc<UdsServer>) -> Option<Shortcut> {
    let sc = match RELEASE_HID_SHORTCUT.parse::<Shortcut>() {
        Ok(sc) => sc,
        Err(e) => {
            tracing::warn!(
                shortcut = RELEASE_HID_SHORTCUT,
                error = %e,
                "invalid Take Control release shortcut"
            );
            return None;
        }
    };
    let srv = Arc::clone(server);
    match app
        .global_shortcut()
        .on_shortcut(sc, move |_, _, ev: ShortcutEvent| {
            if ev.state() != ShortcutState::Pressed {
                return;
            }
            let srv = Arc::clone(&srv);
            tauri::async_runtime::spawn(async move {
                let released = srv.release_hid_control().await;
                tracing::info!(
                    shortcut = RELEASE_HID_SHORTCUT,
                    released,
                    "released Take Control (HID) via global shortcut"
                );
            });
        }) {
        Ok(()) => {
            tracing::info!(
                shortcut = RELEASE_HID_SHORTCUT,
                "registered global Take Control release shortcut"
            );
            Some(sc)
        }
        Err(e) => {
            tracing::warn!(
                shortcut = RELEASE_HID_SHORTCUT,
                error = %e,
                "failed to register global Take Control release shortcut"
            );
            None
        }
    }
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

    let data_dir = crate::launch::data_dir();

    let host = match LocalHost::new(HostConfig::new(data_dir.clone())) {
        Ok(h) => Arc::new(h),
        Err(e) => {
            tracing::warn!(error = %e, "failed to initialize winstream::LocalHost in desktop app");
            return;
        }
    };

    // Run startup crash-recovery sweep (§2.3) synchronously BEFORE binding UdsServer
    // so no incoming client stream can race with or have its live journal cleared.
    let host_dyn: Arc<dyn Host> = host;
    let journal = RestoreJournal::new(&data_dir);
    let bound = tauri::async_runtime::block_on(async move {
        sweep_stale_journal(&journal, host_dyn.as_ref()).await;
        UdsServer::bind(&data_dir, host_dyn)
    });

    match bound {
        Ok(server) => {
            tracing::info!(
                sock = %server.meta().sock.display(),
                pid = server.meta().pid,
                "started desktop UDS window driver"
            );
            let server = Arc::new(server);
            let release_shortcut = register_release_shortcut(app, &server);
            let mut guard = slot().lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ActiveDriver {
                server,
                app: app.clone(),
                release_shortcut,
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

    if let Some(sc) = active.release_shortcut
        && let Err(e) = active.app.global_shortcut().unregister(sc)
    {
        tracing::warn!(error = %e, "failed to unregister Take Control release shortcut");
    }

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
            tracing::warn!(
                "desktop UDS window driver shutdown timed out after {SHUTDOWN_TIMEOUT:?}"
            );
        }
    }
}

async fn sweep_stale_journal(journal: &RestoreJournal, host: &dyn Host) {
    sweep_stale_journal_with(journal, |entries| async move {
        host.restore_orphaned(&entries).await
    })
    .await;
}

async fn sweep_stale_journal_with<F, Fut>(journal: &RestoreJournal, restore: F)
where
    F: FnOnce(Vec<winstream::SavedWindowFrame>) -> Fut,
    Fut: std::future::Future<Output = Result<(), winstream::HostError>>,
{
    match journal.read_stale() {
        Ok(Some(stale)) => {
            if stale.windows.is_empty() {
                if let Err(e) = journal.clear_if_host_pid(stale.host_pid) {
                    tracing::warn!(error = %e, "failed to clear empty stale restore journal");
                }
                return;
            }
            tracing::info!(
                dead_pid = stale.host_pid,
                windows = stale.windows.len(),
                "sweeping orphaned window-pane-restore.json entries at desktop startup"
            );
            match tokio::time::timeout(SHUTDOWN_TIMEOUT, restore(stale.windows)).await {
                Ok(Ok(())) => {
                    if let Err(e) = journal.clear_if_host_pid(stale.host_pid) {
                        tracing::warn!(error = %e, "failed to clear stale restore journal");
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(
                        error = %e,
                        "orphaned window restore sweep failed; preserving restore journal"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        "orphaned window restore sweep timed out after {SHUTDOWN_TIMEOUT:?}; preserving restore journal"
                    );
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "failed to inspect window-pane-restore.json on startup");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winstream::{HostError, SavedWindowFrame};

    fn sample_saved() -> SavedWindowFrame {
        SavedWindowFrame {
            native_wid: 42,
            pid: 9999,
            x: 10.0,
            y: 20.0,
            width: 640.0,
            height: 480.0,
            display_id: 1,
            was_minimized: false,
            vdd_activated: false,
        }
    }

    #[test]
    fn release_hid_shortcut_parses() {
        assert!(
            RELEASE_HID_SHORTCUT.parse::<Shortcut>().is_ok(),
            "failed to parse release HID shortcut: {RELEASE_HID_SHORTCUT}"
        );
    }

    #[test]
    fn shutdown_without_start_is_idempotent_noop() {
        shutdown();
        shutdown();
    }

    #[tokio::test]
    async fn sweep_stale_journal_preserves_on_error_and_clears_on_success() {
        let dir = std::env::temp_dir().join(format!(
            "theuth-window-driver-sweep-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let path = dir.join(winstream::RESTORE_JOURNAL_FILE);
        // Dead PID that does not match current process.
        let writer = RestoreJournal::at_path(path.clone(), 999_991);
        writer.upsert(sample_saved()).unwrap();

        let reader = RestoreJournal::new(&dir);
        sweep_stale_journal_with(&reader, |_entries| async {
            Err(HostError::Other("simulated restore failure".into()))
        })
        .await;
        assert!(
            reader.load().unwrap().is_some(),
            "journal must be preserved when restore_orphaned fails"
        );

        let restored = Arc::new(Mutex::new(Vec::<SavedWindowFrame>::new()));
        let restored_cb = Arc::clone(&restored);
        sweep_stale_journal_with(&reader, move |entries| async move {
            restored_cb.lock().unwrap().extend(entries);
            Ok(())
        })
        .await;
        assert_eq!(restored.lock().unwrap().len(), 1);
        assert!(
            reader.load().unwrap().is_none(),
            "journal must be cleared after successful restore with matching host_pid"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
