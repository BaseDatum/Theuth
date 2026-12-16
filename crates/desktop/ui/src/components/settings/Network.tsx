import { useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Copy, Cpu, Crown, Loader2, Monitor, MoreHorizontal, Terminal } from 'lucide-react'
import { QRCodeSVG } from 'qrcode.react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { CLASS } from '@/components/chat/NewChatPane'
import { Terminal as ShellView } from '@/components/chat/TerminalViewer'
import { dispatchTerminalOpen } from '@/components/cloud/CloudNodesSettings'
import { NodeDesktopPanel } from '@/components/cloud/NodeDesktop'
import type { CloudNode, NodeDesktop, TerminalOpen } from '@/components/cloud/types'
import { ConfigFlagRow } from '@/components/settings/ConfigFlagRow'
import { Editable } from '@/components/settings/Link'
import { MeshTopology, TOPOLOGY_REFETCH_MS } from '@/components/settings/MeshTopology'
import { VaultWarning, usePairFlow } from '@/components/settings/PairDialog'
import { Chip, Dot, Empty, OsGlyph, RenameInput, Row, Section, errorText, useAction } from '@/components/settings/shared'
import { NodeUpdates } from '@/components/settings/NodeUpdates'
import { RotationBanner, UnpairDialog, nameOfIn } from '@/components/settings/UnpairDialog'
import { ago } from '@/components/sidebar/AgentTree'
import { age } from '@/components/tasks/helpers'
import { PAIRING, mockOn } from '@/components/tasks/mock'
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
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Switch } from '@/components/ui/switch'
import { VmDesktop } from '@/components/vm/VmDesktop'
import { WindowViewer } from '@/components/window/WindowViewer'
import type { DesktopStatus } from '@/components/window/wire'
import { useIsMobile } from '@/hooks/use-mobile'
import { notify as toast } from '@/lib/notify'
import { BOOTSTRAPPING_HINT, bootstrappingLabel, isPeerBootstrapping, peerSyncBadge, snapshotLine, snapshotPercent, upgradeRequired, usePeerSync } from '@/lib/peer-sync'
import { canPopout, openPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { LOCAL } from '@/link/engines'
import { NODES_KEY, useHasNodes, useNodes } from '@/link/nodes'
import type { NodeEvent } from '@/rpc/bindings/event.nodes_2eevents.output'
import type { EngineClass, EngineStats, HubPref, MeshStatus, NearbyEngine, Node, Peer, RelayState, RotationState } from '@/rpc/bindings/method.nodes.output'
import type { SandboxInfo } from '@/rpc/bindings/method.sandbox.output'
import type { PeerSync } from '@/rpc/bindings/method.sessionsync.receiver'
import { useQuerySupport, useSupported } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'
import { useScope } from '@/store/engine-scope'
import { on } from '@/store/sessions'

const HUB_PREFS: readonly [HubPref, string][] = [
  ['prefer', 'Prefer'],
  ['eligible', 'Eligible'],
  ['never', 'Never'],
]
type ClassChoice = 'auto' | EngineClass
const CLASS_OPTIONS: readonly [ClassChoice, string][] = [
  ['auto', 'Auto'],
  ['server', 'Server'],
  ['desktop', 'Desktop'],
  ['laptop', 'Laptop'],
  ['container', 'Container'],
  ['vm', 'VM'],
]
const copy = (s: string) => navigator.clipboard.writeText(s).then(() => toast.message('Copied'))
/** Every nodes bus event; any of them means the SSH-added list is stale. */
const NODE_EVENTS = ['NodeAdded', 'NodeOnline', 'NodeRemoved', 'NodeRevoked'] as const satisfies readonly NodeEvent['type'][]
const NEARBY_SWITCH = 'Let nearby machines find this one while pairing'
const HUB = <span className="rounded-full bg-layer-3 px-1.5 text-xs text-fg-secondary">hub</span>
/** 16 §5 (2026-11-11): one switch, both keys; on only when both are. */
const LAN_KEYS = ['web.allow_private_network', 'browser.allow_private_network'] as const
const OFFLINE_TIP = 'Machine is offline'
const UPGRADE_TIP = 'Engine update required'

/**
 * 188 Settings › Network › This machine (183 §6.7): this-machine-only identity, LAN/relay paths,
 * Nearby and local network switches, plus local sessions / replication cursor.
 */
export function MachineTab() {
  const status = useMesh()
  const scopeId = useScope().id
  const info = useConnection((s) => s.info)
  if (status.isPending) return <Empty>Loading…</Empty>
  if (status.isError) return <Empty>{status.error.message}</Empty>
  const s = status.data
  return (
    <>
      <ThisMachine s={s} managing={scopeId !== LOCAL ? (info?.name ?? s.self_name) : null} />
      <LocalSessions />
    </>
  )
}

/**
 * Settings › Network › Mesh: mesh-wide overview (name, hub lease, vault rotation), live topology diagram,
 * per-node hub/class/action table, Nearby pairing, pairing string and SSH nodes.
 */
export function MeshTab() {
  const api = useApi()
  const open = useConnection((c) => c.state === 'open')
  const status = useMesh({ refetchInterval: open ? TOPOLOGY_REFETCH_MS : false })
  const pairing = usePairFlow()
  const [unpair, setUnpair] = useState<Peer | null>(null)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const rowRefs = useRef<Map<string, HTMLDivElement>>(new Map())

  // The engine's Nearby window is a 30 s lease: re-armed every 10 s and on every reconnect, released on unmount.
  useEffect(() => {
    if (!open) return
    const watch = () => void api.mesh_nearby_watch(true).catch(() => undefined)
    watch()
    const t = setInterval(watch, 10_000)
    return () => clearInterval(t)
  }, [api, open])
  useEffect(() => () => void api.mesh_nearby_watch(false).catch(() => undefined), [api])

  const registerRow = useCallback((id: string, el: HTMLDivElement | null) => {
    if (el) rowRefs.current.set(id, el)
    else rowRefs.current.delete(id)
  }, [])

  const selectNode = useCallback((id: string) => {
    setSelectedId(id)
    rowRefs.current.get(id)?.scrollIntoView?.({ behavior: 'smooth', block: 'nearest' })
  }, [])

  if (status.isPending) return <Empty>Loading…</Empty>
  if (status.isError) return <Empty>{status.error.message}</Empty>
  const s = status.data
  return (
    <>
      <MeshOverview s={s} />
      <MeshTopology status={s} selectedId={selectedId} onSelectNode={selectNode} />
      <Machines s={s} selectedId={selectedId} registerRow={registerRow} onUnpair={setUnpair} />
      <NodeUpdates status={s} />
      <NearbyList on={s.nearby} onPair={pairing.start} />
      <PairString />
      <OverSsh />
      {pairing.dialog}
      {unpair && <UnpairDialog id={unpair.id} name={unpair.name} nameOf={nameOfIn(s)} onClose={() => setUnpair(null)} />}
    </>
  )
}

/** 183 §6.7: `Relay · iroh.relay.theuth.io · 38 ms ✓`, or the relay's error. */
export function relayChip(r: RelayState | null | undefined): { text: string; ok: boolean } {
  if (!r) return { text: 'Relay · none', ok: false }
  let host = r.url
  try {
    host = new URL(r.url).host || r.url
  } catch {
    // Not a URL: show it as configured.
  }
  if (r.connected) return { text: `Relay · ${host}${r.rtt_ms !== null ? ` · ${r.rtt_ms} ms` : ''} ✓`, ok: true }
  return { text: `Relay · ${host} · ${r.error ?? 'not connected'}`, ok: false }
}

/**
 * 183 §6.7 path chip: `LAN 2 ms`, `Relay 41 ms`, `offline 3h`, or `Syncing mesh history…` while bootstrapping; `online` from an engine too old to name its path.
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

function PathChip({ peer, sync }: { peer: Peer; sync?: PeerSync }) {
  const c = pathChip(peer, undefined, sync)
  const dot = {
    lan: 'bg-success',
    relay: 'bg-warning',
    sync: 'bg-warning animate-pulse motion-reduce:animate-none',
    bad: 'bg-danger',
    off: 'ring-1 ring-fg-tertiary ring-inset',
  }[c.dot]
  const title = c.dot === 'sync' ? BOOTSTRAPPING_HINT : c.dot === 'bad' ? (upgradeRequired(sync) ?? undefined) : undefined
  return (
    <Chip tone={c.dot === 'sync' ? 'warn' : c.dot === 'bad' ? 'bad' : 'plain'} title={title}>
      <span className={cn('size-1.5 rounded-full', dot)} aria-hidden="true" />
      {c.text}
    </Chip>
  )
}

/**
 * Under a peer's row: the engine's upgrade text, or the snapshot copy's bar and numbers (running), where it stopped
 * (failed), or one quiet line (done). A running copy to an unreachable peer is stale and shows nothing.
 */
function PeerSnapshot({ peer, sync }: { peer: Peer; sync?: PeerSync }) {
  const upgrade = upgradeRequired(sync)
  if (upgrade) {
    return (
      <p data-upgrade-required={peer.id} className="min-w-0 border-l-2 border-danger-border pl-2 text-xs break-words text-fg-secondary">
        {upgrade}
      </p>
    )
  }
  const state = sync?.snapshot?.state
  if (!state || (state === 'running' && !peer.reachable)) return null
  const line = snapshotLine(sync, Date.now())
  if (!line) return null
  const pct = snapshotPercent(sync)
  return (
    <div data-snapshot={peer.id} data-snapshot-state={state} className="flex min-w-0 flex-col gap-1">
      {state === 'running' && (
        <div
          role="progressbar"
          aria-label={pct === null ? `Snapshot copy to ${peer.name} (total unknown)` : `Snapshot copy to ${peer.name}`}
          aria-valuemin={pct === null ? undefined : 0}
          aria-valuemax={pct === null ? undefined : 100}
          aria-valuenow={pct ?? undefined}
          className="h-1.5 w-full overflow-hidden rounded-full bg-layer-3"
        >
          <div
            className={cn(
              'h-full rounded-full bg-warning',
              pct === null ? 'w-1/3 animate-indeterminate motion-reduce:w-full motion-reduce:animate-none motion-reduce:opacity-40' : 'transition-[width] motion-reduce:transition-none',
            )}
            style={pct === null ? undefined : { width: `${pct}%` }}
          />
        </div>
      )}
      <div className="flex flex-wrap justify-between gap-x-3 gap-y-0.5 text-xs text-fg-tertiary tabular-nums">
        <span className="min-w-0 break-words">{line.left}</span>
        {line.right && <span className="min-w-0 break-words">{line.right}</span>}
      </div>
    </div>
  )
}

/** `macOS · laptop` from the machine's replicated stats; `''` before its first stats row. */
function detailOf(st: EngineStats | undefined): string {
  return st ? [st.os_name, CLASS[st.class]].filter(Boolean).join(' · ') : ''
}

/** Read-only hardware/capability chips for a node (OS/arch, GPU/accelerator, installed harnesses). */
function CapabilityChips({ stats }: { stats: EngineStats | undefined }) {
  if (!stats) return null
  const gpuLabel =
    stats.accelerator && stats.accelerator !== 'cpu'
      ? `GPU · ${stats.accelerator}`
      : stats.gpu
        ? 'GPU'
        : null
  const hasAny = Boolean(stats.arch || gpuLabel || stats.harnesses.length > 0)
  if (!hasAny) return null
  return (
    <div className="mt-1 flex flex-wrap items-center gap-1.5">
      {stats.arch && <Chip tone="plain">{stats.arch}</Chip>}
      {gpuLabel && (
        <Chip tone="plain">
          <Cpu className="size-3" aria-hidden="true" />
          {gpuLabel}
        </Chip>
      )}
      {stats.harnesses.map((h) => (
        <Chip key={h} tone="plain">
          {h}
        </Chip>
      ))}
    </div>
  )
}

function MeshOverview({ s }: { s: MeshStatus }) {
  const api = useApi()
  const qc = useQueryClient()
  const canSetName = useSupported({ methods: ['mesh_set_name'] })
  const canVaultRotate = useSupported({ methods: ['vault_rotate'] })
  const setMeshName = useAction((name: string) => api.mesh_set_name(name), {
    keys: [keys.mesh],
    onSuccess: () => toast.success('Mesh name updated'),
  })
  const rotate = useAction(() => api.vault_rotate(), {
    onSuccess: (r: RotationState) => qc.setQueryData(queryKeys.vaultRotation, r),
  })
  const holderName =
    s.lease.holder === null
      ? null
      : s.lease.holder === s.self_id
        ? s.self_name
        : (s.peers.find((p) => p.id === s.lease.holder)?.name ?? s.lease.holder.slice(0, 8))
  const hubDesc = holderName
    ? `hub: ${holderName} · ${s.lease.reason}${s.lease.since_ms > 0 ? ` · since ${age(s.lease.since_ms)} ago` : ''}`
    : 'No hub — handover, or no eligible node'

  return (
    <>
      <RotationBanner nameOf={nameOfIn(s)} />
      <Section title="Mesh">
        <Row label="Mesh name" description="The name devices pair with; shared across every machine in this mesh.">
          <Editable
            value={s.mesh_name ?? ''}
            placeholder="Unnamed mesh"
            label="Edit mesh name"
            width="w-48"
            disabled={!canSetName || setMeshName.isPending}
            title={!canSetName ? UPGRADE_TIP : undefined}
            onSave={(v) => setMeshName.mutate(v)}
          />
        </Row>
        <Row label="Hub" description={hubDesc}>
          <Chip tone={holderName ? 'ok' : 'warn'}>
            <Dot on={holderName !== null} />
            {holderName ?? 'No hub'}
          </Chip>
        </Row>
        <Row label="Rotate vault key" description="Re-encrypt every secret under a new mesh key now; also resumes a rotation that stopped.">
          <Button
            variant="outline"
            size="sm"
            disabled={!canVaultRotate || rotate.isPending}
            title={!canVaultRotate ? UPGRADE_TIP : undefined}
            onClick={() => rotate.mutate(undefined)}
          >
            Rotate vault key
          </Button>
        </Row>
      </Section>
    </>
  )
}

function ThisMachine({ s, managing }: { s: MeshStatus; managing: string | null }) {
  const api = useApi()
  const rename = useAction((name: string) => api.mesh_rename(s.self_id, name), { keys: [keys.mesh] })
  const nearby = useAction((on: boolean) => api.mesh_set_nearby(on), { keys: [keys.mesh] })
  const relay = relayChip(s.relay)
  return (
    <Section title="This machine">
      {managing && <p className="pb-2 text-[13px] text-fg-secondary">Managing the mesh of {managing}</p>}
      <div className="flex flex-col gap-3 border-b border-border-subtle py-4">
        <div className="flex flex-wrap items-center gap-2">
          <OsGlyph os={s.stats.find((x) => x.id === s.self_id)?.os} />
          <Editable value={s.self_name} width="w-48" onSave={(v) => rename.mutate(v)} />
          <span className="font-mono text-[13px] text-fg-tertiary" title={s.self_id}>
            {s.self_id.slice(0, 8)}
          </span>
          <Button variant="ghost" size="icon-sm" aria-label="Copy machine id" onClick={() => void copy(s.self_id)}>
            <Copy />
          </Button>
        </div>
        <div className="flex flex-wrap gap-2">
          <Chip tone={s.nearby ? 'ok' : 'plain'}>LAN · mDNS {s.nearby ? '✓' : 'off'}</Chip>
          <Chip tone={relay.ok ? 'ok' : s.relay ? 'bad' : 'plain'}>{relay.text}</Chip>
        </div>
      </div>
      <Row label={NEARBY_SWITCH} description="Announces this machine on your LAN via mDNS while a pairing window is open.">
        <Switch aria-label={NEARBY_SWITCH} checked={nearby.isPending ? nearby.variables : s.nearby} disabled={nearby.isPending} onCheckedChange={(v) => nearby.mutate(v)} />
      </Row>
      <ConfigFlagRow
        flag={LAN_KEYS}
        name="Local network access"
        label="Local network access"
        description="Web tools and the browser can reach localhost, LAN addresses and .local names. Restricted contacts never can."
      />
    </Section>
  )
}

/** Local sessions ownership & replication cursor (This machine only). */
function LocalSessions() {
  const canQuery = useQuerySupport(['sessions_status'])
  const api = useApi()
  const sessions = useQuery({ enabled: canQuery, queryKey: queryKeys.sessionsStatus, queryFn: () => api.sessions_status() })
  const ss = sessions.data
  const snapshot = ss?.last_snapshot ? `${age(Date.parse(ss.last_snapshot))} ago` : 'none yet'
  return (
    <Section title="Sessions">
      <Row label="Sessions" description="Owned here: written by this node; the rest are read from replicas and taken on demand.">
        <span className="text-[13px] tabular-nums">{ss ? `${ss.here} here · ${ss.elsewhere} elsewhere` : sessions.isError ? sessions.error.message : '—'}</span>
      </Row>
      <Row label="Replication log" description={ss ? `last snapshot ${snapshot}` : '—'}>
        <span className="text-[13px] tabular-nums">{ss ? `seq ${ss.log_seq}` : '—'}</span>
      </Row>
    </Section>
  )
}

/** 183 §6.8: machines the Nearby browse sees, not paired (`mesh_nearby`, then every `MeshEvent.nearby`). */
function NearbyList({ on, onPair }: { on: boolean; onPair: (n: NearbyEngine) => void }) {
  const canQuery1 = useQuerySupport(['mesh_nearby'])
  const api = useApi()
  const nearby = useQuery({ enabled: canQuery1, queryKey: queryKeys.meshNearby, queryFn: () => api.mesh_nearby(), staleTime: 0 })
  return (
    <Section title="Nearby">
      <p className="text-[13px] text-fg-secondary">Found on this network, not paired.</p>
      {nearby.isError && <Empty>{nearby.error.message}</Empty>}
      {!on && <Empty>Nearby is off: turn on “{NEARBY_SWITCH}” on This machine to see machines here.</Empty>}
      {on && nearby.data?.length === 0 && <Empty>No unpaired machine found on this network.</Empty>}
      {on &&
        nearby.data?.map((n) => (
          <div key={n.id} className="flex flex-wrap items-center gap-3 border-b border-border-subtle py-3 last:border-0">
            <OsGlyph os={n.os_name} dashed />
            <div className="min-w-0 flex-1 text-sm">
              <span className="font-medium">{n.name}</span>
              {n.os_name && <> · {n.os_name}</>}
              {n.addr && <span className="font-mono text-[13px] text-fg-secondary"> · {n.addr}</span>}
            </div>
            <Button variant="outline" size="sm" aria-label={`Pair with ${n.name}`} onClick={() => onPair(n)}>
              Pair…
            </Button>
          </div>
        ))}
      <p className="pt-2 text-[13px] text-fg-tertiary">Only shown while this page is open.</p>
    </Section>
  )
}

/**
 * Every machine in this mesh (self + peers): role/capability chips, per-node hub eligibility,
 * machine class override, "Make hub now" handover button, plus terminal, update, messaging, rename and unpair.
 */
function Machines({
  s,
  selectedId,
  registerRow,
  onUnpair,
}: {
  s: MeshStatus
  selectedId: string | null
  registerRow: (id: string, el: HTMLDivElement | null) => void
  onUnpair: (p: Peer) => void
}) {
  const api = useApi()
  const { byPeer } = usePeerSync()
  const canSetHub = useSupported({ methods: ['mesh_set_hub'] })
  const canSetClass = useSupported({ methods: ['mesh_set_class'] })
  const canForceHub = useSupported({ methods: ['mesh_force_hub'] })
  const canForward = useSupported({ methods: ['engine_call'] })
  const canForwardHub = canSetHub && canForward
  const canForwardClass = canSetClass && canForward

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
  const selfClassChoice: ClassChoice =
    pendingClass[s.self_id] ?? s.self_class_override ?? (selfStats?.class_pinned ? selfStats.class : 'auto')
  const selfDetail = detailOf(selfStats)
  const selfTerminalOpening = terminalPending.has(s.self_id)
  const selfTerminalError = terminalErrors[s.self_id] ?? null
  const selfIsHub = s.lease.holder === s.self_id

  const peerHubPrefOf = (p: Peer): HubPref => pendingHub[p.id] ?? statsById.get(p.id)?.hub_pref ?? p.hub_pref ?? 'eligible'
  const peerClassChoiceOf = (p: Peer): ClassChoice => {
    if (pendingClass[p.id]) return pendingClass[p.id]!
    const st = statsById.get(p.id)
    return st?.class_pinned ? st.class : 'auto'
  }

  const preferNames = useMemo(() => {
    const names: string[] = []
    if (selfHubPref === 'prefer') names.push(s.self_name)
    for (const p of s.peers) {
      if ((pendingHub[p.id] ?? statsById.get(p.id)?.hub_pref ?? p.hub_pref ?? 'eligible') === 'prefer') {
        names.push(p.name)
      }
    }
    return names
  }, [pendingHub, s.peers, s.self_name, selfHubPref, statsById])

  const openTerminal = useCallback(
    (id: string, name: string) => {
      setTerminalPending((prev) => {
        const next = new Set(prev)
        next.add(id)
        return next
      })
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

  type DesktopEntryState =
    | { kind: 'rfb-cloud'; cloud: CloudNode }
    | { kind: 'rfb-vm'; vm: SandboxInfo }
    | { kind: 'native'; status: DesktopStatus | null }
    | { kind: 'unavailable'; reason: string; canPromptPermission: boolean }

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
        .finally(() => {
          setDesktopPending((prev) => {
            if (!prev.has(id)) return prev
            const next = new Set(prev)
            next.delete(id)
            return next
          })
        })
    },
    [apiAny],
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
          .finally(() => {
            setDesktopPending((prev) => {
              if (!prev.has(id)) return prev
              const next = new Set(prev)
              next.delete(id)
              return next
            })
          })
        return
      }
      if (entry.kind === 'rfb-vm') {
        if (canPopout()) {
          void openPopout({ kind: 'vm', name: entry.vm.name }).catch((e: unknown) =>
            setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })),
          )
        } else {
          setVmDesktopSheet(entry.vm.name)
        }
        return
      }

      // Native whole-desktop stream (macOS SCK, Windows WGC, Linux PipeWire/X11)
      const launchNative = (status: DesktopStatus | null) => {
        if (status && !status.available) {
          setDesktopStatusById((prev) => ({ ...prev, [id]: status }))
          setDesktopErrors((prev) => ({
            ...prev,
            [id]: status.reason ?? 'Desktop viewing is unavailable on this node',
          }))
          return
        }
        const primary =
          status?.displays.find((d) => d.main)?.id ??
          status?.displays[0]?.id ??
          'display-1'
        const interactive = status ? status.interactive : true
        const props = {
          windowId: primary,
          title: `${name} Desktop`,
          app: 'Desktop',
          ...(isSelf ? {} : { engine: id }),
          interactive,
        }
        if (canPopout()) {
          void openPopout({ kind: 'tile', tile: 'window', session: 'desktop', props }).catch((e: unknown) =>
            setDesktopErrors((prev) => ({ ...prev, [id]: errorText(e) })),
          )
        } else {
          setNativeDesktopSheet({
            windowId: primary,
            name: `${name} Desktop`,
            ...(isSelf ? {} : { engine: id }),
            interactive,
          })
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
        .finally(() => {
          setDesktopPending((prev) => {
            if (!prev.has(id)) return prev
            const next = new Set(prev)
            next.delete(id)
            return next
          })
        })
    },
    [apiAny],
  )

  const selfDesktop = desktopEntryOf(s.self_id, true, true, selfStats)
  const selfDesktopOpening = desktopPending.has(s.self_id)
  const selfDesktopError = desktopErrors[s.self_id] ?? null

  return (
    <Section title="Machines in this mesh">
      {preferNames.length > 1 && (
        <div
          role="status"
          data-prefer-warning=""
          className="mb-3 flex items-start gap-2 rounded-lg border border-warning/40 bg-warning/5 px-3 py-2 text-[13px] text-warning"
        >
          <AlertTriangle className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>
            More than one machine is set to prefer hub ({preferNames.join(', ')}). Only one machine holds the hub at a time; set extras to eligible to avoid handover churn.
          </span>
        </div>
      )}
      {/* Self node row */}
      <div
        ref={(el) => registerRow(s.self_id, el)}
        data-mesh-node={s.self_id}
        data-selected={selectedId === s.self_id ? 'true' : undefined}
        className={cn(
          'flex flex-col gap-2 border-b border-border-subtle py-3 transition-colors',
          selectedId === s.self_id && '-mx-2 rounded-lg bg-accent/10 px-2 ring-1 ring-accent/40',
        )}
      >
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <OsGlyph os={selfStats?.os} />
          <div className="min-w-0 flex-1 basis-48">
            <div className="flex flex-wrap items-center gap-1.5 text-sm font-medium">
              {s.self_name}
              {selfIsHub && HUB}
              <Chip tone="plain">this machine</Chip>
            </div>
            {selfDetail && <div className="text-[13px] text-fg-secondary">{selfDetail}</div>}
            <CapabilityChips stats={selfStats} />
          </div>
          <div className="ml-auto flex flex-wrap items-center gap-2">
            <Select
              value={selfHubPref}
              disabled={!canSetHub || s.self_id in pendingHub}
              onValueChange={(v) => setNodeHub.mutate({ id: s.self_id, pref: v as HubPref, isSelf: true })}
            >
              <SelectTrigger
                size="sm"
                className="w-28"
                data-hub-select={s.self_id}
                aria-label={`Hub eligibility for ${s.self_name}`}
                disabled={!canSetHub || s.self_id in pendingHub}
                title={!canSetHub ? UPGRADE_TIP : 'Hub eligibility'}
              >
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
            <Select
              value={selfClassChoice}
              disabled={!canSetClass || s.self_id in pendingClass}
              onValueChange={(v) => setNodeClass.mutate({ id: s.self_id, choice: v as ClassChoice, isSelf: true })}
            >
              <SelectTrigger
                size="sm"
                className="w-28"
                data-class-select={s.self_id}
                aria-label={`Machine class for ${s.self_name}`}
                disabled={!canSetClass || s.self_id in pendingClass}
                title={!canSetClass ? UPGRADE_TIP : 'Machine class'}
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {CLASS_OPTIONS.map(([cls, label]) => (
                  <SelectItem key={cls} value={cls}>
                    {cls === 'auto' && selfStats?.class ? `Auto (${CLASS[selfStats.class]})` : label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {!selfIsHub && selfHubPref !== 'never' && (
              <Button
                size="xs"
                variant="outline"
                data-force-hub={s.self_id}
                aria-label={`Make ${s.self_name} hub now — promotes to prefer and hands over the hub lease`}
                title={`Promotes ${s.self_name} to prefer, demotes other preferred nodes to eligible, and hands over the hub lease now`}
                disabled={!canForceHub || forcingId !== null}
                onClick={() => forceHub.mutate({ id: s.self_id, name: s.self_name })}
              >
                {forcingId === s.self_id ? <Loader2 className="animate-spin" /> : <Crown aria-hidden="true" />}
                Make hub now
              </Button>
            )}
            {selfDesktop.kind !== 'unavailable' ? (
              <Button
                size="xs"
                variant="outline"
                data-desktop-peer={s.self_id}
                aria-label={`View desktop on ${s.self_name}`}
                disabled={selfDesktopOpening}
                onClick={() => openDesktop(s.self_id, s.self_name, true, selfDesktop)}
              >
                {selfDesktopOpening ? <Loader2 className="animate-spin" /> : <Monitor aria-hidden="true" />}
                View desktop
              </Button>
            ) : (
              <span
                data-desktop-reason={s.self_id}
                className="inline-flex items-center gap-1.5 text-xs text-fg-tertiary"
                title={selfDesktop.reason}
              >
                <span>{selfDesktop.reason}</span>
                {selfDesktop.canPromptPermission && (
                  <button
                    type="button"
                    data-desktop-prompt={s.self_id}
                    disabled={selfDesktopOpening}
                    onClick={() => promptDesktopPermission(s.self_id, true)}
                    className="underline underline-offset-2 hover:text-foreground disabled:opacity-50"
                  >
                    Grant…
                  </button>
                )}
              </span>
            )}
            <Button
              size="xs"
              variant="outline"
              data-terminal-peer={s.self_id}
              aria-label={`Open terminal on ${s.self_name}`}
              disabled={selfTerminalOpening}
              onClick={() => openTerminal(s.self_id, s.self_name)}
            >
              {selfTerminalOpening ? <Loader2 className="animate-spin" /> : <Terminal aria-hidden="true" />}
              Open terminal
            </Button>
          </div>
        </div>
        {(selfTerminalError || selfDesktopError) && (
          <p
            data-terminal-error={selfTerminalError ? s.self_id : undefined}
            data-desktop-error={selfDesktopError ? s.self_id : undefined}
            role="alert"
            className="w-full min-w-0 font-mono text-xs whitespace-pre-wrap break-words text-danger"
          >
            {selfTerminalError ?? selfDesktopError}
          </p>
        )}
      </div>

      {s.peers.length === 0 && <Empty>No other machine paired yet. Pair one from Nearby, or with a pairing string below.</Empty>}

      {s.peers.map((p) => {
        const on = messaging.isPending && messaging.variables.id === p.id ? messaging.variables.on : !s.messaging_off.includes(p.id)
        const st = statsById.get(p.id)
        const detail = detailOf(st)
        const hubPref = peerHubPrefOf(p)
        const classChoice = peerClassChoiceOf(p)
        const isHub = s.lease.holder === p.id
        const hubDisabled = !p.reachable || !canForwardHub || p.id in pendingHub
        const classDisabled = !p.reachable || !canForwardClass || p.id in pendingClass
        const hubTip = !p.reachable ? OFFLINE_TIP : !canForwardHub ? UPGRADE_TIP : 'Hub eligibility'
        const classTip = !p.reachable ? OFFLINE_TIP : !canForwardClass ? UPGRADE_TIP : 'Machine class'
        const terminalOpening = terminalPending.has(p.id)
        const terminalError = terminalErrors[p.id] ?? null
        const desktopEntry = desktopEntryOf(p.id, false, p.reachable, st)
        const desktopOpening = desktopPending.has(p.id)
        const desktopError = desktopErrors[p.id] ?? null
        const hasDesktopMenu = desktopEntry.kind !== 'unavailable'
        return (
          <div
            key={p.id}
            ref={(el) => registerRow(p.id, el)}
            data-mesh-node={p.id}
            data-selected={selectedId === p.id ? 'true' : undefined}
            className={cn(
              'flex flex-col gap-2 border-b border-border-subtle py-3 transition-colors last:border-0',
              !p.reachable && 'text-fg-secondary',
              selectedId === p.id && '-mx-2 rounded-lg bg-accent/10 px-2 ring-1 ring-accent/40',
            )}
          >
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <OsGlyph os={st?.os} />
              <div className="min-w-0 flex-1 basis-48">
                <div className="flex flex-wrap items-center gap-1.5 text-sm font-medium">
                  {renaming === p.id ? (
                    <RenameInput value={p.name} label="Machine name" onSave={(name) => rename.mutate({ id: p.id, name })} onDone={() => setRenaming(null)} />
                  ) : (
                    <span className="min-w-0 max-w-full truncate" title={p.name}>
                      {p.name}
                    </span>
                  )}
                  {isHub && HUB}
                  <PathChip peer={p} sync={byPeer.get(p.id)} />
                </div>
                {detail && <div className="text-[13px] text-fg-secondary">{detail}</div>}
                <CapabilityChips stats={st} />
                {!p.reachable && (
                  <div data-offline-note={p.id} className="mt-0.5 text-xs text-fg-tertiary">
                    {OFFLINE_TIP}
                  </div>
                )}
                {!on && (
                  <div className="text-[13px] text-fg-tertiary">
                    agent messaging between {s.self_name} and {p.name} is off on {s.self_name}
                  </div>
                )}
              </div>
              <div className="ml-auto flex flex-wrap items-center gap-2">
                <Select
                  value={hubPref}
                  disabled={hubDisabled}
                  onValueChange={(v) => setNodeHub.mutate({ id: p.id, pref: v as HubPref, isSelf: false })}
                >
                  <SelectTrigger
                    size="sm"
                    className="w-28"
                    data-hub-select={p.id}
                    aria-label={`Hub eligibility for ${p.name}`}
                    disabled={hubDisabled}
                    title={hubTip}
                  >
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
                <Select
                  value={classChoice}
                  disabled={classDisabled}
                  onValueChange={(v) => setNodeClass.mutate({ id: p.id, choice: v as ClassChoice, isSelf: false })}
                >
                  <SelectTrigger
                    size="sm"
                    className="w-28"
                    data-class-select={p.id}
                    aria-label={`Machine class for ${p.name}`}
                    disabled={classDisabled}
                    title={classTip}
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {CLASS_OPTIONS.map(([cls, label]) => (
                      <SelectItem key={cls} value={cls}>
                        {cls === 'auto' && st?.class ? `Auto (${CLASS[st.class]})` : label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                {p.reachable && !isHub && hubPref !== 'never' && (
                  <Button
                    size="xs"
                    variant="outline"
                    data-force-hub={p.id}
                    aria-label={`Make ${p.name} hub now — promotes to prefer and hands over the hub lease`}
                    title={`Promotes ${p.name} to prefer, demotes other preferred nodes to eligible, and hands over the hub lease now`}
                    disabled={!canForceHub || forcingId !== null}
                    onClick={() => forceHub.mutate({ id: p.id, name: p.name })}
                  >
                    {forcingId === p.id ? <Loader2 className="animate-spin" /> : <Crown aria-hidden="true" />}
                    Make hub now
                  </Button>
                )}
                {desktopEntry.kind !== 'unavailable' ? (
                  <Button
                    size="xs"
                    variant="outline"
                    data-desktop-peer={p.id}
                    aria-label={`View desktop on ${p.name}`}
                    disabled={desktopOpening}
                    onClick={() => openDesktop(p.id, p.name, false, desktopEntry)}
                  >
                    {desktopOpening ? <Loader2 className="animate-spin" /> : <Monitor aria-hidden="true" />}
                    View desktop
                  </Button>
                ) : (
                  <span
                    data-desktop-reason={p.id}
                    className="inline-flex items-center gap-1.5 text-xs text-fg-tertiary"
                    title={desktopEntry.reason}
                  >
                    <span>{desktopEntry.reason}</span>
                    {desktopEntry.canPromptPermission && (
                      <button
                        type="button"
                        data-desktop-prompt={p.id}
                        disabled={desktopOpening}
                        onClick={() => promptDesktopPermission(p.id, false)}
                        className="underline underline-offset-2 hover:text-foreground disabled:opacity-50"
                      >
                        Grant…
                      </button>
                    )}
                  </span>
                )}
                <span className="ml-1 text-[13px] text-fg-secondary" title={`Applies locally on ${s.self_name}`}>
                  Agents can message <span className="text-xs text-fg-tertiary">(on {s.self_name})</span>
                </span>
                <Switch aria-label={`Agents can message ${p.name}`} checked={on} disabled={messaging.isPending} onCheckedChange={(v) => messaging.mutate({ id: p.id, on: v })} />
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={
                        hasDesktopMenu
                          ? `${p.name}: View desktop · Open terminal · Rename · Unpair`
                          : `${p.name}: Open terminal · Rename · Unpair`
                      }
                    >
                      {terminalOpening || desktopOpening ? <Loader2 className="animate-spin" /> : <MoreHorizontal />}
                    </Button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end">
                    {hasDesktopMenu && (
                      <DropdownMenuItem
                        disabled={desktopOpening}
                        onSelect={() => openDesktop(p.id, p.name, false, desktopEntry)}
                      >
                        View desktop
                      </DropdownMenuItem>
                    )}
                    <DropdownMenuItem
                      disabled={!p.reachable || terminalOpening}
                      onSelect={() => {
                        if (!p.reachable) return
                        openTerminal(p.id, p.name)
                      }}
                    >
                      Open terminal
                    </DropdownMenuItem>
                    <DropdownMenuItem onSelect={() => setRenaming(p.id)}>Rename</DropdownMenuItem>
                    <DropdownMenuItem variant="destructive" onSelect={() => onUnpair(p)}>
                      Unpair…
                    </DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              </div>
            </div>
            <PeerSnapshot peer={p} sync={byPeer.get(p.id)} />
            {(terminalError || desktopError) && (
              <p
                data-terminal-error={terminalError ? p.id : undefined}
                data-desktop-error={desktopError ? p.id : undefined}
                role="alert"
                className="w-full min-w-0 font-mono text-xs whitespace-pre-wrap break-words text-danger"
              >
                {terminalError ?? desktopError}
              </p>
            )}
          </div>
        )
      })}
      {s.quarantined?.map((q) => (
        <div key={q.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-border-subtle py-3 last:border-0">
          <div className="min-w-0 flex-1 basis-48">
            <div className="text-sm font-medium">{q.name}</div>
            <div className="text-[13px] text-danger">Added by {q.added_by_name} after it was unpaired — not paired with this machine until you remove or keep it</div>
          </div>
          <div className="ml-auto flex items-center gap-2">
            <Button size="sm" variant="outline" aria-label={`Keep ${q.name} paired`} disabled={confirm.isPending} onClick={() => setKeeping(q)}>
              Keep paired…
            </Button>
            <Button size="sm" aria-label={`Remove ${q.name}`} disabled={confirm.isPending} onClick={() => confirm.mutate({ id: q.id, keep: false })}>
              Remove
            </Button>
          </div>
        </div>
      ))}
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
      {terminalSheet && (
        <MachineTerminalSheet
          key={`${terminalSheet.engine}:${terminalSheet.shell}`}
          t={terminalSheet}
          onClose={() => setTerminalSheet(null)}
        />
      )}
      {nativeDesktopSheet && (
        <Sheet open onOpenChange={(o) => !o && setNativeDesktopSheet(null)}>
          <SheetContent
            side="bottom"
            showCloseButton={false}
            className="top-0 bottom-auto flex h-[var(--visible-band,100dvh)] flex-col gap-0 overflow-hidden p-0"
          >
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
              <WindowViewer
                windowId={nativeDesktopSheet.windowId}
                title={nativeDesktopSheet.name}
                app="Desktop"
                engine={nativeDesktopSheet.engine}
                interactive={nativeDesktopSheet.interactive}
              />
            </div>
          </SheetContent>
        </Sheet>
      )}
      {cloudDesktopPanel && (
        <NodeDesktopPanel
          name={cloudDesktopPanel.name}
          access={cloudDesktopPanel.access}
          mobile={isMobile}
          onClose={() => setCloudDesktopPanel(null)}
        />
      )}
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

/** iOS-only fallback (`!canPopout()`): the same bottom sheet a cloud node uses. Closing it ends the shell. */
function MachineTerminalSheet({ t, onClose }: { t: TerminalOpen & { name: string }; onClose: () => void }) {
  const api = useApi()
  const closedRef = useRef(false)
  const end = useCallback(() => {
    if (closedRef.current) return
    closedRef.current = true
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
        <ShellView
          source={{ kind: 'shell', shell: t.shell, engine: t.engine }}
          label={t.name}
          onExit={close}
          className="min-h-0 flex-1"
        />
      </SheetContent>
    </Sheet>
  )
}

/** §6.7 pairing by string, for a machine not on this network: this node's string and QR, or paste the other node's. */
function PairString() {
  const canQuery3 = useQuerySupport(['mesh_pairing_string'])
  const api = useApi()
  const [pasted, setPasted] = useState('')
  const [showPairing, setShowPairing] = useState(false)
  const pairing = useQuery({
    queryKey: [...keys.mesh, 'pairing'],
    queryFn: () => (mockOn() ? PAIRING : api.mesh_pairing_string()),
    enabled: canQuery3 && showPairing,
  })
  const add = useAction((p: string) => api.mesh_add(p), {
    keys: [keys.mesh],
    onSuccess: (peer) => {
      setPasted('')
      toast.success(`Paired ${peer.name}`)
    },
  })
  return (
    <Section
      title="Pair with a string"
      actions={
        <Button variant="outline" size="sm" onClick={() => setShowPairing((v) => !v)}>
          {showPairing ? 'Hide' : 'Show pairing string'}
        </Button>
      }
    >
      <p className="pb-2 text-[13px] text-fg-secondary">For a machine not on this network — show this node's string, or paste the other node's:</p>
      {showPairing && pairing.data && (
        <div className="flex flex-wrap items-start gap-5 py-2">
          <div className="rounded-lg bg-white">
            <QRCodeSVG value={pairing.data} size={220} marginSize={4} />
          </div>
          <div className="flex min-w-0 flex-1 flex-col gap-3 text-sm">
            <p>
              On the other node: <code>t mesh add &lt;this string&gt;</code>, or paste it under Settings › Network › Mesh there. Pairing is mutual and transitive — it learns every node from this one.
            </p>
            <Button variant="outline" size="sm" className="self-start" onClick={() => void copy(pairing.data)}>
              <Copy /> Copy
            </Button>
            <code className="block break-all font-mono text-xs text-fg-tertiary">{pairing.data}</code>
          </div>
        </div>
      )}
      {showPairing && pairing.isError && <Empty>{pairing.error.message}</Empty>}
      <form
        className="flex items-center gap-2 py-2"
        onSubmit={(e) => {
          e.preventDefault()
          if (pasted.trim()) add.mutate(pasted.trim())
        }}
      >
        <Input className="h-8 flex-1 font-mono text-base md:text-xs" placeholder="Paste another node's pairing string" value={pasted} onChange={(e) => setPasted(e.target.value)} />
        <Button type="submit" size="sm" variant="outline" disabled={add.isPending || !pasted.trim()}>
          Add
        </Button>
      </form>
    </Section>
  )
}

/**
 * "On another computer over SSH" (32 §8.3): `t --install-service` there prints a key; `add_node` here makes that
 * computer a node this one runs sessions on. Shown only where the active node answers `list_nodes`.
 */
function OverSsh() {
  const api = useApi()
  const qc = useQueryClient()
  const hasNodes = useHasNodes()
  const nodes = useNodes()
  const [key, setKey] = useState('')
  const add = useAction((k: string) => api.add_node(k, null), {
    keys: [NODES_KEY],
    onSuccess: (n) => {
      toast.success(`Added ${n.name}`)
      setKey('')
    },
  })
  const rename = useAction((v: { id: string; name: string }) => api.rename_node(v.id, v.name), { keys: [NODES_KEY] })
  const remove = useAction((id: string) => api.remove_node(id), { keys: [NODES_KEY] })

  useEffect(() => {
    const invalidate = () => void qc.invalidateQueries({ queryKey: NODES_KEY })
    const offs = NODE_EVENTS.map((t) => on('nodes.events@1', t, invalidate))
    return () => {
      for (const off of offs) off()
    }
  }, [qc])

  if (!hasNodes) return null
  return (
    <Section title="On another computer over SSH">
      <p className="pb-2 text-[13px] text-fg-secondary">
        Run <code>t --install-service</code> there and paste the key it prints. That computer joins this mesh as a node this one runs sessions on.
      </p>
      <div className="flex items-center gap-2 py-2">
        <Input
          value={key}
          onChange={(e) => setKey(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && key.trim()) add.mutate(key.trim())
          }}
          placeholder="paste the key printed by t --install-service"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          className="h-9 flex-1 font-mono text-xs"
        />
        <Button variant="outline" size="sm" disabled={key.trim() === '' || add.isPending} onClick={() => add.mutate(key.trim())}>
          Add
        </Button>
      </div>
      {nodes.data?.map((n) => (
        <NodeRow key={n.id} node={n} onRename={(name) => rename.mutate({ id: n.id, name })} onRemove={() => remove.mutate(n.id)} />
      ))}
    </Section>
  )
}

function NodeRow({ node: n, onRename, onRemove }: { node: Node; onRename: (name: string) => void; onRemove: () => void }) {
  const seen = Number(n.last_seen_ms)
  const when = n.revoked
    ? 'revoked'
    : n.online
      ? `paired ${ago(new Date(Number(n.paired_at_ms)).toISOString())} ago`
      : seen
        ? `seen ${ago(new Date(seen).toISOString())} ago`
        : 'never seen'
  const parts = ['over SSH', n.platform, `theuth ${n.version}`, n.children > 0 && `${n.children} running`, when].filter(Boolean)
  return (
    <Row
      label={
        <span className="flex items-center gap-2">
          <Dot on={n.online && !n.revoked} />
          <Editable value={n.name} width="w-48" onSave={onRename} />
        </span>
      }
      description={parts.join(' · ')}
    >
      <AlertDialog>
        <AlertDialogTrigger asChild>
          <Button variant="outline" size="sm">
            Remove
          </Button>
        </AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {n.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              This node stops running sessions there. Your devices stay paired with {n.name}; revoke them under Settings › Network › Devices there if you want that too.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={onRemove}>Remove</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Row>
  )
}
