import { useEffect, useState } from 'react'
import { convertFileSrc, invoke } from '@tauri-apps/api/core'
import { emit as tauriEmit, listen as tauriListen } from '@tauri-apps/api/event'
import { encode } from '@/lib/base64'
import { isLocal, putAttachment, readBytes, readText } from '@/lib/files'
import { isDesktop } from '@/lib/platform'
import { privateOwner } from '@/lib/private'
import { useApi } from '@/lib/rpc'
import { useEngines } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { useConnection } from '@/store/connection'
import { on, onTopic } from '@/store/sessions'
import { formatFeedbackMessage } from './dispatcher'
import type { MediaControlEvent, MediaNote, MediaPeaksPayload, MediaReplyEvent } from './types'

type DynamicApi = Api & {
  answer_media_control?: (
    requestId: string,
    reply: MediaReplyEvent,
    session?: string | null,
  ) => Promise<unknown>
  media_reply?: (reply: MediaReplyEvent, session?: string | null) => Promise<unknown>
  media_snapshot?: (card: string, pngBase64: string, session?: string | null) => Promise<string | { path: string }>
  media_notes?: (card: string, session?: string | null) => Promise<MediaNote[]>
  media_notes_add?: (card: string, notes: MediaNote[], session?: string | null) => Promise<unknown>
}

type RawOnTopic = (topic: string, cb: (event: unknown) => void) => () => void
type RawOn = (topic: string, type: string, cb: (event: unknown) => void) => () => void

const MEDIA_CONTROL_TOPICS = [
  'media:control',
  'media.control@1',
  'artifact.media-control@1',
  'artifact.media-control-requested@1',
] as const

const MEDIA_NOTES_TOPICS = [
  'media:notes',
  'media.notes@1',
  'artifact.media-notes@1',
] as const

function isAbsolutePath(path: string): boolean {
  return path.startsWith('/') || /^[a-zA-Z]:[\\/]/.test(path)
}

function isUrl(path: string): boolean {
  return /^(?:https?|blob|data|asset):/i.test(path)
}

/**
 * Resolve a media file path into a playable URL for `<video>` / WaveSurfer.
 * Local desktop files use Tauri `asset://` (`convertFileSrc`) for zero-copy streaming & range seeks;
 * remote/private files fetch bytes over RPC and expose a properly MIME-typed `blob:` URL.
 */
export function useMediaUrl(path: string | null | undefined, mime: string, session?: string): string | null {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const owner = privateOwner(session)

  const [src, setSrc] = useState<string | null>(() => {
    if (!path) return null
    if (isUrl(path)) return path
    if (isLocal(active) && isAbsolutePath(path) && !owner) return convertFileSrc(path)
    return null
  })

  useEffect(() => {
    if (!path) {
      setSrc(null)
      return
    }
    if (isUrl(path)) {
      setSrc(path)
      return
    }
    if (isLocal(active) && isAbsolutePath(path) && !owner) {
      setSrc(convertFileSrc(path))
      return
    }
    let live = true
    let objectUrl = ''
    setSrc(null)
    readBytes(api, path, owner)
      .then((bytes) => {
        if (!live) return
        objectUrl = URL.createObjectURL(new Blob([bytes], { type: mime || 'application/octet-stream' }))
        setSrc(objectUrl)
      })
      .catch(() => {
        if (live) setSrc('')
      })
    return () => {
      live = false
      if (objectUrl) URL.revokeObjectURL(objectUrl)
    }
  }, [api, path, mime, active, owner])

  return src
}

/** Load JSON peaks from `MediaMeta.peaks_url` (supports HTTP/asset URLs as well as engine file paths). */
export async function fetchMediaPeaks(
  api: Api,
  peaksUrl: string,
  session?: string,
): Promise<MediaPeaksPayload | null> {
  try {
    if (isUrl(peaksUrl)) {
      const res = await fetch(peaksUrl)
      if (!res.ok) return null
      return (await res.json()) as MediaPeaksPayload
    }
    const text = await readText(api, peaksUrl, privateOwner(session))
    return JSON.parse(text) as MediaPeaksPayload
  } catch {
    return null
  }
}

/** Load caption text from an engine file path or URL. */
export async function fetchCaptionText(api: Api, path: string, session?: string): Promise<string | null> {
  try {
    if (isUrl(path)) {
      const res = await fetch(path)
      if (!res.ok) return null
      return await res.text()
    }
    return await readText(api, path, privateOwner(session))
  } catch {
    return null
  }
}

function normalizeControlEvent(raw: unknown): MediaControlEvent | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Record<string, unknown>
  const card = typeof r.card === 'string' ? r.card : typeof r.call_id === 'string' ? r.call_id : null
  const action = typeof r.action === 'string' ? r.action : null
  const request_id =
    typeof r.request_id === 'string' ? r.request_id : typeof r.id === 'string' ? r.id : null
  if (!card || !action || !request_id) return null
  return {
    card,
    action,
    args: r.args ?? r.params ?? r.payload,
    request_id,
    session: typeof r.session === 'string' ? r.session : undefined,
  }
}

/**
 * Subscribe to `media:control` events for this card across:
 * 1. The existing theuth RPC topic channel (`store/sessions.ts` `on` / `onTopic`, Pattern A)
 * 2. Tauri window events (`@tauri-apps/api/event` `listen('media:control')`)
 * 3. `window` CustomEvent (`media:control`) for local tests/bridges
 *
 * Deduplicates by `request_id` so the same command is never executed twice.
 */
export function subscribeMediaControl(
  cardIds: readonly string[],
  handler: (event: MediaControlEvent) => void | Promise<void>,
): () => void {
  const idSet = new Set(cardIds.filter(Boolean))
  const seen = new Set<string>()
  let active = true

  const dispatchIfMatch = (raw: unknown) => {
    if (!active) return
    const ev = normalizeControlEvent(raw)
    if (!ev) return
    if (!idSet.has(ev.card)) return
    if (seen.has(ev.request_id)) return
    seen.add(ev.request_id)
    if (seen.size > 256) {
      const first = seen.values().next().value
      if (first) seen.delete(first)
    }
    void handler(ev)
  }

  const cleanups: Array<() => void> = []

  // 1. Existing theuth RPC topic bus (reused by layout-agent, fence-snapshot, web-view-agent).
  const rawOnTopic = onTopic as unknown as RawOnTopic
  const rawOn = on as unknown as RawOn
  for (const topic of MEDIA_CONTROL_TOPICS) {
    cleanups.push(rawOnTopic(topic, dispatchIfMatch))
    cleanups.push(rawOn(topic, 'MediaControl', dispatchIfMatch))
    cleanups.push(rawOn(topic, 'MediaControlRequested', dispatchIfMatch))
  }

  // 2. Tauri IPC event channel (when running inside Tauri desktop shell).
  if (isDesktop()) {
    let unlisten: (() => void) | undefined
    void tauriListen<unknown>('media:control', (ev) => dispatchIfMatch(ev.payload))
      .then((fn) => {
        if (!active) fn()
        else unlisten = fn
      })
      .catch(() => {})
    cleanups.push(() => {
      unlisten?.()
    })
  }

  // 3. Browser window event bridge (useful for integration tests and local tooling).
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    const onWin = (ev: Event) => {
      const detail = (ev as CustomEvent<unknown>).detail
      dispatchIfMatch(detail)
    }
    window.addEventListener('media:control', onWin)
    cleanups.push(() => window.removeEventListener('media:control', onWin))
  }

  return () => {
    active = false
    for (const off of cleanups) off()
  }
}

/**
 * Subscribe to agent-added note updates (`media:notes` / `media.notes@1`) for this card.
 */
export function subscribeMediaNotes(
  cardIds: readonly string[],
  onNotes: (notes: MediaNote[]) => void,
): () => void {
  const idSet = new Set(cardIds.filter(Boolean))
  let active = true

  const handle = (raw: unknown) => {
    if (!active || !raw || typeof raw !== 'object') return
    const r = raw as Record<string, unknown>
    const card = typeof r.card === 'string' ? r.card : typeof r.call_id === 'string' ? r.call_id : null
    if (!card || !idSet.has(card)) return
    if (Array.isArray(r.notes)) {
      onNotes(r.notes as MediaNote[])
    }
  }

  const cleanups: Array<() => void> = []
  const rawOnTopic = onTopic as unknown as RawOnTopic
  for (const topic of MEDIA_NOTES_TOPICS) {
    cleanups.push(rawOnTopic(topic, handle))
  }

  if (isDesktop()) {
    let unlisten: (() => void) | undefined
    void tauriListen<unknown>('media:notes', (ev) => handle(ev.payload))
      .then((fn) => {
        if (!active) fn()
        else unlisten = fn
      })
      .catch(() => {})
    cleanups.push(() => unlisten?.())
  }

  return () => {
    active = false
    for (const off of cleanups) off()
  }
}

/**
 * Send a `media:reply` payload back to Rust over the active channel(s).
 */
export async function sendMediaReply(reply: MediaReplyEvent, session?: string): Promise<void> {
  const api = useConnection.getState().api as DynamicApi | null

  // 1. RPC reply method (Pattern A) if Lane A registered it on the engine API.
  if (api?.answer_media_control) {
    await api.answer_media_control(reply.request_id, reply, session ?? null).catch(() => {})
  } else if (api?.media_reply) {
    await api.media_reply(reply, session ?? null).catch(() => {})
  }

  // 2. Tauri window event channel.
  if (isDesktop()) {
    await tauriEmit('media:reply', reply).catch(() => {})
  }

  // 3. Window CustomEvent for local harnesses & tests.
  if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
    window.dispatchEvent(new CustomEvent('media:reply', { detail: reply }))
  }
}

/**
 * Persist a captured video frame PNG to Rust:
 * - Uses Lane A's `media_snapshot` RPC or Tauri IPC command when available
 * - Falls back to the existing `putAttachment(api, blob, 'png', owner)` upload path
 */
export async function saveSnapshotPng(
  api: Api,
  blob: Blob,
  cardId: string,
  session?: string,
): Promise<string> {
  const dynApi = api as DynamicApi
  const owner = privateOwner(session)
  const b64 = encode(new Uint8Array(await blob.arrayBuffer()))

  if (dynApi.media_snapshot) {
    const res = await dynApi.media_snapshot(cardId, b64, owner ?? null)
    return typeof res === 'string' ? res : res.path
  }

  if (isDesktop()) {
    try {
      const ipcPath = await invoke<string>('media_snapshot', {
        card: cardId,
        pngBase64: b64,
        session: owner ?? null,
      })
      if (typeof ipcPath === 'string' && ipcPath.length > 0) return ipcPath
    } catch {
      // Command not registered in Tauri shell yet; fall back to put_attachment.
    }
  }

  return await putAttachment(api, blob, 'png', owner)
}

/** Load persisted notes for a card from `media_notes` RPC or `<artifact.path>.notes.json` sidecar. */
export async function loadMediaNotes(api: Api, artifact: Artifact): Promise<MediaNote[]> {
  const dynApi = api as DynamicApi
  const owner = privateOwner(artifact.session)

  if (dynApi.media_notes) {
    try {
      const res = await dynApi.media_notes(artifact.call_id, owner ?? null)
      if (Array.isArray(res)) return res
    } catch {
      // Fall through to sidecar read.
    }
  }

  try {
    const raw = await readText(api, `${artifact.path}.notes.json`, owner)
    const parsed = JSON.parse(raw) as unknown
    if (Array.isArray(parsed)) return parsed as MediaNote[]
    if (parsed && typeof parsed === 'object' && Array.isArray((parsed as { notes?: unknown }).notes)) {
      return (parsed as { notes: MediaNote[] }).notes
    }
  } catch {
    // Sidecar does not exist yet.
  }
  return []
}

/** Persist newly created user note(s) via Lane A's `media_notes_add` RPC when available. */
export async function persistMediaNotes(api: Api, artifact: Artifact, notes: MediaNote[]): Promise<void> {
  const dynApi = api as DynamicApi
  const owner = privateOwner(artifact.session)
  if (dynApi.media_notes_add) {
    await dynApi.media_notes_add(artifact.call_id, notes, owner ?? null).catch(() => {})
  }
}

/** Post `[media feedback <card> · N notes]` into the card's chat session (contract §3). */
export async function sendMediaFeedback(
  api: Api,
  session: string,
  cardId: string,
  notes: readonly MediaNote[],
): Promise<void> {
  if (!session || notes.length === 0) return
  const message = formatFeedbackMessage(cardId, notes)
  await api.send_input(session, message, [], null)
}
