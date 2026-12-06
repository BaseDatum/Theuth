import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'

const env = vi.hoisted(() => ({ ios: true, desktop: false }))
vi.mock('@tauri-apps/api/core', () => ({ convertFileSrc: (p: string) => `asset://localhost${p}` }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('./ios-zoom-guard', () => ({ isIosDevice: () => env.ios }))
vi.mock('./platform', async (actual) => ({
  ...(await actual<typeof import('./platform')>()),
  container: () => (env.ios ? 'ios' : 'macos'),
  isMobile: () => env.ios,
  isDesktop: () => env.desktop,
}))

const files = await import('./files')
const { peekBlob, pin, resolveFile } = files

let revoked: string[]
let n = 0
const api = (get = vi.fn(async () => btoa('video'))) => ({ get_attachment: get }) as unknown as Api & { get_attachment: typeof get }
beforeEach(() => {
  env.ios = true
  env.desktop = false
  revoked = []
  Object.defineProperty(navigator, 'share', { configurable: true, value: vi.fn() })
  Object.defineProperty(navigator, 'canShare', { configurable: true, value: () => true })
  URL.createObjectURL = vi.fn(() => `blob:mock/${++n}`)
  URL.revokeObjectURL = vi.fn((u: string) => void revoked.push(u))
})
afterEach(() => vi.restoreAllMocks())
const settle = () => new Promise((r) => setTimeout(r, 0))

test('prefetchBlob fetches an uncached path once and peekBlob then returns the bytes', async () => {
  const a = api()
  files.prefetchBlob(a, 'attachments/p0.mp4', 'remote', 1000)
  files.prefetchBlob(a, 'attachments/p0.mp4', 'remote', 1000)
  expect(a.get_attachment).toHaveBeenCalledTimes(1)
  await settle()
  expect(peekBlob('attachments/p0.mp4')).toBeInstanceOf(Blob)
  files.prefetchBlob(a, 'attachments/p0.mp4', 'remote', 1000)
  expect(a.get_attachment).toHaveBeenCalledTimes(1)
})

test('prefetchBlob does nothing off Web Share platforms, with an unknown size, or past the cap', async () => {
  const a = api()
  env.ios = false
  files.prefetchBlob(a, 'attachments/p1.mp4', 'remote', 1000)
  env.ios = true
  files.prefetchBlob(a, 'attachments/p2.mp4', 'remote', undefined)
  files.prefetchBlob(a, 'attachments/p3.mp4', 'remote', 200 * 1024 * 1024 + 1)
  files.prefetchBlob(a, 'attachments/p4.mp4', 'remote', 200 * 1024 * 1024)
  await settle()
  expect(a.get_attachment.mock.calls.map((c) => (c as unknown[])[0])).toEqual(['attachments/p4.mp4'])
})

test('a failed prefetch is swallowed and leaves nothing cached, so the tap fetches afresh', async () => {
  const get = vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValue(btoa('v'))
  const a = api(get)
  files.prefetchBlob(a, 'attachments/p5.mp4', 'remote', 10)
  await settle()
  expect(peekBlob('attachments/p5.mp4')).toBeUndefined()
  await resolveFile(a, 'attachments/p5.mp4', 'remote')
  expect(get).toHaveBeenCalledTimes(2)
})

test('the LRU never revokes a mounted entry when prefetches push past its size, and a held prefetch outlives eviction until released', async () => {
  const a = api()
  const mounted = (await resolveFile(a, 'attachments/m.png', 'remote')) as string
  pin('attachments/m.png')
  const release = files.prefetchBlob(a, 'attachments/held.mp4', 'remote', 10)
  await settle()
  for (let i = 0; i < 60; i++) files.prefetchBlob(a, `attachments/f${i}.mp4`, 'remote', 10)
  await settle()
  expect(revoked).not.toContain(mounted)
  expect(peekBlob('attachments/m.png')).toBeInstanceOf(Blob)
  // The held prefetch was the oldest unpinned entry and is evicted from the LRU, yet its bytes stay until released.
  expect(peekBlob('attachments/held.mp4')).toBeInstanceOf(Blob)
  release?.()
  await settle()
  expect(peekBlob('attachments/held.mp4')).toBeUndefined()
  expect(revoked).not.toContain(mounted)
})
