// The touch swipe that opens and closes the sidebar (phones and tablets): the decision logic, kept pure so it is
// unit-testable, and the predicate that tells whether a gesture's target owns its own horizontal gesture.
// A swipe right from anywhere opens, a swipe left from anywhere closes; mostly vertical drags are scrolls.
import { SWIPE_ATTR } from '@/lib/use-row-swipe'

/** Put on any element whose own pointer/touch handling uses a horizontal drag: the sidebar swipe never starts on it
 * (or on anything inside it). Rows with a swipe of their own carry `SWIPE_ATTR` instead; both are honoured. */
export const NO_SIDEBAR_SWIPE_ATTR = 'data-no-sidebar-swipe'
/** The opt-out as a spread: `<div {...noSidebarSwipe}>`. */
export const noSidebarSwipe = { [NO_SIDEBAR_SWIPE_ATTR]: '' } as const

/** Travel before the gesture commits to an axis. */
export const AXIS_LOCK_PX = 12
/** Horizontal intent: |dx| must be at least this many times |dy| (checked at the lock and again on release). */
export const AXIS_RATIO = 2
/** A swipe commits once it has travelled further than this horizontally. */
export const COMMIT_PX = 64
/** A fast flick commits sooner: further than `FLICK_PX` at more than `FLICK_VELOCITY` px/ms. */
export const FLICK_PX = 40
export const FLICK_VELOCITY = 0.5

export type SwipeAxis = 'x' | 'y'
export type SwipeIntent = 'open' | 'close'

/** One touch gesture in flight: where and when it started, and the axis it locked to (null until it travelled `AXIS_LOCK_PX`). */
export type SwipeGesture = { x: number; y: number; t: number; axis: SwipeAxis | null }

export const beginSwipe = (x: number, y: number, t: number): SwipeGesture => ({ x, y, t, axis: null })

/** The axis for a displacement: null inside `AXIS_LOCK_PX`, then `x` only when it is mostly horizontal, else `y`. */
export function lockAxis(dx: number, dy: number): SwipeAxis | null {
  const ax = Math.abs(dx)
  const ay = Math.abs(dy)
  if (ax <= AXIS_LOCK_PX && ay <= AXIS_LOCK_PX) return null
  return ax >= AXIS_RATIO * ay ? 'x' : 'y'
}

/** Feeds a pointer move; locks the axis on the first one past `AXIS_LOCK_PX` and keeps it. `y` means: a scroll, drop the gesture. */
export function trackSwipe(g: SwipeGesture, x: number, y: number): SwipeAxis | null {
  g.axis ??= lockAxis(x - g.x, y - g.y)
  return g.axis
}

/** What the release means: `open` for a rightward swipe on a closed sidebar, `close` for a leftward one on an open sidebar, else null. */
export function finishSwipe(g: SwipeGesture, x: number, y: number, t: number, open: boolean): SwipeIntent | null {
  if (trackSwipe(g, x, y) !== 'x') return null
  const dx = x - g.x
  const dy = y - g.y
  if (Math.abs(dx) < AXIS_RATIO * Math.abs(dy)) return null
  const fast = Math.abs(dx) > FLICK_PX && Math.abs(dx) / Math.max(t - g.t, 1) > FLICK_VELOCITY
  if (Math.abs(dx) <= COMMIT_PX && !fast) return null
  if (dx > 0) return open ? null : 'open'
  return open ? 'close' : null
}

// Controls with a horizontal gesture of their own, by tag, role or library class.
const OWNING = [
  `[${SWIPE_ATTR}]`,
  `[${NO_SIDEBAR_SWIPE_ATTR}]`,
  'input',
  'textarea',
  'select',
  '[contenteditable]:not([contenteditable="false"])',
  '[role="slider"]',
  '[role="scrollbar"]',
  '[role="separator"]',
  'canvas',
  'video',
  'audio',
  'pre',
  '.react-flow',
  '.leaflet-container',
  '.maplibregl-map',
  '.mapboxgl-map',
].join(',')

/** Whether `el` is a horizontal scroller that actually overflows (`overflow-x: auto | scroll` with content wider than the box). */
function scrollsSideways(el: Element): boolean {
  const ox = getComputedStyle(el).overflowX
  return (ox === 'auto' || ox === 'scroll' || ox === 'overlay') && el.scrollWidth > el.clientWidth + 1
}

/** Whether a gesture starting on `el` belongs to it: an opted-out or row-swipe element, a control that drags
 * (inputs, sliders, canvases, media, code), or anything inside a horizontal scroller. The sidebar swipe must not start there. */
export function swipeOwnsTarget(el: Element | null): boolean {
  if (!el) return false
  if (el.closest(OWNING)) return true
  for (let n: Element | null = el; n; n = n.parentElement) if (scrollsSideways(n)) return true
  return false
}

/** An active, non-collapsed text selection: dragging then moves its handles, not the sidebar. */
export function hasTextSelection(): boolean {
  const s = typeof getSelection === 'function' ? getSelection() : null
  return !!s && !s.isCollapsed
}
