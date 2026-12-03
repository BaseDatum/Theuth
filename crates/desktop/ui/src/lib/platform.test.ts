// `container()` from the webview's UA (31 §7.7, 42 §7): every Tauri shell, then a plain browser.
import { afterEach, expect, test, vi } from 'vitest'
import {
  container,
  deviceName,
  hasWebGL2Support,
  isAndroid,
  isDesktop,
  isIos,
  isIpad,
  isMobile,
  markContainer,
  resetWebGL2SupportCache,
  supports3DViewer,
  viewer3dGate,
} from './platform'

const UA = {
  mac: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
  linux: 'Mozilla/5.0 (X11; Linux aarch64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15',
  windows:
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 Edg/130.0.0.0',
  iphone: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148',
  ipad: 'Mozilla/5.0 (iPad; CPU OS 17_4 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148',
  android:
    'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Mobile Safari/537.36',
  androidTablet:
    'Mozilla/5.0 (Linux; Android 14; Pixel Tablet) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36',
}

function shell(userAgent: string, maxTouchPoints = 0, tauri = true) {
  vi.stubGlobal('window', tauri ? { __TAURI_INTERNALS__: {} } : {})
  vi.stubGlobal('navigator', { userAgent, maxTouchPoints })
}

afterEach(() => {
  resetWebGL2SupportCache()
  vi.unstubAllGlobals()
})

test.each([
  ['macOS WKWebView', UA.mac, 0, 'macos', 'Mac', false],
  ['WebKitGTK', UA.linux, 0, 'linux', 'Linux', false],
  ['WebView2', UA.windows, 0, 'windows', 'Windows', false],
  ['WebView2 with touch (touchscreen, RDP touch redirection)', UA.windows, 10, 'windows', 'Windows', false],
  ['WebKitGTK with touch', UA.linux, 10, 'linux', 'Linux', false],
  ['iPhone', UA.iphone, 5, 'ios', 'iPhone', false],
  ['iPad (Macintosh UA, touch)', UA.mac, 5, 'ios', 'iPad', true],
  ['iPad (iPad UA)', UA.ipad, 5, 'ios', 'iPad', true],
  ['Android WebView (precedes Linux and touch)', UA.android, 5, 'android', 'Android', false],
  ['Android tablet WebView (precedes Linux and touch)', UA.androidTablet, 10, 'android', 'Android', false],
] as const)('%s → %s', (_, ua, touchPoints, expected, name, ipad) => {
  shell(ua, touchPoints)
  expect(container()).toBe(expected)
  expect(isDesktop()).toBe(expected !== 'ios' && expected !== 'android')
  expect(isIos()).toBe(expected === 'ios')
  expect(isAndroid()).toBe(expected === 'android')
  expect(isMobile()).toBe(expected === 'ios' || expected === 'android')
  expect(isIpad()).toBe(ipad)
  expect(deviceName()).toBe(name)
})

test('no __TAURI_INTERNALS__ → web, never desktop or mobile, whatever the UA says', () => {
  for (const ua of Object.values(UA)) {
    shell(ua, 0, false)
    expect(container()).toBe('web')
    expect(isDesktop()).toBe(false)
    expect(isIos()).toBe(false)
    expect(isAndroid()).toBe(false)
    expect(isMobile()).toBe(false)
  }
  shell(UA.windows, 0, false)
  expect(deviceName()).toBe('Edge')
})

test('markContainer: <html data-container> reflects every shell container including android', () => {
  const run = (ua: string, touchPoints: number, tauri = true) => {
    shell(ua, touchPoints, tauri)
    const documentElement = { dataset: {} as DOMStringMap }
    vi.stubGlobal('document', { documentElement })
    markContainer()
    return documentElement.dataset.container
  }
  expect(run(UA.mac, 5)).toBe('ios')
  expect(run(UA.iphone, 5)).toBe('ios')
  expect(run(UA.android, 5)).toBe('android')
  expect(run(UA.mac, 0)).toBe('macos')
  expect(run(UA.windows, 10)).toBe('windows')
  expect(run(UA.linux, 0)).toBe('linux')
  expect(run(UA.mac, 5, false)).toBe('web')
})

test('hasWebGL2Support probes once, releases context, and handles disabled WebGL2', () => {
  const loseContext = vi.fn()
  const getContext = vi.fn(() => ({
    getExtension: vi.fn((name: string) => (name === 'WEBGL_lose_context' ? { loseContext } : null)),
  }))
  vi.stubGlobal('WebGL2RenderingContext', function WebGL2RenderingContext() {})
  vi.stubGlobal('document', { createElement: vi.fn(() => ({ getContext })) })

  expect(hasWebGL2Support()).toBe(true)
  expect(hasWebGL2Support()).toBe(true) // memoized
  expect(getContext).toHaveBeenCalledTimes(1)
  expect(loseContext).toHaveBeenCalledTimes(1)

  resetWebGL2SupportCache()
  vi.stubGlobal('document', { createElement: vi.fn(() => ({ getContext: vi.fn(() => null) })) })
  expect(hasWebGL2Support()).toBe(false)

  resetWebGL2SupportCache()
  vi.stubGlobal('WebGL2RenderingContext', undefined)
  expect(hasWebGL2Support()).toBe(false)
})

test('viewer3dGate: iOS WKWebView prefers viewer when WebGL2 works, falls back with reason when disabled', () => {
  shell(UA.iphone, 5, true)
  const iosOk = viewer3dGate({ webgl2: true })
  expect(iosOk).toEqual({ container: 'ios', webgl2: true, preferViewer: true, reason: null })

  const iosNoGl = viewer3dGate({ webgl2: false })
  expect(iosNoGl.container).toBe('ios')
  expect(iosNoGl.webgl2).toBe(false)
  expect(iosNoGl.preferViewer).toBe(false)
  expect(iosNoGl.reason).toContain('iOS WKWebView')
  expect(iosNoGl.reason).toContain('preview image')

  shell(UA.mac, 0, false)
  const webNoGl = viewer3dGate({ webgl2: false })
  expect(webNoGl.container).toBe('web')
  expect(webNoGl.preferViewer).toBe(false)
  expect(webNoGl.reason).toContain('browser')

  shell(UA.mac, 0, true)
  const macNoGl = viewer3dGate({ webgl2: false })
  expect(macNoGl.container).toBe('macos')
  expect(macNoGl.preferViewer).toBe(false)
  expect(macNoGl.reason).toContain('WebGL2')

  vi.stubGlobal('WebGL2RenderingContext', undefined)
  expect(supports3DViewer()).toBe(false)
})
