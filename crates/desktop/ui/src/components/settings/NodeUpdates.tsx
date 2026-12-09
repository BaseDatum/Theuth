// Settings › Network › Mesh › Updates: one row per node of the mesh (this engine and every peer, from
// `node_update_status_all`), each with its version, what it can do and one primary action. The one verb is
// `update_apply`: it installs the staged or latest release and, on a managed daemon, restarts the node. For another
// node it runs through the mesh (`engine_call`, via `forEngine`). Pressing it opens an update window (`store/update-window`):
// the node is expected to go away and come back, so a node that stops answering is "Restarting", not an error, and the
// device's own disconnect surfaces stay quiet when it is the node this device talks to.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Loader2 } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import { Chip, OsGlyph, Section } from '@/components/settings/shared'
import { OWNER_ONLY, type RowAction, type RowInput, type RowModel, STEPS, STEP_LABEL, type Step, deriveRow, isIosNode } from '@/components/settings/node-update'
import { Button } from '@/components/ui/button'
import { forEngine, isEngineCallError } from '@/lib/engine-call'
import { type NodeStage, UNKNOWN_STAGE, readNodeStageOrKeep } from '@/lib/node-stage'
import { isIos } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { LOCAL } from '@/link/engines'
import type { MeshStatus } from '@/rpc/bindings/method.nodes.output'
import type { InstallKind, NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { RpcError, isTransportError } from '@/rpc/client'
import { useScope } from '@/store/engine-scope'
import { useUpdateWindow, windowMs } from '@/store/update-window'
import type { UpdateWindow } from '@/store/update-window'

/** The list refetches this often, and after every action. */
export const LIST_REFETCH_MS = 30_000
/** While a node updates or restarts: its status and its stage record are read this often. */
export const POLL_MS = 2_000
export const UPDATE_KEY = ['node-update-status-all'] as const

const INSTALL: Record<InstallKind, string> = {
  macos_app: 'macOS app',
  homebrew_cli: 'Homebrew',
  windows: 'Windows',
  linux_headless: 'Linux service',
  cloud_node: 'Cloud node',
  sandbox_vm: 'Sandbox VM',
  container: 'Container',
}

/** The engine refused: this viewer is not the owner (`rpc_core::UNAUTHORIZED`, -32002). */
const isOwnerRefusal = (e: unknown): boolean => e instanceof RpcError && e.code === -32002

/**
 * What a window needs while it is open: the node's live status (polled every `POLL_MS`; a node that does not answer is
 * simply not updated, the engine itself reports unreachable peers as a state) and its stage record from the relay
 * (a poll the relay does not answer keeps the last stage). Both stop once the window settles.
 */
export function useUpdateProgress(win: UpdateWindow | undefined): { live: NodeUpdateStatus | undefined; stage: NodeStage } {
  const api = useApi()
  const open = !!win && !win.settled
  // The node this device's own engine is (`engine` set): ask it directly; any other node by its id.
  const peer = win?.engine ? undefined : win?.peer || undefined
  const poll = useQuery({
    queryKey: ['node-update-status', win?.peer ?? null],
    enabled: open,
    retry: false,
    refetchInterval: POLL_MS,
    queryFn: () => api.node_update_status(peer),
  })
  const [stage, setStage] = useState<NodeStage>(UNKNOWN_STAGE)
  const engine = win?.engine ?? win?.peer ?? ''
  useEffect(() => {
    if (!open) return
    let gone = false
    // Another window or node says nothing about this one; a dropped poll (`null`) keeps the last stage read for it.
    setStage(UNKNOWN_STAGE)
    const read = () => void readNodeStageOrKeep(engine).then((s) => !gone && s && setStage(s))
    read()
    const t = setInterval(read, POLL_MS)
    return () => {
      gone = true
      clearInterval(t)
    }
  }, [open, engine])
  // A poll from before this window began (the cache outlives a window) says nothing about it.
  const live = win && poll.data && poll.dataUpdatedAt >= win.startedAt ? poll.data : undefined
  return { live, stage: open ? stage : UNKNOWN_STAGE }
}

/**
 * A node's row as the window and the live feeds say it: polls the node while its window is open, derives the row and
 * settles the window the moment the node is back on the target version or reports a failed stage. `status` is the
 * list's reading, `shown` the freshest one.
 */
export function useWindowRow(i: Omit<RowInput, 'now' | 'stage' | 'status'> & { status: NodeUpdateStatus }): { m: RowModel; shown: NodeUpdateStatus; stage: NodeStage } {
  useUpdateWindow((s) => s.tick)
  const qc = useQueryClient()
  const settle = useUpdateWindow((s) => s.settle)
  const { live, stage } = useUpdateProgress(i.win)
  const shown = live ?? i.status
  const m = deriveRow({ ...i, status: shown, stage, now: Date.now() })
  const { win } = i
  useEffect(() => {
    if (!win || win.settled) return
    const at = Date.now()
    if (m.kind === 'rejoined') settle(win.peer, { kind: 'rejoined', at, version: shown.current_version ?? win.to })
    else if (m.kind === 'failed') settle(win.peer, { kind: 'failed', at, error: m.note })
    else return
    void qc.invalidateQueries({ queryKey: UPDATE_KEY })
  }, [m.kind, m.note, win, shown.current_version, settle, qc])
  return { m, shown, stage }
}

export function Stepper({ step, finished, active }: { step: Step; finished?: boolean; active?: boolean }) {
  const at = STEPS.indexOf(step)
  return (
    <ol aria-label="Update progress" className="mt-2 flex min-w-0 flex-wrap gap-1">
      {STEPS.map((s, n) => {
        const state = finished || n < at ? 'done' : n === at ? 'now' : 'next'
        return (
          <li
            key={s}
            data-step={s}
            data-state={state}
            aria-current={state === 'now' ? 'step' : undefined}
            className={cn(
              'inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs',
              state === 'done' && 'bg-success-bg text-success',
              state === 'now' && 'bg-info-bg font-semibold text-info',
              state === 'next' && 'bg-layer-3 text-fg-tertiary',
            )}
          >
            {state === 'done' && <Check className="size-3" aria-hidden="true" />}
            {state === 'now' && active && <Loader2 className="size-3 animate-spin" aria-hidden="true" />}
            {STEP_LABEL[s]}
          </li>
        )
      })}
    </ol>
  )
}

const ACTION: Record<RowAction, { label: string; primary: boolean }> = {
  update: { label: 'Update', primary: true },
  restart: { label: 'Restart now', primary: true },
  again: { label: 'Try again', primary: true },
  retry: { label: 'Retry', primary: true },
  wait: { label: 'Keep waiting', primary: false },
}

/** Rows whose note is a reason the viewer should read, set off with a rule. */
const bordered = (k: RowModel['kind']): boolean => k === 'blocked' || k === 'failed' || k === 'timeout'

function NodeUpdateRow({
  status,
  os,
  isSelf,
  ios,
  win,
  owner,
  startError,
  onAction,
}: {
  status: NodeUpdateStatus
  os: string | undefined
  isSelf: boolean
  ios: boolean
  win: UpdateWindow | undefined
  owner: boolean
  startError: string | null
  onAction: (action: RowAction, status: NodeUpdateStatus, isSelf: boolean) => void
}) {
  const { m, shown } = useWindowRow({ status, os, isSelf, ios, win, owner, startError })

  const kind = shown.install_kind ? INSTALL[shown.install_kind] : null
  const summary = m.live ? [`${m.name}: ${m.chip?.text ?? ''}`, m.step ? `${STEP_LABEL[m.step]}, step ${STEPS.indexOf(m.step) + 1} of ${STEPS.length}` : ''].filter(Boolean).join(', ') : ''
  const working = m.kind === 'updating' || m.kind === 'restarting'
  return (
    <li data-node-update={status.peer || 'self'} data-kind={m.kind} className="flex items-start gap-3 border-b border-border-subtle py-3 last:border-0">
      <OsGlyph os={ios ? 'ios' : os} />
      <div className="min-w-0 flex-1">
        <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          <span className="min-w-0 text-sm font-medium break-words">{m.name}</span>
          {m.version && <span className="text-[13px] tabular-nums text-fg-secondary">{m.version}</span>}
          {isSelf && <Chip tone="plain">this machine</Chip>}
          {m.chip && <Chip tone={m.chip.tone}>{m.chip.text}</Chip>}
        </div>
        {kind && !m.live && <div className="mt-0.5 text-[13px] text-fg-tertiary">{kind}</div>}
        <div role="status" aria-live="polite" className="sr-only">
          {summary}
        </div>
        {m.step && <Stepper step={m.step} finished={m.kind === 'rejoined'} active={working} />}
        {m.note && (
          <p className={cn('mt-2 min-w-0 text-[13px] break-words text-fg-secondary', bordered(m.kind) && 'border-l-2 border-border pl-2')} data-note="">
            {m.note}
          </p>
        )}
        {m.actions.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-2">
            {m.actions.map((a) => (
              <Button
                key={a}
                size="sm"
                variant={ACTION[a].primary ? 'default' : 'outline'}
                className="pointer-coarse:min-h-11"
                aria-label={`${ACTION[a].label} ${m.name}`}
                onClick={() => onAction(a, status, isSelf)}
              >
                {ACTION[a].label}
              </Button>
            ))}
          </div>
        )}
        {m.helper && m.actions.length > 0 && <p className="mt-1.5 min-w-0 text-[13px] break-words text-fg-tertiary">{m.helper}</p>}
      </div>
    </li>
  )
}

/** Self first, then by name. */
const byRank = (self: (s: NodeUpdateStatus) => boolean) => (a: NodeUpdateStatus, b: NodeUpdateStatus) =>
  Number(self(b)) - Number(self(a)) || (a.name ?? a.peer).localeCompare(b.name ?? b.peer)

export function NodeUpdates({ status: mesh }: { status: MeshStatus }) {
  const api = useApi()
  const scope = useScope()
  const qc = useQueryClient()
  const can = useQuerySupport(['node_update_status_all'])
  const windows = useUpdateWindow((s) => s.windows)
  const ownerRefused = useUpdateWindow((s) => s.ownerRefused)
  const { begin, ack, extend, end, refuseOwner } = useUpdateWindow.getState()
  const [errors, setErrors] = useState<Record<string, string | null>>({})
  const all = useQuery({
    queryKey: UPDATE_KEY,
    enabled: can,
    retry: false,
    refetchInterval: LIST_REFETCH_MS,
    queryFn: () => api.node_update_status_all(),
  })
  const refresh = useCallback(() => void qc.invalidateQueries({ queryKey: UPDATE_KEY }), [qc])
  const isSelf = useCallback((s: NodeUpdateStatus) => s.peer === '' || s.peer === mesh.self_id, [mesh.self_id])

  const press = useCallback(
    async (s: NodeUpdateStatus, self: boolean) => {
      const now = Date.now()
      setErrors((e) => ({ ...e, [s.peer]: null }))
      // The node this device is connected to takes the device's socket down with it: say so to the disconnect surfaces.
      begin(s.peer, s.current_version ?? null, s.latest_version ?? null, now + windowMs(), { name: s.name, engine: self ? scope.id : null, now })
      try {
        const r = await (self ? api : forEngine(api, s.peer, mesh.self_id)).update_apply()
        if (r.status === 'up_to_date' || !r.restarting) end(s.peer)
        else ack(s.peer, r.to)
      } catch (e) {
        if (isTransportError(e)) ack(s.peer)
        // Offline / no answer within the forward's 30 s: it may be installing, or gone. The window decides.
        else if (isEngineCallError(e, 'offline')) return
        else {
          end(s.peer)
          if (isOwnerRefusal(e)) refuseOwner()
          else if (isEngineCallError(e, 'notForwardable')) setErrors((x) => ({ ...x, [s.peer]: "This engine can't update other nodes. Update it from the node itself." }))
          else setErrors((x) => ({ ...x, [s.peer]: e instanceof Error ? e.message : String(e) }))
        }
      } finally {
        refresh()
      }
    },
    [api, ack, begin, end, mesh.self_id, refresh, refuseOwner, scope.id],
  )

  const act = useCallback(
    (a: RowAction, s: NodeUpdateStatus, self: boolean) => {
      if (a === 'wait') extend(s.peer, Date.now() + windowMs())
      else void press(s, self)
    },
    [extend, press],
  )

  const rows = all.data

  if (!can) return null
  if (all.isError) {
    return (
      <Section title="Updates">
        <p className="py-3 text-[13px] text-fg-tertiary">Could not read the nodes' versions: {all.error instanceof Error ? all.error.message : String(all.error)}</p>
      </Section>
    )
  }
  if (!rows || rows.length === 0) return null
  const statsOf = new Map(mesh.stats.map((st) => [st.id, st]))
  const selfIos = isIos() && scope.id === LOCAL
  const anyAction = rows.some((r) => r.can_update && (r.state === 'available' || r.state === 'applied'))
  return (
    <Section title="Updates">
      {ownerRefused && anyAction && <p className="pb-2 text-[13px] text-fg-secondary">{OWNER_ONLY}</p>}
      <ul data-node-updates="" className="min-w-0">
        {[...rows].sort(byRank(isSelf)).map((r) => {
          const self = isSelf(r)
          const st = statsOf.get(r.peer || mesh.self_id)
          return (
            <NodeUpdateRow
              key={r.peer || 'self'}
              status={r}
              os={st?.os_name || st?.os || undefined}
              isSelf={self}
              ios={(self && selfIos) || isIosNode(st?.os) || isIosNode(st?.os_name)}
              win={windows[r.peer]}
              owner={!ownerRefused}
              startError={errors[r.peer] ?? null}
              onAction={act}
            />
          )
        })}
      </ul>
    </Section>
  )
}
