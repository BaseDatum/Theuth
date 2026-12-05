/**
 * Memory guard for inline `.html` pages on phones and tablets. A page lives inside the app's own WebView, so on iOS a
 * page heavy enough to get the WebContent process killed (jetsam) takes the whole UI with it: Tauri reloads the
 * WebView and the app reconnects to the engine. Desktop memory limits are far looser, so desktop behaviour is unchanged.
 *
 * What makes a page heavy is mostly nested documents: every `<iframe>` is a full document with its own layout,
 * fonts and backing store — and a nested frame scaled down with a CSS transform is still rasterised at its untransformed
 * size. The 2026-12-05 crash was a 91 KB comparison page with three 1280×4800 `srcdoc` landing pages.
 */
import { isAndroid } from '@/lib/platform'
import { isIosDevice } from '@/lib/ios-zoom-guard'

export type PageWeight = {
  /** UTF-16 length of the page source (close enough to bytes for a threshold). */
  bytes: number
  /** Nested frames at any depth: `<iframe>` in the page, `&lt;iframe` inside an escaped `srcdoc`. */
  frames: number
}

/** A page with this many nested frames is heavy whatever its size. */
export const HEAVY_FRAMES = 2
/** A page with any nested frame is heavy from this size on (the frame is likely a whole embedded page). */
export const HEAVY_FRAME_BYTES = 64 * 1024
/** Any page this large is heavy. */
export const HEAVY_BYTES = 512 * 1024

const FRAME = /<iframe\b|&lt;iframe\b|&amp;lt;iframe\b/gi

export function pageWeight(html: string): PageWeight {
  return { bytes: html.length, frames: html.match(FRAME)?.length ?? 0 }
}

export function isHeavy(w: PageWeight): boolean {
  return w.frames >= HEAVY_FRAMES || (w.frames >= 1 && w.bytes >= HEAVY_FRAME_BYTES) || w.bytes >= HEAVY_BYTES
}

/** A device whose WebView dies under memory pressure: iPhone/iPad (shell or Safari) and Android. */
export function constrainedDevice(): boolean {
  return isIosDevice() || isAndroid() || (typeof navigator !== 'undefined' && /Android/.test(navigator.userAgent))
}

/**
 * What the frame slot shows:
 * - `frame` — the live page;
 * - `gate` — a heavy page on a constrained device the reader has not asked to load: a placeholder with a Load button
 *   (the choice lives in component state, so a crash-reload comes back gated instead of crashing again);
 * - `defer` — a page on a constrained device that is not near the viewport: an empty box at the page's height, so a
 *   long chat never keeps more than the pages around the reader alive.
 */
export type Mount = 'frame' | 'gate' | 'defer'

export function mountPolicy(o: { constrained: boolean; heavy: boolean; armed: boolean; near: boolean }): Mount {
  if (!o.constrained) return 'frame'
  if (o.heavy && !o.armed) return 'gate'
  return o.near ? 'frame' : 'defer'
}

export function describeWeight(w: PageWeight): string {
  const kb = `${Math.max(1, Math.round(w.bytes / 1024))} KB`
  return w.frames > 0 ? `${kb}, ${w.frames} embedded ${w.frames === 1 ? 'page' : 'pages'}` : kb
}
