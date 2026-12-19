//! Shared off-thread I/O, background compute, non-blocking timezone cache, and global `WakeKey`
//! registry for the performance pass (`CONTRACT.md § Performance pass`).
//!
//! All blocking filesystem, subprocess, image-decode, and heavy JSON/index work MUST run off the
//! Rune UI thread through this module (or through `rune::Latest` / `crate::rpc::Rpc`'s worker
//! thread). Results land back on the UI thread via `AppHandle::update` / `AppHandle::update_if`
//! or `Waker::wake` + `poll`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::{AppHandle, LocalTime, Tx, Waker};

use crate::app::State;

static APP_HANDLE: Mutex<Option<AppHandle<State>>> = Mutex::new(None);
static APP_WAKER: Mutex<Option<Waker>> = Mutex::new(None);
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static LOCAL_TZ_ABBR: OnceLock<String> = OnceLock::new();

/// Collision-free `WakeKey` tokens shared across all lanes.
///
/// Every lane that arms a debounced, countdown, or finite-animation timer MUST use its reserved
/// `WakeKey` with `Tx::wake_after_key` / `Tx::wake_at_key` / `Tx::cancel_wake` so repeated
/// schedules coalesce in place instead of piling up redundant wakes.
#[allow(dead_code)]
pub mod wake_keys {
    use rune::WakeKey;

    pub const RPC_EVENT_BATCH: WakeKey = WakeKey::new(1);
    pub const SIDEBAR_LINGER: WakeKey = WakeKey::new(2);
    pub const SIDEBAR_AGENT_AGO: WakeKey = WakeKey::new(3);
    pub const SIDEBAR_THETA: WakeKey = WakeKey::new(4);
    pub const SIDEBAR_WIDTH: WakeKey = WakeKey::new(5);
    pub const SIDEBAR_RAIL_HOVER: WakeKey = WakeKey::new(6);
    pub const SIDEBAR_RAIL_TIP: WakeKey = WakeKey::new(7);
    pub const SIDEBAR_LIBRARY_HOVER: WakeKey = WakeKey::new(8);
    pub const SIDEBAR_SPACES_HOVER: WakeKey = WakeKey::new(9);
    pub const COMPOSER_STOP_HOLD: WakeKey = WakeKey::new(10);
    pub const COMPOSER_SEND_ANIM: WakeKey = WakeKey::new(11);
    pub const COMPOSER_VOICE_HOLD: WakeKey = WakeKey::new(12);
    pub const COMPOSER_META_CLEAR: WakeKey = WakeKey::new(13);
    pub const PANES_PERSIST: WakeKey = WakeKey::new(14);
    pub const PANES_ARRIVAL: WakeKey = WakeKey::new(15);
    pub const PANES_SPRING: WakeKey = WakeKey::new(16);
    pub const STATUS_NOTICE: WakeKey = WakeKey::new(17);
    pub const STATUS_SPARK: WakeKey = WakeKey::new(18);
    pub const STATUS_RATE_ROLL: WakeKey = WakeKey::new(19);
    pub const STATUS_RECONNECT: WakeKey = WakeKey::new(20);
    pub const STATUS_HORIZON: WakeKey = WakeKey::new(21);
    pub const STATUS_HELD_DEADLINE: WakeKey = WakeKey::new(22);
    pub const SESSION_SCROLL_SETTLE: WakeKey = WakeKey::new(23);
    pub const SESSION_APPROVALS: WakeKey = WakeKey::new(24);
    pub const SESSION_JOB_TAIL: WakeKey = WakeKey::new(25);
    pub const SESSION_MEDIA_PLAYER: WakeKey = WakeKey::new(26);
    // Surface 4 — Library, Viewers, Whiteboard, Deck
    pub const LIBRARY_AGO: WakeKey = WakeKey::new(27);
    pub const DOC_SYNC_RETRY: WakeKey = WakeKey::new(28);
    pub const DOC_SYNC_FLUSH: WakeKey = WakeKey::new(29);
    pub const SECRETS_REVEAL: WakeKey = WakeKey::new(30);
    pub const VAULT_UNSEAL_POLL: WakeKey = WakeKey::new(31);
    pub const KNOWLEDGE_SEARCH: WakeKey = WakeKey::new(32);
    pub const TERMINAL_POLL: WakeKey = WakeKey::new(33);
    pub const MEETING_TICK: WakeKey = WakeKey::new(34);
    pub const WHITEBOARD_SHIMMER: WakeKey = WakeKey::new(35);
    pub const WHITEBOARD_INK_IDLE: WakeKey = WakeKey::new(36);
    pub const WHITEBOARD_AUTOSAVE: WakeKey = WakeKey::new(37);
    pub const DECK_REFRESH: WakeKey = WakeKey::new(38);
    pub const DECK_SNAP_TIMEOUT: WakeKey = WakeKey::new(39);
    pub const EDITOR_FIND_DEBOUNCE: WakeKey = WakeKey::new(40);
}

/// Register the application's [`AppHandle<State>`] once during `app::build_app`.
pub fn set_handle(handle: AppHandle<State>) {
    let mut guard = match APP_HANDLE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *guard = Some(handle);
}

/// Register the event-loop [`Waker`] once during `AppSpec::setup`.
pub fn set_waker(waker: Waker) {
    let mut guard = match APP_WAKER.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *guard = Some(waker);
}

/// Clone the registered [`AppHandle<State>`], if initialized.
pub fn handle() -> Option<AppHandle<State>> {
    let guard = match APP_HANDLE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.clone()
}

/// Clone the registered [`Waker`], if initialized (for wiring `rune::Latest<T>`).
#[allow(dead_code)]
pub fn waker() -> Option<Waker> {
    let guard = match APP_WAKER.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard.clone()
}

/// Run `work` off the UI thread on Rune's shared background task pool.
pub fn spawn(name: &'static str, work: impl FnOnce() + Send + 'static) {
    if rune::task::spawn_background(name, work).is_err() {
        // Pool exhausted or unavailable — never panic on background fire-and-forget.
    }
}

/// Run `work` off the UI thread, then deliver its result to the UI thread via `AppHandle::update`.
pub fn spawn_then<T, W, A>(name: &'static str, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    A: FnOnce(&mut State, T, &mut Tx) + Send + 'static,
{
    let Some(h) = handle() else {
        return;
    };
    spawn(name, move || {
        let value = work();
        h.update(move |s, tx| apply(s, value, tx));
    });
}

/// Run `work` off the UI thread, then deliver its result via `AppHandle::update_if`.
/// Return `false` from `apply` when no visible state changed to avoid an unnecessary view commit.
#[allow(dead_code)]
pub fn spawn_then_if<T, W, A>(name: &'static str, work: W, apply: A)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    A: FnOnce(&mut State, T, &mut Tx) -> bool + Send + 'static,
{
    let Some(h) = handle() else {
        return;
    };
    spawn(name, move || {
        let value = work();
        h.update_if(move |s, tx| apply(s, value, tx));
    });
}

/// Fire-and-forget off-thread file write (creates parent directories if missing).
#[allow(dead_code)]
pub fn write_file(path: PathBuf, bytes: Vec<u8>) {
    if rune::is_headless() {
        return;
    }
    spawn("theuth-write-file", move || {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, &bytes);
    });
}

/// Fire-and-forget atomic off-thread write (temp sibling + rename, cleaning up temp on error).
#[allow(dead_code)]
pub fn write_file_atomic(path: PathBuf, bytes: Vec<u8>) {
    if rune::is_headless() {
        return;
    }
    spawn("theuth-write-atomic", move || {
        if let Some(parent) = path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let pid = std::process::id();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let tmp = path.with_file_name(format!(".{stem}.{pid}.{seq}.tmp"));
        if std::fs::write(&tmp, &bytes).is_ok() {
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    });
}

/// Fire-and-forget off-thread file removal.
#[allow(dead_code)]
pub fn remove_file(path: PathBuf) {
    if rune::is_headless() {
        return;
    }
    spawn("theuth-remove-file", move || {
        let _ = std::fs::remove_file(&path);
    });
}

/// Write `bytes` to `path` off the UI thread, then invoke `done` on the UI thread with the result.
#[allow(dead_code)]
pub fn write_file_then(
    path: PathBuf,
    bytes: Vec<u8>,
    done: impl FnOnce(&mut State, std::io::Result<()>, &mut Tx) + Send + 'static,
) {
    spawn_then(
        "theuth-write-file",
        move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &bytes)
        },
        done,
    );
}

/// Read `path` off the UI thread, then invoke `done` on the UI thread with the bytes or I/O error.
#[allow(dead_code)]
pub fn read_file_then(
    path: PathBuf,
    done: impl FnOnce(&mut State, std::io::Result<Vec<u8>>, &mut Tx) + Send + 'static,
) {
    spawn_then("theuth-read-file", move || std::fs::read(&path), done);
}

/// Local UTC offset in milliseconds at `epoch_ms` using Rune's OS `localtime_r` binding
/// (`0` in headless mode so snapshot dates are deterministic across machines).
///
/// Zero subprocesses, zero main-thread I/O, and DST-accurate for every timestamp.
#[allow(dead_code)]
pub fn local_utc_offset_ms(epoch_ms: i64) -> i64 {
    if rune::is_headless() {
        return 0;
    }
    i64::from(LocalTime::at(epoch_ms).offset) * 1_000
}

/// Non-blocking local timezone abbreviation (e.g. `"PDT"`, `"EST"`, `"UTC"`).
///
/// Always `"UTC"` in headless mode or before [`warm_local_tz`] completes; never forks on the UI
/// thread.
#[allow(dead_code)]
pub fn local_tz_abbr() -> &'static str {
    if rune::is_headless() {
        return "UTC";
    }
    LOCAL_TZ_ABBR.get().map(String::as_str).unwrap_or("UTC")
}

/// Probe the OS timezone abbreviation once on a background thread during `App::on_ready`.
/// No-op in headless mode or if already probed.
#[allow(dead_code)]
pub fn warm_local_tz() {
    if rune::is_headless() || LOCAL_TZ_ABBR.get().is_some() {
        return;
    }
    spawn("theuth-tz-probe", || {
        let abbr = std::process::Command::new("date")
            .arg("+%Z")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "UTC".to_owned());
        let _ = LOCAL_TZ_ABBR.set(abbr);
    });
}
