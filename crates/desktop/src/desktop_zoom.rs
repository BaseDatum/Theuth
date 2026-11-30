//! Whole-app desktop zoom (`⌘=` / `⌘-` / `⌘0` on macOS, `Ctrl+=` / `Ctrl+-` / `Ctrl+0` on
//! Windows/Linux) via `Webview::set_zoom`.
//!
//! Steps follow standard browser zoom stops (`0.5`–`3.0`), persisted per device in
//! `<app_config_dir>/zoom.json` and restored on launch for `main` and every `popout-*` window
//! (auxiliary surfaces like `island`, `overlay-*`, and `web-*` child webviews are excluded).
//!
//! We use explicit View menu items + a capture-phase keydown fallback instead of Tauri's
//! `zoomHotkeysEnabled` because Tauri's built-in script intercepts `ctrl+wheel` (macOS trackpad
//! pinch) globally, which would break custom-zoom views (Whiteboards, Diagrams, Code Map), and
//! does not persist or restore zoom across launches/pop-outs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Webview, WebviewWindow};

pub const DEFAULT: f64 = 1.0;
pub const MIN: f64 = 0.5;
pub const MAX: f64 = 3.0;
pub const STEPS: &[f64] = &[
    0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0,
];

const FILENAME: &str = "zoom.json";
const EPS: f64 = 1e-4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    In,
    Out,
    Reset,
}

#[derive(Debug, Serialize, Deserialize)]
struct Persisted {
    zoom: f64,
}

#[derive(Debug)]
struct ZoomState {
    level: f64,
    windows: HashMap<String, f64>,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self {
            level: DEFAULT,
            windows: HashMap::new(),
        }
    }
}

/// Managed desktop zoom state: persisted device default + per-window live zoom levels.
#[derive(Default)]
pub struct DesktopZoom(Mutex<ZoomState>);

/// Clamp a zoom factor to `[MIN, MAX]`, falling back to `1.0` for non-finite inputs.
pub fn clamp(level: f64) -> f64 {
    if !level.is_finite() {
        return DEFAULT;
    }
    level.clamp(MIN, MAX)
}

/// Next zoom factor on [`STEPS`] for `action`, clamped to `[MIN, MAX]`.
pub fn step(current: f64, action: Action) -> f64 {
    match action {
        Action::Reset => DEFAULT,
        Action::In => {
            let cur = clamp(current);
            STEPS
                .iter()
                .copied()
                .find(|&s| s > cur + EPS)
                .unwrap_or(MAX)
        }
        Action::Out => {
            let cur = clamp(current);
            STEPS
                .iter()
                .copied()
                .rev()
                .find(|&s| s < cur - EPS)
                .unwrap_or(MIN)
        }
    }
}

/// True for top-level app windows that should participate in whole-app zoom (`main` and `popout-*`).
/// Excludes `island`, `overlay-*`, and embedded `web-*` child webviews.
pub fn is_zoomable_window(label: &str) -> bool {
    label == "main" || label.starts_with(crate::commands::POPOUT_PREFIX)
}

fn config_path(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|dir| dir.join(FILENAME))
}

pub(crate) fn load_from(path: &Path) -> f64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Persisted>(&raw).ok())
        .map(|p| clamp(p.zoom))
        .unwrap_or(DEFAULT)
}

pub(crate) fn save_to(path: &Path, level: f64) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_string(&Persisted { zoom: clamp(level) })
        .map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(path, body)
}

fn current_level(app: &AppHandle, label: &str) -> f64 {
    let state = app.state::<DesktopZoom>();
    let guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
    guard.windows.get(label).copied().unwrap_or(guard.level)
}

/// Load persisted device zoom on launch and apply it to any already-created zoomable windows.
pub fn init(app: &AppHandle) {
    let level = config_path(app).map(|p| load_from(&p)).unwrap_or(DEFAULT);
    {
        let state = app.state::<DesktopZoom>();
        let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.level = level;
    }
    for (label, win) in app.webview_windows() {
        if is_zoomable_window(&label) {
            apply(app, &win);
        }
    }
}

/// Restore the persisted (or tracked) zoom level on a newly created or existing zoomable window.
pub fn apply(app: &AppHandle, win: &WebviewWindow) {
    let label = win.label();
    if !is_zoomable_window(label) {
        return;
    }
    let level = {
        let state = app.state::<DesktopZoom>();
        let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
        let level = guard.windows.get(label).copied().unwrap_or(guard.level);
        guard.windows.insert(label.to_owned(), level);
        level
    };
    if (level - DEFAULT).abs() > EPS {
        if let Err(e) = win.set_zoom(level) {
            tracing::warn!(window = %label, zoom = level, error = %e, "restore window zoom");
        }
    }
}

/// Re-apply the tracked/persisted zoom level when a zoomable webview finishes loading a page
/// (guards against platforms such as WebView2 resetting zoom on initial navigation).
pub fn apply_webview(app: &AppHandle, webview: &Webview) {
    let label = webview.label();
    if !is_zoomable_window(label) {
        return;
    }
    let level = current_level(app, label);
    if (level - DEFAULT).abs() > EPS {
        if let Err(e) = webview.set_zoom(level) {
            tracing::warn!(window = %label, zoom = level, error = %e, "reapply webview zoom on page load");
        }
    }
}

/// Drop per-window tracking when a window is destroyed.
pub fn forget(app: &AppHandle, label: &str) {
    let state = app.state::<DesktopZoom>();
    let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
    guard.windows.remove(label);
}

/// Apply `action` to `win`, updating per-window tracking and persisting the new device default.
pub fn apply_action(app: &AppHandle, win: &WebviewWindow, action: Action) -> Result<f64, String> {
    let label = win.label();
    if !is_zoomable_window(label) {
        return Ok(DEFAULT);
    }
    let next = step(current_level(app, label), action);
    win.set_zoom(next).map_err(|e| e.to_string())?;
    {
        let state = app.state::<DesktopZoom>();
        let mut guard = state.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.level = next;
        guard.windows.insert(label.to_owned(), next);
    }
    if let Some(path) = config_path(app) {
        if let Err(e) = save_to(&path, next) {
            tracing::warn!(path = %path.display(), zoom = next, error = %e, "persist desktop zoom");
        }
    }
    Ok(next)
}

/// Apply `action` to whichever zoomable window currently has focus (used by the macOS View menu).
pub fn apply_action_on_focused(app: &AppHandle, action: Action) {
    let target = app
        .webview_windows()
        .into_values()
        .find(|w| is_zoomable_window(w.label()) && w.is_focused().unwrap_or(false))
        .or_else(|| {
            app.get_webview_window("main")
                .filter(|w| w.is_visible().unwrap_or(false))
        });
    let Some(win) = target else {
        return;
    };
    if let Err(e) = apply_action(app, &win, action) {
        tracing::warn!(window = %win.label(), ?action, error = %e, "apply menu zoom");
    }
}

#[tauri::command]
pub fn desktop_zoom(
    app: AppHandle,
    window: WebviewWindow,
    action: Action,
) -> Result<f64, String> {
    apply_action(&app, &window, action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_bounds_and_non_finite() {
        assert_eq!(clamp(1.0), 1.0);
        assert_eq!(clamp(0.1), MIN);
        assert_eq!(clamp(9.0), MAX);
        assert_eq!(clamp(f64::NAN), DEFAULT);
        assert_eq!(clamp(f64::INFINITY), DEFAULT);
        assert_eq!(clamp(f64::NEG_INFINITY), DEFAULT);
    }

    #[test]
    fn step_walks_full_ladder_and_clamps() {
        let mut z = MIN;
        for &expected in &STEPS[1..] {
            z = step(z, Action::In);
            assert_eq!(z, expected);
        }
        assert_eq!(step(MAX, Action::In), MAX);

        let mut z = MAX;
        for &expected in STEPS[..STEPS.len() - 1].iter().rev() {
            z = step(z, Action::Out);
            assert_eq!(z, expected);
        }
        assert_eq!(step(MIN, Action::Out), MIN);
    }

    #[test]
    fn step_handles_intermediate_and_reset() {
        assert_eq!(step(1.05, Action::In), 1.1);
        assert_eq!(step(1.05, Action::Out), 1.0);
        assert_eq!(step(1.6, Action::In), 1.75);
        assert_eq!(step(1.6, Action::Out), 1.5);
        assert_eq!(step(2.5, Action::Reset), 1.0);
        assert_eq!(step(0.5, Action::Reset), 1.0);
        assert_eq!(step(f64::NAN, Action::In), 1.1);
        assert_eq!(step(f64::NAN, Action::Out), 0.9);
    }

    #[test]
    fn zoomable_windows_match_main_and_popouts_only() {
        assert!(is_zoomable_window("main"));
        assert!(is_zoomable_window("popout-note-123"));
        assert!(is_zoomable_window("popout-artifact-abc"));
        assert!(!is_zoomable_window("island"));
        assert!(!is_zoomable_window("overlay-0"));
        assert!(!is_zoomable_window("web-abc"));
    }

    #[test]
    fn persistence_round_trips_and_clamps() {
        let dir = std::env::temp_dir().join(format!(
            "theuth-desktop-zoom-test-{}",
            std::process::id()
        ));
        let path = dir.join("zoom.json");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(load_from(&path), DEFAULT);

        save_to(&path, 1.5).unwrap();
        assert_eq!(load_from(&path), 1.5);

        save_to(&path, 99.0).unwrap();
        assert_eq!(load_from(&path), MAX);

        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load_from(&path), DEFAULT);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
