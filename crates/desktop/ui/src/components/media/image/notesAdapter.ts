import { ShapeType, boundsFromPoints, type ImageAnnotation, type Polygon, type Polyline, type Rectangle } from '@annotorious/annotorious'
import { requestFollowBottom } from '@/components/chat/follow'
import type { Api } from '@/rpc/bindings/client'
import type { MediaNote as WireMediaNote } from '@/rpc/bindings/method.artifact.output'
import { useConnection } from '@/store/connection'
import { onTopic, useSessions } from '@/store/sessions'
import type {
  MediaNote,
  MediaNoteAuthor,
  MediaNoteSelector,
  W3CFragmentSelector,
  W3CSvgSelector,
} from './types'

export const MEDIA_NOTES_TOPIC = 'media:notes@1'

const MEDIA_FRAGS_URI = 'http://www.w3.org/TR/media-frags/'
const STORAGE_PREFIX = 'theuth.media.notes.'
const PRECISION = 4

function clamp01(n: number): number {
  if (!Number.isFinite(n)) return 0
  return Math.min(1, Math.max(0, n))
}

function round(n: number, decimals = PRECISION): number {
  const factor = 10 ** decimals
  return Math.round(n * factor) / factor
}

/**
 * Normalize a pixel rectangle into a W3C Media FragmentSelector (`xywh=percent:x,y,w,h`).
 * Percentages (0..100) are W3C-standard and resolution-independent (0..1 normalized * 100).
 */
export function normalizeRectToSelector(
  rect: { x: number; y: number; w: number; h: number },
  naturalWidth: number,
  naturalHeight: number,
): W3CFragmentSelector {
  const width = Math.max(1, naturalWidth)
  const height = Math.max(1, naturalHeight)
  const nx = clamp01(rect.x / width)
  const ny = clamp01(rect.y / height)
  const nw = clamp01(Math.min(rect.w / width, 1 - nx))
  const nh = clamp01(Math.min(rect.h / height, 1 - ny))
  const px = round(nx * 100)
  const py = round(ny * 100)
  const pw = round(nw * 100)
  const ph = round(nh * 100)
  return {
    type: 'FragmentSelector',
    conformsTo: MEDIA_FRAGS_URI,
    value: `xywh=percent:${px},${py},${pw},${ph}`,
  }
}

/**
 * Normalize pixel polygon/freehand points into a W3C SvgSelector with `viewBox="0 0 1 1"`.
 * Closed shapes emit `<polygon points="..."/>`; open strokes emit `<path d="..."/>`.
 */
export function normalizePointsToSvgSelector(
  points: ReadonlyArray<readonly number[]>,
  naturalWidth: number,
  naturalHeight: number,
  closed = true,
): W3CSvgSelector {
  const width = Math.max(1, naturalWidth)
  const height = Math.max(1, naturalHeight)
  const norm = points
    .filter((pt) => pt.length >= 2)
    .map((pt) => [round(clamp01(pt[0]! / width)), round(clamp01(pt[1]! / height))] as const)

  if (closed) {
    const pts = norm.map(([x, y]) => `${x},${y}`).join(' ')
    return {
      type: 'SvgSelector',
      value: `<svg viewBox="0 0 1 1"><polygon points="${pts}" /></svg>`,
    }
  }

  const d = norm.map(([x, y], i) => `${i === 0 ? 'M' : 'L'} ${x} ${y}`).join(' ')
  return {
    type: 'SvgSelector',
    value: `<svg viewBox="0 0 1 1"><path d="${d}" fill="none" /></svg>`,
  }
}

/**
 * Parse a `FragmentSelector` value into normalized `[0..1]` `{ x, y, w, h }`.
 * Accepts `xywh=percent:x,y,w,h` (0..100), `xywh=normalized:x,y,w,h` (0..1),
 * `xywh=pixel:x,y,w,h`, or bare `xywh=x,y,w,h` (treated as 0..1 when all <= 1, else pixel).
 */
export function parseNormalizedFragment(
  value: string,
  naturalWidth = 1,
  naturalHeight = 1,
): { x: number; y: number; w: number; h: number } | null {
  const trimmed = value.trim()
  const match = /^xywh=(?:(percent|normalized|pixel):)?([-\d.]+),([-\d.]+),([-\d.]+),([-\d.]+)$/i.exec(trimmed)
  if (!match) return null
  const unit = match[1]?.toLowerCase()
  const rawX = Number(match[2])
  const rawY = Number(match[3])
  const rawW = Number(match[4])
  const rawH = Number(match[5])
  if (![rawX, rawY, rawW, rawH].every(Number.isFinite)) return null

  if (unit === 'percent') {
    return {
      x: clamp01(rawX / 100),
      y: clamp01(rawY / 100),
      w: clamp01(rawW / 100),
      h: clamp01(rawH / 100),
    }
  }

  if (unit === 'normalized' || (!unit && Math.max(rawX, rawY, rawW, rawH) <= 1)) {
    return {
      x: clamp01(rawX),
      y: clamp01(rawY),
      w: clamp01(rawW),
      h: clamp01(rawH),
    }
  }

  const w = Math.max(1, naturalWidth)
  const h = Math.max(1, naturalHeight)
  return {
    x: clamp01(rawX / w),
    y: clamp01(rawY / h),
    w: clamp01(rawW / w),
    h: clamp01(rawH / h),
  }
}

/**
 * Extract normalized `[x, y]` points (and whether the shape is closed) from a W3C `SvgSelector`.
 * Supports `<polygon>`, `<polyline>`, `<path>`, and `<rect>` inside `<svg>`.
 * If a non-unit `viewBox="minX minY vbW vbH"` is present, coordinates are normalized against it.
 */
export function parseNormalizedSvgPoints(
  svg: string,
  naturalWidth = 1,
  naturalHeight = 1,
): { points: [number, number][]; closed: boolean; isRect?: { x: number; y: number; w: number; h: number } } | null {
  const vbMatch = /viewBox=["']\s*([-\d.]+)[\s,]+([-\d.]+)[\s,]+([-\d.]+)[\s,]+([-\d.]+)\s*["']/i.exec(svg)
  let scaleX = 1
  let scaleY = 1
  let offsetX = 0
  let offsetY = 0
  if (vbMatch) {
    offsetX = Number(vbMatch[1]) || 0
    offsetY = Number(vbMatch[2]) || 0
    const vbW = Number(vbMatch[3])
    const vbH = Number(vbMatch[4])
    if (Number.isFinite(vbW) && vbW > 0) scaleX = vbW
    if (Number.isFinite(vbH) && vbH > 0) scaleY = vbH
  }

  const normalizePair = (x: number, y: number): [number, number] => {
    const sx = !vbMatch && Math.max(x, y) > 1 ? Math.max(1, naturalWidth) : scaleX
    const sy = !vbMatch && Math.max(x, y) > 1 ? Math.max(1, naturalHeight) : scaleY
    return [clamp01((x - offsetX) / sx), clamp01((y - offsetY) / sy)]
  }

  const polyMatch = /<(polygon|polyline)\b[^>]*\bpoints=["']([^"']+)["']/i.exec(svg)
  if (polyMatch) {
    const closed = polyMatch[1]!.toLowerCase() === 'polygon'
    const nums = polyMatch[2]!.trim().match(/-?\d*\.?\d+(?:e[-+]?\d+)?/gi)?.map(Number) ?? []
    const points: [number, number][] = []
    for (let i = 0; i + 1 < nums.length; i += 2) {
      points.push(normalizePair(nums[i]!, nums[i + 1]!))
    }
    return points.length >= 2 ? { points, closed } : null
  }

  const pathMatch = /<path\b[^>]*\bd=["']([^"']+)["']/i.exec(svg)
  if (pathMatch) {
    const d = pathMatch[1]!
    const closed = /z\s*$/i.test(d.trim())
    const nums = d.match(/-?\d*\.?\d+(?:e[-+]?\d+)?/gi)?.map(Number) ?? []
    const points: [number, number][] = []
    for (let i = 0; i + 1 < nums.length; i += 2) {
      points.push(normalizePair(nums[i]!, nums[i + 1]!))
    }
    return points.length >= 2 ? { points, closed } : null
  }

  const rectMatch = /<rect\b([^>]+)>/i.exec(svg)
  if (rectMatch) {
    const attrs = rectMatch[1]!
    const num = (name: string) => {
      const m = new RegExp(`\\b${name}=["']([-\\d.]+)["']`, 'i').exec(attrs)
      return m ? Number(m[1]) : NaN
    }
    const rx = num('x')
    const ry = num('y')
    const rw = num('width')
    const rh = num('height')
    if ([rx, ry, rw, rh].every(Number.isFinite)) {
      const [nx, ny] = normalizePair(rx, ry)
      const sx = !vbMatch && Math.max(rx, ry, rw, rh) > 1 ? Math.max(1, naturalWidth) : scaleX
      const sy = !vbMatch && Math.max(rx, ry, rw, rh) > 1 ? Math.max(1, naturalHeight) : scaleY
      const nw = clamp01(rw / sx)
      const nh = clamp01(rh / sy)
      return {
        points: [
          [nx, ny],
          [nx + nw, ny],
          [nx + nw, ny + nh],
          [nx, ny + nh],
        ],
        closed: true,
        isRect: { x: nx, y: ny, w: nw, h: nh },
      }
    }
  }

  return null
}

/**
 * Convert a `MediaNoteSelector` (normalized) into an Annotorious `Shape` in image pixel coordinates.
 */
export function selectorToAnnotoriousShape(
  selector: MediaNoteSelector,
  naturalWidth: number,
  naturalHeight: number,
): Rectangle | Polygon | null {
  const width = Math.max(1, naturalWidth)
  const height = Math.max(1, naturalHeight)

  if (selector.type === 'FragmentSelector') {
    const norm = parseNormalizedFragment(selector.value, width, height)
    if (!norm) return null
    const x = norm.x * width
    const y = norm.y * height
    const w = norm.w * width
    const h = norm.h * height
    return {
      type: ShapeType.RECTANGLE,
      geometry: {
        x,
        y,
        w,
        h,
        bounds: { minX: x, minY: y, maxX: x + w, maxY: y + h },
      },
    }
  }

  if (selector.type === 'SvgSelector') {
    const parsed = parseNormalizedSvgPoints(selector.value, width, height)
    if (!parsed) return null
    if (parsed.isRect) {
      const x = parsed.isRect.x * width
      const y = parsed.isRect.y * height
      const w = parsed.isRect.w * width
      const h = parsed.isRect.h * height
      return {
        type: ShapeType.RECTANGLE,
        geometry: {
          x,
          y,
          w,
          h,
          bounds: { minX: x, minY: y, maxX: x + w, maxY: y + h },
        },
      }
    }
    const pxPoints: [number, number][] = parsed.points.map(([nx, ny]) => [nx * width, ny * height])
    return {
      type: ShapeType.POLYGON,
      geometry: {
        points: pxPoints,
        bounds: boundsFromPoints(pxPoints),
      },
    }
  }

  return null
}

/** Convert an Annotorious `ImageAnnotation` into a normalized W3C `MediaNote`. */
export function annotoriousToMediaNote(
  annotation: ImageAnnotation,
  opts: {
    card: string
    naturalWidth: number
    naturalHeight: number
    tMs?: number
    author?: MediaNoteAuthor
    created?: string
  },
): MediaNote {
  const { card, naturalWidth, naturalHeight, tMs } = opts
  const shape = annotation.target.selector
  let selector: MediaNoteSelector

  if (shape.type === ShapeType.RECTANGLE) {
    const g = (shape as Rectangle).geometry
    selector = normalizeRectToSelector({ x: g.x, y: g.y, w: g.w, h: g.h }, naturalWidth, naturalHeight)
  } else if (shape.type === ShapeType.POLYGON) {
    const g = (shape as Polygon).geometry
    selector = normalizePointsToSvgSelector(g.points, naturalWidth, naturalHeight, true)
  } else if (shape.type === ShapeType.POLYLINE) {
    const g = (shape as Polyline).geometry
    const pts = g.points.map((p) => p.point)
    selector = normalizePointsToSvgSelector(pts, naturalWidth, naturalHeight, Boolean(g.closed))
  } else {
    const b = shape.geometry.bounds
    selector = normalizeRectToSelector(
      { x: b.minX, y: b.minY, w: b.maxX - b.minX, h: b.maxY - b.minY },
      naturalWidth,
      naturalHeight,
    )
  }

  const bodies = annotation.bodies ?? []
  const commentBody = bodies.find((b) => b.purpose === 'commenting' || !b.purpose)
  const tagBodies = bodies.filter((b) => b.purpose === 'tagging' && typeof b.value === 'string' && b.value.trim())
  const authorBody = bodies.find((b) => b.purpose === 'authoring')
  const author: MediaNoteAuthor =
    opts.author ??
    (authorBody?.value === 'agent' || annotation.target.creator?.id === 'agent' ? 'agent' : 'user')

  const tags = tagBodies.map((b) => String(b.value).trim())
  const text = typeof commentBody?.value === 'string' ? commentBody.value : ''

  const note: MediaNote = {
    id: annotation.id,
    card,
    ...(typeof tMs === 'number' && Number.isFinite(tMs) ? { t_ms: Math.round(tMs) } : {}),
    target: { selector },
    body: {
      text,
      ...(tags.length > 0 ? { tags } : {}),
    },
    author,
    created:
      opts.created ??
      (annotation.target.created instanceof Date
        ? annotation.target.created.toISOString()
        : typeof annotation.target.created === 'string'
          ? annotation.target.created
          : new Date().toISOString()),
  }

  return note
}

/** Convert a normalized `MediaNote` back into an Annotorious `ImageAnnotation` for display/editing. */
export function mediaNoteToAnnotorious(
  note: MediaNote,
  naturalWidth: number,
  naturalHeight: number,
): ImageAnnotation | null {
  const shape = selectorToAnnotoriousShape(note.target.selector, naturalWidth, naturalHeight)
  if (!shape) return null

  const bodies: ImageAnnotation['bodies'] = []
  if (note.body.text) {
    bodies.push({
      id: `${note.id}:comment`,
      annotation: note.id,
      purpose: 'commenting',
      value: note.body.text,
      creator: { id: note.author, name: note.author === 'agent' ? 'Agent' : 'You' },
    })
  }
  for (const [idx, tag] of (note.body.tags ?? []).entries()) {
    bodies.push({
      id: `${note.id}:tag:${idx}`,
      annotation: note.id,
      purpose: 'tagging',
      value: tag,
      creator: { id: note.author, name: note.author === 'agent' ? 'Agent' : 'You' },
    })
  }
  bodies.push({
    id: `${note.id}:author`,
    annotation: note.id,
    purpose: 'authoring',
    value: note.author,
  })

  return {
    id: note.id,
    bodies,
    target: {
      annotation: note.id,
      selector: shape,
      creator: { id: note.author, name: note.author === 'agent' ? 'Agent' : 'You' },
      created: new Date(note.created),
    },
  }
}

/** Format the chat feedback message per contract §3: `[media feedback <card> · N notes]` + inline notes. */
export function formatMediaFeedbackMessage(card: string, notes: readonly MediaNote[]): string {
  const header = `[media feedback ${card} · ${notes.length} notes]`
  if (notes.length === 0) return header

  const lines = notes.map((n, i) => {
    const author = n.author === 'agent' ? 'agent' : 'user'
    const time = typeof n.t_ms === 'number' ? ` @ ${n.t_ms}ms` : ''
    const tags = n.body.tags?.length ? ` [${n.body.tags.join(', ')}]` : ''
    const region = n.target.selector.value
    const text = n.body.text.trim() || '(no comment)'
    return `${i + 1}. (${author}${time})${tags} ${text}\n   selector: ${region}`
  })

  return `${header}\n${lines.join('\n')}\n\n\`\`\`json\n${JSON.stringify(notes, null, 2)}\n\`\`\``
}

export interface NotesTransportContext {
  session?: string | null
  artifactPath?: string
}

/**
 * Single swappable IPC transport for loading/saving per-card `MediaNote[]`.
 * Wired to Lane A's RPC methods (`media_notes_get`, `media_notes_put`, `media_notes_add`)
 * and Tauri desktop commands (`media_notes_read`, `media_notes_write`), with automatic
 * in-memory + localStorage fallback when offline or running in unit tests.
 */
export interface MediaNotesTransport {
  load(card: string, ctx?: NotesTransportContext): Promise<MediaNote[]>
  save(card: string, notes: MediaNote[], ctx?: NotesTransportContext): Promise<MediaNote[]>
}

type LegacyNotesApi = Partial<Api> & {
  media_notes?: (card: string, session?: string | null) => Promise<WireMediaNote[]>
  media_notes_save?: (card: string, notes: WireMediaNote[], session?: string | null) => Promise<WireMediaNote[] | void>
}

function fromWireMediaNote(note: WireMediaNote): MediaNote {
  return {
    id: note.id,
    card: note.card,
    ...(typeof note.t_ms === 'number' ? { t_ms: note.t_ms } : {}),
    target: {
      selector: note.target.selector as MediaNoteSelector,
      ...(note.target.normalized !== undefined && note.target.normalized !== null
        ? { normalized: note.target.normalized as true | Record<string, unknown> }
        : {}),
      ...(typeof note.target.source === 'string' ? { source: note.target.source } : {}),
    },
    body: {
      text: note.body.text,
      ...(Array.isArray(note.body.tags) ? { tags: note.body.tags } : {}),
    },
    author: note.author,
    created: note.created,
  }
}

function isTauriWindow(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

const memoryStore = new Map<string, MediaNote[]>()

function readFallbackNotes(card: string): MediaNote[] {
  const cached = memoryStore.get(card)
  if (cached) return cached.map((n) => ({ ...n }))
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_PREFIX + card)
    if (!raw) return []
    const parsed = JSON.parse(raw) as unknown
    if (Array.isArray(parsed)) {
      const notes = parsed as MediaNote[]
      memoryStore.set(card, notes)
      return notes.map((n) => ({ ...n }))
    }
  } catch {
    // Storage unavailable or malformed; keep in-memory store.
  }
  return []
}

function writeFallbackNotes(card: string, notes: MediaNote[]): MediaNote[] {
  const copy = notes.map((n) => ({ ...n }))
  memoryStore.set(card, copy)
  try {
    globalThis.localStorage?.setItem(STORAGE_PREFIX + card, JSON.stringify(copy))
  } catch {
    // Storage quota or unavailable; in-memory store still holds the notes.
  }
  return copy
}

/**
 * Default notes transport: one place to swap or mock.
 * Prefers Lane A's WebSocket RPC (`media_notes_get` / `media_notes_put`), then Tauri IPC
 * (`media_notes_read` / `media_notes_write`), then local fallback cache.
 */
export const defaultNotesTransport: MediaNotesTransport = {
  async load(card: string, ctx?: NotesTransportContext): Promise<MediaNote[]> {
    const api = useConnection.getState().api as LegacyNotesApi | null
    const session = ctx?.session ?? null
    if (typeof api?.media_notes_get === 'function') {
      try {
        const remote = await api.media_notes_get(card, session)
        if (Array.isArray(remote)) return writeFallbackNotes(card, remote.map(fromWireMediaNote))
      } catch {
        // Fall through to next transport.
      }
    } else if (typeof api?.media_notes === 'function') {
      try {
        const remote = await api.media_notes(card, session)
        if (Array.isArray(remote)) return writeFallbackNotes(card, remote.map(fromWireMediaNote))
      } catch {
        // Fall through to next transport.
      }
    }
    if (ctx?.artifactPath && isTauriWindow()) {
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        const remote = await invoke<unknown>('media_notes_read', { artifactPath: ctx.artifactPath })
        if (Array.isArray(remote)) return writeFallbackNotes(card, (remote as WireMediaNote[]).map(fromWireMediaNote))
      } catch {
        // Fall through to local cache.
      }
    }
    return readFallbackNotes(card)
  },

  async save(card: string, notes: MediaNote[], ctx?: NotesTransportContext): Promise<MediaNote[]> {
    const saved = writeFallbackNotes(card, notes)
    const api = useConnection.getState().api as LegacyNotesApi | null
    const session = ctx?.session ?? null
    if (typeof api?.media_notes_put === 'function') {
      try {
        const result = await api.media_notes_put(card, saved, session)
        if (Array.isArray(result)) return writeFallbackNotes(card, result.map(fromWireMediaNote))
        return saved
      } catch {
        // Fall through to fallback transports.
      }
    } else if (typeof api?.media_notes_save === 'function') {
      try {
        const result = await api.media_notes_save(card, saved, session)
        if (Array.isArray(result)) return writeFallbackNotes(card, result.map(fromWireMediaNote))
        return saved
      } catch {
        // Fall through to fallback transports.
      }
    } else if (typeof api?.media_notes_add === 'function') {
      try {
        const result = await api.media_notes_add(card, saved, session)
        if (Array.isArray(result)) return writeFallbackNotes(card, result.map(fromWireMediaNote))
        return saved
      } catch {
        // Fall through to fallback transports.
      }
    }
    if (ctx?.artifactPath && isTauriWindow()) {
      try {
        const { invoke } = await import('@tauri-apps/api/core')
        await invoke('media_notes_write', { artifactPath: ctx.artifactPath, notes: saved })
      } catch {
        // Local cache already updated.
      }
    }
    return saved
  },
}

let activeTransport: MediaNotesTransport = defaultNotesTransport

/** Swap the notes persistence transport (used by Lane A integration or vitest mocks). */
export function setNotesTransport(transport: MediaNotesTransport): void {
  activeTransport = transport
}

/** Reset the notes transport to `defaultNotesTransport` and optionally clear the fallback memory cache. */
export function resetNotesTransport(clearCache = false): void {
  activeTransport = defaultNotesTransport
  if (clearCache) memoryStore.clear()
}

export function loadCardNotes(card: string, ctx?: NotesTransportContext): Promise<MediaNote[]> {
  return activeTransport.load(card, ctx)
}

export function saveCardNotes(card: string, notes: MediaNote[], ctx?: NotesTransportContext): Promise<MediaNote[]> {
  return activeTransport.save(card, notes, ctx)
}

type RawOnTopic = (topic: string, cb: (event: unknown) => void) => () => void

/**
 * Subscribe to live `media:notes@1` (`MediaNotesUpdated`) events emitted by Lane A when an agent
 * calls `media_notes_add(card, notes)` or another window updates notes on this card.
 */
export function subscribeCardNotes(card: string, onUpdate: (notes: MediaNote[]) => void): () => void {
  const subscribeTopic = onTopic as unknown as RawOnTopic
  return subscribeTopic(MEDIA_NOTES_TOPIC, (raw) => {
    if (typeof raw !== 'object' || raw === null) return
    const ev = raw as { card?: unknown; notes?: unknown }
    if (ev.card !== card || !Array.isArray(ev.notes)) return
    const updated = writeFallbackNotes(card, ev.notes as MediaNote[])
    onUpdate(updated)
  })
}

export interface ChatSendDeps {
  send_input: (session: string, text: string, files: string[], delivery: null, clientId?: string) => Promise<unknown>
  steer: (session: string, text: string, clientId: string, files: string[]) => Promise<unknown>
  isRunning: (session: string) => boolean
  markSent: (session: string, text: string, files?: string[]) => void
  unmarkSent: (session: string, text: string) => void
  queueInput: (session: string, id: string, text: string) => void
  followBottom: (session: string) => void
}

function defaultChatSendDeps(): ChatSendDeps | null {
  const api = useConnection.getState().api
  if (!api) return null
  return {
    send_input: (session, text, files, delivery, clientId) => api.send_input(session, text, files, delivery, clientId),
    steer: (session, text, clientId, files) => api.steer(session, text, clientId, files),
    isRunning: (session) => Boolean(useSessions.getState().sessions[session]?.running),
    markSent: (session, text, files) => useSessions.getState().markSent(session, text, files),
    unmarkSent: (session, text) => useSessions.getState().unmarkSent(session, text),
    queueInput: (session, id, text) =>
      useSessions.getState().applyEvents([{ type: 'InputQueued', session, id, text, defer: false, files: [] }]),
    followBottom: (session) => requestFollowBottom(session),
  }
}

/**
 * Post `[media feedback <card> · N notes]` into the chat using the exact composer send path:
 * `steer` + `InputQueued` while a turn is running, else `markSent` + `send_input`.
 */
export async function sendMediaFeedbackToChat(
  session: string,
  card: string,
  notes: readonly MediaNote[],
  deps?: ChatSendDeps,
): Promise<string> {
  const body = formatMediaFeedbackMessage(card, notes)
  const target = deps ?? defaultChatSendDeps()
  if (!target) {
    throw new Error('Not connected to engine')
  }
  const clientId =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID()
      : `media-fb-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`

  target.followBottom(session)
  if (target.isRunning(session)) {
    target.queueInput(session, clientId, body)
    await target.steer(session, body, clientId, [])
  } else {
    target.markSent(session, body, [])
    try {
      await target.send_input(session, body, [], null, clientId)
    } catch (err) {
      target.unmarkSent(session, body)
      throw err
    }
  }
  return body
}
