// 114 + Sky's 16:55 correction: a decision ask is never a chat card (D1); every other loose prompt stays appended at
// the bottom, as before 114, so an open approval or question is never lost in the transcript after a reload.
import { expect, test } from 'vitest'
import type { ApprovalRequested } from "@/rpc/bindings/event.rpc_2estream.output"
import type { AskRequested } from "@/rpc/bindings/method.roster.output"
import type { AgentInfo } from '@/store/ui-events'
import type { Entry } from '@/store/sessions'
import { GAP_MS } from '@/lib/time'
import { buildRows, type Row } from './rows'

const user = (id: string, at: number): Entry => ({ id, kind: 'user', text: id, at, turn: 1 })
const tool = (id: string, name: string, at: number, done = true): Entry => ({
  id,
  kind: 'tool',
  callId: id,
  name,
  args: {},
  pending: false,
  child: false,
  at,
  ...(done ? { result: { ok: true, output: 'done' } as never } : {}),
})
const approval = (id: string, tool: string, session = 'desk'): ApprovalRequested => ({ type: 'ApprovalRequested', id, session, tool, args: {}, risk: 'mutating', human_only: false })
const ask = (id: string, session = 'desk', questionId = 'q'): AskRequested => ({
  type: 'AskRequested',
  id,
  session,
  questions: [{ id: questionId, question: 'which?', options: [] }],
})
const child: Record<string, AgentInfo> = { kid: { id: 'kid', name: 'kid' } as AgentInfo }

/** `u1`, `tool`, `p:<id>`, `batch:<id>`, `gap` per row. */
const shape = (rows: Row[]) =>
  rows.map((r) =>
    'entry' in r
      ? r.entry.id
      : 'run' in r
        ? `run:${r.run[0]!.id}`
        : 'activity' in r
          ? `activity:${r.key}`
          : 'prompt' in r
            ? `p:${r.prompt.id}`
            : 'batch' in r
              ? r.batch.id
              : 'group' in r
                ? r.group.id
                : 'gap',
  )

const T = 1_000_000
const entries = [user('u1', T), tool('t1', 'escalate', T + 10), user('u2', T + 20), tool('t2', 'shell', T + 30, false)]

test('approval under its own unfinished tool row, not loose (R2)', () => {
  const rows = buildRows(entries, [approval('a', 'shell')], 'desk', undefined, false)
  expect(shape(rows)).toEqual(['u1', 't1', 'u2', 't2'])
  expect((rows[3] as Extract<Row, { entry: Entry }>).prompts?.map((p) => p.id)).toEqual(['a'])
})

test('decision ask is dropped from rows entirely (with and without an escalate row, own session and child session)', () => {
  const decision = (id: string, session: string) => ask(id, session, 'decision:0199-abc')
  for (const es of [entries, entries.filter((e) => e.id !== 't1')]) {
    const rows = buildRows(es, [decision('d-own', 'desk'), decision('d-kid', 'kid')], 'desk', child, false)
    expect(shape(rows)).toEqual(es.map((e) => e.id))
    expect(rows.every((r) => !('prompts' in r) || r.prompts === null)).toBe(true)
  }
})

test('loose prompts (child approval, direct ask without a row) are appended at the end in pending order', () => {
  const rows = buildRows(entries, [approval('ka', 'shell', 'kid'), ask('q1'), approval('a', 'shell')], 'desk', child, false)
  expect(shape(rows)).toEqual(['u1', 't1', 'u2', 't2', 'p:ka', 'p:q1'])
  expect((rows[4] as Extract<Row, { prompt: unknown }>).from?.id).toBe('kid')
  expect((rows[5] as Extract<Row, { prompt: unknown }>).from).toBeUndefined()
  // An unknown session (not in the subtree) is not this transcript's business.
  expect(shape(buildRows(entries, [approval('x', 'shell', 'other')], 'desk', child, false))).toEqual(['u1', 't1', 'u2', 't2'])
})

test('a prompt row carries no at; withGaps sees entries only', () => {
  const es = [user('u1', T), user('u2', T + 3 * GAP_MS)]
  const rows = buildRows(es, [ask('q')], 'desk', undefined, false)
  expect(shape(rows)).toEqual(['u1', 'gap', 'u2', 'p:q'])
  expect('at' in (rows[3] as object)).toBe(false)
})

test('buildRows passes the pinned thinking ids to foldRuns; with collapse off nothing folds either way', () => {
  const think: Entry = { id: 'r', kind: 'reasoning', text: 'hm', done: false, at: T + 15 }
  const es = [tool('t1', 'shell', T), tool('t2', 'shell', T + 10), think, tool('t3', 'shell', T + 20), tool('t4', 'shell', T + 30)]
  expect(shape(buildRows(es, [], 'desk', undefined, true))).toEqual(['run:t1'])
  expect(shape(buildRows(es, [], 'desk', undefined, true, new Set(['r'])))).toEqual(['run:t1', 'r', 'run:t3'])
  expect(shape(buildRows(es, [], 'desk', undefined, false, new Set(['r'])))).toEqual(['t1', 't2', 'r', 't3', 't4'])
})

test('batched secret-read approvals (>= 2) collapse into one batch row; single-approval batch keeps ApprovalCard', () => {
  const a1 = approval('a1', 'shell', 'desk')
  const a2 = approval('a2', 'shell', 'kid')
  const batch2 = {
    id: 'batch:desk:1',
    rootSession: 'desk',
    approvals: [a1, a2],
    ids: ['a1', 'a2'],
    openedAt: T,
    lastArrivedAt: T + 1000,
    closesAt: T + 6000,
    sealed: false,
    snapshot: false,
  }
  const rows = buildRows(entries, [a1, a2], 'desk', child, false, undefined, [], [batch2])
  expect(shape(rows)).toEqual(['u1', 't1', 'u2', 't2', 'batch:desk:1'])
  expect((rows[3] as Extract<Row, { entry: Entry }>).prompts).toBeNull()

  // A 1-item bucket does NOT collapse into a batch row.
  const batch1 = { ...batch2, id: 'batch:desk:2', approvals: [a1], ids: ['a1'] }
  const single = buildRows(entries, [a1], 'desk', child, false, undefined, [], [batch1])
  expect(shape(single)).toEqual(['u1', 't1', 'u2', 't2'])
  expect((single[3] as Extract<Row, { entry: Entry }>).prompts?.map((p) => p.id)).toEqual(['a1'])
})

test('buildRows collapses consecutive mixed activity items into one activity row when collapse is on and attaches pending prompts to it', () => {
  const recalled: Entry = { id: 'n1', kind: 'info', label: 'Recalled from log', text: 'hit', at: T + 5 }
  const think: Entry = { id: 'r1', kind: 'reasoning', text: 'plan', done: true, at: T + 10 }
  const pendingShell = tool('t2', 'shell', T + 20, false)
  const reply: Entry = { id: 'a1', kind: 'assistant', text: 'answer', open: false, at: T + 30 }
  const es = [user('u1', T), recalled, think, pendingShell, reply]

  const collapsed = buildRows(es, [approval('ap1', 'shell')], 'desk', undefined, true)
  expect(shape(collapsed)).toEqual(['u1', 'activity:n1', 'a1'])
  expect((collapsed[1] as Extract<Row, { activity: unknown }>).prompts?.map((p) => p.id)).toEqual(['ap1'])

  // With collapse off, activity rows stay separate.
  const expanded = buildRows(es, [approval('ap1', 'shell')], 'desk', undefined, false)
  expect(shape(expanded)).toEqual(['u1', 'n1', 'r1', 't2', 'a1'])
  expect((expanded[3] as Extract<Row, { entry: Entry }>).prompts?.map((p) => p.id)).toEqual(['ap1'])
})

test('239 grouped approvals collapse into one group row while destructive and ungrouped approvals keep their own cards', () => {
  const g1 = approval('g1', 'shell', 'desk')
  const g2 = approval('g2', 'shell', 'kid')
  const g3 = approval('g3', 'shell', 'desk')
  const dest: ApprovalRequested = { ...approval('d1', 'pods_delete', 'desk'), risk: 'destructive' }
  const group = {
    id: 'group:desk:shell:mutating:1',
    rootSession: 'desk',
    tool: 'shell',
    risk: 'mutating' as const,
    members: [
      { approval: g1, outcome: 'pending' as const },
      { approval: g2, outcome: 'pending' as const },
      { approval: g3, outcome: 'pending' as const },
    ],
    ids: ['g1', 'g2', 'g3'],
    openedAt: T,
    lastArrivedAt: T + 300,
    closesAt: T + 1800,
    sealed: true,
    activated: true,
    snapshot: false,
  }
  const rows = buildRows(entries, [g1, g2, g3, dest], 'desk', child, false, undefined, [], [], [group])
  expect(shape(rows)).toEqual(['u1', 't1', 'u2', 't2', 'p:d1', 'group:desk:shell:mutating:1'])
  expect((rows[3] as Extract<Row, { entry: Entry }>).prompts).toBeNull()

  // An unactivated bucket (< min_group_size) does NOT collapse into a group row.
  const unactivated = { ...group, id: 'group:desk:shell:mutating:2', activated: false }
  const separate = buildRows(entries, [g1, g2], 'desk', child, false, undefined, [], [], [unactivated])
  expect(shape(separate)).toEqual(['u1', 't1', 'u2', 't2', 'p:g2'])
  expect((separate[3] as Extract<Row, { entry: Entry }>).prompts?.map((p) => p.id)).toEqual(['g1'])
})
