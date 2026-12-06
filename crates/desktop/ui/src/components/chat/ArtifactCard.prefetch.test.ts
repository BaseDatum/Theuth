import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'

const env = vi.hoisted(() => ({ ios: true }))
const toast = vi.hoisted(() => Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), message: vi.fn(), info: vi.fn(), warning: vi.fn() }))
const api = vi.hoisted(() => ({ get_attachment: vi.fn(), list_secret_connections: async () => [] }))
vi.mock('@tauri-apps/api/core', () => ({ convertFileSrc: (p: string) => p }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }))
vi.mock('@tauri-apps/plugin-dialog', () => ({ save: vi.fn() }))
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: toast }))
vi.mock('@/components/hud/queries', () => ({ useMarkShown: () => {} }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof import('@/lib/rpc')>()), useApi: () => api }))
vi.mock('@/lib/ios-zoom-guard', () => ({ isIosDevice: () => env.ios }))
vi.mock('@/lib/platform', async (actual) => ({
  ...(await actual<typeof import('@/lib/platform')>()),
  container: () => (env.ios ? 'ios' : 'macos'),
  isMobile: () => env.ios,
  isDesktop: () => !env.ios,
}))

const { ArtifactMenu } = await import('./ArtifactCard')
const { peekBlob, resolveFile } = await import('@/lib/files')

let share: ReturnType<typeof vi.fn>
let root: Root
let host: HTMLElement
let n = 0
beforeEach(() => {
  env.ios = true
  toast.mockClear()
  api.get_attachment.mockReset()
  api.get_attachment.mockResolvedValue(btoa('video'))
  share = vi.fn(async () => {})
  Object.defineProperty(navigator, 'share', { configurable: true, value: share })
  Object.defineProperty(navigator, 'canShare', { configurable: true, value: () => true })
  URL.createObjectURL = vi.fn(() => `blob:mock/${++n}`)
  URL.revokeObjectURL = vi.fn()
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

const art = (name: string, bytes = 1000) =>
  ({ id: 'a1', name, title: name, kind: 'video', mime: 'video/mp4', bytes, version: 1, path: `attachments/${name}`, session: undefined, call_id: 'c1' }) as unknown as Artifact

async function mount(a: Artifact) {
  host = document.body.appendChild(document.createElement('div'))
  root = createRoot(host)
  await act(async () => root.render(h(QueryClientProvider, { client: new QueryClient() }, h(ArtifactMenu, { artifact: a }))))
}
const trigger = () => host.querySelector<HTMLButtonElement>('button[aria-label="More"]')!
// Radix opens its menu on a primary-button pointerdown (jsdom has no PointerEvent; React listens by type).
const toggle = () =>
  act(async () => {
    trigger().dispatchEvent(new MouseEvent('pointerdown', { button: 0, ctrlKey: false, bubbles: true, cancelable: true }))
  })
const item = () => [...document.body.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((e) => /^Save or share/.test(e.textContent ?? ''))!
const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))))

test('opening the menu on iOS fetches an uncached video once and peekBlob returns it', async () => {
  const a = art('v0.mp4')
  await mount(a)
  expect(api.get_attachment).not.toHaveBeenCalled()
  await toggle()
  expect(api.get_attachment).toHaveBeenCalledTimes(1)
  await flush()
  expect(peekBlob(a.path)).toBeInstanceOf(Blob)
})

test('open, close, reopen while the fetch is in flight starts no second fetch', async () => {
  let done!: (b64: string) => void
  api.get_attachment.mockReturnValue(new Promise<string>((r) => (done = r)))
  await mount(art('v1.mp4'))
  await toggle()
  await toggle()
  await toggle()
  expect(api.get_attachment).toHaveBeenCalledTimes(1)
  done(btoa('video'))
  await flush()
  expect(api.get_attachment).toHaveBeenCalledTimes(1)
})

test('a cached artifact starts no fetch on open', async () => {
  const a = art('v2.mp4')
  await resolveFile(api as never, a.path, 'remote')
  api.get_attachment.mockClear()
  await mount(a)
  await toggle()
  expect(api.get_attachment).not.toHaveBeenCalled()
})

test('off iOS (desktop) opening the menu downloads nothing', async () => {
  env.ios = false
  await mount(art('v3.mp4'))
  await toggle()
  await flush()
  expect(api.get_attachment).not.toHaveBeenCalled()
})

test('tapping Save or share after the prefetch resolved shares inside the tap, files only', async () => {
  await mount(art('v4.mp4'))
  await toggle()
  await flush()
  const el = item()
  expect(el).toBeTruthy()
  act(() => {
    el.click()
  })
  expect(share).toHaveBeenCalledTimes(1)
  const arg = share.mock.calls[0]![0] as { files: File[] }
  expect(Object.keys(arg)).toEqual(['files'])
  expect(arg.files[0]).toBeInstanceOf(File)
  expect(arg.files[0]!.name).toBe('v4.mp4')
  await flush()
  expect(toast).not.toHaveBeenCalled()
})

test('a failed prefetch leaves the Ready-to-save toast fallback working', async () => {
  api.get_attachment.mockRejectedValueOnce(new Error('offline'))
  await mount(art('v5.mp4'))
  await toggle()
  await flush()
  expect(peekBlob('attachments/v5.mp4')).toBeUndefined()
  act(() => {
    item().click()
  })
  expect(share).not.toHaveBeenCalled()
  await flush()
  const [text, o] = toast.mock.calls[0] as [string, { action: { onClick: () => void } }]
  expect(text).toBe('Ready to save: v5.mp4')
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
})
