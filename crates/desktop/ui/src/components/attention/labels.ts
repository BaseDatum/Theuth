// 207: the words of the Attention list — kind chips, the stopped card's outcome, the empty state, what a dismissal does.
// Moved out of `hud/Hud.tsx` (the Overview no longer lists items).
import { isGuardrailItem } from '@/lib/attention-actions'
import type { AttentionItem, AttentionStop } from '@/rpc/bindings/method.roster.output'

export const KIND_LABEL: Record<AttentionItem['kind'], string> = {
  approval: 'approval',
  decision: 'decision',
  hire: 'hire',
  blocked: 'blocked',
  review: 'review',
  budget: 'budget',
  node: 'offline',
  home: 'offline',
  handoff: 'hand-off',
  secret: 'secret',
  ask: 'question',
  show: 'shown',
  resume: 'resume',
  double: 'double',
  finished: 'stopped',
  contact_first: 'contact',
  contact_mail: 'contact drop',
  web_view: 'web page',
  plugin: 'plugin',
  mail: 'mail',
}

/** The chip of one item: a `misplaced:<task>` item (182: the task's agent lives on another machine) is kind `home` but nothing is offline, and neither is a routine with no machine pinned; a `limit:` item (an agent's rate limit) and a `guardrail:` item (a flag-only detector) are kind `budget` but spend no budget. */
export const itemLabel = (item: Pick<AttentionItem, 'id' | 'kind'>): string =>
  item.id.startsWith('misplaced:')
    ? 'agent elsewhere'
    : item.id.startsWith('routine_unpinned:')
      ? 'machine not pinned'
      : item.id.startsWith('limit:')
        ? 'limit'
        : isGuardrailItem(item)
          ? 'guardrail'
          : (KIND_LABEL[item.kind] ?? item.kind)

/** The toolbar's kind chips: `node` and `home` both read "offline" on a card, but filtering needs two names. */
export const kindFilterLabel = (kind: string): string => (kind === 'node' ? 'mesh' : kind === 'home' ? 'machines' : (KIND_LABEL[kind as AttentionItem['kind']] ?? kind))

/** 207 D5: the outcome word of a session-stopped card; an engine before 207 sends no `stop` (a clean finish). */
export function stopWord(stop: AttentionStop | null | undefined): string {
  switch (stop?.outcome) {
    case 'failed':
      return 'failed'
    case 'cancelled':
      return 'cancelled'
    case 'timed_out':
      return 'timed out'
    default:
      return 'finished'
  }
}

/** The chip a card shows: a stopped session's outcome word, else the kind's. */
export const chipLabel = (item: Pick<AttentionItem, 'id' | 'kind' | 'stop'>): string => (item.kind === 'finished' ? stopWord(item.stop) : itemLabel(item))

/**
 * The list's empty state (101, 104; 215 explains what arrives and why): agents work on their own and stop here only
 * when they need you, so an empty Inbox is the good case.
 */
export const ATTENTION_EMPTY = {
  title: 'Nothing needs you right now',
  intro: 'Agents keep working on their own and come here only when they need you, so you can leave them running and check back.',
  kinds: [
    { id: 'approval', label: 'Approvals', text: 'a command or file change waiting for your yes or no' },
    { id: 'ask', label: 'Questions', text: 'an agent asks you something, or escalates a decision' },
    { id: 'finished', label: 'Finished work', text: 'what agents show you, and sessions that stopped' },
    { id: 'alert', label: 'Alerts', text: 'budgets at 80 %, unreachable machines, secret requests, hand-offs, blocked tasks' },
  ],
} as const

/** 126: every id the double may have keyed this item's card by — the approval, the ask, the packet, or the `double:<question_id>` item itself. */
export const doubleIds = (item: AttentionItem): (string | null | undefined)[] => [item.approval, item.ask?.id, item.packet, item.decision, item.kind === 'double' ? item.id.replace(/^double:/, '') : null]

/** 207 §5.2: kinds whose dismissal hands the request back to the agent (resolved), not merely hides the card. */
const LEFT_KINDS: Partial<Record<string, true>> = { approval: true, ask: true, decision: true, secret: true, handoff: true }
/**
 * The Dismiss button's words. With 207's `attention_dismiss_many` a request is left to its agent (never refused, never
 * woken), so the button says so; everything else is hidden. An engine before 207 only hides, whatever the kind.
 */
export const dismissLabel = (item: Pick<AttentionItem, 'kind'>, leaves: boolean): string => (leaves && LEFT_KINDS[item.kind] ? 'Leave to agent' : 'Dismiss')

/** What a dismissal does, for tooltips and the bulk bar. */
export const DISMISS_HINT = 'Dismissed requests are left to their agents to decide: nothing is refused and no session is woken.'

/** 216 §10.2: dismissing an install card leaves nothing to an agent; the plugin waits, unapproved, for its next change. */
export const PLUGIN_DISMISS_HINT = 'Dismiss: the plugin stays unapproved until it changes'

/** The Dismiss button's tooltip: a plugin card's own, else `DISMISS_HINT` where dismissing leaves requests, else plain hiding. */
export const dismissHint = (item: Pick<AttentionItem, 'kind' | 'id'>, leaves: boolean): string =>
  pluginRef(item)?.notify === false ? PLUGIN_DISMISS_HINT : leaves ? DISMISS_HINT : 'Hide this item'

/**
 * 216 contract §10.1: a `plugin` item's plugin — `plugin:<name>:<m8>:<c8>:<seq>` is an install / widen / code-changed card,
 * `plugin-notify:<name>:<n>` a notice the plugin raised (no Approve). `null` for any other item.
 */
export function pluginRef(item: Pick<AttentionItem, 'kind' | 'id'>): { name: string; notify: boolean } | null {
  if (item.kind !== 'plugin') return null
  const [head, name] = item.id.split(':')
  if (!name || (head !== 'plugin' && head !== 'plugin-notify')) return null
  return { name, notify: head === 'plugin-notify' }
}
