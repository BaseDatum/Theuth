// Trackpad touch mode for shared windows: a pure, DOM-free state machine. Fed with pointer samples
// ({id, x, y, t, type}) it returns the input actions to send to the host. The virtual cursor lives here (as
// fractions of the window's content rect, so a resized window keeps it in the same relative spot); taps click AT THE
// CURSOR, never at the finger. Time-driven gestures (long press, hold-to-drag) fire from `tick(t)`; the caller arms a
// timer for `nextDeadline()` after every `feed`/`tick`.

/** Finger speed (px/ms) below which the cursor moves 1:1. */
export const TRACKPAD_SLOW_SPEED = 0.3
/** Finger speed (px/ms) at and above which the gain is at its maximum. */
export const TRACKPAD_FAST_SPEED = 2.0
export const TRACKPAD_GAIN_MIN = 1.0
export const TRACKPAD_GAIN_MAX = 3.0

/** A one-finger tap: released within this long... */
export const TAP_MAX_MS = 250
/** ...and moved less than this far (also the slop swallowed before the cursor starts moving). */
export const TAP_MAX_MOVE_PX = 8
/** A second tap within this long of the first one's release (and `DOUBLE_TAP_DIST_PX` of it) double-clicks; a drag may start. */
export const DOUBLE_TAP_MS = 300
export const DOUBLE_TAP_DIST_PX = 30
/** Each finger of a two-finger tap may move less than this. */
export const TWO_FINGER_TAP_MAX_MOVE_PX = 10
/** One finger held still this long (no prior tap) right-clicks. */
export const LONG_PRESS_MS = 450
/** After a tap, a finger held this long (or moving past the slop) starts a click-drag. */
export const DRAG_HOLD_MS = 120
/** Taps starting this soon after a two-finger gesture ended are ignored (finger-lift jitter). */
export const SCROLL_SUPPRESS_MS = 150

/** iOS-like pointer acceleration: 1.0 below 0.3 px/ms, linear up to 3.0 at 2.0 px/ms and beyond. */
export function trackpadGain(speedPxPerMs: number): number {
  if (!(speedPxPerMs > TRACKPAD_SLOW_SPEED)) return TRACKPAD_GAIN_MIN
  if (speedPxPerMs >= TRACKPAD_FAST_SPEED) return TRACKPAD_GAIN_MAX
  const k = (speedPxPerMs - TRACKPAD_SLOW_SPEED) / (TRACKPAD_FAST_SPEED - TRACKPAD_SLOW_SPEED)
  return TRACKPAD_GAIN_MIN + k * (TRACKPAD_GAIN_MAX - TRACKPAD_GAIN_MIN)
}

export interface PointerSample {
  id: number
  x: number
  y: number
  /** Milliseconds, any monotonic clock shared with `tick`. */
  t: number
  type: 'down' | 'move' | 'up' | 'cancel'
}

/** Window-point coordinates, ready to become `WindowInputEvent`s (the caller adds modifiers / `pixel_delta`). */
export type TrackpadAction =
  | { kind: 'move'; x: number; y: number }
  | { kind: 'mouse_down'; x: number; y: number; button: 'left' | 'right'; click_count: number }
  | { kind: 'mouse_up'; x: number; y: number; button: 'left' | 'right'; click_count: number }
  /** `dx`/`dy` in screen px with the direct-touch sign (finger moving up scrolls down), at the cursor. */
  | { kind: 'scroll'; x: number; y: number; dx: number; dy: number }

export interface TrackpadOptions {
  /** Window size in points: the cursor is clamped to `[0..w] × [0..h]`. */
  bounds: () => { w: number; h: number }
  /** Window points per displayed CSS px (the same scale direct touch projects with). */
  pointsPerPx: () => number
  /** Initial cursor as fractions of the bounds; default the centre. */
  initial?: { x: number; y: number }
}

export interface Trackpad {
  feed(sample: PointerSample): TrackpadAction[]
  tick(t: number): TrackpadAction[]
  /** Absolute time of the next time-driven action, or `null`. */
  nextDeadline(): number | null
  /** Cursor as fractions 0..1 of the window's bounds. */
  cursor(): { x: number; y: number }
  setCursor(fx: number, fy: number): void
  /** Drop all gesture state; releases a held button. */
  reset(): TrackpadAction[]
}

interface Finger {
  id: number
  startX: number
  startY: number
  startT: number
  lastX: number
  lastY: number
  lastT: number
}

type State =
  | { k: 'idle' }
  | {
      k: 'one'
      f: Finger
      /** Down within `DOUBLE_TAP_MS` of a tap's release: may become a click-drag or a double click. */
      second: boolean
      /** `pending` = still a tap/long-press candidate. */
      mode: 'pending' | 'moving' | 'dragging' | 'longpressed'
      suppressed: boolean
    }
  | { k: 'two'; a: Finger; b: Finger; scrolled: boolean; lastCx: number; lastCy: number }
  /** Ignoring every finger until all are up (third finger, tail of a two-finger gesture). */
  | { k: 'dead' }

const clamp01 = (v: number) => (v < 0 ? 0 : v > 1 ? 1 : v)

export function createTrackpad(opts: TrackpadOptions): Trackpad {
  const cur = { x: clamp01(opts.initial?.x ?? 0.5), y: clamp01(opts.initial?.y ?? 0.5) }
  let state: State = { k: 'idle' }
  const down = new Set<number>()
  let lastTap: { upT: number; x: number; y: number } | null = null
  let suppressUntil = -Infinity

  const point = () => {
    const { w, h } = opts.bounds()
    // Rounded to 1/1000 pt: fraction arithmetic leaves float noise (270.00000000000006) the host does not need.
    return { x: Math.round(cur.x * w * 1000) / 1000, y: Math.round(cur.y * h * 1000) / 1000 }
  }
  const click = (button: 'left' | 'right', count: number): TrackpadAction[] => {
    const p = point()
    return [
      { kind: 'mouse_down', x: p.x, y: p.y, button, click_count: count },
      { kind: 'mouse_up', x: p.x, y: p.y, button, click_count: count },
    ]
  }
  const release = (): TrackpadAction[] => {
    if (state.k === 'one' && state.mode === 'dragging') {
      const p = point()
      return [{ kind: 'mouse_up', x: p.x, y: p.y, button: 'left', click_count: 1 }]
    }
    return []
  }

  /** Move the cursor by a finger delta using the speed since the previous sample. */
  const moveBy = (f: Finger, x: number, y: number, t: number): TrackpadAction[] => {
    const dx = x - f.lastX
    const dy = y - f.lastY
    const dt = Math.max(1, t - f.lastT)
    f.lastX = x
    f.lastY = y
    f.lastT = t
    if (dx === 0 && dy === 0) return []
    const gain = trackpadGain(Math.hypot(dx, dy) / dt)
    const { w, h } = opts.bounds()
    const scale = opts.pointsPerPx()
    if (w <= 0 || h <= 0) return []
    cur.x = clamp01(cur.x + (dx * gain * scale) / w)
    cur.y = clamp01(cur.y + (dy * gain * scale) / h)
    const p = point()
    return [{ kind: 'move', x: p.x, y: p.y }]
  }

  const startDrag = (): TrackpadAction[] => {
    if (state.k !== 'one') return []
    state.mode = 'dragging'
    lastTap = null
    const p = point()
    return [{ kind: 'mouse_down', x: p.x, y: p.y, button: 'left', click_count: 1 }]
  }

  const advance = (t: number): TrackpadAction[] => {
    if (state.k !== 'one' || state.mode !== 'pending') return []
    if (state.second) {
      if (t - state.f.startT >= DRAG_HOLD_MS) return startDrag()
      return []
    }
    if (t - state.f.startT >= LONG_PRESS_MS && !state.suppressed) {
      state.mode = 'longpressed'
      lastTap = null
      return click('right', 1)
    }
    return []
  }

  const finger = (s: PointerSample): Finger => ({
    id: s.id,
    startX: s.x,
    startY: s.y,
    startT: s.t,
    lastX: s.x,
    lastY: s.y,
    lastT: s.t,
  })

  const feed = (s: PointerSample): TrackpadAction[] => {
    if (s.type === 'cancel') return reset()
    const out: TrackpadAction[] = advance(s.t)

    if (s.type === 'down') {
      down.add(s.id)
      switch (state.k) {
        case 'idle': {
          const second =
            lastTap !== null && s.t - lastTap.upT <= DOUBLE_TAP_MS && s.t >= lastTap.upT
          state = { k: 'one', f: finger(s), second, mode: 'pending', suppressed: s.t < suppressUntil }
          return out
        }
        case 'one': {
          if (state.f.id === s.id) return out
          if (state.mode === 'pending' || state.mode === 'moving') {
            lastTap = null
            const a = state.f
            const b = finger(s)
            state = {
              k: 'two',
              a,
              b,
              scrolled: false,
              lastCx: (a.lastX + b.lastX) / 2,
              lastCy: (a.lastY + b.lastY) / 2,
            }
            return out
          }
          out.push(...release())
          lastTap = null
          state = { k: 'dead' }
          return out
        }
        default:
          // A third finger, or any finger while dead: reset without clicking.
          state = { k: 'dead' }
          return out
      }
    }

    if (!down.has(s.id)) return out

    if (s.type === 'move') {
      if (state.k === 'one' && state.f.id === s.id) {
        const f = state.f
        if (state.mode === 'pending') {
          if (Math.hypot(s.x - f.startX, s.y - f.startY) < TAP_MAX_MOVE_PX) {
            f.lastT = s.t
            return out
          }
          // Slop crossed: the cursor starts following the finger; a post-tap finger becomes a drag.
          if (state.second) out.push(...startDrag())
          else state.mode = 'moving'
          lastTap = null
          // The slop is part of the gesture: account it from the touch-down point.
          f.lastX = f.startX
          f.lastY = f.startY
        }
        if (state.mode === 'moving' || state.mode === 'dragging') out.push(...moveBy(f, s.x, s.y, s.t))
        return out
      }
      if (state.k === 'two') {
        const fa = state.a.id === s.id ? state.a : state.b.id === s.id ? state.b : null
        if (!fa) return out
        fa.lastX = s.x
        fa.lastY = s.y
        fa.lastT = s.t
        const other = fa === state.a ? state.b : state.a
        const cx = (fa.lastX + other.lastX) / 2
        const cy = (fa.lastY + other.lastY) / 2
        if (!state.scrolled) {
          const moved = (f: Finger) => Math.hypot(f.lastX - f.startX, f.lastY - f.startY)
          if (moved(state.a) < TWO_FINGER_TAP_MAX_MOVE_PX && moved(state.b) < TWO_FINGER_TAP_MAX_MOVE_PX) return out
          state.scrolled = true
        }
        const dx = state.lastCx - cx
        const dy = state.lastCy - cy
        state.lastCx = cx
        state.lastCy = cy
        if (dx !== 0 || dy !== 0) {
          const p = point()
          out.push({ kind: 'scroll', x: p.x, y: p.y, dx, dy })
        }
      }
      return out
    }

    // up
    down.delete(s.id)
    if (state.k === 'one' && state.f.id === s.id) {
      const prev = state
      const f = prev.f
      state = { k: 'idle' }
      switch (prev.mode) {
        case 'dragging': {
          const p = point()
          out.push({ kind: 'mouse_up', x: p.x, y: p.y, button: 'left', click_count: 1 })
          break
        }
        case 'pending': {
          if (prev.suppressed || s.t - f.startT >= TAP_MAX_MS) break
          // (movement < TAP_MAX_MOVE_PX is implied: `pending` ends at the first move past it)
          const dbl =
            prev.second &&
            lastTap !== null &&
            Math.hypot(f.startX - lastTap.x, f.startY - lastTap.y) <= DOUBLE_TAP_DIST_PX
          if (dbl) {
            lastTap = null
            out.push(...click('left', 2))
          } else {
            lastTap = { upT: s.t, x: f.startX, y: f.startY }
            out.push(...click('left', 1))
          }
          break
        }
        case 'moving':
          lastTap = null
          break
        default:
          break
      }
      return out
    }
    if (state.k === 'two') {
      const prev = state
      suppressUntil = s.t + SCROLL_SUPPRESS_MS
      const isTap =
        !prev.scrolled && s.t - Math.min(prev.a.startT, prev.b.startT) < TAP_MAX_MS
      state = down.size > 0 ? { k: 'dead' } : { k: 'idle' }
      if (isTap) out.push(...click('right', 1))
      return out
    }
    if (state.k === 'dead' && down.size === 0) state = { k: 'idle' }
    return out
  }

  const reset = (): TrackpadAction[] => {
    const out = release()
    state = { k: 'idle' }
    down.clear()
    lastTap = null
    return out
  }

  return {
    feed,
    tick: advance,
    nextDeadline() {
      if (state.k !== 'one' || state.mode !== 'pending') return null
      if (state.second) return state.f.startT + DRAG_HOLD_MS
      return state.suppressed ? null : state.f.startT + LONG_PRESS_MS
    },
    cursor: () => ({ x: cur.x, y: cur.y }),
    setCursor(fx, fy) {
      cur.x = clamp01(fx)
      cur.y = clamp01(fy)
    },
    reset,
  }
}
