import { withGaps } from '@/lib/time'
import type { AgentInfo } from '@/store/ui-events'
import type { Prompt } from '@/store/approvals'
import type { ApprovalGroup } from '@/store/approval-groups-core'
import { BATCH_MIN_APPROVALS, type SecretApprovalBatch } from '@/store/secret-batch'
import type { Entry } from '@/store/sessions'
import type { ElementFormRequested } from '@/lib/element-form-wire'
import { foldRuns, type Run } from './ToolRunCard'
import { type ActivityItem, firstEntry, foldActivity, type FoldedItem, isActivityGroup } from './ActivityGroupCard'

export type Row =
  | { key: string; entry: Entry; prompts: Prompt[] | null }
  | { key: string; run: Run; prompts: Prompt[] | null }
  /** Two or more consecutive non-prose activity rows collapsed into one outer group row. */
  | { key: string; activity: ActivityItem[]; prompts: Prompt[] | null }
  /** A prompt with no row of its own, appended after the last entry: `from` names the child session it belongs to. */
  | { key: string; prompt: Prompt; from?: AgentInfo }
  /** Batched secret-read approvals (>= 2 pending calls coalesced into one card). */
  | { key: string; batch: SecretApprovalBatch }
  /** 239: grouped same-tool read_only / mutating approvals (>= min_group_size calls). */
  | { key: string; group: ApprovalGroup }
  /** 209 §4.10: a child session's form card (its tool row is in the child's transcript), labelled with the child. */
  | { key: string; form: ElementFormRequested; from: AgentInfo }
  /** `1 h 12 min later · 15:15` between two rows at least an hour apart (74 §5). */
  | { key: string; gap: string }

/** `at` of a row: the entry's, or the first entry's of a folded run/activity group; a loose prompt has none. */
export const rowAt = (row: Row): number | undefined =>
  'entry' in row
    ? row.entry.at
    : 'run' in row
      ? row.run[0]?.at
      : 'activity' in row
        ? firstEntry(row.activity[0])?.at
        : undefined

/** 103 F4: a decision raised by `escalate` is an `ask_user` whose one question carries the `decision:<id>` key
 * (`tasks/src/lib.rs ask_user`; the ask's own id is a plain uuid). Same test as `AskCard.tsx decisionKey`. */
export const isDecision = (prompt: Prompt): boolean =>
  prompt.type === 'AskRequested' && prompt.questions.length === 1 && prompt.questions[0]!.id.startsWith('decision:')

/**
 * Entries (consecutive tool calls folded into one run row when `collapse`, 70, a `python` call and its runtime calls always into one group, adjacent groups (and with `collapse` the runs beside them) into one fold; `pinned` thinking blocks never fold,
 * `foldRuns`), each with the prompts waiting on its (unfinished, same-named) tool call. 114 (Sky's D1 + 16:55 correction):
 * - a decision ask is never a chat card: the desk's `escalate` tool row is the awareness and `/attention` is where it is
 *   answered — it is dropped here;
 * - every other prompt with no such row (a subagent's prompt, 19 §3.4: `children` is the session's subtree, labelled with
 *   the child; a loose ask) is appended after the last entry, in `pending` order, so an open approval or question is
 *   never lost in the transcript after a reload.
 * A child session's pending form card (209 §4.10, `forms`) is appended the same way, after the prompts.
 */
export function buildRows(
  entries: Entry[],
  pending: Prompt[],
  session: string,
  children: Record<string, AgentInfo> | undefined,
  collapse: boolean,
  pinned?: ReadonlySet<string>,
  forms: readonly ElementFormRequested[] = [],
  batches: readonly SecretApprovalBatch[] = [],
  groups: readonly ApprovalGroup[] = [],
): Row[] {
  const folded = foldRuns(entries, pinned, collapse)
  const items: FoldedItem[] = collapse ? foldActivity(folded, pinned) : folded
  const rows: Row[] = items.map((item) =>
    isActivityGroup(item)
      ? { key: firstEntry(item.items[0])!.id, activity: item.items, prompts: null }
      : Array.isArray(item)
        ? { key: (item[0] as Entry).id, run: item, prompts: null }
        : { key: item.id, entry: item, prompts: null },
  )
  const activeBatches = batches.filter((b) => b.approvals.length >= BATCH_MIN_APPROVALS)
  const batchedIds = new Set<string>()
  for (const b of activeBatches) for (const id of b.ids) batchedIds.add(id)
  const activeGroups = groups.filter((g) => g.activated && g.members.some((m) => m.outcome === 'pending'))
  const groupedIds = new Set<string>()
  for (const g of activeGroups) {
    for (const m of g.members) if (m.outcome === 'pending') groupedIds.add(m.approval.id)
  }
  const loose: Row[] = []
  const seenPrompts = new Set<string>()
  for (const prompt of pending) {
    if (seenPrompts.has(prompt.id)) continue
    seenPrompts.add(prompt.id)
    if (isDecision(prompt)) continue
    if (prompt.type === 'ApprovalRequested' && (batchedIds.has(prompt.id) || groupedIds.has(prompt.id))) continue
    if (prompt.session !== session) {
      const from = children?.[prompt.session]
      if (from) loose.push({ key: prompt.id, prompt, from })
      continue
    }
    const tool =
      prompt.type === 'ApprovalRequested' ? prompt.tool : prompt.type === 'AskRequested' ? 'ask_user' : 'secret_request'
    const waits = (e: Entry) => e.kind === 'tool' && e.name === tool && !e.result
    let i = items.length - 1
    while (i >= 0) {
      const item = items[i] as FoldedItem
      const hit = isActivityGroup(item)
        ? item.items.some((sub) => (Array.isArray(sub) ? sub.some(waits) : waits(sub)))
        : Array.isArray(item)
          ? item.some(waits)
          : waits(item)
      if (hit) break
      i--
    }
    const row = rows[i]
    if (row && 'prompts' in row) row.prompts = [...(row.prompts ?? []), prompt]
    else loose.push({ key: prompt.id, prompt })
  }
  for (const batch of activeBatches) {
    loose.push({ key: batch.id, batch })
  }
  for (const group of activeGroups) {
    loose.push({ key: group.id, group })
  }
  const seenForms = new Set<string>()
  for (const form of forms) {
    if (seenForms.has(form.id)) continue
    seenForms.add(form.id)
    const from = form.session !== session ? children?.[form.session] : undefined
    if (from) loose.push({ key: form.id, form, from })
  }
  return withGaps(rows.concat(loose), rowAt)
}
