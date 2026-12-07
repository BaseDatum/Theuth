// Test-only: a phone that rotates. `matchMedia` answers the app's two layout queries from the window size
// (`useIsMobile`: `max-width: 767px`; `usePointerCoarse`: `pointer: coarse`, true for a finger at any width) and
// `rotate` fires every subscribed `change` listener, as WKWebView does when the orientation flips.
import { act } from 'react'

type Listener = () => void
const MOBILE = /max-width:\s*(\d+)px/

export function phone(size: { w: number; h: number }) {
  const original = window.matchMedia
  const listeners = new Set<Listener>()
  window.matchMedia = ((query: string) => {
    const max = MOBILE.exec(query)
    return {
      get matches() {
        return max ? size.w <= Number(max[1]) : query.includes('pointer: coarse')
      },
      media: query,
      onchange: null,
      addEventListener: (_: string, cb: Listener) => listeners.add(cb),
      removeEventListener: (_: string, cb: Listener) => listeners.delete(cb),
      addListener() {},
      removeListener() {},
      dispatchEvent: () => false,
    }
  }) as unknown as typeof window.matchMedia
  return {
    /** Portrait `w`x`h` → landscape and back, whatever the next size is: resize, `change`, then a frame's worth of effects. */
    async rotate(w: number, h: number) {
      size.w = w
      size.h = h
      Object.assign(window, { innerWidth: w, innerHeight: h })
      await act(async () => {
        for (const cb of [...listeners]) cb()
        window.dispatchEvent(new Event('resize'))
        window.dispatchEvent(new Event('orientationchange'))
      })
    },
    restore() {
      window.matchMedia = original
    },
  }
}
