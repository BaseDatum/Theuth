import '@/components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { usePublicShares } from '@/store/public-shares'
import type { Share } from './wire'

const mockNotifyIfHidden = vi.hoisted(() => vi.fn())
const mockShareTray = vi.hoisted(() => vi.fn(async (_n: number) => undefined))
const mockOnShareStoppedAll = vi.hoisted(() => vi.fn(async () => () => {}))

vi.mock('@/lib/os-notify', () => ({ notifyIfHidden: mockNotifyIfHidden }))
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return { ...mod, isDesktop: () => true }
})
vi.mock('@/lib/tauri', () => ({
  shareTray: mockShareTray,
  onShareStoppedAll: mockOnShareStoppedAll,
}))

import { PublicShareHost } from './PublicShareHost'

const share = (id: string, over: Partial<Share> = {}): Share => ({
  id,
  engine: 'e1',
  edge: 'edge1',
  domain: 'tun.zip',
  host: `${id}.sky.tun.zip`,
  path: '/',
  url: `https://${id}.sky.tun.zip/`,
  source: { port: 5173 },
  access: 'public',
  interstitial: true,
  created_ms: 1,
  live_ms: 1,
  expires_ms: Date.now() + 600_000,
  created_by: 'settings',
  approved_by: { approval_id: '', surface: '' },
  state: 'live',
  stopped_ms: null,
  stopped_by: null,
  ...over,
})

let root: Root | undefined

beforeEach(() => {
  vi.clearAllMocks()
  usePublicShares.getState().reset()
})

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  document.body.innerHTML = ''
  usePublicShares.getState().reset()
})

test('PublicShareHost updates tray count and never raises local OS notifications on newly live share or first visitor', async () => {
  const el = document.createElement('div')
  document.body.append(el)
  root = createRoot(el)
  await act(async () => root!.render(h(PublicShareHost)))

  act(() => {
    usePublicShares.getState().replace([])
    usePublicShares.getState().changed(share('s1', { state: 'live' }))
    usePublicShares.getState().setTraffic({ type: 'ShareTraffic', id: 's1', visitors: 1, requests: 3, last_ms: Date.now() })
  })

  expect(mockShareTray).toHaveBeenCalledWith(1)
  expect(mockNotifyIfHidden).not.toHaveBeenCalled()
})
