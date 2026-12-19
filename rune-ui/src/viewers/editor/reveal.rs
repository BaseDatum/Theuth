//! Block reveal highlight pulse, streaming character reveal timing, and author attribution.
//!
//! Ports `crates/desktop/ui/src/components/editor/reveal.ts`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::Tx;

use crate::app::State;

/// Minimum characters per second during agent-stream reveal (`MIN_CHARS_PER_S` in `reveal.ts`).
pub const MIN_CHARS_PER_S: f64 = 24.0;
/// Maximum reveal duration in milliseconds (`MAX_REVEAL_MS`).
pub const MAX_REVEAL_MS: f64 = 1500.0;
/// Highlight pulse duration in milliseconds (`FLASH_MS` / anchor reveal pulse).
pub const FLASH_MS: f64 = 1200.0;

/// Attribution of a remote/agent block edit (`Attribution` in `reveal.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribution {
    Agent { id: String, name: String },
    Owner,
}

#[derive(Clone, Debug)]
struct RevealEntry {
    doc_id: String,
    block_id: String,
    started_at_s: f64,
    duration_s: f64,
    total_chars: usize,
    pulse_until_s: f64,
    attribution: Option<Attribution>,
}

thread_local! {
    static ACTIVE_REVEALS: RefCell<HashMap<(String, String), RevealEntry>> = RefCell::new(HashMap::new());
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Reveal duration in milliseconds for `char_count` (`revealDurationMs` in `reveal.ts`).
pub fn reveal_duration_ms(char_count: usize) -> f64 {
    if char_count == 0 {
        return 0.0;
    }
    let raw = (char_count as f64 / MIN_CHARS_PER_S) * 1000.0;
    raw.min(MAX_REVEAL_MS)
}

/// Number of characters currently visible for an in-progress reveal (`revealedChars`).
pub fn revealed_chars(total_chars: usize, elapsed_ms: f64) -> usize {
    if total_chars == 0 {
        return 0;
    }
    let dur = reveal_duration_ms(total_chars);
    if dur <= 0.0 || elapsed_ms >= dur {
        return total_chars;
    }
    let frac = (elapsed_ms / dur).clamp(0.0, 1.0);
    ((total_chars as f64) * frac).ceil() as usize
}

/// Human-readable attribution chip label (`attributionLabel`).
pub fn attribution_label(attr: &Attribution) -> Option<String> {
    match attr {
        Attribution::Agent { name, id } => {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                Some(trimmed.to_owned())
            } else if !id.trim().is_empty() {
                Some(id.trim().to_owned())
            } else {
                Some("theuth".to_owned())
            }
        }
        Attribution::Owner => None,
    }
}

/// Frozen seam (`CONTRACT.md`): scroll to `block_id` in `doc_id` and start a highlight pulse
/// (e.g. when navigating via `#block-id` anchor or clicking a find match).
pub fn reveal_block(s: &mut State, doc_id: &str, block_id: &str, tx: &mut Tx) {
    let now = now_secs();
    let key = (doc_id.to_owned(), block_id.to_owned());
    ACTIVE_REVEALS.with(|m| {
        m.borrow_mut().insert(
            key,
            RevealEntry {
                doc_id: doc_id.to_owned(),
                block_id: block_id.to_owned(),
                started_at_s: now,
                duration_s: 0.0,
                total_chars: 0,
                pulse_until_s: now + (FLASH_MS / 1000.0),
                attribution: None,
            },
        );
    });

    // Focus/highlight and smoothly scroll the target block row into viewport center.
    let inst = s.viewers.editor.docs.entry(doc_id.to_owned()).or_default();
    inst.focused_block_id = Some(block_id.to_owned());

    let rev = s.ui.highlighted_index("editor-reveal-rev");
    s.ui.set_highlighted_index("editor-reveal-rev", rev.wrapping_add(1));

    tx.scroll_center(format!("editor-block-{doc_id}-{block_id}"));
    tx.instant();
}

/// Record an agent/remote block edit to animate character reveal and show attribution badge.
pub fn notify_remote_block_edit(
    s: &mut State,
    doc_id: &str,
    block_id: &str,
    char_count: usize,
    attribution: Attribution,
    tx: &mut Tx,
) {
    let now = now_secs();
    let dur_s = reveal_duration_ms(char_count) / 1000.0;
    let key = (doc_id.to_owned(), block_id.to_owned());
    ACTIVE_REVEALS.with(|m| {
        m.borrow_mut().insert(
            key,
            RevealEntry {
                doc_id: doc_id.to_owned(),
                block_id: block_id.to_owned(),
                started_at_s: now,
                duration_s: dur_s,
                total_chars: char_count,
                pulse_until_s: now + dur_s + (FLASH_MS / 1000.0),
                attribution: Some(attribution),
            },
        );
    });
    let rev = s.ui.highlighted_index("editor-reveal-rev");
    s.ui.set_highlighted_index("editor-reveal-rev", rev.wrapping_add(1));
    tx.instant();
}

/// Clear active reveal/pulse state for a block (e.g. when the user starts typing in it).
pub fn clear_reveal_for_block(doc_id: &str, block_id: &str) {
    ACTIVE_REVEALS.with(|m| {
        m.borrow_mut()
            .remove(&(doc_id.to_owned(), block_id.to_owned()));
    });
}

/// Pulse intensity in `0.0..=1.0` for `block_id` (0.0 when inactive or expired).
pub fn pulse_strength(doc_id: &str, block_id: &str) -> f32 {
    let now = now_secs();
    ACTIVE_REVEALS.with(|m| {
        let map = m.borrow();
        let Some(entry) = map.get(&(doc_id.to_owned(), block_id.to_owned())) else {
            return 0.0;
        };
        if now >= entry.pulse_until_s {
            return 0.0;
        }
        let remaining = (entry.pulse_until_s - now).max(0.0);
        let window = (FLASH_MS / 1000.0).max(0.001);
        (remaining / window).clamp(0.0, 1.0) as f32
    })
}

/// Optional attribution label to render on a recently agent-edited block.
pub fn block_attribution_label(doc_id: &str, block_id: &str) -> Option<String> {
    let now = now_secs();
    ACTIVE_REVEALS.with(|m| {
        let map = m.borrow();
        let entry = map.get(&(doc_id.to_owned(), block_id.to_owned()))?;
        if now >= entry.pulse_until_s {
            return None;
        }
        entry.attribution.as_ref().and_then(attribution_label)
    })
}

/// Poll active reveals and expire finished highlight pulses.
/// Returns `true` while any reveal/pulse animation is still active so the host keeps ticking.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let now = now_secs();
    let (any_active, changed) = ACTIVE_REVEALS.with(|m| {
        let mut map = m.borrow_mut();
        let before = map.len();
        map.retain(|_, entry| now < entry.pulse_until_s);
        let after = map.len();
        (after > 0, before != after || after > 0)
    });
    if changed {
        let rev = s.ui.highlighted_index("editor-reveal-rev");
        s.ui.set_highlighted_index("editor-reveal-rev", rev.wrapping_add(1));
        tx.instant();
    }
    any_active
}
