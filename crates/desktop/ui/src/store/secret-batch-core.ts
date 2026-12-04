// Pure secret-read approval batch grouping, windowing, TOCTOU sealing, and per-engine Zustand store.
// Kept free of `@/lib/*` runtime imports so `engine-scope.tsx` can create the per-engine store without cycles.

import { type StoreApi, createStore } from 'zustand'
import type {
  ApprovalBatchDecision,
  ApprovalWithSecrets,
  SecretReadRef,
  SecretSourceKind,
  SecretUxSettings,
} from '@/lib/secret-show-wire'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import { scoped } from './engine-scope'

/** Minimum pending secret-read approvals required before upgrading from ApprovalCard to BatchApprovalCard. */
export const BATCH_MIN_APPROVALS = 2

export interface SecretChip {
  id: string
  label: string
  source: SecretSourceKind
  conn: string | null
  /** Number of distinct calls in the batch that read this secret. */
  count: number
}

export interface BatchCallState {
  approval: ApprovalRequested
  secretReads: SecretReadRef[]
  willRun: boolean
}

export interface SecretApprovalBatch {
  /** Stable key for React rendering and sealing (`batch:<root>:<seq>`). */
  id: string
  rootSession: string
  approvals: ApprovalRequested[]
  /** Exact approval IDs rendered in this batch (frozen once `sealed`). */
  ids: string[]
  openedAt: number
  lastArrivedAt: number
  closesAt: number
  /** Once true, no new arrivals may join this bucket (TOCTOU protection). */
  sealed: boolean
  /** True when created from a reconnect snapshot (no live arrival timestamps). */
  snapshot: boolean
}

export interface BatchState {
  buckets: SecretApprovalBatch[]
  nextSeq: number
}

export function emptyBatchState(): BatchState {
  return { buckets: [], nextSeq: 1 }
}

/** Extract the additive `secret_reads` array from an approval event (empty for non-secret approvals). */
export function secretReadsOf(approval: ApprovalRequested): SecretReadRef[] {
  const reads = (approval as ApprovalWithSecrets).secret_reads
  return Array.isArray(reads) ? reads : []
}

/** Root session for grouping: explicit `root_session` from engine, else resolver/fallback to `approval.session`. */
export function rootSessionOf(approval: ApprovalRequested, resolveRoot?: (session: string) => string): string {
  const root = (approval as ApprovalWithSecrets).root_session
  if (typeof root === 'string' && root.length > 0) return root
  return resolveRoot ? resolveRoot(approval.session) : approval.session
}

/** Compute window close timestamp: idle delay after last arrival, capped by max duration from first arrival.
 * When `collectWindowMs` (shared `tools.approval_ux.collect_window_ms`) is provided, it overrides `batch_idle_secs`. */
export function computeClosesAt(
  openedAt: number,
  lastArrivedAt: number,
  settings: Pick<SecretUxSettings, 'batch_idle_secs' | 'batch_max_secs'>,
  collectWindowMs?: number,
): number {
  const idleMs = collectWindowMs !== undefined ? Math.max(0, collectWindowMs) : Math.max(0, settings.batch_idle_secs) * 1000
  const maxMs = Math.max(idleMs, Math.max(0, settings.batch_max_secs) * 1000)
  return Math.min(lastArrivedAt + idleMs, openedAt + maxMs)
}

/**
 * Pure state transition syncing pending approvals into per-root secret-read buckets.
 * - Drops resolved/missing approvals and empties zero-length buckets.
 * - Auto-seals any open bucket once `now >= closesAt`.
 * - Adds new live secret-read approvals to an existing unsealed bucket for their root session if its window is still open;
 *   otherwise opens a new bucket (preventing TOCTOU mutation of a sealed card).
 * - Snapshot approvals (absent from `arrived`) arriving together for the same root session coalesce into one sealed bucket.
 */
export function syncSecretBatches(
  state: BatchState,
  approvals: readonly ApprovalRequested[],
  arrived: ReadonlyMap<string, number>,
  settings: Pick<SecretUxSettings, 'batch_approvals_enabled' | 'batch_idle_secs' | 'batch_max_secs'>,
  now: number,
  resolveRoot?: (session: string) => string,
  collectWindowMs?: number,
): BatchState {
  if (!settings.batch_approvals_enabled) {
    return state.buckets.length === 0 ? state : { buckets: [], nextSeq: state.nextSeq }
  }

  const secretApprovals = approvals.filter((a) => secretReadsOf(a).length > 0)
  const byId = new Map<string, ApprovalRequested>()
  for (const a of secretApprovals) byId.set(a.id, a)

  let nextSeq = state.nextSeq
  let changed = false
  const buckets: SecretApprovalBatch[] = []
  const assigned = new Set<string>()

  // 1. Prune resolved approvals and seal expired windows on existing buckets.
  for (const b of state.buckets) {
    const kept: ApprovalRequested[] = []
    for (const id of b.ids) {
      const current = byId.get(id)
      if (current) {
        kept.push(current)
        assigned.add(id)
      }
    }
    if (kept.length === 0) {
      changed = true
      continue
    }
    const pruned = kept.length !== b.ids.length
    const shouldSeal = !b.sealed && now >= b.closesAt
    const updated = pruned || shouldSeal || kept.some((a, i) => a !== b.approvals[i])
    if (updated) {
      changed = true
      buckets.push({
        ...b,
        approvals: kept,
        ids: kept.map((a) => a.id),
        sealed: b.sealed || shouldSeal,
      })
    } else {
      buckets.push(b)
    }
  }

  // 2. Assign newly arrived secret-read approvals.
  // Group unassigned snapshot items created in this pass by root session so reconnect snapshots become one sealed bucket.
  const freshSnapshotByRoot = new Map<string, SecretApprovalBatch>()

  for (const a of secretApprovals) {
    if (assigned.has(a.id)) continue
    assigned.add(a.id)
    changed = true

    const root = rootSessionOf(a, resolveRoot)
    const at = arrived.get(a.id)

    if (at === undefined) {
      // Snapshot / replay item: coalesce with other snapshot items of the same root in this sync pass, already sealed.
      const existingSnap = freshSnapshotByRoot.get(root)
      if (existingSnap) {
        existingSnap.approvals = [...existingSnap.approvals, a]
        existingSnap.ids = [...existingSnap.ids, a.id]
      } else {
        const snap: SecretApprovalBatch = {
          id: `batch:${root}:${nextSeq++}`,
          rootSession: root,
          approvals: [a],
          ids: [a.id],
          openedAt: now,
          lastArrivedAt: now,
          closesAt: now,
          sealed: true,
          snapshot: true,
        }
        freshSnapshotByRoot.set(root, snap)
        buckets.push(snap)
      }
      continue
    }

    // Live arrival: join the latest unsealed bucket for this root if its window has not closed yet.
    let targetIndex = -1
    for (let i = buckets.length - 1; i >= 0; i--) {
      const candidate = buckets[i]!
      if (candidate.rootSession === root && !candidate.sealed && now < candidate.closesAt) {
        targetIndex = i
        break
      }
    }

    if (targetIndex >= 0) {
      const prev = buckets[targetIndex]!
      const openedAt = Math.min(prev.openedAt, at)
      const lastArrivedAt = Math.max(prev.lastArrivedAt, at)
      const closesAt = computeClosesAt(openedAt, lastArrivedAt, settings, collectWindowMs)
      const sealed = now >= closesAt
      buckets[targetIndex] = {
        ...prev,
        approvals: [...prev.approvals, a],
        ids: [...prev.ids, a.id],
        openedAt,
        lastArrivedAt,
        closesAt,
        sealed,
      }
    } else {
      const closesAt = computeClosesAt(at, at, settings, collectWindowMs)
      buckets.push({
        id: `batch:${root}:${nextSeq++}`,
        rootSession: root,
        approvals: [a],
        ids: [a.id],
        openedAt: at,
        lastArrivedAt: at,
        closesAt,
        sealed: now >= closesAt,
        snapshot: false,
      })
    }
  }

  return changed ? { buckets, nextSeq } : state
}

/** Seal a specific batch immediately (e.g., on first chip toggle or action button click). */
export function sealSecretBatch(state: BatchState, batchId: string): BatchState {
  let changed = false
  const buckets = state.buckets.map((b) => {
    if (b.id !== batchId || b.sealed) return b
    changed = true
    return { ...b, sealed: true }
  })
  return changed ? { ...state, buckets } : state
}

/** Batches eligible to render as `BatchApprovalCard` (Owner decision #2: strictly >= 2 pending approvals). */
export function activeSecretBatches(state: BatchState): SecretApprovalBatch[] {
  return state.buckets.filter((b) => b.approvals.length >= BATCH_MIN_APPROVALS)
}

/** Distinct secret chips across a batch's calls, preserving first-seen order and counting distinct calls per secret. */
export function computeChips(approvals: readonly ApprovalRequested[]): SecretChip[] {
  const byId = new Map<string, SecretChip>()
  for (const a of approvals) {
    const seenInCall = new Set<string>()
    for (const ref of secretReadsOf(a)) {
      if (seenInCall.has(ref.id)) continue
      seenInCall.add(ref.id)
      const existing = byId.get(ref.id)
      if (existing) existing.count += 1
      else byId.set(ref.id, { id: ref.id, label: ref.label, source: ref.source, conn: ref.conn, count: 1 })
    }
  }
  return [...byId.values()]
}

/** Per-call run/deny eligibility: a call runs ONLY if EVERY secret it reads is currently selected. */
export function computeCallStates(
  approvals: readonly ApprovalRequested[],
  selectedSecretIds: ReadonlySet<string>,
): BatchCallState[] {
  return approvals.map((approval) => {
    const secretReads = secretReadsOf(approval)
    const willRun = secretReads.length > 0 && secretReads.every((ref) => selectedSecretIds.has(ref.id))
    return { approval, secretReads, willRun }
  })
}

/** Build the exact `resolve_approval_batch` decision payload for the currently rendered batch approvals. */
export function buildBatchDecisions(
  approvals: readonly ApprovalRequested[],
  selectedSecretIds: ReadonlySet<string>,
  mode: 'selected' | 'all' | 'deny_all',
): ApprovalBatchDecision[] {
  if (mode === 'all') {
    return approvals.map((a) => ({ id: a.id, decision: 'allow', reason: null }))
  }
  if (mode === 'deny_all') {
    return approvals.map((a) => ({ id: a.id, decision: 'deny', reason: null }))
  }
  return computeCallStates(approvals, selectedSecretIds).map(({ approval, willRun }) => ({
    id: approval.id,
    decision: willRun ? 'allow' : 'deny',
    reason: willRun ? null : 'excluded by owner',
  }))
}

/** Seconds remaining until a collecting batch window closes (`0` when sealed or elapsed). */
export function batchWindowSecsLeft(batch: SecretApprovalBatch, now: number): number {
  if (batch.sealed) return 0
  return Math.max(0, Math.ceil((batch.closesAt - now) / 1000))
}

/** Seconds elapsed since the batch opened (for the collecting banner). */
export function batchWindowElapsedSecs(batch: SecretApprovalBatch, now: number): number {
  return Math.max(0, Math.round((now - batch.openedAt) / 1000))
}

// ---- Per-engine reactive store ---------------------------------------------------------------------------

export type SecretBatchStore = {
  state: BatchState
  sync(
    approvals: readonly ApprovalRequested[],
    arrived: ReadonlyMap<string, number>,
    settings: SecretUxSettings,
    now: number,
    resolveRoot?: (session: string) => string,
    collectWindowMs?: number,
  ): void
  seal(batchId: string): void
  reset(): void
}

export type SecretBatchApi = StoreApi<SecretBatchStore>

/** Per-engine secret-read approval batches (31 §7.4, scoped alongside `approvals`). */
export const createSecretBatches = (): SecretBatchApi =>
  createStore<SecretBatchStore>()((set) => ({
    state: emptyBatchState(),
    sync: (approvals, arrived, settings, now, resolveRoot, collectWindowMs) =>
      set((s) => {
        const next = syncSecretBatches(s.state, approvals, arrived, settings, now, resolveRoot, collectWindowMs)
        return next === s.state ? s : { state: next }
      }),
    seal: (batchId) =>
      set((s) => {
        const next = sealSecretBatch(s.state, batchId)
        return next === s.state ? s : { state: next }
      }),
    reset: () => set({ state: emptyBatchState() }),
  }))

export const useSecretBatchStore = scoped((st) => st.secretBatches)
