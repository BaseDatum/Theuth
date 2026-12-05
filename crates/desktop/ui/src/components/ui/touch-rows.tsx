import { createContext, useContext } from 'react'

/** Radix's `collisionPadding` shape. */
type Padding = { top: number; right: number; bottom: number; left: number }

/**
 * Touch rows: a form that is a phone sheet provides `true`, and the popover rows it opens (`CommandItem`, `SelectItem`)
 * are 44 px tall. A popover renders in a portal, so the form's own `[&_button]:min-h-11` selector never reaches it;
 * React context does. Off by default, so no other surface changes.
 *
 * The same flag keeps those popovers below the status bar: their max-height class subtracts `env(safe-area-inset-top)`
 * (`TOUCH_POPOVER_CAP`, `TOUCH_SELECT_CAP`) and `useTouchCollisionPadding` gives Radix the inset in px, because the
 * flip-to-top placement is computed in JS and a CSS cap alone cannot stop a tall popover from reaching y=0.
 */
const TouchRows = createContext(false)

export const TouchRowsProvider = TouchRows.Provider
export const useTouchRows = (): boolean => useContext(TouchRows)

/** Gap kept between a popover and the viewport edge (Radix's default for popovers is 8, for selects 10). */
export const TOUCH_EDGE_GAP = 8

/** A popover's height cap in a touch form: the room Radix reports (it honours the collision padding) and the keyboard-aware band under the status bar. */
export const TOUCH_POPOVER_CAP =
  'flex max-h-[min(var(--radix-popover-content-available-height),calc(var(--visible-band,100dvh)-env(safe-area-inset-top)-1rem))] flex-col'
export const TOUCH_SELECT_CAP =
  'max-h-[min(var(--radix-select-content-available-height),calc(var(--visible-band,100dvh)-env(safe-area-inset-top)-2rem))]'

let probed: { key: string; px: number } | null = null

/** `env(safe-area-inset-top)` in px, read through a 0-size probe (CSS env() has no JS API). Cached per window size: an orientation change re-reads it. */
export function safeAreaTopPx(): number {
  if (typeof document === 'undefined') return 0
  const key = `${window.innerWidth}x${window.innerHeight}`
  if (probed?.key === key) return probed.px
  const probe = document.createElement('div')
  probe.style.cssText = 'position:fixed;top:0;left:0;width:0;height:0;visibility:hidden;pointer-events:none;padding-top:env(safe-area-inset-top,0px)'
  document.body.append(probe)
  const px = Number.parseFloat(getComputedStyle(probe).paddingTop) || 0
  probe.remove()
  probed = { key, px }
  return px
}

/** Radix collision padding for a popover in a touch form: the status bar's inset plus the edge gap on top. `undefined` elsewhere (the primitive's own default). */
export function useTouchCollisionPadding(): Padding | undefined {
  const touch = useTouchRows()
  if (!touch) return undefined
  return { top: safeAreaTopPx() + TOUCH_EDGE_GAP, right: TOUCH_EDGE_GAP, bottom: TOUCH_EDGE_GAP, left: TOUCH_EDGE_GAP }
}
