import { expect, test } from 'vitest'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Entry } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'
import {
  allStreamsOf,
  buildRailGeometry,
  isStreamRow,
  liveStreamsOf,
  nonStreamChildren,
  parallelStreamRefusal,
  streamColor,
  streamTaskLabel,
  streamTaskOf,
} from './streams'

const summary = (
  id: string,
  extra: Partial<SessionSummary> = {},
): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    created_at: '2026-12-04T10:00:00Z',
    updated_at: '2026-12-04T10:05:00Z',
    title: id,
    tags: [],
    model: 'claude-sonnet-4',
    parent: null,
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
    memory: 'log',
    here: true,
    observed: null,
    desk: null,
    ...extra,
  })

const agentRow = (id: string, parent: string, extra: Partial<AgentInfo> = {}): AgentInfo =>
  receiveComponent('method.agent.output.AgentInfo', {
    id,
    name: id,
    parent,
    depth: 1,
    agent: null,
    model: 'claude-sonnet-4',
    state: { state: 'running' },
    started_at: '2026-12-04T10:01:00Z',
    finished_at: null,
    last: '',
    ...extra,
  })

const taskRow = (id: string, title: string, session?: string): Task =>
  ({
    id,
    title,
    state: 'doing',
    checkout: session ? { session, engine: 'local', epoch: 1 } : null,
  }) as unknown as Task

test('streamColor uses mineral chart palette and never carnelian', () => {
  expect(streamColor('s0')).toBe('var(--fg-accent)')
  expect(streamColor('s1')).toBe('var(--chart-1)')
  expect(streamColor('s2')).toBe('var(--chart-2)')
  expect(streamColor('s8')).toBe('var(--chart-8)')
  expect(streamColor('s9')).toBe('var(--chart-1)')
  for (let i = 0; i <= 16; i++) {
    const c = streamColor(`s${i}`)
    expect(c).not.toContain('danger')
    expect(c).not.toContain('carnelian')
  }
})

test('liveStreamsOf hides archived streams and works for both desks and log-mode chats', () => {
  const deskId = 'desk-ops'
  const chatId = 'chat-plain'
  const sessions: SessionSummary[] = [
    summary(deskId, { desk: 'ops', running: true }),
    summary(chatId, { desk: null, memory: 'log', running: true }),
    summary('st-1', { kind: 'stream', parent: deskId, stream_of: deskId, name: 's1', stream_fork_seq: 184, running: true, archived: false }),
    summary('st-2', { kind: 'stream', parent: deskId, stream_of: deskId, name: 's2', stream_fork_seq: 179, running: false, archived: true }),
    summary('st-3', { kind: 'stream', parent: chatId, stream_of: chatId, name: 's1', stream_fork_seq: 42, running: true, archived: false }),
    summary('st-4', { kind: 'stream', parent: chatId, stream_of: chatId, name: 's2', stream_fork_seq: 30, running: false, archived: true }),
  ]
  const children: Record<string, AgentInfo> = {
    'st-1': agentRow('st-1', deskId, { name: 's1', kind: 'stream', stream_fork_seq: 184 }),
    'st-2': agentRow('st-2', deskId, { name: 's2', kind: 'stream', stream_fork_seq: 179, state: { state: 'idle' } }),
    'sub-1': agentRow('sub-1', deskId, { name: 'scout', kind: 'chat' }),
  }

  const chatLive = liveStreamsOf(chatId, sessions, {})
  expect(chatLive.map((s) => [s.id, s.label, s.live, s.forkSeq])).toEqual([['st-3', 's1', true, 42]])
  const chatAll = allStreamsOf(chatId, sessions, {})
  expect(chatAll.map((s) => [s.id, s.label, s.live, s.archived])).toEqual([
    ['st-3', 's1', true, false],
    ['st-4', 's2', false, true],
  ])

  const live = liveStreamsOf(deskId, sessions, children)
  expect(live.map((s) => [s.id, s.label, s.live, s.forkSeq])).toEqual([['st-1', 's1', true, 184]])

  const all = allStreamsOf(deskId, sessions, children)
  expect(all.map((s) => [s.id, s.label, s.live, s.archived])).toEqual([
    ['st-1', 's1', true, false],
    ['st-2', 's2', false, true],
  ])
})

test('parallelStreamRefusal mirrors ForkStream and fork_stream_before refusals verbatim', () => {
  expect(parallelStreamRefusal({ priv: false, memory: 'log' })).toBeNull()
  expect(parallelStreamRefusal({ priv: false, retention: 'durable', memory: 'epochs' })).toBe(
    'desk streams require log memory mode',
  )
  expect(parallelStreamRefusal({ priv: false, retention: 'durable', memory: 'endless' })).toBe(
    'desk streams require log memory mode',
  )
  expect(parallelStreamRefusal({ priv: true, memory: 'log' })).toBe(
    'cannot fork stream from private session',
  )
  expect(parallelStreamRefusal({ priv: false, retention: 'private', memory: 'log' })).toBe(
    'cannot fork stream from private session',
  )
  expect(parallelStreamRefusal({ priv: false, kind: 'stream', memory: 'log' })).toBe(
    'streams cannot fork',
  )
  expect(parallelStreamRefusal({ priv: false, streamOf: 'root-1', memory: 'log' })).toBe(
    'streams cannot fork',
  )
  expect(parallelStreamRefusal({ priv: false, harness: 'claude', memory: 'log' })).toBe(
    'cannot fork an external harness session',
  )
})

test('nonStreamChildren excludes kind=stream rows while keeping subagents spawned by streams', () => {
  const children: Record<string, AgentInfo> = {
    s1: agentRow('s1', 'desk', { name: 's1', kind: 'stream' }),
    subOfStream: agentRow('subOfStream', 's1', { name: 'helper', depth: 2, kind: 'chat' }),
    subOfDesk: agentRow('subOfDesk', 'desk', { name: 'scout', depth: 1, kind: 'chat' }),
  }
  expect(isStreamRow(children.s1)).toBe(true)
  expect(isStreamRow(children.subOfStream)).toBe(false)
  expect(Object.keys(nonStreamChildren(children)).sort()).toEqual(['subOfDesk', 'subOfStream'])
})

test('streamTaskOf matches Task.checkout.session and falls back to wake entry then summary/last', () => {
  const tasks = [taskRow('T-412', 'cert expiry', 'st-1')]
  expect(streamTaskOf('st-1', tasks)).toEqual({ id: 'T-412', title: 'cert expiry', state: 'doing' })
  expect(streamTaskLabel(streamTaskOf('st-1', tasks))).toBe('T-412 · cert expiry')

  const wakeEntries: Entry[] = [{ id: 'e1', kind: 'wake', task: 'T-398', title: 'rotate grafana', reason: 'assigned', state: 'doing' }]
  expect(streamTaskOf('st-2', tasks, { entries: wakeEntries })).toEqual({
    id: 'T-398',
    title: 'rotate grafana',
    state: 'doing',
  })

  expect(streamTaskOf('st-3', tasks, null, summary('st-3', { name: 's3', title: 'investigate ingress' }))).toEqual({
    id: null,
    title: 'investigate ingress',
    state: null,
  })

  expect(streamTaskOf('st-4', tasks, null, summary('st-4', { name: 's4', title: 's4' }), agentRow('st-4', 'desk', { name: 's4', last: 'checking pods' }))).toEqual({
    id: null,
    title: 'checking pods',
    state: null,
  })
})

test('buildRailGeometry returns null when 0 streams are live; anchors forks and done joins when live >= 1', () => {
  const deskId = 'desk-ops'
  const sessions: SessionSummary[] = [
    summary(deskId, { desk: 'ops', running: true }),
    summary('st-1', { kind: 'stream', parent: deskId, stream_of: deskId, name: 's1', stream_fork_seq: 184, running: true, archived: false }),
    summary('st-2', { kind: 'stream', parent: deskId, stream_of: deskId, name: 's2', stream_fork_seq: 179, running: false, archived: true }),
  ]
  const entries: Entry[] = [
    { id: 'e1', kind: 'user', text: 'review deploy', turn: 179 },
    { id: 'e2', kind: 'assistant', text: 'reading plan', open: false, context: { target: { kind: 'message', seq: 184 }, active: true, removed: false, remove_with: [], attachments: [] } },
    { id: 'e3', kind: 'stream_done', stream: 's2', text: 'T-398 → review, 9 turns, $0.06', summary: 'T-398 → review', turns: 9, cost: '$0.06', seq: 186 },
  ]
  const offsets = new Map<string, number>([
    ['e1', 60],
    ['e2', 150],
    ['e3', 320],
  ])

  const all = allStreamsOf(deskId, sessions, {})
  const geo = buildRailGeometry(all, entries, offsets, { height: 500, deskRunning: true, deskId })
  expect(geo).not.toBeNull()
  expect(geo!.lanes.map((l) => [l.label, l.live, l.doneJoined])).toEqual([
    ['s0', true, false],
    ['s1', true, false],
    ['s2', false, true],
  ])
  const s1Lane = geo!.lanes.find((l) => l.label === 's1')!
  const s2Lane = geo!.lanes.find((l) => l.label === 's2')!
  expect(s1Lane.forkY).toBe(150)
  expect(s2Lane.forkY).toBe(60)
  expect(s2Lane.endY).toBe(320)
  expect(s2Lane.path).toContain(`C `) // fork curve + done-join curve

  // When no streams are live, the whole rail collapses (`null`), even if a finished stream has a done row.
  const onlyDone = all.filter((s) => !s.live)
  expect(buildRailGeometry(onlyDone, entries, offsets, { height: 500 })).toBeNull()
})
