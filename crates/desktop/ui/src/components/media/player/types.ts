import type { Artifact } from '@/rpc/bindings/method.artifact.output'

/** Caption track metadata supplied in MediaMeta.captions (contract §1). */
export interface MediaCaptionTrack {
  lang: string
  label: string
  path: string
}

/** Card metadata sent from Rust -> UI for video/audio/image artifacts (contract §1). */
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
  /** `false` when the web view cannot play this container (MKV, AVI, ASF/WMV/WMA): show metadata only. */
  inline_playback?: boolean
  /** Why there is no inline playback. */
  playback_note?: string
}

/** Pre-computed waveform peaks JSON served from MediaMeta.peaks_url (contract §1). */
export interface MediaPeaksPayload {
  peaks: Array<[number, number]> | number[] | number[][]
  per_second: number
  duration_ms?: number
}

/** W3C Web Annotation selector used in MediaNote.target.selector (contract §3). */
export interface MediaNoteSelector {
  type: 'FragmentSelector' | 'SvgSelector' | string
  conformsTo?: string
  value: string
}

/** Timeline / spatial feedback note stored per card (contract §3). */
export interface MediaNote {
  id: string
  card: string
  t_ms?: number
  target: {
    selector: MediaNoteSelector
    normalized?: boolean | { x: number; y: number; w?: number; h?: number }
  }
  body: {
    text: string
    tags?: string[]
  }
  author: 'user' | 'agent'
  created: string
}

/** Marked audio/video timeline region (contract §2). */
export interface MediaRegion {
  id: string
  a_ms: number
  b_ms: number
  label: string
  author?: 'user' | 'agent'
}

/** Loop mode for video and audio players. */
export type MediaLoopState =
  | { mode: 'off' }
  | { mode: 'all' }
  | { mode: 'ab'; a_ms: number; b_ms: number }

/** Snapshot of live playback state returned by `media_control(card, "state")` (contract §2). */
export interface MediaPlaybackState {
  time_ms: number
  duration_ms: number | null
  playing: boolean
  rate: number
  muted: boolean
  volume: number
  loop: MediaLoopState
  captions: string | null
  zoom: number
  regions: MediaRegion[]
  annotations: MediaNote[]
}

/** Actions handled by video/audio players under contract §2. */
export type MediaControlAction =
  | 'play'
  | 'pause'
  | 'seek'
  | 'frame_step'
  | 'rate'
  | 'loop'
  | 'mute'
  | 'volume'
  | 'captions'
  | 'zoom'
  | 'region'
  | 'snapshot'
  | 'state'

/** Incoming Rust -> UI `media:control` event payload (contract §2). */
export interface MediaControlEvent {
  card: string
  action: string
  args?: Record<string, unknown> | unknown
  request_id: string
  session?: string
}

/** Outgoing UI -> Rust `media:reply` payload (contract §2). */
export interface MediaReplyEvent {
  request_id: string
  ok: boolean
  result?: unknown
  error?: string
}

/** Visible highlight indicator when an agent executes a control action. */
export interface AgentHighlight {
  id: number
  action: string
  label: string
  at: number
}

const VIDEO_EXTS = new Set(['mp4', 'webm', 'mov', 'm4v', 'mkv', 'avi', 'wmv', 'asf'])
const AUDIO_EXTS = new Set(['mp3', 'wav', 'ogg', 'm4a', 'flac', 'aac', 'm4b', 'oga', 'opus', 'aiff', 'aif', 'aifc', 'caf', 'wma'])

function extOfPath(path: string): string {
  const base = path.slice(Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1)
  const dot = base.lastIndexOf('.')
  return dot <= 0 ? '' : base.slice(dot + 1).toLowerCase()
}

/** Pure classifier used by ArtifactCard and Viewer hooks (zero heavy deps). */
export function classifyMediaArtifact(artifact: Pick<Artifact, 'kind' | 'mime' | 'path' | 'name'>): 'video' | 'audio' | null {
  const kind = artifact.kind as string
  if (kind === 'video') return 'video'
  if (kind === 'audio') return 'audio'
  const mime = (artifact.mime ?? '').toLowerCase()
  if (mime.startsWith('video/')) return 'video'
  if (mime.startsWith('audio/')) return 'audio'
  if (kind === 'file') {
    const ext = extOfPath(artifact.name || artifact.path)
    if (VIDEO_EXTS.has(ext)) return 'video'
    if (AUDIO_EXTS.has(ext)) return 'audio'
  }
  return null
}

type ArtifactWithMedia = Artifact & {
  media?: Partial<MediaMeta>
  meta?: Partial<MediaMeta>
}

/** Extract contract MediaMeta from an Artifact record (works before and after Lane A extends Artifact). */
export function extractMediaMeta(artifact: Artifact, explicit?: Partial<MediaMeta>): MediaMeta {
  const extended = artifact as ArtifactWithMedia
  const extra = explicit ?? extended.media ?? extended.meta ?? {}
  const inferred = classifyMediaArtifact(artifact)
  const kind = extra.kind ?? inferred ?? 'video'
  return {
    kind,
    path: extra.path ?? artifact.path,
    mime: extra.mime ?? artifact.mime ?? (kind === 'video' ? 'video/mp4' : 'audio/mpeg'),
    bytes: extra.bytes ?? artifact.bytes,
    duration_ms: extra.duration_ms,
    width: extra.width,
    height: extra.height,
    fps: extra.fps,
    sample_rate: extra.sample_rate,
    channels: extra.channels,
    peaks_url: extra.peaks_url,
    captions: extra.captions,
    poster: extra.poster ?? artifact.preview ?? undefined,
    group: extra.group,
    inline_playback: extra.inline_playback,
    playback_note: extra.playback_note,
  }
}

/** Format milliseconds as M:SS or H:MM:SS (with optional tenths for precision display). */
export function formatTimeMs(ms: number, showTenths = false): string {
  const clamped = Number.isFinite(ms) ? Math.max(0, ms) : 0
  const totalSec = clamped / 1000
  const hours = Math.floor(totalSec / 3600)
  const mins = Math.floor((totalSec % 3600) / 60)
  const secs = Math.floor(totalSec % 60)
  const tenths = Math.floor((clamped % 1000) / 100)
  const ss = String(secs).padStart(2, '0')
  const base = hours > 0 ? `${hours}:${String(mins).padStart(2, '0')}:${ss}` : `${mins}:${ss}`
  return showTenths ? `${base}.${tenths}` : base
}
