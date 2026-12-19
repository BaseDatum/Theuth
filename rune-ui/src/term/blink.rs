//! Focused cursor blink scheduler driven strictly by `Tx::wake_after`.
//!
//! - Unfocused terminals never schedule timers.
//! - Focused terminals blink at a 530 ms half-period (matching macOS / xterm.js) and settle solid
//!   lit after 10 s of inactivity so idle focused terminals consume zero CPU.
//! - [`poll`] returns `true` ONLY when a cursor's visible lit phase actually flips.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rune::Tx;

const BLINK_PERIOD_SECS: f64 = 0.53;
const BLINK_IDLE_SECS: f64 = 10.0;
const MAX_TRACKED_TERMINALS: usize = 64;

static REDUCED_MOTION: AtomicBool = AtomicBool::new(false);
static BLINK_REVISION: AtomicU64 = AtomicU64::new(0);

/// Monotonic revision counter bumped only when a focused terminal's cursor visibly flips phase.
pub(crate) fn revision() -> u64 {
    BLINK_REVISION.load(Ordering::Relaxed)
}

/// Syncs system reduced-motion state observed during `term_view`.
pub(crate) fn set_reduced_motion(reduced: bool) {
    REDUCED_MOTION.store(reduced, Ordering::Relaxed);
}

#[derive(Clone, Debug)]
struct BlinkEntry {
    focused: bool,
    /// Clock timestamp of the last focus/typing/pointer activity (`None` until first armed).
    anchor: Option<f64>,
    /// Current visible cursor state (`true` = drawn lit, `false` = hidden on off phase).
    lit: bool,
    /// Whether the entry still needs a `wake_after` armed on the next `poll`.
    armed: bool,
}

impl Default for BlinkEntry {
    fn default() -> Self {
        Self {
            focused: false,
            anchor: None,
            lit: true,
            armed: false,
        }
    }
}

thread_local! {
    static BLINK: RefCell<HashMap<String, BlinkEntry>> = RefCell::new(HashMap::new());
}

/// Clears blink tracking when a terminal unmounts (e.g. scrolled out of a virtualized transcript)
/// so off-screen terminals schedule zero wakes.
pub(crate) fn on_unmount(key: &str) {
    if key.is_empty() {
        return;
    }
    BLINK.with(|map| {
        map.borrow_mut().remove(key);
    });
}

/// Synchronizes the `opts.focused` hint observed during `term_view`. Never calls `Tx` or wakes.
pub(crate) fn sync_focused(key: &str, focused: bool) {
    if key.is_empty() {
        return;
    }
    BLINK.with(|map| {
        let mut map = map.borrow_mut();
        if !focused {
            if let Some(entry) = map.get_mut(key) {
                entry.focused = false;
                entry.lit = true;
                entry.armed = false;
            }
            return;
        }
        if map.len() >= MAX_TRACKED_TERMINALS && !map.contains_key(key) {
            map.retain(|_, v| v.focused);
        }
        let entry = map.entry(key.to_owned()).or_default();
        if !entry.focused {
            entry.focused = true;
            entry.anchor = None;
            entry.lit = true;
            entry.armed = false;
        }
    });
}

/// Called from `on_focus_change` when a terminal gains or loses keyboard focus.
pub(crate) fn on_focus(key: &str, focused: bool, tx: &mut Tx) {
    if key.is_empty() {
        return;
    }
    let now = tx.clock();
    let reduced = REDUCED_MOTION.load(Ordering::Relaxed);
    let should_wake = BLINK.with(|map| {
        let mut map = map.borrow_mut();
        if !focused || reduced {
            if let Some(entry) = map.get_mut(key) {
                entry.focused = focused;
                entry.lit = true;
                entry.armed = false;
            }
            return false;
        }
        if map.len() >= MAX_TRACKED_TERMINALS && !map.contains_key(key) {
            map.retain(|_, v| v.focused);
        }
        let entry = map.entry(key.to_owned()).or_default();
        entry.focused = true;
        entry.anchor = Some(now);
        entry.lit = true;
        entry.armed = true;
        true
    });
    if should_wake {
        tx.wake_after(Duration::from_secs_f64(BLINK_PERIOD_SECS));
    }
}

/// Resets the blink phase to solidly lit on keyboard or pointer activity.
pub(crate) fn on_activity(key: &str, tx: &mut Tx) {
    if key.is_empty() {
        return;
    }
    let now = tx.clock();
    let reduced = REDUCED_MOTION.load(Ordering::Relaxed);
    let should_wake = BLINK.with(|map| {
        let mut map = map.borrow_mut();
        if map.len() >= MAX_TRACKED_TERMINALS && !map.contains_key(key) {
            map.retain(|_, v| v.focused);
        }
        let entry = map.entry(key.to_owned()).or_default();
        entry.focused = true;
        entry.anchor = Some(now);
        entry.lit = true;
        entry.armed = !reduced;
        !reduced
    });
    if should_wake {
        tx.wake_after(Duration::from_secs_f64(BLINK_PERIOD_SECS));
    }
}

/// Returns whether the cursor for `key` should currently be painted lit.
pub(crate) fn is_cursor_lit(key: &str, focused: bool, cursor_blinking: bool) -> bool {
    if !focused || !cursor_blinking || key.is_empty() || REDUCED_MOTION.load(Ordering::Relaxed) {
        return true;
    }
    BLINK.with(|map| map.borrow().get(key).map_or(true, |e| e.lit))
}

/// Advances focused terminal cursor blink timers.
///
/// Intended to be called from the app's `poll(now, tx)` hook. Returns `true` ONLY when at least
/// one focused terminal's cursor visibly flips phase, and schedules `tx.wake_after` for the
/// earliest upcoming flip while any focused terminal is actively blinking.
pub(crate) fn poll(now: f64, tx: &mut Tx) -> bool {
    let reduced = REDUCED_MOTION.load(Ordering::Relaxed);
    let mut changed = false;
    let mut earliest_wait: Option<f64> = None;

    BLINK.with(|map| {
        let mut map = map.borrow_mut();
        for entry in map.values_mut() {
            if !entry.focused {
                continue;
            }
            if reduced {
                if !entry.lit {
                    entry.lit = true;
                    changed = true;
                }
                entry.armed = false;
                continue;
            }
            // Programmatic focus set via `opts.focused` without `on_focus_change`: arm once.
            let anchor = match entry.anchor {
                Some(a) => a,
                None => {
                    entry.anchor = Some(now);
                    entry.lit = true;
                    entry.armed = true;
                    earliest_wait = Some(
                        earliest_wait.map_or(BLINK_PERIOD_SECS, |w| w.min(BLINK_PERIOD_SECS)),
                    );
                    continue;
                }
            };
            if !entry.armed {
                continue;
            }

            let elapsed = (now - anchor).max(0.0);
            if elapsed >= BLINK_IDLE_SECS {
                // Rest solidly lit after 10 s idle so idle terminals wake 0 times/sec.
                if !entry.lit {
                    entry.lit = true;
                    changed = true;
                }
                entry.armed = false;
                continue;
            }

            let step = (elapsed / BLINK_PERIOD_SECS).floor() as u64;
            let next_lit = step % 2 == 0;
            if next_lit != entry.lit {
                entry.lit = next_lit;
                changed = true;
            }
            let next_boundary = anchor + ((step + 1) as f64) * BLINK_PERIOD_SECS;
            let stop_at = anchor + BLINK_IDLE_SECS;
            let wake_at = next_boundary.min(stop_at);
            let wait = (wake_at - now).max(0.01);
            earliest_wait = Some(earliest_wait.map_or(wait, |w| w.min(wait)));
        }
    });

    if let Some(wait) = earliest_wait {
        tx.wake_after(Duration::from_secs_f64(wait));
    }
    if changed {
        BLINK_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    changed
}
