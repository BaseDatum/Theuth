//! Keyboard, clipboard, mouse reporting, text selection, scrollback wheel, and scrollbar
//! interaction handlers for `term_view`.

use std::cell::RefCell;
use std::rc::Rc;

use ghostty_term::{
    GhosttyKey, GridPoint, KeyAction, KeyInput, MouseBtn, MouseInput, MouseKind, ScrollOp,
    SelectionOp,
};
use rune::{
    ClipboardContent, Drag, Key, KeyEvent, Mods, Phase, PointerButton, PointerEvent, Tx,
    WheelEvent,
};

use super::blink;
use super::theme::PAD;
use super::{DragState, MouseMode, TermInner, TermInput};

type InputCb<S> = Rc<dyn Fn(&mut S, TermInput, &mut Tx)>;

#[derive(Clone, Copy)]
pub(crate) struct GridGeom {
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols_cap: u16,
    pub rows_cap: u16,
    pub fill: bool,
}

impl GridGeom {
    /// Converts element-local `(x, y)` inside the padded terminal container into grid-local
    /// `(lx, ly)` points and clamped `(col, row)` cell indices.
    pub(crate) fn cell_at(self, x: f32, y: f32) -> (f32, f32, u16, u16) {
        let lx = (x - PAD).max(0.0);
        let ly = (y - PAD).max(0.0);
        let col = ((lx / self.cell_w).floor().max(0.0) as u16).min(self.cols_cap.saturating_sub(1));
        let row = ((ly / self.cell_h).floor().max(0.0) as u16).min(self.rows_cap.saturating_sub(1));
        (lx, ly, col, row)
    }

    /// Converts grid-local points `(lx, ly)` into the exact pixel units expected by
    /// `VtCore::encode_mouse` (matching `cb_size.cell_width` / `cell_height`).
    fn to_mouse_px(self, inner: &TermInner, lx: f32, ly: f32) -> (f32, f32) {
        let sx = inner.cell_w_px as f32 / self.cell_w.max(1.0);
        let sy = inner.cell_h_px as f32 / self.cell_h.max(1.0);
        (lx * sx, ly * sy)
    }
}

#[inline]
fn logo_held(m: Mods) -> bool {
    m.logo || (cfg!(target_os = "macos") && m.cmd)
}

/// Handles a keyboard event directed at the focused terminal.
///
/// Returns `true` when consumed by the terminal, `false` to let app-level shortcuts (e.g. `Cmd+K`,
/// `Cmd+W`, `Cmd+T`, `Cmd+Enter`) bubble up untouched.
pub(crate) fn handle_key<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    key_id: &str,
    ev: &KeyEvent,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) -> bool {
    let m = ev.mods;

    // 1. Copy: Cmd-C (macOS) or Ctrl+Shift+C (non-macOS) when text is selected.
    if is_copy_chord(ev) {
        let selected = inner_rc.borrow().vt.selected_text();
        if let Some(sel) = selected {
            tx.copy(sel);
            tx.live_only();
            return true;
        }
        // On macOS, Cmd-C with no selection should not send SIGINT; let it bubble or ignore.
        if cfg!(target_os = "macos") {
            return false;
        }
        // On non-macOS, Ctrl+Shift+C with no selection is consumed silently rather than SIGINT.
        tx.live_only();
        return true;
    }

    // 2. Paste: Cmd-V (macOS), Ctrl+Shift+V (non-macOS), or Shift+Insert.
    if is_paste_chord(ev) {
        let inner_clone = Rc::clone(inner_rc);
        let key_owned = key_id.to_owned();
        let cb = Rc::clone(on_input);
        tx.read_clipboard::<S>(move |s, content: &ClipboardContent, tx| {
            let text = content.text();
            if text.is_empty() {
                return;
            }
            let (bytes, view_changed) = {
                let mut inner = inner_clone.borrow_mut();
                let mut changed = false;
                if !inner.snap.scrollbar.at_bottom {
                    inner.vt.scroll(ScrollOp::Bottom);
                    changed = true;
                }
                if inner.vt.selected_text().is_some() {
                    inner.vt.select(SelectionOp::Clear);
                    changed = true;
                }
                if changed {
                    inner.refresh_snapshot();
                }
                (inner.vt.encode_paste(text), changed)
            };
            blink::on_activity(&key_owned, tx);
            if !bytes.is_empty() {
                cb(s, TermInput::Bytes(bytes), tx);
            } else if !view_changed {
                tx.live_only();
            }
        });
        tx.live_only();
        return true;
    }

    // 3. Select all: Cmd-A (macOS) or Ctrl+Shift+A (non-macOS).
    if is_select_all_chord(ev) {
        let mut inner = inner_rc.borrow_mut();
        inner.vt.select(SelectionOp::All);
        inner.refresh_snapshot();
        return true;
    }

    // 4. macOS editing keys matching `crates/desktop/ui/src/lib/terminal-keys.ts`:
    //    ⌥← (\x1bb), ⌥→ (\x1bf), ⌘← (\x01), ⌘→ (\x05), ⌘⌫ (\x15).
    if let Some(seq) = macos_editing_sequence(ev) {
        let _ = send_bytes_reset_view(state, inner_rc, key_id, seq.to_vec(), tx, on_input);
        return true;
    }

    // 5. Let all remaining macOS Cmd-* app shortcuts bubble (Cmd+K, Cmd+W, Cmd+T, Cmd+Enter, etc.).
    if cfg!(target_os = "macos") && m.cmd && !m.ctrl {
        return false;
    }

    // 6. Scrollback keyboard shortcuts: Shift+PageUp/PageDown/Home/End (when not in alt screen).
    if m.shift && !m.ctrl && !m.alt && !m.cmd {
        let alt_screen = inner_rc.borrow().snap.alt_screen;
        if !alt_screen {
            let scroll_op = match ev.key {
                Key::PageUp => {
                    let page = isize::from(inner_rc.borrow().rows.saturating_sub(1).max(1));
                    Some(ScrollOp::Delta(-page))
                }
                Key::PageDown => {
                    let page = isize::from(inner_rc.borrow().rows.saturating_sub(1).max(1));
                    Some(ScrollOp::Delta(page))
                }
                Key::Home => Some(ScrollOp::Top),
                Key::End => Some(ScrollOp::Bottom),
                _ => None,
            };
            if let Some(op) = scroll_op {
                let mut inner = inner_rc.borrow_mut();
                inner.vt.scroll(op);
                inner.refresh_snapshot();
                return true;
            }
        }

        // Shift+Arrows nudge an active text selection (when not in alt screen / mouse tracking).
        let nudge = match ev.key {
            Key::Left => Some((-1i16, 0i16)),
            Key::Right => Some((1, 0)),
            Key::Up => Some((0, -1)),
            Key::Down => Some((0, 1)),
            _ => None,
        };
        if let Some((dx, dy)) = nudge {
            let mut inner = inner_rc.borrow_mut();
            if !inner.snap.alt_screen
                && !inner.snap.mouse_tracking
                && inner.vt.selected_text().is_some()
            {
                inner.vt.select(SelectionOp::Nudge { dx, dy });
                inner.refresh_snapshot();
                return true;
            }
        }
    }

    // 7. Shift+Enter sends ESC+CR when Kitty keyboard flags are 0 (modern CLI multiline input).
    if matches!(ev.key, Key::Enter) && m.shift && !m.ctrl && !m.alt && !m.cmd {
        let kitty_flags = inner_rc.borrow().snap.kitty_keyboard_flags;
        if kitty_flags == 0 {
            let _ = send_bytes_reset_view(state, inner_rc, key_id, b"\x1b\r".to_vec(), tx, on_input);
            return true;
        }
    }

    // 8. Layout-composed characters (macOS Option+key or Windows/Linux AltGr).
    if let Some(composed) = layout_text(ev) {
        let _ = send_bytes_reset_view(
            state,
            inner_rc,
            key_id,
            composed.as_bytes().to_vec(),
            tx,
            on_input,
        );
        return true;
    }

    // 9. Standard Ghostty VT key encoding (handles DECCKM, Kitty keyboard protocol, Ctrl chords,
    //    Alt/Meta prefixes, arrows, F1..F12, Home/End/PgUp/PgDn/Insert/Delete/Tab/Esc/Backspace).
    let Some(ki) = map_key_event(ev) else {
        return false;
    };

    let bytes = inner_rc.borrow_mut().vt.encode_key(&ki);
    if bytes.is_empty() {
        return false;
    }
    let _ = send_bytes_reset_view(state, inner_rc, key_id, bytes, tx, on_input);
    true
}

fn send_bytes_reset_view<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    key_id: &str,
    bytes: Vec<u8>,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) -> bool {
    let view_changed = {
        let mut inner = inner_rc.borrow_mut();
        let mut changed = false;
        if !inner.snap.scrollbar.at_bottom {
            inner.vt.scroll(ScrollOp::Bottom);
            changed = true;
        }
        if inner.vt.selected_text().is_some() {
            inner.vt.select(SelectionOp::Clear);
            changed = true;
        }
        if changed {
            inner.refresh_snapshot();
        }
        changed
    };
    blink::on_activity(key_id, tx);
    on_input(state, TermInput::Bytes(bytes), tx);
    view_changed
}

/// Handles press/drag/release inside the terminal grid:
/// - Requests focus on press and notifies `TermInput::Focus(true)`.
/// - When VT mouse tracking is active (and Shift is not held to override), encodes mouse
///   press/drag/release via `VtCore::encode_mouse`.
/// - Otherwise performs single-click clear, double-click word select, triple-click line select,
///   Shift+click extend, drag range selection, and Alt+drag rectangular block selection.
pub(crate) fn handle_drag<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    key_id: &str,
    geom: GridGeom,
    was_focused: bool,
    d: &mut Drag,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) {
    tx.instant();
    let (lx, ly, col, row) = geom.cell_at(d.x, d.y);
    let mods = tx.mods();
    let button = tx.button();

    if matches!(d.phase, Phase::Down) {
        if !key_id.is_empty() {
            tx.focus(key_id, false);
        }
        blink::on_activity(key_id, tx);
        if !was_focused {
            on_input(state, TermInput::Focus(true), tx);
        }
    }

    let (mouse_tracking, mouse_mode) = {
        let inner = inner_rc.borrow();
        (inner.snap.mouse_tracking, inner.mouse_mode())
    };

    if mouse_tracking && !mods.shift {
        let kind = match d.phase {
            Phase::Down => MouseKind::Press,
            Phase::Move => {
                if !matches!(mouse_mode, MouseMode::ButtonEvent | MouseMode::AnyEvent) {
                    tx.live_only();
                    return;
                }
                MouseKind::Move
            }
            Phase::Up => MouseKind::Release,
        };
        let btn = match button {
            PointerButton::Primary => MouseBtn::Left,
            PointerButton::Middle => MouseBtn::Middle,
            PointerButton::Secondary => MouseBtn::Right,
            _ => MouseBtn::None,
        };
        if btn == MouseBtn::None && !matches!(kind, MouseKind::Move) {
            tx.live_only();
            return;
        }
        let bytes = {
            let mut inner = inner_rc.borrow_mut();
            let (x_px, y_px) = geom.to_mouse_px(&inner, lx, ly);
            inner.vt.encode_mouse(MouseInput {
                kind,
                button: btn,
                x_px,
                y_px,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: logo_held(mods),
            })
        };
        if !bytes.is_empty() {
            on_input(state, TermInput::Bytes(bytes), tx);
        } else {
            tx.live_only();
        }
        return;
    }

    if button != PointerButton::Primary {
        tx.live_only();
        return;
    }

    let mut selection_changed = false;
    {
        let mut inner = inner_rc.borrow_mut();
        match d.phase {
            Phase::Down
                if mods.shift
                    && !mods.cmd
                    && !mods.ctrl
                    && !mods.alt
                    && d.clicks == 1
                    && inner.vt.selected_text().is_some() =>
            {
                inner.drag = DragState::Extending;
                inner.vt.select(SelectionOp::Extend(GridPoint::Viewport { col, row }));
                selection_changed = true;
            }
            Phase::Move if inner.drag == DragState::Extending => {
                inner.vt.select(SelectionOp::Extend(GridPoint::Viewport { col, row }));
                selection_changed = true;
            }
            Phase::Down => {
                let top = inner.snap.scrollbar.offset as u32;
                inner.drag = DragState::Selecting {
                    anchor: (col, top.saturating_add(u32::from(row))),
                };
                match d.clicks {
                    2 => {
                        inner.vt.select(SelectionOp::Word(GridPoint::Viewport { col, row }));
                        selection_changed = true;
                    }
                    3.. => {
                        inner.vt.select(SelectionOp::Line(GridPoint::Viewport { col, row }));
                        selection_changed = true;
                    }
                    _ => {
                        if inner.vt.selected_text().is_some() {
                            inner.vt.select(SelectionOp::Clear);
                            selection_changed = true;
                        }
                    }
                }
            }
            Phase::Move => {
                if d.dx.hypot(d.dy) > 3.0
                    && let DragState::Selecting { anchor } = inner.drag
                {
                    inner.vt.select(SelectionOp::Range {
                        start: GridPoint::Screen {
                            col: anchor.0,
                            row: anchor.1,
                        },
                        end: GridPoint::Viewport { col, row },
                        rectangular: mods.alt,
                    });
                    selection_changed = true;
                }
            }
            Phase::Up => {
                inner.drag = DragState::Idle;
            }
        }
        if selection_changed {
            inner.refresh_snapshot();
        }
    }

    if !selection_changed && was_focused {
        tx.live_only();
    }
}

/// Handles right-click inside the terminal grid.
///
/// Forwards right-button press + release when VT mouse tracking is enabled (and Shift is not held).
pub(crate) fn handle_secondary_press<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    geom: GridGeom,
    p: PointerEvent,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) {
    let (lx, ly, _, _) = geom.cell_at(p.x, p.y);
    let mods = tx.mods();
    let bytes = {
        let mut inner = inner_rc.borrow_mut();
        if !inner.snap.mouse_tracking || mods.shift {
            Vec::new()
        } else {
            let (x_px, y_px) = geom.to_mouse_px(&inner, lx, ly);
            let mut out = inner.vt.encode_mouse(MouseInput {
                kind: MouseKind::Press,
                button: MouseBtn::Right,
                x_px,
                y_px,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: logo_held(mods),
            });
            out.extend_from_slice(&inner.vt.encode_mouse(MouseInput {
                kind: MouseKind::Release,
                button: MouseBtn::Right,
                x_px,
                y_px,
                shift: false,
                ctrl: mods.ctrl,
                alt: mods.alt,
                cmd: logo_held(mods),
            }));
            out
        }
    };
    if !bytes.is_empty() {
        on_input(state, TermInput::Bytes(bytes), tx);
    } else {
        tx.live_only();
    }
}

/// Handles pointer motion over the terminal grid.
///
/// Only encodes motion when `MouseMode::AnyEvent` (`?1003`) is enabled and the cell changed;
/// always calls `tx.live_only()` so hover motion never triggers view rebuilds.
pub(crate) fn handle_pointer_move<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    geom: GridGeom,
    p: PointerEvent,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) {
    let mods = tx.mods();
    let bytes = {
        let mut inner = inner_rc.borrow_mut();
        if mods.shift || inner.mouse_mode() != MouseMode::AnyEvent {
            Vec::new()
        } else {
            let (lx, ly, col, row) = geom.cell_at(p.x, p.y);
            if inner.last_mouse_cell == Some((col, row)) {
                Vec::new()
            } else {
                inner.last_mouse_cell = Some((col, row));
                let (x_px, y_px) = geom.to_mouse_px(&inner, lx, ly);
                inner.vt.encode_mouse(MouseInput {
                    kind: MouseKind::Move,
                    button: MouseBtn::None,
                    x_px,
                    y_px,
                    shift: false,
                    ctrl: mods.ctrl,
                    alt: mods.alt,
                    cmd: logo_held(mods),
                })
            }
        }
    };
    if !bytes.is_empty() {
        on_input(state, TermInput::Bytes(bytes), tx);
    }
    tx.live_only();
}

/// Handles mouse wheel / trackpad scroll over the terminal grid.
///
/// - When VT mouse tracking is active (and Shift is not held), sends `WheelUp` / `WheelDown`.
/// - When in alternate screen without mouse tracking (e.g. `less`, `man`, `vim`), sends
///   `ArrowUp` / `ArrowDown` key presses (`?1007` alternate scroll behavior).
/// - On the primary screen, scrolls local scrollback; when embedded (`!geom.fill`) and there is
///   no scrollback or the viewport is already at the scroll edge, returns `false` so the outer
///   chat transcript continues scrolling smoothly.
pub(crate) fn handle_wheel<S: 'static>(
    state: &mut S,
    inner_rc: &Rc<RefCell<TermInner>>,
    geom: GridGeom,
    ev: WheelEvent,
    tx: &mut Tx,
    on_input: &InputCb<S>,
) -> bool {
    tx.instant();
    let step = if ev.precise { geom.cell_h } else { geom.cell_h * 0.5 }.max(4.0);

    let (mouse_tracking, alt_screen, sb) = {
        let inner = inner_rc.borrow();
        (inner.snap.mouse_tracking, inner.snap.alt_screen, inner.snap.scrollbar)
    };

    if mouse_tracking && !ev.mods.shift {
        if ev.dy.abs() >= 0.5 {
            let (lx, ly, _, _) = geom.cell_at(ev.x, ev.y);
            let btn = if ev.dy > 0.0 {
                MouseBtn::WheelUp
            } else {
                MouseBtn::WheelDown
            };
            let bytes = {
                let mut inner = inner_rc.borrow_mut();
                let (x_px, y_px) = geom.to_mouse_px(&inner, lx, ly);
                inner.vt.encode_mouse(MouseInput {
                    kind: MouseKind::Press,
                    button: btn,
                    x_px,
                    y_px,
                    shift: ev.mods.shift,
                    ctrl: ev.mods.ctrl,
                    alt: ev.mods.alt,
                    cmd: logo_held(ev.mods),
                })
            };
            if !bytes.is_empty() {
                on_input(state, TermInput::Bytes(bytes), tx);
            }
        }
        tx.live_only();
        return true;
    }

    // Embedded non-fill cells without scrollback (and not in alt screen) let the outer chat scroll.
    if !alt_screen && !geom.fill {
        let has_scrollback = sb.total > sb.len;
        if !has_scrollback {
            return false;
        }
        if ev.dy > 0.0 && sb.offset == 0 {
            return false;
        }
        if ev.dy < 0.0 && sb.at_bottom {
            return false;
        }
    }

    let lines = {
        let mut inner = inner_rc.borrow_mut();
        let accum = inner.scroll_px_accum + ev.dy;
        let lines = (accum / step).trunc() as isize;
        if lines == 0 {
            inner.scroll_px_accum = accum;
            tx.live_only();
            return true;
        }
        inner.scroll_px_accum = accum - (lines as f32) * step;
        lines
    };

    if alt_screen {
        let key = if lines > 0 {
            GhosttyKey::ArrowUp
        } else {
            GhosttyKey::ArrowDown
        };
        let count = lines.unsigned_abs().min(50);
        let mut bytes = Vec::new();
        {
            let mut inner = inner_rc.borrow_mut();
            let ki = KeyInput::press(key);
            for _ in 0..count {
                bytes.extend_from_slice(&inner.vt.encode_key(&ki));
            }
        }
        if !bytes.is_empty() {
            on_input(state, TermInput::Bytes(bytes), tx);
        }
        tx.live_only();
        return true;
    }

    // Natural scrolling: positive `dy` moves content down, revealing older lines (`-lines`).
    {
        let mut inner = inner_rc.borrow_mut();
        let before = inner.snap.scrollbar.offset;
        inner.vt.scroll(ScrollOp::Delta(-lines));
        inner.refresh_snapshot();
        if inner.snap.scrollbar.offset == before {
            tx.live_only();
        }
    }
    true
}

/// Handles dragging the scrollback scrollbar thumb.
pub(crate) fn handle_scrollbar_drag(
    inner_rc: &Rc<RefCell<TermInner>>,
    thumb_h: f32,
    travel: f32,
    max_row: u64,
    d: &mut Drag,
    tx: &mut Tx,
) {
    tx.instant();
    if d.cancelled || travel <= 0.0 || max_row == 0 {
        tx.live_only();
        return;
    }
    let ratio = ((d.y - thumb_h * 0.5) / travel).clamp(0.0, 1.0);
    let target = (ratio * max_row as f32).round() as usize;
    let mut inner = inner_rc.borrow_mut();
    let before = inner.snap.scrollbar.offset;
    inner.vt.scroll(ScrollOp::Row(target));
    inner.refresh_snapshot();
    if inner.snap.scrollbar.offset == before {
        tx.live_only();
    }
}

fn is_copy_chord(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    if cfg!(target_os = "macos") {
        ev.is_command('c') && !m.shift && !m.ctrl && !m.alt
    } else {
        ev.is_command('c') && m.shift && !m.alt
    }
}

fn is_paste_chord(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    if matches!(ev.key, Key::Insert) && m.shift && !m.ctrl && !m.alt && !m.cmd {
        return true;
    }
    if cfg!(target_os = "macos") {
        ev.is_command('v') && !m.shift && !m.ctrl && !m.alt
    } else {
        ev.is_command('v') && m.shift && !m.alt
    }
}

fn is_select_all_chord(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    if cfg!(target_os = "macos") {
        ev.is_command('a') && !m.shift && !m.ctrl && !m.alt
    } else {
        ev.is_command('a') && m.shift && !m.alt
    }
}

/// macOS word/line editing sequences matching `crates/desktop/ui/src/lib/terminal-keys.ts`.
fn macos_editing_sequence(ev: &KeyEvent) -> Option<&'static [u8]> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let m = ev.mods;
    if m.alt && !m.cmd && !m.ctrl && !m.shift {
        return match ev.key {
            Key::Left => Some(b"\x1bb"),
            Key::Right => Some(b"\x1bf"),
            _ => None,
        };
    }
    if m.cmd && !m.alt && !m.ctrl && !m.shift {
        return match ev.key {
            Key::Left => Some(b"\x01"),
            Key::Right => Some(b"\x05"),
            Key::Backspace => Some(b"\x15"),
            _ => None,
        };
    }
    None
}

/// Composed character from macOS Option or Windows/Linux AltGr.
fn layout_text(ev: &KeyEvent) -> Option<&str> {
    let Key::Text(s) = &ev.key else { return None };
    let m = ev.mods;
    let spent = if cfg!(target_os = "macos") {
        m.alt && !m.ctrl && !m.cmd
    } else {
        m.ctrl && m.alt
    };
    (spent && !s.is_empty() && !s.chars().any(char::is_control)).then_some(s.as_str())
}

fn map_key_event(ev: &KeyEvent) -> Option<KeyInput> {
    let m = ev.mods;
    let ctrl = m.ctrl || (!cfg!(target_os = "macos") && m.cmd);
    let (key, text, unshifted) = match &ev.key {
        Key::Enter => (GhosttyKey::Enter, None, Some('\r' as u32)),
        Key::Backspace => (GhosttyKey::Backspace, None, Some(0x7f)),
        Key::Delete => (GhosttyKey::Delete, None, None),
        Key::Insert => (GhosttyKey::Insert, None, None),
        Key::Tab => (GhosttyKey::Tab, None, Some('\t' as u32)),
        Key::Escape => (GhosttyKey::Escape, None, Some(0x1b)),
        Key::Up => (GhosttyKey::ArrowUp, None, None),
        Key::Down => (GhosttyKey::ArrowDown, None, None),
        Key::Left => (GhosttyKey::ArrowLeft, None, None),
        Key::Right => (GhosttyKey::ArrowRight, None, None),
        Key::Home => (GhosttyKey::Home, None, None),
        Key::End => (GhosttyKey::End, None, None),
        Key::PageUp => (GhosttyKey::PageUp, None, None),
        Key::PageDown => (GhosttyKey::PageDown, None, None),
        Key::Function(n @ 1..=12) => (F_KEYS[(n - 1) as usize], None, None),
        Key::Command(c) => {
            let (gk, base_cp) = char_to_ghostty_key(*c);
            (gk, None, Some(base_cp))
        }
        Key::Text(s) if !s.is_empty() => {
            let mut chars = s.chars();
            let first = chars.next()?;
            if chars.next().is_none() {
                let folded = if ctrl {
                    match first {
                        '\0' => ' ',
                        '\u{01}'..='\u{1a}' => char::from(first as u8 + 0x60),
                        _ => first,
                    }
                } else {
                    first
                };
                let (gk, base_cp) = char_to_ghostty_key(folded);
                let txt = (!ctrl && !m.alt && !logo_held(m)).then(|| s.clone());
                (gk, txt, Some(base_cp))
            } else {
                (GhosttyKey::Unidentified, Some(s.clone()), Some(first as u32))
            }
        }
        _ => return None,
    };

    Some(KeyInput {
        key,
        action: KeyAction::Press,
        shift: m.shift,
        ctrl,
        alt: m.alt,
        cmd: logo_held(m),
        text,
        unshifted_codepoint: unshifted,
    })
}

use GhosttyKey as G;

const F_KEYS: [GhosttyKey; 12] = [
    G::F1,
    G::F2,
    G::F3,
    G::F4,
    G::F5,
    G::F6,
    G::F7,
    G::F8,
    G::F9,
    G::F10,
    G::F11,
    G::F12,
];

const LETTERS: [GhosttyKey; 26] = [
    G::A, G::B, G::C, G::D, G::E, G::F, G::G, G::H, G::I, G::J, G::K, G::L, G::M, G::N, G::O,
    G::P, G::Q, G::R, G::S, G::T, G::U, G::V, G::W, G::X, G::Y, G::Z,
];

const DIGITS: [GhosttyKey; 10] = [
    G::Digit0, G::Digit1, G::Digit2, G::Digit3, G::Digit4, G::Digit5, G::Digit6, G::Digit7,
    G::Digit8, G::Digit9,
];

const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

fn char_to_ghostty_key(ch: char) -> (GhosttyKey, u32) {
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return (LETTERS[usize::from(lower as u8 - b'a')], lower as u32);
    }
    if let Some(d) = ch
        .to_digit(10)
        .or_else(|| SHIFTED_DIGITS.find(ch).map(|i| i as u32))
    {
        return (DIGITS[d as usize], '0' as u32 + d);
    }
    let (gk, base) = match ch {
        ' ' => (G::Space, ' '),
        '-' | '_' => (G::Minus, '-'),
        '=' | '+' => (G::Equal, '='),
        '[' | '{' => (G::BracketLeft, '['),
        ']' | '}' => (G::BracketRight, ']'),
        '\\' | '|' => (G::Backslash, '\\'),
        ';' | ':' => (G::Semicolon, ';'),
        '\'' | '"' => (G::Quote, '\''),
        ',' | '<' => (G::Comma, ','),
        '.' | '>' => (G::Period, '.'),
        '/' | '?' => (G::Slash, '/'),
        '`' | '~' => (G::Backquote, '`'),
        _ => return (G::Unidentified, ch as u32),
    };
    (gk, base as u32)
}
