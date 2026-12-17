// Settings › Compute › Updates: one row per node of the mesh (this engine and every peer, from
// `node_update_status_all`), each with its version, how it updates in plain words and one action, against the mesh's
// latest release. The one engine verb is `update_apply`: it installs the staged or latest release and, on a managed
// daemon, restarts the node. For another node it runs through the mesh (`engine_call`, via `forEngine`). Pressing it
// opens an update window (`store/update-window`): the node is expected to go away and come back, so a node that stops
// answering is "Restarting", not an error, and the device's own disconnect surfaces stay quiet when it is the node this
// device talks to. This device's own desktop app updates through its in-app updater (`check_update` / `install_update`).

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, Copy, Download, Loader2 } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useState } from 'react'
import { Chip, Empty, OsGlyph, Section, errorText } from '@/components/settings/shared'
import {
  OWNER_ONLY,
  type RowAction,
  type RowInput,
  type RowModel,
  STEPS,
  STEP_LABEL,
  type Step,
  compareVersions,
  deriveRow,
  howItUpdates,
  isIosNode,
  newestVersion,
  pullCommand,
  vee,
} from '@/components/settings/node-update'
import type { TabProps } from '@/components/settings/types'
import { useMesh } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { forEngine, isEngineCallError } from '@/lib/engine-call'
import { type NodeStage, UNKNOWN_STAGE, readNodeStageOrKeep } from '@/lib/node-stage'
import { notify as toast } from '@/lib/notify'
import { isIos } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { checkUpdate, installUpdate, isTauri } from '@/lib/tauri'
import { useUpdate } from '@/lib/update'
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
const bordered = (k: RowModel['kind']): boolean => k === 'failed' || k === 'timeout'

/** The table's columns; below 600 px of pane width (`@container/settings`) the version and "How it updates" fold under the name. */
const GRID = 'grid grid-cols-[2rem_minmax(0,1fr)_5.5rem_minmax(0,13rem)_minmax(0,9.5rem)] items-center gap-x-3 @max-[600px]/settings:grid-cols-[2rem_minmax(0,1fr)_auto]'

/** This device's own desktop app, which updates itself (Settings › General › App runs the same two calls). */
function AppUpdater({ latest, behind }: { latest: string | null; behind: boolean }) {
  const pending = useUpdate((s) => s.pending)
  const checkState = useUpdate((s) => s.checkState)
  const [busy, setBusy] = useState(false)
  const run = async (step: () => Promise<unknown>) => {
    setBusy(true)
    try {
      await step()
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setBusy(false)
    }
  }
  if (pending) {
    return (
      <Button size="sm" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => void run(installUpdate)}>
        Install {vee(pending)} and restart
      </Button>
    )
  }
  if (checkState.phase !== 'idle') {
    return (
      <Button size="sm" variant="outline" disabled>
        <Loader2 className="animate-spin" />
        {checkState.phase === 'downloading' ? 'Downloading…' : 'Checking…'}
      </Button>
    )
  }
  if (!behind) return <Chip tone="ok">Up to date</Chip>
  return (
    <Button
      size="sm"
      className="pointer-coarse:min-h-11"
      disabled={busy}
      onClick={() =>
        void run(async () => {
          const version = await checkUpdate()
          useUpdate.setState({ pending: version, checkState: { phase: 'idle' } })
          if (!version) toast.message('Up to date')
        })
      }
    >
      {busy ? <Loader2 className="animate-spin" /> : <Download aria-hidden="true" />}
      Update to {vee(latest)}
    </Button>
  )
}

function NodeUpdateRow({
  status,
  os,
  isSelf,
  ios,
  win,
  owner,
  latest,
  appHere,
  startError,
  onAction,
}: {
  status: NodeUpdateStatus
  os: string | undefined
  isSelf: boolean
  ios: boolean
  win: UpdateWindow | undefined
  owner: boolean
  /** The mesh's latest release. */
  latest: string | null
  /** This row is this device's own desktop app (its updater runs here). */
  appHere: boolean
  startError: string | null
  onAction: (action: RowAction, status: NodeUpdateStatus, isSelf: boolean) => void
}) {
  const { m, shown } = useWindowRow({ status, os, isSelf, ios, win, owner, startError, latest })
  const how = howItUpdates(shown, { isSelf, ios: ios || isIosNode(os) })
  const kind = shown.install_kind ? INSTALL[shown.install_kind] : (os ?? null)
  const newest = newestVersion([shown.latest_version, latest])
  const behind = !!newest && !!shown.current_version && compareVersions(newest, shown.current_version) > 0
  const summary = m.live ? [`${m.name}: ${m.chip?.text ?? ''}`, m.step ? `${STEP_LABEL[m.step]}, step ${STEPS.indexOf(m.step) + 1} of ${STEPS.length}` : ''].filter(Boolean).join(', ') : ''
  const working = m.kind === 'updating' || m.kind === 'restarting'
  const offline = m.kind === 'offline'
  // Blocked, offline and store rows: the How column already says it (the engine's own words are its tooltip).
  const note = m.note && m.kind !== 'blocked' && m.kind !== 'offline' && m.kind !== 'store' ? m.note : null

  let action: ReactNode = null
  if (m.actions.length > 0) {
    action = m.actions.map((a) => (
      <Button
        key={a}
        size="sm"
        variant={ACTION[a].primary ? 'default' : 'outline'}
        className="pointer-coarse:min-h-11"
        aria-label={`${ACTION[a].label} ${m.name}`}
        title={m.helper ?? undefined}
        onClick={() => onAction(a, status, isSelf)}
      >
        {a === 'update' && newest ? `Update to ${vee(newest)}` : ACTION[a].label}
      </Button>
    ))
  } else if (!m.live && how.kind === 'app-here' && appHere) {
    action = <AppUpdater latest={newest} behind={behind} />
  } else if (!m.live && how.kind === 'container' && behind && newest) {
    const cmd = pullCommand(newest)
    action = (
      <Button
        size="sm"
        variant="outline"
        aria-label={`Copy pull command for ${m.name}`}
        title={`${cmd}\nThen recreate the container from the new image.`}
        onClick={() => void navigator.clipboard.writeText(cmd).then(() => toast.message('Copied: pull the image, then recreate the container'))}
      >
        <Copy aria-hidden="true" />
        Copy pull command
      </Button>
    )
  } else if (!m.live && how.kind === 'app-there' && behind) {
    action = <Chip tone="warn">Update on {m.name}</Chip>
  } else if (m.chip && !offline) {
    action = <Chip tone={m.chip.tone}>{m.chip.text}</Chip>
  }

  return (
    <li data-node-update={status.peer || 'self'} data-kind={m.kind} className={cn('min-w-0 border-t border-border-subtle px-3.5 py-2.5 first:border-t-0', offline && 'opacity-60')}>
      <div className={cn(GRID, 'gap-y-0.5')}>
        <div className="@max-[600px]/settings:row-span-2 @max-[600px]/settings:self-start">
          <OsGlyph os={ios ? 'ios' : os} />
        </div>
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-1.5 overflow-hidden">
            <span className="min-w-0 truncate text-sm font-medium" title={m.name}>
              {m.name}
            </span>
            <span className="flex shrink-0 items-center gap-1.5">
              {isSelf && <Chip tone="plain">this machine</Chip>}
              {offline && <Chip tone="plain">offline</Chip>}
            </span>
          </div>
          <div className="truncate text-xs text-fg-tertiary">
            {kind ?? '—'}
            <span className="hidden font-mono @max-[600px]/settings:inline"> · {m.version ?? '—'}</span>
          </div>
        </div>
        <span data-node-version="" className="min-w-0 truncate font-mono text-xs tabular-nums @max-[600px]/settings:hidden" title={m.version ?? undefined}>
          {m.version ?? '—'}
        </span>
        <span data-how={how.kind} className="min-w-0 truncate text-xs text-fg-secondary @max-[600px]/settings:col-start-2 @max-[600px]/settings:row-start-2" title={how.detail ?? how.text}>
          {how.text}
        </span>
        <div className="flex min-w-0 flex-wrap items-center justify-end gap-1.5 @max-[600px]/settings:col-start-3 @max-[600px]/settings:row-span-2 @max-[600px]/settings:row-start-1">{action}</div>
      </div>
      <div role="status" aria-live="polite" className="sr-only">
        {summary}
      </div>
      {(m.step || note) && (
        <div className="flex min-w-0 flex-col gap-1.5 pt-1.5 pl-11 @max-[600px]/settings:pl-0">
          {m.step && <Stepper step={m.step} finished={m.kind === 'rejoined'} active={working} />}
          {note && (
            <p className={cn('min-w-0 text-[13px] break-words text-fg-secondary', bordered(m.kind) && 'border-l-2 border-border pl-2')} data-note="">
              {note}
            </p>
          )}
        </div>
      )}
    </li>
  )
}

/** Self first, then by name. */
const byRank = (self: (s: NodeUpdateStatus) => boolean) => (a: NodeUpdateStatus, b: NodeUpdateStatus) =>
  Number(self(b)) - Number(self(a)) || (a.name ?? a.peer).localeCompare(b.name ?? b.peer)

/** Settings › Compute › Updates. `desktopApp`: this device is the desktop app whose updater runs here (fixtures set it). */
export function UpdatesTab({ desktopApp = isTauri() }: Partial<TabProps> & { desktopApp?: boolean }) {
  const mesh = useMesh()
  if (mesh.isPending) return <Empty>Loading…</Empty>
  if (mesh.isError) return <Empty>{mesh.error.message}</Empty>
  return <NodeUpdates status={mesh.data} desktopApp={desktopApp} />
}

/**
 * Every node's version, how it updates and its one action, against the mesh's latest release (the newest any node's
 * updater has seen), so a mesh that is behind is not green just because its nodes agree with each other.
 */
export function NodeUpdates({ status: mesh, desktopApp = isTauri() }: { status: MeshStatus; desktopApp?: boolean }) {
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

  if (!can) return <Empty>This engine can't list the nodes' versions; update it first.</Empty>
  if (all.isError) {
    return (
      <Section title="Updates">
        <p className="py-3 text-[13px] text-fg-tertiary">Could not read the nodes' versions: {all.error instanceof Error ? all.error.message : String(all.error)}</p>
      </Section>
    )
  }
  if (!rows) return <Empty>Loading…</Empty>
  if (rows.length === 0) return <Empty>No nodes to update.</Empty>
  const statsOf = new Map(mesh.stats.map((st) => [st.id, st]))
  const selfIos = isIos() && scope.id === LOCAL
  const latest = newestVersion(rows.map((r) => r.latest_version))
  const now = Date.now()
  const inputs = [...rows].sort(byRank(isSelf)).map((r) => {
    const self = isSelf(r)
    const st = statsOf.get(r.peer || mesh.self_id)
    const os = st?.os_name || st?.os || undefined
    const ios = (self && selfIos) || isIosNode(st?.os) || isIosNode(st?.os_name)
    const model = deriveRow({ status: r, os, isSelf: self, ios, win: windows[r.peer], owner: !ownerRefused, startError: errors[r.peer] ?? null, latest, now })
    return { r, self, os, ios, canUpdate: model.actions.includes('update') }
  })
  // "Update all that can": the rows whose own button is Update; peers together, then this node (it takes this
  // device's connection down with it).
  const updatable = inputs.filter((x) => x.canUpdate)
  const updateAll = async () => {
    await Promise.all(updatable.filter((x) => !x.self).map((x) => press(x.r, false)))
    const own = updatable.find((x) => x.self)
    if (own) await press(own.r, true)
  }
  const anyAction = rows.some((r) => r.can_update && (r.state === 'available' || r.state === 'applied'))
  return (
    <Section
      title="Updates"
      actions={
        updatable.length > 1 ? (
          <Button size="sm" className="pointer-coarse:min-h-11" aria-label="Update all that can" onClick={() => void updateAll()}>
            Update all that can ({updatable.length})
          </Button>
        ) : undefined
      }
    >
      <p data-latest-release="" className="-mt-1 pb-3 text-[13px] text-fg-secondary">
        {latest ? (
          <>
            Latest release: <span className="font-mono text-foreground">{vee(latest)}</span>
          </>
        ) : (
          'Latest release: not known yet (no node has checked).'
        )}
      </p>
      {ownerRefused && anyAction && <p className="pb-2 text-[13px] text-fg-secondary">{OWNER_ONLY}</p>}
      <div className="min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1">
        <div aria-hidden="true" className={cn(GRID, 'px-3.5 pt-2 pb-1.5 text-[11px] tracking-wide text-fg-tertiary uppercase @max-[600px]/settings:hidden')}>
          <span />
          <span>Node</span>
          <span>Version</span>
          <span>How it updates</span>
          <span />
        </div>
        <ul data-node-updates="" className="min-w-0 border-t border-border-subtle @max-[600px]/settings:border-t-0">
          {inputs.map(({ r, self, os, ios }) => (
            <NodeUpdateRow
              key={r.peer || 'self'}
              status={r}
              os={os}
              isSelf={self}
              ios={ios}
              win={windows[r.peer]}
              owner={!ownerRefused}
              latest={latest}
              appHere={self && desktopApp && scope.id === LOCAL}
              startError={errors[r.peer] ?? null}
              onAction={act}
            />
          ))}
        </ul>
      </div>
      <p className="pt-2 text-xs text-fg-tertiary">“Up to date” is measured against the latest release, not against the other nodes.</p>
    </Section>
  )
}
