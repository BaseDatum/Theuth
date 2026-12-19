//! 4-tier thread-local `GridRow` cache and row builder for `rune::grid`.
//!
//! Tier 0: `(snap_gen, snap_ptr, style_sig, visible_rows)` exact hit — clones the cached
//!         `Vec<Rc<GridRow>>` with zero row builds when nothing changed.
//! Tier 1: in-place `(row.id, row.content_hash)` match — reuses unchanged rows as-is.
//! Tier 2: O(1) uniform scroll-delta match — scrolling output (`cargo build`, `cat`, `less`)
//!         reuses shifted rows in O(1) and builds only newly visible rows.
//! Tier 3: lazy fallback lookup map for arbitrary non-uniform reorders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use ghostty_term::{CellFlags, RenderedCell, TerminalRow, TerminalSnapshot, UnderlineKind};
use rune::{Color, GridRow, LineCap, Shape, Span, TextStyle};

use super::draw::{draw_cell_art, draw_special_underline};
use super::metrics::CellMetrics;
use super::theme;

const MAX_CACHED_SURFACES: usize = 64;
const SCROLL_DELTA_WINDOW: usize = 16;

struct SlotRow {
    id: u128,
    hash: u64,
    row: Rc<GridRow>,
}

#[derive(Default)]
struct SurfaceRowCache {
    style_sig: u64,
    last_gen: u64,
    last_snap: Weak<TerminalSnapshot>,
    last_visible_rows: u16,
    slots: Vec<SlotRow>,
    scratch: Vec<SlotRow>,
    lookup: HashMap<(u128, u64), usize>,
    last_used_tick: u64,
}

#[derive(Default)]
struct RowCacheStore {
    tick: u64,
    surfaces: HashMap<String, SurfaceRowCache>,
}

thread_local! {
    static ROW_CACHE: RefCell<RowCacheStore> = RefCell::new(RowCacheStore::default());
}

/// Builds (or reuses from the 4-tier cache) `visible_rows` `GridRow`s for `snap`.
pub(crate) fn build_rows(
    key: &str,
    snap: &Arc<TerminalSnapshot>,
    snap_gen: u64,
    visible_rows: u16,
    metrics: &CellMetrics,
    scale: f32,
) -> Vec<Rc<GridRow>> {
    let slot_rows = usize::from(visible_rows.max(1));
    let style_sig = style_signature(metrics, scale);

    ROW_CACHE.with(|store_cell| {
        let mut store = store_cell.borrow_mut();
        store.tick = store.tick.wrapping_add(1);
        let tick = store.tick;

        if store.surfaces.len() >= MAX_CACHED_SURFACES && !store.surfaces.contains_key(key) {
            if let Some(oldest_key) = store
                .surfaces
                .iter()
                .min_by_key(|(_, v)| v.last_used_tick)
                .map(|(k, _)| k.clone())
            {
                store.surfaces.remove(&oldest_key);
            }
        }

        let cache = store.surfaces.entry(key.to_owned()).or_default();
        cache.last_used_tick = tick;

        if cache.style_sig != style_sig {
            cache.slots.clear();
            cache.last_gen = u64::MAX;
            cache.last_snap = Weak::new();
            cache.last_visible_rows = 0;
            cache.style_sig = style_sig;
        }

        // Tier 0: exact snapshot + generation + visible row count hit.
        if cache.last_gen == snap_gen
            && cache.last_visible_rows == visible_rows
            && cache.slots.len() == slot_rows
            && std::ptr::eq(cache.last_snap.as_ptr(), Arc::as_ptr(snap))
            && cache.last_snap.strong_count() > 0
        {
            return cache.slots.iter().map(|s| Rc::clone(&s.row)).collect();
        }

        let SurfaceRowCache {
            slots,
            scratch,
            lookup,
            ..
        } = cache;
        scratch.clear();
        if scratch.capacity() < slot_rows {
            scratch.reserve(slot_rows - scratch.capacity());
        }
        lookup.clear();
        let mut lookup_built = false;
        let mut scroll_delta: Option<isize> = None;

        let selection_color = theme::selection_color();
        let mut out = Vec::with_capacity(slot_rows);

        for idx in 0..slot_rows {
            let Some(row_data) = snap.screen_rows.get(idx) else {
                let empty = if let Some(prev) = slots.get(idx).filter(|s| s.id == 0 && s.hash == 0) {
                    Rc::clone(&prev.row)
                } else {
                    Rc::new(GridRow::new("", Vec::new(), metrics.style))
                };
                scratch.push(SlotRow {
                    id: 0,
                    hash: 0,
                    row: Rc::clone(&empty),
                });
                out.push(empty);
                continue;
            };

            let id = row_data.id;
            let hash = row_data.content_hash;

            // Tier 1: in-place hit.
            let hit_idx = if slots.get(idx).is_some_and(|s| s.id == id && s.hash == hash) {
                Some(idx)
            } else {
                // Tier 2: O(1) uniform scroll-delta hit.
                if scroll_delta.is_none() && !slots.is_empty() {
                    scroll_delta = find_scroll_delta(slots, idx, id, hash);
                }
                let shifted = scroll_delta
                    .and_then(|d| idx.checked_add_signed(d))
                    .filter(|&j| slots.get(j).is_some_and(|s| s.id == id && s.hash == hash));
                if shifted.is_some() {
                    shifted
                } else if !slots.is_empty() {
                    // Tier 3: lazy fallback map for non-uniform reorders.
                    if !lookup_built {
                        lookup.reserve(slots.len().saturating_sub(lookup.capacity()));
                        for (j, s) in slots.iter().enumerate() {
                            if s.id != 0 {
                                lookup.entry((s.id, s.hash)).or_insert(j);
                            }
                        }
                        lookup_built = true;
                    }
                    lookup.get(&(id, hash)).copied()
                } else {
                    None
                }
            };

            let rc = if let Some(j) = hit_idx {
                Rc::clone(&slots[j].row)
            } else {
                Rc::new(build_grid_row(
                    row_data,
                    selection_color,
                    metrics.cell_w,
                    metrics.cell_h,
                    scale,
                    metrics.style,
                ))
            };

            scratch.push(SlotRow {
                id,
                hash,
                row: Rc::clone(&rc),
            });
            out.push(rc);
        }

        std::mem::swap(slots, scratch);
        scratch.clear();
        lookup.clear();
        if lookup.capacity() > slot_rows.saturating_mul(2).max(16) {
            lookup.shrink_to(0);
        }
        cache.last_gen = snap_gen;
        cache.last_snap = Arc::downgrade(snap);
        cache.last_visible_rows = visible_rows;
        out
    })
}

fn find_scroll_delta(slots: &[SlotRow], idx: usize, id: u128, hash: u64) -> Option<isize> {
    if id == 0 {
        return None;
    }
    for step in 1..=SCROLL_DELTA_WINDOW {
        if let Some(j) = idx.checked_add(step)
            && slots.get(j).is_some_and(|s| s.id == id && s.hash == hash)
        {
            return Some(step as isize);
        }
        if let Some(j) = idx.checked_sub(step)
            && slots.get(j).is_some_and(|s| s.id == id && s.hash == hash)
        {
            return Some(-(step as isize));
        }
    }
    None
}

fn style_signature(metrics: &CellMetrics, scale: f32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut h, u64::from(metrics.cell_w.to_bits()));
    mix(&mut h, u64::from(metrics.cell_h.to_bits()));
    mix(&mut h, u64::from(metrics.style.size.to_bits()));
    mix(&mut h, u64::from(scale.to_bits()));
    mix(&mut h, rune::text::font_epoch());
    h
}

/// Converts one `TerminalRow` into a Rune `GridRow`:
/// - runs of narrow ASCII/Latin cells in a single shaped line with merged `Span`s
/// - wide CJK, emoji, multi-codepoint clusters, and non-Latin glyphs pinned via `GridRow::cell`
/// - cell background fills and selection highlights via `GridRow::fill`
/// - strikethrough, special underlines, and box-drawing/block/Braille/Powerline art via `GridRow::shape`
fn build_grid_row(
    row_data: &TerminalRow,
    selection_color: Color,
    cell_w: f32,
    cell_h: f32,
    scale: f32,
    base_style: TextStyle,
) -> GridRow {
    let mut shape = Shape::new();
    let mut line_text = String::with_capacity(row_data.cells.len());
    let mut line_spans: Vec<Span> = Vec::new();
    let mut pinned: Vec<(u16, u16, String, TextStyle, Color)> = Vec::new();

    for (idx, cell) in row_data.cells.iter().enumerate() {
        let col_idx = idx as u16;
        if cell.flags.contains(CellFlags::WIDE_SPACER_TAIL)
            || cell.flags.contains(CellFlags::INVISIBLE)
        {
            line_text.push(' ');
            continue;
        }

        let fg = cell_fg_color(cell);

        if cell.flags.contains(CellFlags::STRIKETHROUGH) {
            let x0 = f32::from(col_idx) * cell_w;
            let x1 = x0 + f32::from(cell.width.max(1)) * cell_w;
            let ym = (cell_h * 0.52).round();
            shape = shape.line([x0, ym], [x1, ym], 1.0, LineCap::Butt, fg);
        }

        if cell.flags.contains(CellFlags::OVERLINE) {
            let x0 = f32::from(col_idx) * cell_w;
            let x1 = x0 + f32::from(cell.width.max(1)) * cell_w;
            shape = shape.line([x0, 0.5], [x1, 0.5], 1.0, LineCap::Butt, fg);
        }

        if !matches!(cell.underline, UnderlineKind::None | UnderlineKind::Single) {
            let ul_c = cell.underline_color.map_or(fg, |c| c.to_rune());
            shape = draw_special_underline(
                shape,
                cell.underline,
                f32::from(col_idx) * cell_w,
                f32::from(cell.width.max(1)) * cell_w,
                cell_h,
                ul_c,
            );
        }

        let single = cell.grapheme.single_char();
        if let Some(ch) = single
            && draw_cell_art(
                &mut shape,
                ch,
                f32::from(col_idx) * cell_w,
                cell_w,
                cell_h,
                scale,
                fg,
            )
        {
            line_text.push(' ');
            continue;
        }

        // Pin wide glyphs, emoji, multi-codepoint graphemes, and non-Latin fallback glyphs to
        // their exact grid column so fallback font advances cannot shift subsequent columns.
        if cell.width != 1 || !is_grid_safe_monospaced(single) {
            line_text.push(' ');
            if !cell.grapheme.is_empty() && single != Some(' ') {
                let mut cell_style = base_style;
                if cell.flags.contains(CellFlags::BOLD) {
                    cell_style.weight = 700.0;
                }
                if cell.flags.contains(CellFlags::ITALIC) {
                    cell_style.italic = true;
                }
                pinned.push((
                    col_idx,
                    u16::from(cell.width.max(1)),
                    row_data.cell_string(cell),
                    cell_style,
                    fg,
                ));
            }
            continue;
        }

        let byte_start = line_text.len();
        if let Some(ch) = single {
            line_text.push(ch);
        } else {
            line_text.push(' ');
        }
        let byte_end = line_text.len();

        let weight = cell.flags.contains(CellFlags::BOLD).then_some(700.0);
        let italic = cell.flags.contains(CellFlags::ITALIC);
        let underline = (cell.underline == UnderlineKind::Single)
            .then(|| cell.underline_color.map_or(fg, |c| c.to_rune()));

        if let Some(last) = line_spans.last_mut()
            && last.end as usize == byte_start
            && last.color == Some(fg)
            && last.weight == weight
            && last.italic == italic
            && last.underline == underline
        {
            last.end = byte_end as u32;
        } else {
            let mut sp = Span::new(byte_start, byte_end).color(fg);
            sp.weight = weight;
            sp.italic = italic;
            sp.underline = underline;
            line_spans.push(sp);
        }
    }

    let trimmed_len = line_text.trim_end_matches(' ').len();
    line_text.truncate(trimmed_len);
    line_spans.retain_mut(|sp| {
        if sp.start as usize >= trimmed_len {
            return false;
        }
        sp.end = sp.end.min(trimmed_len as u32);
        sp.end > sp.start
    });

    let mut row = GridRow::new(line_text, line_spans, base_style).wraps(row_data.wrapped);
    for span in &row_data.bg_spans {
        if let Some(bg) = span.color {
            row = row.fill(span.start_col, span.end_col, bg.to_rune());
        }
        if span.selected {
            row = row.fill(span.start_col, span.end_col, selection_color);
        }
    }
    for (col, width, text, style, fg) in pinned {
        row = row.cell(col, width, text, style, fg);
    }
    row.shape(shape)
}

#[inline]
fn cell_fg_color(cell: &RenderedCell) -> Color {
    let c = cell.fg.to_rune();
    if cell.flags.contains(CellFlags::FAINT) {
        c.alpha(0.55)
    } else {
        c
    }
}

#[inline]
fn is_grid_safe_monospaced(single: Option<char>) -> bool {
    let Some(ch) = single else { return false };
    ch.is_ascii_graphic() || ch == ' ' || ('\u{00A0}'..='\u{024F}').contains(&ch)
}
