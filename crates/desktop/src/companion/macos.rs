//! macOS: launch the nested companion without activating it, follow it by bundle id, hand the menu
//! bar over (D9), and stop it at quit (130 §5.8). Not `NSWorkspace.didLaunch/didTerminateApplication`
//! as §5.8 planned: AppKit does not post those for `LSUIElement` apps (Apple, NSWorkspace docs; verified
//! here against the spike bundle), so the companion is polled by bundle id instead.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSError, NSString, NSURL};
use tauri::{AppHandle, Emitter};

use super::{ALIVE_EVENT, Alive, BUNDLE_ID, login_item};

/// Where the bundler-free packaging step (`scripts/package-macos.sh`) puts the helper, relative to
/// `Contents/`; TN2206's sanctioned login-item location, required by `SMAppService` (spike SA §4).
const NESTED: &str = "Library/LoginItems/Theuth Companion.app";
/// `tauri dev` has no bundle: point this at a built `Theuth Companion.app` to test the hand-over.
const DEV_ENV: &str = "THEUTH_COMPANION_APP";
/// `terminate()` is an Apple Event; the companion gets this long before `forceTerminate()`.
const QUIT_GRACE: Duration = Duration::from_secs(2);
/// How often [`watch`] asks LaunchServices; the bound on how long two menu bar icons can overlap after
/// the companion starts or exits on its own (our own launch flips it immediately).
const POLL: Duration = Duration::from_secs(2);

/// Last observed state (initial check, our launch, or the poll); `companion_alive` reads it. The tray
/// starts visible, matching `false`.
static ALIVE: AtomicBool = AtomicBool::new(false);

/// In `setup`, on the main thread: take stock, launch if needed, keep watching.
pub fn init(app: &AppHandle) -> anyhow::Result<()> {
    if disabled() {
        tracing::info!("companion: THEUTH_NO_COMPANION set; not launching or watching");
        return Ok(());
    }
    let running = !running().is_empty();
    set_alive(app, running);
    if running {
        tracing::info!("companion: already running");
    } else {
        let _ = login_item::sync();
        // Always launch when not running, even if `SMAppService` is `Enabled`: after
        // `companion::terminate()` exits 0 on quit or update ("Install and restart"),
        // launchd will not relaunch the login item until the next login. The companion's
        // own single-instance guard in `main.swift` deduplicates any simultaneous launch at login.
        if let Some(path) = locate() {
            launch(app, &path);
        } else {
            tracing::info!(
                "companion: no bundle at Contents/{NESTED} and ${DEV_ENV} unset; not launching"
            );
        }
    }
    watch(app);
    Ok(())
}

pub fn alive() -> bool {
    ALIVE.load(SeqCst)
}

/// Quit handshake, after the engine's `shutdown` and before the sidecar stops: `terminate()`, then
/// `forceTerminate()` on whatever is still there after [`QUIT_GRACE`]. Blocks the caller: the quit worker
/// (163 D1), or `RunEvent::Exit` for an exit that bypassed it. Safe off the main thread: `NSRunningApplication`
/// is documented thread-safe (objc2 does not mark it main-thread-only), and both calls only send an event.
pub fn terminate() {
    if disabled() {
        return;
    }
    let apps = running();
    if apps.is_empty() {
        return;
    }
    for app in &apps {
        app.terminate();
    }
    let deadline = Instant::now() + QUIT_GRACE;
    // `isTerminated` only updates on the main run loop, which may be busy or stopped; ask the kernel.
    let gone = |app: &NSRunningApplication| {
        // SAFETY: signal 0 checks for existence only.
        unsafe { libc::kill(app.processIdentifier(), 0) != 0 }
    };
    while Instant::now() < deadline && !apps.iter().all(|a| gone(a)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    for app in apps.iter().filter(|a| !gone(a)) {
        tracing::warn!("companion: did not quit in {QUIT_GRACE:?}; forceTerminate");
        app.forceTerminate();
    }
}

/// `THEUTH_NO_COMPANION=1`: a side-by-side dev app must neither launch nor quit the production
/// companion (it finds it by bundle id, so quitting the dev app would quit the user's companion).
fn disabled() -> bool {
    std::env::var_os("THEUTH_NO_COMPANION").is_some_and(|v| !v.is_empty() && v != "0")
}

fn running() -> Vec<objc2::rc::Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(BUNDLE_ID))
        .to_vec()
}

/// `<bundle>/Contents/MacOS/theuth-desktop` → `<bundle>/Contents/<NESTED>`; else [`DEV_ENV`].
fn locate() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let nested = exe.parent()?.parent()?.join(NESTED);
    if nested.is_dir() {
        return Some(nested);
    }
    std::env::var_os(DEV_ENV)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// `openApplication(at:configuration:)` with `activates = false`: the rail must never take focus (D4).
/// The completion handler (a concurrent queue) flips alive at once; everything it touches is `Send`.
fn launch(app: &AppHandle, path: &std::path::Path) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setActivates(false);
    config.setAddsToRecentItems(false);
    let shown = path.display().to_string();
    let app = app.clone();
    let done = block2::RcBlock::new(move |_: *mut NSRunningApplication, err: *mut NSError| {
        // SAFETY: AppKit hands a valid `NSError` or null.
        match unsafe { err.as_ref() } {
            Some(e) => tracing::warn!("companion: launch {shown}: {}", e.localizedDescription()),
            None => {
                tracing::info!("companion: launched {shown}");
                set_alive(&app, true);
            }
        }
    });
    NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
        &url,
        &config,
        Some(&done),
    );
}

/// On a change: store, announce, and swap the menu bar presence (D9: one theuth in the menu bar).
fn set_alive(app: &AppHandle, alive: bool) {
    if ALIVE.swap(alive, SeqCst) == alive {
        return;
    }
    tracing::info!(
        "companion: alive={alive}; tray {}",
        if alive { "hidden" } else { "shown" }
    );
    if let Err(e) = app.emit(ALIVE_EVENT, Alive { alive }) {
        tracing::warn!(error = %e, "emit {ALIVE_EVENT}");
    }
    if let Some(tray) = app.tray_by_id("main")
        && let Err(e) = tray.set_visible(!alive)
    {
        tracing::warn!(error = %e, "tray set_visible");
    }
}

/// Poll `runningApplications(withBundleIdentifier:)` off the main thread (it is thread-safe, see
/// [`terminate`]) and only hop to the main thread when the alive state actually changes. Starts at
/// [`POLL`] after init or any transition and backs off while steady (`POLL_ALIVE_MAX` while running,
/// `POLL_IDLE_MAX` when stopped/absent).
const POLL_ALIVE_MAX: Duration = Duration::from_secs(10);
const POLL_IDLE_MAX: Duration = Duration::from_secs(30);

fn next_poll(current: Duration, is_alive: bool, changed: bool) -> Duration {
    if changed {
        return POLL;
    }
    let cap = if is_alive {
        POLL_ALIVE_MAX
    } else {
        POLL_IDLE_MAX
    };
    current.saturating_mul(2).min(cap)
}

fn watch(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut delay = POLL;
        loop {
            tokio::time::sleep(delay).await;
            let Ok(now_alive) =
                tauri::async_runtime::spawn_blocking(|| !running().is_empty()).await
            else {
                return;
            };
            let changed = now_alive != alive();
            if changed {
                let handle = app.clone();
                if app
                    .run_on_main_thread(move || set_alive(&handle, now_alive))
                    .is_err()
                {
                    return;
                }
            }
            delay = next_poll(delay, now_alive, changed);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_backs_off_when_steady_and_resets_on_change() {
        assert_eq!(next_poll(POLL, false, false), Duration::from_secs(4));
        assert_eq!(
            next_poll(Duration::from_secs(16), false, false),
            POLL_IDLE_MAX
        );
        assert_eq!(
            next_poll(Duration::from_secs(8), true, false),
            POLL_ALIVE_MAX
        );
        assert_eq!(next_poll(POLL_IDLE_MAX, true, true), POLL);
        assert_eq!(next_poll(POLL_ALIVE_MAX, false, true), POLL);
    }
}
