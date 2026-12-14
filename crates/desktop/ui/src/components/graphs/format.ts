import { ownerLabel } from '@/components/tasks/helpers'
import type { Task, TaskEvent } from '@/rpc/bindings/method.roster.output'
import type { GraphSpec, GraphStatus, GraphSummary, Predicate, StageAction, Transition, TreeSpec } from '@/rpc/bindings/method.tasks.output'

export const FREEFORM = 'freeform'
export const MANAGER_STAGE = '@manager'
export const END_STAGE = 'end'

export interface ParsedGraphPin {
  name: string
  version: number | null
}

/** Parse `Task.graph` (`"software-feature@3"`, `"simple@0"`, or `null`/`"freeform"` -> `null`). */
export function parseGraphPin(pin: string | null | undefined): ParsedGraphPin | null {
  if (!pin) return null
  const trimmed = pin.trim()
  if (!trimmed || trimmed === FREEFORM) return null
  const at = trimmed.lastIndexOf('@')
  if (at > 0) {
    const name = trimmed.slice(0, at)
    const verStr = trimmed.slice(at + 1)
    const version = /^\d+$/.test(verStr) ? Number(verStr) : null
    if (name === FREEFORM) return null
    return { name, version }
  }
  return { name: trimmed, version: null }
}

/** `true` when the task runs on a non-freeform execution graph. */
export function isGraphTask(task: Pick<Task, 'graph'>): boolean {
  return parseGraphPin(task.graph) !== null
}

export interface StageChipModel {
  graphName: string
  stage: string | null
  roundCount: number
  text: string
  tone: 'manager' | 'end' | 'active' | 'pending'
  title: string
}

/**
 * Derive the compact stage chip shown on board cards and 214 task graph nodes (243 D18).
 * Returns `null` for freeform tasks so freeform cards stay completely unchanged.
 */
export function stageChipModel(task: Pick<Task, 'graph' | 'stage' | 'rounds'>): StageChipModel | null {
  const pin = parseGraphPin(task.graph)
  if (!pin) return null
  const stage = task.stage ?? null
  const rounds = task.rounds ?? {}
  const entries = Object.entries(rounds).filter(([, count]) => count > 0)

  let roundCount = 0
  if (stage) {
    // Prefer rounds on back edges outgoing from or entering the current stage.
    for (const [edge, count] of entries) {
      const [from, to] = edge.split('>')
      if (from === stage || to === stage) {
        roundCount = Math.max(roundCount, count)
      }
    }
  }

  const roundsSummary = entries.length > 0 ? ` · rounds: ${entries.map(([k, v]) => `${k.replace('>', ' → ')} (${v})`).join(', ')}` : ''
  const title = `Graph ${task.graph}${stage ? ` · stage ${stage}` : ' · not started'}${roundsSummary}`

  if (!stage) {
    return {
      graphName: pin.name,
      stage: null,
      roundCount: 0,
      text: pin.name,
      tone: 'pending',
      title,
    }
  }

  const tone = stage === MANAGER_STAGE ? 'manager' : stage === END_STAGE ? 'end' : 'active'
  const text = roundCount > 0 ? `${stage} · r${roundCount}` : stage
  return {
    graphName: pin.name,
    stage,
    roundCount,
    text,
    tone,
    title,
  }
}

export interface StatusInfo {
  status: GraphStatus
  label: string
  fileable: boolean
  canApprove: boolean
  canDiscard: boolean
  discardLabel: string
}

/** Display metadata and capability flags for a graph summary row. */
export function statusInfo(summary: GraphSummary): StatusInfo {
  const { status, latest_version } = summary
  switch (status) {
    case 'builtin':
      return {
        status,
        label: 'Built-in',
        fileable: true,
        canApprove: false,
        canDiscard: false,
        discardLabel: 'Discard',
      }
    case 'approved':
      return {
        status,
        label: latest_version != null ? `Approved v${latest_version}` : 'Approved',
        fileable: true,
        canApprove: false,
        canDiscard: false,
        discardLabel: 'Discard',
      }
    case 'draft':
      return {
        status,
        label: 'Draft',
        fileable: false,
        canApprove: true,
        canDiscard: true,
        discardLabel: 'Discard draft',
      }
    case 'pending':
      return {
        status,
        label: latest_version != null ? `Pending edit (v${latest_version})` : 'Pending',
        fileable: latest_version !== null || summary.builtin,
        canApprove: true,
        canDiscard: true,
        discardLabel: latest_version !== null ? `Revert to v${latest_version}` : 'Discard',
      }
    case 'broken':
      return {
        status,
        label: 'Broken',
        fileable: false,
        canApprove: false,
        canDiscard: true,
        discardLabel: latest_version !== null ? `Revert to v${latest_version}` : 'Discard',
      }
  }
}

/** Human-readable rendering of one D4 predicate. */
export function formatPredicate(p: Predicate): string {
  switch (p.kind) {
    case 'exit_ok':
      return 'exit_ok'
    case 'exit_fail':
      return 'exit_fail'
    case 'exit':
      return `exit [${p.codes.join(', ')}]`
    case 'done':
      return 'done'
    case 'accept':
      return 'accept'
    case 'send_back':
      return 'send_back'
    case 'checks_done':
      return 'checks_done'
    case 'set':
      return `set:${p.field}`
    case 'round_below':
      return `round < ${p.n}`
    case 'approve':
      return 'approve'
    case 'refuse':
      return 'refuse'
    case 'always':
      return 'always'
  }
}

export function formatWhen(when: readonly Predicate[]): string {
  if (when.length === 0) return 'always'
  return when.map(formatPredicate).join(' & ')
}

export function formatTransitionLabel(tr: Transition, roundCount = 0): string {
  const base = formatWhen(tr.when)
  const parts = [base]
  if (roundCount > 0 && tr.limit != null) {
    parts.push(`${roundCount}/${tr.limit}`)
  } else if (roundCount > 0) {
    parts.push(`${roundCount}×`)
  } else if (tr.limit != null) {
    parts.push(`≤${tr.limit}`)
  }
  if (tr.limit != null && tr.over && tr.over !== 'manager') {
    parts.push(`over → ${tr.over}`)
  }
  return parts.join(' · ')
}

export function formatDurationSecs(secs: number): string {
  if (secs % 3600 === 0 && secs >= 3600) return `${secs / 3600}h`
  if (secs % 60 === 0 && secs >= 60) return `${secs / 60}m`
  return `${secs}s`
}

export function formatAction(action: StageAction): { kind: string; summary: string; detail: string | null } {
  switch (action.kind) {
    case 'run': {
      const bits: string[] = []
      if (action.cwd) bits.push(action.cwd.kind === 'tree' ? 'cwd: tree' : `cwd: ${action.cwd.path}`)
      if (action.timeout_secs) bits.push(`timeout ${formatDurationSecs(action.timeout_secs)}`)
      if (action.environments && action.environments.length > 0) bits.push(`env: ${action.environments.join(', ')}`)
      return {
        kind: 'run',
        summary: action.run,
        detail: bits.length > 0 ? bits.join(' · ') : null,
      }
    }
    case 'worktree':
      return {
        kind: 'worktree',
        summary: `${action.repo} @ ${action.ref}`,
        detail: 'git worktree',
      }
    case 'cleanup':
      return {
        kind: 'cleanup',
        summary: 'Remove stage tree',
        detail: null,
      }
  }
}

export function formatTree(tree: TreeSpec | null | undefined): string | null {
  if (!tree) return null
  return tree.kind === 'new' ? 'tree: new' : `tree: same as ${tree.stage}`
}

/**
 * Derive per-stage holder labels from `task_events` (`field === "stage"` + `field === "holder"`),
 * explicit `task.assign`, and the task's current `owner`/`reviewer`.
 */
export function deriveStageHolders(task: Task, events: readonly TaskEvent[], spec?: GraphSpec | null): Map<string, string> {
  const holders = new Map<string, string>()

  // 1. Explicit filing assignments (`assign: { role -> Owner }`).
  if (spec && task.assign) {
    for (const st of spec.stages) {
      const assigned = st.role ? task.assign[st.role] : undefined
      if (assigned) {
        holders.set(st.id, ownerLabel(assigned))
      } else if (st.role === 'user') {
        holders.set(st.id, 'you')
      }
    }
  }

  // 2. Actual resolved holders recorded in `task_events` (chronological, newest wins per stage).
  let curStage: string | null = null
  for (const e of events) {
    if (e.field === 'stage') {
      curStage = e.after ?? null
    } else if (e.field === 'holder' && curStage && e.after) {
      if (e.after.startsWith('no holder for role ')) continue
      const idx = e.after.indexOf(' (role ')
      const who = idx >= 0 ? e.after.slice(0, idx) : e.after
      if (who) {
        holders.set(curStage, who === 'user' ? 'you' : who)
      }
    }
  }

  // 3. Current stage fallback from `task.owner` / `task.reviewer`.
  if (task.stage && !holders.has(task.stage)) {
    if (task.stage === MANAGER_STAGE) {
      holders.set(MANAGER_STAGE, ownerLabel(task.owner))
    } else if (task.stage !== END_STAGE) {
      const stageSpec = spec?.stages.find((s) => s.id === task.stage)
      if (stageSpec?.action) {
        holders.set(task.stage, 'system')
      } else if (stageSpec?.verdict) {
        holders.set(task.stage, ownerLabel(task.reviewer ?? task.owner))
      } else if (stageSpec?.role === 'user') {
        holders.set(task.stage, 'you')
      } else {
        holders.set(task.stage, ownerLabel(task.owner))
      }
    }
  }

  return holders
}

/** Label of whoever currently holds the task's active stage. */
export function currentHolderLabel(task: Task, events: readonly TaskEvent[], spec?: GraphSpec | null): string | null {
  if (!task.stage) return ownerLabel(task.owner)
  if (task.stage === END_STAGE) return null
  const map = deriveStageHolders(task, events, spec)
  const found = map.get(task.stage)
  if (found) return found
  if (task.stage === MANAGER_STAGE) return ownerLabel(task.owner)
  const stageSpec = spec?.stages.find((s) => s.id === task.stage)
  if (stageSpec?.action) return 'system'
  if (stageSpec?.verdict) return ownerLabel(task.reviewer ?? task.owner)
  return ownerLabel(task.owner)
}

export interface RoundRow {
  key: string
  from: string
  to: string
  count: number
  limit: number | null
  over: string | null
}

/** Pair `task.rounds` (`"gate>build": 1`) with limits from `spec` when available. */
export function roundRows(rounds: Record<string, number> | undefined, spec?: GraphSpec | null): RoundRow[] {
  if (!rounds) return []
  const limits = new Map<string, { limit: number | null; over: string | null }>()
  if (spec) {
    for (const st of spec.stages) {
      for (const tr of st.next) {
        limits.set(`${st.id}>${tr.to}`, { limit: tr.limit ?? null, over: tr.over ?? null })
      }
    }
  }
  return Object.entries(rounds)
    .filter(([, count]) => count > 0)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([key, count]) => {
      const [from = key, to = ''] = key.split('>')
      const meta = limits.get(key)
      return {
        key,
        from,
        to,
        count,
        limit: meta?.limit ?? null,
        over: meta?.over ?? null,
      }
    })
}

export interface DiffLine {
  kind: 'header' | 'hunk' | 'add' | 'del' | 'ctx'
  text: string
}

/** Parse a unified diff string into typed lines for themed rendering. */
export function parseUnifiedDiff(diff: string): DiffLine[] {
  return diff.split('\n').map((line) => {
    if (line.startsWith('--- ') || line.startsWith('+++ ')) return { kind: 'header', text: line }
    if (line.startsWith('@@')) return { kind: 'hunk', text: line }
    if (line.startsWith('+')) return { kind: 'add', text: line }
    if (line.startsWith('-')) return { kind: 'del', text: line }
    return { kind: 'ctx', text: line }
  })
}
