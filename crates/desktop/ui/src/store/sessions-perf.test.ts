import { describe, expect, test } from 'vitest'
import type { Loaded as LoadedPage } from '@/rpc/bindings/method.agent.output'
import type { Usage } from '@/rpc/bindings/event.agent_2eevents.output'
import { coalesceEvents, createSessions } from './sessions'
import type { UiEvent as WireEvent } from '@/store/ui-events'

const usage: Usage = { prompt: 10, completion: 5, cached: 0 }

function makeHistory(
  text: string,
  meta?: { name?: string | null; parent?: string | null; model?: string },
): LoadedPage {
  return {
    history: [
      { role: 'user', text: 'hi' },
      { role: 'assistant', text },
    ],
    todos: [],
    more: false,
    settled: true,
    running: false,
    first_seq: 1,
    name: meta?.name ?? null,
    parent: meta?.parent ?? null,
    model: meta?.model ?? 'claude',
    effort: null,
    queued: [],
    undone: false,
    agent: null,
    kind: 'chat',
    observed: null,
    skills: [],
    context_revision: 0,
    context_editable: true,
    context_reason: null,
  } as unknown as LoadedPage
}

describe('coalesceEvents', () => {
  test('merges consecutive TextDelta and ReasoningDelta frames per session', () => {
    const events: WireEvent[] = [
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'Hel' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'lo ' },
      { type: 'TextDelta', session: 's2', turn: 't2', text: 'Foo' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'world' },
      { type: 'TextDelta', session: 's2', turn: 't2', text: 'Bar' },
    ]
    const out = coalesceEvents(events)
    expect(out).toEqual([
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'Hello world' },
      { type: 'TextDelta', session: 's2', turn: 't2', text: 'FooBar' },
    ])
  })

  test('preserves barrier ordering between TextDelta, ReasoningDelta, and tool/turn events', () => {
    const events: WireEvent[] = [
      { type: 'ReasoningDelta', session: 's1', turn: 't1', text: 'a' },
      { type: 'ReasoningDelta', session: 's1', turn: 't1', text: 'b' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'x' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'y' },
      {
        type: 'ToolCallStarted',
        session: 's1',
        turn: 't1',
        call_id: 'c1',
        name: 'shell',
        args: { cmd: 'ls' },
      },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'z' },
    ]
    const out = coalesceEvents(events)
    expect(out).toHaveLength(4)
    expect(out[0]).toEqual({ type: 'ReasoningDelta', session: 's1', turn: 't1', text: 'ab' })
    expect(out[1]).toEqual({ type: 'TextDelta', session: 's1', turn: 't1', text: 'xy' })
    expect(out[2]!.type).toBe('ToolCallStarted')
    expect(out[3]).toEqual({ type: 'TextDelta', session: 's1', turn: 't1', text: 'z' })
  })

  test('collapses repeated ToolCallProgress frames for the same call_id in place to only the latest', () => {
    const events: WireEvent[] = [
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c1', args: '{"title":"a' },
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c1', args: '{"title":"ab' },
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c2', args: '{"x":1' },
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c1', args: '{"title":"abc"}' },
    ]
    const out = coalesceEvents(events)
    expect(out).toEqual([
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c1', args: '{"title":"abc"}' },
      { type: 'ToolCallProgress', session: 's1', turn: 't1', call_id: 'c2', args: '{"x":1' },
    ])
  })
})

describe('streaming metadata, activeSessionsKey, and jsonrepair guards', () => {
  test('batch of TextDeltas maintains lastAssistantId, hasInterrupted, entriesVersion, and stable activeSessionsKey', () => {
    const store = createSessions()
    const st = store.getState()
    st.ensure('s1')
    expect(store.getState().activeSessionsKey).toBe('')

    st.applyEvents([
      { type: 'TurnStarted', session: 's1', turn: 't1', text: 'go', model: 'm', turn_seq: 1 },
    ])
    const activeKeyAfterStart = store.getState().activeSessionsKey
    expect(activeKeyAfterStart).not.toBe('')

    // First delta creates the assistant entry -> sets lastAssistantId & bumps entriesVersion
    st.applyEvents([
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'A' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'B' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'C' },
    ])
    const s1AfterFirst = store.getState().sessions.s1!
    expect(s1AfterFirst.lastAssistantId).not.toBeNull()
    const tail = s1AfterFirst.entries[s1AfterFirst.entries.length - 1]
    expect(tail).toMatchObject({ kind: 'assistant', text: 'ABC', open: true })
    expect(s1AfterFirst.lastAssistantId).toBe(tail!.id)
    expect(store.getState().activeSessionsKey).toBe(activeKeyAfterStart)
    const verAfterCreate = s1AfterFirst.entriesVersion

    // Subsequent streaming batch appends to same open assistant entry -> entriesVersion & activeSessionsKey stay unchanged!
    st.applyEvents([
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'D' },
      { type: 'TextDelta', session: 's1', turn: 't1', text: 'E' },
    ])
    const s1AfterSecond = store.getState().sessions.s1!
    expect(s1AfterSecond.entries[s1AfterSecond.entries.length - 1]).toMatchObject({
      kind: 'assistant',
      text: 'ABCDE',
    })
    expect(s1AfterSecond.entriesVersion).toBe(verAfterCreate)
    expect(store.getState().activeSessionsKey).toBe(activeKeyAfterStart)

    // TurnFinished transitions activeSessionsKey back to empty
    st.applyEvents([
      { type: 'TurnFinished', session: 's1', turn: 't1', stop_reason: 'stop', usage, context: 15 },
    ])
    expect(store.getState().activeSessionsKey).toBe('')
  })

  test('ToolCallProgress parses app partial args once and skips parsing for non-show/non-app tools', () => {
    const store = createSessions()
    const st = store.getState()
    st.ensure('s1')
    const appArgs = '{"name":"demo","title":"Demo","source":"root = Stack([title])\\ntitle = Text(\\"Hi'
    const shellArgs = '{"cmd":"echo hello'
    st.applyEvents([
      { type: 'TurnStarted', session: 's1', turn: 't1', text: 'go', model: 'm', turn_seq: 1 },
      { type: 'ToolCallPending', session: 's1', turn: 't1', call_id: 'c_app', name: 'app' },
      { type: 'ToolCallPending', session: 's1', turn: 't1', call_id: 'c_shell', name: 'shell' },
      {
        type: 'ToolCallProgress',
        session: 's1',
        turn: 't1',
        call_id: 'c_app',
        args: appArgs,
      },
      {
        type: 'ToolCallProgress',
        session: 's1',
        turn: 't1',
        call_id: 'c_shell',
        args: shellArgs,
      },
    ])
    const s1 = store.getState().sessions.s1!
    expect(s1.appDrafts.get('c_app')).toMatchObject({
      name: 'demo',
      title: 'Demo',
      source: 'root = Stack([title])\ntitle = Text("Hi',
      bytes: appArgs.length,
      status: 'streaming',
    })
    expect(s1.progress.get('c_shell')).toEqual({ bytes: shellArgs.length })
  })
})

describe('session LRU eviction', () => {
  test('evicts oldest inactive loaded sessions beyond lruLimit while keeping sidebar metadata', () => {
    const store = createSessions({ lruLimit: 3 })
    const st = store.getState()

    for (let i = 1; i <= 5; i++) {
      const id = `s${i}`
      st.loadHistory(
        id,
        makeHistory(`reply ${i}`, { name: `Agent ${i}`, parent: 'root', model: 'claude' }),
        'replace',
      )
    }

    const sessions = store.getState().sessions
    // s1 and s2 should be evicted; s3, s4, s5 remain loaded
    expect(sessions.s1!.loaded).toBe(false)
    expect(sessions.s1!.entries).toEqual([])
    expect(sessions.s1!.name).toBe('Agent 1')
    expect(sessions.s1!.parent).toBe('root')
    expect(sessions.s1!.model).toBe('claude')

    expect(sessions.s2!.loaded).toBe(false)
    expect(sessions.s2!.entries).toEqual([])

    expect(sessions.s3!.loaded).toBe(true)
    expect(sessions.s4!.loaded).toBe(true)
    expect(sessions.s5!.loaded).toBe(true)
  })

  test('touch promotes an older session so it is retained over less-recently-viewed sessions', () => {
    const store = createSessions({ lruLimit: 2 })
    const st = store.getState()

    st.loadHistory('s1', makeHistory('one'), 'replace')
    st.loadHistory('s2', makeHistory('two'), 'replace')
    // Touch s1 so s2 becomes the LRU candidate
    st.touch('s1')
    st.loadHistory('s3', makeHistory('three'), 'replace')

    const sessions = store.getState().sessions
    expect(sessions.s1!.loaded).toBe(true)
    expect(sessions.s2!.loaded).toBe(false)
    expect(sessions.s2!.entries).toEqual([])
    expect(sessions.s3!.loaded).toBe(true)
  })

  test('never evicts running, pinned, or pane-protected sessions', () => {
    const store = createSessions({ lruLimit: 2, getProtected: () => ['s1'] })
    const st = store.getState()

    st.loadHistory('s1', makeHistory('open pane'), 'replace')
    st.loadHistory('s2', makeHistory('running'), 'replace')
    st.applyEvents([
      { type: 'TurnStarted', session: 's2', turn: 't1', text: 'work', model: 'm', turn_seq: 1 },
    ])
    const unpinS3 = st.pin('s3')
    st.loadHistory('s3', makeHistory('pinned transcript'), 'replace')
    st.loadHistory('s4', makeHistory('inactive'), 'replace')
    st.loadHistory('s5', makeHistory('newest'), 'replace')

    const sessions = store.getState().sessions
    // s1 protected by getProtected, s2 running, s3 pinned, s5 current -> only s4 is evictable!
    expect(sessions.s1!.loaded).toBe(true)
    expect(sessions.s2!.loaded).toBe(true)
    expect(sessions.s3!.loaded).toBe(true)
    expect(sessions.s4!.loaded).toBe(false)
    expect(sessions.s5!.loaded).toBe(true)

    // Unpinning s3 allows it to be evicted on the next load
    unpinS3()
    st.loadHistory('s6', makeHistory('even newer'), 'replace')
    expect(store.getState().sessions.s3!.loaded).toBe(false)
  })
})
