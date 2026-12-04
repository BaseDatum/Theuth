import '../components/settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'

const mockInvoke = vi.fn().mockResolvedValue(1)
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}))

import { desktopZoomActionFromKey, useHotkeys, workspaceIndexFromKey } from './hotkeys'
import { fallback, useShortcuts } from './shortcuts'

function Host() {
  useHotkeys()
  return createElement('input', { 'data-test-input': '' })
}

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')
const origTouchPoints = Object.getOwnPropertyDescriptor(Navigator.prototype, 'maxTouchPoints')

function setPlatform(mac: boolean, opts?: { tauri?: boolean; ios?: boolean }) {
  Object.defineProperty(navigator, 'platform', { configurable: true, value: mac ? 'MacIntel' : 'Linux x86_64' })
  Object.defineProperty(navigator, 'userAgent', {
    configurable: true,
    value: opts?.ios ? 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)' : mac ? 'Macintosh' : 'X11; Linux x86_64',
  })
  Object.defineProperty(navigator, 'maxTouchPoints', { configurable: true, value: opts?.ios ? 5 : 0 })
  if (opts?.tauri) {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
  } else {
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  }
}

let unmount = async () => {}

async function mountHost() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(createElement(Host)))
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return host
}

beforeEach(() => {
  mockInvoke.mockClear()
  setPlatform(true)
  useShortcuts.setState({
    chords: {
      ...useShortcuts.getState().chords,
      dictate: fallback('dictate'),
      'workspace-switcher': fallback('workspace-switcher'),
      'new-workspace': fallback('new-workspace'),
    },
  })
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
  if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
  if (origTouchPoints) Object.defineProperty(Navigator.prototype, 'maxTouchPoints', origTouchPoints)
})

test('workspaceIndexFromKey maps Mod+1..9 to 0..8 on macOS and non-macOS and ignores invalid modifiers/keys', () => {
  setPlatform(true)
  for (let d = 1; d <= 9; d++) {
    expect(
      workspaceIndexFromKey({ code: `Digit${d}`, key: String(d), metaKey: true, ctrlKey: false, shiftKey: false, altKey: false }),
    ).toBe(d - 1)
  }
  expect(workspaceIndexFromKey({ code: 'Digit0', key: '0', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBeNull()
  expect(workspaceIndexFromKey({ code: 'Digit1', key: '1', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false })).toBeNull()
  expect(workspaceIndexFromKey({ code: 'Digit1', key: '1', metaKey: true, ctrlKey: false, shiftKey: false, altKey: true })).toBeNull()
  expect(workspaceIndexFromKey({ code: 'Digit1', key: '1', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false })).toBeNull()

  setPlatform(false)
  for (let d = 1; d <= 9; d++) {
    expect(
      workspaceIndexFromKey({ code: `Digit${d}`, key: String(d), metaKey: false, ctrlKey: true, shiftKey: false, altKey: false }),
    ).toBe(d - 1)
  }
  expect(workspaceIndexFromKey({ code: 'Digit1', key: '1', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBeNull()
})

test('useHotkeys dispatches workspace switch (⌘1..⌘9), switcher (⌘`), and new workspace (⌘⇧N) even while focused in an input', async () => {
  const host = await mountHost()
  const input = host.querySelector('input')!
  const switched = vi.fn()
  const switcher = vi.fn()
  const created = vi.fn()
  const onSwitch = (e: Event) => switched((e as CustomEvent<{ index: number }>).detail.index)
  window.addEventListener('theuth:switch-workspace', onSwitch)
  window.addEventListener('theuth:workspace-switcher', switcher)
  window.addEventListener('theuth:new-workspace', created)
  try {
    const e1 = new KeyboardEvent('keydown', { code: 'Digit3', key: '3', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e1)
    expect(switched).toHaveBeenCalledExactlyOnceWith(2)
    expect(e1.defaultPrevented).toBe(true)

    const e2 = new KeyboardEvent('keydown', { code: 'Backquote', key: '`', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e2)
    expect(switcher).toHaveBeenCalledTimes(1)
    expect(e2.defaultPrevented).toBe(true)

    const e3 = new KeyboardEvent('keydown', { code: 'KeyN', key: 'N', metaKey: true, shiftKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e3)
    expect(created).toHaveBeenCalledTimes(1)
    expect(e3.defaultPrevented).toBe(true)
  } finally {
    window.removeEventListener('theuth:switch-workspace', onSwitch)
    window.removeEventListener('theuth:workspace-switcher', switcher)
    window.removeEventListener('theuth:new-workspace', created)
  }
})

test('desktopZoomActionFromKey matches Mod+=/+/-/0 and numpad on macOS and non-macOS', () => {
  setPlatform(true)
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '=', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('in')
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '+', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false })).toBe('in')
  expect(desktopZoomActionFromKey({ code: 'NumpadAdd', key: '+', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('in')
  expect(desktopZoomActionFromKey({ code: 'Minus', key: '-', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('out')
  expect(desktopZoomActionFromKey({ code: 'NumpadSubtract', key: '-', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('out')
  expect(desktopZoomActionFromKey({ code: 'Digit0', key: '0', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('reset')
  expect(desktopZoomActionFromKey({ code: 'Numpad0', key: '0', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBe('reset')
  // Reject wrong modifiers
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '=', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false })).toBeNull()
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '=', metaKey: true, ctrlKey: false, shiftKey: false, altKey: true })).toBeNull()
  expect(desktopZoomActionFromKey({ code: 'Minus', key: '_', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false })).toBeNull()
  expect(desktopZoomActionFromKey({ code: 'Digit0', key: ')', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false })).toBeNull()

  setPlatform(false)
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '=', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false })).toBe('in')
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '+', metaKey: false, ctrlKey: true, shiftKey: true, altKey: false })).toBe('in')
  expect(desktopZoomActionFromKey({ code: 'Minus', key: '-', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false })).toBe('out')
  expect(desktopZoomActionFromKey({ code: 'Digit0', key: '0', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false })).toBe('reset')
  expect(desktopZoomActionFromKey({ code: 'Equal', key: '=', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false })).toBeNull()
})

test('useHotkeys invokes desktop_zoom on desktop Tauri (even inside inputs) and ignores on web/iOS', async () => {
  // Desktop Linux (no native menu bar)
  setPlatform(false, { tauri: true })
  let host = await mountHost()
  let input = host.querySelector('input')!
  const zoomIn = new KeyboardEvent('keydown', { code: 'Equal', key: '=', ctrlKey: true, bubbles: true, cancelable: true })
  input.dispatchEvent(zoomIn)
  expect(zoomIn.defaultPrevented).toBe(true)
  expect(mockInvoke).toHaveBeenLastCalledWith('desktop_zoom', { action: 'in' })

  const zoomOut = new KeyboardEvent('keydown', { code: 'Minus', key: '-', ctrlKey: true, bubbles: true, cancelable: true })
  input.dispatchEvent(zoomOut)
  expect(zoomOut.defaultPrevented).toBe(true)
  expect(mockInvoke).toHaveBeenLastCalledWith('desktop_zoom', { action: 'out' })

  const zoomReset = new KeyboardEvent('keydown', { code: 'Digit0', key: '0', ctrlKey: true, bubbles: true, cancelable: true })
  input.dispatchEvent(zoomReset)
  expect(zoomReset.defaultPrevented).toBe(true)
  expect(mockInvoke).toHaveBeenLastCalledWith('desktop_zoom', { action: 'reset' })
  await unmount()

  // Plain web browser: must NOT intercept (browser handles its own zoom)
  mockInvoke.mockClear()
  setPlatform(false, { tauri: false })
  host = await mountHost()
  input = host.querySelector('input')!
  const webEvent = new KeyboardEvent('keydown', { code: 'Equal', key: '=', ctrlKey: true, bubbles: true, cancelable: true })
  input.dispatchEvent(webEvent)
  expect(webEvent.defaultPrevented).toBe(false)
  expect(mockInvoke).not.toHaveBeenCalled()
  await unmount()

  // iOS Tauri: must NOT invoke desktop_zoom
  mockInvoke.mockClear()
  setPlatform(true, { tauri: true, ios: true })
  host = await mountHost()
  input = host.querySelector('input')!
  const iosEvent = new KeyboardEvent('keydown', { code: 'Equal', key: '=', metaKey: true, bubbles: true, cancelable: true })
  input.dispatchEvent(iosEvent)
  expect(iosEvent.defaultPrevented).toBe(false)
  expect(mockInvoke).not.toHaveBeenCalled()
})

test('useHotkeys dispatches theuth:dictate on ⌘D (not ⌃D) on macOS even in an input and calls preventDefault', async () => {
  setPlatform(true)
  const host = await mountHost()
  const input = host.querySelector('input')!
  const dictated = vi.fn()
  window.addEventListener('theuth:dictate', dictated)
  try {
    // ⌃D must NOT trigger dictation on macOS (leaves native deleteForward: alone)
    const ctrlD = new KeyboardEvent('keydown', { code: 'KeyD', key: 'd', ctrlKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(ctrlD)
    expect(dictated).not.toHaveBeenCalled()
    expect(ctrlD.defaultPrevented).toBe(false)

    // ⌘D triggers dictation and prevents WebView/browser default
    const cmdD = new KeyboardEvent('keydown', { code: 'KeyD', key: 'd', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(cmdD)
    expect(dictated).toHaveBeenCalledTimes(1)
    expect(cmdD.defaultPrevented).toBe(true)
  } finally {
    window.removeEventListener('theuth:dictate', dictated)
  }
})

test('touch device with physical modifier (iPad hardware keyboard) allows ⌘1..9, ⌘`, and ⌘⇧N while leaving ⌘0 to zoom', async () => {
  const origMatchMedia = window.matchMedia
  window.matchMedia = vi.fn((query: string) => ({
    matches: query === '(pointer: coarse)',
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  })) as unknown as typeof window.matchMedia
  setPlatform(true, { ios: true })

  const switched = vi.fn()
  const switcher = vi.fn()
  const created = vi.fn()
  const onSwitch = (e: Event) => switched((e as CustomEvent<{ index: number }>).detail.index)
  window.addEventListener('theuth:switch-workspace', onSwitch)
  window.addEventListener('theuth:workspace-switcher', switcher)
  window.addEventListener('theuth:new-workspace', created)
  try {
    const host = await mountHost()
    const input = host.querySelector('input')!

    const e1 = new KeyboardEvent('keydown', { code: 'Digit1', key: '1', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e1)
    expect(switched).toHaveBeenLastCalledWith(0)
    expect(e1.defaultPrevented).toBe(true)

    const e2 = new KeyboardEvent('keydown', { code: 'Digit2', key: '2', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e2)
    expect(switched).toHaveBeenLastCalledWith(1)
    expect(e2.defaultPrevented).toBe(true)

    switched.mockClear()
    const e0 = new KeyboardEvent('keydown', { code: 'Digit0', key: '0', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(e0)
    expect(switched).not.toHaveBeenCalled()

    const eBack = new KeyboardEvent('keydown', { code: 'Backquote', key: '`', metaKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(eBack)
    expect(switcher).toHaveBeenCalledTimes(1)
    expect(eBack.defaultPrevented).toBe(true)

    const eNew = new KeyboardEvent('keydown', { code: 'KeyN', key: 'N', metaKey: true, shiftKey: true, bubbles: true, cancelable: true })
    input.dispatchEvent(eNew)
    expect(created).toHaveBeenCalledTimes(1)
    expect(eNew.defaultPrevented).toBe(true)
  } finally {
    window.removeEventListener('theuth:switch-workspace', onSwitch)
    window.removeEventListener('theuth:workspace-switcher', switcher)
    window.removeEventListener('theuth:new-workspace', created)
    window.matchMedia = origMatchMedia
  }
})
