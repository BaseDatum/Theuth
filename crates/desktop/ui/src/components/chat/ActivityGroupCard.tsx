import { ChevronRight } from 'lucide-react'
import { memo, useSyncExternalStore } from 'react'
import { resultLine } from '@/lib/describe'
import { disclosureKey, useDisclosure, useToolRuns } from '@/lib/tool-runs'
import { cn } from '@/lib/utils'
import type { Prompt } from '@/store/approvals'
import type { Entry } from '@/store/sessions'
import {
  activityEntries,
  type ActivityGroup,
  type ActivityItem,
  activityKey,
  firstEntry,
  type FoldedItem,
  isActivityGroup,
} from './activity-key'
import { Attachments } from './Attachments'
import { toolKey } from './disclosure'
import { ToolSpinner } from './Indicators'
import { Message, PromptCard } from './Message'
import {
  isDeliverable,
  isJob,
  isPythonCall,
  isPythonGroup,
  RunHint,
  type Summary,
  summarize,
  summarizeGroup,
  ToolRunCard,
  useRunStackMotion,
  useToolFold,
} from './ToolRunCard'

export { activityEntries, type ActivityGroup, type ActivityItem, activityKey, firstEntry, type FoldedItem, isActivityGroup }

type Tool = Extract<Entry, { kind: 'tool' }>

const NONE: ReadonlySet<string> = new Set()

/**
 * Whether an item produced by `foldRuns` is collapsible non-prose activity (thinking, python/code groups, tool runs,
 * lone non-deliverable tools, job results, labelled harness notes like "Recalled from log", vision observations).
 * Assistant prose, user messages, deliverables (`show`, `ask_user`, `send_message`, …), peer conversations, pinned
 * streaming thoughts, restart cards, errors, tombstones and other rendered content blocks break the run.
 */
export function isActivityItem(item: ActivityItem, pinned: ReadonlySet<string> = NONE): boolean {
  if (Array.isArray(item)) {
    const head = item[0]
    if (!head) return false
    // Peer conversations (subagents, contacts, reminders) are messages, not assistant activity; job results are activity.
    return head.kind !== 'peer' || isJob(head)
  }
  if (item.context?.removed) return false
  switch (item.kind) {
    case 'reasoning':
      return !pinned.has(item.id)
    case 'tool':
      return !isDeliverable(item) && !item.restart
    case 'info':
      return item.label !== undefined
    case 'peer':
      return isJob(item)
    case 'vision':
      return true
    default:
      return false
  }
}

const cachedActivities = new WeakMap<Entry, ActivityItem[]>()

function reuseActivity(items: ActivityItem[]): ActivityItem[] {
  const first = firstEntry(items[0])
  if (!first) return items
  const prev = cachedActivities.get(first)
  if (prev && prev.length === items.length) {
    let same = true
    for (let i = 0; i < items.length; i++) {
      if (prev[i] !== items[i]) {
        same = false
        break
      }
    }
    if (same) return prev
  }
  cachedActivities.set(first, items)
  return items
}

/**
 * Collapse every maximal run of 2+ consecutive activity items from `foldRuns` into one `ActivityGroup`.
 * A run of just one activity item stays unwrapped so it renders identically to today.
 */
export function foldActivity(items: readonly ActivityItem[], pinned: ReadonlySet<string> = NONE): FoldedItem[] {
  const out: FoldedItem[] = []
  let i = 0
  while (i < items.length) {
    const item = items[i] as ActivityItem
    if (!isActivityItem(item, pinned)) {
      out.push(item)
      i++
      continue
    }
    let end = i + 1
    while (end < items.length && isActivityItem(items[end] as ActivityItem, pinned)) end++
    if (end - i >= 2) out.push({ kind: 'activity', items: reuseActivity(items.slice(i, end)) })
    else out.push(item)
    i = end
  }
  return out
}

function lowerFirst(s: string): string {
  return s ? s[0]!.toLowerCase() + s.slice(1) : s
}

function isLiveTool(e: Tool, live = true): boolean {
  return live && !e.interrupted && (e.pending || !e.result)
}

/** Boolean wrapper over `isPythonCall` so `!isPy(tool)` does not narrow `Tool` to `never`. */
const isPy = (e: Tool): boolean => isPythonCall(e)

function isVisionFailed(e: Extract<Entry, { kind: 'vision' }>): boolean {
  return e.failed === true || (e.note?.observations.some((o) => o.status === 'failed') ?? false)
}

function lastNonEmptyLine(text: string): string | null {
  const lines = text.trimEnd().split('\n')
  for (let i = lines.length - 1; i >= 0; i--) {
    const line = lines[i]?.trim()
    if (line) return line
  }
  return null
}

function itemCompletedHint(item: ActivityItem): string | null {
  if (Array.isArray(item)) {
    if (isPythonGroup(item)) return summarizeGroup(item).hint
    return summarize(item).hint
  }
  if (item.kind === 'tool' && item.result) {
    return `${item.result.isError ? '✗' : '✓'} ${resultLine(item.result.output)}`
  }
  if (item.kind === 'vision' && isVisionFailed(item)) {
    return '✗ vision observation failed'
  }
  return null
}

function lastCompletedHint(items: readonly ActivityItem[]): string | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const h = itemCompletedHint(items[i] as ActivityItem)
    if (h) return h
  }
  return null
}

/**
 * Concise summary + status preview for an outer activity group.
 * Example: `Thought · ran code ×2 · 8 tools · recalled from log · 3 failed` with hint `✓ r1 set: fires at …`.
 */
export function summarizeActivity(items: readonly ActivityItem[], live = true): Summary {
  const flat = activityEntries(items)

  // Map child tool calls back to their parent python cell so we know which cells made tool calls vs ran bare code,
  // and avoid double-counting a cell failure caused by an already-counted failed child tool.
  const childCells = new Set<string>()
  const failedChildCells = new Set<string>()
  for (const e of flat) {
    if (e.kind === 'tool' && !isPy(e)) {
      const dot = e.callId.lastIndexOf('.')
      if (dot > 0) {
        const parent = e.callId.slice(0, dot)
        childCells.add(parent)
        if (e.result?.isError) failedChildCells.add(parent)
      }
    }
  }

  let thoughts = 0
  let liveThinking: Extract<Entry, { kind: 'reasoning' }> | null = null
  let bareCodeCells = 0
  let liveBareCells = 0
  let toolCalls = 0
  let jobOutputs = 0
  let visionCount = 0
  const noteCounts = new Map<string, number>()
  let failedCount = 0
  let succeededCount = 0
  let running = false

  for (const e of flat) {
    switch (e.kind) {
      case 'reasoning':
        thoughts++
        if (live && !e.done) {
          running = true
          liveThinking = e
        }
        break
      case 'tool':
        if (isPy(e)) {
          const hasChildren = childCells.has(e.callId)
          const cellLive = isLiveTool(e, live)
          if (cellLive) running = true
          if (!hasChildren) {
            if (cellLive) liveBareCells++
            else bareCodeCells++
          }
          if (e.result) {
            if (e.result.isError) {
              if (!failedChildCells.has(e.callId)) failedCount++
            } else if (!hasChildren) {
              succeededCount++
            }
          }
        } else {
          toolCalls++
          if (isLiveTool(e, live)) running = true
          if (e.result) {
            if (e.result.isError) failedCount++
            else succeededCount++
          }
        }
        break
      case 'peer':
        if (isJob(e)) jobOutputs++
        break
      case 'info':
        if (e.label !== undefined) noteCounts.set(e.label, (noteCounts.get(e.label) ?? 0) + 1)
        break
      case 'vision':
        visionCount++
        if (isVisionFailed(e)) failedCount++
        else succeededCount++
        break
    }
  }

  const parts: string[] = []
  const onlyThoughts =
    thoughts > 0 &&
    bareCodeCells === 0 &&
    liveBareCells === 0 &&
    toolCalls === 0 &&
    jobOutputs === 0 &&
    visionCount === 0 &&
    noteCounts.size === 0

  if (liveThinking) {
    parts.push('Thinking…')
  } else if (thoughts > 0) {
    parts.push(onlyThoughts && thoughts > 1 ? `Thought ×${thoughts}` : 'Thought')
  }

  const showedRunningCodeInSummary = bareCodeCells === 0 && liveBareCells > 0 && toolCalls === 0 && !liveThinking
  if (bareCodeCells > 0) {
    parts.push(bareCodeCells === 1 ? 'ran code' : `ran code ×${bareCodeCells}`)
  } else if (showedRunningCodeInSummary) {
    parts.push('running code')
  }

  if (toolCalls > 0) parts.push(`${toolCalls} tool${toolCalls === 1 ? '' : 's'}`)
  if (jobOutputs > 0) parts.push(`${jobOutputs} job output${jobOutputs === 1 ? '' : 's'}`)
  if (visionCount > 0) parts.push(visionCount === 1 ? 'vision' : `vision ×${visionCount}`)
  for (const [label, count] of noteCounts) {
    const name = lowerFirst(label)
    parts.push(count > 1 ? `${name} ×${count}` : name)
  }
  if (failedCount > 0) parts.push(`${failedCount} failed`)

  let hint: string | null = null
  if (running) {
    // Surface the latest in-progress item while live.
    for (let i = flat.length - 1; i >= 0; i--) {
      const e = flat[i] as Entry
      if (e.kind === 'tool' && !isPy(e) && isLiveTool(e, live)) {
        hint = `running ${e.name}…`
        break
      }
      if (e.kind === 'reasoning' && live && !e.done) {
        hint = lastNonEmptyLine(e.text) ?? 'thinking…'
        break
      }
      if (isPythonCall(e) && isLiveTool(e, live)) {
        hint = showedRunningCodeInSummary ? lastCompletedHint(items) : 'running code…'
        break
      }
    }
  } else {
    hint = lastCompletedHint(items)
  }

  return {
    text: parts.join(' · ') || 'Activity',
    running,
    failed: failedCount > succeededCount,
    hint,
  }
}

function entryOpen(e: Entry, s: { thinking: Record<string, boolean>; disclosed: Record<string, boolean> }): boolean {
  switch (e.kind) {
    case 'reasoning':
      return s.thinking[e.id] === true
    case 'tool':
      return s.disclosed[toolKey(e.callId)] === true || (isPythonCall(e) && s.disclosed[disclosureKey('run', e.callId)] === true)
    case 'info':
      return s.disclosed[disclosureKey(e.id, 'note')] === true
    case 'vision':
      return s.disclosed[disclosureKey(e.id, 'vision')] === true
    case 'peer':
      return s.disclosed[disclosureKey(e.id, 'peer')] === true
    default:
      return false
  }
}

/**
 * Outer collapsible group row for 2+ consecutive non-prose activity items (thoughts, python/code groups, tool runs,
 * harness notes like "Recalled from log", vision observations). Collapsed by default (matching tool groups) with a
 * concise summary line and status preview; expanding reveals the existing rows unchanged and individually expandable.
 * Open state lives in `useToolRuns.disclosed` keyed by the first entry so streaming never resets or auto-collapses it.
 */
export const ActivityGroupCard = memo(function ActivityGroupCard({
  items,
  prompts,
  session,
  live = true,
}: {
  items: ActivityItem[]
  prompts: Prompt[] | null
  session: string
  live?: boolean
}) {
  const readMemberOpen = () => {
    const s = useToolRuns.getState()
    return items.some((item) => {
      if (Array.isArray(item)) {
        const head = item[0]
        if (!head) return false
        if (s.disclosed[disclosureKey('run', head.kind === 'tool' ? head.callId : head.id)] === true) return true
        return item.some((e) => entryOpen(e, s))
      }
      return entryOpen(item, s)
    })
  }
  const memberOpen = useSyncExternalStore(useToolRuns.subscribe, readMemberOpen, readMemberOpen)
  const [open, setOpen] = useDisclosure(activityKey(items), memberOpen)
  const { text, running, failed, hint } = summarizeActivity(items, live)
  const flat = activityEntries(items)
  const { headerRef, foldIn, hintTick, pulseAbsorb } = useRunStackMotion(flat.length, running, hint)
  const fold = useToolFold(open, pulseAbsorb)
  // Only replay the hint glide animation for completed ✓/✗ transitions, not mid-stream thinking token deltas.
  const tickHint = hintTick && hint !== null && (hint[0] === '✓' || hint[0] === '✗')

  return (
    <>
      <div ref={headerRef} className={cn('min-w-0 py-1 text-sm', foldIn && 'tool-run-fold-in')}>
        <button type="button" className="group flex w-full min-w-0 flex-col gap-1 text-left" aria-expanded={open} onClick={() => setOpen(!open)}>
          <div
            className={cn(
              'flex items-center gap-2',
              open ? ['font-medium', failed ? 'text-danger' : 'text-foreground'] : 'text-fg-secondary group-hover:text-foreground',
            )}
          >
            <ChevronRight className={cn('size-4 shrink-0 transition-transform duration-200', open && 'rotate-90')} />
            <span className="min-w-0 truncate">{text}</span>
            {running && <ToolSpinner />}
          </div>
          {hint && !open && <RunHint key={tickHint ? hint : undefined} hint={hint} tick={tickHint} />}
        </button>
        {!open &&
          flat.map(
            (e) =>
              isPythonCall(e) &&
              e.result && (
                <Attachments
                  key={e.id}
                  files={e.result.files}
                  occurrences={e.context?.attachments}
                  session={session}
                  active={e.context?.active}
                  className="mt-2"
                />
              ),
          )}
      </div>
      {fold.mounted && (
        <div
          ref={fold.shellRef}
          data-activity-fold=""
          data-tool-fold=""
          aria-hidden={fold.phase === 'exiting' || undefined}
          className={cn(fold.phase !== 'open' && 'overflow-hidden', fold.phase === 'exiting' && 'pointer-events-none')}
        >
          <div
            ref={fold.stageRef}
            className={cn(
              'tool-fold-stage ml-2 border-l-2 border-border-subtle pl-3',
              fold.phase === 'entering' && 'tool-fold-in',
              fold.phase === 'exiting' && 'tool-fold-out',
            )}
          >
            {items.map((item) =>
              Array.isArray(item) ? (
                <ToolRunCard key={item[0]!.id} run={item} prompts={null} session={session} live={live} />
              ) : (
                <Message key={item.id} entry={item} prompts={null} session={session} />
              ),
            )}
          </div>
        </div>
      )}
      {prompts?.map((p) => <PromptCard key={p.id} prompt={p} />)}
    </>
  )
})
