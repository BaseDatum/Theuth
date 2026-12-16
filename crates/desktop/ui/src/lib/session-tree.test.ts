import { receiveComponent } from '@/rpc/bindings/receive'
import { Fragment, createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { Branch } from '@/components/sidebar/AgentTree'
import { buildRows } from '@/components/sidebar/SessionList'
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import type { SessionActivity } from "@/rpc/bindings/method.agent.output"
import type { AgentInfo } from '@/store/ui-events'
import { STRIP_CAP, TREE_CAP, cappedTree, childrenOf, detailOf, finishedSubagentCount, harnessName, isFinishedSubagent, isWaiting, live, observedState, rankSummary, sourceTag, stripRows, withAncestors, rootOf, subtrees } from './session-tree'

const s = (id: string, parent: string | null = null, desk?: string): SessionSummary => (receiveComponent("method.agent.output.SessionSummary", {
  id,
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  title: id,
  tags: [],
  model: 'm',
  parent,
  name: null,
  effort: null,
  agent: null,
  cwd: null,
  pinned: false,
  archived: false,
  project: null,
  notebook: null,
  retention: 'durable',
  running: false,
  owner: '',
  epoch: 1,
  memory: 'epochs',
  here: true,
  ...(desk === undefined ? {} : { desk }),
}))

test('subtrees roll every depth up to the top-level row; a root without subagents has no entry', () => {
  const sessions = [s('a'), s('b'), s('a1', 'a'), s('a11', 'a1')]
  const subs = subtrees(sessions)
  expect(subs.get('a')?.map((d) => d.id)).toEqual(['a1', 'a11'])
  expect(subs.has('b')).toBe(false)
  expect(subs.has('a1')).toBe(false)
})

test('a subagent whose ancestor is a desk rolls up to the desk, at any depth, and the desk is its root', () => {
  const sessions = [s('desk', null, 'theuth'), s('work', 'desk'), s('helper', 'work'), s('chat'), s('chat1', 'chat')]
  const subs = subtrees(sessions)
  expect(subs.get('desk')?.map((d) => d.id)).toEqual(['work', 'helper'])
  expect(subs.get('chat')?.map((d) => d.id)).toEqual(['chat1'])
  expect(rootOf(sessions, 'helper')).toBe('desk')
  expect(rootOf(sessions, 'desk')).toBe('desk')
  expect(rootOf(sessions, 'unknown')).toBe('unknown')
})

test('live subagent rows are the ones still working or waiting on someone; finished states are not', () => {
  expect((['running', 'awaiting', 'approval'] as const).map(live)).toEqual([true, true, true])
  expect((['idle', 'cancelled', 'error'] as const).map(live)).toEqual([false, false, false])
})

const row = (id: string, state: AgentInfo['state']['state'], parent = 'root', extra: Partial<AgentInfo> = {}): AgentInfo => (receiveComponent("method.agent.output.AgentInfo", {
  id,
  name: id,
  parent,
  depth: parent === 'root' ? 1 : 2,
  agent: null,
  model: 'm',
  state: { state } as AgentInfo['state'],
  started_at: null,
  finished_at: null,
  last: '',
  ...extra,
}))
const day = (n: number) => `2026-01-${String(n).padStart(2, '0')}T00:00:00Z`
const at = (id: string, updated: number, created = 1) => ({ ...s(id, 'root'), updated_at: day(updated), created_at: day(created) })

test('rank: live rows (running, awaiting, approval) beat a newer idle one; idle rows go newest activity first; created_at breaks ties', () => {
  const sessions = [at('idle-new', 9), at('run-old', 1), at('wait', 2), at('appr', 3), at('idle-old', 4), at('tie-a', 5, 1), at('tie-b', 5, 2)]
  const rows = [row('idle-new', 'idle'), row('run-old', 'running'), row('wait', 'awaiting'), row('appr', 'approval'), row('idle-old', 'idle'), row('tie-a', 'idle'), row('tie-b', 'idle')]
  expect(cappedTree(rows, sessions, true).shown.map((r) => r.id)).toEqual(['appr', 'wait', 'run-old', 'idle-new', 'tie-b', 'tie-a', 'idle-old'])
})

test('rank: activity is the newest of activity.last_active, the list updated_at and the live started_at/finished_at', () => {
  const sessions = [at('a', 2), at('b', 3), at('c', 1)]
  const activity: SessionActivity = receiveComponent("method.agent.output.SessionActivity", { state: { state: 'idle' }, last_active: day(8), turn_started_at: null, jobs: 0, ptys: 0, children: 0, asks: null, live: false })
  const rows = [row('a', 'idle', 'root', { activity }), row('b', 'idle'), row('c', 'idle', 'root', { finished_at: day(5) }), row('d', 'idle', 'root', { started_at: day(4) })]
  // a: last_active 8 beats updated_at 2; c: finished_at 5 beats updated_at 1; d is unknown to the list, ranks by started_at.
  expect(cappedTree(rows, sessions, true).shown.map((r) => r.id)).toEqual(['a', 'c', 'd', 'b'])
  expect(rankSummary({ ...at('x', 3, 2), running: true })).toEqual({ live: true, at: Date.parse(day(3)), created: Date.parse(day(2)) })
})

test('cap: five shown and hidden = the rest; a kept row (the open chat) outside the five is appended; expanded shows all', () => {
  const rows = Array.from({ length: 7 }, (_, i) => row(`f${i + 1}`, 'idle'))
  const sessions = rows.map((r, i) => at(r.id, i + 1))
  const folded = cappedTree(rows, sessions, false)
  expect(folded.shown.map((r) => r.id)).toEqual(['f7', 'f6', 'f5', 'f4', 'f3'])
  expect(folded.hidden).toBe(2)
  const kept = cappedTree(rows, sessions, false, new Set(['f1']))
  expect(kept.shown.map((r) => r.id)).toEqual(['f7', 'f6', 'f5', 'f4', 'f3', 'f1'])
  expect(kept.hidden).toBe(1)
  expect(cappedTree(rows, sessions, true, new Set(['f1']))).toEqual({ shown: [...rows].reverse(), hidden: 0 })
  expect(cappedTree(rows.slice(0, TREE_CAP), sessions, false).hidden).toBe(0)
})

test('childrenOf keys rows by parent; withAncestors adds every ancestor found in the subtree', () => {
  const rows = [row('a', 'idle'), row('a1', 'idle', 'a'), row('a11', 'idle', 'a1'), row('b', 'idle')]
  const by = childrenOf(rows)
  expect([...by.keys()]).toEqual(['root', 'a', 'a1'])
  expect(by.get('root')?.map((r) => r.id)).toEqual(['a', 'b'])
  const byId = Object.fromEntries(rows.map((r) => [r.id, r]))
  expect([...withAncestors(byId, ['a11'])]).toEqual(['a11', 'a1', 'a'])
  expect([...withAncestors(byId, ['b', 'a1'])]).toEqual(['b', 'a1', 'a'])
  expect(withAncestors(byId, []).size).toBe(0)
})

test('a Branch renders five rows and "Show more (2)" for a parent with seven children; the open chat and its parent stay visible', () => {
  const rows = [...Array.from({ length: 7 }, (_, i) => row(`f${i + 1}`, 'idle')), row('g', 'idle', 'f1')]
  const sessions = rows.map((r, i) => at(r.id, i + 1))
  const html = (keep?: Set<string>) =>
    renderToStaticMarkup(
      createElement(Branch, {
        parent: 'root',
        byParent: childrenOf(rows),
        sessions,
        keep,
        unit: 12,
        moreClass: 'more',
        render: (r, sub) => createElement(Fragment, null, createElement('a', { 'data-row': r.id }), sub),
      }),
    )
  const ids = (h: string) => [...h.matchAll(/data-row="([^"]+)"/g)].map((m) => m[1])
  const folded = html()
  expect(ids(folded)).toEqual(['f7', 'f6', 'f5', 'f4', 'f3'])
  expect(folded).toContain('>Show more (2)</button>')
  // The open chat is `g`, a grandchild: `f1` (its parent) is appended past the cap and `g` shows under it.
  const kept = html(new Set(['g', 'f1']))
  expect(ids(kept)).toEqual(['f7', 'f6', 'f5', 'f4', 'f3', 'f1', 'g'])
  expect(kept).toContain('>Show more (1)</button>')
})

test('93 stripRows: live rows only, in spawn order (started_at, unknown last, then name), 24 dots and a count of the rest', () => {
  const children = Object.fromEntries(
    [
      row('late', 'running', 'root', { started_at: day(3) }),
      row('done', 'idle', 'root', { started_at: day(1) }),
      row('early', 'awaiting', 'root', { started_at: day(2), state: { state: 'awaiting', from: 'x' } }),
      row('b-unknown', 'approval', 'kid', { state: { state: 'approval', tool: 'bash' } }),
      row('a-unknown', 'running', 'kid'),
      row('failed', 'error', 'root', { started_at: day(1) }),
    ].map((r) => [r.id, r]),
  )
  expect(stripRows(children).shown.map((r) => r.id)).toEqual(['early', 'late', 'a-unknown', 'b-unknown'])
  expect(stripRows(children).more).toBe(0)
  expect(stripRows({})).toEqual({ shown: [], more: 0 })
  const many = Object.fromEntries(Array.from({ length: 30 }, (_, i) => [`r${i}`, row(`r${i}`, 'running', 'root', { started_at: day(1 + (i % 28)) })]))
  const { shown, more } = stripRows(many)
  expect([shown.length, more]).toEqual([STRIP_CAP, 6])
  expect(shown[0]?.id).toBe('r0')
  expect(stripRows(many, 3)).toMatchObject({ more: 27 })
})

const waits = (state: AgentInfo['state']['state'], activity: 'running' | 'waiting' | 'idle', id: string = state, parent = 'root', extra: Partial<AgentInfo> = {}): AgentInfo =>
  row(id, state, parent, {
    activity: receiveComponent("method.agent.output.SessionActivity", { state: { state } as AgentInfo['state'], activity, waiting_on: activity === 'waiting' ? [{ kind: 'reminder', id: 'r1', label: 'x', due_ms: 1 }] : [], last_active: null, turn_started_at: null, jobs: 0, ptys: 0, children: 0, asks: null, live: true }),
    ...extra,
  })

test('stripRows: a row the engine reports waiting stays, idle and stopped rows go, running is as before; engine without the field reads idle', () => {
  const rows = [
    waits('idle', 'waiting', 'timer'),
    waits('idle', 'idle', 'done'),
    waits('cancelled', 'idle', 'stopped'),
    waits('running', 'running', 'busy'),
    row('old-engine', 'idle'),
    waits('idle', 'waiting', 'later', 'root', { started_at: day(5) }),
  ]
  expect(stripRows(Object.fromEntries(rows.map((r) => [r.id, r]))).shown.map((r) => r.id).sort()).toEqual(['busy', 'later', 'timer'])
  expect(rows.map(isWaiting)).toEqual([true, false, false, false, false, true])
  // The stopped child: the engine reports idle at once, so stale `waiting_on` is never read without `activity: waiting`.
  const stopped = waits('cancelled', 'idle', 'stopped2')
  stopped.activity.waiting_on = [{ kind: 'job', id: 'j1', label: '' }]
  expect(stripRows({ stopped })).toEqual({ shown: [], more: 0 })
  // A turn that runs shows as running whatever the last activity mark says.
  expect(isWaiting(waits('running', 'waiting'))).toBe(false)
  expect(stripRows({ x: waits('running', 'waiting') }).shown).toHaveLength(1)
})

test('stripRows: a nested waiting child (the flat subtree map holds every depth) keeps its dash, with or without a waiting parent', () => {
  const mid = waits('idle', 'waiting', 'mid')
  const leaf = waits('idle', 'waiting', 'leaf', 'mid', { started_at: day(2) })
  expect(stripRows({ mid, leaf }).shown.map((r) => r.id)).toEqual(['leaf', 'mid'])
  const idleMid = waits('idle', 'idle', 'mid')
  expect(stripRows({ mid: idleMid, leaf }).shown.map((r) => r.id)).toEqual(['leaf'])
})

test('125 §8.5: an advisor child is never a strip dot, a tree row, a subtree member or a broadcast target', () => {
  const adv = row('advisor', 'running', 'root', { kind: 'advisor' })
  const worker = row('worker', 'running')
  expect(stripRows({ worker, adv }).shown.map((r) => r.id)).toEqual(['worker'])
  expect(childrenOf([worker, adv]).get('root')?.map((r) => r.id)).toEqual(['worker'])
  const subs = subtrees([s('root'), { ...s('worker', 'root') }, { ...s('advisor', 'root'), kind: 'advisor' }])
  expect(subs.get('root')?.map((d) => d.id)).toEqual(['worker'])
  expect(buildRows([s('root'), { ...s('advisor-root'), kind: 'advisor' }], []).map((r) => r.key).filter((k) => !k.startsWith('h:'))).toEqual(['root'])
})

// 141 §9.1/§9.4: watch-only rows are subtree members and strip dots while the harness says `running`/`requires_action` (Q1: idle is not).
test('observed rows: state mapping, strip membership, source tags, defensive detail', () => {
  expect(observedState('running')).toEqual({ state: 'running' })
  expect(observedState('requires_action')).toEqual({ state: 'approval', tool: 'permission' })
  expect(observedState('failed')).toEqual({ state: 'error' })
  expect(observedState('cancelled')).toEqual({ state: 'cancelled' })
  expect((['pending', 'idle', 'completed', 'unknown'] as const).map((s) => observedState(s).state)).toEqual(['idle', 'idle', 'idle', 'idle'])
  const meta = (state: 'running' | 'idle' | 'requires_action') => receiveComponent('method.agent.output.ObservedMeta', { source: 'omp_task', external: state, state, can_cancel: false, cost_rule: 'counted', detail: null })
  const run = row('run', 'running', 'harness', { kind: 'observed', observed: meta('running'), started_at: '2026-01-01T00:00:01Z' })
  const ask = row('ask', 'approval', 'harness', { kind: 'observed', observed: meta('requires_action'), started_at: '2026-01-01T00:00:02Z' })
  const idle = row('idle', 'idle', 'harness', { kind: 'observed', observed: meta('idle') })
  expect(stripRows({ run, ask, idle }).shown.map((r) => r.id)).toEqual(['run', 'ask'])
  expect(childrenOf([run, idle]).get('harness')?.map((r) => r.id)).toEqual(['run', 'idle'])
  expect(subtrees([s('root'), s('harness', 'root'), { ...s('kid', 'harness'), kind: 'observed' }]).get('root')?.map((d) => d.id)).toEqual(['harness', 'kid'])
  expect((['omp_task', 'opencode_ext', 'opencode_task', 'rfd'] as const).map((source) => sourceTag({ source }))).toEqual(['omp task', 'opencode', 'opencode', 'ACP'])
  expect(harnessName({ source: 'omp_task' }, 'opencode2')).toBe('opencode2')
  expect(harnessName({ source: 'omp_task' }, null)).toBe('omp')
  expect(harnessName({ source: 'rfd' }, undefined)).toBe('the harness')
  // `detail` is the harness's JSON: wrong shapes read as absent, never throw.
  expect(detailOf({ detail: null })).toEqual({})
  expect(detailOf({ detail: [1] })).toEqual({})
  expect(detailOf({ detail: { index: 1, agent: 'scout', tokens: '9k', cost: 0.12, lastIntent: '', completionPercent: 40 } })).toEqual({ index: 1, agent: 'scout', cost: 0.12, completionPercent: 40 })
})

test('subtrees excludes archived non-stream children; finishedSubagentCount skips live, waiting, jobbed, pinned, and parents of live children', () => {
  const root = s('root')
  const archivedKid = { ...s('arch-kid', 'root'), archived: true }
  const liveKid = { ...s('live-kid', 'root'), running: true }
  const doneKid = s('done-kid', 'root')
  const archivedStream = { ...s('s1', 'root'), kind: 'stream' as const, archived: true }
  const subs = subtrees([root, archivedKid, liveKid, doneKid, archivedStream])
  expect(subs.get('root')?.map((x) => x.id)).toEqual(['live-kid', 'done-kid', 's1'])

  const doneRow = waits('idle', 'idle', 'done1')
  const cancelledRow = waits('cancelled', 'idle', 'done2')
  const runningRow = waits('running', 'running', 'run1')
  const waitingRow = waits('idle', 'waiting', 'wait1')
  const jobbedRow = waits('idle', 'idle', 'job1')
  jobbedRow.activity.jobs = 1
  const parentOfLive = waits('idle', 'idle', 'parent-live')
  const liveGc = waits('running', 'running', 'live-gc', 'parent-live')
  const streamRow = row('s1', 'idle', 'root', { kind: 'stream' })

  expect(isFinishedSubagent(doneRow)).toBe(true)
  expect(isFinishedSubagent(cancelledRow)).toBe(true)
  expect(isFinishedSubagent(runningRow)).toBe(false)
  expect(isFinishedSubagent(waitingRow)).toBe(false)
  expect(isFinishedSubagent(jobbedRow)).toBe(false)
  expect(isFinishedSubagent(streamRow)).toBe(false)

  const children = Object.fromEntries(
    [doneRow, cancelledRow, runningRow, waitingRow, jobbedRow, parentOfLive, liveGc, streamRow].map((r) => [r.id, r]),
  )
  // Only `done1` and `done2` are eligible (`parent-live` has live grandchild `live-gc`).
  expect(finishedSubagentCount('root', children, undefined)).toBe(2)

  // Summary fallback when `children` hasn't been fetched yet.
  expect(
    finishedSubagentCount('root', undefined, [
      root,
      archivedKid,
      liveKid,
      doneKid,
      { ...s('pinned-done', 'root'), pinned: true },
    ]),
  ).toBe(1)
})
