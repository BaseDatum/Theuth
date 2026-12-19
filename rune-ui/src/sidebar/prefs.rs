//! Device-local UI preference persistence (single JSON file mirroring React's `localStorage`).
//!
//! Persists:
//! - desktop sidebar open/collapsed state (`sidebar_open`)
//! - desktop sidebar width (`sidebar_width`, clamped to `SIDEBAR_WIDTH_MIN..=SIDEBAR_WIDTH_MAX`)
//! - active Space / lens id (`active_lens_id`)
//! - last explicitly chosen project per Space (`last_project_by_lens`)
//! - Active-section linger duration in hours (`linger_hours`, matching `lib/sidebar-linger.ts`)
//!
//! Disabled in headless mode (`rune::is_headless()`) so deterministic `--scene` / `--snap` runs
//! never read or mutate user preferences on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::app::State;
use crate::new_chat::pickers::MAIN_ID;
use crate::sidebar::app_sidebar::{
    SIDEBAR_WIDTH_DEFAULT, SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN,
};
use crate::sidebar::linger::{LINGER_DEFAULT_HOURS, clamp_linger_hours};

const PREFS_FILE: &str = "ui-state.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default = "default_open")]
    pub sidebar_open: bool,
    #[serde(default = "default_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_lens")]
    pub active_lens_id: String,
    #[serde(default)]
    pub last_project_by_lens: BTreeMap<String, Option<String>>,
    #[serde(default = "default_linger_hours")]
    pub linger_hours: f64,
    #[serde(default)]
    pub collapsed_tray_cards: BTreeSet<String>,
}

fn default_open() -> bool {
    true
}

fn default_width() -> f32 {
    SIDEBAR_WIDTH_DEFAULT
}

fn default_lens() -> String {
    MAIN_ID.to_owned()
}

fn default_linger_hours() -> f64 {
    LINGER_DEFAULT_HOURS
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sidebar_open: default_open(),
            sidebar_width: default_width(),
            active_lens_id: default_lens(),
            last_project_by_lens: BTreeMap::new(),
            linger_hours: default_linger_hours(),
            collapsed_tray_cards: BTreeSet::new(),
        }
    }
}

/// Resolve the app's device-local preferences file path without touching `~/.theuth/`.
fn prefs_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(crate::app::APP_ID)
                .join(PREFS_FILE),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("theuth").join(PREFS_FILE));
        }
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("theuth")
                .join(PREFS_FILE),
        )
    }
}

/// Parse and normalize persisted preference JSON bytes.
fn parse_prefs(bytes: &[u8]) -> Option<UiPrefs> {
    let mut prefs = serde_json::from_slice::<UiPrefs>(bytes).ok()?;
    if !prefs.sidebar_width.is_finite() {
        prefs.sidebar_width = SIDEBAR_WIDTH_DEFAULT;
    } else {
        prefs.sidebar_width = prefs
            .sidebar_width
            .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
    }
    if prefs.active_lens_id.trim().is_empty() {
        prefs.active_lens_id = MAIN_ID.to_owned();
    }
    prefs.linger_hours = clamp_linger_hours(prefs.linger_hours);
    Some(prefs)
}

/// Apply normalized `UiPrefs` onto `State`.
fn apply_prefs(s: &mut State, prefs: UiPrefs) {
    s.sidebar.shell.open = prefs.sidebar_open;
    s.sidebar.shell.width = prefs.sidebar_width;
    s.sidebar.shell.set_display_width_immediate(if prefs.sidebar_open {
        prefs.sidebar_width
    } else {
        crate::sidebar::app_sidebar::SIDEBAR_WIDTH_ICON
    });
    s.pickers.active_lens_id = prefs.active_lens_id;
    s.pickers.last_project_by_lens = prefs.last_project_by_lens;
    s.sidebar.store.set_linger_hours(prefs.linger_hours);
    s.status.collapsed_tray_cards = prefs.collapsed_tray_cards;
    crate::sidebar::sync_header_flags(s);
}

/// Load persisted preferences from disk (returns defaults in headless mode or when missing/corrupt).
///
/// Kept for unit tests and synchronous call sites; live startup uses [`hydrate_async`].
pub fn load() -> UiPrefs {
    if rune::is_headless() {
        return UiPrefs::default();
    }
    let Some(path) = prefs_path() else {
        return UiPrefs::default();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return UiPrefs::default();
    };
    parse_prefs(&bytes).unwrap_or_default()
}

/// Apply persisted preferences onto `State` synchronously (no-op in headless mode; kept for tests).
pub fn hydrate_state(s: &mut State) {
    if rune::is_headless() {
        return;
    }
    apply_prefs(s, load());
}

/// Read and apply persisted preferences off the UI thread (called from `App::on_ready`).
///
/// No-op in headless mode so `--scene` / `--snap` runs never touch disk.
pub fn hydrate_async() {
    if rune::is_headless() {
        return;
    }
    let Some(path) = prefs_path() else {
        return;
    };
    crate::bg::read_file_then(path, |s, res, tx| {
        let Ok(bytes) = res else {
            tx.live_only();
            return;
        };
        let Some(prefs) = parse_prefs(&bytes) else {
            tx.live_only();
            return;
        };
        apply_prefs(s, prefs);
        if !s.sidebar.store.sessions.is_empty() {
            crate::sidebar::store::rebuild_rows(s);
            let now = crate::composer_meta::money::now_ms();
            if let Some(delay) = crate::sidebar::store::next_wake_ms(s, now) {
                tx.wake_after_key(
                    crate::bg::wake_keys::SIDEBAR_LINGER,
                    std::time::Duration::from_millis(delay),
                );
            } else {
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LINGER);
            }
        }
        tx.instant();
    });
}

/// Snapshot the persisted fields from `State` and atomically write them to disk off the UI thread
/// (no-op in headless mode).
pub fn save_state(s: &State) {
    if rune::is_headless() {
        return;
    }
    let Some(path) = prefs_path() else {
        return;
    };
    let prefs = UiPrefs {
        sidebar_open: s.sidebar.shell.open,
        sidebar_width: s
            .sidebar
            .shell
            .width
            .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX),
        active_lens_id: if s.pickers.active_lens_id.trim().is_empty() {
            MAIN_ID.to_owned()
        } else {
            s.pickers.active_lens_id.clone()
        },
        last_project_by_lens: s.pickers.last_project_by_lens.clone(),
        linger_hours: s.sidebar.store.linger_hours(),
        collapsed_tray_cards: s.status.collapsed_tray_cards.clone(),
    };
    let Ok(json) = serde_json::to_vec_pretty(&prefs) else {
        return;
    };
    crate::bg::write_file_atomic(path, json);
}
