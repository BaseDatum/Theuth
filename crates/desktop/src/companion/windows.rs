//! Windows (134 D10, §5.5–5.6): launch `<exe dir>\companion\Theuth.Companion.exe`, follow it by the
//! named mutex it holds, hand the notification area over (D9), and stop it at quit — the Windows form
//! of `macos.rs`. Alive = `Local\io.theuth.companion` can be opened; the companion is the only writer
//! (plus [`LAUNCH_GRACE`] for a companion we spawned that has not created it yet, 134 W6).
//! Terminate = `WM_CLOSE` to its rail window class, [`QUIT_GRACE`], then `TerminateProcess`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows_sys::Win32::System::Threading::{
    OpenMutexW, OpenProcess, PROCESS_TERMINATE, SYNCHRONIZATION_SYNCHRONIZE, TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_APP, WM_CLOSE,
};
use windows_sys::core::{PCWSTR, w};

use super::{ALIVE_EVENT, Alive};

/// `Local\io.theuth.companion`: created by the companion at start, released by the kernel at exit (§5.5).
const MUTEX: PCWSTR = w!("Local\\io.theuth.companion");
/// The rail's top-level window class; `WM_CLOSE` here is the companion's quit (§5.5).
const RAIL_CLASS: PCWSTR = w!("TheuthCompanionRail");
/// `WM_APP + 2` (matches `Theuth.Companion.Core.CaptureHiddenWire.MessageId`): desktop "Hidden from
/// capture" sync (`wParam`: `1` = hidden, `0` = visible).
const CAPTURE_HIDDEN_MSG: u32 = WM_APP + 2;
/// Pending capture-hidden value waiting for `TheuthCompanionRail` (`0` = none, `1` = false, `2` = true).
static PENDING_CAPTURE_HIDDEN: AtomicU8 = AtomicU8::new(0);
/// Where `package-windows.ps1` puts the publish folder (a Tauri resource dir, §5.7), relative to the exe.
const NESTED: &str = "companion";
const EXE: &str = "Theuth.Companion.exe";
/// `cargo tauri dev` has no `companion\` beside the exe: point this at a publish folder to test the hand-over.
const DEV_ENV: &str = "THEUTH_COMPANION_APP";
/// `WM_CLOSE` first; `TerminateProcess` for whatever still holds the mutex after this.
const QUIT_GRACE: Duration = Duration::from_secs(2);
/// How often [`watch`] opens the mutex; the bound on two tray icons overlapping after the companion
/// starts or exits on its own (our own launch flips it immediately).
const POLL: Duration = Duration::from_secs(2);
/// 134 W6 item 5: a companion we just launched needs ~0.5 s to reach `OnLaunched` and create its mutex
/// (build-B, f51e3bb3: spawned 01:42:46.178Z, mutex ≈ .70, first poll at .181 saw nothing → the tray
/// icon flickered back for one poll). Until this long after our launch a missing mutex means "still
/// starting" as long as the child process lives; after it, or once the child has exited, the mutex is
/// the truth again.
const LAUNCH_GRACE: Duration = Duration::from_secs(15);

/// Last observed state (initial check, our launch, or the poll); `companion_alive` reads it. The tray
/// starts visible, matching `false`.
static ALIVE: AtomicBool = AtomicBool::new(false);

/// The companion [`launch`] spawned, until the poll sees its mutex (or it exits / the grace ends).
static LAUNCHED: Mutex<Option<Launched>> = Mutex::new(None);

struct Launched {
    child: std::process::Child,
    at: Instant,
}

/// In `setup`, on the main thread: take stock, launch if needed, keep watching.
pub fn init(app: &AppHandle) -> anyhow::Result<()> {
    let running = mutex_held();
    set_alive(app, running);
    if running {
        tracing::info!("companion: already running");
    } else if let Some(path) = locate() {
        launch(app, &path);
    } else {
        tracing::info!(
            "companion: no {NESTED}\\{EXE} beside the exe and %{DEV_ENV}% unset; not launching"
        );
    }
    watch(app);
    Ok(())
}

pub fn alive() -> bool {
    ALIVE.load(SeqCst)
}

/// Sync the desktop's "Hidden from capture" setting to the Windows companion.
///
/// Posts `CAPTURE_HIDDEN_MSG` directly to the companion's hidden `TheuthCompanionRail` host window
/// when it is up (the companion applies it across all its surfaces via `CaptureAffinityGate` and
/// persists `islandHiddenFromCapture` to `%LOCALAPPDATA%\theuth\companion\settings.json`). If the
/// companion is still starting, queues the value for delivery as soon as the host window appears;
/// if the companion is not running at all, updates `islandHiddenFromCapture` in `settings.json`
/// directly so a later standalone launch picks it up too.
pub fn notify_capture_hidden(hidden: bool) {
    if post_capture_hidden(hidden) {
        PENDING_CAPTURE_HIDDEN.store(0, SeqCst);
        tracing::info!(hidden, "companion: posted capture-hidden");
        return;
    }
    PENDING_CAPTURE_HIDDEN.store(if hidden { 2 } else { 1 }, SeqCst);
    let launching = LAUNCHED.lock().unwrap_or_else(|p| p.into_inner()).is_some();
    if !mutex_held() && !launching {
        write_companion_settings_hidden(hidden);
    }
}

fn post_capture_hidden(hidden: bool) -> bool {
    // SAFETY: `FindWindowW` and `PostMessageW` have no thread affinity; null HWND is checked.
    let hwnd: HWND = unsafe { FindWindowW(RAIL_CLASS, std::ptr::null()) };
    if hwnd.is_null() {
        return false;
    }
    unsafe { PostMessageW(hwnd, CAPTURE_HIDDEN_MSG, usize::from(hidden), 0) != 0 }
}

fn deliver_pending_capture_hidden() -> bool {
    let pending = PENDING_CAPTURE_HIDDEN.load(SeqCst);
    if pending == 0 {
        return false;
    }
    let hidden = pending == 2;
    if post_capture_hidden(hidden) {
        let _ = PENDING_CAPTURE_HIDDEN.compare_exchange(pending, 0, SeqCst, SeqCst);
        tracing::info!(hidden, "companion: delivered pending capture-hidden");
        false
    } else {
        true
    }
}

/// `%LOCALAPPDATA%\theuth\companion\settings.json` (`Theuth.Companion.Core.SettingsStore.DefaultPath`).
fn companion_settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| {
            PathBuf::from(base)
                .join("theuth")
                .join("companion")
                .join("settings.json")
        })
}

fn write_companion_settings_hidden_at(path: &std::path::Path, hidden: bool) -> anyhow::Result<()> {
    let mut map = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes)
            .unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(e) => return Err(e.into()),
    };
    map.insert(
        "islandHiddenFromCapture".to_owned(),
        serde_json::Value::Bool(hidden),
    );
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let data = serde_json::to_vec_pretty(&map)?;
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn write_companion_settings_hidden(hidden: bool) {
    let Some(path) = companion_settings_path() else {
        return;
    };
    if let Err(e) = write_companion_settings_hidden_at(&path, hidden) {
        tracing::warn!(error = %e, path = %path.display(), "companion: write islandHiddenFromCapture");
    }
}

/// Quit handshake, after the engine's `shutdown` and before the sidecar stops (and before the NSIS
/// updater replaces `companion\`, which it cannot do while the exe runs). Blocks the caller: the quit worker
/// (163 D1), or `RunEvent::Exit` for an exit that bypassed it. Any thread: `FindWindowW`, `PostMessageW`
/// (posts, never waits on the rail's thread), `OpenMutexW` and `TerminateProcess` have no thread affinity.
/// Also terminates any spawned child still in [`LAUNCHED`] that has not yet created its mutex.
pub fn terminate() {
    let mut launched = LAUNCHED.lock().unwrap_or_else(|p| p.into_inner()).take();
    if !mutex_held() {
        if let Some(mut l) = launched {
            terminate_launched(&mut l.child, QUIT_GRACE);
        }
        return;
    }
    // SAFETY: plain Win32 queries; a null HWND is handled.
    let hwnd: HWND = unsafe { FindWindowW(RAIL_CLASS, std::ptr::null()) };
    let mut pid = 0u32;
    if !hwnd.is_null() {
        // SAFETY: `hwnd` was just found; `pid` is a valid out-pointer.
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    let deadline = Instant::now() + QUIT_GRACE;
    while Instant::now() < deadline && mutex_held() {
        std::thread::sleep(Duration::from_millis(50));
    }
    if !mutex_held() {
        if let Some(mut l) = launched {
            let _ = l.child.try_wait();
        }
        return;
    }
    if pid == 0
        && let Some(l) = launched.as_mut()
        && matches!(l.child.try_wait(), Ok(None))
    {
        pid = l.child.id();
    }
    tracing::warn!("companion: did not quit in {QUIT_GRACE:?}; TerminateProcess");
    if pid != 0 {
        // SAFETY: `OpenProcess` returns null on failure, checked before use; the handle is closed.
        unsafe {
            let h: HANDLE = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    } else {
        // ponytail: no rail window to name a pid (the companion is mid-start or headless) → taskkill by
        // image name; a Toolhelp32 walk is the upgrade if shelling out at quit ever shows up.
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/IM", EXE])
            .status();
    }
}

/// Kill a companion child we just spawned if it is still running before creating its mutex,
/// and wait up to `grace` for it to exit so the exe handle is released before an updater runs.
fn terminate_launched(child: &mut std::process::Child, grace: Duration) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    tracing::info!(
        pid = child.id(),
        "companion: terminating starting child before mutex creation"
    );
    if let Err(e) = child.kill() {
        tracing::warn!(error = %e, "companion: kill starting child");
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the companion holds its mutex. `OpenMutexW` on a name nobody created fails with
/// `ERROR_FILE_NOT_FOUND`; same user, same session, so `SYNCHRONIZE` is always granted when it exists.
fn mutex_held() -> bool {
    // SAFETY: the name is a static wide string; a non-null handle is closed at once.
    unsafe {
        let h = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, MUTEX);
        if h.is_null() {
            return false;
        }
        CloseHandle(h);
        true
    }
}

/// `<exe dir>\companion\Theuth.Companion.exe`; else `%THEUTH_COMPANION_APP%\Theuth.Companion.exe`.
fn locate() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let nested = exe.parent()?.join(NESTED).join(EXE);
    if nested.is_file() {
        return Some(nested);
    }
    std::env::var_os(DEV_ENV)
        .map(|dir| PathBuf::from(dir).join(EXE))
        .filter(|p| p.is_file())
}

/// `CreateProcess` through std with `--launched-by-shell` (§5.5); a WinExe opens no console. The child
/// handle is dropped — std does not kill on drop — so the companion outlives nothing but [`terminate`].
fn launch(app: &AppHandle, path: &std::path::Path) {
    match std::process::Command::new(path)
        .arg("--launched-by-shell")
        .spawn()
    {
        Ok(child) => {
            tracing::info!("companion: launched {}", path.display());
            *LAUNCHED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Launched {
                child,
                at: Instant::now(),
            });
            set_alive(app, true);
        }
        Err(e) => tracing::warn!("companion: launch {}: {e}", path.display()),
    }
}

/// On a change: store, announce, and swap the notification-area presence (D9: one theuth in the tray).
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

/// The poll's verdict from the mutex and the companion we launched (`Some((still running, since the
/// launch))`): `(alive, keep watching the launch)`. Pure, for the tests; [`observe`] feeds it.
fn verdict(held: bool, launched: Option<(bool, Duration)>) -> (bool, bool) {
    match launched {
        None => (held, false),
        Some(_) if held => (true, false),
        Some((true, since)) if since < LAUNCH_GRACE => (true, true),
        Some(_) => (false, false),
    }
}

/// One poll: the mutex, plus the launch grace of [`LAUNCH_GRACE`] for a child we spawned.
/// Returns `(alive, still_in_launch_grace)`.
fn observe() -> (bool, bool) {
    let held = mutex_held();
    let mut launched = LAUNCHED.lock().unwrap_or_else(|p| p.into_inner());
    let state = launched
        .as_mut()
        .map(|l| (matches!(l.child.try_wait(), Ok(None)), l.at.elapsed()));
    let (alive, keep) = verdict(held, state);
    if !keep && launched.is_some() {
        if let Some((running, since)) = state
            && !held
        {
            tracing::warn!(
                "companion: launched {since:?} ago, {} and no mutex; treating it as gone",
                if running { "still running" } else { "exited" }
            );
        }
        *launched = None;
    }
    (alive, keep)
}

const POLL_ALIVE_MAX: Duration = Duration::from_secs(10);
const POLL_IDLE_MAX: Duration = Duration::from_secs(30);

fn next_poll(current: Duration, is_alive: bool, launching: bool, changed: bool) -> Duration {
    if changed || launching {
        return POLL;
    }
    let cap = if is_alive {
        POLL_ALIVE_MAX
    } else {
        POLL_IDLE_MAX
    };
    current.saturating_mul(2).min(cap)
}

/// Open the mutex off the main thread (all Win32 calls here have no thread affinity) and only hop
/// to the main thread when the alive state actually changes. Starts one [`POLL`] after start (not
/// immediately, avoiding reading the mutex 3 ms after launch) and backs off cleanly while steady.
fn watch(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut delay = POLL;
        loop {
            tokio::time::sleep(delay).await;
            let Ok((now_alive, launching, pending_capture)) =
                tauri::async_runtime::spawn_blocking(|| {
                    let (now_alive, launching) = observe();
                    let pending_capture = if now_alive {
                        deliver_pending_capture_hidden()
                    } else {
                        false
                    };
                    (now_alive, launching, pending_capture)
                })
                .await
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
            delay = next_poll(delay, now_alive, launching || pending_capture, changed);
        }
    });
}

/// `companion_login_item_status` (D12): the companion owns the Run key and mirrors the toggle into
/// `<data_dir>\companion.json` (`{ "launch_at_login": bool }`, the file `login_item.rs` reads on macOS).
pub fn login_item_status() -> &'static str {
    #[derive(serde::Deserialize, Default)]
    struct Wish {
        #[serde(default)]
        launch_at_login: bool,
    }
    let wanted = std::fs::read(crate::launch::data_dir().join("companion.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Wish>(&b).ok())
        .unwrap_or_default()
        .launch_at_login;
    if wanted { "enabled" } else { "not_registered" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_alone_decides_without_a_launch() {
        assert_eq!(verdict(true, None), (true, false));
        assert_eq!(verdict(false, None), (false, false));
    }

    #[test]
    fn a_starting_companion_counts_as_alive_inside_the_grace() {
        // The build-B shape: polled 3 ms after the spawn, the mutex is ~0.5 s away.
        assert_eq!(
            verdict(false, Some((true, Duration::from_millis(3)))),
            (true, true)
        );
        assert_eq!(
            verdict(false, Some((true, LAUNCH_GRACE - Duration::from_millis(1)))),
            (true, true)
        );
    }

    #[test]
    fn the_mutex_ends_the_grace_and_an_exit_or_timeout_ends_the_optimism() {
        assert_eq!(
            verdict(true, Some((true, Duration::from_secs(1)))),
            (true, false)
        );
        assert_eq!(
            verdict(false, Some((false, Duration::from_secs(1)))),
            (false, false)
        );
        assert_eq!(verdict(false, Some((true, LAUNCH_GRACE))), (false, false));
    }

    #[test]
    fn terminate_launched_kills_a_starting_child_before_mutex() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn child");
        terminate_launched(&mut child, QUIT_GRACE);
        assert!(
            matches!(child.try_wait(), Ok(Some(_))),
            "starting child should have exited"
        );
    }

    #[test]
    fn write_companion_settings_hidden_preserves_other_keys() {
        let dir = std::env::temp_dir().join(format!("theuth-cap-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            r#"{"railSide":"right","islandHiddenFromCapture":true}"#,
        )
        .unwrap();
        write_companion_settings_hidden_at(&path, false).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["railSide"], "right");
        assert_eq!(v["islandHiddenFromCapture"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
