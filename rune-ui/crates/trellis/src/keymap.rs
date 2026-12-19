//! Keyboard command bindings (`Command`, `Keymap`, `DEFAULT_KEYMAP`, `parse_combo`,
//! `matches_key`, `format_combo`) mirroring `src/runtime/keymap.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::BTreeMap;

use rune::KeyEvent;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Command {
    FrameToggle,
    NavigationBack,
    NavigationForward,
    NavigationOverview,
    NavigationStepOut,
    PanelNext,
    PanelPrevious,
    TabNext,
    TabPrevious,
    ViewClose,
    PanelFloat,
    PanelHide,
}

impl Command {
    pub const ALL: [Self; 12] = [
        Self::FrameToggle,
        Self::NavigationBack,
        Self::NavigationForward,
        Self::NavigationOverview,
        Self::NavigationStepOut,
        Self::PanelNext,
        Self::PanelPrevious,
        Self::TabNext,
        Self::TabPrevious,
        Self::ViewClose,
        Self::PanelFloat,
        Self::PanelHide,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FrameToggle => "frame.toggle",
            Self::NavigationBack => "navigation.back",
            Self::NavigationForward => "navigation.forward",
            Self::NavigationOverview => "navigation.overview",
            Self::NavigationStepOut => "navigation.stepOut",
            Self::PanelNext => "panel.next",
            Self::PanelPrevious => "panel.previous",
            Self::TabNext => "tab.next",
            Self::TabPrevious => "tab.previous",
            Self::ViewClose => "view.close",
            Self::PanelFloat => "panel.float",
            Self::PanelHide => "panel.hide",
        }
    }
}

/// Partial override map; `Some(None)` explicitly unbinds a command, `Some(Some(combo))` binds it.
pub type Keymap = BTreeMap<Command, Option<String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCombo {
    pub key: String,
    pub code: Option<String>,
    pub mod_key: bool,
    pub ctrl: bool,
    pub meta: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Exact `DEFAULT_KEYMAP` from `@danfessler/trellis`:
/// - `frame.toggle`: `Mod+Shift+Enter`
/// - `navigation.back`: `Mod+Alt+ArrowLeft`
/// - `navigation.forward`: `Mod+Alt+ArrowRight`
/// - `navigation.overview`: `Mod+Alt+ArrowUp`
/// - `navigation.stepOut`: `Escape`
/// - `panel.next`: `F6`
/// - `panel.previous`: `Shift+F6`
/// - `tab.next`: `Mod+Alt+]`
/// - `tab.previous`: `Mod+Alt+[`
/// - `view.close`: `Mod+Alt+W`
/// - `panel.float`: `None`
/// - `panel.hide`: `None`
pub fn default_keymap() -> Keymap {
    todo!("trellis-persist-keys: default_keymap")
}

pub fn merge_keymap(overrides: &Keymap) -> Keymap {
    todo!("trellis-persist-keys: merge_keymap")
}

pub fn parse_combo(combo: &str) -> ParsedCombo {
    todo!("trellis-persist-keys: parse_combo")
}

pub fn matches_key(event: &KeyEvent, combo: &str, is_mac: bool) -> bool {
    todo!("trellis-persist-keys: matches_key")
}

/// Human-readable shortcut (`"⌘⌥←"` on macOS, `"Ctrl+Alt+←"` elsewhere).
pub fn format_combo(combo: &str, is_mac: bool) -> String {
    todo!("trellis-persist-keys: format_combo")
}
