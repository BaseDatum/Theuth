import { openUrl } from '@tauri-apps/plugin-opener'

/** Where the UI runs (31 §7.7, 42 §7): a desktop shell (macOS, Linux, Windows), a mobile shell (iOS, Android), or a browser served by the relay. */
export type Container = 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web'

export function container(): Container {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return 'web'
  const ua = navigator.userAgent
  if (/iPhone|iPad/.test(ua)) return 'ios'
  // Android WebView UA contains "Linux; Android ..." and reports touch points: MUST precede /Linux/ and maxTouchPoints.
  if (/Android/.test(ua)) return 'android'
  // The UA decides Windows and Linux BEFORE the touch test: touchscreen laptops and RDP sessions with touch
  // redirection report touch points too (build-B over RDP: 10), and an 'ios' verdict skips the local engine.
  // WebView2: "Windows NT 10.0; Win64; x64".
  if (/Windows NT/.test(ua)) return 'windows'
  // WebKitGTK: "X11; Linux x86_64" (also under Wayland).
  if (/Linux/.test(ua)) return 'linux'
  // iPadOS sends a Macintosh UA; only the touch points tell it from a Mac.
  return navigator.maxTouchPoints > 1 ? 'ios' : 'macos'
}

/** Marks `<html data-container>` once at boot, before the first render, so CSS can key on the shell (the `ios:` variant). */
export function markContainer(): void {
  document.documentElement.dataset.container = container()
}

/** A desktop shell with its own daemon beside it (macOS, Linux, Windows): host paths, native drop, autostart, tray, global shortcuts. */
export const isDesktop = (): boolean => {
  const c = container()
  return c === 'macos' || c === 'linux' || c === 'windows'
}

/** The iOS shell (iPhone or iPad), which now embeds its own local engine. */
export const isIos = (): boolean => container() === 'ios'

/** The Android shell (42 §7). */
export const isAndroid = (): boolean => container() === 'android'

/** A mobile shell (iOS or Android). */
export const isMobile = (): boolean => {
  const c = container()
  return c === 'ios' || c === 'android'
}

/** iPadOS (iPad UA, or Macintosh UA with multi-touch). */
export const isIpad = (): boolean => {
  if (typeof navigator === 'undefined') return false
  const ua = navigator.userAgent
  return /iPad/.test(ua) || (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1)
}

/** Coarse pointer: fingers, not a mouse. */
export const touch = (): boolean => typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches

/**
 * The system browser, whatever the user's link setting says: the OS opener under Tauri, a new tab where `openUrl` is
 * unavailable (a browser). NOT how a clicked link is opened: that is `openLink` (`lib/open-link.ts`), which asks the
 * "Open links in theuth's browser" setting first and ends here. This module is the one home of the raw opener.
 */
export const openSystem = (href: string): void => void openUrl(href).catch(() => window.open(href, '_blank', 'noopener'))

/** `openSystem` that reports a refusal (a privacy-pane deep link the OS rejects) instead of falling back to a tab. */
export const openSystemStrict = (href: string): Promise<void> => openUrl(href)

/** Default device name for pairing: model on iOS, "Android"/"Mac"/"Linux"/"Windows" (the webview cannot see the hostname), else the browser. */
export function deviceName(): string {
  const c = container()
  if (c === 'ios') return /iPhone/.test(navigator.userAgent) ? 'iPhone' : 'iPad'
  if (c === 'android') return 'Android'
  if (c === 'macos') return 'Mac'
  if (c === 'linux') return 'Linux'
  if (c === 'windows') return 'Windows'
  const ua = typeof navigator === 'undefined' ? '' : navigator.userAgent
  for (const b of ['Firefox', 'Edg', 'Chrome', 'Safari']) if (ua.includes(b)) return b === 'Edg' ? 'Edge' : b
  return 'Browser'
}

/** Result of evaluating whether this shell/device should mount the interactive WebGL2 3D viewer (design 236 §6.4, §13 P5). */
export interface Viewer3DCapability {
  container: Container
  webgl2: boolean
  preferViewer: boolean
  reason: string | null
}

let cachedWebGL2Support: boolean | null = null

/**
 * Probe WebGL2 availability once and immediately release the temporary context so the probe
 * never consumes a WKWebView / browser WebGL context slot (design 236 §6.4).
 */
export function hasWebGL2Support(): boolean {
  if (cachedWebGL2Support !== null) return cachedWebGL2Support
  if (typeof document === 'undefined' || typeof WebGL2RenderingContext === 'undefined') {
    cachedWebGL2Support = false
    return false
  }
  try {
    const canvas = document.createElement('canvas')
    const gl = canvas.getContext('webgl2', { failIfMajorPerformanceCaveat: false })
    if (!gl) {
      cachedWebGL2Support = false
      return false
    }
    gl.getExtension('WEBGL_lose_context')?.loseContext()
    cachedWebGL2Support = true
    return true
  } catch {
    cachedWebGL2Support = false
    return false
  }
}

/** Test hook to clear the memoized WebGL2 probe between test cases. */
export function resetWebGL2SupportCache(): void {
  cachedWebGL2Support = null
}

/**
 * Gate for mounting the interactive 3D viewer (`Model3DView` / `Scene3DView`) vs. falling back to
 * the server-rendered preview PNG (design 236 §6.4, §13 P5).
 *
 * On iOS WKWebView, the interactive WebGL2 viewer is preferred whenever WebGL2 is available;
 * if WebGL2 is disabled or unavailable, it falls back to the preview PNG with a shell-specific reason.
 */
export function viewer3dGate(opts?: { webgl2?: boolean; container?: Container }): Viewer3DCapability {
  const c = opts?.container ?? container()
  const webgl2 = opts?.webgl2 ?? hasWebGL2Support()
  if (webgl2) {
    return { container: c, webgl2: true, preferViewer: true, reason: null }
  }
  const reason =
    c === 'ios'
      ? 'WebGL2 is unavailable in iOS WKWebView — showing preview image.'
      : c === 'web'
        ? 'WebGL2 is unavailable in this browser — showing preview image.'
        : 'WebGL2 is unavailable in this view — showing preview image.'
  return { container: c, webgl2: false, preferViewer: false, reason }
}

/** Convenience predicate: true when this shell can mount the interactive WebGL2 3D viewer. */
export const supports3DViewer = (): boolean => viewer3dGate().preferViewer
