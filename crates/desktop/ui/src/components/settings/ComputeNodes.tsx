// Settings › Compute › Nodes: every machine of the mesh as one summary row on a fixed grid (icon, name and status pills,
// one muted capability line, role, reachability, chevron) that never wraps. A row opens in place: hub preference and
// machine class, hardware and harness chips, then one actions bar (View desktop, Open terminal, Make hub now, View logs,
// the Agents can message switch and ⋯ for Rename / Unpair). A history copy to a peer lives in that peer's row as an alert
// strip. Below ~600 px of pane width the role and reachability columns fold under the name.

import { useQuery } from '@tanstack/react-query'
import { AlertTriangle, ChevronDown, Cpu, Crown, FileText, Loader2, Monitor, MoreHorizontal, RefreshCw, Terminal } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { CLASS } from '@/components/chat/NewChatPane'
import { Terminal as ShellView } from '@/components/chat/TerminalViewer'
import { dispatchTerminalOpen } from '@/components/cloud/CloudNodesSettings'
import { NodeDesktopPanel } from '@/components/cloud/NodeDesktop'
import type { CloudNode, NodeDesktop, TerminalOpen } from '@/components/cloud/types'
import { TOPOLOGY_REFETCH_MS } from '@/components/settings/MeshTopology'
import { VaultWarning } from '@/components/settings/PairDialog'
import { Chip, Empty, OsGlyph, RenameInput, Section, errorText, useAction } from '@/components/settings/shared'
import type { TabProps } from '@/components/settings/types'
import { UnpairDialog, nameOfIn } from '@/components/settings/UnpairDialog'
import { age } from '@/components/tasks/helpers'
import { keys, useMesh } from '@/components/tasks/queries'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Switch } from '@/components/ui/switch'
import { VmDesktop } from '@/components/vm/VmDesktop'
import { WindowViewer } from '@/components/window/WindowViewer'
import type { DesktopStatus } from '@/components/window/wire'
import { useIsMobile } from '@/hooks/use-mobile'
import { notify as toast } from '@/lib/notify'
import {
  BOOTSTRAPPING_HINT,
  bootstrappingLabel,
  isPeerBootstrapping,
  peerSyncBadge,
  snapshotFillPercent,
  snapshotLine,
  snapshotPercent,
  upgradeRequired,
  usePeerSync,
} from '@/lib/peer-sync'
import { canPopout, openPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { EngineClass, EngineStats, HubPref, MeshStatus, Peer } from '@/rpc/bindings/method.nodes.output'
import type { SandboxInfo } from '@/rpc/bindings/method.sandbox.output'
import type { PeerSync } from '@/rpc/bindings/method.sessionsync.receiver'
import { useQuerySupport, useSupported } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'

const HUB_PREFS: readonly [HubPref, string][] = [
  ['prefer', 'Prefer'],
  ['eligible', 'Eligible'],
  ['never', 'Never'],
]
const HUB_LABEL: Record<HubPref, string> = { prefer: 'Prefer', eligible: 'Eligible', never: 'Never' }
type ClassChoice = 'auto' | EngineClass
const CLASS_OPTIONS: readonly [ClassChoice, string][] = [
  ['auto', 'Auto'],
  ['server', 'Server'],
  ['desktop', 'Desktop'],
  ['laptop', 'Laptop'],
  ['container', 'Container'],
  ['vm', 'VM'],
]
export const OFFLINE_TIP = 'Machine is offline'
export const UPGRADE_TIP = 'Engine update required'
/** Lines `View logs` asks `engine_logs` for. */
const LOG_TAIL = 400

// Below 600 px of pane width (`@max-[600px]/settings`, the `@container/settings` of the Settings page) the role and
// reachability columns fold under the name. Tailwind finds classes in the source text, so each variant is written out.

/** 183 §6.7 path chip: `LAN 2 ms`, `Relay 41 ms`, `offline 3h`, or `Syncing mesh history…` while bootstrapping; `online` from an engine too old to name its path.
 * A snapshot state (`peerSyncBadge`) wins over bootstrapping: `Copying history… 62%`, `Snapshot failed`, `Upgrade required` (dot `bad`).
 */
export function pathChip(
  p: Pick<Peer, 'reachable' | 'path' | 'rtt_ms' | 'last_seen_ms'>,
  now = Date.now(),
  sync?: PeerSync,
): { text: string; dot: 'lan' | 'relay' | 'sync' | 'bad' | 'off' } {
  if (!p.reachable) return { text: p.last_seen_ms > 0 ? `offline ${age(p.last_seen_ms, now)}` : 'offline', dot: 'off' }
  const badge = peerSyncBadge(sync)
  if (badge) return { text: badge.text, dot: badge.tone === 'bad' ? 'bad' : 'sync' }
  if (isPeerBootstrapping(sync)) return { text: bootstrappingLabel(sync), dot: 'sync' }
  const rtt = p.rtt_ms !== null ? ` ${p.rtt_ms} ms` : ''
  if (p.path === 'relay') return { text: `Relay${rtt}`, dot: 'relay' }
  return { text: p.path === 'lan' ? `LAN${rtt}` : 'online', dot: 'lan' }
}

const DOT = {
  lan: 'bg-success',
  relay: 'bg-warning',
  sync: 'bg-warning animate-pulse motion-reduce:animate-none',
  bad: 'bg-danger',
  off: 'ring-1 ring-fg-tertiary ring-inset',
} as const

function PathChip({ peer, sync }: { peer: Peer; sync?: PeerSync }) {
  const c = pathChip(peer, undefined, sync)
  const title = c.dot === 'sync' ? BOOTSTRAPPING_HINT : c.dot === 'bad' ? (upgradeRequired(sync) ?? undefined) : undefined
  return (
    <Chip tone={c.dot === 'sync' ? 'warn' : c.dot === 'bad' ? 'bad' : 'plain'} title={title}>
      <span className={cn('size-1.5 shrink-0 rounded-full', DOT[c.dot])} aria-hidden="true" />
      <span className="whitespace-nowrap">{c.text}</span>
    </Chip>
  )
}

/** `GPU · metal`, `GPU`, or `null`, from the machine's replicated stats. */
export function gpuLabel(st: EngineStats | undefined): string | null {
  if (!st) return null
  return st.accelerator && st.accelerator !== 'cpu' ? `GPU · ${st.accelerator}` : st.gpu ? 'GPU' : null
}

/** The row's one muted line: `macOS · laptop · aarch64 · GPU · metal · 6 harnesses`; `''` before the first stats row. */
export function summaryOf(st: EngineStats | undefined): string {
  if (!st) return ''
  const n = st.harnesses.length
  return [st.os_name, CLASS[st.class], st.arch, gpuLabel(st), n > 0 && `${n} ${n === 1 ? 'harness' : 'harnesses'}`].filter(Boolean).join(' · ')
}

/** `Laptop`, or `Auto (laptop)` while unpinned. */
const classText = (choice: ClassChoice, st: EngineStats | undefined): string =>
  choice === 'auto' ? (st?.class ? `Auto (${CLASS[st.class]})` : 'Auto') : (CLASS_OPTIONS.find(([c]) => c === choice)?.[1] ?? choice)

/**
 * A history copy to a peer, as an alert strip in that peer's row: the engine's upgrade text, the running copy's bar and
 * numbers, or where a failed one stopped (the engine retries it by itself with a growing backoff; there is no retry call).
 * A running copy to an unreachable peer is stale and shows nothing; a finished one is a quiet line in the open row.
 */
function SnapshotAlert({ peer, sync, from }: { peer: Peer; sync?: PeerSync; from: string }) {
  const upgrade = upgradeRequired(sync)
  if (upgrade) {
    return (
      <p data-upgrade-required={peer.id} className="min-w-0 rounded-md border border-danger-border/40 bg-danger-bg px-2.5 py-1.5 text-xs break-words text-fg-secondary">
        {upgrade}
      </p>
    )
  }
  const state = sync?.snapshot?.state
  if (!state || state === 'done' || (state === 'running' && !peer.reachable)) return null
  const line = snapshotLine(sync, Date.now())
  if (!line) return null
  const failed = state === 'failed'
  const pct = failed ? snapshotFillPercent(sync) : snapshotPercent(sync)
  const title = failed ? 'History copy stopped' : 'Copying history'
  return (
    <div
      data-snapshot={peer.id}
      data-snapshot-state={state}
      role={failed ? 'alert' : undefined}
      title={`${title}: ${from} → ${peer.name}`}
      className={cn(
        'flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 rounded-md border px-2.5 py-1.5 text-xs',
        failed ? 'border-danger-border/40 bg-danger-bg' : 'border-warning-border/40 bg-warning-bg',
      )}
    >
      <span className="shrink-0 font-medium text-foreground">{title}</span>
      <div
        role="progressbar"
        aria-label={pct === null ? `Snapshot copy to ${peer.name} (total unknown)` : `Snapshot copy to ${peer.name}`}
        aria-valuemin={pct === null ? undefined : 0}
        aria-valuemax={pct === null ? undefined : 100}
        aria-valuenow={pct ?? undefined}
        className="h-1.5 w-20 shrink-0 overflow-hidden rounded-full bg-layer-3"
      >
        <div
          className={cn(
            'h-full rounded-full',
            failed ? 'bg-danger' : 'bg-warning',
            pct === null ? 'w-1/3 animate-indeterminate motion-reduce:w-full motion-reduce:animate-none motion-reduce:opacity-40' : 'transition-[width] motion-reduce:transition-none',
          )}
          style={pct === null ? undefined : { width: `${pct}%` }}
        />
      </div>
      {/* The title already says it stopped: the counts and when it started, then the last ack. */}
      <span className="min-w-0 font-mono text-[11.5px] break-words text-fg-secondary tabular-nums">{failed ? line.left.replace(/^Stopped at /, '') : line.left}</span>
      {line.right && <span className="min-w-0 break-words text-fg-tertiary tabular-nums">{line.right}</span>}
      {failed && <span className="min-w-0 text-fg-tertiary">· retries by itself</span>}
    </div>
  )
}

/** A labelled cell of the open row's form. */
function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="text-[11px] tracking-wide text-fg-tertiary uppercase">{label}</div>
      {children}
    </div>
  )
}

function Chips({ items, empty }: { items: readonly ReactNode[]; empty: string }) {
  if (items.length === 0) return <span className="text-[13px] text-fg-tertiary">{empty}</span>
  return <div className="flex min-w-0 flex-wrap gap-1.5">{items}</div>
}

/** A control that may be disabled, with its reason as the tooltip: a disabled button fires no pointer events, its wrapper does. */
function Tip({ tip, children }: { tip?: string; children: ReactNode }) {
  return tip ? (
    <span title={tip} className="inline-flex">
      {children}
    </span>
  ) : (
    <>{children}</>
  )
}

type DesktopEntryState =
  | { kind: 'rfb-cloud'; cloud: CloudNode }
  | { kind: 'rfb-vm'; vm: SandboxInfo }
  | { kind: 'native'; status: DesktopStatus | null }
  | { kind: 'unavailable'; reason: string; canPromptPermission: boolean }

/** One node as the list shows it: this machine or a peer, with every value its row and its open form need. */
type NodeView = {
  id: string
  name: string
  isSelf: boolean
  peer: Peer | null
  reachable: boolean
  isHub: boolean
  stats: EngineStats | undefined
  hubPref: HubPref
  classChoice: ClassChoice
  hubDisabled: boolean
  hubTip: string
  classDisabled: boolean
  classTip: string
  /** Peers only: whether agents here may message it (`mesh_set_messaging`). */
  messaging: boolean
  desktop: DesktopEntryState
}

/** Which rows start open: the named node ids, or every row. */
type DefaultOpen = readonly string[] | 'all'

/** Settings › Compute › Nodes. `focus` (a node id or name, e.g. from the Mesh topology) opens that node's row; `defaultOpen` (fixtures, tests) opens rows on the first frame. */
export function NodesTab({ focus, defaultOpen }: TabProps & { defaultOpen?: DefaultOpen }) {
  const open = useConnection((c) => c.state === 'open')
  const status = useMesh({ refetchInterval: open ? TOPOLOGY_REFETCH_MS : false })
  const [unpair, setUnpair] = useState<Peer | null>(null)
  if (status.isPending) return <Empty>Loading…</Empty>
  if (status.isError) return <Empty>{status.error.message}</Empty>
  const s = status.data
  return (
    <>
      <NodeList s={s} focus={focus} defaultOpen={defaultOpen} onUnpair={setUnpair} />
      {unpair && <UnpairDialog id={unpair.id} name={unpair.name} nameOf={nameOfIn(s)} onClose={() => setUnpair(null)} />}
    </>
  )
}

/**
 * Every machine in this mesh (self + peers): per-node hub eligibility, machine class override, "Make hub now",
 * desktop, terminal, logs, messaging, rename and unpair; machines added by an unpaired one wait in quarantine rows.
 */
function NodeList({ s, focus, defaultOpen, onUnpair }: { s: MeshStatus; focus?: string | null; defaultOpen?: DefaultOpen; onUnpair: (p: Peer) => void }) {
  const api = useApi()
  const { byPeer } = usePeerSync()
  const canSetHub = useSupported({ methods: ['mesh_set_hub'] })
  const canSetClass = useSupported({ methods: ['mesh_set_class'] })
  const canForceHub = useSupported({ methods: ['mesh_force_hub'] })
  const canForward = useSupported({ methods: ['engine_call'] })
  const canLogs = useSupported({ methods: ['engine_logs'] })
  const canForwardHub = canSetHub && canForward
  const canForwardClass = canSetClass && canForward

  const focusId = focus ? (focus === s.self_id || focus === s.self_name ? s.self_id : (s.peers.find((p) => p.id === focus || p.name === focus)?.id ?? null)) : null
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(
    () => new Set([...(defaultOpen === 'all' ? [s.self_id, ...s.peers.map((p) => p.id)] : (defaultOpen ?? [])), ...(focusId ? [focusId] : [])]),
  )
  useEffect(() => {
    if (!focusId) return
    setExpanded((prev) => (prev.has(focusId) ? prev : new Set(prev).add(focusId)))
    const row = [...document.querySelectorAll<HTMLElement>('[data-mesh-node]')].find((el) => el.dataset.meshNode === focusId)
    row?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' })
  }, [focusId])
  const toggle = useCallback((id: string) => {
    setExpanded((prev) => {
      const next = new Set(prev)
      if (!next.delete(id)) next.add(id)
      return next
    })
  }, [])

  const [renaming, setRenaming] = useState<string | null>(null)
  const [pendingHub, setPendingHub] = useState<Record<string, HubPref>>({})
  const [pendingClass, setPendingClass] = useState<Record<string, ClassChoice>>({})
  const [forcingId, setForcingId] = useState<string | null>(null)

  const rename = useAction((v: { id: string; name: string }) => api.mesh_rename(v.id, v.name), { keys: [keys.mesh] })
  const messaging = useAction((v: { id: string; on: boolean }) => api.mesh_set_messaging(v.id, v.on), { keys: [keys.mesh] })
  const confirm = useAction((v: { id: string; keep: boolean }) => api.mesh_confirm_peer(v.id, v.keep), { keys: [keys.mesh] })

  const setNodeHub = useAction(
    async ({ id, pref, isSelf }: { id: string; pref: HubPref; isSelf: boolean }) => {
      setPendingHub((prev) => ({ ...prev, [id]: pref }))
      try {
        if (isSelf) await api.mesh_set_hub(pref)
        else await api.engine_call(id, 'mesh_set_hub', { pref })
      } finally {
        setPendingHub((prev) => {
          const next = { ...prev }
          delete next[id]
          return next
        })
      }
    },
    { keys: [keys.mesh] },
  )

  const setNodeClass = useAction(
    async ({ id, choice, isSelf }: { id: string; choice: ClassChoice; isSelf: boolean }) => {
      setPendingClass((prev) => ({ ...prev, [id]: choice }))
      const cls: EngineClass | null = choice === 'auto' ? null : choice
      try {
        if (isSelf) await api.mesh_set_class(cls)
        else await api.engine_call(id, 'mesh_set_class', { class: cls })
      } finally {
        setPendingClass((prev) => {
          const next = { ...prev }
          delete next[id]
          return next
        })
      }
    },
    { keys: [keys.mesh] },
  )

  const forceHub = useAction(
    async ({ id, name }: { id: string; name: string }) => {
      setForcingId(id)
      try {
        await api.mesh_force_hub(id)
        toast.success(`${name} is taking over as hub`)
      } finally {
        setForcingId((cur) => (cur === id ? null : cur))
      }
    },
    { keys: [keys.mesh] },
  )

  const [keeping, setKeeping] = useState<MeshStatus['quarantined'][number] | null>(null)
  const [terminalPending, setTerminalPending] = useState<ReadonlySet<string>>(() => new Set())
  const [terminalErrors, setTerminalErrors] = useState<Record<string, string>>({})
  const [terminalSheet, setTerminalSheet] = useState<(TerminalOpen & { name: string }) | null>(null)
  const [desktopPending, setDesktopPending] = useState<ReadonlySet<string>>(() => new Set())
  const [desktopErrors, setDesktopErrors] = useState<Record<string, string>>({})
  const [desktopStatusById, setDesktopStatusById] = useState<Record<string, DesktopStatus>>({})
  const [nativeDesktopSheet, setNativeDesktopSheet] = useState<{
    windowId: string
    name: string
    engine?: string
    interactive: boolean
  } | null>(null)
  const [cloudDesktopPanel, setCloudDesktopPanel] = useState<{ name: string; access: NodeDesktop } | null>(null)
  const [vmDesktopSheet, setVmDesktopSheet] = useState<string | null>(null)
  const [logsOf, setLogsOf] = useState<{ id: string; name: string; isSelf: boolean } | null>(null)

  const isMobile = useIsMobile()
  const canDesktopStatus = useSupported({ methods: ['desktop_status'] })
  const canCloudList = useQuerySupport(['cloud_list'])
  const canSandboxList = useQuerySupport(['sandboxes_list'])

  const apiAny = api as unknown as {
    desktop_status?: (engine: string | null, promptPermission: boolean) => Promise<DesktopStatus>
    cloud_list?: () => Promise<{ nodes: CloudNode[] }>
    cloud_desktop?: (name: string) => Promise<NodeDesktop>
    sandboxes_list?: () => Promise<SandboxInfo[]>
  }

  const cloudNodes = useQuery({
    queryKey: ['mesh', 'cloud-nodes-desktop'],
    queryFn: () => apiAny.cloud_list!(),
    enabled: canCloudList && typeof apiAny.cloud_list === 'function',
    staleTime: 30_000,
  })
  const sandboxes = useQuery({
    queryKey: ['mesh', 'sandboxes-desktop'],
    queryFn: () => apiAny.sandboxes_list!(),
    enabled: canSandboxList && typeof apiAny.sandboxes_list === 'function',
    staleTime: 30_000,
  })

  const cloudByPeer = useMemo(() => {
    const map = new Map<string, CloudNode>()
    for (const node of cloudNodes.data?.nodes ?? []) {
      if (node.peer_id && node.desktop) map.set(node.peer_id, node)
    }
    return map
  }, [cloudNodes.data])

  const vmByPeer = useMemo(() => {
    const map = new Map<string, SandboxInfo>()
    for (const vm of sandboxes.data ?? []) {
      if (vm.engine && vm.backend === 'vm' && vm.vm?.desktop?.enabled) map.set(vm.engine, vm)
    }
    return map
  }, [sandboxes.data])

  const statsById = useMemo(() => new Map(s.stats.map((st) => [st.id, st])), [s.stats])
  const selfStats = statsById.get(s.self_id)

  // Probe `desktop_status(engine, false)` for reachable native mesh nodes reporting `display=true`
  // so missing OS capture permissions show the reason instead of the View desktop button.
  const desktopProbeKey = useMemo(() => {
    const ids: string[] = []
    if (selfStats?.display) ids.push(s.self_id)
    for (const p of s.peers) {
      if (!p.reachable) continue
      if (cloudByPeer.has(p.id) || vmByPeer.has(p.id)) continue
      if (statsById.get(p.id)?.display) ids.push(p.id)
    }
    return ids.join(',')
  }, [s.self_id, s.peers, selfStats?.display, statsById, cloudByPeer, vmByPeer])

  useEffect(() => {
    if (!canDesktopStatus || typeof apiAny.desktop_status !== 'function' || !desktopProbeKey) return
    let cancelled = false
    const ids = desktopProbeKey.split(',').filter(Boolean)
    for (const id of ids) {
      const target = id === s.self_id ? null : id
      void apiAny
        .desktop_status(target, false)
        .then((st) => {
          if (!cancelled && st) {
            setDesktopStatusById((prev) => ({ ...prev, [id]: st }))
          }
        })
        .catch(() => undefined)
    }
    return () => {
      cancelled = true
    }
  }, [canDesktopStatus, apiAny, desktopProbeKey, s.self_id])

  const selfHubPref: HubPref = pendingHub[s.self_id] ?? s.self_hub_pref ?? selfStats?.hub_pref ?? 'eligible'
  const peerHubPrefOf = useCallback((p: Peer): HubPref => pendingHub[p.id] ?? statsById.get(p.id)?.hub_pref ?? p.hub_pref ?? 'eligible', [pendingHub, statsById])

  const preferNames = useMemo(() => {
    const names: string[] = []
    if (selfHubPref === 'prefer') names.push(s.self_name)
    for (const p of s.peers) if (peerHubPrefOf(p) === 'prefer') names.push(p.name)
    return names
  }, [s.peers, s.self_name, selfHubPref, peerHubPrefOf])

  const openTerminal = useCallback(
    (id: string, name: string) => {
      setTerminalPending((prev) => new Set(prev).add(id))
      setTerminalErrors((prev) => {
        if (!(id in prev)) return prev
        const next = { ...prev }
        delete next[id]
        return next
      })
      void Promise.resolve()
        .then(() => api.engine_shell(id))
        .then(
          (res) => {
            dispatchTerminalOpen(res, name, (sheet) => setTerminalSheet(sheet))
          },
          (e: unknown) => {
            setTerminalErrors((prev) => ({ ...prev, [id]: errorText(e) }))
          },
        )
        .finally(() => {
          setTerminalPending((prev) => {
            if (!prev.has(id)) return prev
            const next = new Set(prev)
            next.delete(id)
            return next
          })
        })
    },
    [api],
  )

  const desktopEntryOf = useCallback(
    (id: string, isSelf: boolean, reachable: boolean, st: EngineStats | undefined): DesktopEntryState => {
      const cloud = cloudByPeer.get(id)
      if (cloud) {
        if (!reachable && !isSelf) return { kind: 'unavailable', reason: OFFLINE_TIP, canPromptPermission: false }
        return { kind: 'rfb-cloud', cloud }
      }
      const vm = vmByPeer.get(id)
      if (vm) {
        if (vm.state.state !== 'running') {
          return { kind: 'unavailable', reason: `VM is ${vm.state.state}`, canPromptPermission: false }
        }
        return { kind: 'rfb-vm', vm }
      }
      if (!st?.display) {
        return { kind: 'unavailable', reason: 'No display', canPromptPermission: false }
      }
      if (!isSelf && !reachable) {
        return { kind: 'unavailable', reason: OFFLINE_TIP, canPromptPermission: false }
      }
      const probe = desktopStatusById[id] ?? null
      if (probe && !probe.available) {
        return {
          kind: 'unavailable',
          reason: probe.reason || (!probe.has_display ? 'No display' : 'Capture permission required'),
          canPromptPermission: probe.has_display && !probe.capture_permission,
        }
      }
      return { kind: 'native', status: probe }
    },
    [cloudByPeer, vmByPeer, desktopStatusById],
  )

  const unpend = useCallback((id: string) => {
    setDesktopPending((prev) => {
      if (!prev.has(id)) return prev
      const next = new Set(prev)
      next.delete(id)
      return next
    })
  }, [])

  const promptDesktopPermission = useCallback(
    (id: string, isSelf: boolean) => {
      if (typeof apiAny.desktop_status !== 'function') return
      setDesktopPending((prev) => new Set(prev).add(id))
      void apiAny
        .desktop_status(isSelf ? null : id, true)
        .then((st) => {
          setDesktopStatusById((prev) => ({ ...prev, [id]: st }))
          if (st.available) toast.success('Screen capture permission granted')
          else toast.message(st.reason ?? 'Grant Screen Recording permission on that node, then retry')
        })
        .catch((e: unknown) => {
          setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) }))
        })
        .finally(() => unpend(id))
    },
    [apiAny, unpend],
  )

  const openDesktop = useCallback(
    (id: string, name: string, isSelf: boolean, entry: DesktopEntryState) => {
      if (entry.kind === 'unavailable') return
      setDesktopErrors((prev) => {
        if (!(id in prev)) return prev
        const next = { ...prev }
        delete next[id]
        return next
      })
      if (entry.kind === 'rfb-cloud') {
        if (typeof apiAny.cloud_desktop !== 'function') return
        setDesktopPending((prev) => new Set(prev).add(id))
        void apiAny
          .cloud_desktop(entry.cloud.name)
          .then(
            (access) => setCloudDesktopPanel({ name: entry.cloud.name, access }),
            (e: unknown) => setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })),
          )
          .finally(() => unpend(id))
        return
      }
      if (entry.kind === 'rfb-vm') {
        if (canPopout()) {
          void openPopout({ kind: 'vm', name: entry.vm.name }).catch((e: unknown) => setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })))
        } else {
          setVmDesktopSheet(entry.vm.name)
        }
        return
      }

      // Native whole-desktop stream (macOS SCK, Windows WGC, Linux PipeWire/X11)
      const launchNative = (status: DesktopStatus | null) => {
        if (status && !status.available) {
          setDesktopStatusById((prev) => ({ ...prev, [id]: status }))
          setDesktopErrors((prev) => ({ ...prev, [id]: status.reason ?? 'Desktop viewing is unavailable on this node' }))
          return
        }
        const primary = status?.displays.find((d) => d.main)?.id ?? status?.displays[0]?.id ?? 'display-1'
        const interactive = status ? status.interactive : true
        const props = {
          windowId: primary,
          title: `${name} Desktop`,
          app: 'Desktop',
          ...(isSelf ? {} : { engine: id }),
          interactive,
        }
        if (canPopout()) {
          void openPopout({ kind: 'tile', tile: 'window', session: 'desktop', props }).catch((e: unknown) => setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })))
        } else {
          setNativeDesktopSheet({ windowId: primary, name: `${name} Desktop`, ...(isSelf ? {} : { engine: id }), interactive })
        }
      }

      if (entry.status?.available || typeof apiAny.desktop_status !== 'function') {
        launchNative(entry.status)
        return
      }
      setDesktopPending((prev) => new Set(prev).add(id))
      void apiAny
        .desktop_status(isSelf ? null : id, true)
        .then(
          (st) => {
            setDesktopStatusById((prev) => ({ ...prev, [id]: st }))
            launchNative(st)
          },
          (e: unknown) => setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })),
        )
        .finally(() => unpend(id))
    },
    [apiAny, unpend],
  )

  const views: NodeView[] = [
    {
      id: s.self_id,
      name: s.self_name,
      isSelf: true,
      peer: null,
      reachable: true,
      isHub: s.lease.holder === s.self_id,
      stats: selfStats,
      hubPref: selfHubPref,
      classChoice: pendingClass[s.self_id] ?? s.self_class_override ?? (selfStats?.class_pinned ? selfStats.class : 'auto'),
      hubDisabled: !canSetHub || s.self_id in pendingHub,
      hubTip: !canSetHub ? UPGRADE_TIP : 'Hub eligibility',
      classDisabled: !canSetClass || s.self_id in pendingClass,
      classTip: !canSetClass ? UPGRADE_TIP : 'Machine class',
      messaging: true,
      desktop: desktopEntryOf(s.self_id, true, true, selfStats),
    },
    ...s.peers.map((p): NodeView => {
      const st = statsById.get(p.id)
      return {
        id: p.id,
        name: p.name,
        isSelf: false,
        peer: p,
        reachable: p.reachable,
        isHub: s.lease.holder === p.id,
        stats: st,
        hubPref: peerHubPrefOf(p),
        classChoice: pendingClass[p.id] ?? (st?.class_pinned ? st.class : 'auto'),
        hubDisabled: !p.reachable || !canForwardHub || p.id in pendingHub,
        hubTip: !p.reachable ? OFFLINE_TIP : !canForwardHub ? UPGRADE_TIP : 'Hub eligibility',
        classDisabled: !p.reachable || !canForwardClass || p.id in pendingClass,
        classTip: !p.reachable ? OFFLINE_TIP : !canForwardClass ? UPGRADE_TIP : 'Machine class',
        messaging: messaging.isPending && messaging.variables.id === p.id ? messaging.variables.on : !s.messaging_off.includes(p.id),
        desktop: desktopEntryOf(p.id, false, p.reachable, st),
      }
    }),
  ]

  return (
    <Section title="Nodes">
      <p className="-mt-1 pb-3 text-[13px] text-fg-secondary">Every machine in this mesh. Open a row for its settings and actions.</p>
      {preferNames.length > 1 && (
        <div role="status" data-prefer-warning="" className="mb-3 flex items-start gap-2 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 text-[13px] text-warning">
          <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>
            More than one machine is set to prefer hub ({preferNames.join(', ')}). Only one machine holds the hub at a time; set extras to eligible to avoid handover churn.
          </span>
        </div>
      )}
      <ul data-node-list="" className="min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1">
        {views.map((v) => {
          const sync = v.peer ? byPeer.get(v.id) : undefined
          const busy = terminalPending.has(v.id) || desktopPending.has(v.id)
          const error = terminalErrors[v.id] ?? desktopErrors[v.id] ?? null
          const isOpen = expanded.has(v.id)
          const detailId = `node-detail-${v.id}`
          const showForce = !v.isHub && v.hubPref !== 'never'
          const forceTip = !v.reachable ? OFFLINE_TIP : !canForceHub ? UPGRADE_TIP : `Promotes ${v.name} to prefer, demotes other preferred nodes to eligible, and hands over the hub lease now`
          const terminalTip = !v.reachable ? OFFLINE_TIP : undefined
          const logsTip = !v.reachable ? OFFLINE_TIP : undefined
          const historyDone = sync?.snapshot?.state === 'done' ? snapshotLine(sync, Date.now()) : null
          return (
            <li
              key={v.id}
              data-mesh-node={v.id}
              data-expanded={isOpen ? 'true' : undefined}
              data-offline={!v.reachable ? 'true' : undefined}
              className={cn('min-w-0 border-t border-border-subtle first:border-t-0', isOpen && 'bg-layer-2/60')}
            >
              {/* The summary: a fixed grid, one line per cell, truncated; pointer users click anywhere, keyboard users the chevron. */}
              <div
                data-node-summary={v.id}
                onClick={(e) => {
                  if ((e.target as HTMLElement).closest('input,button,[role="menuitem"]')) return
                  toggle(v.id)
                }}
                className={cn(
                  'grid cursor-pointer grid-cols-[2rem_minmax(0,1fr)_8.5rem_9.5rem_2rem] items-center gap-x-3 gap-y-1 px-3.5 py-2.5 hover:bg-layer-2/40',
                  '@max-[600px]/settings:grid-cols-[2rem_minmax(0,1fr)_2rem]',
                  !v.reachable && 'opacity-60',
                )}
              >
                <div className="@max-[600px]/settings:row-span-2 @max-[600px]/settings:self-start">
                  <OsGlyph os={v.stats?.os} />
                </div>
                <div className="min-w-0">
                  <div className="flex min-w-0 items-center gap-1.5 overflow-hidden text-sm font-medium">
                    {renaming === v.id && v.peer ? (
                      <RenameInput value={v.name} label="Machine name" onSave={(name) => rename.mutate({ id: v.id, name })} onDone={() => setRenaming(null)} />
                    ) : (
                      <span className="min-w-0 truncate" title={v.name}>
                        {v.name}
                      </span>
                    )}
                    <span className="flex shrink-0 items-center gap-1.5">
                      {v.isHub && <Chip tone="plain">hub</Chip>}
                      {v.isSelf && <Chip tone="plain">this machine</Chip>}
                      {v.peer && <PathChip peer={v.peer} sync={sync} />}
                    </span>
                  </div>
                  <div data-node-summary-line="" className="truncate text-xs text-fg-tertiary" title={summaryOf(v.stats) || undefined}>
                    {summaryOf(v.stats) || '—'}
                  </div>
                </div>
                {/* Role and reachability: two columns wide, one folded line under the name when narrow. */}
                <div className="contents @max-[600px]/settings:col-start-2 @max-[600px]/settings:row-start-2 @max-[600px]/settings:flex @max-[600px]/settings:min-w-0 @max-[600px]/settings:items-center @max-[600px]/settings:gap-3 @max-[600px]/settings:overflow-hidden">
                  <div data-node-role="" className="min-w-0 text-xs @max-[600px]/settings:flex @max-[600px]/settings:gap-2">
                    <div className="truncate">Hub: {HUB_LABEL[v.hubPref]}</div>
                    <div className="truncate text-[11px] text-fg-tertiary">Class: {classText(v.classChoice, v.stats)}</div>
                  </div>
                  <div data-node-reach="" className="min-w-0 truncate text-right text-xs @max-[600px]/settings:text-left">
                    {v.isSelf ? (
                      <span className="inline-flex items-center gap-1.5">
                        <span className="size-1.5 rounded-full bg-success" aria-hidden="true" />
                        local
                      </span>
                    ) : v.messaging ? (
                      <span className="text-fg-secondary">Agents can message ✓</span>
                    ) : (
                      <span className="text-fg-tertiary">Messaging off</span>
                    )}
                  </div>
                </div>
                <div className="flex justify-center @max-[600px]/settings:col-start-3 @max-[600px]/settings:row-span-2 @max-[600px]/settings:row-start-1">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-expanded={isOpen}
                    aria-controls={detailId}
                    aria-label={`${isOpen ? 'Hide' : 'Show'} settings for ${v.name}`}
                    onClick={() => toggle(v.id)}
                  >
                    {busy ? <Loader2 className="animate-spin" /> : <ChevronDown className={cn('transition-transform motion-reduce:transition-none', isOpen && 'rotate-180')} />}
                  </Button>
                </div>
              </div>

              {v.peer && (
                <div className="min-w-0 px-3.5 pb-2.5 pl-[3.6rem] empty:hidden @max-[600px]/settings:pl-3.5">
                  <SnapshotAlert peer={v.peer} sync={sync} from={s.self_name} />
                </div>
              )}

              {isOpen && (
                <div id={detailId} data-node-detail={v.id} className="flex min-w-0 flex-col gap-3.5 px-3.5 pb-3.5 pl-[3.6rem] @max-[600px]/settings:pl-3.5">
                  <div className="grid min-w-0 grid-cols-2 gap-x-6 gap-y-3.5 @max-[600px]/settings:grid-cols-1">
                    <Field label="Hub preference">
                      <Select value={v.hubPref} disabled={v.hubDisabled} onValueChange={(x) => setNodeHub.mutate({ id: v.id, pref: x as HubPref, isSelf: v.isSelf })}>
                        <SelectTrigger size="sm" className="w-full" data-hub-select={v.id} aria-label={`Hub eligibility for ${v.name}`} disabled={v.hubDisabled} title={v.hubTip}>
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          {HUB_PREFS.map(([pref, label]) => (
                            <SelectItem key={pref} value={pref}>
                              {label}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </Field>
                    <Field label="Machine class">
                      <Select value={v.classChoice} disabled={v.classDisabled} onValueChange={(x) => setNodeClass.mutate({ id: v.id, choice: x as ClassChoice, isSelf: v.isSelf })}>
                        <SelectTrigger size="sm" className="w-full" data-class-select={v.id} aria-label={`Machine class for ${v.name}`} disabled={v.classDisabled} title={v.classTip}>
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          {CLASS_OPTIONS.map(([cls, label]) => (
                            <SelectItem key={cls} value={cls}>
                              {cls === 'auto' && v.stats?.class ? `Auto (${CLASS[v.stats.class]})` : label}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </Field>
                    <Field label="Hardware">
                      <Chips
                        empty="Not reported yet"
                        items={[
                          v.stats?.arch && (
                            <Chip key="arch" tone="plain">
                              {v.stats.arch}
                            </Chip>
                          ),
                          gpuLabel(v.stats) && (
                            <Chip key="gpu" tone="plain">
                              <Cpu className="size-3" aria-hidden="true" />
                              {gpuLabel(v.stats)}
                            </Chip>
                          ),
                        ].filter(Boolean)}
                      />
                    </Field>
                    <Field label="Harnesses">
                      <Chips
                        empty="None reported"
                        items={(v.stats?.harnesses ?? []).map((h) => (
                          <Chip key={h} tone="plain">
                            {h}
                          </Chip>
                        ))}
                      />
                    </Field>
                    {historyDone && (
                      <Field label="History">
                        <span data-snapshot={v.id} data-snapshot-state="done" className="text-[13px] text-fg-secondary tabular-nums">
                          {historyDone.left}
                        </span>
                      </Field>
                    )}
                  </div>
                  {!v.reachable && (
                    <p data-offline-note={v.id} className="text-xs text-fg-tertiary">
                      {OFFLINE_TIP}
                      {v.peer && v.peer.last_seen_ms > 0 ? ` · last seen ${age(v.peer.last_seen_ms)} ago` : ''}. Its controls come back when it does.
                    </p>
                  )}
                  {v.peer && !v.messaging && (
                    <p className="text-[13px] text-fg-tertiary">
                      agent messaging between {s.self_name} and {v.name} is off on {s.self_name}
                    </p>
                  )}
                  {/* The actions bar spans the row (not the form's indent): buttons left, the messaging switch and ⋯ right, one line; narrow, they stack. */}
                  <div
                    data-node-actions={v.id}
                    className="-ml-[2.75rem] flex min-w-0 items-center gap-3 border-t border-dashed border-border-subtle pt-3 @max-[600px]/settings:ml-0 @max-[600px]/settings:flex-col @max-[600px]/settings:items-stretch"
                  >
                    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
                      {v.desktop.kind !== 'unavailable' ? (
                        <Button
                          size="xs"
                          variant="outline"
                          data-desktop-peer={v.id}
                          aria-label={`View desktop on ${v.name}`}
                          disabled={desktopPending.has(v.id)}
                          onClick={() => openDesktop(v.id, v.name, v.isSelf, v.desktop)}
                        >
                          {desktopPending.has(v.id) ? <Loader2 className="animate-spin" /> : <Monitor aria-hidden="true" />}
                          View desktop
                        </Button>
                      ) : (
                        <span data-desktop-reason={v.id} className="inline-flex h-6 items-center gap-1.5 text-xs text-fg-tertiary" title={v.desktop.reason}>
                          <Monitor className="size-3.5" aria-hidden="true" />
                          {/* Nothing to do about it: the reason is the tooltip; one that can be granted is spelled out beside its Grant… */}
                          <span className={v.desktop.canPromptPermission ? undefined : 'sr-only'}>{v.desktop.reason}</span>
                          {v.desktop.canPromptPermission && (
                            <button
                              type="button"
                              data-desktop-prompt={v.id}
                              disabled={desktopPending.has(v.id)}
                              onClick={() => promptDesktopPermission(v.id, v.isSelf)}
                              className="underline underline-offset-2 hover:text-foreground disabled:opacity-50"
                            >
                              Grant…
                            </button>
                          )}
                        </span>
                      )}
                      <Tip tip={terminalTip}>
                        <Button
                          size="xs"
                          variant="outline"
                          data-terminal-peer={v.id}
                          aria-label={`Open terminal on ${v.name}`}
                          disabled={!v.reachable || terminalPending.has(v.id)}
                          onClick={() => openTerminal(v.id, v.name)}
                        >
                          {terminalPending.has(v.id) ? <Loader2 className="animate-spin" /> : <Terminal aria-hidden="true" />}
                          Open terminal
                        </Button>
                      </Tip>
                      {showForce && (
                        <Tip tip={forceTip}>
                          <Button
                            size="xs"
                            variant="outline"
                            data-force-hub={v.id}
                            aria-label={`Make ${v.name} hub now — promotes to prefer and hands over the hub lease`}
                            title={forceTip}
                            disabled={!v.reachable || !canForceHub || forcingId !== null}
                            onClick={() => forceHub.mutate({ id: v.id, name: v.name })}
                          >
                            {forcingId === v.id ? <Loader2 className="animate-spin" /> : <Crown aria-hidden="true" />}
                            Make hub now
                          </Button>
                        </Tip>
                      )}
                      {canLogs && (
                        <Tip tip={logsTip}>
                          <Button size="xs" variant="outline" data-logs-peer={v.id} aria-label={`View logs of ${v.name}`} disabled={!v.reachable} onClick={() => setLogsOf({ id: v.id, name: v.name, isSelf: v.isSelf })}>
                            <FileText aria-hidden="true" />
                            View logs
                          </Button>
                        </Tip>
                      )}
                    </div>
                    {v.peer && (
                      <span className="flex shrink-0 items-center gap-2 @max-[600px]/settings:justify-end">
                        <span className="flex min-w-0 items-baseline gap-1 text-[13px] whitespace-nowrap text-fg-secondary" title={`Applies locally on ${s.self_name}`}>
                          Agents can message <span className="max-w-[8rem] truncate text-xs text-fg-tertiary">(from {s.self_name})</span>
                        </span>
                        <Switch aria-label={`Agents can message ${v.name}`} checked={v.messaging} disabled={messaging.isPending} onCheckedChange={(on) => messaging.mutate({ id: v.id, on })} />
                        <PeerMenu peer={v.peer} onRename={() => setRenaming(v.id)} onUnpair={() => onUnpair(v.peer!)} />
                      </span>
                    )}
                  </div>
                  {error && (
                    <p
                      data-terminal-error={terminalErrors[v.id] ? v.id : undefined}
                      data-desktop-error={!terminalErrors[v.id] && desktopErrors[v.id] ? v.id : undefined}
                      role="alert"
                      className="w-full min-w-0 font-mono text-xs break-words whitespace-pre-wrap text-danger"
                    >
                      {error}
                    </p>
                  )}
                </div>
              )}
            </li>
          )
        })}
        {s.quarantined?.map((q) => (
          <li
            key={q.id}
            data-quarantined={q.id}
            className="grid min-w-0 grid-cols-[2rem_minmax(0,1fr)_auto] items-center gap-x-3 gap-y-2 border-t border-border-subtle px-3.5 py-2.5 @max-[600px]/settings:grid-cols-[2rem_minmax(0,1fr)]"
          >
            <OsGlyph os={undefined} dashed />
            <div className="min-w-0">
              <div className="truncate text-sm font-medium">{q.name}</div>
              <div className="text-[13px] break-words text-danger">Added by {q.added_by_name} after it was unpaired — not paired with this machine until you remove or keep it</div>
            </div>
            <div className="flex items-center gap-2 @max-[600px]/settings:col-start-2">
              <Button size="sm" variant="outline" aria-label={`Keep ${q.name} paired`} disabled={confirm.isPending} onClick={() => setKeeping(q)}>
                Keep paired…
              </Button>
              <Button size="sm" aria-label={`Remove ${q.name}`} disabled={confirm.isPending} onClick={() => confirm.mutate({ id: q.id, keep: false })}>
                Remove
              </Button>
            </div>
          </li>
        ))}
      </ul>
      {s.peers.length === 0 && <Empty>No other machine paired yet. Pair one from Settings › Network › Mesh: Nearby, or with a pairing string.</Empty>}

      <AlertDialog open={keeping !== null} onOpenChange={(o) => !o && setKeeping(null)}>
        <AlertDialogContent aria-describedby="keep-added-by keep-vault-warning">
          <AlertDialogHeader>
            <AlertDialogTitle>Keep {keeping?.name} paired?</AlertDialogTitle>
            <AlertDialogDescription id="keep-added-by">
              {keeping?.name} · {keeping?.id.slice(0, 8)} was added by {keeping?.added_by_name} after {keeping?.added_by_name} was unpaired. Keep it only if it is your own machine.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <VaultWarning id="keep-vault-warning" />
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                if (keeping) confirm.mutate({ id: keeping.id, keep: true })
                setKeeping(null)
              }}
            >
              Keep paired
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {logsOf && <NodeLogsDialog id={logsOf.isSelf ? null : logsOf.id} name={logsOf.name} onClose={() => setLogsOf(null)} />}
      {terminalSheet && <MachineTerminalSheet key={`${terminalSheet.engine}:${terminalSheet.shell}`} t={terminalSheet} onClose={() => setTerminalSheet(null)} />}
      {nativeDesktopSheet && (
        <Sheet open onOpenChange={(o) => !o && setNativeDesktopSheet(null)}>
          <SheetContent side="bottom" showCloseButton={false} className="top-0 bottom-auto flex h-[var(--visible-band,100dvh)] flex-col gap-0 overflow-hidden p-0">
            <div className="flex h-12 shrink-0 items-center border-b border-border-subtle px-4">
              <SheetTitle className="truncate text-base">{nativeDesktopSheet.name}</SheetTitle>
              <SheetDescription className="sr-only">Live desktop view for {nativeDesktopSheet.name}.</SheetDescription>
              <button
                type="button"
                onClick={() => setNativeDesktopSheet(null)}
                className="ml-auto flex size-10 items-center justify-center rounded-full text-fg-secondary hover:bg-layer-2"
                aria-label="Close"
              >
                ✕
              </button>
            </div>
            <div className="flex min-h-0 flex-1 flex-col">
              <WindowViewer windowId={nativeDesktopSheet.windowId} title={nativeDesktopSheet.name} app="Desktop" engine={nativeDesktopSheet.engine} interactive={nativeDesktopSheet.interactive} />
            </div>
          </SheetContent>
        </Sheet>
      )}
      {cloudDesktopPanel && <NodeDesktopPanel name={cloudDesktopPanel.name} access={cloudDesktopPanel.access} mobile={isMobile} onClose={() => setCloudDesktopPanel(null)} />}
      {vmDesktopSheet && (
        <Sheet open onOpenChange={(o) => !o && setVmDesktopSheet(null)}>
          <SheetContent side="bottom" className="h-[100dvh] gap-2 p-2 pt-10">
            <SheetTitle className="sr-only">{vmDesktopSheet} · desktop</SheetTitle>
            <SheetDescription className="sr-only">Sandbox VM desktop.</SheetDescription>
            <VmDesktop name={vmDesktopSheet} />
          </SheetContent>
        </Sheet>
      )}
    </Section>
  )
}

/** ⋯ on a peer's actions bar: what the bar has no button for. */
function PeerMenu({ peer, onRename, onUnpair }: { peer: Peer; onRename: () => void; onUnpair: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="ghost" size="icon-sm" aria-label={`${peer.name}: Rename · Unpair`}>
          <MoreHorizontal />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem onSelect={onRename}>Rename</DropdownMenuItem>
        <DropdownMenuItem variant="destructive" onSelect={onUnpair}>
          Unpair…
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The tail of a node's own log (`engine_logs`, redacted by that node); `id` null is the engine this view runs on. */
function NodeLogsDialog({ id, name, onClose }: { id: string | null; name: string; onClose: () => void }) {
  const api = useApi()
  const logs = useQuery({ queryKey: ['engine-logs', id], queryFn: () => api.engine_logs(id, LOG_TAIL), retry: false, staleTime: 0 })
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-3xl">
        <DialogHeader className="flex-row items-center gap-2">
          <DialogTitle className="min-w-0 truncate">{name} · logs</DialogTitle>
          <DialogDescription className="sr-only">The tail of the node engine's own log, redacted by the node.</DialogDescription>
          <Button variant="ghost" size="icon-sm" className="mr-6 ml-auto" aria-label="Refresh" disabled={logs.isFetching} onClick={() => void logs.refetch()}>
            <RefreshCw className={cn(logs.isFetching && 'animate-spin')} />
          </Button>
        </DialogHeader>
        {logs.data?.path && <p className="truncate font-mono text-xs text-fg-tertiary">{logs.data.path}</p>}
        <pre className="min-h-48 flex-1 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-[11.5px] leading-relaxed whitespace-pre-wrap">
          {logs.isPending ? 'Loading…' : logs.isError ? errorText(logs.error) : logs.data.lines.length ? logs.data.lines.join('\n') : 'No log lines yet.'}
        </pre>
      </DialogContent>
    </Dialog>
  )
}

/** iOS-only fallback (`!canPopout()`): the same bottom sheet a cloud node uses. Closing it ends the shell. */
function MachineTerminalSheet({ t, onClose }: { t: TerminalOpen & { name: string }; onClose: () => void }) {
  const api = useApi()
  const closed = useRef(false)
  const end = useCallback(() => {
    if (closed.current) return
    closed.current = true
    void api.shell_close(t.shell, t.engine).catch(() => undefined)
  }, [api, t.shell, t.engine])
  const close = () => {
    end()
    onClose()
  }
  useEffect(() => () => end(), [end])
  return (
    <Sheet open onOpenChange={(o) => !o && close()}>
      <SheetContent side="bottom" className="top-[max(0px,calc(var(--visible-band,100dvh)-85dvh))] bottom-auto flex h-[min(85dvh,var(--visible-band,100dvh))] flex-col overflow-hidden">
        <SheetHeader>
          <SheetTitle>{t.name}</SheetTitle>
          <SheetDescription className="sr-only">A shell on {t.name}.</SheetDescription>
        </SheetHeader>
        <ShellView source={{ kind: 'shell', shell: t.shell, engine: t.engine }} label={t.name} onExit={close} className="min-h-0 flex-1" />
      </SheetContent>
    </Sheet>
  )
}
