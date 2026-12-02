import { afterEach, describe, expect, test, vi } from 'vitest'
import { encode } from '@/lib/base64'
import { type GuestAttachmentApi, guestResolveFileUrl } from './guestAttachments'

afterEach(() => {
  vi.restoreAllMocks()
})

function makeGuest(
  handler: (doc: string, path: string) => Promise<string> = async () => encode(new Uint8Array([1, 2, 3])),
): GuestAttachmentApi & { doc_get_attachment: ReturnType<typeof vi.fn<(doc: string, path: string) => Promise<string>>> } {
  return {
    doc_get_attachment: vi.fn(handler),
  }
}

describe('guestResolveFileUrl', () => {
  test('passes http(s), data, and blob URLs through without RPC calls', async () => {
    const guest = makeGuest()
    const resolve = guestResolveFileUrl(guest, 'doc_1')

    await expect(resolve('https://example.com/photo.png')).resolves.toBe('https://example.com/photo.png')
    await expect(resolve('http://example.com/file.pdf')).resolves.toBe('http://example.com/file.pdf')
    await expect(resolve('data:image/png;base64,AAAA')).resolves.toBe('data:image/png;base64,AAAA')
    await expect(resolve('blob:https://app.local/1234')).resolves.toBe('blob:https://app.local/1234')
    await expect(resolve('HTTPS://example.com/UPPER.PNG')).resolves.toBe('HTTPS://example.com/UPPER.PNG')
    expect(guest.doc_get_attachment).not.toHaveBeenCalled()
  })

  test('returns empty string for empty or non-attachment relative paths without RPC calls', async () => {
    const guest = makeGuest()
    const resolve = guestResolveFileUrl(guest, 'doc_1')

    await expect(resolve('')).resolves.toBe('')
    await expect(resolve('attachments/../../etc/passwd')).resolves.toBe('')
    await expect(resolve('/etc/passwd')).resolves.toBe('')
    await expect(resolve('artifacts/deadbeef12345678.png')).resolves.toBe('')
    expect(guest.doc_get_attachment).not.toHaveBeenCalled()
  })

  test('fetches attachment via doc_get_attachment, creates typed blob URL, and caches hits', async () => {
    const payload = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
    const guest = makeGuest(async () => encode(payload))
    const blobs: Blob[] = []
    let seq = 0
    const createSpy = vi.spyOn(URL, 'createObjectURL').mockImplementation((obj) => {
      blobs.push(obj as Blob)
      return `blob:guest-${++seq}`
    })
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})

    const resolve = guestResolveFileUrl(guest, 'doc_shared')
    const url1 = await resolve('attachments/deadbeef12345678.png')
    const url2 = await resolve('attachments/deadbeef12345678.png')

    expect(url1).toBe('blob:guest-1')
    expect(url2).toBe('blob:guest-1')
    expect(guest.doc_get_attachment).toHaveBeenCalledTimes(1)
    expect(guest.doc_get_attachment).toHaveBeenCalledWith('doc_shared', 'attachments/deadbeef12345678.png')
    expect(createSpy).toHaveBeenCalledTimes(1)
    expect(blobs[0]?.type).toBe('image/png')
    expect(blobs[0]?.size).toBe(payload.byteLength)
    expect(revokeSpy).not.toHaveBeenCalled()
  })

  test('evicts least-recently-used entries and revokes their object URLs', async () => {
    const guest = makeGuest(async (_doc, path) => encode(new TextEncoder().encode(path)))
    let seq = 0
    vi.spyOn(URL, 'createObjectURL').mockImplementation(() => `blob:lru-${++seq}`)
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})

    const resolve = guestResolveFileUrl(guest, 'doc_lru', { maxEntries: 2 })
    const a = await resolve('attachments/1111111111111111.png')
    const b = await resolve('attachments/2222222222222222.pdf')
    expect(a).toBe('blob:lru-1')
    expect(b).toBe('blob:lru-2')
    expect(revokeSpy).not.toHaveBeenCalled()

    // Touch `a` so `b` becomes least-recently-used.
    await expect(resolve('attachments/1111111111111111.png')).resolves.toBe('blob:lru-1')
    expect(guest.doc_get_attachment).toHaveBeenCalledTimes(2)

    // Inserting `c` evicts `b` and revokes its blob URL.
    const c = await resolve('attachments/3333333333333333.webp')
    expect(c).toBe('blob:lru-3')
    await Promise.resolve()
    expect(revokeSpy).toHaveBeenCalledTimes(1)
    expect(revokeSpy).toHaveBeenCalledWith('blob:lru-2')

    // `a` is still cached; requesting `b` re-fetches and evicts `a`.
    await expect(resolve('attachments/1111111111111111.png')).resolves.toBe('blob:lru-1')
    expect(guest.doc_get_attachment).toHaveBeenCalledTimes(3)
  })

  test('does not cache failures, returns empty string, and allows retries', async () => {
    let calls = 0
    const guest = makeGuest(async () => {
      calls += 1
      if (calls === 1) throw new Error('not referenced in document')
      return encode(new Uint8Array([42]))
    })
    vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:retry-ok')
    const revokeSpy = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})

    const resolve = guestResolveFileUrl(guest, 'doc_retry')
    await expect(resolve('attachments/abcdef0123456789.png')).resolves.toBe('')
    await expect(resolve('attachments/abcdef0123456789.png')).resolves.toBe('blob:retry-ok')
    expect(guest.doc_get_attachment).toHaveBeenCalledTimes(2)
    expect(revokeSpy).not.toHaveBeenCalled()
  })
})
