import { describe, expect, test } from 'vitest'
import type { Loaded as LoadedPage } from '@/rpc/bindings/method.agent.output'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import type { AskRequested } from '@/rpc/bindings/method.roster.output'
import type { SecretRequested } from '@/store/approvals'
import { createApprovals, createAsks, createSecretRequests } from '@/store/approvals'
import { scope } from '@/store/engine-scope'
import { dispatch, type Entry } from '@/store/sessions'
import { buildRows, type Row } from './rows'

const SESSION = 's-mobile'
const TURN = 't-1'

const basePage = (): Omit<LoadedPage, 'history' | 'first_seq' | 'more'> => ({
  kind: 'chat',
  observed: null,
  harness_model: null,
  resume: null,
  running: true,
  model: 'm',
  effort: null,
  queued: [],
  undone: 0,
  agent: null,
  name: null,
  parent: null,
  skills: [],
  harness_commands: [],
  context_revision: 'rev-1',
  context_editable: false,
  context_reason: 'busy',
  context_estimate: null,
  settled: false,
  todos: null,
  communication: null,
  project: null,
  retention: 'durable',
})

const askEvent = (id: string, session = SESSION): AskRequested => ({
  type: 'AskRequested',
  id,
  session,
  questions: [{ id: 'q1', question: 'Continue?', options: [{ label: 'Yes', description: null }] }],
})

const approvalEvent = (id: string, tool = 'shell', session = SESSION): ApprovalRequested => ({
  type: 'ApprovalRequested',
  id,
  session,
  tool,
  args: { command: 'ls' },
  risk: 'mutating',
  human_only: false,
})

const secretEvent = (id: string, session = SESSION): SecretRequested => ({
  type: 'SecretRequested',
  id,
  session,
  name: 'API_KEY',
  note: 'Needed for deploy',
  current: null,
  title: null,
  fields: [],
})

function toolEntries(entries: readonly Entry[], callId: string) {
  return entries.filter((e): e is Extract<Entry, { kind: 'tool' }> => e.kind === 'tool' && e.callId === callId)
}

function promptCount(rows: readonly Row[], id: string): number {
  let count = 0
  for (const row of rows) {
    if ('prompt' in row && row.prompt.id === id) count++
    if ('prompts' in row && row.prompts) {
      for (const p of row.prompts) if (p.id === id) count++
    }
  }
  return count
}

describe('interactive card deduplication on mobile reconnect and replay', () => {
  test('ToolCallPending and ToolCallStarted upsert by call_id across all interactive card kinds', () => {
    const st = scope('test-dedupe-all-kinds')
    const cases: Array<{ callId: string; name: string; args: Record<string, unknown> }> = [
      { callId: 'c-ask', name: 'ask_user', args: { questions: [{ id: 'q1', question: 'Pick?', options: [] }] } },
      { callId: 'c-shell', name: 'shell', args: { command: 'echo hi' } },
      { callId: 'c-secret', name: 'secret_request', args: { name: 'TOKEN' } },
      { callId: 'c-task', name: 'task_draft', args: { title: 'Ship fix' } },
      { callId: 'c-agent', name: 'agent_draft', args: { name: 'helper' } },
      { callId: 'c-env', name: 'env_draft', args: { name: 'staging' } },
      { callId: 'c-profile', name: 'profile_draft', args: { name: 'work' } },
      { callId: 'c-show', name: 'show', args: { name: 'report.md', content: '# Hi' } },
    ]

    dispatch([{ key: 'agent.events@1', event: { type: 'TurnStarted', session: SESSION, turn: TURN, text: 'go', model: 'm', turn_seq: 1 } }], st)

    for (const c of cases) {
      dispatch(
        [
          { key: 'agent.events@1', event: { type: 'ToolCallPending', session: SESSION, turn: TURN, call_id: c.callId, name: c.name } },
          { key: 'agent.events@1', event: { type: 'ToolCallPending', session: SESSION, turn: TURN, call_id: c.callId, name: c.name } },
          { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: c.callId, name: c.name, args: c.args } },
          { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: c.callId, name: c.name, args: c.args } },
          { key: 'agent.events@1', event: { type: 'ToolCallPending', session: SESSION, turn: TURN, call_id: c.callId, name: c.name } },
        ],
        st,
      )
    }

    const entries = st.sessions.getState().sessions[SESSION]!.entries
    for (const c of cases) {
      const matches = toolEntries(entries, c.callId)
      expect(matches, `expected one entry for ${c.name}`).toHaveLength(1)
      expect(matches[0]!.pending).toBe(false)
      expect(matches[0]!.args).toEqual(c.args)
    }
  })

  test('reconnect history replace followed by replayed ToolCallStarted/ToolCallPending keeps one card per call_id', () => {
    const st = scope('test-dedupe-reconnect-replace')
    // Mobile reconnect runs load_session -> loadHistory('replace') with in-flight tool calls (pending: false, result: null).
    st.sessions.getState().loadHistory(
      SESSION,
      {
        ...basePage(),
        history: [
          { role: 'user', text: 'help', turn: 1, peer: null, vision: null, channel: null, context: null },
          { role: 'tool', call_id: 'c-ask', name: 'ask_user', args: { questions: [{ id: 'q1', question: 'Continue?', options: [] }] }, result: null, files: [], context: null, mcp_app: null },
          { role: 'tool', call_id: 'c-task', name: 'task_draft', args: { title: 'Draft task' }, result: null, files: [], context: null, mcp_app: null },
        ],
        first_seq: 1,
        more: false,
      },
      'replace',
    )

    const initialAskEntryId = toolEntries(st.sessions.getState().sessions[SESSION]!.entries, 'c-ask')[0]!.id

    // Reconnect resubscribes and replays live/relayed tool events and pending prompts.
    dispatch(
      [
        {
          key: 'rpc.stream@1',
          event: {
            type: 'PendingPrompts',
            approvals: [],
            asks: [askEvent('ask-1'), askEvent('ask-1')],
            secrets: [],
          },
        },
        { key: 'agent.events@1', event: { type: 'ToolCallPending', session: SESSION, turn: TURN, call_id: 'c-ask', name: 'ask_user' } },
        { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: 'c-ask', name: 'ask_user', args: { questions: [{ id: 'q1', question: 'Continue?', options: [] }] } } },
        { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: 'c-task', name: 'task_draft', args: { title: 'Draft task' } } },
        { key: 'tools.ask-requested@1', event: askEvent('ask-1') },
      ],
      st,
    )

    const entries = st.sessions.getState().sessions[SESSION]!.entries
    expect(toolEntries(entries, 'c-ask')).toHaveLength(1)
    expect(toolEntries(entries, 'c-ask')[0]!.id).toBe(initialAskEntryId)
    expect(toolEntries(entries, 'c-task')).toHaveLength(1)

    const pending = [...st.approvals.getState().pending, ...st.asks.getState().pending, ...st.secretRequests.getState().pending]
    const rows = buildRows(entries, pending, SESSION, undefined, true)
    expect(promptCount(rows, 'ask-1')).toBe(1)
  })

  test('replayed ToolCallStarted or ToolCallPending after ToolCallFinished preserves the finished card without duplicating', () => {
    const st = scope('test-dedupe-after-finish')
    dispatch(
      [
        { key: 'agent.events@1', event: { type: 'TurnStarted', session: SESSION, turn: TURN, text: 'go', model: 'm', turn_seq: 1 } },
        { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: 'c-agent', name: 'agent_draft', args: { name: 'bot' } } },
        { key: 'agent.events@1', event: { type: 'ToolCallFinished', session: SESSION, turn: TURN, call_id: 'c-agent', output: 'drafted', is_error: false, files: [] } },
        { key: 'agent.events@1', event: { type: 'ToolCallPending', session: SESSION, turn: TURN, call_id: 'c-agent', name: 'agent_draft' } },
        { key: 'agent.events@1', event: { type: 'ToolCallStarted', session: SESSION, turn: TURN, call_id: 'c-agent', name: 'agent_draft', args: { name: 'bot' } } },
      ],
      st,
    )

    const matches = toolEntries(st.sessions.getState().sessions[SESSION]!.entries, 'c-agent')
    expect(matches).toHaveLength(1)
    expect(matches[0]!.result).toEqual({ output: 'drafted', isError: false, files: [] })
  })

  test('PendingPrompts replace and buildRows deduplicate approvals, asks, and secret requests by id', () => {
    const approvals = createApprovals()
    const asks = createAsks()
    const secrets = createSecretRequests()

    const a1 = approvalEvent('ap-1')
    const q1 = askEvent('ask-1')
    const s1 = secretEvent('sec-1')

    approvals.getState().replace([a1, { ...a1 }])
    asks.getState().replace([q1, { ...q1 }])
    secrets.getState().replace([s1, { ...s1 }])

    expect(approvals.getState().pending).toHaveLength(1)
    expect(asks.getState().pending).toHaveLength(1)
    expect(secrets.getState().pending).toHaveLength(1)

    const entries: Entry[] = [
      { id: 'e1', kind: 'tool', callId: 'c1', name: 'ask_user', args: {}, pending: false, child: false },
      { id: 'e2', kind: 'tool', callId: 'c2', name: 'shell', args: {}, pending: false, child: false },
      { id: 'e3', kind: 'tool', callId: 'c3', name: 'secret_request', args: {}, pending: false, child: false },
    ]
    // Even if a caller passes duplicate prompt objects directly to buildRows, each prompt id renders once.
    const rows = buildRows(entries, [a1, { ...a1 }, q1, { ...q1 }, s1, { ...s1 }], SESSION, undefined, false)
    expect(promptCount(rows, 'ap-1')).toBe(1)
    expect(promptCount(rows, 'ask-1')).toBe(1)
    expect(promptCount(rows, 'sec-1')).toBe(1)
  })

  test('loadHistory replace and prepend deduplicate overlapping tool call_ids', () => {
    const st = scope('test-dedupe-history')
    st.sessions.getState().loadHistory(
      SESSION,
      {
        ...basePage(),
        history: [
          { role: 'tool', call_id: 'c-dup', name: 'task_draft', args: { title: 'One' }, result: null, files: [], context: null, mcp_app: null },
          { role: 'tool', call_id: 'c-dup', name: 'task_draft', args: { title: 'One' }, result: ['ok', false], files: [], context: null, mcp_app: null },
        ],
        first_seq: 10,
        more: true,
      },
      'replace',
    )
    expect(toolEntries(st.sessions.getState().sessions[SESSION]!.entries, 'c-dup')).toHaveLength(1)
    expect(toolEntries(st.sessions.getState().sessions[SESSION]!.entries, 'c-dup')[0]!.result?.output).toBe('ok')

    st.sessions.getState().loadHistory(
      SESSION,
      {
        ...basePage(),
        history: [
          { role: 'tool', call_id: 'c-old', name: 'agent_draft', args: { name: 'a' }, result: ['done', false], files: [], context: null, mcp_app: null },
          { role: 'tool', call_id: 'c-dup', name: 'task_draft', args: { title: 'One' }, result: null, files: [], context: null, mcp_app: null },
        ],
        first_seq: 1,
        more: false,
      },
      'prepend',
    )
    const entries = st.sessions.getState().sessions[SESSION]!.entries
    expect(toolEntries(entries, 'c-old')).toHaveLength(1)
    expect(toolEntries(entries, 'c-dup')).toHaveLength(1)
    expect(toolEntries(entries, 'c-dup')[0]!.result?.output).toBe('ok')
  })
})
