import './test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, type Engine, useEngines } from '@/link/engines'
import { usePush } from '@/lib/push'

const mockSetPushEnabled = vi.hoisted(() => vi.fn(async (_on: boolean) => undefined))
const mockIsIos = vi.hoisted(() => vi.fn(() => true))

vi.mock('@/lib/push', async (actual) => {
  const mod = await actual<typeof import('@/lib/push')>()
  return {
    ...mod,
    setPushEnabled: mockSetPushEnabled,
  }
})
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return {
    ...mod,
    isIos: () => mockIsIos(),
  }
})

import { Notifications, PUSH_DISCLOSURE } from './Notifications'

function eng(id: string, name: string, pairedAt = 1000): Engine {
  return { id, name, relayHost: 'relay.theuth.io', secure: true, pairedAt, lastSeen: 1000, order: 0, kind: 'mesh' }
}

let root: Root | null = null

beforeEach(() => {
  vi.clearAllMocks()
  mockIsIos.mockReturnValue(true)
  useEngines.setState({ engines: [], active: LOCAL, hydrated: true })
  usePush.setState({ reg: undefined, off: false, states: {}, hashes: {} })
})

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.innerHTML = ''
})

function mountNotifications(): HTMLDivElement {
  const host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  act(() => root!.render(h(Notifications)))
  return host
}

test('Notifications tab shows disclosure, per-engine statuses, and iOS local note', () => {
  useEngines.setState({
    engines: [eng('e1', 'Home Mesh'), eng('e2', 'Self-Hosted'), eng('e3', 'Old Node')],
    active: LOCAL,
    hydrated: true,
  })
  usePush.setState({
    off: false,
    reg: { family: 1, token: 'aa'.repeat(32), app: 'io.theuth.ios', sandbox: true },
    states: {
      e1: { enabled: true, relay_push: true },
      e2: { enabled: true, relay_push: false },
      e3: 'unsupported',
    },
    hashes: {},
  })

  const host = mountNotifications()
  const text = host.textContent ?? ''
  expect(text).toContain(PUSH_DISCLOSURE)
  expect(text).toContain('Home Mesh')
  expect(text).toContain('Active')
  expect(text).toContain('Self-Hosted')
  expect(text).toContain("This relay can't send notifications")
  expect(text).toContain('Old Node')
  expect(text).toContain('Update engine for push notifications')
  expect(text).toContain('runs locally on this device')

  act(() => root?.unmount())
  root = null
  document.body.innerHTML = ''

  mockIsIos.mockReturnValue(false)
  const androidHost = mountNotifications()
  expect(androidHost.textContent ?? '').not.toContain('runs locally on this device')
})

test('Push notifications switch toggles setPushEnabled', async () => {
  const host = mountNotifications()

  const sw = host.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Push notifications"]')
  expect(sw).toBeTruthy()
  expect(sw?.getAttribute('aria-checked')).toBe('true')

  await act(async () => {
    sw!.click()
  })
  expect(mockSetPushEnabled).toHaveBeenCalledWith(false)
})
