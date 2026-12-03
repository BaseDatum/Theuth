// Design 164 D3/D4: the `fence_snapshot` runner — `page-preview.ts`'s shape for channel pictures. On
// `FenceSnapshotRequested` the main window answers `started`, queues the request (two renders at a time), mounts the
// fence off-screen with the chat's own renderer (`components/chat/FenceSnapshot.tsx`, imported on first use), waits for
// the layout to settle, rasterizes it and answers `done` — or `failed` on any error or after `FAIL_MS`.
// `FenceSnapshotResolved` drops a late render. Queue, settle timing and the size ladder are pure functions below so
// vitest can drive them.

import { clientKind } from '@/lib/page-preview'
import { container } from '@/lib/platform'
import type { Client, FenceSnapshotAnswer } from '@/rpc/bindings/method.artifact.input'
import type { FenceSnapshotRequested } from "@/rpc/bindings/event.artifact_2efence_2dsnapshot_2drequested.output"
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'
import { encode } from './base64'

/** Renders at a time; the rest wait in arrival order. */
export const MAX_RUNNING = 2
/** From the request to `failed` (the engine gives up at 20 s, D3). */
export const FAIL_MS = 15_000
/** Quiet time after the last DOM change before the picture is taken. */
export const QUIET_MS = 300
/** Longest wait for the layout after mount; still pending then → `failed`. */
export const SETTLE_MS = 8_000
/** D4 caps. */
export const MAX_PNG_BYTES = 4 * 1024 * 1024
export const MAX_SVG_BYTES = 2 * 1024 * 1024
export const MAX_SIDE = 8000
/** Widest frame a picture re-lays to so nothing the chat scrolls to is lost; wider content clips there. */
export const MAX_FRAME = 1600

/**
 * The frame width to capture at: the requested `width` when the content fits, else the content's full scroll width
 * capped at `MAX_FRAME` (`clipped` when even that is too narrow).
 */
export function frameFor(width: number, needed: number): { width: number; clipped: boolean } {
  const want = Math.ceil(Math.max(width, needed))
  return { width: Math.min(want, Math.max(width, MAX_FRAME)), clipped: want > Math.max(width, MAX_FRAME) }
}

/** Request ids rendering now and waiting, in arrival order. */
export type Queue = { running: readonly string[]; waiting: readonly string[] }
export const IDLE: Queue = { running: [], waiting: [] }

/** Fill the free render slots from the front of the line; `start` is who moved up. */
function pump(q: Queue): { queue: Queue; start: string[] } {
  const free = Math.max(0, MAX_RUNNING - q.running.length)
  const start = q.waiting.slice(0, free)
  return { queue: { running: [...q.running, ...start], waiting: q.waiting.slice(free) }, start }
}

/** A new request joins the line (a known id changes nothing). */
export function admit(q: Queue, id: string): { queue: Queue; start: string[] } {
  if (q.running.includes(id) || q.waiting.includes(id)) return { queue: q, start: [] }
  return pump({ ...q, waiting: [...q.waiting, id] })
}

/** A request finished, failed or was resolved elsewhere: out of the line, its slot to the next one. */
export function release(q: Queue, id: string): { queue: Queue; start: string[] } {
  return pump({ running: q.running.filter((r) => r !== id), waiting: q.waiting.filter((w) => w !== id) })
}

/**
 * When to look at a mounted fence: `QUIET_MS` after its last DOM change once its content is there, never past
 * `SETTLE_MS` after mount. At that time a ready fence is drawn, a pending one fails.
 */
export function settleAt(mounted: number, lastChange: number, ready: boolean): number {
  return ready ? Math.min(lastChange + QUIET_MS, mounted + SETTLE_MS) : mounted + SETTLE_MS
}

/** D4's ladder: the requested scale (1–3), then each lower step of 1.5 and 1. */
export function scales(requested: number): number[] {
  const first = Math.min(3, Math.max(1, requested))
  return [first, ...[1.5, 1].filter((s) => s < first)]
}

/** A PNG's pixel size from its IHDR chunk (bytes 16–23, big-endian). */
export function pngSize(png: Uint8Array): { width: number; height: number } {
  const v = new DataView(png.buffer, png.byteOffset, png.byteLength)
  return { width: v.getUint32(16), height: v.getUint32(20) }
}

/**
 * The PNG of a `width`×`height` CSS px picture within D4's caps: the first scale of the ladder whose sides stay
 * ≤ `MAX_SIDE` and whose bytes stay ≤ `MAX_PNG_BYTES`; a reason when none does.
 */
export async function fitPng(
  width: number,
  height: number,
  requested: number,
  draw: (scale: number) => Promise<Uint8Array>,
): Promise<{ png: Uint8Array } | { reason: string }> {
  let last = 'no scale fits'
  for (const s of scales(requested)) {
    if (Math.ceil(width * s) > MAX_SIDE || Math.ceil(height * s) > MAX_SIDE) {
      last = `${Math.ceil(width * s)}×${Math.ceil(height * s)} px exceeds ${MAX_SIDE} px`
      continue
    }
    const png = await draw(s)
    if (png.byteLength <= MAX_PNG_BYTES) return { png }
    last = `PNG of ${png.byteLength} bytes exceeds ${MAX_PNG_BYTES}`
  }
  return { reason: `picture too large at scale 1: ${last}` }
}

/** Keep a standalone SVG only when its UTF-8 encoding fits within `MAX_SVG_BYTES`. */
export function fitSvg(svg: string | undefined): string | undefined {
  if (!svg) return undefined
  return new TextEncoder().encode(svg).byteLength <= MAX_SVG_BYTES ? svg : undefined
}

/** One render's answer: `done`/`failed` without the client, which the runner adds. */
export type Outcome = { png: Uint8Array; svg?: string } | { reason: string }

/** Build the wire `FenceSnapshotAnswer` from a render `Outcome`, omitting `svg` when absent or over `MAX_SVG_BYTES`. */
export function buildAnswer(o: Outcome, client: Client): FenceSnapshotAnswer {
  if ('png' in o) {
    const svg = fitSvg(o.svg)
    return { kind: 'done', png: encode(o.png), ...pngSize(o.png), ...(svg !== undefined ? { svg } : {}), client }
  }
  return { kind: 'failed', reason: o.reason, client }
}

/**
 * Draw one request; `finish` gets the outcome once. Returns the cancel (unmount without answering). Mount, settle
 * and rasterize live in the lazily imported host.
 */
function render(e: FenceSnapshotRequested, finish: (o: Outcome) => void): () => void {
  let cancel: (() => void) | null = null
  let over = false
  const fail = (err: unknown) => !over && finish({ reason: err instanceof Error ? err.message : String(err) })
  import('@/components/chat/FenceSnapshot').then(({ snapshotFence }) => {
    if (over) return
    cancel = snapshotFence(e, (o) => !over && finish(o))
  }, fail)
  return () => {
    over = true
    cancel?.()
  }
}

/** Minimal API surface needed to answer fence snapshot requests (also used by unit tests). */
export type FenceSnapshotAnswerApi = {
  answer_fence_snapshot: (id: string, answer: FenceSnapshotAnswer, session?: string | null) => Promise<unknown>
}

/** Dependencies for [`createFenceSnapshotRunner`] (defaults to the live app connection and React host). */
export type FenceSnapshotRunnerDeps = {
  getApi: () => FenceSnapshotAnswerApi | null | undefined
  client: () => Client
  render: (e: FenceSnapshotRequested, finish: (o: Outcome) => void) => () => void
  setTimer?: (fn: () => void, ms: number) => number
  clearTimer?: (id: number) => void
}

/**
 * Stateful runner for `FenceSnapshotRequested` / `FenceSnapshotResolved`: admits requests into the bounded queue,
 * forwards `e.session` on every `answer_fence_snapshot` call for mesh routing, and tears down on completion or resolve.
 */
export function createFenceSnapshotRunner(deps: FenceSnapshotRunnerDeps) {
  const jobs = new Map<string, { e: FenceSnapshotRequested; timer: number; cancel: (() => void) | null }>()
  let queue = IDLE
  const setTimer = deps.setTimer ?? ((fn, ms) => window.setTimeout(fn, ms))
  const clearTimer = deps.clearTimer ?? ((id) => window.clearTimeout(id))
  const answer = (id: string, a: FenceSnapshotAnswer, session?: string | null) =>
    void deps.getApi()?.answer_fence_snapshot(id, a, session).catch(() => {})

  const run = (ids: string[]) => {
    for (const id of ids) {
      const job = jobs.get(id)
      if (job) job.cancel = deps.render(job.e, (o) => end(id, o))
    }
  }
  /** Tear `id` down; answer when an outcome is given (not for `Resolved`). */
  const end = (id: string, o?: Outcome) => {
    const job = jobs.get(id)
    if (!job) return
    jobs.delete(id)
    clearTimer(job.timer)
    job.cancel?.()
    const next = release(queue, id)
    queue = next.queue
    if (o) answer(id, buildAnswer(o, deps.client()), job.e.session)
    run(next.start)
  }

  return {
    onRequested(e: FenceSnapshotRequested) {
      if (jobs.has(e.id) || !deps.getApi()) return
      answer(e.id, { kind: 'started', client: deps.client() }, e.session)
      const timer = setTimer(() => end(e.id, { reason: `not drawn within ${FAIL_MS / 1000} s` }), FAIL_MS)
      jobs.set(e.id, { e, timer, cancel: null })
      const next = admit(queue, e.id)
      queue = next.queue
      run(next.start)
    },
    onResolved(id: string) {
      end(id)
    },
    dispose() {
      for (const id of [...jobs.keys()]) end(id)
    },
  }
}

/** Wire the two events to the runner: desktop and web main windows only (never the phone, never a popout). */
export function installFenceSnapshot(): () => void {
  if (container() === 'ios') return () => {}
  const runner = createFenceSnapshotRunner({
    getApi: () => useConnection.getState().api,
    client: clientKind,
    render,
  })
  const offs = [
    on("artifact.fence-snapshot-requested@1", 'FenceSnapshotRequested', (e) => runner.onRequested(e)),
    on("artifact.fence-snapshot-resolved@1", 'FenceSnapshotResolved', (e) => runner.onResolved(e.id)),
  ]
  return () => {
    for (const off of offs) off()
    runner.dispose()
  }
}
