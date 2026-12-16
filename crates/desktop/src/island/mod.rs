//! The meetings island across window systems (58 §6.2): one Tauri command set —
//! `island_show/hide/place/resign_key`, `set_hidden_from_capture`, `island_capabilities` — with a
//! backend per OS. macOS is the as-built `NSPanel` module, moved verbatim; Windows and Linux share
//! the generic commands here and differ only in [`backend::init`] / [`backend::show`]. Where an OS
//! cannot do a thing the command is a no-op `Ok` and [`island_capabilities`] says so, so the UI can
//! be honest (58 §3.3) instead of the frontend guessing from `Container`.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as backend;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as backend;

/// What this OS's island can do; the webview reads it once.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Capabilities {
    /// `set_hidden_from_capture` really excludes both windows from screen shares.
    pub hide_from_share: bool,
    /// The island stays above every other window.
    pub always_on_top: bool,
    /// A click on the island never takes focus from the meeting app.
    pub non_activating: bool,
    /// Default placement: `"notch"` (macOS), `"top-centre"` of the chosen monitor's work area
    /// (Windows), or `"user"` (Linux: the dragged position is all we remember).
    pub placement: &'static str,
}

/// 58 §6.2, one row per window system.
#[tauri::command]
pub fn island_capabilities() -> Capabilities {
    #[cfg(target_os = "macos")]
    return Capabilities {
        hide_from_share: true,
        always_on_top: true,
        non_activating: true,
        placement: "notch",
    };
    #[cfg(target_os = "windows")]
    return Capabilities {
        hide_from_share: true,
        always_on_top: true,
        non_activating: true,
        placement: "top-centre",
    };
    #[cfg(target_os = "linux")]
    return Capabilities {
        hide_from_share: false,
        always_on_top: true,
        non_activating: false,
        placement: "user",
    };
}

#[cfg(not(target_os = "macos"))]
pub use generic::*;

/// Windows and Linux: Tauri's cross-platform window API for size, visibility and monitors; the
/// backend adds the window-system hooks. Sizes mirror `macos.rs` (03 §2).
#[cfg(not(target_os = "macos"))]
mod generic {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{LazyLock, Mutex};

    use anyhow::Context;
    use tauri::{
        AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Monitor, PhysicalPosition,
        WebviewWindow,
    };

    use super::backend;

    /// Mirror of `Theuth.Companion.Core.CaptureAffinityGate`: on Windows, never call
    /// `SetWindowDisplayAffinity` (`set_content_protected`) on a hidden, never-shown window,
    /// because DWM composes its never-painted redirection surface as a white unclickable ghost.
    /// Already-shown windows switch immediately; not-yet-shown windows pick up `wanted` on first show.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct WindowAffinity {
        applied: bool,
        wanted: bool,
        ever_shown: bool,
    }

    impl WindowAffinity {
        fn request(&mut self, hidden: bool, shown: bool) -> bool {
            self.wanted = hidden;
            if shown {
                self.ever_shown = true;
            }
            if self.applied == hidden {
                return false;
            }
            if !self.ever_shown {
                return false;
            }
            if !hidden && !shown {
                return false;
            }
            self.applied = hidden;
            true
        }

        fn shown(&mut self, wanted: bool) -> Option<bool> {
            self.wanted = wanted;
            self.ever_shown = true;
            if self.applied == wanted {
                return None;
            }
            self.applied = wanted;
            Some(wanted)
        }
    }

    static DESIRED_HIDDEN: AtomicBool = AtomicBool::new(true);
    static WINDOW_AFFINITY: LazyLock<Mutex<HashMap<String, WindowAffinity>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub(super) const LABEL: &str = "island";
    const WIDTH: f64 = 440.0;
    const MIN_WIDTH: f64 = 300.0;
    const MAX_WIDTH: f64 = 1200.0;
    const MIN_HEIGHT: f64 = 44.0;
    const MAX_HEIGHT: f64 = 800.0;
    /// Topology key → name of the monitor the default placement chose (the one under the cursor at
    /// first show), beside the window-state plugin's file in `app_config_dir`.
    const MONITORS_FILE: &str = "island-monitors.json";

    /// Window-system hooks on the island window, then hidden from capture where the OS can
    /// (`set_content_protected` is `WDA_EXCLUDEFROMCAPTURE` on Windows; Linux has nothing). Runs in
    /// `setup`, on the main thread.
    pub fn init(app: &AppHandle) -> anyhow::Result<()> {
        let win = app.get_webview_window(LABEL).context("window `island`")?;
        backend::init(&win)?;
        if super::island_capabilities().hide_from_share {
            set_hidden(app, true)?;
        }
        if std::env::var_os("THEUTH_ISLAND_PROBE").is_some() {
            probe(app);
        }
        Ok(())
    }

    /// `THEUTH_ISLAND_PROBE=1`: no meeting recorder exists off macOS yet, so nothing would ever show
    /// the island; this places and shows the empty strip at startup and logs what the OS gave us,
    /// so a tester can see topmost / no taskbar entry / no focus steal / black in a screenshot.
    fn probe(app: &AppHandle) {
        let caps = super::island_capabilities();
        tracing::info!(?caps, "island probe");
        match app.available_monitors() {
            Ok(ms) => {
                for m in &ms {
                    let wa = m.work_area();
                    tracing::info!(name = ?m.name(), position = ?m.position(), size = ?m.size(),
                        work_area = ?(wa.position, wa.size), scale = m.scale_factor(), "island probe: monitor");
                }
            }
            Err(e) => tracing::warn!(error = %e, "island probe: available_monitors"),
        }
        tracing::info!(cursor = ?app.cursor_position(), "island probe");
        match island_place_sync(app, HashMap::new()) {
            Ok((x, y, key)) => tracing::info!(x, y, key, "island probe: placed"),
            Err(e) => tracing::warn!(error = %e, "island probe: island_place"),
        }
        if let Err(e) = island_show(app.clone(), WIDTH, MIN_HEIGHT) {
            tracing::warn!(error = %e, "island probe: island_show");
        }
        if let Ok(win) = island(app) {
            tracing::info!(state = %backend::describe(&win), outer = ?win.outer_position(), "island probe: shown");
        }
    }

    /// Both windows `set_content_protected(hidden)`; a no-op where the OS cannot (Linux). Every
    /// webview hears `capture-hidden` so the island's eye and the Meetings tab agree. On Windows,
    /// also notifies the companion so all companion surfaces follow the same setting.
    #[tauri::command]
    pub fn set_hidden_from_capture(app: AppHandle, hidden: bool) -> Result<(), String> {
        if super::island_capabilities().hide_from_share {
            set_hidden(&app, hidden).map_err(|e| format!("{e:#}"))?;
            #[cfg(target_os = "windows")]
            crate::companion::notify_capture_hidden(hidden);
        }
        app.emit("capture-hidden", hidden)
            .map_err(|e| e.to_string())
    }

    /// Size to `width × height` logical px (clamped) with the top-left fixed, then show without
    /// taking focus (the backend's).
    #[tauri::command]
    pub fn island_show(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
        let win = island(&app)?;
        let top_left = win.outer_position().map_err(|e| e.to_string())?;
        let size = LogicalSize::new(
            width.clamp(MIN_WIDTH, MAX_WIDTH),
            height.clamp(MIN_HEIGHT, MAX_HEIGHT),
        );
        win.set_size(size).map_err(|e| e.to_string())?;
        win.set_position(top_left).map_err(|e| e.to_string())?;
        backend::show(&win).map_err(|e| format!("{e:#}"))?;
        on_window_shown(&win);
        Ok(())
    }

    /// No key window to resign: on Windows the island never activates (`WS_EX_NOACTIVATE`); on Linux
    /// the window manager owns focus.
    #[tauri::command]
    pub fn island_resign_key(_app: AppHandle) -> Result<(), String> {
        Ok(())
    }

    /// Plain hide (`ShowWindow(SW_HIDE)` / `gtk_widget_hide`). WebView2 and WebKitGTK keep a hidden
    /// webview's scripts and sockets running, so the macOS alpha-0 trick is not needed.
    #[tauri::command]
    pub fn island_hide(app: AppHandle) -> Result<(), String> {
        island(&app)?.hide().map_err(|e| e.to_string())
    }

    /// Place the island for the current monitor topology and answer `(x, y, key)` in logical,
    /// top-left coordinates. `positions[key]` (the webview's per-topology memory of a drag) wins;
    /// else top-centre of the work area of the remembered monitor for this topology, else of the
    /// monitor under the cursor (remembered from then on), else the primary.
    #[tauri::command]
    pub async fn island_place(
        app: AppHandle,
        positions: HashMap<String, (f64, f64)>,
    ) -> Result<(f64, f64, String), String> {
        tauri::async_runtime::spawn_blocking(move || island_place_sync(&app, positions))
            .await
            .map_err(|e| e.to_string())?
    }

    fn island_place_sync(
        app: &AppHandle,
        positions: HashMap<String, (f64, f64)>,
    ) -> Result<(f64, f64, String), String> {
        let monitors = app.available_monitors().map_err(|e| e.to_string())?;
        let mut key: Vec<String> = monitors.iter().map(monitor_key).collect();
        key.sort();
        let key = key.join(";");
        let win = island(app)?;
        let (x, y) = match positions.get(&key) {
            Some(&p) => {
                win.set_position(LogicalPosition::new(p.0, p.1))
                    .map_err(|e| e.to_string())?;
                p
            }
            None => {
                let mut remembered = load_monitors(app);
                let monitor = remembered
                    .get(&key)
                    .and_then(|name| monitors.iter().find(|m| m.name() == Some(name)))
                    .cloned()
                    .or_else(|| monitor_under_cursor(app))
                    .or_else(|| app.primary_monitor().ok().flatten())
                    .or_else(|| monitors.first().cloned())
                    .ok_or("no monitors")?;
                if let Some(name) = monitor.name() {
                    if remembered.insert(key.clone(), name.clone()) != Some(name.clone()) {
                        save_monitors(app, &remembered);
                    }
                }
                let scale = monitor.scale_factor();
                let wa = monitor.work_area();
                // ponytail: one scale for the whole monitor; mixed-DPI drags across monitors save the
                // position in the island's own scale, which is what the webview reads back anyway.
                let px = wa.position.x as f64 + (wa.size.width as f64 - WIDTH * scale) / 2.0;
                let py = wa.position.y;
                win.set_position(PhysicalPosition::new(px.round() as i32, py))
                    .map_err(|e| e.to_string())?;
                (px / scale, f64::from(py) / scale)
            }
        };
        Ok((x, y, key))
    }

    pub(super) fn island(app: &AppHandle) -> Result<WebviewWindow, String> {
        app.get_webview_window(LABEL)
            .ok_or_else(|| "window `island`".into())
    }

    /// Apply any pending capture affinity right after a window becomes visible (ghost-safe).
    pub fn on_window_shown(win: &WebviewWindow) {
        if !super::island_capabilities().hide_from_share {
            return;
        }
        if !win.is_visible().unwrap_or(false) {
            return;
        }
        let wanted = DESIRED_HIDDEN.load(SeqCst);
        let apply = {
            let mut map = WINDOW_AFFINITY.lock().unwrap_or_else(|p| p.into_inner());
            map.entry(win.label().to_owned()).or_default().shown(wanted)
        };
        if let Some(hidden) = apply
            && let Err(e) = win.set_content_protected(hidden)
        {
            tracing::warn!(error = %e, label = win.label(), hidden, "set_content_protected on show");
        }
    }

    /// Forget per-window capture-affinity tracking when a popout window is destroyed.
    pub fn on_window_destroyed(label: &str) {
        WINDOW_AFFINITY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(label);
    }

    /// Every window, respecting [`WindowAffinity`] so never-shown hidden windows defer until first
    /// show (no Windows DWM white ghost).
    fn set_hidden(app: &AppHandle, hidden: bool) -> anyhow::Result<()> {
        DESIRED_HIDDEN.store(hidden, SeqCst);
        for (label, win) in app.webview_windows() {
            let visible = win.is_visible().unwrap_or(false);
            let apply = {
                let mut map = WINDOW_AFFINITY.lock().unwrap_or_else(|p| p.into_inner());
                map.entry(label.clone())
                    .or_default()
                    .request(hidden, visible)
            };
            if apply {
                win.set_content_protected(hidden)
                    .with_context(|| format!("set_content_protected on `{label}`"))?;
            }
        }
        Ok(())
    }

    fn monitor_key(m: &Monitor) -> String {
        let p = m.position();
        let s = m.size();
        format!(
            "{}:{},{},{},{}",
            m.name().map_or("", String::as_str),
            p.x,
            p.y,
            s.width,
            s.height
        )
    }

    /// The monitor under the cursor; `None` where the cursor cannot be read (Wayland).
    fn monitor_under_cursor(app: &AppHandle) -> Option<Monitor> {
        let c = app.cursor_position().ok()?;
        app.monitor_from_point(c.x, c.y).ok().flatten()
    }

    fn monitors_file(app: &AppHandle) -> Option<std::path::PathBuf> {
        app.path()
            .app_config_dir()
            .ok()
            .map(|d| d.join(MONITORS_FILE))
    }

    fn load_monitors(app: &AppHandle) -> HashMap<String, String> {
        monitors_file(app)
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_monitors(app: &AppHandle, m: &HashMap<String, String>) {
        let Some(path) = monitors_file(app) else {
            return;
        };
        let write = || -> anyhow::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, serde_json::to_vec(m)?)?;
            Ok(())
        };
        if let Err(e) = write() {
            tracing::warn!(error = %e, path = %path.display(), "save island monitors");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::WindowAffinity;

        #[test]
        fn never_shown_window_defers_affinity_until_first_show() {
            let mut g = WindowAffinity::default();
            // Startup requests hidden=true while window is still hidden: no SetWindowDisplayAffinity call.
            assert!(!g.request(true, false));
            // Turning hidden=false before first show also makes no call and leaves nothing pending on show.
            assert!(!g.request(false, false));
            assert_eq!(g.shown(false), None);
        }

        #[test]
        fn never_shown_window_picks_up_hidden_true_on_first_show_then_toggles_live() {
            let mut g = WindowAffinity::default();
            assert!(!g.request(true, false));
            assert_eq!(g.shown(true), Some(true));
            assert_eq!(g.shown(true), None);
            // Already shown: live toggle off and on applies immediately.
            assert!(g.request(false, true));
            assert!(!g.request(false, true));
            assert!(g.request(true, true));
            // Hidden after ever_shown: un-exclude defers until next show, re-exclude applies immediately.
            assert!(!g.request(false, false));
            assert_eq!(g.shown(false), Some(false));
            assert!(g.request(true, false));
            assert_eq!(g.shown(true), None);
        }
    }
}
