//! Port of `crates/desktop/ui/src/components/chat/model-label.ts`.
//!
//! The composer bar's model label, shortened in steps as the bar narrows:
//! - Step 0 (`Full`): `Claude Opus 5.5 · medium`
//! - Step 1 (`Short`): `Opus 5.5` (no effort, no leading vendor word)
//! - Step 2 (`Family`): `Opus` (one word, cut before hyphenated version)
//! - Step 3 (`Icon`): a sparkle icon alone (full label in tooltip + aria-label)

/// The label at each text step: `full` (`name · effort`), `short` (no vendor word, no effort),
/// `family` (one word).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelLabels {
    pub full: String,
    pub short: String,
    pub family: String,
}

/// 0 full · 1 short · 2 family · 3 the icon alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ModelStep {
    Full = 0,
    Short = 1,
    Family = 2,
    Icon = 3,
}

impl ModelStep {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// The trigger's chrome around its text: 8 px padding each side, 4 px gap and 14 px chevron.
pub const LABEL_CHROME: f32 = 34.0;

/// The local tag beside the full label (`LocalTag`: 10 px text, padding and border, gap).
pub const LOCAL_TAG_WIDTH: f32 = 36.0;

/// The px the Resume button beside the picker takes from the label's room (icon, gap, text, padding).
pub const RESUME_ROOM: f32 = 84.0;

/// A bare model id rather than a display name: lowercase, no spaces (`claude-opus-5-5`, `openai/gpt-6-mini`).
fn is_id(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'.' | b'_' | b':' | b'/' | b'-')
        })
}

/// A word that is only ASCII letters, and so may be a vendor (`Claude`), never a versioned family (`GPT-6`).
fn is_plain(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Strip a trailing `-[vV]?\d.*$` suffix from a single word (e.g. `GPT-6` -> `GPT`,
/// `DeepSeek-V4.1-Flash` -> `DeepSeek`).
fn strip_hyphen_version(word: &str) -> &str {
    let bytes = word.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'-' {
            let rest = &bytes[i + 1..];
            let starts_digit = rest.first().is_some_and(u8::is_ascii_digit);
            let starts_v_digit = rest.len() >= 2
                && matches!(rest[0], b'v' | b'V')
                && rest[1].is_ascii_digit();
            if starts_digit || starts_v_digit {
                let prefix = &word[..i];
                return if prefix.is_empty() { word } else { prefix };
            }
        }
    }
    word
}

/// Pure: the three text steps of `name` (the model's display name, else its id) and `effort`.
///
/// A leading vendor word goes at the second step when another all-letter word follows it
/// (`Claude Opus 5.5` -> `Opus 5.5`; `GPT-6 mini`, `Gemini 3 Pro` and `deepseek-v4.1-flash` keep
/// theirs). The family is the first word left, cut before a hyphenated version (`GPT-6` -> `GPT`,
/// `DeepSeek-V4.1-Flash` -> `DeepSeek`). An id splits on its hyphens after any `provider/` prefix.
pub fn model_labels(name: &str, effort: Option<&str>) -> ModelLabels {
    let full = match effort {
        Some(e) if !e.is_empty() => format!("{name} · {e}"),
        _ => name.to_owned(),
    };
    let id = is_id(name);
    let sep = if id { '-' } else { ' ' };
    let base = if id {
        name.rsplit('/').next().unwrap_or(name)
    } else {
        name
    };
    let mut words: Vec<&str> = base.split(sep).filter(|w| !w.is_empty()).collect();
    if words.len() > 1 && is_plain(words[0]) && is_plain(words[1]) {
        words.remove(0);
    }
    let short = if words.is_empty() {
        name.to_owned()
    } else {
        let mut sep_buf = [0u8; 4];
        words.join(sep.encode_utf8(&mut sep_buf))
    };
    let head = words.first().copied().unwrap_or(name);
    let family = if id {
        head.to_owned()
    } else {
        strip_hyphen_version(head).to_owned()
    };
    ModelLabels {
        full,
        short,
        family,
    }
}

/// Pure: the longest step whose label fits `room` px (the bar's slot the buttons leave);
/// `ModelStep::Icon` when none does. `widths` are the rendered widths of the full, short and
/// family triggers.
pub fn model_step(room: f32, widths: [f32; 3]) -> ModelStep {
    if widths[0] <= room {
        ModelStep::Full
    } else if widths[1] <= room {
        ModelStep::Short
    } else if widths[2] <= room {
        ModelStep::Family
    } else {
        ModelStep::Icon
    }
}

/// Approximate width of `text` in 13 px UI type (~7 px per character, matching `model-label.ts`'s
/// non-canvas fallback).
pub fn approx_text_width(text: &str) -> f32 {
    (text.chars().count() as f32) * 7.0
}

/// Compute the step for `room` px given `labels` and whether the model has a `local` tag.
pub fn step_for_room(room: Option<f32>, labels: &ModelLabels, local: bool) -> ModelStep {
    let Some(room) = room else {
        return ModelStep::Full;
    };
    let full_w = approx_text_width(&labels.full)
        + LABEL_CHROME
        + if local { LOCAL_TAG_WIDTH } else { 0.0 };
    let short_w = approx_text_width(&labels.short) + LABEL_CHROME;
    let family_w = approx_text_width(&labels.family) + LABEL_CHROME;
    model_step(room, [full_w, short_w, family_w])
}
