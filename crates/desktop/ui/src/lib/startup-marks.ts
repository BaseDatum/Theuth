/*
 * Design 254 §7: the app's startup marks. Each is a `performance.mark('theuth:<name>')` taken once per page, reported to
 * the desktop shell (`startup_mark`, written to `<data_dir>/startup-app.json` when the app runs with
 * THEUTH_STARTUP_TRACE=1, for `scripts/startup-bench.py --app`) and, once the engine answers, to its log as one
 * `client_log` line (source `startup`).
 *
 *   first-frame           the first commit has painted (the snapshot, the start screen or the app)
 *   last-session-visible  the last open session's transcript tail is in the DOM; `detail` says `stale` (snapshot) or `live`
 *   interactive           the composer accepts a keystroke
 *   live                  the engine answered and live data replaced the snapshot
 *
 * A leaf on purpose: no store, no RPC client, nothing of the engine scope, so the entry chunk can import it (254 P4).
 */

export type StartupMarkName = 'first-frame' | 'last-session-visible' | 'interactive' | 'live'

export type StartupMark = {
  /** Milliseconds since the page's time origin (navigation start). */
  ms: number
  /** Wall clock, for comparing with the shell's process start. */
  epoch_ms: number
  detail?: string
}

const marks = new Map<StartupMarkName, StartupMark>()
/** 254 P3: what is on screen came from the boot snapshot, not from the engine yet. */
let stale = false
let sink: ((line: string) => Promise<unknown> | unknown) | null = null
let sent = 0

const tauri = (): boolean => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

/** Take mark `name` once (later calls are ignored); `detail` is a short token (`stale`, `live`). */
export function markStartup(name: StartupMarkName, detail?: string): StartupMark | undefined {
  if (marks.has(name)) return undefined
  const now = performance.now()
  try {
    performance.mark(`theuth:${name}`, detail ? { detail } : undefined)
  } catch {
    // `performance.mark` with options is missing on very old engines: the record below still counts.
  }
  const mark: StartupMark = { ms: Math.round(now), epoch_ms: Math.round(performance.timeOrigin + now), ...(detail ? { detail } : {}) }
  marks.set(name, mark)
  if (tauri()) {
    void import('@tauri-apps/api/core')
      .then(({ invoke }) => invoke('startup_mark', { name, epochMs: mark.epoch_ms, detail: detail ?? null }))
      .catch(() => undefined)
  }
  flush()
  return mark
}

/** Whether the visible content is the boot snapshot (set by `lib/boot-snapshot`); a mark's default `detail`. */
export const snapshotStale = (): boolean => stale
export function setSnapshotStale(next: boolean): void {
  stale = next
}

/** The marks taken so far, in the order taken. */
export const startupMarks = (): ReadonlyMap<StartupMarkName, StartupMark> => marks

/** `first-frame=212 interactive=380 …` with `/<detail>` after a mark that has one. */
export function startupLine(): string {
  return [...marks].map(([n, m]) => `${n}=${m.ms}${m.detail ? `/${m.detail}` : ''}`).join(' ')
}

/** Where the engine log line goes (`api.client_log('info', 'startup', line)`); set once the engine answers. */
export function setStartupSink(next: ((line: string) => Promise<unknown> | unknown) | null): void {
  sink = next
  flush()
}

/** One `client_log` line whenever marks were added since the last one (at most four lines per page). */
function flush(): void {
  if (!sink || marks.size === sent) return
  sent = marks.size
  try {
    void Promise.resolve(sink(`startup ${startupLine()}`)).catch(() => undefined)
  } catch {
    // A refused call (an engine without `client_log`) drops the line, never the marks.
  }
}

/** Tests only. */
export function resetStartupMarks(): void {
  marks.clear()
  stale = false
  sink = null
  sent = 0
}
