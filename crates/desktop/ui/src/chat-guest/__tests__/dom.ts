// Test-only DOM for the chat-guest security tests: jsdom on the guest origin (`https://chat.<host>/c/`), so `location`,
// `history.replaceState` and the two storages behave as on the real page. Import it FIRST, before React or any guest
// module. The repo's jsdom lives under packages/apps.
import { createRequire } from 'node:module'

const { JSDOM } = createRequire(import.meta.url)('../../../../../../packages/apps/node_modules/jsdom')

export const ORIGIN = 'https://chat.sky.example'
const dom = new JSDOM('<!doctype html><html><head></head><body><div id="root"></div></body></html>', {
  url: `${ORIGIN}/c/`,
  pretendToBeVisual: true,
})
export const window = dom.window as Window & typeof globalThis

window.matchMedia = ((q: string) => ({
  matches: false,
  media: q,
  onchange: null,
  addEventListener() {},
  removeEventListener() {},
  addListener() {},
  removeListener() {},
  dispatchEvent: () => false,
})) as unknown as typeof window.matchMedia
window.HTMLCanvasElement.prototype.getContext = (() => null) as never
Object.assign(globalThis, {
  window,
  self: window,
  document: window.document,
  IS_REACT_ACT_ENVIRONMENT: true,
  ResizeObserver: class {
    observe() {}
    unobserve() {}
    disconnect() {}
  },
})

const events = ['Event', 'CustomEvent', 'UIEvent', 'KeyboardEvent', 'MouseEvent', 'PointerEvent', 'FocusEvent', 'InputEvent']
for (let o: object | null = window; o && o !== Object.prototype; o = Object.getPrototypeOf(o))
  for (const k of Object.getOwnPropertyNames(o))
    if (!(k in globalThis) || events.includes(k))
      Object.defineProperty(globalThis, k, {
        configurable: true,
        get: () => {
          const v = (window as unknown as Record<string, unknown>)[k]
          return typeof v === 'function' && !/^[A-Z]/.test(k) ? (v as (...a: unknown[]) => unknown).bind(window) : v
        },
        set: (value) => Object.defineProperty(globalThis, k, { value, writable: true, configurable: true }),
      })

// Node ≥ 22 ships its own `localStorage`/`sessionStorage`/`location`-less globals: always use the page's.
for (const k of ['localStorage', 'sessionStorage', 'location', 'history', 'DOMParser', 'navigator'] as const)
  Object.defineProperty(globalThis, k, { configurable: true, get: () => (window as unknown as Record<string, unknown>)[k] })

/** Parse rendered markup into an inert document for attribute-level assertions. */
export function parse(html: string): Document {
  return new window.DOMParser().parseFromString(`<!doctype html><body>${html}</body>`, 'text/html')
}
