import { decode } from '@/lib/base64'
import { extOf } from '@/lib/files'
import type { Api } from '@/rpc/bindings/client'
import { isAttachmentPath } from './noteImages'

const DEFAULT_LRU_MAX = 50

const PASSTHROUGH_SCHEME = /^(?:https?:|data:|blob:)/i

/** MIME types matching `lib/files.ts` plus common media/document types for typed `blob:` URLs. */
const MIME: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
  svg: 'image/svg+xml',
  avif: 'image/avif',
  heic: 'image/heic',
  heif: 'image/heif',
  pdf: 'application/pdf',
  mp3: 'audio/mpeg',
  wav: 'audio/wav',
  m4a: 'audio/mp4',
  ogg: 'audio/ogg',
  opus: 'audio/opus',
  webm: 'audio/webm',
  mp4: 'video/mp4',
}

function mimeFor(path: string): string {
  return MIME[extOf(path)] ?? 'application/octet-stream'
}

function revokeLater(entry: Promise<string>): void {
  void entry.then(
    (objectUrl) => {
      if (objectUrl && typeof URL.revokeObjectURL === 'function') {
        URL.revokeObjectURL(objectUrl)
      }
    },
    () => {},
  )
}

export type GuestAttachmentApi = Pick<Api, 'doc_get_attachment'>

/**
 * Create the BlockNote `resolveFileUrl` callback for share-link guest editors:
 * - passes `http(s):`, `data:`, and `blob:` URLs through unchanged,
 * - resolves `attachments/<hex>.<ext>` via `doc_get_attachment(docId, url)` into a typed `blob:`
 *   object URL (matching the owner `resolveFile` path in `lib/files.ts`),
 * - caches resolved object URLs in an insertion-ordered LRU (default 50 entries) and revokes
 *   evicted object URLs via `URL.revokeObjectURL`, and
 * - never caches failures and resolves errors to `""` so BlockNote's renderers never emit
 *   unhandled promise rejections.
 */
export function guestResolveFileUrl(
  guest: GuestAttachmentApi,
  docId: string,
  options?: { maxEntries?: number },
): (url: string) => Promise<string> {
  const maxEntries = Math.max(1, options?.maxEntries ?? DEFAULT_LRU_MAX)
  const lru = new Map<string, Promise<string>>()

  return (url: string): Promise<string> => {
    if (!url) return Promise.resolve('')
    if (PASSTHROUGH_SCHEME.test(url)) return Promise.resolve(url)
    if (!isAttachmentPath(url)) return Promise.resolve('')

    const hit = lru.get(url)
    if (hit) {
      lru.delete(url)
      lru.set(url, hit)
      return hit.catch(() => '')
    }

    const raw = Promise.resolve()
      .then(() => guest.doc_get_attachment(docId, url))
      .then((b64) => {
        const bytes = decode(b64)
        return URL.createObjectURL(new Blob([bytes], { type: mimeFor(url) }))
      })

    raw.catch(() => {
      if (lru.get(url) === raw) lru.delete(url)
    })

    lru.set(url, raw)
    while (lru.size > maxEntries) {
      const oldest = lru.entries().next().value as [string, Promise<string>] | undefined
      if (!oldest) break
      lru.delete(oldest[0])
      revokeLater(oldest[1])
    }

    return raw.catch(() => '')
  }
}
