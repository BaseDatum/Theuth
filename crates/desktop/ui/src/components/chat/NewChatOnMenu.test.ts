import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { SidebarMenu, SidebarMenuItem, SidebarProvider } from '@/components/ui/sidebar'

const mesh = {
  self_id: 'self-1',
  self_name: 'mac-1',
  stats: [],
  peers: [
    { id: 'self-1', name: 'mac-1', reachable: true, last_seen_ms: 0 },
    { id: 'peer-1', name: 'build-A', reachable: true, last_seen_ms: 0 },
  ],
}

vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn() }))
vi.mock('@/components/tasks/queries', async (original) => ({
  ...(await original<object>()),
  useMesh: () => ({ data: mesh }),
}))
vi.mock('@/lib/peer-sync', async (original) => ({
  ...(await original<object>()),
  usePeerSync: () => ({ byPeer: new Map(), anyBootstrapping: false, data: [] }),
}))

import { NewChatOnMenu } from './NewChatPane'

const stubMedia = (matches: (query: string) => boolean) => {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: matches(query),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  return () => {
    window.matchMedia = prev
  }
}

let unmount = async () => {}
afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
})

async function openMenu() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(
      h(
        QueryClientProvider,
        { client: new QueryClient() },
        h(SidebarProvider, { defaultOpen: true }, h(SidebarMenu, null, h(SidebarMenuItem, null, h(NewChatOnMenu)))),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
  const trigger = host.querySelector<HTMLElement>('button[aria-label="New chat on…"]')!
  expect(trigger).not.toBeNull()
  await act(async () => {
    trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
  })
  const content = document.body.querySelector<HTMLElement>('[data-slot="dropdown-menu-content"]')!
  expect(content).not.toBeNull()
  expect(content.textContent).toContain('build-A')
  return content
}

describe('NewChatOnMenu placement', () => {
  test('phone (sidebar is the 70% Sheet): the menu hangs under the ▸ and is end-aligned, so Radix can shift it inside the screen', async () => {
    const restore = stubMedia((q) => q.includes('max-width: 767px') || q.includes('pointer: coarse'))
    try {
      const content = await openMenu()
      expect(content.getAttribute('data-side')).toBe('bottom')
      expect(content.getAttribute('data-align')).toBe('end')
    } finally {
      restore()
    }
  })

  test('desktop: the menu keeps opening beside the sidebar row (right, flipping left), start-aligned', async () => {
    const content = await openMenu()
    expect(['right', 'left']).toContain(content.getAttribute('data-side'))
    expect(content.getAttribute('data-align')).toBe('start')
  })
})
