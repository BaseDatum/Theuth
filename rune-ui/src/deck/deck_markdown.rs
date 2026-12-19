//! Markdown Deck section renderer (`SectionKind::Note`).
//!
//! Ported from `crates/desktop/ui/src/components/decks/deck-markdown.tsx`.
//!
//! Features:
//! - Single-pass `{{path|default}}` live data template interpolation (`interpolate_deck_markdown`).
//! - Deck image URL security policy (`is_allowed_deck_image_url`: only base64 raster
//!   `data:image/(png|jpeg|jpg|gif|webp|avif);base64,...` up to 4 MiB; external network URLs
//!   and SVG data URIs are blocked with a quiet inline notice).
//! - External URL policy (`is_safe_deck_external_url`: `http:`/`https:` only, no control chars).
//! - Custom fenced block dispatch inside Markdown notes:
//!   - `json-render` -> `crate::session::surface::view_json_render_fence_with_ctx` (with `DeckInteractCtx`)
//!   - `mermaid` -> `crate::session::mermaid_card::view`
//!   - `typst` -> `crate::session::typst_card::view`
//!   - `model3d` / `scene3d` -> `crate::session::model3d_card::view_fence`
//! - Prose rendered via `rune_kit::Markdown` with `theuth://` deep-link & citation handling.
//! - Frontpage deep-link chips (`theuth://frontpage/...`):
//!   - `FrontpageSourceChip`: deterministic chart-1..6 glyph badge, lock indicator if
//!     `summary_only`, interactive dropdown menu (`Open original`, `Ask about this item` with
//!     `FrontpageGet` enrichment, `Copy link`).
//!   - `FrontpageAskChip`: interactive `Ask about this` chip (`FrontpageGet` lookup + opens a
//!     new chat pre-filled with the story/item context, plus copy deep-link).

use std::collections::BTreeMap;

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el, row, text};
use rune_kit::Markdown;
use serde_json::Value;

use crate::app::{Route, State};
use crate::deck::surface_section::{build_deck_interact_ctx, lookup_path};
use crate::icons;
use crate::session::{citations, mermaid_card, model3d_card, surface, typst_card};
use crate::theme::{Tok, text_px, text_xs, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item, dropdown_menu_with,
};
use crate::wire::methods;
use crate::wire::types::{DeckSection, FrontpageGetResult};

/// Maximum permitted base64 raster data-URI image length (4 MiB).
pub const MAX_DECK_IMAGE_DATA_URL_LEN: usize = 4 * 1024 * 1024;

/// Returns `true` iff `url` is a permitted Deck image source: base64-encoded raster
/// `data:image/(png|jpeg|jpg|gif|webp|avif);base64,...` within [`MAX_DECK_IMAGE_DATA_URL_LEN`].
/// Blocks all external `http(s):` URLs, protocol-relative URLs, and `image/svg+xml`.
pub fn is_allowed_deck_image_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DECK_IMAGE_DATA_URL_LEN {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/jpg;base64,",
        "data:image/gif;base64,",
        "data:image/webp;base64,",
        "data:image/avif;base64,",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Returns `true` iff `url` is a safe external `http://` or `https://` URL with no control chars.
pub fn is_safe_deck_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Single-pass `{{path|default}}` interpolation over Deck Markdown text.
pub fn interpolate_deck_markdown(template: &str, data: Option<&Value>) -> String {
    if !template.contains("{{") {
        return template.to_owned();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let expr = after[..close].trim();
        let (path, fallback) = match expr.split_once('|') {
            Some((p, fb)) => (p.trim(), Some(fb.trim())),
            None => (expr, None),
        };
        let resolved = data.and_then(|d| lookup_path(d, path));
        match resolved {
            Some(Value::Null) | None => {
                out.push_str(fallback.unwrap_or("—"));
            }
            Some(Value::String(s)) => out.push_str(s),
            Some(Value::Number(n)) => out.push_str(&n.to_string()),
            Some(Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
            Some(other) => {
                out.push_str(&serde_json::to_string(other).unwrap_or_default());
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Metadata extracted from a Deck's Frontpage live frame for rich source/story chips.
#[derive(Clone, Debug, Default)]
pub struct DeckFrontpageMeta {
    pub items_by_ref: BTreeMap<String, FrontpageItemMeta>,
    pub stories_by_ref: BTreeMap<String, FrontpageStoryMeta>,
}

#[derive(Clone, Debug, Default)]
pub struct FrontpageItemMeta {
    pub item_ref: String,
    pub title: String,
    pub link: String,
    pub source_name: String,
    pub summary_only: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FrontpageStoryMeta {
    pub story_ref: String,
    pub headline: String,
}

/// Scan a Deck live frame JSON payload for Frontpage `items` / `stories` arrays so
/// `theuth://frontpage/...` chips display source names, lock badges, and original URLs immediately.
pub fn extract_frontpage_meta_from_data(data: Option<&Value>) -> DeckFrontpageMeta {
    let mut meta = DeckFrontpageMeta::default();
    let Some(root) = data else {
        return meta;
    };
    collect_frontpage_meta_recursive(root, &mut meta, 0);
    meta
}

fn collect_frontpage_meta_recursive(val: &Value, meta: &mut DeckFrontpageMeta, depth: usize) {
    if depth > 5 {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(item_ref) = map.get("ref").and_then(Value::as_str) {
                if item_ref.contains(":item:") || map.get("link").and_then(Value::as_str).is_some() {
                    let source_name = map
                        .get("source")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            map.get("feeds")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(|f| f.get("title").or_else(|| f.get("name")))
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("")
                        .to_owned();
                    meta.items_by_ref.insert(
                        item_ref.to_owned(),
                        FrontpageItemMeta {
                            item_ref: item_ref.to_owned(),
                            title: map
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            link: map
                                .get("link")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            source_name,
                            summary_only: map
                                .get("summary_only")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        },
                    );
                } else if let Some(headline) = map.get("headline").and_then(Value::as_str) {
                    meta.stories_by_ref.insert(
                        item_ref.to_owned(),
                        FrontpageStoryMeta {
                            story_ref: item_ref.to_owned(),
                            headline: headline.to_owned(),
                        },
                    );
                }
            }
            for child in map.values() {
                collect_frontpage_meta_recursive(child, meta, depth + 1);
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_frontpage_meta_recursive(child, meta, depth + 1);
            }
        }
        _ => {}
    }
}

/// Deterministic chart-1..6 glyph color and initial for a Frontpage source label.
pub fn source_glyph_style(t: &Tok, label: &str) -> (Color, String) {
    let trimmed = label.trim();
    let initial = trimmed
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "•".to_owned());
    let mut hash: u32 = 2_166_136_261;
    for b in trimmed.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16_777_619);
    }
    let palette = [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.chart_6,
    ];
    let color = palette[(hash as usize) % palette.len()];
    (color, initial)
}

/// Parsed `theuth://frontpage/...` link extracted from Deck markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedFrontpageLink {
    pub label: String,
    pub href: String,
    pub fp_ref: String,
    pub is_ask: bool,
}

/// Parse a `theuth://frontpage/<ref>` or `theuth://frontpage/ask/<ref>` URL.
pub fn parse_frontpage_href(href: &str) -> Option<(String, bool)> {
    let rest = href.trim().strip_prefix("theuth://frontpage/")?;
    if let Some(ask_ref) = rest.strip_prefix("ask/") {
        let r = ask_ref.trim().trim_end_matches('/');
        if !r.is_empty() {
            return Some((r.to_owned(), true));
        }
    }
    let r = rest.trim().trim_end_matches('/');
    if !r.is_empty() {
        Some((r.to_owned(), false))
    } else {
        None
    }
}

/// Extract markdown links targeting `theuth://frontpage/...` so we can render interactive
/// `FrontpageSourceChip` and `FrontpageAskChip` strips alongside the prose.
fn extract_frontpage_links(md: &str) -> Vec<ParsedFrontpageLink> {
    let mut links = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut rest = md;
    while let Some(open_br) = rest.find('[') {
        let after_br = &rest[open_br + 1..];
        let Some(close_br) = after_br.find("](") else {
            rest = after_br;
            continue;
        };
        let label = after_br[..close_br].trim();
        let after_paren = &after_br[close_br + 2..];
        let Some(close_paren) = after_paren.find(')') else {
            break;
        };
        let href = after_paren[..close_paren].trim();
        if let Some((fp_ref, is_ask)) = parse_frontpage_href(href) {
            let dedup = format!("{is_ask}:{fp_ref}:{label}");
            if seen.insert(dedup) {
                links.push(ParsedFrontpageLink {
                    label: if label.is_empty() {
                        fp_ref.clone()
                    } else {
                        label.to_owned()
                    },
                    href: href.to_owned(),
                    fp_ref,
                    is_ask,
                });
            }
        }
        rest = &after_paren[close_paren + 1..];
    }
    links
}

/// Strip disallowed markdown images `![alt](url)` where `url` fails [`is_allowed_deck_image_url`],
/// returning `(sanitized_markdown, blocked_count)`.
fn sanitize_markdown_images(md: &str) -> (String, usize) {
    let mut out = String::with_capacity(md.len());
    let mut blocked = 0usize;
    let mut rest = md;
    while let Some(bang) = rest.find("![") {
        out.push_str(&rest[..bang]);
        let after_bang = &rest[bang + 2..];
        if let Some(mid) = after_bang.find("](") {
            let alt = &after_bang[..mid];
            let after_mid = &after_bang[mid + 2..];
            if let Some(end) = after_mid.find(')') {
                let raw_url = after_mid[..end].trim();
                let url = raw_url.split_whitespace().next().unwrap_or("");
                if is_allowed_deck_image_url(url) {
                    out.push_str(&rest[bang..bang + 2 + mid + 2 + end + 1]);
                } else {
                    blocked += 1;
                    let alt_hint = if alt.trim().is_empty() {
                        "external image".to_owned()
                    } else {
                        alt.trim().to_owned()
                    };
                    out.push_str(&format!("`[blocked image: {alt_hint}]`"));
                }
                rest = &after_mid[end + 1..];
                continue;
            }
        }
        out.push_str("![");
        rest = after_bang;
    }
    out.push_str(rest);
    (out, blocked)
}

#[derive(Clone, Debug)]
enum MdSegment {
    Prose(String),
    Fence { lang: String, body: String },
}

/// Split Deck Markdown into prose segments and embedded custom fences (`json-render`, `mermaid`,
/// `typst`, `model3d`, `scene3d`).
fn split_deck_markdown_fences(src: &str) -> Vec<MdSegment> {
    let mut segments = Vec::new();
    let mut prose_buf = String::new();
    let mut active: Option<(char, usize, String, String)> = None;

    for line in src.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some((f_ch, f_len, lang, mut body)) = active.take() {
            let close_count = trimmed.chars().take_while(|&c| c == f_ch).count();
            if close_count >= f_len && trimmed[close_count..].trim().is_empty() {
                segments.push(MdSegment::Fence { lang, body });
            } else {
                body.push_str(line);
                active = Some((f_ch, f_len, lang, body));
            }
            continue;
        }

        let first = trimmed.chars().next();
        if matches!(first, Some('`' | '~')) {
            let f_ch = first.unwrap();
            let f_len = trimmed.chars().take_while(|&c| c == f_ch).count();
            if f_len >= 3 {
                let info = trimmed[f_len..].trim();
                let lang = info
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                if matches!(
                    lang.as_str(),
                    "json-render" | "mermaid" | "mmd" | "typst" | "typ" | "model3d" | "scene3d"
                ) {
                    if !prose_buf.trim().is_empty() {
                        segments.push(MdSegment::Prose(std::mem::take(&mut prose_buf)));
                    } else {
                        prose_buf.clear();
                    }
                    active = Some((f_ch, f_len, lang, String::new()));
                    continue;
                }
            }
        }
        prose_buf.push_str(line);
    }

    if let Some((_, _, lang, body)) = active {
        segments.push(MdSegment::Fence { lang, body });
    }
    if !prose_buf.trim().is_empty() {
        segments.push(MdSegment::Prose(prose_buf));
    }
    segments
}

/// Frozen seam (`CONTRACT.md`): render a `SectionKind::Note` Markdown section with live data
/// template interpolation, image policy enforcement, embedded fences, and Frontpage chips.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El {
    let t = tok(cx);
    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    let session_id = detail
        .map(|d| d.runtime.session_id.clone())
        .unwrap_or_default();

    let raw_data = entry.and_then(|e| {
        e.live_data
            .as_ref()
            .or_else(|| e.detail.as_ref().and_then(|d| d.live_frame.as_ref()).map(|f| &f.data))
            .or_else(|| e.detail.as_ref().and_then(|d| d.last_snapshot.as_ref()).map(|sn| &sn.data))
    });
    let section_frame = raw_data.and_then(|root| {
        if let Some(dk) = section.data_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            lookup_path(root, dk)
        } else {
            Some(root)
        }
    });

    let interpolated = interpolate_deck_markdown(&section.content, section_frame.or(raw_data));
    let (safe_md, blocked_imgs) = sanitize_markdown_images(&interpolated);
    let fp_meta = extract_frontpage_meta_from_data(raw_data);
    let fp_links = extract_frontpage_links(&safe_md);
    let segments = split_deck_markdown_fences(&safe_md);
    let deck_ctx = build_deck_interact_ctx(s, deck_id);

    let mut root = col()
        .key(format!("deck/md/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    if segments.is_empty() {
        root = root.child(
            text("Empty note section.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    }

    for (idx, seg) in segments.into_iter().enumerate() {
        match seg {
            MdSegment::Prose(prose) => {
                let md_key = format!("deck/md-prose/{deck_id}/{}/{idx}", section.id);
                let dk_link = deck_id.to_owned();
                let rendered = Markdown::new(&prose)
                    .key(md_key)
                    .streaming(false)
                    .selectable(true)
                    .scroll_wide(true)
                    .wrap_anywhere(true)
                    .on_link_key("deck-md-href")
                    .on_link_tx::<State>(move |st, href, tx| {
                        handle_deck_markdown_link(st, &dk_link, href, tx);
                    })
                    .build(&kit(cx));
                root = root.child(rendered);
            }
            MdSegment::Fence { lang, body } => {
                let fkey = format!("deck/md-fence/{deck_id}/{}/{idx}", section.id);
                let fence_el = match lang.as_str() {
                    "json-render" => {
                        let fctx = surface::FenceCtx {
                            streaming: false,
                            session_id: session_id.clone(),
                            bare: true,
                            deck: Some(deck_ctx.clone()),
                        };
                        surface::view_json_render_fence_with_ctx(s, cx, &fkey, &body, &fctx)
                    }
                    "mermaid" | "mmd" => mermaid_card::view(s, cx, &fkey, &body, &session_id),
                    "typst" | "typ" => typst_card::view(s, cx, &fkey, &body, &session_id),
                    "model3d" | "scene3d" => {
                        model3d_card::view_fence(s, cx, &fkey, &body, false, true, None, &session_id)
                    }
                    _ => el().key(fkey),
                };
                root = root.child(fence_el);
            }
        }
    }

    if blocked_imgs > 0 {
        root = root.child(
            crate::deck::openui_library::view_blocked_image_notice(
                cx,
                &format!("deck/md-blocked-img/{deck_id}/{}", section.id),
                blocked_imgs,
            ),
        );
    }

    // Interactive Frontpage source & ask chips for any `theuth://frontpage/...` references.
    if !fp_links.is_empty() {
        let mut chip_bar = row()
            .key(format!("deck/md-fp-chips/{deck_id}/{}", section.id))
            .w_full()
            .min_w(0.0)
            .wrap()
            .items_center()
            .gap(6.0)
            .pt(2.0);
        for (i, link) in fp_links.iter().enumerate() {
            let chip_key = format!("deck/md-fp/{deck_id}/{}/{i}", section.id);
            if link.is_ask {
                chip_bar = chip_bar.child(view_frontpage_ask_chip(cx, &chip_key, link));
            } else {
                let item_meta = fp_meta.items_by_ref.get(&link.fp_ref);
                chip_bar =
                    chip_bar.child(view_frontpage_source_chip(s, cx, &chip_key, link, item_meta));
            }
        }
        root = root.child(chip_bar);
    }

    root
}

fn handle_deck_markdown_link(s: &mut State, _deck_id: &str, href: &str, tx: &mut Tx) {
    let trimmed = href.trim();
    if let Some((fp_ref, is_ask)) = parse_frontpage_href(trimmed) {
        if is_ask {
            ask_about_frontpage_ref(s, &fp_ref, tx);
            return;
        }
        // Look up item/story and open original link if available, otherwise ask about it.
        let r_clone = fp_ref.clone();
        s.rpc
            .call::<methods::FrontpageGet>((fp_ref,), move |st, res, tx2| {
                if let Ok(FrontpageGetResult::Item { link, .. }) = res
                    && is_safe_deck_external_url(&link)
                {
                    let _ = tx2.open_url(&link);
                    return;
                }
                ask_about_frontpage_ref(st, &r_clone, tx2);
            });
        return;
    }
    if trimmed.to_ascii_lowercase().starts_with("theuth://") {
        citations::open_theuth_href(s, trimmed, tx);
    } else if is_safe_deck_external_url(trimmed) {
        let _ = tx.open_url(trimmed);
    }
}

/// Interactive `Ask about this` chip for Frontpage story/item references.
fn view_frontpage_ask_chip(cx: &Cx<State>, key: &str, link: &ParsedFrontpageLink) -> El {
    let t = tok(cx);
    let fp_ref = link.fp_ref.clone();
    row()
        .key(key)
        .items_center()
        .gap(4.0)
        .px(8.0).py(3.0)
        .radius(999.0)
        .fill(t.muted.alpha(0.45))
        .hover_fill(t.accent)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .label(format!("Ask about {}", link.label))
        .on_press(move |st: &mut State, tx: &mut Tx| {
            ask_about_frontpage_ref(st, &fp_ref, tx);
        })
        .child(icons::render(&icons::raw::MESSAGE_SQUARE, 11.0, t.fg_accent))
        .child(
            text(if link.label == link.fp_ref {
                "Ask about this".to_owned()
            } else {
                link.label.clone()
            })
            .font(text_px(11.0, 14.0, weight::MEDIUM))
            .color(t.fg_primary),
        )
}

/// Interactive Frontpage source badge chip with chart-1..6 glyph, optional `summary_only` lock,
/// and dropdown actions (`Open original`, `Ask about this item`, `Copy link`).
fn view_frontpage_source_chip(
    s: &State,
    cx: &Cx<State>,
    key: &str,
    link: &ParsedFrontpageLink,
    meta: Option<&FrontpageItemMeta>,
) -> El {
    let t = tok(cx);
    let label = meta
        .map(|m| m.source_name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or(link.label.as_str());
    let (glyph_color, glyph_initial) = source_glyph_style(t, label);
    let summary_only = meta.is_some_and(|m| m.summary_only);
    let original_url = meta
        .map(|m| m.link.clone())
        .filter(|u| is_safe_deck_external_url(u));

    let menu_key = format!("{key}/menu");
    let open = s.ui.is_open(&menu_key);

    let mut trigger = row()
        .key(format!("{key}/trigger"))
        .items_center()
        .gap(5.0)
        .px(7.0).py(2.5)
        .radius(999.0)
        .fill(t.bg_layer_2.alpha(0.75))
        .hover_fill(t.accent)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .child(
            el()
                .w(14.0)
                .h(14.0)
                .radius(999.0)
                .fill(glyph_color.alpha(0.2))
                .border(1.0, glyph_color.alpha(0.5))
                .items_center()
                .justify_center()
                .child(
                    text(glyph_initial)
                        .font(text_px(9.0, 10.0, weight::BOLD))
                        .color(glyph_color),
                ),
        )
        .child(
            text(label.to_owned())
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_primary),
        );

    if summary_only {
        trigger = trigger.child(icons::render(&icons::raw::LOCK, 10.0, t.muted_foreground));
    }

    let mut entries: Vec<DropdownEntry> = Vec::new();
    if let Some(url) = original_url {
        let u_open = url.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "open-original",
                "Open original",
                DropdownMenuItemProps::default()
                    .icon(icons::render(&icons::raw::EXTERNAL_LINK, 13.0, t.fg_secondary)),
                move |_st, tx| {
                    let _ = tx.open_url(&u_open);
                },
            )
            .into(),
        );
    }

    let ref_ask = link.fp_ref.clone();
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "ask-item",
            "Ask about this item",
            DropdownMenuItemProps::default()
                .icon(icons::render(&icons::raw::MESSAGE_SQUARE, 13.0, t.fg_secondary)),
            move |st, tx| {
                ask_about_frontpage_ref(st, &ref_ask, tx);
            },
        )
        .into(),
    );

    let copy_href = link.href.clone();
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "copy-link",
            "Copy link",
            DropdownMenuItemProps::default()
                .icon(icons::render(&icons::raw::COPY, 13.0, t.fg_secondary)),
            move |_st, tx| {
                tx.copy(copy_href.clone());
            },
        )
        .into(),
    );

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .min_width(168.0),
    )
}

/// Enrich a Frontpage ref via `FrontpageGet` and navigate to `Route::NewChat` with a rich prompt
/// seeded into the composer so the user can immediately discuss the story or item.
fn ask_about_frontpage_ref(s: &mut State, fp_ref: &str, tx: &mut Tx) {
    let ref_owned = fp_ref.to_owned();
    s.rpc
        .call::<methods::FrontpageGet>((ref_owned.clone(),), move |st, res, tx2| {
            let prompt = match res {
                Ok(FrontpageGetResult::Story {
                    headline,
                    dek,
                    r#ref: fp_ref,
                    ..
                }) => {
                    let dek_line = dek
                        .as_deref()
                        .filter(|d| !d.trim().is_empty())
                        .map(|d| format!("\n> {d}"))
                        .unwrap_or_default();
                    format!(
                        "Tell me more about this Frontpage story ({fp_ref}):\n**{headline}**{dek_line}"
                    )
                }
                Ok(FrontpageGetResult::Item {
                    title,
                    link,
                    summary,
                    r#ref: fp_ref,
                    ..
                }) => {
                    let sum = if summary.trim().is_empty() {
                        String::new()
                    } else {
                        format!("\n> {}", summary.trim())
                    };
                    format!(
                        "Tell me more about this Frontpage item ({fp_ref}):\n**{title}** ({link}){sum}"
                    )
                }
                _ => format!("Tell me more about `theuth://frontpage/{ref_owned}`."),
            };
            let caret = prompt.len();
            st.composer.editor.replace_text(prompt);
            st.composer.editor.set_caret(caret);
            crate::app::navigate(st, Route::NewChat, tx2);
        });
    let _ = tx;
}
