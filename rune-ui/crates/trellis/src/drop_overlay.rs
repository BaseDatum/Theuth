//! Drop-zone overlays (`source-slot`, `drop-slot`, `"Add as tab"` pill badge, lifted panel
//! preview, free-navigation `marquee`, `marquee-target`, and `snap-preview`) mirroring
//! `@danfessler/trellis` `style.css` + `workspace.ts` + `navigation.ts` 1:1.
//! Owned by lane `trellis-dnd`.

use rune::{Color, Cx, El, Shadow, TextStyle, col, el, text};

use crate::dnd::{DROP_SLOT, SOURCE_SLOT};
use crate::model::{Rect, ViewRenderer};
use crate::motion::to_rune_slot_fade_anim;
use crate::navigation::FreeDragMode;
use crate::style::ThemeTokens;
use crate::workspace::{Workspace, WorkspaceAccess};

// ---------------------------------------------------------------------------
// Exact `@danfessler/trellis` 0.3.0 `style.css` & `workspace.ts` constants
// ---------------------------------------------------------------------------

/// Minimum screen width/height (px) before `source-slot` or `drop-slot` becomes visible
/// (`workspace.ts:4138`: `r.w > 8 && r.h > 8`).
const SLOT_MIN_VISIBLE_PX: f64 = 8.0;

/// Minimum screen width/height (px) for rendering the lifted panel (`workspace.ts:3911`).
const LIFTED_MIN_VISIBLE_PX: f64 = 2.0;

/// Alpha scale for `color-mix(in srgb, var(--trellis-slot) 70%, transparent)` (`style.css:751`).
const DROP_SLOT_TAB_ALPHA_SCALE: f32 = 0.70;

/// Inset ring / forced-colors border width on `drop-slot` (`style.css:752, 943`).
const DROP_SLOT_RING_PX: f32 = 2.0;

/// Font weight for `[data-trellis-part="drop-label"]` (`style.css:756`).
const DROP_LABEL_WEIGHT: f32 = 550.0;

/// Horizontal padding inside `drop-slot` to keep centered drop labels inside bounds.
const DROP_SLOT_LABEL_PAD_X: f32 = 8.0;

/// Marquee selection rectangle corner radius (`style.css:807`).
const MARQUEE_RADIUS: f32 = 4.0;

/// Marquee fill alpha scale for `color-mix(in srgb, var(--trellis-accent) 12%, transparent)`
/// (`style.css:806`).
const MARQUEE_FILL_ALPHA_SCALE: f32 = 0.12;

/// Focus-target (`marquee-target` / `snap-preview`) frame styling (`style.css:767-797`).
const FOCUS_FRAME_BORDER_PX: f32 = 2.0;
fn focus_frame_border_color() -> Color { Color::srgba_u8(255, 255, 255, 153) } // rgba(255,255,255,0.6)
fn focus_frame_shadow_color() -> Color { Color::srgba_u8(0, 0, 0, 33) } // rgba(0,0,0,0.13)
const FOCUS_FRAME_RADIUS_EXTRA: f32 = 3.0; // calc(var(--trellis-radius) + 3px)

const FOCUS_PILL_TOP_PX: f32 = 12.0;
const FOCUS_PILL_PAD_X: f32 = 11.0;
const FOCUS_PILL_PAD_Y: f32 = 7.0;
const FOCUS_PILL_RADIUS: f32 = 20.0;
fn focus_pill_bg() -> Color { Color::srgba_u8(40, 44, 40, 191) } // rgba(40,44,40,0.75)
const FOCUS_PILL_BLUR_SIGMA: f32 = 8.0; // CSS backdrop-filter: blur(16px) ≈ 2σ
const FOCUS_PILL_FONT_SIZE: f32 = 10.0;
const FOCUS_PILL_TRACKING: f32 = 0.2;

const DEFAULT_MARQUEE_LABEL: &str = "Release to focus · Esc to cancel";
const SNAP_PREVIEW_LABEL: &str = "Release to focus";

/// Resolve the screen-space rect for a synthetic drag slot (`SOURCE_SLOT` or `DROP_SLOT`)
/// using the same `tween.apply(id, panel_screen(world))` pipeline as `workspace.ts:4136`.
fn slot_screen_rect(ws: &Workspace, slot_id: &str) -> Option<Rect> {
    let world = ws.dragger.layout_targets()?.get(slot_id).copied()?;
    Some(ws.tween.apply(slot_id, ws.panel_screen(world)))
}

/// Render `source-slot` (collapsed origin placeholder at z=5) when visible (`r.w > 8 && r.h > 8`).
pub fn view_source_slot(ws: &Workspace, tokens: &ThemeTokens) -> Option<El> {
    let r = slot_screen_rect(ws, SOURCE_SLOT)?;
    if r.w <= SLOT_MIN_VISIBLE_PX || r.h <= SLOT_MIN_VISIBLE_PX {
        return None;
    }

    Some(
        el().key("trellis/source-slot")
            .absolute(r.x as f32, r.y as f32)
            .size(r.w as f32, r.h as f32)
            .radius(tokens.radius)
            .fill(Color::TRANSPARENT)
            .inert()
            .a11y_hidden(),
    )
}

/// Render `drop-slot` (solid split preview or `data-kind="tab"` 2 px inset accent ring +
/// centered `"Add as tab"` label, 140 ms ease-out opacity fade).
pub fn view_drop_slot(ws: &Workspace, tokens: &ThemeTokens) -> Option<El> {
    let current = slot_screen_rect(ws, DROP_SLOT);
    let (r, visible) = match current {
        Some(rect) => {
            let vis = rect.w > SLOT_MIN_VISIBLE_PX && rect.h > SLOT_MIN_VISIBLE_PX;
            (rect, vis)
        }
        None => {
            // Keep the keyed slot mounted at opacity 0 while dragging (or if a previous slot
            // rect is still cached) so the 140 ms opacity fade-in/fade-out transitions cleanly.
            if !ws.dragger.active() && !ws.last_rects.contains_key(DROP_SLOT) {
                return None;
            }
            let fallback = ws
                .last_rects
                .get(DROP_SLOT)
                .copied()
                .unwrap_or(Rect::ZERO);
            (fallback, false)
        }
    };

    let label = ws.dragger.drop_label();
    let is_tab = !label.is_empty();

    let fill = if is_tab {
        tokens.slot.alpha(tokens.slot.a * DROP_SLOT_TAB_ALPHA_SCALE)
    } else {
        tokens.slot
    };

    let mut slot = el()
        .key("trellis/drop-slot")
        .absolute(r.x as f32, r.y as f32)
        .size(r.w.max(0.0) as f32, r.h.max(0.0) as f32)
        .radius(tokens.radius)
        .fill(fill)
        .center()
        .px(DROP_SLOT_LABEL_PAD_X)
        .opacity(if visible { 1.0 } else { 0.0 })
        .opacity_motion(to_rune_slot_fade_anim(ws.reduced_motion))
        .inert()
        .a11y_hidden();

    if tokens.forced_colors && visible {
        slot = slot.border(DROP_SLOT_RING_PX, tokens.accent);
    } else if is_tab {
        slot = slot.box_shadow(Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: DROP_SLOT_RING_PX,
            color: tokens.accent,
            inset: true,
        });
    }

    if is_tab {
        let max_label_w = (r.w as f32 - DROP_SLOT_LABEL_PAD_X * 2.0).max(0.0);
        slot = slot.child(
            text(label)
                .key("trellis/drop-label")
                .font(TextStyle::new(tokens.font_size, DROP_LABEL_WEIGHT))
                .color(tokens.text_muted)
                .max_w(max_label_w)
                .truncate(),
        );
    }

    Some(slot)
}

/// Render `source-slot` (collapsed origin ghost) and `drop-slot` (solid/dashed split preview or
/// `data-kind="tab"` 2 px accent ring + centered `"Add as tab"` pill, 140 ms opacity transition).
pub fn view_drop_slots(ws: &Workspace, tokens: &ThemeTokens) -> Vec<El> {
    let mut out = Vec::with_capacity(2);
    if let Some(source) = view_source_slot(ws, tokens) {
        out.push(source);
    }
    if let Some(drop) = view_drop_slot(ws, tokens) {
        out.push(drop);
    }
    out
}

/// Render the lifted panel following the pointer with `--trellis-shadow-lifted` and smooth
/// compacting toward `380×260`.
pub fn view_lifted_panel<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    tokens: &ThemeTokens,
) -> Option<El> {
    let ws = (access.get)(state);
    let session = ws.dragger.session.as_ref().filter(|s| s.active)?;
    let rect = session.floating_rect;
    if rect.w <= LIFTED_MIN_VISIBLE_PX || rect.h <= LIFTED_MIN_VISIBLE_PX {
        return None;
    }

    // Match `inView(r)` from `workspace.ts:3911` when viewport bounds are known.
    if ws.viewport.width > 0.0
        && ws.viewport.height > 0.0
        && (rect.x + rect.w <= 0.0
            || rect.y + rect.h <= 0.0
            || rect.x >= ws.viewport.width
            || rect.y >= ws.viewport.height)
    {
        return None;
    }

    let floating = session.from_float.is_some();
    Some(
        crate::panel::view_panel(
            state,
            cx,
            access,
            renderer,
            &session.lifted,
            rect,
            floating,
            true,
            false,
            1.0,
            tokens,
        )
        .inert(),
    )
}

/// Shared focus-target frame + frosted top pill badge used by both `marquee-target` and
/// `snap-preview` (`style.css:767-797`).
fn view_focus_target_frame(
    frame_key: &'static str,
    pill_key: &'static str,
    label_key: &'static str,
    rect: Rect,
    label: &str,
    tokens: &ThemeTokens,
) -> El {
    let max_pill_w = (rect.w as f32 - 16.0).max(0.0);
    let pill = el()
        .key(pill_key)
        .w_fit()
        .max_w(max_pill_w)
        .px(FOCUS_PILL_PAD_X)
        .py(FOCUS_PILL_PAD_Y)
        .radius(FOCUS_PILL_RADIUS)
        .fill(focus_pill_bg())
        .backdrop_blur(FOCUS_PILL_BLUR_SIGMA)
        .child(
            text(label)
                .key(label_key)
                .font(
                    TextStyle::new(FOCUS_PILL_FONT_SIZE, 400.0).tracking(FOCUS_PILL_TRACKING),
                )
                .color(Color::WHITE)
                .truncate(),
        );

    col()
        .key(frame_key)
        .absolute(rect.x as f32, rect.y as f32)
        .size(rect.w as f32, rect.h as f32)
        .items_center()
        .pt(FOCUS_PILL_TOP_PX)
        .radius(tokens.radius + FOCUS_FRAME_RADIUS_EXTRA)
        .border(FOCUS_FRAME_BORDER_PX, focus_frame_border_color())
        .box_shadow(Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 1.0,
            color: focus_frame_shadow_color(),
            inset: false,
        })
        .inert()
        .a11y_hidden()
        .child(pill)
}

/// Render free-navigation rectangle-zoom `marquee` + `marquee-target` candidate highlight badge
/// (`"Release to focus <title> · Esc to cancel"`).
pub fn view_marquee(ws: &Workspace, tokens: &ThemeTokens) -> Vec<El> {
    let Some(marquee) = ws.nav.marquee.as_ref() else {
        return Vec::new();
    };
    if marquee.mode != FreeDragMode::Rect {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(2);

    let mr = marquee.marquee_screen;
    if mr.w > 0.0 && mr.h > 0.0 {
        out.push(
            el().key("trellis/marquee")
                .absolute(mr.x as f32, mr.y as f32)
                .size(mr.w as f32, mr.h as f32)
                .radius(MARQUEE_RADIUS)
                .fill(tokens.accent.alpha(tokens.accent.a * MARQUEE_FILL_ALPHA_SCALE))
                .border(1.0, tokens.accent)
                .inert()
                .a11y_hidden(),
        );
    }

    if marquee.candidate_id.is_some() {
        if let Some(cr) = marquee.candidate_rect {
            if cr.w > 0.0 && cr.h > 0.0 {
                let label = if marquee.candidate_label.is_empty() {
                    DEFAULT_MARQUEE_LABEL
                } else {
                    marquee.candidate_label.as_str()
                };
                out.push(view_focus_target_frame(
                    "trellis/marquee-target",
                    "trellis/marquee-target/pill",
                    "trellis/marquee-target/label",
                    cr,
                    label,
                    tokens,
                ));
            }
        }
    }

    out
}

/// Render the free-navigation wheel-snap target preview (`"Release to focus"`).
pub fn view_snap_preview(ws: &Workspace, tokens: &ThemeTokens) -> Option<El> {
    let snap = ws.nav.snap_preview.as_ref()?;
    let r = snap.rect_screen;
    if r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }

    Some(view_focus_target_frame(
        "trellis/snap-preview",
        "trellis/snap-preview/pill",
        "trellis/snap-preview/label",
        r,
        SNAP_PREVIEW_LABEL,
        tokens,
    ))
}

/// Composite helper rendering all active drag & free-navigation overlays in upstream z-order:
/// `source-slot` (5) -> `drop-slot` (3000) -> lifted panel (3100) -> `marquee` (3400) ->
/// `marquee-target` / `snap-preview` (3500).
pub fn view_drag_overlay<S: 'static, R: ViewRenderer<S>>(
    state: &S,
    cx: &mut Cx<S>,
    access: WorkspaceAccess<S>,
    renderer: &R,
    tokens: &ThemeTokens,
) -> Vec<El> {
    let ws = (access.get)(state);
    let mut out = view_drop_slots(ws, tokens);
    if let Some(lifted) = view_lifted_panel(state, cx, access, renderer, tokens) {
        out.push(lifted);
    }
    let ws = (access.get)(state);
    out.extend(view_marquee(ws, tokens));
    if let Some(snap) = view_snap_preview(ws, tokens) {
        out.push(snap);
    }
    out
}
