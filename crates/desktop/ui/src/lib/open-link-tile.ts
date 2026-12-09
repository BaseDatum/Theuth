// The tile half of the link router (`open-link.ts`): `App` registers `openTile` with `installLinks`.
//
// Which chat owns the tile: the chat the user is in. `usePanes.focused` is the chat of the route (`/c/$id`: the route
// keeps the URL on it) and stays the last active chat when the user moves to another page. On a desktop or iPad that
// chat must be laid out here (a page without panes, Settings, has none: the link then opens in the system browser,
// since a tile placed behind that page would never show); on a phone a `PhoneWebView` must be mounted.
//
// The tile is what `show_web` makes (`web-arrival.ts`): same id (`sha256(session ‖ "\n" ‖ origin)`, 205 D4), so a second
// link to an origin navigates the tile that is open (a popped-out window included) and a later `show_web` of that origin
// reuses it; `webViewOpened` places it beside the chat, or full screen on a phone (`PhoneWebView`, whose chrome comes
// from `ui/safe-chrome`). The native view is created by the tile's own frame when it mounts (`WebFrame`, `PhoneWebView`
// attach), so no engine call is needed to open it; the frame then reports its address to the engine with the existing
// `web_view_state` (a tile the engine never listed: it is left out of `open_tiles`, as every client-only tile is).
// Where the shell has no native web views (a browser, Android) there is no tile to open: the system browser.

import { isMobileLayout } from '@/hooks/use-mobile'
import { useEngines } from '@/link/engines'
import { usePanes } from '@/lib/panes'
import { phoneHosted, remoteLoopback, webViewOpened } from '@/lib/web-arrival'
import { nativeWebViews } from '@/lib/web-view-native'
import { sha256 } from '@/lib/webcrypto-fallback'

/** `host[:port]` and origin of an http(s) address, or `null` when it is not one. */
function hostOf(href: string): { host: string; origin: string } | null {
  if (!/^https?:\/\//i.test(href)) return null
  try {
    const u = new URL(href)
    return u.hostname === '' ? null : { host: u.host, origin: u.origin }
  } catch {
    return null
  }
}

/** The engine's frame id (205 D4): the first 16 hex of `sha256(session ‖ "\n" ‖ origin)`. */
export function tileId(session: string, origin: string): string {
  const bytes = sha256(new TextEncoder().encode(`${session}\n${origin}`))
  return Array.from(new Uint8Array(bytes).subarray(0, 8), (b) => b.toString(16).padStart(2, '0')).join('')
}

/** The chat that owns a tile opened now, or `null` when no chat surface is on screen to hold one. */
export function tileSession(): string | null {
  const { focused, leaves } = usePanes.getState()
  if (focused === null) return null
  if (isMobileLayout()) return phoneHosted() ? focused : null
  return leaves.includes(focused) ? focused : null
}

/** Open `href` in a tile when the shell and the screen allow it; whether it did. */
export function openTile(href: string): boolean {
  if (!nativeWebViews()) return false
  const at = hostOf(href)
  const session = tileSession()
  if (!at || session === null || remoteLoopback(useEngines.getState().active, href)) return false
  webViewOpened({ id: tileId(session, at.origin), session, url: href, title: at.host }, true, { user: true })
  return true
}
