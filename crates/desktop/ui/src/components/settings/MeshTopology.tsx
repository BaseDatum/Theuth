import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { AlertTriangle } from 'lucide-react'
import { useMemo } from 'react'
import { CLASS } from '@/components/chat/NewChatPane'
import { GraphView } from '@/components/chat/surface/Graph'
import { Section } from '@/components/settings/shared'
import { keys } from '@/components/tasks/queries'
import type { GraphData } from '@/lib/graph-layout'
import { useApi } from '@/lib/rpc'
import type { GraphIcon, GraphState } from '@/rpc/bindings/method.codeindex.output'
import type { EngineClass, LinkStatus, MeshStatus, PeerPath } from '@/rpc/bindings/method.nodes.output'
import { useSupported } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'

export const TOPOLOGY_REFETCH_MS = 8_000
export const LINK_UPLINK_ID = '__link_uplink__'

type GraphNode = GraphData['nodes'][number]
type GraphEdge = GraphData['edges'][number]

interface ObservedLink {
  a: string
  b: string
  reachable: boolean
  path: PeerPath
  rttMs: number | null
}

const CLASS_ICON: Record<EngineClass, GraphIcon> = {
  server: 'server',
  desktop: 'cpu',
  laptop: 'laptop',
  container: 'box',
  vm: 'cloud',
}

function classIcon(cls: EngineClass | undefined): GraphIcon {
  return cls ? (CLASS_ICON[cls] ?? 'server') : 'server'
}

function isMeshStatus(v: unknown): v is MeshStatus {
  return v !== null && typeof v === 'object' && typeof (v as MeshStatus).self_id === 'string' && Array.isArray((v as MeshStatus).peers)
}

function mergeLink(prev: ObservedLink | undefined, next: ObservedLink): ObservedLink {
  if (!prev) return next
  if (next.reachable && !prev.reachable) return next
  if (prev.reachable && !next.reachable) return prev
  if (next.path === 'lan' && prev.path !== 'lan') return next
  if (prev.path === 'lan' && next.path !== 'lan') return prev
  const rttMs =
    prev.rttMs !== null && next.rttMs !== null
      ? Math.round((prev.rttMs + next.rttMs) / 2)
      : (prev.rttMs ?? next.rttMs)
  return { ...prev, rttMs }
}

/**
 * Pure graph builder for the live mesh topology diagram.
 * Renders immediately from the connected engine's `MeshStatus` (star edges) and layers in peer-to-peer
 * edges from `engine_call_all('mesh_status')` plus the optional Link relay uplink when available.
 */
export function buildMeshTopologyGraph(
  status: MeshStatus,
  peerStatuses: readonly MeshStatus[] = [],
  linkStatus?: LinkStatus | null,
): GraphData {
  const hubId = status.lease.holder
  const statsById = new Map(status.stats.map((st) => [st.id, st]))
  for (const ps of peerStatuses) {
    for (const st of ps.stats ?? []) {
      if (!statsById.has(st.id)) statsById.set(st.id, st)
    }
  }

  // Build engine roster: self + every peer in status.peers.
  type EngineEntry = { id: string; name: string; online: boolean; isSelf: boolean; isHub: boolean }
  const entries: EngineEntry[] = [
    {
      id: status.self_id,
      name: status.self_name,
      online: true,
      isSelf: true,
      isHub: hubId === status.self_id,
    },
    ...status.peers.map((p) => ({
      id: p.id,
      name: p.name,
      online: p.reachable,
      isSelf: false,
      isHub: hubId === p.id,
    })),
  ]

  // Hub-centred ordering: place hub first, then self, then online peers, then offline peers.
  entries.sort((a, b) => {
    if (a.isHub !== b.isHub) return a.isHub ? -1 : 1
    if (a.isSelf !== b.isSelf) return a.isSelf ? -1 : 1
    if (a.online !== b.online) return a.online ? -1 : 1
    return a.name.localeCompare(b.name)
  })

  const knownIds = new Set(entries.map((e) => e.id))

  const nodes: GraphNode[] = entries.map((e) => {
    const st = statsById.get(e.id)
    const state: GraphState = e.isHub ? 'active' : e.online ? 'done' : 'muted'
    const classLabel = st?.class ? CLASS[st.class] : undefined
    let tag: string | undefined
    let sub: string | undefined
    if (e.isHub) {
      tag = 'hub'
      sub = e.isSelf ? 'this machine' : classLabel
    } else if (e.isSelf) {
      tag = 'this machine'
      sub = classLabel
    } else if (!e.online) {
      tag = 'offline'
      sub = classLabel
    } else {
      sub = classLabel
    }
    return {
      id: e.id,
      label: e.name,
      kind: 'rounded',
      icon: classIcon(st?.class),
      state,
      sub,
      tag,
      ref: e.id.slice(0, 8),
    }
  })

  // Collect undirected edges from local status + peer-reported statuses.
  const links = new Map<string, ObservedLink>()
  const addLinks = (ms: MeshStatus) => {
    if (!knownIds.has(ms.self_id)) return
    for (const p of ms.peers) {
      if (p.id === ms.self_id || !knownIds.has(p.id)) continue
      const [a, b] = ms.self_id < p.id ? [ms.self_id, p.id] : [p.id, ms.self_id]
      const key = `${a}\0${b}`
      links.set(
        key,
        mergeLink(links.get(key), {
          a,
          b,
          reachable: p.reachable,
          path: p.path,
          rttMs: p.rtt_ms,
        }),
      )
    }
  }
  addLinks(status)
  for (const ps of peerStatuses) addLinks(ps)

  const edges: GraphEdge[] = [...links.values()].map((link) => {
    // Orient outward from hub (or self if no hub) so ELK places the hub at the centre/root.
    let from = link.a
    let to = link.b
    if (hubId && (link.a === hubId || link.b === hubId)) {
      from = hubId
      to = link.a === hubId ? link.b : link.a
    } else if (link.a === status.self_id || link.b === status.self_id) {
      from = status.self_id
      to = link.a === status.self_id ? link.b : link.a
    }

    if (!link.reachable || link.path === 'offline') {
      return { from, to, style: 'dashed', state: 'muted', label: 'offline', arrow: 'none' }
    }
    if (link.path === 'relay') {
      return {
        from,
        to,
        style: 'dashed',
        state: 'default',
        label: link.rttMs !== null ? `Relay · ${link.rttMs} ms` : 'Relay',
        arrow: 'none',
      }
    }
    return {
      from,
      to,
      style: 'solid',
      state: 'done',
      label: link.rttMs !== null ? `LAN · ${link.rttMs} ms` : 'LAN',
      arrow: 'none',
    }
  })

  // Optional Link uplink node when the mesh relay uplink is connected.
  if (linkStatus?.mesh?.connected) {
    const anchor = hubId && knownIds.has(hubId) ? hubId : status.self_id
    nodes.push({
      id: LINK_UPLINK_ID,
      label: 'Link relay',
      kind: 'pill',
      icon: 'globe',
      state: 'done',
      sub: 'devices uplink',
    })
    edges.push({
      from: anchor,
      to: LINK_UPLINK_ID,
      style: 'dashed',
      state: 'active',
      label: 'Link',
      arrow: 'none',
    })
  }

  return {
    direction: 'TB',
    nodes,
    edges,
    legend: [
      { label: 'Hub', state: 'active' },
      { label: 'Online', state: 'done' },
      { label: 'Offline', state: 'muted' },
      { label: 'LAN', style: 'solid', state: 'done' },
      { label: 'Relay', style: 'dashed', state: 'default' },
    ],
  }
}

/** Returns peer names whose reported hub lease holder disagrees with the local engine's holder. */
export function leaseDisagreements(status: MeshStatus, peerStatuses: readonly MeshStatus[]): string[] {
  const localHolder = status.lease.holder
  if (!localHolder) return []
  const out: string[] = []
  for (const ps of peerStatuses) {
    const peerHolder = ps.lease?.holder
    if (peerHolder && peerHolder !== localHolder) {
      out.push(ps.self_name || ps.self_id.slice(0, 8))
    }
  }
  return out
}

export function MeshTopology({
  status,
  selectedId,
  onSelectNode,
}: {
  status: MeshStatus
  selectedId: string | null
  onSelectNode: (id: string) => void
}) {
  const api = useApi()
  const open = useConnection((c) => c.state === 'open')
  const canCallAll = useSupported({ methods: ['engine_call_all'] })
  const canLink = useSupported({ methods: ['link_status'] })
  const hasReachablePeers = status.peers.some((p) => p.reachable)

  // Non-blocking enrichment: fan out mesh_status to reachable peers for peer<->peer links.
  const peerTopology = useQuery({
    queryKey: [...keys.mesh, 'topology'],
    enabled: open && canCallAll && hasReachablePeers && typeof api.engine_call_all === 'function',
    queryFn: async (): Promise<MeshStatus[]> => {
      const results = await api.engine_call_all('mesh_status', {}, null)
      if (!Array.isArray(results)) return []
      return results
        .filter((r) => r.status === 'ok' && isMeshStatus(r.value))
        .map((r) => r.value as MeshStatus)
    },
    refetchInterval: open ? TOPOLOGY_REFETCH_MS : false,
    placeholderData: keepPreviousData,
    retry: false,
  })

  const linkQuery = useQuery({
    queryKey: ['link'],
    enabled: open && canLink && typeof api.link_status === 'function',
    queryFn: () => api.link_status(),
    staleTime: TOPOLOGY_REFETCH_MS,
    retry: false,
  })

  const peerStatuses = peerTopology.data ?? []
  const graph = useMemo(
    () => buildMeshTopologyGraph(status, peerStatuses, linkQuery.data),
    [status, peerStatuses, linkQuery.data],
  )
  const disagreements = useMemo(
    () => leaseDisagreements(status, peerStatuses),
    [status, peerStatuses],
  )

  const handleSelect = (id: string) => {
    if (id === LINK_UPLINK_ID || id.startsWith('edge:')) return
    onSelectNode(id)
  }

  return (
    <Section title="Topology">
      <div data-mesh-topology="" className="py-2">
        <GraphView
          props={graph}
          highlight={selectedId ? [selectedId] : undefined}
          onSelect={handleSelect}
        />
        {disagreements.length > 0 && (
          <p role="status" className="mt-2 flex items-center gap-1.5 text-xs text-warning">
            <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
            <span>
              Hub lease view differs on {disagreements.join(', ')} — handover or partition in progress.
            </span>
          </p>
        )}
      </div>
    </Section>
  )
}
