// Design 248: unit tests for lanes, effort grouping, order rule, digest summary, search (`kind:`),
// selection, patching, pointers, and countdowns.
import { receiveComponent } from '@/rpc/bindings/receive'
import { expect, test } from 'vitest'
import { ATTENTION_FIXTURE, ATTENTION_FIXTURE_NOW as NOW, design248Fixture } from '@/components/settings/attention-fixtures'
import type { AttentionChanged } from '@/rpc/bindings/event.roster_2eattention.output'
import type { AttentionItem, AttentionOutcome, Pointer } from '@/rpc/bindings/method.roster.output'
import {
  EMPTY_FILTER,
  ORDER_RULE,
  PATCH_START,
  allApprovals,
  applyChange,
  askLineOf,
  askerOf,
  bulkTarget,
  countdown,
  deadlineText,
  digestSummary,
  effortChain,
  effortOf,
  entryHead,
  entrySelection,
  focusAfter,
  foldEffortEntries,
  formatWaitSpan,
  groupByAsker,
  groupByEffort,
  isExpired,
  lane1Count,
  lane1Stats,
  laneOf,
  matchesFilter,
  matchesQuery,
  moveFocus,
  nextItemAfter,
  nextTick,
  opensFirst,
  orderOldestFirst,
  outcomeSummary,
  paneAfter,
  parseCodeRef,
  patchEvent,
  patchSettled,
  pathText,
  pointerRoute,
  projectsOf,
  pruneFilter,
  resolveSummary,
  restoreItems,
  selectEntries,
  selectedIds,
  stackKey,
  stackRisk,
  urlHost,
  webViewOf,
} from './model'

const item = (id: string, kind: AttentionItem['kind'] = 'decision', at_ms = 1, over: Partial<AttentionItem> = {}): AttentionItem =>
  receiveComponent('method.roster.output.AttentionItem', {
    id,
    kind,
    title: id,
    detail: null,
    at_ms,
    task: null,
    agent: null,
    session: null,
    approval: null,
    decision: null,
    packet: null,
    ask: null,
    turn: null,
    priority: null,
    rank: 5,
    ...over,
  })

const ptr = (kind: Pointer['kind'], ref: string): Pointer => ({ kind, ref, title: ref, note: null, text: null, root: null })
const F = ATTENTION_FIXTURE
const M = design248Fixture(NOW)

test('lanes: 34-item multi-kind fixture partitions cleanly into Stopped / When you can / Digest', () => {
  const { stopped, whenYouCan, digest } = {
    stopped: F.filter((i) => laneOf(i) === 'stopped'),
    whenYouCan: F.filter((i) => laneOf(i) === 'when_you_can'),
    digest: F.filter((i) => laneOf(i) === 'digest'),
  }
  expect(stopped.length + whenYouCan.length + digest.length).toBe(F.length)
  // Every stopped item is a waiting kind (approval, ask, decision, secret, handoff, contact_first, resume:<sess>, autoresearch:launch, offline home).
  for (const s of stopped) {
    expect(['approval', 'ask', 'decision', 'secret', 'handoff', 'contact_first', 'resume', 'blocked', 'home']).toContain(s.kind)
  }
  // Clean finished, show, double, boot notice, 80% budget go to digest.
  expect(digest.some((i) => i.kind === 'show')).toBe(true)
  expect(digest.some((i) => i.kind === 'double')).toBe(true)
  expect(digest.some((i) => i.kind === 'finished' && i.stop?.outcome === 'finished')).toBe(true)
  // Failed / timed out finished, review, hire, paused budget go to when_you_can.
  expect(whenYouCan.some((i) => i.kind === 'review')).toBe(true)
  expect(whenYouCan.some((i) => i.kind === 'hire')).toBe(true)
  expect(whenYouCan.some((i) => i.kind === 'finished' && i.stop?.outcome === 'failed')).toBe(true)
})

test('Design 248 mock fixture: exact lane counts (4 stopped, 3 when you can, 12 digest) and lane-1 stats', () => {
  expect(lane1Count(M)).toBe(4)
  const whenYouCan = M.filter((i) => laneOf(i) === 'when_you_can')
  const digest = M.filter((i) => laneOf(i) === 'digest')
  expect(whenYouCan).toHaveLength(3)
  expect(digest).toHaveLength(12)

  const stats = lane1Stats(M, NOW)
  expect(stats.stopped).toBe(4)
  // Build fixer, Test runner, Migration writer, Release captain, CI watcher, Channel setup = 6 distinct agents
  expect(stats.agentsWaiting).toBe(6)
  expect(formatWaitSpan(stats.longestWaitMs!)).toBe('11 min')

  const ds = digestSummary(digest)
  expect(ds.finished).toHaveLength(4)
  expect(ds.shown).toHaveLength(2)
  expect(ds.doubled).toHaveLength(5)
  expect(ds.notices).toHaveLength(1)
})

test('groupByEffort preserves engine order, computes owner-rooted chains, and folds same-tool approvals inside the effort', () => {
  const lane1 = M.filter((i) => laneOf(i) === 'stopped')
  const groups = groupByEffort(lane1, NOW)
  expect(groups.map((g) => g.effort.name)).toEqual(['Vault redesign', 'Release v2.44', 'Channel setup'])
  expect(groups[0]!.items.map((i) => askerOf(i).role)).toEqual(['Build fixer', 'Migration writer'])
  expect(groups[0]!.chain).toEqual(['you', 'theuth', 'Vault lead'])
  expect(groups[0]!.why).toBe('stops 3 agents · 11 min')

  // Same-tool approvals from ops desk fold inside the ops effort card; env_access never folds.
  const opsItems = F.filter((i) => i.agent === 'ops' && i.kind === 'approval')
  const folded = foldEffortEntries(opsItems)
  expect(folded).toHaveLength(1)
  expect(folded[0]!.type).toBe('stack')
  expect(folded[0]!.type === 'stack' && folded[0]!.items).toHaveLength(3)
})

test('groupByAsker and orderOldestFirst + printed ORDER_RULE captions', () => {
  const lane1 = M.filter((i) => laneOf(i) === 'stopped')
  const byAsker = groupByAsker(lane1, NOW)
  expect(byAsker.map((g) => g.asker.role)).toEqual(['Build fixer', 'Migration writer', 'Release captain', 'Channel setup'])
  const oldest = orderOldestFirst(lane1)
  expect(oldest.map((i) => askerOf(i).role)).toEqual(['Build fixer', 'Migration writer', 'Release captain', 'Channel setup'])
  expect(ORDER_RULE.effort).toContain('more agents waiting first')
  expect(ORDER_RULE.asker).toContain('asking agent')
  expect(ORDER_RULE.flat).toContain('Oldest waiting')
})

test('matchesQuery supports kind:<k> filter tokens plus free-text across asker, effort, ask_line, and waiting_behind', () => {
  expect(M.filter((i) => matchesQuery(i, '')).length).toBe(M.length)
  expect(M.filter((i) => matchesQuery(i, 'kind:approval')).map((i) => i.id)).toEqual([
    'approval:248-build-fixer',
    'approval:248-release-captain',
  ])
  expect(M.filter((i) => matchesQuery(i, 'kind:ask kind:secret')).map((i) => i.id)).toEqual([
    'ask:248-migration-writer',
    'secret:248-telegram-token',
  ])
  expect(M.filter((i) => matchesQuery(i, 'Test runner')).map((i) => i.id)).toEqual(['approval:248-build-fixer'])
  expect(M.filter((i) => matchesQuery(i, 'claude-acp target/')).map((i) => i.id)).toEqual(['approval:248-build-fixer'])
  expect(matchesFilter(M[0]!, { ...EMPTY_FILTER, project: { type: 'project', name: 'vault' } })).toBe(true)
  expect(matchesFilter(M[0]!, { ...EMPTY_FILTER, project: { type: 'none' } })).toBe(false)
})

test('pre-P2 fallback helpers safely read effort, asker, ask_line, chain when engine omitted optional fields', () => {
  const legacy = item('approval:old', 'approval', NOW - 120_000, { agent: 'ops', path: ['ops desk', 'worker'], title: 'worker wants shell' })
  expect(laneOf(legacy)).toBe('stopped')
  expect(effortOf(legacy).name).toBe('ops desk')
  expect(askerOf(legacy).role).toBe('worker')
  expect(askLineOf(legacy)).toBe('worker wants shell')
  expect(effortChain([legacy], effortOf(legacy))).toEqual(['you', 'ops desk'])
})

test('selection, opensFirst, stackRisk, focusAfter, nextItemAfter, paneAfter', () => {
  const entries = foldEffortEntries(F.slice(0, 6))
  const firstKey = entries[0]!.key
  const sel = selectEntries(new Set(), entries, null, firstKey, 'toggle')
  expect(selectedIds(entries, sel)).toEqual([F[0]!.id])
  expect(allApprovals(entries, sel)).toBe(true)
  expect(entrySelection(entries[0]!, sel)).toBe('all')
  const stackEntry = entries.find((e) => e.type === 'stack')!
  expect(opensFirst(stackEntry, new Set(), false)).toBe(true)
  expect(opensFirst(stackEntry, new Set([stackEntry.key]), false)).toBe(false)
  expect(stackRisk([F[0]!, F[3]!])).toBe('destructive')
  expect(focusAfter(['a', 'b', 'c'], ['a', 'c'], 'b')).toBe('c')
  expect(nextItemAfter(entries, F[0]!.id)).toBe(F[1]!.id)
  expect(paneAfter(entries, entries.slice(1), F[0]!.id)).toBe(F[1]!.id)
})

test('countdown, deadlineText, isExpired, nextTick, projectsOf, pruneFilter, pathText, moveFocus, webViewOf', () => {
  expect(countdown(0)).toBe('0:00')
  expect(countdown(102_000)).toBe('1:42')
  expect(countdown(3_723_000)).toBe('1:02:03')
  expect(deadlineText(M[0]!, NOW)).toBe('times out in 4:00')
  expect(isExpired(item('x', 'finished', NOW, { expires_ms: NOW - 1 }), NOW)).toBe(true)
  expect(nextTick([M[0]!], NOW)).toBe(1000)
  expect(projectsOf(M).map((p) => p.name)).toContain('vault')
  expect(pruneFilter({ project: { type: 'project', name: 'gone' }, query: '' }, ['vault']).project).toEqual({ type: 'all' })
  expect(pathText(M[0]!)).toBe('vault · theuth › Vault lead › Build fixer')
  expect(moveFocus(['a', 'b', 'c'], 'a', 1)).toBe('b')
  expect(webViewOf(item('web_view:abc', 'web_view', 1, { detail: 'https://example.com/x', session: 's1' }))).toEqual({
    id: 'abc',
    session: 's1',
    url: 'https://example.com/x',
    title: 'web_view:abc',
  })
})

test('bulkTarget, outcomeSummary, resolveSummary, restoreItems', () => {
  expect(bulkTarget(['a', 'b'])).toEqual({ ids: ['a', 'b'] })
  const outs: AttentionOutcome[] = [
    { id: '1', resolution: 'hidden', error: null },
    { id: '2', resolution: 'left_to_agent', error: null },
    { id: '3', resolution: 'failed', error: 'boom' },
  ]
  expect(outcomeSummary(outs)).toBe('1 dismissed · 1 left to agents · 1 failed')
  expect(resolveSummary([{ id: 'a', result: 'done', error: null }, { id: 'b', result: 'gone', error: null }], 'allow')).toBe(
    '1 allowed · 1 already answered',
  )
  const restored = restoreItems([M[1]!], [{ item: M[0]!, index: 0 }])
  expect(restored.map((i) => i.id)).toEqual([M[0]!.id, M[1]!.id])
})

test('applyChange and patchEvent / patchSettled preserve engine order and handle gaps cleanly', () => {
  const a = item('a', 'approval', 1)
  const b = item('b', 'ask', 2)
  const ev: AttentionChanged = {
    type: 'AttentionChanged',
    at_ms: 100,
    epoch_ms: 100,
    seq: 1,
    count: 2,
    items: [b],
    ids_added: ['b'],
    ids_removed: [],
    order: ['b', 'a'],
    alerts_changed: false,
  }
  const r = applyChange([a], ev, null)
  expect(r.refetch).toBe(false)
  expect(r.next?.map((x) => x.id)).toEqual(['b', 'a'])
  const p = patchEvent(PATCH_START, [a], ev)
  expect(p.refetch).toBe(false)
  expect(patchSettled({ ...p.state, inflight: true, dirty: true }).refetch).toBe(true)
  expect(stackKey({ ...a, session: 's1', tool: 'shell' })).toBe('stack:s1:shell')
  expect(entryHead({ type: 'item', key: 'a', item: a }).id).toBe('a')
})

test('parseCodeRef, pointerRoute, urlHost', () => {
  expect(parseCodeRef('src/a.rs#L10-L24')).toEqual({ path: 'src/a.rs', start: 10, end: 24 })
  expect(parseCodeRef('bad')).toBeNull()
  expect(pointerRoute(ptr('task', 't1'))).toEqual({ to: '/tasks/$id', params: { id: 't1' } })
  expect(pointerRoute(ptr('url', 'https://example.com'))).toBeNull()
  expect(urlHost('https://docs.stripe.com/api')).toBe('docs.stripe.com')
})
