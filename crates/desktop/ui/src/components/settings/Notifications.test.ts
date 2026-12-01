import './test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL, type Engine, useEngines } from '@/link/engines'
import { usePush } from '@/lib/push'

const mockSetPushEnabled = vi.hoisted(() => vi.fn(async (_on: boolean) => undefined))
const mockSetPushTurns = vi.hoisted(() => vi.fn(async (_on: boolean) => undefined))

vi.mock('@/lib/push', async (actual) => {
  const mod = await actual<typeof import('@/lib/push')>()
  return {
    ...mod,
    setPushEnabled: mockSetPushEnabled,
    setPushTurns: mockSetPushTurns,
  }
})

import { Notifications, PUSH_DISCLOSURE } from './Notifications'

function eng(id: string, name: string, pairedAt = 1000): Engine {
  return { id, name, relayHost: 'relay.theuth.io', secure: true, pairedAt, lastSeen: 1000, order: 0, kind: 'mesh' }
}

let root: Root | null = null

beforeEach(() => {
  vi.clearAllMocks()
  useEngines.setState({ engines: [], active: LOCAL, hydrated: true })
  usePush.setState({ reg: undefined, off: false, turns: true, states: {}, hashes: {} })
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

test('Notifications tab shows push-only relay disclosure and per-engine statuses without local notification claim', () => {
  useEngines.setState({
    engines: [eng('e1', 'Home Mesh'), eng('e2', 'Self-Hosted'), eng('e3', 'Old Node')],
    active: LOCAL,
    hydrated: true,
  })
  usePush.setState({
    off: false,
    turns: true,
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
  expect(text).toContain('only from your paired engines through their relay')
  expect(text).toContain('Home Mesh')
  expect(text).toContain('Active')
  expect(text).toContain('Self-Hosted')
  expect(text).toContain("This relay can't send notifications")
  expect(text).toContain('Old Node')
  expect(text).toContain('Update engine for push notifications')
  expect(text).not.toContain('posts local notifications')
})

test('Push notifications and Turn finished switches toggle setPushEnabled and setPushTurns', async () => {
  const host = mountNotifications()

  const pushSw = host.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Push notifications"]')
  const turnsSw = host.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Turn finished"]')
  expect(pushSw).toBeTruthy()
  expect(pushSw?.getAttribute('aria-checked')).toBe('true')
  expect(turnsSw).toBeTruthy()
  expect(turnsSw?.getAttribute('aria-checked')).toBe('true')
  expect(turnsSw?.disabled).toBe(false)

  await act(async () => {
    turnsSw!.click()
  })
  expect(mockSetPushTurns).toHaveBeenCalledWith(false)

  await act(async () => {
    pushSw!.click()
  })
  expect(mockSetPushEnabled).toHaveBeenCalledWith(false)
})

test('Turn finished switch is disabled while push notifications are off', () => {
  usePush.setState({ off: true, turns: true })
  const host = mountNotifications()
  const turnsSw = host.querySelector<HTMLButtonElement>('[role="switch"][aria-label="Turn finished"]')
  expect(turnsSw?.disabled).toBe(true)
})
