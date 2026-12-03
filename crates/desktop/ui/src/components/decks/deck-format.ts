import {
  safeIsoTimestamp,
  type DeckDetail,
  type DeckRuntimeStatus,
  type DeckRuntimeSummary,
  type RuntimeState,
  type RuntimeSummaryError,
  type RuntimeSummaryState,
  type SectionKind,
} from './types'

const UUID_LIKE_RE = /^[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}$/i
const HEX_ID_RE = /^[0-9a-f]{16,}$/i

export type IntervalPreset = {
  label: string
  secs: number
}

export const INTERVAL_PRESETS: readonly IntervalPreset[] = [
  { label: '5 s', secs: 5 },
  { label: '15 s', secs: 15 },
  { label: '30 s', secs: 30 },
  { label: '1 min', secs: 60 },
  { label: '5 min', secs: 300 },
  { label: '15 min', secs: 900 },
  { label: '1 h', secs: 3600 },
]

/** Human-readable section kind label (no snake_case identifiers). */
export function formatSectionKind(kind: SectionKind): string {
  switch (kind) {
    case 'json_render':
      return 'Visual'
    case 'openui':
      return 'App'
    case 'html':
      return 'HTML'
    case 'note':
      return 'Note'
    case 'model_3d':
      return '3D Scene'
  }
}

/**
 * Format an author/principal identifier without ever exposing raw UUIDs or device hashes.
 * Examples: `"owner:a1b2c3d4..."` -> `"You"`, `"agent:..."` -> `"Agent"`, `"trusted:owner"` -> `"Auto-approved"`.
 */
export function formatAuthorName(raw: string | null | undefined): string {
  if (!raw) return 'System'
  const trimmed = raw.trim()
  if (!trimmed) return 'System'
  if (trimmed === 'owner' || trimmed.startsWith('owner:')) return 'You'
  if (trimmed === 'trusted:owner' || trimmed.startsWith('trusted:')) return 'Auto-approved'
  if (trimmed === 'agent' || trimmed.startsWith('agent:')) {
    const rest = trimmed.slice(6).trim()
    if (!rest || UUID_LIKE_RE.test(rest) || HEX_ID_RE.test(rest)) return 'Agent'
    return rest
  }
  if (trimmed === 'assistant') return 'Assistant'
  if (trimmed === 'system') return 'System'
  // Strip trailing `:uuid` suffixes if any
  const colonIdx = trimmed.indexOf(':')
  if (colonIdx > 0) {
    const prefix = trimmed.slice(0, colonIdx).trim()
    const suffix = trimmed.slice(colonIdx + 1).trim()
    if (UUID_LIKE_RE.test(suffix) || HEX_ID_RE.test(suffix)) {
      return prefix.charAt(0).toUpperCase() + prefix.slice(1)
    }
  }
  if (UUID_LIKE_RE.test(trimmed) || HEX_ID_RE.test(trimmed)) return 'Member'
  return trimmed
}

/** Format an interval in seconds or cron expression into a calm human string (e.g., `every 30 s`, `every 5 min`). */
export function formatInterval(secs?: number | null, cron?: string | null): string | null {
  if (typeof secs === 'number' && Number.isFinite(secs) && secs > 0) {
    const s = Math.round(secs)
    if (s < 60) return `every ${s} s`
    if (s % 3600 === 0) return `every ${s / 3600} h`
    if (s % 60 === 0) return `every ${s / 60} min`
    const m = Math.floor(s / 60)
    const rem = s % 60
    return `every ${m} m ${rem} s`
  }
  if (cron && cron.trim()) {
    return `cron (${cron.trim()})`
  }
  return null
}

/** Format a compact interval label for picker triggers (e.g., `30 s`, `5 min`, `1 h`, `Manual`). */
export function formatShortInterval(secs?: number | null, cron?: string | null): string {
  if (typeof secs === 'number' && Number.isFinite(secs) && secs > 0) {
    const s = Math.round(secs)
    if (s < 60) return `${s} s`
    if (s % 3600 === 0) return `${s / 3600} h`
    if (s % 60 === 0) return `${s / 60} min`
    const m = Math.floor(s / 60)
    const rem = s % 60
    return `${m}m ${rem}s`
  }
  if (cron && cron.trim()) return 'Cron'
  return 'Manual'
}

/** Convert an ISO string or epoch-ms number to epoch ms, or null if invalid. */
export function toEpochMs(value: string | number | null | undefined): number | null {
  if (value === null || value === undefined || value === '') return null
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return null
    return value
  }
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? parsed : null
}

/** Format relative age (`just now`, `12 s ago`, `3 m ago`, `2 h ago`, `4 d ago`). */
export function formatRelativeAge(
  isoOrMs: string | number | null | undefined,
  nowMs = Date.now(),
): string | null {
  const ms = toEpochMs(isoOrMs)
  if (ms === null) return null
  const diffSec = Math.max(0, Math.floor((nowMs - ms) / 1000))
  if (diffSec < 3) return 'just now'
  if (diffSec < 60) return `${diffSec} s ago`
  const mins = Math.floor(diffSec / 60)
  if (mins < 60) return `${mins} m ago`
  const hrs = Math.floor(mins / 60)
  if (hrs < 24) return `${hrs} h ago`
  const days = Math.floor(hrs / 24)
  return `${days} d ago`
}

/** Format a countdown to a future timestamp (`in 18 s`, `in 2 m 5 s`, `in 1 h`, `due now`). */
export function formatCountdown(
  isoOrMs: string | number | null | undefined,
  nowMs = Date.now(),
): string | null {
  const ms = toEpochMs(isoOrMs)
  if (ms === null) return null
  const diffSec = Math.ceil((ms - nowMs) / 1000)
  if (diffSec <= 0) return 'due now'
  if (diffSec < 60) return `in ${diffSec} s`
  const mins = Math.floor(diffSec / 60)
  const rem = diffSec % 60
  if (mins < 60) return rem > 0 ? `in ${mins} m ${rem} s` : `in ${mins} m`
  const hrs = Math.floor(mins / 60)
  const remM = mins % 60
  return remM > 0 ? `in ${hrs} h ${remM} m` : `in ${hrs} h`
}

/** Extract an optional line number from a Python/Monty error string when the server doesn't supply `line`. */
export function parseErrorSummary(
  err: string | RuntimeSummaryError | null | undefined,
  at?: string | null,
): RuntimeSummaryError | null {
  if (!err) return null
  if (typeof err === 'object') {
    if (!err.message?.trim()) return null
    return {
      message: err.message.trim(),
      at: err.at ?? at ?? null,
      line: err.line ?? extractLineNumber(err.message),
    }
  }
  const msg = err.trim()
  if (!msg) return null
  return {
    message: msg,
    at: at ?? null,
    line: extractLineNumber(msg),
  }
}

function extractLineNumber(message: string): number | null {
  const m = /\bline\s+(\d+)\b/i.exec(message)
  if (!m?.[1]) return null
  const n = Number(m[1])
  return Number.isFinite(n) && n > 0 ? Math.trunc(n) : null
}

/** Map legacy `RuntimeState` to the Shared Contract's `RuntimeSummaryState`. */
export function mapRuntimeStateToSummary(
  state: RuntimeState,
  hasPendingWithoutActive = false,
): RuntimeSummaryState {
  if (hasPendingWithoutActive && (state === 'stopped' || state === 'waiting_approval')) {
    return 'pending_review'
  }
  switch (state) {
    case 'streaming':
    case 'starting':
      return 'live'
    case 'paused':
      return 'paused'
    case 'stopped':
      return 'stopped'
    case 'error':
      return 'error'
    case 'waiting_approval':
      return 'pending_review'
    case 'scheduled_idle':
      return 'idle'
  }
}

/**
 * Resolve the unified `DeckRuntimeSummary` from backend `detail.runtime_summary` when present,
 * combined with live stream `runtime`, `active_script`, and latest frame timestamp.
 */
export function deriveRuntimeSummary(
  detail: DeckDetail | undefined,
  runtime: DeckRuntimeStatus | null,
  lastFrameAt?: string | null,
): DeckRuntimeSummary {
  const backend = detail?.runtime_summary ?? null
  const activeScript = detail?.active_script ?? null
  const pendingWithoutActive = Boolean(detail?.pending_script && !(runtime?.active_rev ?? activeScript?.rev))

  const interval_secs = backend?.interval_secs ?? activeScript?.interval_secs ?? null
  const cron = backend?.cron ?? activeScript?.schedule_cron ?? null

  const state: RuntimeSummaryState = runtime
    ? mapRuntimeStateToSummary(runtime.state, pendingWithoutActive)
    : backend?.state ?? (pendingWithoutActive ? 'pending_review' : 'stopped')

  const effectiveLastFrameAt =
    lastFrameAt ?? backend?.last_frame_at ?? runtime?.last_ok_at ?? null

  let next_run_at = backend?.next_run_at ?? null
  if (!next_run_at && (state === 'live' || state === 'idle') && interval_secs && effectiveLastFrameAt) {
    const lastMs = toEpochMs(effectiveLastFrameAt)
    if (lastMs !== null) {
      next_run_at = safeIsoTimestamp(lastMs + interval_secs * 1000)
    }
  }

  const last_error =
    parseErrorSummary(backend?.last_error, runtime?.last_error_at) ??
    parseErrorSummary(runtime?.last_error, runtime?.last_error_at)

  return {
    state,
    interval_secs,
    cron,
    next_run_at,
    last_frame_at: effectiveLastFrameAt,
    last_error,
  }
}

/** Human-readable live pill label (e.g. `Live · every 30 s`, `Paused`, `Awaiting your approval`). */
export function formatLivePillLabel(summary: DeckRuntimeSummary): string {
  const cadence = formatInterval(summary.interval_secs, summary.cron)
  switch (summary.state) {
    case 'live':
      return cadence ? `Live · ${cadence}` : 'Live'
    case 'paused':
      return 'Paused'
    case 'stopped':
      return 'Stopped'
    case 'error':
      return 'Error'
    case 'pending_review':
      return 'Awaiting your approval'
    case 'idle':
      return cadence ? `Idle · ${cadence}` : 'Idle'
  }
}
