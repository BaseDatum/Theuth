// Design 250 §5: touch swipe in present mode. Pure, so the thresholds are testable without a DOM.

/** Shortest swipe that turns a slide, in px; on wide screens a fraction of the stage instead. */
export const MIN_SWIPE_PX = 40
const MIN_SWIPE_FRACTION = 0.08

/**
 * The slide step for a finished touch gesture that moved `dx`/`dy` px across a stage `width` px wide: swipe left
 * (finger towards the left edge) = +1, right = −1, 0 when the gesture was short or mostly vertical.
 */
export function swipeStep(dx: number, dy: number, width: number): -1 | 0 | 1 {
  const min = Math.max(MIN_SWIPE_PX, width * MIN_SWIPE_FRACTION)
  if (Math.abs(dx) < min || Math.abs(dx) < Math.abs(dy) * 1.5) return 0
  return dx < 0 ? 1 : -1
}
