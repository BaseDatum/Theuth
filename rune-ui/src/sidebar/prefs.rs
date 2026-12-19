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

/// Load persisted preferences from disk (returns defaults in headless mode or when missing/corrupt).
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
    let Ok(mut prefs) = serde_json::from_slice::<UiPrefs>(&bytes) else {
        return UiPrefs::default();
    };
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
    prefs
}

/// Apply persisted preferences onto `State` (no-op in headless mode).
pub fn hydrate_state(s: &mut State) {
    if rune::is_headless() {
        return;
    }
    let prefs = load();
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

/// Snapshot the persisted fields from `State` and atomically write them to disk (no-op in headless mode).
pub fn save_state(s: &State) {
    if rune::is_headless() {
        return;
    }
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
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
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}
