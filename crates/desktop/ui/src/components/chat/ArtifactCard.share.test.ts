import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'

const toast = vi.hoisted(() => Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), message: vi.fn(), info: vi.fn(), warning: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ convertFileSrc: (p: string) => p }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: toast }))
vi.mock('@/lib/ios-zoom-guard', () => ({ isIosDevice: () => true }))
vi.mock('@/lib/platform', async (actual) => ({
  ...(await actual<typeof import('@/lib/platform')>()),
  container: () => 'ios',
  isMobile: () => true,
  isDesktop: () => false,
}))

const { saveAs } = await import('./ArtifactCard')
const { resolveFile } = await import('@/lib/files')

let share: ReturnType<typeof vi.fn>
beforeEach(() => {
  toast.mockClear()
  share = vi.fn(async () => {})
  Object.defineProperty(navigator, 'share', { configurable: true, value: share })
  Object.defineProperty(navigator, 'canShare', { configurable: true, value: () => true })
  URL.createObjectURL = vi.fn(() => `blob:mock/${Math.random()}`)
  URL.revokeObjectURL = vi.fn()
})
afterEach(() => vi.restoreAllMocks())

const art = (path: string) => ({ id: 'a1', name: path.split('/').pop(), path, session: undefined }) as unknown as Artifact
const api = { get_attachment: async () => btoa('video') } as never

test('iOS saveAs: a cached artifact shares before any awaited microtask', async () => {
  await resolveFile(api, 'attachments/art0.mp4', 'remote')
  const done = saveAs(api, art('attachments/art0.mp4'), false)
  expect(share).toHaveBeenCalledTimes(1)
  await done
  expect(toast).not.toHaveBeenCalled()
})

test('iOS saveAs: an uncached artifact raises a Share toast and shares only from its action', async () => {
  const done = saveAs(api, art('attachments/art1.mp4'), false)
  expect(share).not.toHaveBeenCalled()
  await done
  expect(share).not.toHaveBeenCalled()
  const [text, o] = toast.mock.calls[0] as [string, { action: { label: string; onClick: () => void } }]
  expect(text).toBe('Ready to save: art1.mp4')
  expect(o.action.label).toBe('Share')
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
})
