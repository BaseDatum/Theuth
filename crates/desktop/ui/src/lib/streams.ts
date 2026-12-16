import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { EMPTY_FILTER, keys as taskKeys } from '@/components/tasks/queries'
import { queryKeys, useApi } from '@/lib/rpc'
import { isHarnessSession } from '@/lib/sessionCaps'
import type { AgentState, MemoryMode, SessionKind, SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { useScope } from '@/store/engine-scope'
import { type Entry, type SessionSlice, useEntries, useSessionField, useSessions } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'

/** 238 P4: true when a session summary or agent row represents a parallel desk stream (`kind === 'stream'`). */
export function isStreamRow(
  row: { kind?: SessionKind | null; stream_of?: string | null } | null | undefined,
): boolean {
  return Boolean(row && (row.kind === 'stream' || row.stream_of != null))
}

/** Inverse of `isStreamRow`; used by BackgroundArea / SubagentStrip to exclude streams from subagent counts. */
export function notStreamRow(
  row: { kind?: SessionKind | null; stream_of?: string | null } | null | undefined,
): boolean {
  return !isStreamRow(row)
}

/**
 * Return `children` with `kind === 'stream'` entries removed while preserving children spawned *by* a stream
 * (`kind === 'chat'`). Returns `children` unchanged when no stream entries exist.
 */
export function nonStreamChildren(
  children: Readonly<Record<string, AgentInfo>> | undefined,
): Record<string, AgentInfo> {
  if (!children) return {}
  let hasStream = false
  for (const row of Object.values(children)) {
    if (isStreamRow(row)) {
      hasStream = true
      break
    }
  }
  if (!hasStream) return children as Record<string, AgentInfo>
  const out: Record<string, AgentInfo> = {}
  for (const [id, row] of Object.entries(children)) {
    if (!isStreamRow(row)) out[id] = row
  }
  return out
}

const STREAM_LABEL = /^s(\d+)$/

/** Numeric stream index (`s0` → `0`, `s1` → `1`, …), or `null` for non-standard labels. */
export function streamNumber(label: string): number | null {
  const m = STREAM_LABEL.exec(label.trim())
  return m ? Number(m[1]) : null
}

/**
 * Deterministic mineral accent for a stream label (contract §5):
 * `s0` → `var(--fg-accent)`, `sN` → `var(--chart-${((N - 1) % 8) + 1})`. Never carnelian.
 */
export function streamColor(label: string): string {
  const n = streamNumber(label)
  if (n === 0) return 'var(--fg-accent)'
  if (n !== null && n >= 1) return `var(--chart-${((n - 1) % 8) + 1})`
  return 'var(--chart-1)'
}

/** Resolved task metadata for a stream (from checkout, wake card, or summary/last fallback). */
export type StreamTask = {
  id: string | null
  title: string | null
  state: string | null
}

/** One parallel stream of a desk, merged from `list_sessions`, `children`, `SessionSlice`, and `tasks_list`. */
export type DeskStream = {
  id: string
  label: string
  color: string
  live: boolean
  running: boolean
  state: AgentState['state']
  forkSeq: number | null
  model: string
  title: string
  archived: boolean
  startedAt: string | null
  finishedAt: string | null
  task: StreamTask | null
}

/**
 * Refusal reason when a session cannot fork a parallel stream, mirroring `ForkStream` and
 * `Store::fork_stream_before` verbatim. Returns `null` when eligible (non-private native Log-mode
 * session that is not itself a stream).
 */
export function parallelStreamRefusal(o: {
  priv: boolean
  retention?: string | null
  harness?: string | null
  kind?: SessionKind | null
  streamOf?: string | null
  memory?: MemoryMode | null
}): string | null {
  if (o.priv || o.retention === 'private') return 'cannot fork stream from private session'
  if (isHarnessSession(o.harness)) return 'cannot fork an external harness session'
  if (o.kind === 'stream' || o.streamOf != null) return 'streams cannot fork'
  if (o.memory !== 'log') return 'desk streams require log memory mode'
  return null
}

/**
 * Resolve the current task or prompt label for `streamId` (contract §2):
 * 1. Checked-out task (`t.checkout?.session === streamId`)
 * 2. First `wake` entry in `slice?.entries`
 * 3. First `stream_start` entry's user `message` (for chat streams)
 * 4. `summary.title` or `child.last` fallback
 */
export function streamTaskOf(
  streamId: string,
  tasks: readonly Task[] | undefined,
  slice?: Pick<SessionSlice, 'entries'> | null,
  summary?: Pick<SessionSummary, 'title' | 'name'> | null,
  child?: Pick<AgentInfo, 'last' | 'name'> | null,
): StreamTask | null {
  const checkedOut = tasks?.find((t) => t.checkout?.session === streamId)
  if (checkedOut) {
    return { id: checkedOut.id, title: checkedOut.title, state: checkedOut.state }
  }
  const wake = slice?.entries.find((e): e is Extract<Entry, { kind: 'wake' }> => e.kind === 'wake')
  if (wake && (wake.task || wake.title)) {
    return {
      id: wake.task ?? null,
      title: wake.title ?? wake.task ?? null,
      state: wake.state ?? null,
    }
  }
  const start = slice?.entries.find((e): e is Extract<Entry, { kind: 'stream_start' }> => e.kind === 'stream_start')
  const startMessage = start?.message?.trim()
  if (startMessage) {
    return { id: null, title: startMessage, state: null }
  }
  const title = summary?.title?.trim()
  if (title && title !== summary?.name) {
    return { id: null, title, state: null }
  }
  const last = child?.last?.trim()
  if (last && last !== child?.name) {
    return { id: null, title: last, state: null }
  }
  return null
}

/** Compact single-line label for a stream's task (e.g. `T-412 · cert expiry`). */
export function streamTaskLabel(task: StreamTask | null | undefined, fallback = ''): string {
  if (!task) return fallback
  if (task.id && task.title && task.title !== task.id) return `${task.id} · ${task.title}`
  return task.title ?? task.id ?? fallback
}

const isLiveState = (s: AgentState['state']): boolean =>
  s === 'running' || s === 'awaiting' || s === 'approval'

function compareStreams(a: DeskStream, b: DeskStream): number {
  const na = streamNumber(a.label) ?? Number.POSITIVE_INFINITY
  const nb = streamNumber(b.label) ?? Number.POSITIVE_INFINITY
  if (na !== nb) return na - nb
  const fa = a.forkSeq ?? Number.POSITIVE_INFINITY
  const fb = b.forkSeq ?? Number.POSITIVE_INFINITY
  if (fa !== fb) return fa - fb
  return a.id.localeCompare(b.id)
}

/**
 * All streams (live and archived) belonging to `deskId` (any log-mode desk or chat session).
 */
export function allStreamsOf(
  deskId: string,
  sessions: readonly SessionSummary[] | undefined,
  children: Readonly<Record<string, AgentInfo>> | undefined,
  tasks?: readonly Task[],
  slices?: Readonly<Record<string, SessionSlice>>,
): DeskStream[] {
  const byId = new Map<string, { summary?: SessionSummary; child?: AgentInfo }>()

  if (sessions) {
    for (const s of sessions) {
      if (s.stream_of === deskId || (s.kind === 'stream' && s.parent === deskId)) {
        byId.set(s.id, { summary: s })
      }
    }
  }
  if (children) {
    for (const c of Object.values(children)) {
      if (c.kind === 'stream' && c.parent === deskId) {
        const cur = byId.get(c.id)
        if (cur) cur.child = c
        else byId.set(c.id, { child: c })
      }
    }
  }

  const out: DeskStream[] = []
  for (const [id, { summary, child }] of byId) {
    const slice = slices?.[id]
    const archived = summary ? summary.archived : false
    const live = !archived
    const label = child?.name || summary?.name || slice?.name || 's1'
    const childState = child?.state.state
    const running =
      live &&
      (slice?.running === true ||
        (childState !== undefined ? isLiveState(childState) : Boolean(summary?.running)))
    const state: AgentState['state'] = archived
      ? childState === 'cancelled' || childState === 'error'
        ? childState
        : 'idle'
      : childState ?? (running ? 'running' : 'idle')
    const forkSeq = child?.stream_fork_seq ?? summary?.stream_fork_seq ?? null
    const task = streamTaskOf(id, tasks, slice, summary, child)
    out.push({
      id,
      label,
      color: streamColor(label),
      live,
      running,
      state,
      forkSeq,
      model: slice?.model || child?.model || summary?.model || '',
      title: slice?.title || summary?.title || label,
      archived,
      startedAt: child?.started_at ?? summary?.created_at ?? null,
      finishedAt: child?.finished_at ?? (archived ? summary?.updated_at ?? null : null),
      task,
    })
  }
  return out.sort(compareStreams)
}

/** Live (non-archived) streams belonging to `deskId`. Returns `[]` for non-desks or when 0 streams are live. */
export function liveStreamsOf(
  deskId: string,
  sessions: readonly SessionSummary[] | undefined,
  children: Readonly<Record<string, AgentInfo>> | undefined,
  tasks?: readonly Task[],
  slices?: Readonly<Record<string, SessionSlice>>,
): DeskStream[] {
  return allStreamsOf(deskId, sessions, children, tasks, slices).filter((s) => s.live)
}

/** Extract the stored message sequence number of a transcript `Entry`, when known. */
export function entrySeq(entry: Entry): number | undefined {
  if (entry.context?.target.kind === 'message') return entry.context.target.seq
  if ('seq' in entry && typeof entry.seq === 'number') return entry.seq
  if ('turn' in entry && typeof entry.turn === 'number') return entry.turn
  return undefined
}

export type RailLane = {
  id: string
  label: string
  color: string
  lane: number
  x: number
  live: boolean
  running: boolean
  forkSeq: number | null
  forkY: number
  endY: number
  doneJoined: boolean
  path: string
  stream?: DeskStream
}

export type RailGeometry = {
  width: number
  height: number
  trunkX: number
  lanes: RailLane[]
}

const RAIL_TRUNK_X = 14
const RAIL_LANE_GAP = 18
const RAIL_TOP_PAD = 18
const RAIL_BOTTOM_PAD = 18

/**
 * Pure SVG geometry for `StreamRail` (contract §5 & owner decisions):
 * - Returns `null` when no stream is live (whole rail hides).
 * - Keeps finished streams on the rail as a curved join into their `<stream sN done>` row while ≥ 1 other stream is live.
 * - Anchors fork points to `stream_fork_seq` against `entries` + `rowOffsets`.
 */
export function buildRailGeometry(
  streams: readonly DeskStream[],
  entries: readonly Entry[],
  rowOffsets?: ReadonlyMap<string, number> | Readonly<Record<string, number>> | null,
  opts?: { height?: number; deskRunning?: boolean; deskId?: string },
): RailGeometry | null {
  const liveCount = streams.reduce((n, s) => n + (s.live ? 1 : 0), 0)
  if (liveCount === 0) return null

  const height = Math.max(120, Math.round(opts?.height ?? 500))
  const topY = RAIL_TOP_PAD
  const bottomY = Math.max(topY + 48, height - RAIL_BOTTOM_PAD)

  const getOffset = (id: string): number | undefined => {
    if (!rowOffsets) return undefined
    if (rowOffsets instanceof Map) return rowOffsets.get(id)
    const v = (rowOffsets as Record<string, number | undefined>)[id]
    return typeof v === 'number' && Number.isFinite(v) ? v : undefined
  }

  const entryY = (index: number): number => {
    const entry = entries[index]
    if (entry) {
      const measured = getOffset(entry.id)
      if (measured !== undefined) return Math.max(topY, Math.min(bottomY, measured))
    }
    if (entries.length <= 1) return Math.round((topY + bottomY) / 2)
    const ratio = (index + 0.5) / entries.length
    return Math.round(topY + ratio * (bottomY - topY))
  }

  // Locate `<stream sN done>` entries in the visible window (newest entry per stream label).
  const doneByLabel = new Map<string, { entry: Entry; index: number }>()
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i]!
    if (e.kind === 'stream_done') doneByLabel.set(e.stream, { entry: e, index: i })
  }

  const visible = streams.filter((s) => s.live || doneByLabel.has(s.label))
  const extraLanes = visible.length
  const width = 36 + RAIL_LANE_GAP * extraLanes

  const lanes: RailLane[] = [
    {
      id: opts?.deskId ?? 's0',
      label: 's0',
      color: streamColor('s0'),
      lane: 0,
      x: RAIL_TRUNK_X,
      live: true,
      running: Boolean(opts?.deskRunning),
      forkSeq: null,
      forkY: topY,
      endY: bottomY,
      doneJoined: false,
      path: `M ${RAIL_TRUNK_X} 6 V ${bottomY}`,
    },
  ]

  visible.forEach((stream, idx) => {
    const lane = idx + 1
    const x = RAIL_TRUNK_X + lane * RAIL_LANE_GAP

    // Anchor forkY to `stream.forkSeq`: last entry with seq <= forkSeq; fallback near top.
    let forkY = Math.min(topY + idx * 24, bottomY - 40)
    if (stream.forkSeq != null && entries.length > 0) {
      let anchorIdx = -1
      let earliestSeq: number | undefined
      for (let i = 0; i < entries.length; i++) {
        const seq = entrySeq(entries[i]!)
        if (seq === undefined) continue
        if (earliestSeq === undefined) earliestSeq = seq
        if (seq <= stream.forkSeq) anchorIdx = i
      }
      if (anchorIdx >= 0) {
        forkY = entryY(anchorIdx)
      } else if (earliestSeq !== undefined && stream.forkSeq < earliestSeq) {
        forkY = topY
      }
    }
    forkY = Math.max(topY, Math.min(bottomY - 36, Math.round(forkY)))

    if (stream.live) {
      const curveEnd = Math.min(forkY + 26, bottomY)
      lanes.push({
        id: stream.id,
        label: stream.label,
        color: stream.color,
        lane,
        x,
        live: true,
        running: stream.running,
        forkSeq: stream.forkSeq,
        forkY,
        endY: bottomY,
        doneJoined: false,
        path: `M ${RAIL_TRUNK_X} ${forkY} C ${RAIL_TRUNK_X} ${forkY + 14} ${x} ${forkY + 10} ${x} ${curveEnd} V ${bottomY}`,
        stream,
      })
    } else {
      const done = doneByLabel.get(stream.label)!
      const rawDoneY = entryY(done.index)
      const endY = Math.min(bottomY, Math.max(forkY + 36, Math.round(rawDoneY)))
      const curveEnd = Math.min(forkY + 24, endY - 12)
      const joinStart = Math.max(curveEnd, endY - 24)
      lanes.push({
        id: stream.id,
        label: stream.label,
        color: stream.color,
        lane,
        x,
        live: false,
        running: false,
        forkSeq: stream.forkSeq,
        forkY,
        endY,
        doneJoined: true,
        path: `M ${RAIL_TRUNK_X} ${forkY} C ${RAIL_TRUNK_X} ${forkY + 14} ${x} ${forkY + 10} ${x} ${curveEnd} V ${joinStart} C ${x} ${endY - 10} ${RAIL_TRUNK_X} ${endY - 14} ${RAIL_TRUNK_X} ${endY}`,
        stream,
      })
    }
  })

  return { width, height, trunkX: RAIL_TRUNK_X, lanes }
}

/**
 * Live desk-stream state for `deskId`: combines `list_sessions()`, `children` (live from `StreamForked` /
 * `TurnStarted` / `TurnFinished`), `SessionSlice`s, and `tasks_list()` (only fetched for desks).
 */
export function useDeskStreams(deskId: string) {
  const api = useApi()
  const canSessions = useQuerySupport(['list_sessions'])
  const canTasks = useQuerySupport(['tasks_list'])

  const sessionsQuery = useQuery({
    enabled: canSessions && !!deskId,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
  })
  const sessions = sessionsQuery.data
  const deskRow = useMemo(() => sessions?.find((s) => s.id === deskId), [sessions, deskId])
  const isDesk = deskRow?.desk != null

  const tasksQuery = useQuery({
    enabled: canTasks && isDesk,
    queryKey: taskKeys.tasksList(EMPTY_FILTER),
    queryFn: () => api.tasks_list(EMPTY_FILTER),
  })
  const tasks = tasksQuery.data

  const children = useSessionField(deskId, 'children')
  const deskRunning = useSessionField(deskId, 'running') === true
  const entries = useEntries(deskId)
  const { sessions: store } = useScope()

  // Subscribe only to coarse stream-slice metadata (running/title/model/wake/start) when this session has streams
  // (desk or ordinary log-mode chat), so streaming text deltas do not re-render.
  const streamIds = useMemo(() => {
    const ids = new Set<string>()
    if (sessions) {
      for (const s of sessions) {
        if (s.stream_of === deskId || (s.kind === 'stream' && s.parent === deskId)) ids.add(s.id)
      }
    }
    if (children) {
      for (const c of Object.values(children)) {
        if (c.kind === 'stream' && c.parent === deskId) ids.add(c.id)
      }
    }
    if (ids.size === 0 && !isDesk) return [] as string[]
    ids.add(deskId)
    return [...ids]
  }, [isDesk, deskId, sessions, children])

  const sliceSig = useSessions((st) => {
    if (!streamIds.length) return ''
    let sig = ''
    for (const id of streamIds) {
      const sl = st.sessions[id]
      if (!sl) continue
      const wake = sl.entries.find((e): e is Extract<Entry, { kind: 'wake' }> => e.kind === 'wake')
      const start = sl.entries.find((e): e is Extract<Entry, { kind: 'stream_start' }> => e.kind === 'stream_start')
      sig += `${id}|${sl.running ? 1 : 0}|${sl.title ?? ''}|${sl.model ?? ''}|${wake?.task ?? ''}|${wake?.title ?? ''}|${start?.message ?? ''};`
    }
    return sig
  })

  const allStreams = useMemo(() => {
    void sliceSig
    return allStreamsOf(deskId, sessions, children, tasks, store.getState().sessions)
  }, [deskId, sessions, children, tasks, sliceSig, store])

  const liveStreams = useMemo(() => allStreams.filter((s) => s.live), [allStreams])

  const deskTask = useMemo(() => {
    if (!isDesk) return null
    void sliceSig
    return streamTaskOf(deskId, tasks, store.getState().sessions[deskId], deskRow, null)
  }, [isDesk, deskId, tasks, deskRow, sliceSig, store])

  return {
    isDesk,
    deskRow,
    deskRunning,
    deskTask,
    allStreams,
    liveStreams,
    entries,
  }
}
