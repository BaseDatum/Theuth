// Attachment bytes over RPC (31 §8.2, §9): every container uploads through
// `put_attachment`; rendering uses `asset://` only when the file is on this
// Mac (local daemon), otherwise `get_attachment` → blob URL, 50 cached. A
// private tree's files (51 §4.2) are always fetched naming their session.

import { convertFileSrc } from '@tauri-apps/api/core'
import { revealItemInDir } from '@tauri-apps/plugin-opener'
import { notify as toast } from '@/lib/notify'
import { LOCAL } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import { type RpcClient, isTransportError } from '@/rpc/client'
import { decode, encode } from './base64'
import { isIosDevice } from './ios-zoom-guard'
import { container, isDesktop, isMobile } from './platform'
// Call-time only (`ownerOf`): `private.ts` imports `forgetPrivate` back.
import { usePrivate } from './private'

const MIME: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  bmp: 'image/bmp',
  svg: 'image/svg+xml',
  pdf: 'application/pdf',
  // 144 §10: the audio overview's `overview.mp3` through `get_attachment` must be typed for `<audio>` to play it.
  mp3: 'audio/mpeg',
  wav: 'audio/wav',
  ogg: 'audio/ogg',
  m4a: 'audio/mp4',
  flac: 'audio/flac',
  aac: 'audio/aac',
  mp4: 'video/mp4',
  webm: 'video/webm',
  mov: 'video/quicktime',
  m4v: 'video/mp4',
}

/** Lower-case extension without the dot; `''` when none. */
export const extOf = (name: string): string => {
  const base = name.slice(Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\')) + 1)
  const i = base.lastIndexOf('.')
  return i <= 0 ? '' : base.slice(i + 1).toLowerCase()
}

/** Decimal, as the TUI and the engine's limit: `84 kB`, `1.2 MB`, `312 B`, `4.7 GB`. */
export const fmtBytes = (n: number): string =>
  n < 1e3 ? `${n} B` : n < 1e6 ? `${(n / 1e3).toFixed(n < 1e4 ? 1 : 0)} kB` : n < 1e9 ? `${(n / 1e6).toFixed(1)} MB` : `${(n / 1e9).toFixed(1)} GB`

/** MIME subtypes whose `put_attachment` ext differs (45 §7.1: files are named by container). */
const EXT: Record<string, string> = { jpeg: 'jpg', mp4: 'm4a', mpeg: 'mp3', 'octet-stream': '' }

/** `put_attachment` ext for a file: from its name when named (empty for extensionless names like `Makefile` or `LICENSE`),
 * else from its MIME type (pasted images and voice recordings have no name). */
export const extFor = (file: Blob & { name?: string }): string => {
  if (file.name) return extOf(file.name)
  // `audio/webm;codecs=opus` → `webm`.
  const sub = file.type.split(/[/;]/)[1] ?? ''
  return EXT[sub] ?? sub
}

/** Upload `file` and get back the engine-side path for `send_input.files`; a private `session` routes it to its scratch root (51 §4.5). */
export async function putAttachment(api: Api, file: Blob, ext: string, session?: string): Promise<string> {
  const b64 = encode(new Uint8Array(await file.arrayBuffer()))
  return session ? api.put_session_attachment(session, b64, ext) : api.put_attachment(b64, ext)
}

/** The file is on this machine (desktop shell talking to the local daemon): paths open, reveal and `asset://` work. */
export const isLocal = (active: string): boolean => isDesktop() && active === LOCAL

/** Whether `path` is an absolute filesystem path (`asset://` cannot serve relative paths like `attachments/<sha16>.png`). */
const isAbsolutePath = (path: string): boolean => path.startsWith('/') || /^[a-zA-Z]:[\\/]/.test(path)

const LRU_MAX = 50
/** One cached blob: the URL's promise, the `Blob` behind it once fetched (`peekBlob`), and how many mounted consumers (`pin`) still hold it. */
type Entry = { p: Promise<string>; refs: number; blob?: Blob }
/** Blob entries by engine path, insertion-ordered; re-inserted on hit so the oldest is first. */
const lru = new Map<string, Entry>()
/** Entries the LRU evicted while a consumer still held them — alive until the last `unpin` revokes them. */
const held = new Map<string, Entry>()
/** The `Blob` behind every live cached blob URL, so a tap handler can read it synchronously (`peekBlob`). Dropped exactly when the URL is revoked. */
const blobs = new Map<string, Blob>()
/** Revoke an entry's blob URL (and forget its `Blob`) once its fetch settled; a failed fetch has nothing to revoke. */
const revoke = (e: Entry): void =>
  void e.p.then(
    (url) => {
      URL.revokeObjectURL(url)
      blobs.delete(url)
    },
    () => {},
  )
/** Known byte sizes of attachments seen via `seedFile` or `resolveFile` (display-only, e.g. note file blocks). */
const sizes = new Map<string, number>()

/** Known byte size of an attachment path when uploaded or fetched in this session, else `undefined`. */
export const fileSize = (path: string): number | undefined => sizes.get(path)

/** A private tree's scratch path (`agent/src/private.rs`: `theuth-private-<128 random bits>`). */
const SCRATCH = /\/theuth-private-[0-9a-f]{32}\//
/** Paths cached under a private session: forgotten with the tree (`forgetPrivate`). */
const owned = new Set<string>()

/**
 * The session a body fetch names (51 §4.2: the engine serves a private tree's files only to its owner): the caller's
 * `session` (only ever a private one — `authorize` fails closed on an unknown durable id), else, for a renderer that
 * carries none (the composer's held strip, queued chips, the attach picker), the owned tree's root when `path` is
 * under a scratch dir. `undefined` keeps the durable one-argument call.
 */
function ownerOf(path: string, session: string | undefined): string | undefined {
  const s = session ?? (SCRATCH.test(path) ? usePrivate.getState().current?.root : undefined)
  if (s) owned.add(path)
  return s
}

const fetchB64 = (api: Api, path: string, session: string | undefined): Promise<string> => {
  const s = ownerOf(path, session)
  return s ? api.get_attachment(path, s) : api.get_attachment(path)
}

/** 51 §4.2: nothing private outlives the tree in the client — drop its cached blob URLs and texts. */
export function forgetPrivate(): void {
  for (const path of owned) {
    const e = lru.get(path) ?? held.get(path)
    if (e) revoke(e)
    lru.delete(path)
    held.delete(path)
    sizes.delete(path)
    deleteText(path)
  }
  owned.clear()
}

/**
 * A URL an `<img>` can load for `path` on the engine: `asset://` (synchronous)
 * when the file is on this machine (macOS shell, local daemon) and not private
 * (the asset scope is `data_dir` only), else the bytes come over RPC and live
 * in a blob URL. Failures are not cached, and an eviction never revokes a URL
 * a `pin` still holds — that revoke lands between the fetch's settle and the
 * `<img>`'s commit, and it is how every remote rail thumb broke while the
 * single fresh fetch of a selected artifact always worked.
 */
export function resolveFile(api: Api, path: string, active: string, session?: string): string | Promise<string> {
  if (isLocal(active) && isAbsolutePath(path) && !ownerOf(path, session)) return convertFileSrc(path)
  const hit = held.get(path) ?? lru.get(path)
  if (hit) {
    // Held-again or a hit: either way (re-)enter the cache at the newest position.
    held.delete(path)
    lru.delete(path)
    lru.set(path, hit)
    return hit.p
  }
  const p = fetchB64(api, path, session).then((b64) => {
    const bytes = decode(b64)
    sizes.set(path, bytes.byteLength)
    const blob = new Blob([bytes], { type: MIME[extOf(path)] ?? 'application/octet-stream' })
    const url = URL.createObjectURL(blob)
    blobs.set(url, blob)
    entry.blob = blob
    return url
  })
  p.catch(() => {
    lru.delete(path)
    held.delete(path)
  })
  const entry = remember(path, p)
  return p
}

/** Enter `path` at the newest position; past `LRU_MAX` the oldest goes (held while pinned, else revoked). */
function remember(path: string, p: Promise<string>): Entry {
  const entry: Entry = { p, refs: 0 }
  lru.set(path, entry)
  if (lru.size > LRU_MAX) {
    const [oldest, e] = lru.entries().next().value as [string, Entry]
    lru.delete(oldest)
    if (e.refs > 0) held.set(oldest, e)
    else revoke(e)
  }
  return entry
}

/**
 * The bytes of a cached file, synchronously: by engine `path` (a `resolveFile`/`seedFile` entry, held ones included) or by
 * the `blob:` URL it handed out. `undefined` before the fetch settles and after the URL was revoked — it holds nothing the
 * URL does not. A tap handler needs this: `navigator.share` only runs inside the gesture's own turn (see `saveOrShare`).
 */
export function peekBlob(urlOrPath: string): Blob | undefined {
  return blobs.get(urlOrPath) ?? (lru.get(urlOrPath) ?? held.get(urlOrPath))?.blob
}

/**
 * `path` was just uploaded from `file`: its blob URL is the local bytes, so the held strip's thumbnail shows at once
 * instead of fetching back over `get_attachment` what the client already has (on a phone, a second photo-sized round
 * trip). No-op when cached.
 */
export function seedFile(path: string, file: Blob, session?: string): void {
  sizes.set(path, file.size)
  if (lru.has(path) || held.has(path) || typeof URL.createObjectURL !== 'function') return
  ownerOf(path, session)
  const url = URL.createObjectURL(file)
  blobs.set(url, file)
  remember(path, Promise.resolve(url)).blob = file
}

/**
 * Keep `path`'s blob URL alive across an LRU eviction: the rail mounts more thumbnails than the cache holds
 * (a stock engine's images and svg/pdf previews alone outnumber the 50), so an eviction during the mount would
 * otherwise revoke the URL out from under the `<img>` that still holds it. Every `pin` pairs with an `unpin`.
 */
export function pin(path: string): void {
  const e = lru.get(path) ?? held.get(path)
  if (e) e.refs++
}

/** Release a `pin`; the last one revokes the URL at once when the LRU already evicted its entry. */
export function unpin(path: string): void {
  const e = lru.get(path) ?? held.get(path)
  if (e) release(path, e)
}

function release(path: string, e: Entry): void {
  if (e.refs === 0) return
  e.refs--
  if (e.refs === 0 && held.get(path) === e) {
    held.delete(path)
    revoke(e)
  }
}

/** Largest artifact a menu-open prefetch reads into memory: no existing blob limit (only the 20 MB text one), so 200 MB; unknown sizes are skipped. */
export const PREFETCH_MAX_BYTES = 200 * 1024 * 1024

/**
 * Start fetching `path` into the blob cache so `peekBlob` has it by the time the user taps Save (WebKit starts
 * `navigator.share` only inside the tap's own turn, so a cold file cannot be fetched in the tap). Only where a save
 * shares via Web Share (`sharesFiles`) and for a known `bytes` ≤ `PREFETCH_MAX_BYTES`; a cached or in-flight entry is
 * reused (`resolveFile` keeps its promise in the LRU), so repeat calls fetch once. Failures are swallowed: the tap then
 * falls back to the Share toast. Returns a release for the hold this takes on the entry — without it the LRU could
 * revoke the entry before the tap — or `undefined` when nothing was started. Call the release once the menu closes.
 */
export function prefetchBlob(api: Api, path: string, active: string, bytes: number | undefined, session?: string): (() => void) | undefined {
  if (!sharesFiles() || bytes === undefined || bytes > PREFETCH_MAX_BYTES) return undefined
  try {
    Promise.resolve(resolveFile(api, path, active, session)).catch(() => {})
  } catch {
    return undefined
  }
  const e = lru.get(path) ?? held.get(path)
  if (!e) return undefined
  e.refs++
  let done = false
  return () => {
    if (done) return
    done = true
    release(path, e)
  }
}

/** Bytes of an engine file via `get_attachment`; uncached (pdf.js transfers the buffer to its worker). */
export const readBytes = (api: Api, path: string, session?: string): Promise<Uint8Array<ArrayBuffer>> =>
  fetchB64(api, path, session).then(decode)

/**
 * 120 §9b: a URL a *document* frame can load — always the bytes over RPC in a typed `blob:` (`application/pdf`), on the
 * local path too, never `convertFileSrc`. A blob of that type runs no script; the asset protocol sniffs HTML out of
 * mis-named bytes and serves it at the shared `asset://localhost` origin. Images keep `resolveFile`. Uncached: the
 * caller revokes the URL when its frame unmounts.
 */
export const resolveDocument = (api: Api, path: string, session?: string): Promise<string> =>
  readBytes(api, path, session).then((bytes) => URL.createObjectURL(new Blob([bytes], { type: 'application/pdf' })))

const TEXT_LRU_MAX = 64
const TEXT_LRU_MAX_BYTES = 20 * 1024 * 1024
type TextEntry = { p: Promise<string>; bytes: number }
const texts = new Map<string, TextEntry>()
let textBytes = 0

function deleteText(path: string): void {
  const cur = texts.get(path)
  if (!cur) return
  texts.delete(path)
  textBytes -= cur.bytes
}

function pruneTexts(): void {
  while (texts.size > TEXT_LRU_MAX || (textBytes > TEXT_LRU_MAX_BYTES && texts.size > 0)) {
    const oldest = texts.keys().next().value
    if (oldest === undefined) break
    deleteText(oldest)
  }
}

/** UTF-8 text of an engine file via `get_attachment` (works locally and through the relay); cached (byte-budgeted LRU), failures are not. */
export function readText(api: Api, path: string, session?: string): Promise<string> {
  const hit = texts.get(path)
  if (hit) {
    texts.delete(path)
    texts.set(path, hit)
    return hit.p
  }
  const entry: TextEntry = { p: null as unknown as Promise<string>, bytes: 0 }
  const p = readBytes(api, path, session).then((b) => {
    const text = new TextDecoder().decode(b)
    if (texts.get(path) === entry) {
      if (b.byteLength > TEXT_LRU_MAX_BYTES) {
        deleteText(path)
      } else {
        entry.bytes = b.byteLength
        textBytes += b.byteLength
        pruneTexts()
      }
    }
    return text
  })
  entry.p = p
  p.catch(() => {
    if (texts.get(path) === entry) deleteText(path)
  })
  texts.set(path, entry)
  pruneTexts()
  return p
}

/**
 * `readText`, retried once when the first read found the socket down: the read an artifact view issues right after an
 * iPad foregrounds lands in the client's `reconnecting`/probe window and rejects `not connected`; the next `open`
 * repeats it. Any other failure, and a second transport failure, reject to the caller.
 */
export async function readTextOnline(api: Api, client: Pick<RpcClient, 'onState'> | null, path: string, session?: string): Promise<string> {
  try {
    return await readText(api, path, session)
  } catch (e) {
    if (!client || !isTransportError(e)) throw e
    const { promise, resolve } = Promise.withResolvers<void>()
    // `onState` calls back at once with the current state, before `off` is assigned.
    let off: (() => void) | undefined
    let open = false
    off = client.onState((s) => {
      if (s !== 'open') return
      open = true
      off?.()
      resolve()
    })
    if (open) off()
    await promise
    return readText(api, path, session)
  }
}

/** Trigger a download of a resolved URL (e.g. a `blob:` URL from `resolveFile`) under `name`. On iOS a cached blob URL goes to the share sheet (`saveOrShare`). */
export function triggerDownload(url: string, name: string): void {
  const cached = sharesFiles() ? peekBlob(url) : undefined
  if (cached) {
    void saveOrShare(cached, name)
    return
  }
  clickDownload(url, name)
}

const clickDownload = (url: string, name: string): void => {
  const el = document.createElement('a')
  el.href = url
  el.download = name
  el.click()
}

/** iOS (the shell or Safari, iPadOS included): where a "save" is the share sheet, so its menu items say so. */
export const saveLabel = (noun?: string): string =>
  isIosDevice() ? (noun ? `Save or share ${noun}` : 'Save or share…') : noun ? `Download ${noun}` : 'Download'

/** Whether a save here goes through `navigator.share({ files })`: iOS or a mobile shell whose webview implements Web Share with files. */
export const sharesFiles = (): boolean =>
  (isIosDevice() || isMobile()) && typeof navigator !== 'undefined' && typeof navigator.share === 'function' && typeof navigator.canShare === 'function'

/** A type for the share sheet's `File`: the blob's own, else by extension. */
const mimeFor = (blob: Blob, name: string, mime?: string): string => mime || blob.type || MIME[extOf(name)] || 'application/octet-stream'

/**
 * Save `blob` as `name` — on iOS by the share sheet (Save Video / Save Image / Save to Files), elsewhere by `<a download>`.
 *
 * iOS rule: WKWebView ignores `<a download>` on a blob URL and the shell has no download handler, so the share sheet
 * is the only save path. WebKit starts `navigator.share` only inside the tap's own synchronous turn: after an `await` it
 * rejects with `NotAllowedError`. So call this from the handler with a blob you already hold (`peekBlob`); a blob that
 * needed an `await` first is offered with a "Share" toast instead (`offerShare`), whose tap is a fresh gesture.
 * The call starts the share synchronously (an async function runs to its first `await`).
 *
 * `'shared'` — the sheet completed; `'cancelled'` — the user closed it (no notice); `'offered'` — the gesture had
 * expired and a Share toast waits; `'downloaded'` — no Web Share with files here (or it failed), the `<a download>` ran.
 */
export async function saveOrShare(blob: Blob, name: string, mime?: string): Promise<'shared' | 'cancelled' | 'offered' | 'downloaded'> {
  const file = new File([blob], name, { type: mimeFor(blob, name, mime) })
  if (!sharesFiles() || !navigator.canShare({ files: [file] })) return downloadBlob(blob, name)
  try {
    // WKWebView turns `title` into a second item (a stray text.txt), so share the File alone; the file's name travels on the File.
    await navigator.share({ files: [file] })
    return 'shared'
  } catch (e) {
    const err = (e as { name?: string } | null)?.name
    if (err === 'AbortError') return 'cancelled'
    if (err === 'NotAllowedError') {
      offerShare(blob, name, mime)
      return 'offered'
    }
    return downloadBlob(blob, name)
  }
}

/** The `<a download>` path for a blob URL this call creates (and so may revoke); a toast only if even that throws. */
function downloadBlob(blob: Blob, name: string): 'downloaded' {
  const href = URL.createObjectURL(blob)
  try {
    clickDownload(href, name)
  } catch (e) {
    toast.error(e instanceof Error ? e.message : `Could not save ${name}`)
  }
  // A synchronous click has read the URL; Safari needs it alive a moment longer for the navigation to start.
  setTimeout(() => URL.revokeObjectURL(href), 1000)
  return 'downloaded'
}

/** A "Ready to save" notice whose Share button is the fresh tap `navigator.share` needs; a refusal there downloads. */
function offerShare(blob: Blob, name: string, mime?: string): void {
  toast(`Ready to save: ${name}`, {
    duration: Infinity,
    action: {
      label: 'Share',
      onClick: () => {
        const file = new File([blob], name, { type: mimeFor(blob, name, mime) })
        navigator.share({ files: [file] }).catch((e: unknown) => {
          if ((e as { name?: string } | null)?.name !== 'AbortError') downloadBlob(blob, name)
        })
      },
    },
  })
}

/**
 * iOS two-step save for bytes that may not be in hand: `cached` (from `peekBlob`, read in the tap's turn) goes to the
 * share sheet at once; otherwise `load` runs and the result is offered with a Share toast — never shared after the
 * `await`, which WebKit would refuse. Callers branch on `sharesFiles()`.
 */
export async function saveOrOfferShare(name: string, cached: Blob | undefined, load: () => Promise<Blob>): Promise<void> {
  if (cached) {
    await saveOrShare(cached, name)
    return
  }
  offerShare(await load(), name)
}

/** The bytes behind a URL: the cache's `Blob` when `url` is one of its blob URLs, else fetched. */
export const blobOfUrl = async (url: string): Promise<Blob> => {
  const hit = peekBlob(url)
  if (hit) return hit
  const res = await fetch(url)
  if (!res.ok) throw new Error(`HTTP ${res.status}`)
  return res.blob()
}

/**
 * Save an engine file (a card's `⋯` menu, the artifact viewer) under `name`. iOS: the cached blob (a player or card
 * already fetched it) shares inside the tap; else it is fetched and offered with a Share toast. Elsewhere: download the
 * blob URL `resolveFile` gives.
 */
export async function saveEngineFile(api: Api, path: string, active: string, name: string, session?: string): Promise<void> {
  if (!sharesFiles()) return triggerDownload(await resolveFile(api, path, active, session), name)
  await saveOrOfferShare(name, peekBlob(path), async () => blobOfUrl(await resolveFile(api, path, active, session)))
}

/**
 * Put `blob` somewhere the user can reach. Browser: a download named `name`. iOS: the share sheet (`saveOrShare`).
 * Desktop shell on the local daemon: the daemon's attachment store, revealed in the file manager (the only byte sink
 * the shell has; no fs plugin). ponytail: content-addressed name and fixed folder; `@tauri-apps/plugin-fs` + the
 * `save()` dialog if Sky wants to pick.
 */
export async function saveBlob(api: Api, blob: Blob, name: string, ext: string) {
  if (container() === 'web' || isMobile()) {
    // The blob URL a download makes is this call's own: unlike `resolveFile`'s cached ones (a mounted player may hold
    // those), it is revoked in `downloadBlob`.
    await saveOrShare(blob, `${name}.${ext}`)
    return
  }
  const path = await putAttachment(api, blob, ext)
  await revealItemInDir(path)
  toast.success(`Saved ${path}`)
}
