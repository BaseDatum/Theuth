//! Keyboard command bindings (`Command`, `Keymap`, `DEFAULT_KEYMAP`, `parse_combo`,
//! `matches_key`, `format_combo`) mirroring `src/runtime/keymap.ts` 1:1.
//! Owned by lane `trellis-persist-keys`.

use std::collections::BTreeMap;

use rune::{Key, KeyEvent, Mods};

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

    pub fn from_str_id(id: &str) -> Option<Self> {
        match id {
            "frame.toggle" => Some(Self::FrameToggle),
            "navigation.back" => Some(Self::NavigationBack),
            "navigation.forward" => Some(Self::NavigationForward),
            "navigation.overview" => Some(Self::NavigationOverview),
            "navigation.stepOut" => Some(Self::NavigationStepOut),
            "panel.next" => Some(Self::PanelNext),
            "panel.previous" => Some(Self::PanelPrevious),
            "tab.next" => Some(Self::TabNext),
            "tab.previous" => Some(Self::TabPrevious),
            "view.close" => Some(Self::ViewClose),
            "panel.float" => Some(Self::PanelFloat),
            "panel.hide" => Some(Self::PanelHide),
            _ => None,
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
    let mut map = Keymap::new();
    map.insert(Command::FrameToggle, Some("Mod+Shift+Enter".into()));
    map.insert(Command::NavigationBack, Some("Mod+Alt+ArrowLeft".into()));
    map.insert(Command::NavigationForward, Some("Mod+Alt+ArrowRight".into()));
    map.insert(Command::NavigationOverview, Some("Mod+Alt+ArrowUp".into()));
    map.insert(Command::NavigationStepOut, Some("Escape".into()));
    map.insert(Command::PanelNext, Some("F6".into()));
    map.insert(Command::PanelPrevious, Some("Shift+F6".into()));
    map.insert(Command::TabNext, Some("Mod+Alt+]".into()));
    map.insert(Command::TabPrevious, Some("Mod+Alt+[".into()));
    map.insert(Command::ViewClose, Some("Mod+Alt+W".into()));
    map.insert(Command::PanelFloat, None);
    map.insert(Command::PanelHide, None);
    map
}

/// Merge host/user overrides onto `default_keymap()`.
/// Inserting `(cmd, None)` explicitly unbinds a default command.
pub fn merge_keymap(overrides: &Keymap) -> Keymap {
    let mut map = default_keymap();
    for (&cmd, binding) in overrides {
        map.insert(cmd, binding.clone());
    }
    map
}

fn code_for_key(key: &str) -> Option<String> {
    if key.len() == 1 {
        let ch = key.chars().next()?;
        if ch.is_ascii_digit() {
            return Some(format!("Digit{ch}"));
        }
        if ch.is_ascii_alphabetic() {
            return Some(format!("Key{}", ch.to_ascii_uppercase()));
        }
    }
    match key {
        "[" => Some("BracketLeft".into()),
        "]" => Some("BracketRight".into()),
        "." => Some("Period".into()),
        "," => Some("Comma".into()),
        "/" => Some("Slash".into()),
        ";" => Some("Semicolon".into()),
        "'" => Some("Quote".into()),
        "-" => Some("Minus".into()),
        "=" => Some("Equal".into()),
        "`" => Some("Backquote".into()),
        "\\" => Some("Backslash".into()),
        _ => None,
    }
}

pub fn parse_combo(combo: &str) -> ParsedCombo {
    let mut parts: Vec<&str> = combo.split('+').map(str::trim).collect();
    let popped = parts.pop().unwrap_or("");
    let key = if popped.is_empty() {
        "+".to_string()
    } else {
        popped.to_string()
    };
    let has = |name: &str| parts.iter().any(|p| p.eq_ignore_ascii_case(name));
    let code = code_for_key(&key);
    ParsedCombo {
        key,
        code,
        mod_key: has("Mod"),
        ctrl: has("Ctrl") || has("Control"),
        meta: has("Meta") || has("Cmd"),
        alt: has("Alt") || has("Option"),
        shift: has("Shift"),
    }
}

/// Resolve Rune's cross-platform `Mods` into `(ctrl, meta)` for the target platform.
///
/// On macOS, Rune's primary `mods.cmd` maps to Command (`meta`) alongside `mods.logo`, while
/// `mods.ctrl` is physical Control. Off macOS, `mods.cmd` maps to Control (`ctrl`) alongside
/// `mods.ctrl`, while `mods.logo` is physical Super/Meta.
#[inline]
pub(crate) fn event_ctrl_meta(mods: Mods, is_mac: bool) -> (bool, bool) {
    if is_mac {
        (mods.ctrl, mods.logo || mods.cmd)
    } else {
        (mods.ctrl || mods.cmd, mods.logo)
    }
}

/// Map US-layout shifted punctuation back to its unshifted base key so combos like `Mod+Shift+[`
/// still match when a platform reports `{` instead of `[` while Shift is held.
fn unshifted_us_char(ch: char) -> Option<char> {
    match ch {
        '{' => Some('['),
        '}' => Some(']'),
        '>' => Some('.'),
        '<' => Some(','),
        '?' => Some('/'),
        ':' => Some(';'),
        '"' => Some('\''),
        '_' => Some('-'),
        '+' => Some('='),
        '~' => Some('`'),
        '|' => Some('\\'),
        '!' => Some('1'),
        '@' => Some('2'),
        '#' => Some('3'),
        '$' => Some('4'),
        '%' => Some('5'),
        '^' => Some('6'),
        '&' => Some('7'),
        '*' => Some('8'),
        '(' => Some('9'),
        ')' => Some('0'),
        _ => None,
    }
}

fn char_matches_combo_key(ch: char, combo_key: &str, shift: bool) -> bool {
    if combo_key.eq_ignore_ascii_case("space") {
        return ch == ' ';
    }
    if combo_key.len() == 1 {
        if let Some(target) = combo_key.chars().next() {
            if ch.eq_ignore_ascii_case(&target) {
                return true;
            }
            if shift {
                if let Some(base) = unshifted_us_char(ch) {
                    if base.eq_ignore_ascii_case(&target) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn key_matches_parsed(key: &Key, combo: &ParsedCombo) -> bool {
    let target = combo.key.as_str();
    match key {
        Key::Enter => target.eq_ignore_ascii_case("Enter"),
        Key::Escape => target.eq_ignore_ascii_case("Escape") || target.eq_ignore_ascii_case("Esc"),
        Key::Tab => target.eq_ignore_ascii_case("Tab"),
        Key::Backspace => target.eq_ignore_ascii_case("Backspace"),
        Key::Delete => target.eq_ignore_ascii_case("Delete") || target.eq_ignore_ascii_case("Del"),
        Key::Left => target.eq_ignore_ascii_case("ArrowLeft") || target.eq_ignore_ascii_case("Left"),
        Key::Right => {
            target.eq_ignore_ascii_case("ArrowRight") || target.eq_ignore_ascii_case("Right")
        }
        Key::Up => target.eq_ignore_ascii_case("ArrowUp") || target.eq_ignore_ascii_case("Up"),
        Key::Down => target.eq_ignore_ascii_case("ArrowDown") || target.eq_ignore_ascii_case("Down"),
        Key::Home => target.eq_ignore_ascii_case("Home"),
        Key::End => target.eq_ignore_ascii_case("End"),
        Key::PageUp => target.eq_ignore_ascii_case("PageUp"),
        Key::PageDown => target.eq_ignore_ascii_case("PageDown"),
        Key::Insert => target.eq_ignore_ascii_case("Insert"),
        Key::ContextMenu => target.eq_ignore_ascii_case("ContextMenu"),
        Key::PrintScreen => target.eq_ignore_ascii_case("PrintScreen"),
        Key::CapsLock => target.eq_ignore_ascii_case("CapsLock"),
        Key::NumLock => target.eq_ignore_ascii_case("NumLock"),
        Key::ScrollLock => target.eq_ignore_ascii_case("ScrollLock"),
        Key::Pause => target.eq_ignore_ascii_case("Pause"),
        Key::BrowserBack => target.eq_ignore_ascii_case("BrowserBack"),
        Key::BrowserForward => target.eq_ignore_ascii_case("BrowserForward"),
        Key::Function(n) => {
            if let Some(rest) = target.strip_prefix('F').or_else(|| target.strip_prefix('f')) {
                rest.parse::<u8>().ok() == Some(*n)
            } else {
                false
            }
        }
        Key::Command(ch) => char_matches_combo_key(*ch, target, combo.shift),
        Key::Text(s) => {
            if s.eq_ignore_ascii_case(target) {
                return true;
            }
            if target.eq_ignore_ascii_case("space") && s == " " {
                return true;
            }
            let mut chars = s.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                char_matches_combo_key(ch, target, combo.shift)
            } else {
                false
            }
        }
        _ => false,
    }
}

pub fn matches_key(event: &KeyEvent, combo: &str, is_mac: bool) -> bool {
    let c = parse_combo(combo);
    let want_ctrl = c.ctrl || (c.mod_key && !is_mac);
    let want_meta = c.meta || (c.mod_key && is_mac);
    let (has_ctrl, has_meta) = event_ctrl_meta(event.mods, is_mac);
    if has_ctrl != want_ctrl || has_meta != want_meta {
        return false;
    }
    if event.mods.alt != c.alt || event.mods.shift != c.shift {
        return false;
    }
    key_matches_parsed(&event.key, &c)
}

/// Match `event` against `keymap`, enforcing the upstream editable-element guard from
/// `workspace.ts:4728`: when `in_text_input` is true, combos without Ctrl, Meta/Cmd, or Alt
/// are ignored so plain keys (`Escape`, `F6`, `Shift+F6`, letters) are never swallowed from
/// focused text inputs or editors.
pub fn match_key_event(
    event: &KeyEvent,
    keymap: &Keymap,
    in_text_input: bool,
    is_mac: bool,
) -> Option<Command> {
    match_key_event_with_context(event, keymap, in_text_input, true, false, is_mac)
}

/// Full upstream keydown matcher mirroring `workspace.ts:4722-4735`, including both the
/// editable-element guard and the `navigation.stepOut` (`!framed || in_content`) guard.
pub fn match_key_event_with_context(
    event: &KeyEvent,
    keymap: &Keymap,
    in_text_input: bool,
    framed: bool,
    in_content: bool,
    is_mac: bool,
) -> Option<Command> {
    let (has_ctrl, has_meta) = event_ctrl_meta(event.mods, is_mac);
    let has_command_mod = has_ctrl || has_meta || event.mods.alt;
    for cmd in Command::ALL {
        let Some(Some(combo)) = keymap.get(&cmd) else {
            continue;
        };
        if in_text_input && !has_command_mod {
            continue;
        }
        if cmd == Command::NavigationStepOut && (!framed || in_content) {
            continue;
        }
        if matches_key(event, combo, is_mac) {
            return Some(cmd);
        }
    }
    None
}

/// Human-readable shortcut (`"⌥⌘←"` on macOS, `"Ctrl+Alt+←"` elsewhere) matching
/// `formatCombo` in `src/runtime/keymap.ts:1806-1826` 1:1.
pub fn format_combo(combo: &str, is_mac: bool) -> String {
    let c = parse_combo(combo);
    let key = match c.key.as_str() {
        "ArrowLeft" => "\u{2190}".to_string(),
        "ArrowRight" => "\u{2192}".to_string(),
        "ArrowUp" => "\u{2191}".to_string(),
        "ArrowDown" => "\u{2193}".to_string(),
        "Enter" => {
            if is_mac {
                "\u{21A9}".to_string()
            } else {
                "Enter".to_string()
            }
        }
        other => {
            if other.chars().count() == 1 {
                other.to_uppercase()
            } else {
                other.to_string()
            }
        }
    };

    if is_mac {
        let mut out = String::new();
        if c.ctrl {
            out.push('\u{2303}');
        }
        if c.alt {
            out.push('\u{2325}');
        }
        if c.shift {
            out.push('\u{21E7}');
        }
        if c.mod_key || c.meta {
            out.push('\u{2318}');
        }
        out.push_str(&key);
        return out;
    }

    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if c.mod_key || c.ctrl {
        parts.push("Ctrl");
    }
    if c.meta {
        parts.push("Meta");
    }
    if c.alt {
        parts.push("Alt");
    }
    if c.shift {
        parts.push("Shift");
    }
    parts.push(&key);
    parts.join("+")
}
