import { fmtBytes } from '@/lib/files'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import type { Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

export interface ArtifactKindStorage {
  kind: string
  bytes: number
  count: number
}

export interface ArtifactStorageStats {
  kinds: ArtifactKindStorage[]
  total_bytes: number
}

export const ARTIFACT_STORAGE_METHOD = 'artifacts.storage_stats' as const

/**
 * Whether the connected engine advertises `artifacts.storage_stats` (or runs in legacy mode).
 * Inspects the raw OpenRPC discovery document so the UI stays type-safe while bindings catch up.
 */
export function supportsArtifactStorageStats(discovery: Discovery): boolean {
  if (discovery.phase === 'legacy') return true
  if (discovery.phase !== 'ready' || !discovery.document) return false
  return discovery.document.methods.some((m) => m.name === ARTIFACT_STORAGE_METHOD)
}

/** Fetch artifact storage usage grouped by kind from `artifacts.storage_stats`. */
export async function getArtifactStorageStats(
  api?: Api,
  client?: RpcClient | null,
): Promise<ArtifactStorageStats> {
  const dyn = (api ?? useConnection.getState().api) as
    | Record<string, (() => Promise<ArtifactStorageStats>) | undefined>
    | null
  const direct = dyn?.[ARTIFACT_STORAGE_METHOD] ?? dyn?.artifacts_storage_stats
  if (typeof direct === 'function') {
    return direct()
  }
  const rpc = client ?? useConnection.getState().client
  if (!rpc) {
    throw new Error('Artifact storage stats unavailable before the connection opened')
  }
  return rpc.call<ArtifactStorageStats>(ARTIFACT_STORAGE_METHOD, [])
}

/** Format the per-kind storage breakdown, largest kind first. */
export function formatArtifactStorageBreakdown(stats: ArtifactStorageStats): string {
  const items = stats.kinds
    .filter((k) => k.bytes > 0 || k.count > 0)
    .slice()
    .sort((a, b) => b.bytes - a.bytes || a.kind.localeCompare(b.kind))
  if (items.length === 0) return 'No artifacts stored yet.'
  return items.map((k) => `${k.kind} ${fmtBytes(k.bytes)} (${k.count})`).join(' · ')
}
