// Persists the last in-app route per engine in localStorage so a cold launch of a paired app can render
// immediately on the last known route while the connection establishes in the background.

const STORAGE_KEY = 'theuth.last-route'

const storage = (): Storage | null => {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

/** Routes that belong to a live workspace and are safe to restore on cold launch (never pairing, aux windows, or guest shares). */
export function isRestorableRoute(pathname: string): boolean {
  if (!pathname.startsWith('/') || pathname === '/') return false
  if (pathname === '/link' || pathname.startsWith('/link/')) return false
  if (pathname === '/island' || pathname.startsWith('/island/')) return false
  if (pathname === '/overlay' || pathname.startsWith('/overlay/')) return false
  if (pathname === '/d' || pathname.startsWith('/d/')) return false
  return true
}

function readMap(): Record<string, string> {
  const s = storage()
  if (!s) return {}
  try {
    const raw = s.getItem(STORAGE_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: Record<string, string> = {}
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === 'string') out[k] = v
    }
    return out
  } catch {
    return {}
  }
}

function writeMap(map: Record<string, string>): void {
  const s = storage()
  if (!s) return
  try {
    s.setItem(STORAGE_KEY, JSON.stringify(map))
  } catch {
    // Storage quota or restricted webview — ignore cleanly.
  }
}

/** Remember `href` as the last route visited under `engine` when `pathname` is restorable. */
export function saveLastRoute(engine: string, pathname: string, href = pathname): void {
  if (!engine || !isRestorableRoute(pathname) || !href.startsWith('/')) return
  const map = readMap()
  if (map[engine] === href) return
  map[engine] = href
  writeMap(map)
}

/** Last persisted route for `engine`, or `null` if none (or invalid). */
export function loadLastRoute(engine: string): string | null {
  if (!engine) return null
  const href = readMap()[engine]
  if (typeof href !== 'string' || !href.startsWith('/')) return null
  const pathname = href.split(/[?#]/, 1)[0] ?? ''
  return isRestorableRoute(pathname) ? href : null
}

/** Whether `engine` has a persisted last route from a prior run. */
export const hasLastRoute = (engine: string): boolean => loadLastRoute(engine) !== null

/** Drop a forgotten/removed engine's saved route. */
export function forgetLastRoute(engine: string): void {
  const map = readMap()
  if (!(engine in map)) return
  delete map[engine]
  writeMap(map)
}
