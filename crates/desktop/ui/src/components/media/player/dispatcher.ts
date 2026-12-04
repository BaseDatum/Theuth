import {
  formatTimeMs,
  type MediaControlEvent,
  type MediaLoopState,
  type MediaNote,
  type MediaPlaybackState,
  type MediaRegion,
  type MediaReplyEvent,
} from './types'

export const DEFAULT_FPS = 30
export const MIN_PLAYBACK_RATE = 0.25
export const MAX_PLAYBACK_RATE = 4
export const MIN_ZOOM_FACTOR = 1
export const MAX_ZOOM_FACTOR = 20

/**
 * Pure control target implemented by VideoCard and AudioCard.
 * Keeping this DOM-free makes the entire `media:control` dispatcher unit-testable in vitest.
 */
export interface MediaControlTarget {
  kind: 'video' | 'audio'
  fps?: number
  play(): void | Promise<void>
  pause(): void | Promise<void>
  seek(ms: number): void | Promise<void>
  setRate(rate: number): void | Promise<void>
  setLoop(loop: MediaLoopState): void | Promise<void>
  setMuted(muted: boolean): void | Promise<void>
  setVolume(volume: number): void | Promise<void>
  setCaptions?(lang: string | null): boolean | Promise<boolean>
  setZoom?(factor: number): void | Promise<void>
  addRegion(region: Omit<MediaRegion, 'id'> & { id?: string }): MediaRegion | Promise<MediaRegion>
  captureSnapshot?(): Promise<string | { path?: string; png_base64?: string }>
  getState(): MediaPlaybackState
  onAgentAction?(action: string, label: string): void
}

function asRecord(args: unknown): Record<string, unknown> {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    return args as Record<string, unknown>
  }
  return {}
}

function readFiniteNumber(obj: Record<string, unknown>, keys: readonly string[], raw?: unknown): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw
  for (const key of keys) {
    const val = obj[key]
    if (typeof val === 'number' && Number.isFinite(val)) return val
  }
  return null
}

export function clampRate(rate: number): number {
  return Math.round(Math.max(MIN_PLAYBACK_RATE, Math.min(MAX_PLAYBACK_RATE, rate)) * 100) / 100
}

export function clampVolume(volume: number): number {
  return Math.round(Math.max(0, Math.min(1, volume)) * 1000) / 1000
}

export function clampZoom(factor: number): number {
  return Math.round(Math.max(MIN_ZOOM_FACTOR, Math.min(MAX_ZOOM_FACTOR, factor)) * 100) / 100
}

/**
 * Compute target timestamp in ms after stepping `n` frames at `fps` (default 30).
 * Clamps within `[0, durationMs]` when duration is known.
 */
export function computeFrameStepMs(
  currentMs: number,
  n: number,
  fps: number = DEFAULT_FPS,
  durationMs?: number | null,
): number {
  const safeFps = Number.isFinite(fps) && fps > 0 ? fps : DEFAULT_FPS
  const frameDurationMs = 1000 / safeFps
  const next = Math.round(currentMs + n * frameDurationMs)
  const clampedLow = Math.max(0, next)
  if (typeof durationMs === 'number' && Number.isFinite(durationMs) && durationMs > 0) {
    return Math.min(Math.round(durationMs), clampedLow)
  }
  return clampedLow
}

/**
 * Check if `currentMs` has reached/passed the B boundary of an active A-B loop.
 * Returns `a_ms` when playback should wrap back, or `null` otherwise.
 */
export function checkAbLoopWrap(currentMs: number, loop: MediaLoopState): number | null {
  if (loop.mode !== 'ab') return null
  if (loop.b_ms <= loop.a_ms) return null
  if (currentMs >= loop.b_ms) return loop.a_ms
  return null
}

/** Parse contract §2 `loop` arguments: `loop{a_ms,b_ms} | loop{off} | loop{enabled}`. */
export function parseLoopArgs(
  rawArgs: unknown,
): { ok: true; loop: MediaLoopState } | { ok: false; error: string } {
  if (rawArgs === 'off' || rawArgs === false) {
    return { ok: true, loop: { mode: 'off' } }
  }
  if (rawArgs === true || rawArgs === 'all' || rawArgs === 'on') {
    return { ok: true, loop: { mode: 'all' } }
  }
  const obj = asRecord(rawArgs)
  if (obj.off === true || obj.mode === 'off' || obj.enabled === false) {
    return { ok: true, loop: { mode: 'off' } }
  }
  const aMs = readFiniteNumber(obj, ['a_ms', 'start_ms', 'a'])
  const bMs = readFiniteNumber(obj, ['b_ms', 'end_ms', 'b'])
  if (aMs !== null && bMs !== null) {
    if (aMs < 0 || bMs < 0) return { ok: false, error: 'loop bounds must be non-negative' }
    if (bMs <= aMs) return { ok: false, error: 'loop b_ms must be greater than a_ms' }
    return { ok: true, loop: { mode: 'ab', a_ms: Math.round(aMs), b_ms: Math.round(bMs) } }
  }
  if (aMs !== null || bMs !== null) {
    return { ok: false, error: 'loop requires both a_ms and b_ms for A-B looping' }
  }
  if (obj.enabled === true || obj.mode === 'all' || obj.on === true || Object.keys(obj).length === 0) {
    return { ok: true, loop: { mode: 'all' } }
  }
  return { ok: false, error: 'invalid loop arguments' }
}

export function parseMuteArg(rawArgs: unknown): boolean | null {
  if (typeof rawArgs === 'boolean') return rawArgs
  const obj = asRecord(rawArgs)
  for (const key of ['bool', 'muted', 'mute', 'value']) {
    if (typeof obj[key] === 'boolean') return obj[key] as boolean
  }
  return null
}

export function parseCaptionsArg(rawArgs: unknown): { ok: true; lang: string | null } | { ok: false; error: string } {
  if (rawArgs === null || rawArgs === false || rawArgs === 'off') {
    return { ok: true, lang: null }
  }
  if (typeof rawArgs === 'string' && rawArgs.trim().length > 0) {
    const trimmed = rawArgs.trim()
    return { ok: true, lang: trimmed.toLowerCase() === 'off' ? null : trimmed }
  }
  const obj = asRecord(rawArgs)
  if (obj.off === true || obj.lang === null || obj.lang === false) {
    return { ok: true, lang: null }
  }
  if (typeof obj.lang === 'string' && obj.lang.trim().length > 0) {
    const trimmed = obj.lang.trim()
    return { ok: true, lang: trimmed.toLowerCase() === 'off' ? null : trimmed }
  }
  return { ok: false, error: 'captions requires { lang } or { off: true }' }
}

/** Human-readable label shown in the brief agent highlight badge on the card. */
export function describeAgentAction(action: string, detail?: string): string {
  return detail ? `Agent: ${action} ${detail}` : `Agent: ${action}`
}

/** Format contract §3 chat message for "Send feedback to agent". */
export function formatFeedbackMessage(cardId: string, notes: readonly MediaNote[]): string {
  const header = `[media feedback ${cardId} · ${notes.length} ${notes.length === 1 ? 'note' : 'notes'}]`
  if (notes.length === 0) return header
  const lines = notes.map((note, idx) => {
    const timePrefix = typeof note.t_ms === 'number' ? `@ ${formatTimeMs(note.t_ms, true)} ` : ''
    const tags = note.body.tags && note.body.tags.length > 0 ? ` [${note.body.tags.join(', ')}]` : ''
    const selector = note.target?.selector?.value ? ` (${note.target.selector.value})` : ''
    return `${idx + 1}. ${timePrefix}${note.body.text}${tags}${selector}`
  })
  return `${header}\n${lines.join('\n')}`
}

/**
 * Pure dispatcher for incoming `media:control` events targeting a specific card.
 * Returns a `MediaReplyEvent` matching contract §2 (`{ request_id, ok, result | error }`).
 */
export async function dispatchMediaControl(
  event: MediaControlEvent,
  target: MediaControlTarget,
): Promise<MediaReplyEvent> {
  const { request_id, action, args } = event
  const obj = asRecord(args)

  try {
    switch (action) {
      case 'play': {
        await target.play()
        target.onAgentAction?.('play', describeAgentAction('play'))
        return { request_id, ok: true, result: { playing: true } }
      }

      case 'pause': {
        await target.pause()
        target.onAgentAction?.('pause', describeAgentAction('pause'))
        return { request_id, ok: true, result: { playing: false } }
      }

      case 'seek': {
        const ms = readFiniteNumber(obj, ['ms', 'time_ms', 'position_ms'], args)
        if (ms === null || ms < 0) {
          return { request_id, ok: false, error: 'seek requires a non-negative ms number' }
        }
        const state = target.getState()
        const clamped =
          typeof state.duration_ms === 'number' && state.duration_ms > 0
            ? Math.min(Math.round(ms), Math.round(state.duration_ms))
            : Math.round(ms)
        await target.seek(clamped)
        target.onAgentAction?.('seek', describeAgentAction('seek', formatTimeMs(clamped, true)))
        return { request_id, ok: true, result: { time_ms: clamped } }
      }

      case 'frame_step': {
        if (target.kind !== 'video') {
          return { request_id, ok: false, error: 'frame_step is only supported on video cards' }
        }
        const n = readFiniteNumber(obj, ['n', 'frames', 'steps'], args)
        if (n === null || !Number.isInteger(n)) {
          return { request_id, ok: false, error: 'frame_step requires an integer n' }
        }
        const state = target.getState()
        await target.pause()
        const nextMs = computeFrameStepMs(state.time_ms, n, target.fps ?? DEFAULT_FPS, state.duration_ms)
        await target.seek(nextMs)
        const signed = n >= 0 ? `+${n}` : `${n}`
        target.onAgentAction?.('frame_step', describeAgentAction('frame step', `${signed}f`))
        return { request_id, ok: true, result: { time_ms: nextMs, frames: n } }
      }

      case 'rate': {
        const x = readFiniteNumber(obj, ['x', 'rate', 'speed'], args)
        if (x === null || x <= 0) {
          return { request_id, ok: false, error: 'rate requires a positive number x' }
        }
        const clamped = clampRate(x)
        await target.setRate(clamped)
        target.onAgentAction?.('rate', describeAgentAction('speed', `${clamped}×`))
        return { request_id, ok: true, result: { rate: clamped } }
      }

      case 'loop': {
        const parsed = parseLoopArgs(args)
        if (!parsed.ok) {
          return { request_id, ok: false, error: parsed.error }
        }
        await target.setLoop(parsed.loop)
        const detail =
          parsed.loop.mode === 'off'
            ? 'off'
            : parsed.loop.mode === 'all'
              ? 'on'
              : `${formatTimeMs(parsed.loop.a_ms)}–${formatTimeMs(parsed.loop.b_ms)}`
        target.onAgentAction?.('loop', describeAgentAction('loop', detail))
        return { request_id, ok: true, result: { loop: parsed.loop } }
      }

      case 'mute': {
        const muted = parseMuteArg(args)
        if (muted === null) {
          return { request_id, ok: false, error: 'mute requires a boolean argument' }
        }
        await target.setMuted(muted)
        target.onAgentAction?.('mute', describeAgentAction(muted ? 'muted' : 'unmuted'))
        return { request_id, ok: true, result: { muted } }
      }

      case 'volume': {
        const raw = readFiniteNumber(obj, ['volume', 'value', 'level'], args)
        if (raw === null) {
          return { request_id, ok: false, error: 'volume requires a number in 0..1' }
        }
        const volume = clampVolume(raw)
        await target.setVolume(volume)
        target.onAgentAction?.('volume', describeAgentAction('volume', `${Math.round(volume * 100)}%`))
        return { request_id, ok: true, result: { volume } }
      }

      case 'captions': {
        if (target.kind !== 'video' || !target.setCaptions) {
          return { request_id, ok: false, error: 'captions are only supported on video cards' }
        }
        const parsed = parseCaptionsArg(args)
        if (!parsed.ok) {
          return { request_id, ok: false, error: parsed.error }
        }
        const applied = await target.setCaptions(parsed.lang)
        if (!applied && parsed.lang !== null) {
          return { request_id, ok: false, error: `caption track not found: ${parsed.lang}` }
        }
        target.onAgentAction?.('captions', describeAgentAction('captions', parsed.lang ?? 'off'))
        return { request_id, ok: true, result: { captions: parsed.lang } }
      }

      case 'zoom': {
        if (target.kind !== 'audio' || !target.setZoom) {
          return { request_id, ok: false, error: 'zoom is only supported on audio waveform cards' }
        }
        const raw = readFiniteNumber(obj, ['factor', 'zoom', 'scale'], args)
        if (raw === null || raw <= 0) {
          return { request_id, ok: false, error: 'zoom requires a positive factor' }
        }
        const factor = clampZoom(raw)
        await target.setZoom(factor)
        target.onAgentAction?.('zoom', describeAgentAction('zoom', `${factor}×`))
        return { request_id, ok: true, result: { zoom: factor } }
      }

      case 'region': {
        const aMs = readFiniteNumber(obj, ['a_ms', 'start_ms', 'a'])
        const bMs = readFiniteNumber(obj, ['b_ms', 'end_ms', 'b'])
        if (aMs === null || bMs === null || aMs < 0 || bMs <= aMs) {
          return { request_id, ok: false, error: 'region requires a_ms >= 0 and b_ms > a_ms' }
        }
        const label = typeof obj.label === 'string' ? obj.label : ''
        const id = typeof obj.id === 'string' && obj.id.length > 0 ? obj.id : undefined
        const region = await target.addRegion({
          id,
          a_ms: Math.round(aMs),
          b_ms: Math.round(bMs),
          label,
          author: 'agent',
        })
        target.onAgentAction?.(
          'region',
          describeAgentAction('region', `${label ? `${label} ` : ''}${formatTimeMs(region.a_ms)}–${formatTimeMs(region.b_ms)}`),
        )
        return { request_id, ok: true, result: { region } }
      }

      case 'snapshot': {
        if (target.kind !== 'video' || !target.captureSnapshot) {
          return { request_id, ok: false, error: 'snapshot is only supported on video cards' }
        }
        const captured = await target.captureSnapshot()
        target.onAgentAction?.('snapshot', describeAgentAction('snapshot'))
        const result = typeof captured === 'string' ? { path: captured } : captured
        return { request_id, ok: true, result }
      }

      case 'state': {
        const state = target.getState()
        return {
          request_id,
          ok: true,
          result: {
            time_ms: state.time_ms,
            playing: state.playing,
            rate: state.rate,
            loop: state.loop,
            regions: state.regions,
            annotations: state.annotations,
            muted: state.muted,
            volume: state.volume,
            captions: state.captions,
            zoom: state.zoom,
            duration_ms: state.duration_ms,
          },
        }
      }

      default:
        return { request_id, ok: false, error: `unsupported action: ${action}` }
    }
  } catch (err) {
    return {
      request_id,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    }
  }
}
