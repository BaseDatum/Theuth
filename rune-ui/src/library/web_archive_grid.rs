//! Web Archives thumbnail card grid (`type:archive` default Grid layout).
//!
//! Ports `crates/desktop/ui/src/components/library/WebArchiveGrid.tsx`.
//!
//! Owned by lane `library-ui`.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, El, ImageLimits, LoopSpec, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row,
    spacer, text,
};

use crate::app::State;
use crate::bg;
use crate::icons;
use crate::library::filter;
use crate::library::omnibox;
use crate::library::router::{self, ViewHost};
use crate::library::sources_registry::{
    self, LibraryItemType, LibraryRow, RowAction, RowStatusTone,
};
use crate::panes::DropEdge;
use crate::theme::{Tok, text_px, text_xs, tok, weight};
use crate::ui::shadow_xs;

#[derive(Clone, Default)]
struct ThumbEntry {
    fingerprint: usize,
    decoding: bool,
    pixels: Option<Pixels>,
    failed: bool,
}

fn thumb_cache() -> &'static Mutex<BTreeMap<String, ThumbEntry>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, ThumbEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn b64_fingerprint(b64: &str) -> usize {
    let mut h: usize = b64.len();
    for b in b64.bytes().take(64) {
        h = h.wrapping_mul(31).wrapping_add(b as usize);
    }
    for b in b64.bytes().rev().take(32) {
        h = h.wrapping_mul(31).wrapping_add(b as usize);
    }
    h
}

fn decode_b64_bytes(input: &str) -> Vec<u8> {
    let trimmed = input
        .split_once(',')
        .map(|(_, rest)| rest)
        .unwrap_or(input);
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in trimmed.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => continue,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    out
}

/// Look up or kick off off-thread decoding for a row's base64 thumbnail.
fn resolve_thumb_pixels(row_id: &str, b64: &str) -> Option<Pixels> {
    if b64.is_empty() {
        return None;
    }
    let fp = b64_fingerprint(b64);
    let mut need_spawn = false;
    let cached = if let Ok(mut map) = thumb_cache().lock() {
        let entry = map.entry(row_id.to_owned()).or_default();
        if entry.fingerprint != fp {
            entry.fingerprint = fp;
            entry.decoding = false;
            entry.pixels = None;
            entry.failed = false;
        }
        if let Some(px) = &entry.pixels {
            Some(px.clone())
        } else {
            if !entry.decoding && !entry.failed {
                entry.decoding = true;
                need_spawn = true;
            }
            None
        }
    } else {
        None
    };

    if need_spawn {
        let id_key = row_id.to_owned();
        let raw_b64 = b64.to_owned();
        bg::spawn_then(
            "library-archive-thumb",
            move || {
                let bytes = decode_b64_bytes(&raw_b64);
                rune::raster_rgba_contain(&bytes, 640, 360, ImageLimits::new()).ok()
            },
            move |_s, decoded, tx| {
                if let Ok(mut map) = thumb_cache().lock() {
                    let entry = map.entry(id_key).or_default();
                    if entry.fingerprint == fp {
                        entry.decoding = false;
                        if let Some((w, h, rgba)) = decoded {
                            entry.pixels = Some(Pixels::from_rgba(w, h, rgba));
                            entry.failed = false;
                        } else {
                            entry.failed = true;
                        }
                    }
                }
                tx.instant();
            },
        );
    }

    cached
}

/// Deterministic site badge color (`siteBadgeColor` in `WebArchiveGrid.tsx`).
fn site_badge_color(site: &str, t: &Tok) -> Color {
    let mut hash: u32 = 0;
    for b in site.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(b as u32);
    }
    let palette = [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.chart_6,
    ];
    palette[(hash as usize) % palette.len()]
}

fn site_initial(site: &str) -> String {
    let clean = site.trim().trim_start_matches("www.");
    clean
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "W".to_owned())
}

fn dispatch_archive_action(s: &mut State, row: &LibraryRow, action: RowAction, host: &ViewHost, tx: &mut Tx) {
    if let Some(src) = sources_registry::all_sources()
        .iter()
        .find(|src| src.item_type() == LibraryItemType::Archive)
    {
        src.execute_action(s, row, action, tx);
        return;
    }
    if matches!(action, RowAction::Open) && !row.route_path.is_empty() {
        router::navigate_in_host(s, host, &row.route_path, tx);
    }
}

fn render_wireframe_preview(accent: Color, t: &Tok) -> El {
    el().w_full()
        .h_full()
        .fill(t.bg_layer_2)
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .fill(accent.alpha(0.08))
                .inert(),
        )
        .child(
            col()
                .w_full()
                .h_full()
                .padding(12.0)
                .gap(8.0)
                .child(
                    // Mini browser header bar
                    row()
                        .w_full()
                        .items_center()
                        .gap(4.0)
                        .child(el().w(6.0).h(6.0).radius(999.0).fill(accent.alpha(0.45)))
                        .child(el().w(6.0).h(6.0).radius(999.0).fill(t.border_strong.alpha(0.6)))
                        .child(el().w(6.0).h(6.0).radius(999.0).fill(t.border_strong.alpha(0.4)))
                        .child(
                            el().grow(1.0)
                                .h(6.0)
                                .ml(6.0)
                                .radius(3.0)
                                .fill(t.border_subtle),
                        ),
                )
                .child(
                    // Simulated headline
                    el().w(140.0)
                        .max_w(180.0)
                        .h(10.0)
                        .radius(3.0)
                        .fill(accent.alpha(0.28)),
                )
                .child(
                    // Simulated text lines
                    col()
                        .w_full()
                        .gap(5.0)
                        .child(el().w_full().h(5.0).radius(2.5).fill(t.border_default.alpha(0.55)))
                        .child(el().w_full().h(5.0).radius(2.5).fill(t.border_default.alpha(0.42)))
                        .child(el().w(160.0).h(5.0).radius(2.5).fill(t.border_default.alpha(0.32))),
                ),
        )
}

fn render_status_badge(row: &LibraryRow, t: &Tok) -> Option<El> {
    let raw_status = row
        .status_label
        .as_deref()
        .or_else(|| row.tile_props.get("status").and_then(|v| v.as_str()))?;
    if raw_status.is_empty() {
        return None;
    }

    let lower = raw_status.to_ascii_lowercase();
    let is_capturing = lower.contains("captur") || matches!(row.status_tone, Some(RowStatusTone::Active));
    let (bg, border_c, fg) = if is_capturing {
        (
            t.status_info_bg,
            t.status_info_border,
            t.status_info_fg,
        )
    } else if lower.contains("fail") || matches!(row.status_tone, Some(RowStatusTone::Error)) {
        (
            t.status_danger_bg,
            t.status_danger_border,
            t.status_danger_fg,
        )
    } else if lower.contains("auth")
        || lower.contains("sign")
        || lower.contains("partial")
        || matches!(row.status_tone, Some(RowStatusTone::Warn))
    {
        (
            t.status_warning_bg,
            t.status_warning_border,
            t.status_warning_fg,
        )
    } else {
        (
            t.bg_page.alpha(0.88),
            t.border_default,
            t.fg_secondary,
        )
    };

    let display = if lower == "needs_auth" {
        "needs sign-in"
    } else {
        raw_status
    };

    let mut pill = rune::row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border_c);

    if is_capturing {
        pill = pill.child(
            icons::loader_2(10.0, fg)
                .looping(LoopSpec::rotation(1.0).essential(true))
                .shrink_by(0.0),
        );
    }

    pill = pill.child(
        text(display)
            .font(text_px(10.0, 13.0, weight::MEDIUM))
            .color(fg),
    );

    Some(pill)
}

fn format_chip(label: &'static str, failed: bool, t: &Tok) -> El {
    let mut lbl = text(label)
        .font(text_px(10.0, 13.0, weight::MEDIUM))
        .color(if failed {
            t.fg_tertiary.alpha(0.7)
        } else {
            t.fg_secondary
        });
    if failed {
        lbl = lbl.strike(0, label.len(), None);
    }
    el().px(5.0)
        .py(1.0)
        .radius(4.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(lbl)
}

fn render_format_chips(row: &LibraryRow, t: &Tok) -> Vec<El> {
    let mut chips = Vec::new();
    if let Some(obj) = row.tile_props.get("formats").and_then(|v| v.as_object()) {
        let specs = [
            ("page", "HTML"),
            ("reader", "Reader"),
            ("shot", "PNG"),
            ("pdf", "PDF"),
        ];
        for (key, label) in specs {
            if let Some(val) = obj.get(key) {
                let status = val.as_str().unwrap_or("");
                let present = val.as_bool().unwrap_or(!status.is_empty() && status != "missing");
                if present {
                    let failed = status.eq_ignore_ascii_case("failed");
                    chips.push(format_chip(label, failed, t));
                }
            }
        }
    }
    if chips.is_empty() {
        if let Some(meta) = &row.meta {
            let lower = meta.to_ascii_lowercase();
            if lower.contains("html") || lower.contains("page") {
                chips.push(format_chip("HTML", false, t));
            }
            if lower.contains("reader") {
                chips.push(format_chip("Reader", false, t));
            }
            if lower.contains("png") || lower.contains("shot") {
                chips.push(format_chip("PNG", false, t));
            }
            if lower.contains("pdf") {
                chips.push(format_chip("PDF", false, t));
            }
        }
    }
    chips
}

/// Frozen seam: render the responsive Web Archives thumbnail card grid.
pub fn view(s: &State, cx: &mut Cx<State>, rows: &[&LibraryRow], host: &ViewHost) -> El {
    let t = tok(cx);

    if rows.is_empty() {
        return col()
            .key("library/web-archive-grid-empty")
            .w_full()
            .grow(1.0)
            .center()
            .padding(32.0)
            .child(
                text("No web archives match the current filters.")
                    .font(text_px(13.0, 18.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let eff_w = if host.is_tiled() {
        (cx.window_width() * 0.55).max(320.0)
    } else {
        cx.window_width().max(320.0)
    };
    let cols = if eff_w >= 1400.0 {
        4
    } else if eff_w >= 960.0 {
        3
    } else if eff_w >= 600.0 {
        2
    } else {
        1
    };

    let now_ms = s.library.items.now_ms;

    let mut grid = el()
        .key("library/web-archive-grid-cells")
        .w_full()
        .min_w(0.0)
        .equal_columns(cols)
        .gap(12.0);

    for item in rows {
        let row_owned = (*item).clone();
        let site = item
            .site
            .as_deref()
            .or(item.subtitle.as_deref())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or("web");
        let accent = site_badge_color(site, t);
        let initial = site_initial(site);

        // Top 128px thumbnail / wireframe preview
        let thumb_content = item
            .thumbnail_b64
            .as_deref()
            .and_then(|b64| resolve_thumb_pixels(&item.id, b64))
            .map(|px| el().w_full().h_full().pixels_fit(&px, SurfaceFit::Fill))
            .unwrap_or_else(|| render_wireframe_preview(accent, t));

        let mut thumb_box = el()
            .w_full()
            .h(128.0)
            .shrink_by(0.0)
            .fill(t.bg_layer_2)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(thumb_content);

        // Bottom-left signed-in or paywall indicator
        let credentialed = item
            .tile_props
            .get("credentialed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let is_paywall = item
            .tile_props
            .get("why")
            .and_then(|v| v.as_str())
            .is_some_and(|w| w.eq_ignore_ascii_case("paywall"));

        if credentialed {
            thumb_box = thumb_box.child(
                row()
                    .pin(Some(8.0), None, None, Some(8.0))
                    .items_center()
                    .gap(4.0)
                    .px(6.0)
                    .py(2.0)
                    .radius(999.0)
                    .fill(t.bg_page.alpha(0.88))
                    .border(1.0, t.border_default)
                    .child(icons::lock(10.0, t.fg_secondary).shrink_by(0.0))
                    .child(
                        text("signed-in")
                            .font(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        } else if is_paywall {
            thumb_box = thumb_box.child(
                row()
                    .pin(Some(8.0), None, None, Some(8.0))
                    .items_center()
                    .px(6.0)
                    .py(2.0)
                    .radius(999.0)
                    .fill(t.status_warning_bg)
                    .border(1.0, t.status_warning_border)
                    .child(
                        text("paywall")
                            .font(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(t.status_warning_fg),
                    ),
            );
        }

        // Bottom-right status pill
        if let Some(status_pill) = render_status_badge(item, t) {
            thumb_box = thumb_box.child(status_pill.pin(None, None, Some(8.0), Some(8.0)));
        }

        // Top-right hover-revealed quick action strip (pure GPU group_opacity — zero on_hover state!)
        let row_split = row_owned.clone();
        let host_split = host.clone();
        let split_btn = el()
            .key(format!("lib-archive-split:{}", item.id))
            .w(24.0)
            .h(24.0)
            .center()
            .radius(6.0)
            .fill(t.bg_page.alpha(0.92))
            .hover_fill(t.bg_layer_2)
            .border(1.0, t.border_default)
            .box_shadow(shadow_xs())
            .cursor(Cursor::Pointer)
            .label("Open in split pane")
            .help("Open in split pane")
            .child(icons::panel_right(12.0, t.fg_primary))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                dispatch_archive_action(
                    s,
                    &row_split,
                    RowAction::OpenInPane(Some(DropEdge::Right)),
                    &host_split,
                    tx,
                );
            });

        let mut hover_actions = row()
            .pin(None, Some(8.0), Some(8.0), None)
            .items_center()
            .gap(4.0)
            .group_opacity(0.0, 1.0)
            .child(split_btn);

        if item.can_popout {
            let row_pop = row_owned.clone();
            let host_pop = host.clone();
            let pop_btn = el()
                .key(format!("lib-archive-pop:{}", item.id))
                .w(24.0)
                .h(24.0)
                .center()
                .radius(6.0)
                .fill(t.bg_page.alpha(0.92))
                .hover_fill(t.bg_layer_2)
                .border(1.0, t.border_default)
                .box_shadow(shadow_xs())
                .cursor(Cursor::Pointer)
                .label("Open in new window")
                .help("Open in new window")
                .child(icons::external_link(12.0, t.fg_primary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    dispatch_archive_action(s, &row_pop, RowAction::Popout, &host_pop, tx);
                });
            hover_actions = hover_actions.child(pop_btn);
        }

        if item.can_delete {
            let del_key = item.key.clone();
            let del_btn = el()
                .key(format!("lib-archive-del:{}", item.id))
                .w(24.0)
                .h(24.0)
                .center()
                .radius(6.0)
                .fill(t.bg_page.alpha(0.92))
                .hover_fill(t.status_danger_bg)
                .border(1.0, t.border_default)
                .box_shadow(shadow_xs())
                .cursor(Cursor::Pointer)
                .label("Delete archive")
                .help("Delete archive")
                .child(icons::trash_2(12.0, t.destructive))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.library.ui.delete_confirm_key = Some(del_key.clone());
                });
            hover_actions = hover_actions.child(del_btn);
        }

        thumb_box = thumb_box.child(hover_actions);

        // Card body: site monogram + domain + relative date
        let date_str = filter::format_relative_updated(item.updated_ms, now_ms);
        let meta_row = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .child(
                el().w(16.0)
                    .h(16.0)
                    .shrink_by(0.0)
                    .center()
                    .radius(4.0)
                    .fill(accent.alpha(0.18))
                    .child(
                        text(initial)
                            .font(text_px(10.0, 12.0, weight::SEMIBOLD))
                            .color(accent),
                    ),
            )
            .child(
                text(site)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .min_w(0.0),
            )
            .child(spacer())
            .child(
                text(date_str)
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .font_features([(*b"tnum", 1)])
                    .shrink_by(0.0),
            );

        let title_el = text(&item.title)
            .font(text_px(13.0, 18.0, weight::MEDIUM))
            .color(t.fg_primary)
            .group_color(t.fg_accent)
            .max_lines(2)
            .min_w(0.0);

        let mut body = col()
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .padding(12.0)
            .gap(6.0)
            .child(meta_row)
            .child(title_el);

        // Tags & Later badge
        let is_later = item
            .tile_props
            .get("later")
            .and_then(|v| v.as_bool())
            .unwrap_or_else(|| item.sub_type.as_deref() == Some("later"));
        let tags: Vec<String> = item
            .tile_props
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .take(4)
                    .collect()
            })
            .unwrap_or_default();

        if is_later || !tags.is_empty() {
            let mut tag_row = row().w_full().flex_wrap().items_center().gap(4.0);
            if is_later {
                tag_row = tag_row.child(
                    el().px(6.0)
                        .py(1.0)
                        .radius(999.0)
                        .fill(t.fg_accent.alpha(0.12))
                        .child(
                            text("Later")
                                .font(text_px(10.0, 13.0, weight::MEDIUM))
                                .color(t.fg_accent),
                        ),
                );
            }
            for tag in tags {
                let tag_filter = tag.clone();
                tag_row = tag_row.child(
                    el().px(6.0)
                        .py(1.0)
                        .radius(999.0)
                        .fill(t.bg_layer_2)
                        .hover_fill(t.bg_layer_3)
                        .cursor(Cursor::Pointer)
                        .child(
                            text(format!("#{tag}"))
                                .font(text_px(10.0, 13.0, weight::NORMAL))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |s: &mut State, _tx: &mut Tx| {
                            omnibox::set_draft(s, tag_filter.clone());
                        }),
                );
            }
            body = body.child(tag_row);
        }

        // Bottom format chips + offline/engine indicator
        let format_chips = render_format_chips(item, t);
        let offline_here = item
            .tile_props
            .get("offlineHere")
            .or_else(|| item.tile_props.get("offline_here"))
            .and_then(|v| v.as_bool());
        let engine = item
            .tile_props
            .get("engine")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_owned);

        if !format_chips.is_empty() || offline_here.is_some() || engine.is_some() {
            let mut footer = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(4.0)
                .pt(6.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

            for chip in format_chips {
                footer = footer.child(chip);
            }
            footer = footer.child(spacer());

            if offline_here == Some(true) {
                footer = footer.child(
                    text("● offline")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.status_success_fg)
                        .shrink_by(0.0),
                );
            } else if let Some(eng) = engine {
                footer = footer.child(
                    text(format!("◌ on {eng}"))
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .shrink_by(0.0),
                );
            }

            body = body.child(spacer()).child(footer);
        }

        let row_open = row_owned;
        let host_open = host.clone();
        let card = col()
            .key(format!("lib-archive-card:{}", item.id))
            .w_full()
            .min_w(0.0)
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_default)
            .hover_border(t.border_strong)
            .hover_group()
            .cursor(Cursor::Pointer)
            .label(format!("Open web archive {}", item.title))
            .child(thumb_box)
            .child(body)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                dispatch_archive_action(s, &row_open, RowAction::Open, &host_open, tx);
            });

        grid = grid.child(card);
    }

    col()
        .key("library/web-archive-grid")
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .scroll(ScrollSpec::default())
        .padding(16.0)
        .child(grid)
}
