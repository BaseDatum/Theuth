//! Deck OpenUI library policy, data binding resolution, and safe action handling.
//!
//! Ported from `crates/desktop/ui/src/components/decks/deck-openui-library.tsx`.
//!
//! Enforces the Deck security invariants over OpenUI components:
//! - Refuses password / masked `<input type="password">` elements (`DECK_MASKED_REFUSED`).
//! - Blocks external network image URLs (`http:`, `https:`, `//`, `svg+xml`); only bounded
//!   base64 raster data URIs (`data:image/(png|jpeg|jpg|gif|webp|avif);base64,...` <= 4 MiB)
//!   are permitted, rendering a quiet `BlockedImageNotice` for any disallowed URL.
//! - Routes OpenUI actions safely (`open_url` allows `http(s)://` and `theuth://`,
//!   `CopyToClipboard` copies via `Tx::copy`, `continue_conversation` is inert inside Decks).

use rune::{Align, Cx, El, Tx, row, text};
use serde_json::Value;

use crate::app::State;
use crate::deck::deck_markdown::{is_allowed_deck_image_url, is_safe_deck_external_url};
use crate::icons;
use crate::theme::{text_xs, tok, weight};

/// Refusal message rendered when an OpenUI section attempts to create a password input.
pub const DECK_MASKED_REFUSED: &str = "Password inputs are disabled in Deck sections.";

/// Image-bearing OpenUI component names subject to the Deck image URL policy.
pub const DECK_IMAGE_COMPONENTS: &[&str] = &[
    "Image",
    "ImageBlock",
    "ImageGallery",
    "ImageText",
    "ImageTextLarge",
    "ContextCardItem",
    "ContextCardBlock",
    "ListItem",
    "ListBlock",
];

/// Frozen seam (`CONTRACT.md`): resolve a dot/bracket binding path against a Deck JSON frame.
///
/// Supports:
/// - Leading `$deck_data.` or `$deck_data` prefix (returns full root or navigates beneath it)
/// - Dot segments (`"metrics.cpu.pct"`)
/// - Array indices (`"items.0.title"` or `"items[0].title"`)
/// - Empty path (`""` or `"."`) returns the root value cloned.
pub fn resolve_binding(data: Option<&Value>, path: &str) -> Option<Value> {
    let root = data?;
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "$deck_data" {
        return Some(root.clone());
    }
    let stripped = trimmed
        .strip_prefix("$deck_data.")
        .or_else(|| trimmed.strip_prefix("$data."))
        .unwrap_or(trimmed);

    let mut cur = root;
    for raw_seg in stripped.split('.') {
        if raw_seg.is_empty() {
            continue;
        }
        // Handle optional bracket indexing like `items[0]` or `[0]`
        let mut rest = raw_seg;
        if let Some(bracket_pos) = rest.find('[') {
            let head = &rest[..bracket_pos];
            if !head.is_empty() {
                cur = step_key(cur, head)?;
            }
            rest = &rest[bracket_pos..];
            while let Some(after_open) = rest.strip_prefix('[') {
                let close = after_open.find(']')?;
                let idx_str = after_open[..close].trim().trim_matches('"').trim_matches('\'');
                cur = step_key(cur, idx_str)?;
                rest = &after_open[close + 1..];
            }
        } else {
            cur = step_key(cur, rest)?;
        }
    }
    Some(cur.clone())
}

fn step_key<'a>(cur: &'a Value, seg: &str) -> Option<&'a Value> {
    match cur {
        Value::Object(map) => map.get(seg),
        Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?),
        _ => None,
    }
}

/// Format a resolved JSON value into a readable display string for OpenUI text interpolation.
pub fn format_binding_value(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Inspect OpenUI source for forbidden password/masked inputs (`type: "password"` or
/// `masked: true` on `Input`/`TextField`). Returns all violation descriptions.
pub fn find_password_input_violations(source: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let lower = source.to_ascii_lowercase();
    if lower.contains("type=\"password\"")
        || lower.contains("type='password'")
        || lower.contains("type: \"password\"")
        || lower.contains("type:\"password\"")
        || lower.contains("type: 'password'")
        || lower.contains("inputtype: \"password\"")
        || lower.contains("masked: true")
    {
        violations.push(DECK_MASKED_REFUSED.to_owned());
    }
    violations
}

/// Inspect OpenUI source for disallowed image URLs inside image-bearing components and return
/// a sanitized copy alongside the count of blocked external images.
pub fn sanitize_openui_images(source: &str) -> (String, usize) {
    let mut blocked = 0usize;
    let mut out = String::with_capacity(source.len());
    let mut rest = source;

    while let Some(pos) = find_next_image_prop(rest) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some((prefix, quote, url, consumed)) = parse_quoted_prop_value(tail) {
            if !url.is_empty() && !is_allowed_deck_image_url(url) {
                blocked += 1;
                out.push_str(prefix);
                out.push(quote);
                out.push(quote);
            } else {
                out.push_str(&tail[..consumed]);
            }
            rest = &tail[consumed..];
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    (out, blocked)
}

fn find_next_image_prop(haystack: &str) -> Option<usize> {
    let keys = ["src:", "imageUrl:", "imageSrc:", "thumbnail:", "avatar:"];
    keys.iter()
        .filter_map(|k| haystack.find(k))
        .min()
}

fn parse_quoted_prop_value(s: &str) -> Option<(&str, char, &str, usize)> {
    let colon = s.find(':')?;
    let mut idx = colon + 1;
    let bytes = s.as_bytes();
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let q = *bytes.get(idx)? as char;
    if q != '"' && q != '\'' {
        return None;
    }
    let val_start = idx + 1;
    let mut p = val_start;
    while p < bytes.len() {
        if bytes[p] == b'\\' && p + 1 < bytes.len() {
            p += 2;
            continue;
        }
        if bytes[p] as char == q {
            return Some((&s[..idx], q, &s[val_start..p], p + 1));
        }
        p += 1;
    }
    None
}

/// Quiet inline notice rendered when an OpenUI image component references a disallowed URL
/// (ports `BlockedImageNotice` in `deck-openui-library.tsx`).
pub fn view_blocked_image_notice(cx: &Cx<State>, key: &str, count: usize) -> El {
    let t = tok(cx);
    let label = if count <= 1 {
        "External image blocked by Deck security policy (only base64 data:image/* URIs allowed)"
            .to_owned()
    } else {
        format!(
            "{count} external images blocked by Deck security policy (only base64 data:image/* URIs allowed)"
        )
    };
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items(Align::Center)
        .gap(6.0)
        .pad_xy(8.0, 6.0)
        .radius(6.0)
        .bg(t.muted.alpha(0.35))
        .border(1.0, t.border_subtle)
        .child(icons::render(&icons::raw::SHIELD_ALERT, 13.0, t.muted_foreground))
        .child(
            text(label)
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

/// Action kinds emitted by Deck OpenUI components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeckOpenUiAction {
    OpenUrl(String),
    CopyToClipboard(String),
    ContinueConversation,
}

/// Execute a Deck OpenUI UI-level action (ports `handleDeckOpenUIAction` in
/// `deck-openui-library.tsx`).
///
/// - `OpenUrl`: opens `theuth://` deep links via `citations::open_theuth_href`, and safe
///   `http(s)://` URLs via `tx.open_url`. All other schemes (`javascript:`, `file:`, `data:`)
///   are silently refused.
/// - `CopyToClipboard`: copies text via `tx.copy`.
/// - `ContinueConversation`: intentionally inert in Decks.
pub fn handle_deck_openui_action(s: &mut State, action: DeckOpenUiAction, tx: &mut Tx) {
    match action {
        DeckOpenUiAction::OpenUrl(url) => {
            let trimmed = url.trim();
            if trimmed.to_ascii_lowercase().starts_with("theuth://") {
                crate::session::citations::open_theuth_href(s, trimmed, tx);
            } else if is_safe_deck_external_url(trimmed) {
                let _ = tx.open_url(trimmed);
            }
        }
        DeckOpenUiAction::CopyToClipboard(content) => {
            tx.copy(content);
        }
        DeckOpenUiAction::ContinueConversation => {
            // Intentionally inert in Deck sections (matches deck-openui-library.tsx).
        }
    }
}
