import '../components/settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useHotkeys, workspaceIndexFromKey } from './hotkeys'
import { fallback, useShortcuts } from './shortcuts'

function Host() {
  useHotkeys()
  return createElement('input', { 'data-test-input': '' })
}

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')

function setPlatform(mac: boolean) {
  Object.defineProperty(navigator, 'platform', { configurable: true, value: mac ? 'MacIntel' : 'Linux x86_64' })
  Object.defineProperty(navigator, 'userAgent', { configurable: true, value: mac ? 'Macintosh' : 'X11; Linux x86_64' })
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
  setPlatform(true)
  useShortcuts.setState({
    chords: {
      ...useShortcuts.getState().chords,
      'workspace-switcher': fallback('workspace-switcher'),
      'new-workspace': fallback('new-workspace'),
    },
  })
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
  if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
  if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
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
