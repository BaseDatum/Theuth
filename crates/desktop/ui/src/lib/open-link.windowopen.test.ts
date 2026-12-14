// The Tauri webview has no popup handler, so `window.open` is replaced by the link router: Streamdown's link-safety
// "Open link" button follows "Open links in theuth's browser" (tile when on, system when off) and never recurses.
import '../components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { Streamdown } from 'streamdown'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useLinkSettings } from '@/lib/link-settings'
import { installLinks, installWindowOpen } from '@/lib/open-link'
import { openTile, tileId } from '@/lib/open-link-tile'
import { usePanes } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { useWebViews } from '@/lib/web-views'

const env = vi.hoisted(() => ({ system: [] as string[], refuse: false }))
vi.mock('@/lib/platform', async (original) => ({
  ...(await original<object>()),
  container: () => 'macos',
  isDesktop: () => true,
  // `openSystem` may fall back to `window.open` (a browser without the opener plugin): the polyfill must never end there.
  openSystem: (href: string) => {
    window.open(href, '_blank', 'noopener')
    env.system.push(`LOOP ${href}`)
  },
  openSystemStrict: async (href: string) => {
    if (env.refuse) throw new Error('opener refused')
    env.system.push(href)
  },
}))
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }))

const URL_A = 'https://example.com/docs'
const id = tileId('s1', 'https://example.com')
let restore: () => void
let off: () => void
const errors: unknown[] = []
const tile = () => Object.keys(useWebViews.getState().views)

beforeEach(() => {
  env.system = []
  env.refuse = false
  errors.length = 0
  useWebViews.setState({ views: {}, front: null })
  useLinkSettings.getState().setInTile(false)
  tiling(['s1'])
  usePanes.setState({ focused: 's1' })
  off = installLinks(openTile)
  restore = installWindowOpen(window, (e) => errors.push(e))
})
afterEach(() => {
  restore()
  off()
  untile()
  document.body.innerHTML = ''
})

test('window.open follows the setting: the tile when on, the system browser when off, once each, no recursion', async () => {
  expect(window.open(URL_A, '_blank', 'noreferrer')).toBeNull()
  await vi.waitFor(() => expect(env.system).toEqual([URL_A]))
  expect(tile()).toEqual([])

  env.system = []
  useLinkSettings.getState().setInTile(true)
  window.open(URL_A, '_blank', 'noreferrer')
  await vi.waitFor(() => expect(tile()).toEqual([id]))
  expect(env.system).toEqual([])
  expect(errors).toEqual([])
})

test('window.open of a non-http(s) address is always the system opener, and a refusal is reported', async () => {
  useLinkSettings.getState().setInTile(true)
  window.open('mailto:a@example.com')
  window.open('x-apple.systempreferences:com.apple.preference.security')
  await vi.waitFor(() => expect(env.system).toEqual(['mailto:a@example.com', 'x-apple.systempreferences:com.apple.preference.security']))
  expect(tile()).toEqual([])
  window.open(undefined)
  window.open('')
  env.refuse = true
  window.open('mailto:b@example.com')
  await vi.waitFor(() => expect(errors).toHaveLength(1))
  expect(String(errors[0])).toContain('opener refused')
})

test("Streamdown's link-safety modal: Open link opens the tile when the setting is on, the system browser when off", async () => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(Streamdown, { mode: 'static' }, `[docs](${URL_A})`)))
  const open = async () => {
    const link = await vi.waitFor(() => {
      const el = host.querySelector('a, button[data-streamdown="link"]')
      expect(el).not.toBeNull()
      return el!
    })
    await act(async () => void (link as HTMLElement).click())
    const confirm = await vi.waitFor(() => {
      const b = [...document.body.querySelectorAll('button')].find((x) => x.textContent?.includes('Open link'))
      expect(b).toBeDefined()
      return b!
    })
    await act(async () => void confirm.click())
  }
  await open()
  await vi.waitFor(() => expect(env.system).toEqual([URL_A]))
  expect(tile()).toEqual([])

  env.system = []
  useLinkSettings.getState().setInTile(true)
  document.body.querySelectorAll('[role="dialog"]').forEach((d) => d.remove())
  await open()
  await vi.waitFor(() => expect(tile()).toEqual([id]))
  expect(env.system).toEqual([])
  act(() => root.unmount())
})

test('the restore puts window.open back', () => {
  const before = window.open
  const undo = installWindowOpen(window, () => undefined)
  expect(window.open).not.toBe(before)
  undo()
  expect(window.open).toBe(before)
})
