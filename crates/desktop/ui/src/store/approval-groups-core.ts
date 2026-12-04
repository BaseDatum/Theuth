// Pure same-tool approval grouping, sliding collect window, TOCTOU sealing, partial-decision retention,
// pattern extraction, selection helpers, and per-engine Zustand store (Design 239).
// Kept free of `@/lib/*` runtime imports so `engine-scope.tsx` can instantiate it without cycles.

import { type StoreApi, createStore } from 'zustand'
import type { ApprovalUxSettings } from '@/lib/approval-ux-wire'
import type { ApprovalBatchDecision } from '@/lib/secret-show-wire'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import type { ApprovalResolved } from '@/rpc/bindings/event.tools_2eapproval_2dresolved.output'
import { scoped } from './engine-scope'
import { rootSessionOf, secretReadsOf } from './secret-batch-core'

export type GroupableRisk = 'read_only' | 'mutating'

export type MemberOutcome = 'pending' | 'allowed' | 'denied' | 'dismissed' | 'timed_out'

export interface ApprovalGroupMember {
  approval: ApprovalRequested
  outcome: MemberOutcome
}

export interface ApprovalGroup {
  /** Stable key for React rendering, explanations, and Double (`group:<root>:<tool>:<risk>:<seq>`). */
  id: string
  rootSession: string
  tool: string
  risk: GroupableRisk
  /** All members in arrival/display order, including decided ones once activated (for State D). */
  members: ApprovalGroupMember[]
  /** Exact member approval IDs in display order. */
  ids: string[]
  openedAt: number
  lastArrivedAt: number
  closesAt: number
  /** Once true, no new arrivals may join this group (TOCTOU protection) and action buttons unlock. */
  sealed: boolean
  /** True once this group ever reached `min_group_size` (keeps partial-decision groups rendered until 0 pending remain). */
  activated: boolean
  /** True when created from a reconnect snapshot (already sealed). */
  snapshot: boolean
}

export interface ApprovalGroupState {
  groups: ApprovalGroup[]
  nextSeq: number
  /** Recorded outcomes from `tools.approval-resolved@1` so partial decisions retain allowed/denied/timed_out/dismissed. */
  outcomes: ReadonlyMap<string, MemberOutcome>
}

export function emptyApprovalGroupState(): ApprovalGroupState {
  return { groups: [], nextSeq: 1, outcomes: new Map() }
}

/**
 * Hardcoded safety invariant (Spec §B, Contract §4.2):
 * - Secret-read approvals belong exclusively to `secret-batch` (`secretReadsOf(a).length === 0`).
 * - Destructive calls are NEVER grouped.
 * - Always-ask and human-only calls are NEVER grouped.
 * - `share_publish` is NEVER grouped.
 */
export function isGroupableApproval(approval: ApprovalRequested): boolean {
  if (secretReadsOf(approval).length > 0) return false
  if (approval.risk !== 'read_only' && approval.risk !== 'mutating') return false
  if (approval.always_ask === true || approval.human_only === true) return false
  if (approval.tool === 'share_publish') return false
  return true
}

/** Map a wire `ApprovalResolved` event to a member outcome. */
export function outcomeFromResolved(
  ev: Pick<ApprovalResolved, 'decision' | 'timed_out' | 'dismissed'>,
): MemberOutcome {
  if (ev.timed_out) return 'timed_out'
  if (ev.dismissed) return 'dismissed'
  return ev.decision === 'allow' ? 'allowed' : 'denied'
}

/** Compute sliding collect-window close timestamp, capped so a steady burst cannot postpone sealing forever. */
export function computeGroupClosesAt(
  openedAt: number,
  lastArrivedAt: number,
  collectWindowMs: number,
): number {
  const idleMs = Math.max(0, collectWindowMs)
  if (idleMs === 0) return lastArrivedAt
  const maxMs = Math.max(idleMs * 4, 10_000)
  return Math.min(lastArrivedAt + idleMs, openedAt + maxMs)
}

/** Record an `ApprovalResolved` outcome in state, updating any matching group member in place. */
export function recordGroupResolution(
  state: ApprovalGroupState,
  ev: Pick<ApprovalResolved, 'id' | 'decision' | 'timed_out' | 'dismissed'>,
): ApprovalGroupState {
  const outcome = outcomeFromResolved(ev)
  const outcomes = new Map(state.outcomes)
  outcomes.set(ev.id, outcome)
  let groupsChanged = false
  const groups = state.groups.map((g) => {
    const idx = g.members.findIndex((m) => m.approval.id === ev.id)
    if (idx < 0 || g.members[idx]!.outcome === outcome) return g
    groupsChanged = true
    const members = g.members.slice()
    members[idx] = { ...members[idx]!, outcome }
    return { ...g, members }
  })
  return {
    ...state,
    outcomes,
    groups: groupsChanged ? groups : state.groups,
  }
}

/**
 * Pure state transition syncing pending approvals into same-tool, same-risk groups.
 * - Strictly disjoint from secret-read batches and excludes destructive / always_ask / human_only calls.
 * - Auto-seals any open group once `now >= closesAt`.
 * - Once activated (`>= min_group_size`), decided members are retained with their outcome until 0 pending remain.
 * - Late arrivals after sealing open a fresh group (`group:<root>:<tool>:<risk>:<seq>`).
 * - Snapshot approvals (absent from `arrived`) coalesce into one sealed group per `(root, tool, risk)`.
 */
export function syncApprovalGroups(
  state: ApprovalGroupState,
  approvals: readonly ApprovalRequested[],
  arrived: ReadonlyMap<string, number>,
  settings: Pick<ApprovalUxSettings, 'group_similar' | 'min_group_size' | 'collect_window_ms'>,
  now: number,
  resolveRoot?: (session: string) => string,
): ApprovalGroupState {
  if (!settings.group_similar) {
    return state.groups.length === 0 ? state : { groups: [], nextSeq: state.nextSeq, outcomes: new Map() }
  }

  const minSize = Math.max(2, Math.floor(settings.min_group_size))
  const eligible = approvals.filter(isGroupableApproval)
  const byId = new Map<string, ApprovalRequested>()
  for (const a of eligible) byId.set(a.id, a)

  let nextSeq = state.nextSeq
  let changed = false
  const groups: ApprovalGroup[] = []
  const assigned = new Set<string>()
  const keptOutcomeIds = new Set<string>()

  // 1. Update existing groups: refresh pending members, preserve outcomes on activated groups, auto-seal expired windows.
  for (const g of state.groups) {
    const nextMembers: ApprovalGroupMember[] = []
    let membersChanged = false

    for (const m of g.members) {
      const id = m.approval.id
      const current = byId.get(id)
      if (current) {
        assigned.add(id)
        if (current !== m.approval || m.outcome !== 'pending') {
          membersChanged = true
          nextMembers.push({ approval: current, outcome: 'pending' })
        } else {
          nextMembers.push(m)
        }
      } else if (g.activated) {
        // Group was already formed: preserve this member's decided outcome for State D partial progress.
        const recorded = m.outcome !== 'pending' ? m.outcome : (state.outcomes.get(id) ?? 'dismissed')
        keptOutcomeIds.add(id)
        if (recorded !== m.outcome) {
          membersChanged = true
          nextMembers.push({ ...m, outcome: recorded })
        } else {
          nextMembers.push(m)
        }
      } else {
        // Group never reached `min_group_size`: drop resolved member rather than keeping ghost history.
        membersChanged = true
      }
    }

    const pendingCount = nextMembers.filter((m) => m.outcome === 'pending').length
    if (pendingCount === 0) {
      changed = true
      continue
    }

    const shouldSeal = !g.sealed && now >= g.closesAt
    const nextActivated = g.activated || pendingCount >= minSize
    if (membersChanged || shouldSeal || nextActivated !== g.activated) {
      changed = true
      groups.push({
        ...g,
        members: nextMembers,
        ids: nextMembers.map((m) => m.approval.id),
        sealed: g.sealed || shouldSeal,
        activated: nextActivated,
      })
    } else {
      groups.push(g)
    }
  }

  // 2. Assign newly arrived eligible approvals (sorted by arrival timestamp so bursts coalesce cleanly).
  // Track buckets that were already sealed prior to this sync pass so late arrivals never mutate them (TOCTOU).
  const preSealed = new Set<string>()
  for (const g of groups) if (g.sealed) preSealed.add(g.id)

  const freshSnapshotByKey = new Map<string, ApprovalGroup>()
  const unassigned = eligible
    .filter((a) => !assigned.has(a.id))
    .sort((a, b) => (arrived.get(a.id) ?? Number.MAX_SAFE_INTEGER) - (arrived.get(b.id) ?? Number.MAX_SAFE_INTEGER))

  for (const a of unassigned) {
    assigned.add(a.id)
    changed = true

    const root = rootSessionOf(a, resolveRoot)
    const risk = a.risk as GroupableRisk
    const at = arrived.get(a.id)

    if (at === undefined) {
      // Snapshot / replay item: coalesce with other snapshot items of same (root, tool, risk), already sealed.
      const key = `${root}\0${a.tool}\0${risk}`
      const existingSnap = freshSnapshotByKey.get(key)
      if (existingSnap) {
        existingSnap.members = [...existingSnap.members, { approval: a, outcome: 'pending' }]
        existingSnap.ids = [...existingSnap.ids, a.id]
        existingSnap.activated = existingSnap.activated || existingSnap.members.length >= minSize
      } else {
        const snap: ApprovalGroup = {
          id: `group:${root}:${a.tool}:${risk}:${nextSeq++}`,
          rootSession: root,
          tool: a.tool,
          risk,
          members: [{ approval: a, outcome: 'pending' }],
          ids: [a.id],
          openedAt: now,
          lastArrivedAt: now,
          closesAt: now,
          sealed: true,
          activated: 1 >= minSize,
          snapshot: true,
        }
        freshSnapshotByKey.set(key, snap)
        preSealed.add(snap.id)
        groups.push(snap)
      }
      continue
    }

    // Live arrival: join the latest bucket matching (root, tool, risk) that was not pre-sealed and whose window was open when `a` arrived.
    let targetIndex = -1
    for (let i = groups.length - 1; i >= 0; i--) {
      const c = groups[i]!
      if (
        c.rootSession === root &&
        c.tool === a.tool &&
        c.risk === risk &&
        !preSealed.has(c.id) &&
        at < c.closesAt
      ) {
        targetIndex = i
        break
      }
    }

    if (targetIndex >= 0) {
      const prev = groups[targetIndex]!
      const openedAt = Math.min(prev.openedAt, at)
      const lastArrivedAt = Math.max(prev.lastArrivedAt, at)
      const closesAt = computeGroupClosesAt(openedAt, lastArrivedAt, settings.collect_window_ms)
      const nextMembers: ApprovalGroupMember[] = [...prev.members, { approval: a, outcome: 'pending' }]
      const pendingCount = nextMembers.filter((m) => m.outcome === 'pending').length
      groups[targetIndex] = {
        ...prev,
        members: nextMembers,
        ids: [...prev.ids, a.id],
        openedAt,
        lastArrivedAt,
        closesAt,
        sealed: now >= closesAt,
        activated: prev.activated || pendingCount >= minSize,
      }
    } else {
      const closesAt = computeGroupClosesAt(at, at, settings.collect_window_ms)
      groups.push({
        id: `group:${root}:${a.tool}:${risk}:${nextSeq++}`,
        rootSession: root,
        tool: a.tool,
        risk,
        members: [{ approval: a, outcome: 'pending' }],
        ids: [a.id],
        openedAt: at,
        lastArrivedAt: at,
        closesAt,
        sealed: now >= closesAt,
        activated: 1 >= minSize,
        snapshot: false,
      })
    }
  }

  // Prune outcomes for groups that have completely finished so the map stays bounded.
  let outcomes = state.outcomes
  if (outcomes.size > 0 && changed) {
    const pruned = new Map<string, MemberOutcome>()
    for (const [id, out] of outcomes) {
      if (keptOutcomeIds.has(id) || assigned.has(id)) pruned.set(id, out)
    }
    if (pruned.size !== outcomes.size) outcomes = pruned
  }

  return changed ? { groups, nextSeq, outcomes } : state
}

/** Active groups eligible to render as `ApprovalGroupCard`: activated (reached min size) and >= 1 pending member. */
export function activeApprovalGroups(state: ApprovalGroupState, minGroupSize = 3): ApprovalGroup[] {
  const minSize = Math.max(2, Math.floor(minGroupSize))
  return state.groups.filter(
    (g) => (g.activated || g.members.length >= minSize) && g.members.some((m) => m.outcome === 'pending'),
  )
}

/** Counts of pending / allowed / denied / dismissed / timed_out members in a group. */
export interface GroupProgressCounts {
  total: number
  pending: number
  allowed: number
  denied: number
  decided: number
}

export function groupCounts(group: ApprovalGroup): GroupProgressCounts {
  let pending = 0
  let allowed = 0
  let denied = 0
  for (const m of group.members) {
    if (m.outcome === 'pending') pending++
    else if (m.outcome === 'allowed') allowed++
    else denied++
  }
  const total = group.members.length
  return { total, pending, allowed, denied, decided: total - pending }
}

/** Seconds remaining until a collecting group's window closes (`0` when sealed or elapsed). */
export function groupWindowSecsLeft(group: ApprovalGroup, now: number): number {
  if (group.sealed) return 0
  return Math.max(0, Math.ceil((group.closesAt - now) / 1000))
}

/** Formatted seconds remaining (e.g. `1.5` or `1`) for the collecting banner. */
export function groupWindowSecsLabel(group: ApprovalGroup, now: number): string {
  if (group.sealed) return '0'
  const ms = Math.max(0, group.closesAt - now)
  if (ms === 0) return '0'
  const secs = ms / 1000
  return secs >= 1 ? String(Math.ceil(secs)) : secs.toFixed(1)
}

// ---- Pattern extraction & chips --------------------------------------------------------------------------

const ENV_ASSIGN_RE = /^[A-Za-z_][A-Za-z0-9_]*=/
const LEADING_CD_RE = /^cd\s+(?:'[^']*'|"[^"]*"|\S+)\s*(?:&&|;)\s*/

/**
 * Extract a short grouping pattern from a tool call (mirrors `crates/double/src/class.rs` `shell_shape`):
 * - `shell`: strips leading `cd … &&` / `VAR=val`, returns first 1–2 non-flag tokens (e.g. `cargo test`, `cargo clippy`, `rm`, `curl`).
 * - `http_request`: `<METHOD>` or `<METHOD> <host>`.
 * - Other tools: identifying argument value or tool name.
 */
export function callPattern(tool: string, args: unknown): string {
  if (typeof args === 'object' && args !== null && !Array.isArray(args)) {
    const obj = args as Record<string, unknown>
    if (tool === 'shell' && typeof obj.command === 'string') {
      let cmd = obj.command.trim()
      while (LEADING_CD_RE.test(cmd)) cmd = cmd.replace(LEADING_CD_RE, '').trim()
      const tokens = cmd.split(/\s+/).filter(Boolean)
      let i = 0
      while (i < tokens.length && ENV_ASSIGN_RE.test(tokens[i]!)) i++
      const first = tokens[i]
      if (!first) return tool
      const second = tokens[i + 1]
      if (
        second &&
        !second.startsWith('-') &&
        !second.includes('/') &&
        !second.includes('://') &&
        !second.startsWith('.') &&
        !second.startsWith('~') &&
        !/^[|&;<>]/.test(second)
      ) {
        return `${first} ${second}`
      }
      return first
    }
    if (tool === 'http_request' && typeof obj.method === 'string') {
      const method = obj.method.toUpperCase()
      if (typeof obj.url === 'string') {
        try {
          return `${method} ${new URL(obj.url).host}`
        } catch {
          return method
        }
      }
      return method
    }
    for (const key of ['action', 'operation', 'subcommand', 'kind', 'method']) {
      const val = obj[key]
      if (typeof val === 'string' && val.trim().length > 0 && val.length <= 32) {
        return `${tool} ${val.trim()}`
      }
    }
  }
  return tool
}

export interface PatternCount {
  pattern: string
  count: number
}

/** Count members by pattern, sorted by descending count (tie-broken by first appearance). */
export function patternCounts(members: readonly ApprovalGroupMember[]): PatternCount[] {
  const counts = new Map<string, number>()
  for (const m of members) {
    const p = callPattern(m.approval.tool, m.approval.args)
    counts.set(p, (counts.get(p) ?? 0) + 1)
  }
  return [...counts.entries()]
    .map(([pattern, count]) => ({ pattern, count }))
    .sort((a, b) => b.count - a.count)
}

// ---- Selection & Decision helpers ------------------------------------------------------------------------

export type GroupDecisionMode =
  | 'allow_all'
  | 'deny_all'
  | 'allow_routine_deny_flagged'
  | 'allow_selected'
  | 'deny_unselected'

/**
 * Build the `resolve_approval_batch` decision payload for pending members of a group.
 * Already-decided members are never included.
 */
export function buildGroupDecisions(
  members: readonly ApprovalGroupMember[],
  opts: {
    mode: GroupDecisionMode
    selectedIds?: ReadonlySet<string>
    flaggedIds?: ReadonlySet<string>
  },
): ApprovalBatchDecision[] {
  const pending = members.filter((m) => m.outcome === 'pending')
  switch (opts.mode) {
    case 'allow_all':
      return pending.map((m) => ({ id: m.approval.id, decision: 'allow', reason: null }))
    case 'deny_all':
      return pending.map((m) => ({ id: m.approval.id, decision: 'deny', reason: null }))
    case 'allow_routine_deny_flagged': {
      const flagged = opts.flaggedIds ?? new Set<string>()
      return pending.map((m) =>
        flagged.has(m.approval.id)
          ? { id: m.approval.id, decision: 'deny', reason: 'flagged outlier denied by owner' }
          : { id: m.approval.id, decision: 'allow', reason: null },
      )
    }
    case 'allow_selected': {
      const selected = opts.selectedIds ?? new Set<string>()
      return pending
        .filter((m) => selected.has(m.approval.id))
        .map((m) => ({ id: m.approval.id, decision: 'allow', reason: null }))
    }
    case 'deny_unselected': {
      const selected = opts.selectedIds ?? new Set<string>()
      return pending
        .filter((m) => !selected.has(m.approval.id))
        .map((m) => ({ id: m.approval.id, decision: 'deny', reason: 'excluded by owner' }))
    }
  }
}

/** Select all pending member IDs matching a specific pattern. */
export function memberIdsByPattern(
  members: readonly ApprovalGroupMember[],
  pattern: string,
): string[] {
  return members
    .filter((m) => m.outcome === 'pending' && callPattern(m.approval.tool, m.approval.args) === pattern)
    .map((m) => m.approval.id)
}

/** Select all pending member IDs belonging to a specific session (agent). */
export function memberIdsByAgent(
  members: readonly ApprovalGroupMember[],
  sessionId: string,
): string[] {
  return members
    .filter((m) => m.outcome === 'pending' && m.approval.session === sessionId)
    .map((m) => m.approval.id)
}

// ---- Per-engine reactive store ---------------------------------------------------------------------------

export interface ApprovalGroupStore {
  state: ApprovalGroupState
  sync(
    approvals: readonly ApprovalRequested[],
    arrived: ReadonlyMap<string, number>,
    settings: Pick<ApprovalUxSettings, 'group_similar' | 'min_group_size' | 'collect_window_ms'>,
    now: number,
    resolveRoot?: (session: string) => string,
  ): void
  recordResolution(ev: Pick<ApprovalResolved, 'id' | 'decision' | 'timed_out' | 'dismissed'>): void
  reset(): void
}

export type ApprovalGroupApi = StoreApi<ApprovalGroupStore>

export const createApprovalGroups = (): ApprovalGroupApi =>
  createStore<ApprovalGroupStore>()((set) => ({
    state: emptyApprovalGroupState(),
    sync: (approvals, arrived, settings, now, resolveRoot) =>
      set((s) => {
        const next = syncApprovalGroups(s.state, approvals, arrived, settings, now, resolveRoot)
        return next === s.state ? s : { state: next }
      }),
    recordResolution: (ev) =>
      set((s) => ({
        state: recordGroupResolution(s.state, ev),
      })),
    reset: () => set({ state: emptyApprovalGroupState() }),
  }))

export const useApprovalGroupStore = scoped((st) => st.approvalGroups)
