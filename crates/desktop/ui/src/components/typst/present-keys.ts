// Design 250 §5: the keyboard of present mode. Pure, so the bindings are testable without a DOM.

export type PresentAction =
  | { type: 'go'; index: number }
  | { type: 'exit' }
  | { type: 'notes' }
  | { type: 'strip' }

export interface PresentKey {
  key: string
  metaKey?: boolean
  ctrlKey?: boolean
  altKey?: boolean
}

/** Keys that move one slide: +1 forward, −1 back. */
const STEP: Record<string, 1 | -1> = {
  ArrowRight: 1,
  ArrowDown: 1,
  PageDown: 1,
  ' ': 1,
  Spacebar: 1,
  Enter: 1,
  ArrowLeft: -1,
  ArrowUp: -1,
  PageUp: -1,
  Backspace: -1,
}

/**
 * What a key does on slide `index` of `count`: ←/↑/PageUp/Backspace back, →/↓/PageDown/Space/Enter forward,
 * Home/End to the ends (always clamped to the deck), Esc exits, N toggles the notes panel, T the thumbnail strip.
 * `null` for anything else, including any chord with ⌘/Ctrl/Alt, so app and browser shortcuts keep working.
 */
export function presentAction(e: PresentKey, index: number, count: number): PresentAction | null {
  if (e.metaKey || e.ctrlKey || e.altKey) return null
  const last = Math.max(0, count - 1)
  const go = (i: number): PresentAction => ({ type: 'go', index: Math.min(last, Math.max(0, i)) })
  const step = Object.hasOwn(STEP, e.key) ? STEP[e.key] : undefined
  if (step) return go(index + step)
  if (e.key === 'Home') return go(0)
  if (e.key === 'End') return go(last)
  if (e.key === 'Escape') return { type: 'exit' }
  if (e.key === 'n' || e.key === 'N') return { type: 'notes' }
  if (e.key === 't' || e.key === 'T') return { type: 'strip' }
  return null
}
