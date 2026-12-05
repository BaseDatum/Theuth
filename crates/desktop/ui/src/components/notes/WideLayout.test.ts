import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { WIDE_STORAGE_KEY, WideLayoutAction, readWidePref, useWidePreference, writeWidePref } from './WideLayout'

const mem = () => {
  const store = new Map<string, string>()
  return { store, storage: { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) } }
}

let host: HTMLElement
let root: ReturnType<typeof createRoot>
beforeEach(() => {
  localStorage.clear()
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
})

describe('wide layout preference', () => {
  test('storage helpers: off by default, "true" turns it on, unreadable storage means off', () => {
    const { store, storage } = mem()
    expect(readWidePref(storage)).toBe(false)
    writeWidePref(true, storage)
    expect(store.get(WIDE_STORAGE_KEY)).toBe('true')
    expect(readWidePref(storage)).toBe(true)
    writeWidePref(false, storage)
    expect(readWidePref(storage)).toBe(false)
    expect(readWidePref(null)).toBe(false)
    expect(readWidePref({ getItem: () => { throw new Error('denied') } })).toBe(false)
  })

  test('useWidePreference: default false, set true persists, a fresh mount reads true, reset', async () => {
    let api!: ReturnType<typeof useWidePreference>
    const Probe = () => {
      api = useWidePreference()
      return h('span', { 'data-wide': String(api[0]) })
    }
    await act(async () => root.render(h(Probe)))
    expect(api[0]).toBe(false)
    await act(async () => api[1](true))
    expect(api[0]).toBe(true)
    expect(localStorage.getItem(WIDE_STORAGE_KEY)).toBe('true')

    await act(async () => root.unmount())
    root = createRoot(host)
    await act(async () => root.render(h(Probe)))
    expect(api[0]).toBe(true)

    await act(async () => api[1]((prev) => !prev))
    expect(api[0]).toBe(false)
    expect(localStorage.getItem(WIDE_STORAGE_KEY)).toBe('false')
  })
})

describe('WideLayoutAction', () => {
  const Harness = () => {
    const [wide, setWide] = useWidePreference()
    return h(TooltipProvider, null, h(WideLayoutAction, { wide, onToggle: () => setWide((w) => !w) }))
  }
  const button = () => host.querySelector<HTMLButtonElement>('button[aria-label="Wide layout"]')!

  test('aria-pressed follows the click and the persisted preference', async () => {
    await act(async () => root.render(h(Harness)))
    expect(button().getAttribute('aria-pressed')).toBe('false')
    await act(async () => button().click())
    expect(button().getAttribute('aria-pressed')).toBe('true')
    expect(localStorage.getItem(WIDE_STORAGE_KEY)).toBe('true')
  })

  const MAC = { platform: 'MacIntel', userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)' }
  const PC = { platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)' }
  const pressed = () => button().getAttribute('aria-pressed')
  /** Dispatch a keydown from `target`; returns whether the page left it alone (`false` = preventDefault'ed). */
  const press = async (init: KeyboardEventInit, target: EventTarget = document.body) => {
    const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })
    await act(async () => void target.dispatchEvent(e))
    return !e.defaultPrevented
  }
  const cmdShiftU: KeyboardEventInit = { key: 'U', code: 'KeyU', metaKey: true, shiftKey: true }
  const ctrlShiftU: KeyboardEventInit = { key: 'U', code: 'KeyU', ctrlKey: true, shiftKey: true }
  const sources = (): [string, () => HTMLElement][] => [
    ['document', () => document.body],
    ['textarea', () => host.appendChild(document.createElement('textarea'))],
    ['contenteditable', () => {
      const d = document.createElement('div')
      d.setAttribute('contenteditable', 'true')
      return host.appendChild(d)
    }],
  ]
  afterEach(() => void vi.unstubAllGlobals())

  test('⌘⇧U toggles on macOS, from the page, a textarea and a contenteditable; the key is read from `key`, not `code`', async () => {
    vi.stubGlobal('navigator', MAC)
    await act(async () => root.render(h(Harness)))
    for (const [, make] of sources()) {
      const before = pressed()
      expect(await press(cmdShiftU, make())).toBe(false)
      expect(pressed()).not.toBe(before)
    }
    // AZERTY / Dvorak: the key labelled U sits on another physical key.
    const before = pressed()
    expect(await press({ ...cmdShiftU, code: 'KeyH' })).toBe(false)
    expect(pressed()).not.toBe(before)
    // …and a physical KeyU that types another letter is not the chord.
    const stay = pressed()
    expect(await press({ ...cmdShiftU, key: 'H' })).toBe(true)
    expect(pressed()).toBe(stay)
  })

  test('Ctrl+Shift+U toggles elsewhere; Cmd+Shift+U there does not', async () => {
    vi.stubGlobal('navigator', PC)
    await act(async () => root.render(h(Harness)))
    expect(await press(cmdShiftU)).toBe(true)
    expect(pressed()).toBe('false')
    expect(await press(ctrlShiftU)).toBe(false)
    expect(pressed()).toBe('true')
    expect(await press({ ...ctrlShiftU, metaKey: true })).toBe(true)
    expect(pressed()).toBe('true')
  })

  test.each([
    ['Alt+W', { key: 'w', code: 'KeyW', altKey: true }],
    ['Option+W (∑)', { key: '∑', code: 'KeyW', altKey: true }],
    ['Alt+Shift+W', { key: 'W', code: 'KeyW', altKey: true, shiftKey: true }],
    ['plain w', { key: 'w', code: 'KeyW' }],
    ['plain u', { key: 'u', code: 'KeyU' }],
    ['Cmd+U', { key: 'u', code: 'KeyU', metaKey: true }],
    ['Shift+U', { key: 'U', code: 'KeyU', shiftKey: true }],
    ['Cmd+Alt+Shift+U', { ...cmdShiftU, altKey: true }],
  ] satisfies [string, KeyboardEventInit][])('%s neither toggles nor is prevented, wherever typed', async (_name, init) => {
    vi.stubGlobal('navigator', MAC)
    await act(async () => root.render(h(Harness)))
    for (const [, make] of sources()) {
      expect(await press(init, make())).toBe(true)
      expect(pressed()).toBe('false')
    }
  })

  test('already-handled, repeating and composing keydowns are ignored and left alone', async () => {
    vi.stubGlobal('navigator', MAC)
    await act(async () => root.render(h(Harness)))
    expect(await press({ ...cmdShiftU, repeat: true })).toBe(true)
    expect(await press({ ...cmdShiftU, isComposing: true })).toBe(true)
    const handled = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...cmdShiftU })
    const claim = (e: Event) => e.preventDefault()
    document.body.addEventListener('keydown', claim, { once: true })
    await act(async () => void document.body.dispatchEvent(handled))
    expect(pressed()).toBe('false')
  })

  test('the tooltip and aria-keyshortcuts show the real chord for the platform', async () => {
    vi.stubGlobal('navigator', MAC)
    await act(async () => root.render(h(Harness)))
    expect(button().getAttribute('aria-keyshortcuts')).toBe('Meta+Shift+U')
    await act(async () => button().focus())
    expect(document.body.textContent).toContain('Wide layout (⇧⌘U)')
    expect(document.body.textContent).not.toContain('⌥W')

    await act(async () => root.unmount())
    root = createRoot(host)
    vi.stubGlobal('navigator', PC)
    await act(async () => root.render(h(Harness)))
    expect(button().getAttribute('aria-keyshortcuts')).toBe('Control+Shift+U')
    await act(async () => button().focus())
    expect(document.body.textContent).toContain('Wide layout (Ctrl+Shift+U)')
  })
})
