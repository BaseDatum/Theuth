//! Free-navigation gesture key chords (`GestureKeys`, `default_gesture_keys`, `parse_chord`,
//! `matches_chord`, `is_notched_wheel`) mirroring `src/runtime/gestures.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GestureKeys {
    pub pan: Vec<String>,
    pub scale: Vec<String>,
    pub rect: Vec<String>,
    pub step: Vec<String>,
}

impl Default for GestureKeys {
    fn default() -> Self {
        default_gesture_keys(cfg!(target_os = "macos"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedChord {
    pub ctrl: bool,
    pub meta: bool,
    pub alt: bool,
    pub shift: bool,
    pub keys: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModifierFlags {
    pub ctrl: bool,
    pub meta: bool,
    pub alt: bool,
    pub shift: bool,
}

pub fn default_gesture_keys(is_mac: bool) -> GestureKeys {
    GestureKeys {
        pan: vec!["Mod+Alt".into()],
        scale: if is_mac {
            vec!["Mod+Alt+V".into(), "Mod+Ctrl".into()]
        } else {
            vec!["Mod+Alt+V".into()]
        },
        rect: vec!["Mod+Alt+Shift".into(), "Mod+Shift".into()],
        step: vec!["Mod+Alt".into()],
    }
}

pub fn parse_chord(combo: &str, is_mac: bool) -> ParsedChord {
    todo!("trellis-persist-keys: parse_chord")
}

pub fn matches_chord(
    mods: ModifierFlags,
    combos: &[String],
    held_codes: &HashSet<String>,
    is_mac: bool,
) -> bool {
    todo!("trellis-persist-keys: matches_chord")
}

/// Detect notched mouse wheel vs smooth trackpad scroll (`delta_mode != 0` or integer step >= 40).
pub fn is_notched_wheel(delta_x: f64, delta_y: f64, is_line_mode: bool) -> bool {
    todo!("trellis-persist-keys: is_notched_wheel")
}
