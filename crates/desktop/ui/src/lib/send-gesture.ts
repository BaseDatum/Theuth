// Unified composer send-button gesture state machine:
// While a turn is running:
// - Tap (< HOLD_MS, within TAP_SLOP_PX) → 'queue' (existing steer/queue path)
// - Hold (>= HOLD_MS) + release without dragging up → 'interrupt' (existing cancel + steer/flush path)
// - Hold + drag up (>= DRAG_UP_PX) + release → 'fork' (parallel stream via fork_stream_send)
// - Dragging back down (< DRAG_UP_PX) returns from 'armed'/'refused' to 'held' ('interrupt')
// - Dragging sideways (|dx| >= CANCEL_X_PX) or well below (dy <= -CANCEL_DOWN_PX) → 'cancelled' (nothing sent)
// - When forking is refused (forkRefusal !== null), dragging up enters 'refused' and releasing there does nothing (safe no-op)
// When idle (running === false):
// - Tap → 'send'
// - If canFork is true: hold enters 'held' (release → 'send'), drag up >= DRAG_UP_PX arms 'fork'
// - If canFork is false: hold timer does nothing extra; release within slop still emits 'send'

/** Long-press duration before the hold affordance registers (ms). */
export const HOLD_MS = 400
/** Upward drag distance from the press origin to arm "New stream" (px). */
export const DRAG_UP_PX = 56
/** Horizontal drag distance (left or right) that cancels the gesture (px). */
export const CANCEL_X_PX = 72
/** Downward drag distance below the button that cancels the gesture (px). */
export const CANCEL_DOWN_PX = 48
/** Pointer drift allowed before HOLD_MS while still counting as a tap/hold (px). */
export const TAP_SLOP_PX = 10

export type SendGestureCaps = {
  /** True while a turn is running on this session. */
  running: boolean
  /** True when tapping the button can send (idle) or queue (running). */
  canTap: boolean
  /** True when releasing a hold while running can interrupt (filled or queued steers). */
  canInterrupt: boolean
  /** True when dragging up can fork a parallel stream. */
  canFork: boolean
  /** Refusal message when forking is disallowed on this session (shown disabled in the drag-up target). */
  forkRefusal: string | null
}

export type SendGestureState =
  | { phase: 'idle' }
  | { phase: 'pressed'; x: number; y: number }
  /** Hold registered; `dx` is signed horizontal delta, `dy` is upward delta (`originY - clientY`, positive = up). */
  | { phase: 'held'; x: number; y: number; dx: number; dy: number }
  /** Dragged up >= DRAG_UP_PX with `canFork === true`. */
  | { phase: 'armed'; x: number; y: number; dx: number; dy: number }
  /** Dragged up >= DRAG_UP_PX with `forkRefusal !== null`; releasing does nothing. */
  | { phase: 'refused'; x: number; y: number; dx: number; dy: number; reason: string }
  /** Dragged well sideways or below the button; remains cancelled until pointer release. */
  | { phase: 'cancelled'; x: number; y: number; dx: number; dy: number }

export type SendGestureEvent =
  | { type: 'down'; x: number; y: number }
  | { type: 'move'; x: number; y: number }
  | { type: 'up'; x: number; y: number }
  | { type: 'timer' }
  | { type: 'cancel' }
  | { type: 'reset' }

export type SendGestureVerb =
  | 'send'
  | 'queue'
  | 'interrupt'
  | 'fork'
  | 'hold'
  | 'arm'
  | 'disarm'
  | 'cancel'
  | null

export const SEND_IDLE: SendGestureState = { phase: 'idle' }

/** Whether holding this button opens the vertical gesture affordance. */
export const supportsHoldGesture = (caps: SendGestureCaps): boolean =>
  (caps.running && (caps.canInterrupt || caps.canFork || caps.forkRefusal !== null)) || (!caps.running && caps.canFork)

/** Normalized 0..1 upward progress along the drag-up track. */
export function dragProgress(state: SendGestureState): number {
  if (state.phase === 'held' || state.phase === 'armed' || state.phase === 'refused') {
    return Math.max(0, Math.min(1, state.dy / DRAG_UP_PX))
  }
  return 0
}

export function stepSendGesture(
  state: SendGestureState,
  event: SendGestureEvent,
  caps: SendGestureCaps,
): [SendGestureState, SendGestureVerb] {
  if (event.type === 'reset') return [SEND_IDLE, null]
  if (event.type === 'cancel') {
    const active = state.phase === 'held' || state.phase === 'armed' || state.phase === 'refused'
    return [SEND_IDLE, active ? 'cancel' : null]
  }

  switch (state.phase) {
    case 'idle': {
      if (event.type !== 'down') return [state, null]
      if (!caps.canTap && !caps.canInterrupt && !caps.canFork) return [state, null]
      return [{ phase: 'pressed', x: event.x, y: event.y }, null]
    }

    case 'pressed': {
      if (event.type === 'move') {
        if (Math.hypot(event.x - state.x, event.y - state.y) > TAP_SLOP_PX) {
          return [SEND_IDLE, null]
        }
        return [state, null]
      }
      if (event.type === 'timer') {
        if (!supportsHoldGesture(caps)) return [state, null]
        return [{ phase: 'held', x: state.x, y: state.y, dx: 0, dy: 0 }, 'hold']
      }
      if (event.type === 'up') {
        const withinSlop = Math.hypot(event.x - state.x, event.y - state.y) <= TAP_SLOP_PX
        if (!withinSlop || !caps.canTap) return [SEND_IDLE, null]
        return [SEND_IDLE, caps.running ? 'queue' : 'send']
      }
      return [state, null]
    }

    case 'held':
    case 'armed':
    case 'refused': {
      if (event.type === 'move') {
        const dx = event.x - state.x
        const dy = state.y - event.y

        if (Math.abs(dx) >= CANCEL_X_PX || dy <= -CANCEL_DOWN_PX) {
          return [{ phase: 'cancelled', x: state.x, y: state.y, dx, dy }, 'cancel']
        }

        if (dy >= DRAG_UP_PX) {
          if (caps.canFork) {
            return [
              { phase: 'armed', x: state.x, y: state.y, dx, dy },
              state.phase === 'armed' ? null : 'arm',
            ]
          }
          if (caps.forkRefusal !== null) {
            return [{ phase: 'refused', x: state.x, y: state.y, dx, dy, reason: caps.forkRefusal }, null]
          }
          return [{ phase: 'held', x: state.x, y: state.y, dx, dy }, null]
        }

        const wasAbove = state.phase === 'armed' || state.phase === 'refused'
        return [{ phase: 'held', x: state.x, y: state.y, dx, dy }, wasAbove ? 'disarm' : null]
      }

      if (event.type === 'up') {
        if (state.phase === 'armed') {
          return [SEND_IDLE, caps.canFork ? 'fork' : null]
        }
        if (state.phase === 'refused') {
          return [SEND_IDLE, null]
        }
        if (caps.running) {
          return [SEND_IDLE, caps.canInterrupt ? 'interrupt' : null]
        }
        return [SEND_IDLE, caps.canTap ? 'send' : null]
      }

      return [state, null]
    }

    case 'cancelled': {
      if (event.type === 'up') return [SEND_IDLE, null]
      if (event.type === 'move') {
        return [{ ...state, dx: event.x - state.x, dy: state.y - event.y }, null]
      }
      return [state, null]
    }
  }
}
