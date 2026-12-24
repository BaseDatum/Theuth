import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Copy } from 'lucide-react'
import { QRCodeSVG } from 'qrcode.react'
import { useCallback, useEffect, useState } from 'react'
import { UPGRADE_TIP } from '@/components/settings/ComputeNodes'
import { ConfigFlagRow } from '@/components/settings/ConfigFlagRow'
import { Editable } from '@/components/settings/Link'
import { MeshTopology, TOPOLOGY_REFETCH_MS } from '@/components/settings/MeshTopology'
import { NetcapSection } from '@/components/settings/NetcapSection'
import { usePairFlow } from '@/components/settings/PairDialog'
import { Chip, Dot, Empty, OsGlyph, Row, Section, useAction } from '@/components/settings/shared'
import { RotationBanner, nameOfIn } from '@/components/settings/UnpairDialog'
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
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { LOCAL } from '@/link/engines'
import { NODES_KEY, useHasNodes, useNodes } from '@/link/nodes'
import type { NodeEvent } from '@/rpc/bindings/event.nodes_2eevents.output'
import type { MeshStatus, NearbyEngine, Node, RelayState, RotationState } from '@/rpc/bindings/method.nodes.output'
import { useQuerySupport, useSupported } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'
import { useScope } from '@/store/engine-scope'
import { on } from '@/store/sessions'

const copy = (s: string) => navigator.clipboard.writeText(s).then(() => toast.message('Copied'))
/** Every nodes bus event; any of them means the SSH-added list is stale. */
const NODE_EVENTS = ['NodeAdded', 'NodeOnline', 'NodeRemoved', 'NodeRevoked'] as const satisfies readonly NodeEvent['type'][]
const NEARBY_SWITCH = 'Let nearby machines find this one while pairing'
/** 16 §5 (2026-11-11): one switch, both keys; on only when both are. */
const LAN_KEYS = ['web.allow_private_network', 'browser.allow_private_network'] as const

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
      <NetcapSection />
      <LocalSessions />
    </>
  )
}

/**
 * Settings › Network › Mesh: mesh-wide overview (name, hub lease, vault rotation), live topology diagram, Nearby pairing,
 * pairing string and SSH nodes. Each machine's own settings and its updates are Settings › Compute › Nodes and Updates;
 * a node picked in the topology opens there.
 */
export function MeshTab() {
  const api = useApi()
  const navigate = useNavigate()
  const open = useConnection((c) => c.state === 'open')
  const status = useMesh({ refetchInterval: open ? TOPOLOGY_REFETCH_MS : false })
  const pairing = usePairFlow()

  // The engine's Nearby window is a 30 s lease: re-armed every 10 s and on every reconnect, released on unmount.
  useEffect(() => {
    if (!open) return
    const watch = () => void api.mesh_nearby_watch(true).catch(() => undefined)
    watch()
    const t = setInterval(watch, 10_000)
    return () => clearInterval(t)
  }, [api, open])
  useEffect(() => () => void api.mesh_nearby_watch(false).catch(() => undefined), [api])

  const selectNode = useCallback((id: string) => void navigate({ to: '/settings/$tab', params: { tab: 'nodes' }, search: { focus: id } }), [navigate])

  if (status.isPending) return <Empty>Loading…</Empty>
  if (status.isError) return <Empty>{status.error.message}</Empty>
  const s = status.data
  return (
    <>
      <MeshOverview s={s} />
      <MeshTopology status={s} selectedId={null} onSelectNode={selectNode} />
      <NearbyList on={s.nearby} onPair={pairing.start} />
      <PairString />
      <OverSsh />
      {pairing.dialog}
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
