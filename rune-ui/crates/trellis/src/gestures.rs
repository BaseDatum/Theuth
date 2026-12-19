//! Free-navigation gesture key chords (`GestureKeys`, `default_gesture_keys`, `parse_chord`,
//! `matches_chord`, `is_notched_wheel`) mirroring `src/runtime/gestures.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::HashSet;

use rune::Mods;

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

impl ModifierFlags {
    /// Convert Rune's `Mods` into platform-resolved `(ctrl, meta, alt, shift)` flags.
    pub fn from_rune_mods(mods: Mods, is_mac: bool) -> Self {
        let (ctrl, meta) = crate::keymap::event_ctrl_meta(mods, is_mac);
        Self {
            ctrl,
            meta,
            alt: mods.alt,
            shift: mods.shift,
        }
    }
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

/// Parse a gesture chord string (e.g. `"Mod+Alt+V"`, `"Mod+Ctrl"`, `"Mod+Alt+Space"`) into
/// platform-resolved modifier flags and physical key codes matching `parseChord` in
/// `src/runtime/gestures.ts:1846-1859` 1:1.
pub fn parse_chord(combo: &str, is_mac: bool) -> ParsedChord {
    let mut chord = ParsedChord {
        ctrl: false,
        meta: false,
        alt: false,
        shift: false,
        keys: Vec::new(),
    };
    for raw in combo.split('+') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "mod" => {
                if is_mac {
                    chord.meta = true;
                } else {
                    chord.ctrl = true;
                }
            }
            "ctrl" | "control" => chord.ctrl = true,
            "meta" | "cmd" => chord.meta = true,
            "alt" | "option" => chord.alt = true,
            "shift" => chord.shift = true,
            "space" => chord.keys.push("Space".into()),
            _ => {
                if part.len() == 1 {
                    if let Some(ch) = part.chars().next() {
                        if ch.is_ascii_alphabetic() {
                            chord.keys.push(format!("Key{}", ch.to_ascii_uppercase()));
                            continue;
                        }
                        if ch.is_ascii_digit() {
                            chord.keys.push(format!("Digit{ch}"));
                            continue;
                        }
                    }
                }
                chord.keys.push(part.to_string());
            }
        }
    }
    chord
}

/// Return `true` if `mods` and `held_codes` match any chord in `combos` (exact modifier set +
/// every non-modifier key code present in `held_codes`), mirroring `matchesChord` in
/// `src/runtime/gestures.ts:1861-1867`.
pub fn matches_chord(
    mods: ModifierFlags,
    combos: &[String],
    held_codes: &HashSet<String>,
    is_mac: bool,
) -> bool {
    combos.iter().any(|combo| {
        let c = parse_chord(combo, is_mac);
        mods.ctrl == c.ctrl
            && mods.meta == c.meta
            && mods.alt == c.alt
            && mods.shift == c.shift
            && c.keys.iter().all(|k| held_codes.contains(k))
    })
}

/// Detect notched mouse wheel vs smooth trackpad scroll (`delta_mode != 0` or integer step >= 40),
/// mirroring `isNotchedWheel` in `src/runtime/gestures.ts:1869-1873`.
pub fn is_notched_wheel(delta_x: f64, delta_y: f64, is_line_mode: bool) -> bool {
    if is_line_mode {
        return true;
    }
    let d = if delta_y.abs() >= delta_x.abs() {
        delta_y
    } else {
        delta_x
    };
    d.is_finite() && d.abs() >= 40.0 && d.fract() == 0.0
}
