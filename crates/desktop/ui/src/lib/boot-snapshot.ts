/*
 * Design 254 P3: paint the last session before the engine answers. The desktop shell keeps, per engine, a snapshot in
 * the data dir (`<data_dir>/ui-snapshot/<engine>.json`, owner-only, never in WebKit's storage): the route, the
 * sidebar's sessions and the last page of the session that was open. At boot `main.tsx` asks for it beside the App
 * chunk's import (so no read precedes the paint in practice), the stores are seeded from it, and the router mounts at
 * once, marked stale (`StaleBadge`) until the engine's first live answer replaces it. Typing works; a send waits for the
 * connection (the deferred API) and nothing is queued across a failed start (the start screen replaces the view).
 *
 * The snapshot names the engine it came from (`engine_id`, the `info().engine` of the engine that wrote it); a live
 * engine with another id drops it, as does forgetting the engine.
 */
import { useSyncExternalStore } from 'react'
import { setSnapshotStale } from '@/lib/startup-marks'

export const SNAPSHOT_VERSION = 1
/** Never write a snapshot bigger than this (the shell refuses more too). */
export const SNAPSHOT_MAX_BYTES = 1_500_000
/** The sidebar rows kept. */
export const SNAPSHOT_SESSIONS = 60

export type BootSnapshot = {
  v: number
  /** The engine key the stores use (`local`). */
  engine: string
  /** `info().engine_id` of the engine that wrote it, when known. */
  engine_id: string | null
  /** Wall clock of the write. */
  at: number
  /** The route that was open. */
  href: string | null
  /** `list_sessions` rows, newest first. */
  sessions: unknown[]
  /** The open session and its last `load_session` page. */
  session: string | null
  page: unknown | null
}

const tauri = (): boolean => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

/** Parse and check one snapshot; `null` when it is not one this build understands. */
export function parseSnapshot(raw: unknown, engine: string): BootSnapshot | null {
  if (!raw || typeof raw !== 'object') return null
  const s = raw as Partial<BootSnapshot>
  if (s.v !== SNAPSHOT_VERSION || s.engine !== engine) return null
  if (!Array.isArray(s.sessions)) return null
  if (s.href != null && (typeof s.href !== 'string' || !s.href.startsWith('/'))) return null
  if (s.session != null && typeof s.session !== 'string') return null
  return {
    v: SNAPSHOT_VERSION,
    engine,
    engine_id: typeof s.engine_id === 'string' ? s.engine_id : null,
    at: typeof s.at === 'number' ? s.at : 0,
    href: s.href ?? null,
    sessions: s.sessions,
    session: s.session ?? null,
    page: s.session ? (s.page ?? null) : null,
  }
}

/** The shell's copy for `engine` (desktop only; `null` elsewhere, on any error, or when there is none). */
export async function readBootSnapshot(engine: string): Promise<BootSnapshot | null> {
  if (!tauri()) return null
  try {
    const { invoke } = await import('@tauri-apps/api/core')
    const body = await invoke<string | null>('ui_snapshot_get', { engine })
    return body ? parseSnapshot(JSON.parse(body), engine) : null
  } catch {
    return null
  }
}

let boot: BootSnapshot | null = null
let stale = false
const listeners = new Set<() => void>()
const emit = () => listeners.forEach((l) => l())

/** The snapshot this page booted from (set once by `main.tsx`). */
export const bootSnapshot = (): BootSnapshot | null => boot

export function setBootSnapshot(s: BootSnapshot | null): void {
  boot = s
  setStale(s !== null)
}

/** Whether the view still shows the snapshot (the engine has not answered yet). */
export const isStale = (): boolean => stale

function setStale(next: boolean): void {
  if (stale === next) return
  stale = next
  setSnapshotStale(next)
  emit()
}

/** The engine answered (`info`): live data replaces the snapshot. A different engine id drops the snapshot. */
export function markLive(engineId: string | null | undefined): void {
  if (boot && engineId && boot.engine_id && boot.engine_id !== engineId) void clearBootSnapshot(boot.engine)
  setStale(false)
}

export function useSnapshotStale(): boolean {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l)
      return () => listeners.delete(l)
    },
    () => stale,
  )
}

/** The last `load_session` page per session, so the next snapshot can carry the open one. */
const pages = new Map<string, unknown>()
const PAGES_KEPT = 8

export function rememberPage(session: string, page: unknown): void {
  pages.delete(session)
  pages.set(session, page)
  while (pages.size > PAGES_KEPT) {
    const oldest = pages.keys().next().value
    if (oldest === undefined) break
    pages.delete(oldest)
  }
}

/** The session a route shows (`/c/<id>`), else `null`. */
export function sessionOfHref(href: string | null): string | null {
  const m = href ? /^\/c\/([^/?#]+)/.exec(href) : null
  return m?.[1] ? decodeURIComponent(m[1]) : null
}

/** Build the snapshot to write; `null` when there is nothing worth showing next time. */
export function buildSnapshot(input: {
  engine: string
  engineId: string | null
  href: string | null
  sessions: readonly unknown[] | undefined
}): BootSnapshot | null {
  const sessions = (input.sessions ?? []).slice(0, SNAPSHOT_SESSIONS)
  const session = sessionOfHref(input.href)
  if (!input.href && sessions.length === 0) return null
  const snap: BootSnapshot = {
    v: SNAPSHOT_VERSION,
    engine: input.engine,
    engine_id: input.engineId,
    at: Date.now(),
    href: input.href,
    sessions,
    session,
    page: session ? (pages.get(session) ?? null) : null,
  }
  // A page too large to keep is left out: the sidebar and the route still paint, the transcript loads live.
  if (JSON.stringify(snap).length > SNAPSHOT_MAX_BYTES) return { ...snap, page: null }
  return snap
}

let lastWritten = ''

/** Hand the snapshot to the shell (desktop only); an unchanged one is not written again. */
export async function writeBootSnapshot(s: BootSnapshot): Promise<void> {
  if (!tauri()) return
  const { at: _at, ...rest } = s
  const key = JSON.stringify(rest)
  if (key === lastWritten) return
  const body = JSON.stringify(s)
  if (body.length > SNAPSHOT_MAX_BYTES) return
  try {
    const { invoke } = await import('@tauri-apps/api/core')
    await invoke('ui_snapshot_put', { engine: s.engine, body })
    lastWritten = key
  } catch {
    // A shell without the command (older build) keeps no snapshot: the start screen shows, as before.
  }
}

/** Forget `engine`'s snapshot (the engine was forgotten, or another engine answered on this data dir). */
export async function clearBootSnapshot(engine: string): Promise<void> {
  lastWritten = ''
  if (boot?.engine === engine) boot = null
  if (!tauri()) return
  try {
    const { invoke } = await import('@tauri-apps/api/core')
    await invoke('ui_snapshot_clear', { engine })
  } catch {
    // Nothing to clear.
  }
}

/** Tests only. */
export function resetBootSnapshot(): void {
  boot = null
  stale = false
  pages.clear()
  lastWritten = ''
  listeners.clear()
}
