import type { Artifact } from '@/rpc/bindings/method.artifact.output'

/**
 * Contract §1: Card metadata emitted by Rust (`MediaMeta`).
 * `Artifact` from generated bindings may not yet include `media` while Lane A builds in parallel,
 * so we read it defensively alongside `tool.args`.
 */
export interface MediaCaptionTrack {
  lang: string
  label: string
  path: string
}

export interface MediaGalleryItem {
  path: string
  name: string
  mime: string
  bytes: number
  width?: number
  height?: number
}

export interface MediaMeta {
  kind: 'video' | 'audio' | 'image'
  path: string
  mime: string
  bytes: number
  duration_ms?: number
  width?: number
  height?: number
  fps?: number
  sample_rate?: number
  channels?: number
  peaks_url?: string
  captions?: MediaCaptionTrack[]
  poster?: string
  group?: string
  /** Multi-image gallery items emitted by Lane A for `show{paths:[...]}`. */
  items?: MediaGalleryItem[]
  /** Optional multi-image paths when `show{paths:[...]}` stores them on metadata. */
  paths?: string[]
  /** Optional comparison image path when `show{path, compare_to}` stores it on metadata. */
  compare_to?: string
}

/** Artifact extended with optional partial `media` metadata (compatible with both generated `Artifact` and partial test fixtures). */
export type MediaArtifact = Omit<Artifact, 'media'> & {
  media?: Partial<MediaMeta> | Artifact['media']
}

/** Contract §3: W3C Media Fragment selector (`xywh=percent:x,y,w,h`). */
export interface W3CFragmentSelector {
  type: 'FragmentSelector'
  conformsTo: 'http://www.w3.org/TR/media-frags/'
  value: string
}

/** Contract §3: W3C SVG selector with coordinates normalized to `0..1` (`viewBox="0 0 1 1"`). */
export interface W3CSvgSelector {
  type: 'SvgSelector'
  value: string
}

export type MediaNoteSelector = W3CFragmentSelector | W3CSvgSelector

export interface MediaNoteTarget {
  selector: MediaNoteSelector
  /** Optional normalized 0..1 geometry metadata (`{ x, y, w, h }` from Lane A, or `true` marker). */
  normalized?: true | Record<string, unknown>
  /** Optional W3C target source URI. */
  source?: string
}

export interface MediaNoteBody {
  text: string
  tags?: string[]
}

export type MediaNoteAuthor = 'user' | 'agent'

/**
 * Contract §3: W3C Web Annotation note stored per media card.
 * `t_ms` is present for paused video frame notes (Lane B) and omitted for static images.
 */
export interface MediaNote {
  id: string
  card: string
  t_ms?: number
  target: MediaNoteTarget
  body: MediaNoteBody
  author: MediaNoteAuthor
  created: string
}

/** Contract §2: Rust -> UI control event payload (`media:control` / `media:control@1`). */
export interface MediaControlRequest {
  card: string
  action: string
  args?: Record<string, unknown>
  request_id: string
  session?: string
}

/** Contract §2: UI -> Rust reply payload (`media:reply`). */
export interface MediaControlReply {
  request_id: string
  ok: boolean
  result?: unknown
  error?: string
}

/** Contract §2: State returned by `media_control(card, "state")` for image cards. */
export interface MediaImageState {
  time_ms: number
  playing: boolean
  rate: number
  loop: null
  regions: unknown[]
  annotations: MediaNote[]
  index: number
  count: number
  lightbox_open: boolean
  zoom: number
  compare_position?: number
}

export interface ImageMediaItem {
  path: string
  name: string
  title?: string
  callId?: string
  width?: number
  height?: number
}

export interface ImageMediaSpec {
  mode: 'single' | 'gallery' | 'compare'
  items: ImageMediaItem[]
  compareTo?: ImageMediaItem
  group?: string
  initialIndex: number
}

function basename(path: string): string {
  const parts = path.split(/[/\\]/)
  return parts[parts.length - 1] || path
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function asNonEmptyString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim().length > 0 ? value.trim() : undefined
}

function asStringArray(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  return value.filter((v): v is string => typeof v === 'string' && v.trim().length > 0).map((v) => v.trim())
}

/**
 * Derive whether an image artifact renders as a single image, a before/after compare slider,
 * or a multi-image gallery from `artifact.media`, `tool.args`, and sibling artifacts in the same group.
 */
export function extractImageMediaSpec(
  artifact: MediaArtifact,
  toolArgs?: unknown,
  sessionArtifacts?: Iterable<MediaArtifact>,
): ImageMediaSpec {
  const args = asRecord(toolArgs)
  const meta = artifact.media

  const primaryPath = meta?.path || artifact.path
  const primaryItem: ImageMediaItem = {
    path: primaryPath,
    name: artifact.name || basename(primaryPath),
    title: artifact.title || artifact.name || basename(primaryPath),
    callId: artifact.call_id,
    width: meta?.width ?? undefined,
    height: meta?.height ?? undefined,
  }

  // 1. Before/after compare mode (`show{path, compare_to}`)
  const comparePath = asNonEmptyString(meta?.compare_to) ?? asNonEmptyString(args?.compare_to)
  if (comparePath) {
    return {
      mode: 'compare',
      items: [primaryItem],
      compareTo: {
        path: comparePath,
        name: basename(comparePath),
        title: basename(comparePath),
      },
      initialIndex: 0,
    }
  }

  // 2. Lane A gallery items (`artifact.media.items` emitted by `show{paths:[...]}`)
  if (Array.isArray(meta?.items) && meta.items.length > 1) {
    return {
      mode: 'gallery',
      items: meta.items.map((item, idx) => ({
        path: item.path,
        name: item.name || basename(item.path),
        title: idx === 0 && artifact.title ? artifact.title : item.name || basename(item.path),
        callId: idx === 0 ? artifact.call_id : undefined,
        width: item.width ?? undefined,
        height: item.height ?? undefined,
      })),
      group: asNonEmptyString(meta.group) ?? asNonEmptyString(args?.group),
      initialIndex: 0,
    }
  }

  // 3. Explicit gallery paths (`show{paths:[...]}` or `meta.paths`)
  const metaPaths = meta && 'paths' in meta ? meta.paths : undefined
  const explicitPaths = [
    ...asStringArray(metaPaths),
    ...asStringArray(args?.paths),
  ]
  if (explicitPaths.length > 0) {
    const deduped: string[] = []
    const seen = new Set<string>()
    for (const p of explicitPaths) {
      if (!seen.has(p)) {
        seen.add(p)
        deduped.push(p)
      }
    }
    // Ensure primary path is present if `show` also resolved a primary blob path and paths only had 1 other item.
    if (deduped.length === 1 && !seen.has(primaryPath) && primaryPath !== artifact.origin) {
      deduped.unshift(primaryPath)
    }
    if (deduped.length > 1) {
      return {
        mode: 'gallery',
        items: deduped.map((p, idx) => ({
          path: p,
          name: basename(p),
          title: idx === 0 && artifact.title ? artifact.title : basename(p),
          callId: idx === 0 ? artifact.call_id : undefined,
        })),
        group: asNonEmptyString(meta?.group) ?? asNonEmptyString(args?.group),
        initialIndex: 0,
      }
    }
  }

  // 3. Grouped gallery (`MediaMeta.group` or `tool.args.group`) collecting sibling image artifacts in the session
  const group = asNonEmptyString(meta?.group) ?? asNonEmptyString(args?.group)
  if (group && sessionArtifacts) {
    const siblings: MediaArtifact[] = []
    for (const candidate of sessionArtifacts) {
      const m = candidate as MediaArtifact
      if (m.kind !== 'image') continue
      if (m.media?.group === group || m.call_id === artifact.call_id) {
        siblings.push(m)
      }
    }
    if (siblings.length > 1) {
      siblings.sort((a, b) => a.created_at - b.created_at || a.call_id.localeCompare(b.call_id))
      const items: ImageMediaItem[] = siblings.map((s) => ({
        path: s.media?.path || s.path,
        name: s.name || basename(s.path),
        title: s.title || s.name,
        callId: s.call_id,
        width: s.media?.width ?? undefined,
        height: s.media?.height ?? undefined,
      }))
      const idx = Math.max(0, siblings.findIndex((s) => s.call_id === artifact.call_id))
      return {
        mode: 'gallery',
        items,
        group,
        initialIndex: idx,
      }
    }
  }

  return {
    mode: 'single',
    items: [primaryItem],
    group,
    initialIndex: 0,
  }
}
