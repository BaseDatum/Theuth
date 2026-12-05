import '@/components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { LOCAL } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'

// iOS vs desktop vs plain browser, flipped per test.
const env = vi.hoisted(() => ({ ios: false, desktop: false }))
const toast = vi.hoisted(() => {
  const fn = vi.fn()
  return Object.assign(fn, { success: vi.fn(), error: vi.fn(), message: vi.fn(), info: vi.fn(), warning: vi.fn() })
})
vi.mock('@tauri-apps/api/core', () => ({ convertFileSrc: (p: string) => `asset://localhost${p}` }))
vi.mock('@tauri-apps/plugin-opener', () => ({ revealItemInDir: vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: toast }))
vi.mock('./ios-zoom-guard', () => ({ isIosDevice: () => env.ios }))
vi.mock('./platform', async (actual) => ({
  ...(await actual<typeof import('./platform')>()),
  container: () => (env.ios ? 'ios' : env.desktop ? 'macos' : 'web'),
  isMobile: () => env.ios,
  isDesktop: () => env.desktop,
}))

const files = await import('./files')
const { peekBlob, pin, unpin, resolveFile, saveLabel, saveOrShare, saveEngineFile, triggerDownload } = files

const domErr = (name: string) => new DOMException(name, name)
let share: ReturnType<typeof vi.fn>
let click: ReturnType<typeof vi.spyOn>

function stubShare(opts: { canShare?: boolean | 'missing'; share?: 'ok' | 'abort' | 'denied' | 'boom' | 'missing' } = {}) {
  const { canShare = true, share: s = 'ok' } = opts
  share = vi.fn(async () => {
    if (s === 'abort') throw domErr('AbortError')
    if (s === 'denied') throw domErr('NotAllowedError')
    if (s === 'boom') throw new Error('boom')
  })
  Object.defineProperty(navigator, 'share', { configurable: true, value: s === 'missing' ? undefined : share })
  Object.defineProperty(navigator, 'canShare', { configurable: true, value: canShare === 'missing' ? undefined : vi.fn(() => canShare) })
}

beforeEach(() => {
  env.ios = false
  env.desktop = false
  toast.mockClear()
  toast.error.mockClear()
  click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {})
  URL.createObjectURL = vi.fn(() => `blob:mock/${Math.random()}`)
  URL.revokeObjectURL = vi.fn()
  stubShare()
})
afterEach(() => vi.restoreAllMocks())

test('iOS: saveOrShare hands the share sheet one File with the name and type', async () => {
  env.ios = true
  const r = await saveOrShare(new Blob(['abc'], { type: 'video/mp4' }), 'clip.mp4')
  expect(r).toBe('shared')
  expect(share).toHaveBeenCalledTimes(1)
  const arg = share.mock.calls[0]?.[0] as { files: File[] }
  expect(arg.files).toHaveLength(1)
  expect(arg.files[0]).toBeInstanceOf(File)
  expect(arg.files[0]?.name).toBe('clip.mp4')
  expect(arg.files[0]?.type).toBe('video/mp4')
  expect(click).not.toHaveBeenCalled()
})

test('iOS: a typeless blob takes its MIME from the extension', async () => {
  env.ios = true
  await saveOrShare(new Blob(['x']), 'movie.mov')
  expect((share.mock.calls[0]?.[0] as { files: File[] }).files[0]?.type).toBe('video/quicktime')
})

test('iOS: closing the sheet is cancelled, with no download and no toast', async () => {
  env.ios = true
  stubShare({ share: 'abort' })
  expect(await saveOrShare(new Blob(['x']), 'a.png', 'image/png')).toBe('cancelled')
  expect(click).not.toHaveBeenCalled()
  expect(toast).not.toHaveBeenCalled()
  expect(toast.error).not.toHaveBeenCalled()
})

test.each([
  ['canShare false', { canShare: false as const }],
  ['canShare missing', { canShare: 'missing' as const }],
  ['share missing', { share: 'missing' as const }],
])('iOS: %s falls back to the <a download> click', async (_n, opts) => {
  env.ios = true
  stubShare(opts)
  expect(await saveOrShare(new Blob(['x']), 'a.png', 'image/png')).toBe('downloaded')
  expect(click).toHaveBeenCalledTimes(1)
})

test('iOS: another share error falls back to the download', async () => {
  env.ios = true
  stubShare({ share: 'boom' })
  expect(await saveOrShare(new Blob(['x']), 'a.png', 'image/png')).toBe('downloaded')
  expect(click).toHaveBeenCalledTimes(1)
  expect(toast.error).not.toHaveBeenCalled()
})

test('iOS: NotAllowedError (gesture expired) raises a Share toast whose click shares', async () => {
  env.ios = true
  stubShare({ share: 'denied' })
  expect(await saveOrShare(new Blob(['x']), 'a.png', 'image/png')).toBe('offered')
  expect(click).not.toHaveBeenCalled()
  expect(toast).toHaveBeenCalledTimes(1)
  const [text, o] = toast.mock.calls[0] as [string, { action: { label: string; onClick: () => void } }]
  expect(text).toBe('Ready to save: a.png')
  expect(o.action.label).toBe('Share')
  stubShare()
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
})

test('iOS: saveOrShare shares the File alone (no title/text/url, which WKWebView turns into a stray text.txt)', async () => {
  env.ios = true
  await saveOrShare(new Blob(['x']), 'a.png', 'image/png')
  expect(share).toHaveBeenCalledTimes(1)
  expect(Object.keys(share.mock.calls[0]?.[0] as object)).toEqual(['files'])
})

test('iOS: the Share toast action shares the File alone', async () => {
  env.ios = true
  stubShare({ share: 'denied' })
  await saveOrShare(new Blob(['x']), 'a.png', 'image/png')
  const [, o] = toast.mock.calls[0] as [string, { action: { onClick: () => void } }]
  stubShare()
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
  expect(Object.keys(share.mock.calls[0]?.[0] as object)).toEqual(['files'])
})

test.each([
  ['plain browser', false],
  ['desktop shell', true],
])('%s: navigator.share is never called, the download runs', async (_n, desktop) => {
  env.desktop = desktop
  const r = await saveOrShare(new Blob(['x']), 'a.png', 'image/png')
  expect(r).toBe('downloaded')
  expect(share).not.toHaveBeenCalled()
  expect(click).toHaveBeenCalledTimes(1)
})

const b64 = (s: string) => btoa(s)
const apiOf = (body = 'bytes') => ({ get_attachment: vi.fn(async () => b64(body)) }) as unknown as Api

test('peekBlob: undefined before the fetch settles, the Blob after, undefined once evicted', async () => {
  const api = apiOf('hello')
  const p = resolveFile(api, 'attachments/peek0.mp4', 'remote') as Promise<string>
  expect(peekBlob('attachments/peek0.mp4')).toBeUndefined()
  const url = await p
  const blob = peekBlob('attachments/peek0.mp4')
  expect(blob).toBeInstanceOf(Blob)
  expect(blob?.type).toBe('video/mp4')
  expect(peekBlob(url)).toBe(blob)
  // 50 newer entries evict the oldest and revoke its URL.
  for (let i = 1; i <= 50; i++) await resolveFile(api, `attachments/peek${i}.png`, 'remote')
  expect(peekBlob('attachments/peek0.mp4')).toBeUndefined()
  expect(peekBlob(url)).toBeUndefined()
  expect(URL.revokeObjectURL).toHaveBeenCalledWith(url)
})

test('peekBlob: a pinned entry survives eviction until its last unpin', async () => {
  const api = apiOf('pinned')
  const url = (await resolveFile(api, 'attachments/pinned0.png', 'remote')) as string
  pin('attachments/pinned0.png')
  for (let i = 1; i <= 50; i++) await resolveFile(api, `attachments/pinfill${i}.png`, 'remote')
  expect(URL.revokeObjectURL).not.toHaveBeenCalledWith(url)
  expect(peekBlob('attachments/pinned0.png')).toBeInstanceOf(Blob)
  expect(peekBlob(url)).toBeInstanceOf(Blob)
  unpin('attachments/pinned0.png')
  await Promise.resolve()
  expect(URL.revokeObjectURL).toHaveBeenCalledWith(url)
  expect(peekBlob(url)).toBeUndefined()
})

test('iOS triggerDownload: a cached blob URL shares synchronously', async () => {
  env.ios = true
  const url = (await resolveFile(apiOf('v'), 'attachments/sync0.mp4', 'remote')) as string
  triggerDownload(url, 'sync0.mp4')
  expect(share).toHaveBeenCalledTimes(1)
  expect(click).not.toHaveBeenCalled()
  await Promise.resolve()
})

test('iOS triggerDownload: an unknown URL keeps the <a download> click', () => {
  env.ios = true
  triggerDownload('https://x.test/a.png', 'a.png')
  expect(share).not.toHaveBeenCalled()
  expect(click).toHaveBeenCalledTimes(1)
})

test('iOS saveEngineFile (saveAs): cached → share before any await', async () => {
  env.ios = true
  const api = apiOf('cached')
  await resolveFile(api, 'attachments/eng0.mp4', 'remote')
  const done = saveEngineFile(api, 'attachments/eng0.mp4', 'remote', 'eng0.mp4')
  expect(share).toHaveBeenCalledTimes(1)
  await done
  expect(toast).not.toHaveBeenCalled()
})

test('iOS saveEngineFile (saveAs): uncached → no share after the await, a Share toast, its click shares', async () => {
  env.ios = true
  const api = apiOf('fresh')
  const done = saveEngineFile(api, 'attachments/eng1.mp4', 'remote', 'eng1.mp4')
  expect(share).not.toHaveBeenCalled()
  await done
  expect(share).not.toHaveBeenCalled()
  expect(toast).toHaveBeenCalledTimes(1)
  const [text, o] = toast.mock.calls[0] as [string, { action: { label: string; onClick: () => void } }]
  expect(text).toBe('Ready to save: eng1.mp4')
  expect(o.action.label).toBe('Share')
  o.action.onClick()
  expect(share).toHaveBeenCalledTimes(1)
  expect((share.mock.calls[0]?.[0] as { files: File[] }).files[0]?.name).toBe('eng1.mp4')
})

test('web saveEngineFile: unchanged download of the blob URL', async () => {
  await saveEngineFile(apiOf('x'), 'attachments/eng2.mp4', 'remote', 'eng2.mp4')
  expect(share).not.toHaveBeenCalled()
  expect(click).toHaveBeenCalledTimes(1)
})

test('saveLabel: Save or share… on iOS, Download on web and desktop', () => {
  expect(saveLabel()).toBe('Download')
  env.desktop = true
  expect(saveLabel()).toBe('Download')
  env.desktop = false
  env.ios = true
  expect(saveLabel()).toBe('Save or share…')
  expect(saveLabel('image')).toBe('Save or share image')
})

test('saveBlob on iOS shares instead of clicking <a download>', async () => {
  env.ios = true
  const b = new Blob(['x'], { type: 'text/csv' })
  const p = files.saveBlob({} as Api, b, 'costs', 'csv')
  expect(share).toHaveBeenCalledTimes(1)
  await p
  expect(click).not.toHaveBeenCalled()
  void LOCAL
})
