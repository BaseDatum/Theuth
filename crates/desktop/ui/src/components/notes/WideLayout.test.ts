import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test } from 'vitest'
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

  test('Alt+W toggles; a plain W or Alt+Shift+W does not', async () => {
    await act(async () => root.render(h(Harness)))
    const press = (init: KeyboardEventInit) => act(async () => void window.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })))
    await press({ code: 'KeyW', key: 'w' })
    await press({ code: 'KeyW', key: 'W', altKey: true, shiftKey: true })
    expect(button().getAttribute('aria-pressed')).toBe('false')
    await press({ code: 'KeyW', key: '∑', altKey: true })
    expect(button().getAttribute('aria-pressed')).toBe('true')
    await press({ code: 'KeyW', key: '∑', altKey: true })
    expect(button().getAttribute('aria-pressed')).toBe('false')
  })
})
