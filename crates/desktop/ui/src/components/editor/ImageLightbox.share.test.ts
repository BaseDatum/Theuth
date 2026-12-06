import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'

const env = vi.hoisted(() => ({ ios: true }))
const toast = vi.hoisted(() => Object.assign(vi.fn(), { success: vi.fn(), error: vi.fn(), message: vi.fn(), info: vi.fn(), warning: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ convertFileSrc: (p: string) => p }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn(), openUrl: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: toast }))
vi.mock('@/lib/ios-zoom-guard', () => ({ isIosDevice: () => env.ios }))
vi.mock('@/lib/platform', async (actual) => ({
  ...(await actual<typeof import('@/lib/platform')>()),
  container: () => (env.ios ? 'ios' : 'web'),
  isMobile: () => env.ios,
  isDesktop: () => false,
}))

const { downloadImage } = await import('./ImageLightbox')
const { resolveFile } = await import('@/lib/files')

let share: ReturnType<typeof vi.fn>
let click: ReturnType<typeof vi.spyOn>
beforeEach(() => {
  env.ios = true
  toast.mockClear()
  share = vi.fn(async () => {})
  Object.defineProperty(navigator, 'share', { configurable: true, value: share })
  Object.defineProperty(navigator, 'canShare', { configurable: true, value: () => true })
  click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
  URL.createObjectURL = vi.fn(() => `blob:mock/${Math.random()}`)
  URL.revokeObjectURL = vi.fn()
})
afterEach(() => vi.restoreAllMocks())

test('iOS downloadImage: a cached blob src shares in the tap, no <a download>', async () => {
  const src = (await resolveFile({ get_attachment: async () => btoa('png') } as never, 'attachments/lb0.png', 'remote')) as string
  const done = downloadImage(src, 'lb0.png')
  expect(share).toHaveBeenCalledTimes(1)
  await done
  expect(click).not.toHaveBeenCalled()
  expect((share.mock.calls[0]?.[0] as { files: File[] }).files[0]?.name).toBe('lb0.png')
})

test('iOS downloadImage: an http(s) src is fetched, never shared after the await, offered with a Share toast', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response(new Blob(['x'], { type: 'image/png' }))))
  const done = downloadImage('https://x.test/a.png', 'a.png')
  expect(share).not.toHaveBeenCalled()
  await done
  expect(share).not.toHaveBeenCalled()
  expect(click).not.toHaveBeenCalled()
  const [text, o] = toast.mock.calls[0] as [string, { action: { onClick: () => void } }]
  expect(text).toBe('Ready to save: a.png')
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
  vi.unstubAllGlobals()
})

test('iOS downloadImage: an uncached blob src is fetched and offered', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response(new Blob(['x'], { type: 'image/png' }))))
  await downloadImage('blob:unknown/1', 'b.png')
  expect(share).not.toHaveBeenCalled()
  expect(toast).toHaveBeenCalledTimes(1)
  vi.unstubAllGlobals()
})
