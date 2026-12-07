import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'

const { listeners, windowCalls } = vi.hoisted(() => ({
  listeners: new Map<string, (e: { payload: unknown }) => void>(),
  windowCalls: [] as string[],
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }))
vi.mock('@tauri-apps/api/webviewWindow', () => ({ WebviewWindow: class {} }))
vi.mock('@tauri-apps/api/event', () => ({
  emitTo: vi.fn(),
  listen: vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    listeners.set(event, cb)
    return () => void listeners.delete(event)
  }),
}))
// The popped window the page lives in: ⌥⌘W must close exactly this one, as the red button does.
vi.mock('@tauri-apps/api/window', () => ({
  Window: class {},
  getCurrentWindow: () => ({
    label: 'popout-terminal-eng-1-sh-1',
    close: async () => void windowCalls.push('close'),
    hide: async () => void windowCalls.push('hide'),
    destroy: async () => void windowCalls.push('destroy'),
  }),
}))

import { closePopoutOnMenuCloseTile } from '@/lib/popout'

const pressCloseTile = () => listeners.get('menu:close-tile')!({ payload: null })

beforeEach(() => {
  listeners.clear()
  windowCalls.length = 0
  Object.assign(window, { __TAURI_INTERNALS__: {} })
})
afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
})

test('⌥⌘W (menu:close-tile) in a popped window closes that window through closePopout, not hide or destroy', async () => {
  const off = closePopoutOnMenuCloseTile()
  await Promise.resolve()
  pressCloseTile()
  await Promise.resolve()
  expect(windowCalls).toEqual(['close'])
  off()
})

test('the listener is gone once its window component unmounts: a later ⌥⌘W closes nothing', async () => {
  const off = closePopoutOnMenuCloseTile()
  await Promise.resolve()
  off()
  await Promise.resolve()
  expect(listeners.has('menu:close-tile')).toBe(false)
  expect(windowCalls).toEqual([])
})
