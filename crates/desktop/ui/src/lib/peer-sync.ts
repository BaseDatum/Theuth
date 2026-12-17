import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { age } from '@/components/tasks/helpers'
import { useApi } from '@/lib/rpc'
import type { PeerSync, SnapshotProgress } from '@/rpc/bindings/method.sessionsync.receiver'
import { useQuerySupport } from '@/rpc/capabilities'

/** React Query key for `sessions_sync()` (memory-only replication status per peer). */
export const peerSyncQueryKey = ['sessions-sync'] as const

/** Poll quickly while a newly joined peer is applying its bootstrap snapshot or a chunked snapshot copy runs, slowly when idle. */
export const PEER_SYNC_BOOTSTRAPPING_MS = 3_000
export const PEER_SYNC_IDLE_MS = 30_000

export const BOOTSTRAPPING_LABEL = 'Syncing mesh history…'
export const BOOTSTRAPPING_HINT = 'Finishing initial sync — ready for chats once history lands'

/**
 * Whether `sync` describes a peer still applying its initial bootstrap snapshot of our session log.
 *
 * In `crates/sessionsync/src/sync.rs`:
 * - A freshly connected peer before its first `Hello` has `acked: null` (synthesised by `sync_status`).
 * - Once `Hello` arrives with no cursor for our origin, `acked` becomes `0` and stays `0` while our
 *   bootstrap snapshot is built, transmitted, and applied on the peer; it jumps to `current_to_seq`
 *   (> 0) only after the peer applies the final snapshot terminator frame and sends `Msg::Ack`.
 * - An older-schema peer has `held: true` (we hold our log rather than shipping a snapshot).
 * - An empty mesh (`head === 0`) has no session history to bootstrap.
 */
export function isPeerBootstrapping(sync: PeerSync | undefined): boolean {
  if (!sync) return false
  if (sync.held) return false
  if (sync.head <= 0) return false
  return sync.acked == null || sync.acked === 0
}

/** A chunked snapshot copy to this peer is running (`snapshot` is absent on engines that predate it). */
export function isSnapshotRunning(sync: PeerSync | undefined): boolean {
  return sync?.snapshot?.state === 'running'
}

/** The engine's "upgrade it" text when the peer's `Hello` lacks chunked snapshots; `null` when absent, null or blank. */
export function upgradeRequired(sync: PeerSync | undefined): string | null {
  const text = sync?.upgrade_required
  return text?.trim() ? text : null
}

/** A running copy's estimated total when it can scale a bar: positive and not already passed. */
function usableTotal(snap: SnapshotProgress): number | null {
  const total = snap.rows_total_est
  return total != null && total > 0 && total >= snap.rows_acked ? total : null
}

/** Percent (0–99, never 100 while it runs) of a running copy; `null` when not running or the total is unknown, zero, or already passed. */
export function snapshotPercent(sync: PeerSync | undefined): number | null {
  const snap = sync?.snapshot
  if (snap?.state !== 'running') return null
  const total = usableTotal(snap)
  return total === null ? null : Math.min(99, Math.max(0, Math.floor((snap.rows_acked / total) * 100)))
}

/** How far a running or failed copy got (0–99), to fill its bar; `null` when done, absent, or the total is unknown, zero, or already passed. */
export function snapshotFillPercent(sync: PeerSync | undefined): number | null {
  const snap = sync?.snapshot
  if (snap?.state !== 'running' && snap?.state !== 'failed') return null
  const total = usableTotal(snap)
  return total === null ? null : Math.min(99, Math.max(0, Math.floor((snap.rows_acked / total) * 100)))
}

export type PeerSyncBadge = { kind: 'upgrade' | 'copying' | 'failed'; text: string; tone: 'bad' | 'warn' }

/**
 * The chip a snapshot state puts on a peer, or `null` for nothing to say. `upgrade_required` beats the snapshot (it is why
 * the copy cannot run); a running copy beats the older `Syncing mesh history…` label; a finished copy is quiet.
 */
export function peerSyncBadge(sync: PeerSync | undefined): PeerSyncBadge | null {
  if (upgradeRequired(sync)) return { kind: 'upgrade', text: 'Upgrade required', tone: 'bad' }
  const state = sync?.snapshot?.state
  if (state === 'failed') return { kind: 'failed', text: 'Snapshot failed', tone: 'bad' }
  if (state !== 'running') return null
  const pct = snapshotPercent(sync)
  return { kind: 'copying', text: pct === null ? 'Copying history…' : `Copying history… ${pct}%`, tone: 'warn' }
}

const count = (n: number) => n.toLocaleString()
const clock = (iso: string): string | null => {
  const t = new Date(iso)
  return Number.isNaN(t.getTime()) ? null : `${String(t.getHours()).padStart(2, '0')}:${String(t.getMinutes()).padStart(2, '0')}`
}
const ackAge = (iso: string | null | undefined, now: number): string | null => {
  const t = iso ? Date.parse(iso) : Number.NaN
  return Number.isNaN(t) ? null : `last ack ${age(t, now)} ago`
}

/**
 * The numbers under a peer's copy: `left` is what was copied, `right` the rate and last ack (`null` when neither is known).
 * Running: `1,240,000 of ~2,000,000 rows · 310 chunks`. Failed: where it stopped and when it started. Done: when it finished.
 */
export function snapshotLine(sync: PeerSync | undefined, now: number): { left: string; right: string | null } | null {
  const snap = sync?.snapshot
  if (!snap) return null
  const total = usableTotal(snap)
  const rows = count(snap.rows_acked)
  if (snap.state === 'done') {
    const at = clock(snap.last_ack ?? snap.started) ?? clock(snap.started)
    return { left: `History copied${at ? ` ${at}` : ''} · ${rows} rows`, right: null }
  }
  if (snap.state === 'failed') {
    const at = clock(snap.started)
    return {
      left: `Stopped at ${total === null ? rows : `${rows} of ~${count(total)}`} rows${at ? ` · started ${at}` : ''}`,
      right: ackAge(snap.last_ack, now),
    }
  }
  const chunks = `${count(snap.chunks_acked)} ${snap.chunks_acked === 1 ? 'chunk' : 'chunks'}`
  const rate = snap.rows_per_sec != null ? `${count(Math.round(snap.rows_per_sec))} rows/s` : null
  return {
    left: total === null ? `${rows} rows · ${chunks} (total unknown)` : `${rows} of ~${count(total)} rows · ${chunks}`,
    right: [rate, ackAge(snap.last_ack, now)].filter(Boolean).join(' · ') || null,
  }
}

/** Index `sessions_sync()` rows by mesh peer id (`EngineId`). */
export function peerSyncById(rows: readonly PeerSync[] | undefined): Map<string, PeerSync> {
  const map = new Map<string, PeerSync>()
  if (!rows) return map
  for (const row of rows) map.set(row.peer, row)
  return map
}

/** Concise user-facing label for a bootstrapping peer. */
export function bootstrappingLabel(_sync?: PeerSync): string {
  return BOOTSTRAPPING_LABEL
}

/**
 * Poll `sessions_sync()` from memory. Degrades to an empty map on older/iOS engines without
 * `sessions_sync`. Polls every 3 s while any peer is bootstrapping or has a snapshot copy running, and every 30 s otherwise.
 */
export function usePeerSync(): {
  byPeer: Map<string, PeerSync>
  anyBootstrapping: boolean
  data: PeerSync[] | undefined
} {
  const supported = useQuerySupport(['sessions_sync'])
  const api = useApi()
  const { data } = useQuery({
    queryKey: peerSyncQueryKey,
    queryFn: () => (typeof api.sessions_sync === 'function' ? api.sessions_sync() : Promise.resolve([])),
    enabled: supported,
    refetchInterval: (query) => (query.state.data?.some((row) => isPeerBootstrapping(row) || isSnapshotRunning(row)) ? PEER_SYNC_BOOTSTRAPPING_MS : PEER_SYNC_IDLE_MS),
  })
  const byPeer = useMemo(() => peerSyncById(data), [data])
  const anyBootstrapping = useMemo(() => data?.some(isPeerBootstrapping) ?? false, [data])
  return { byPeer, anyBootstrapping, data }
}
