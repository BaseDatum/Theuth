/**
 * Whole-interface pinch-zoom guard for iPhone and iPad.
 *
 * iOS Safari / WKWebView ignores `user-scalable=no` in some contexts and zooms the entire page on
 * pinch gestures. At document level on iOS/iPadOS we `preventDefault()` Safari's `gesturestart`,
 * `gesturechange`, `gestureend` and multi-touch `touchmove` UNLESS the gesture starts inside an
 * element marked `[data-pinch-zoom]` (zoomable panes such as `PinchZoom`, PDFs, diagrams,
 * whiteboards, and graphs). Desktop (macOS/Windows/Linux/non-iOS web) is untouched.
 */
import { isIos } from '@/lib/platform'

export const PINCH_ZOOM_ATTR = 'data-pinch-zoom'
export const PINCH_ZOOM_SELECTOR = `[${PINCH_ZOOM_ATTR}]`

type ClosestLike = {
  closest?: (selector: string) => unknown
  parentElement?: ClosestLike | null
}

/** True on iPhone/iPad (Tauri iOS shell or mobile Safari, including iPadOS's Macintosh UA). */
export function isIosDevice(): boolean {
  if (isIos()) return true
  if (typeof navigator === 'undefined') return false
  const ua = navigator.userAgent
  return /iPhone|iPad|iPod/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1)
}

/** True when `target` (an Element or Text/Node inside one) lies within `[data-pinch-zoom]`. */
export function isInsideZoomable(target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object') return false
  const node = target as ClosestLike
  const el = typeof node.closest === 'function' ? node : node.parentElement
  return !!el && typeof el.closest === 'function' && el.closest(PINCH_ZOOM_SELECTOR) !== null
}

const GESTURE_EVENTS = ['gesturestart', 'gesturechange', 'gestureend'] as const

/**
 * Install the document-level iOS pinch-zoom guard. Returns a disposer.
 * Pass `force: true` or a custom `target` in tests.
 */
export function installIosZoomGuard(options?: { target?: EventTarget; force?: boolean }): () => void {
  if (!options?.force && !isIosDevice()) return () => {}
  const target = options?.target ?? (typeof document !== 'undefined' ? document : null)
  if (!target) return () => {}
  const root = typeof document !== 'undefined' && target === document ? document.documentElement : null
  if (root) root.dataset.iosZoomGuard = ''

  const onGesture = (e: Event) => {
    if (!isInsideZoomable(e.target)) e.preventDefault()
  }

  const onTouchMove = (e: Event) => {
    const touches = (e as TouchEvent).touches
    if (touches && touches.length > 1 && !isInsideZoomable(e.target)) {
      e.preventDefault()
    }
  }

  for (const name of GESTURE_EVENTS) {
    target.addEventListener(name, onGesture, { passive: false })
  }
  target.addEventListener('touchmove', onTouchMove, { passive: false })

  return () => {
    for (const name of GESTURE_EVENTS) {
      target.removeEventListener(name, onGesture)
    }
    target.removeEventListener('touchmove', onTouchMove)
    if (root) delete root.dataset.iosZoomGuard
  }
}
