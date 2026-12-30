import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useAnimations } from '@/lib/animations'
import type * as Rpc from '@/lib/rpc'
import { disclosureKey, useToolRuns } from '@/lib/tool-runs'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import type { Entry } from '@/store/sessions'
import {
  ActivityGroupCard,
  activityKey,
  foldActivity,
  isActivityGroup,
  isActivityItem,
  summarizeActivity,
} from './ActivityGroupCard'
import { toolKey } from './disclosure'
import { foldRuns } from './ToolRunCard'

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => children }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/components/ui/tooltip', () => ({
  Tooltip: ({ children }: { children: unknown }) => children,
  TooltipTrigger: ({ children }: { children: unknown }) => children,
  TooltipContent: () => null,
}))

type Tool = Extract<Entry, { kind: 'tool' }>
const tool = (n: number, extra: Partial<Tool> = {}): Tool => ({
  id: `e${n}`,
  kind: 'tool',
  callId: `c${n}`,
  name: `t${n}`,
  args: { n },
  pending: false,
  child: false,
  result: { output: `out ${n}\nmore`, isError: false, files: [] },
  ...extra,
})
const py = (id: string, n: number, extra: Partial<Tool> = {}): Tool =>
  tool(n, { name: 'python', callId: id, args: { code: `# ${id}` }, ...extra })
const child = (cellId: string, idx: number, n: number, extra: Partial<Tool> = {}): Tool =>
  tool(n, { callId: `${cellId}.${idx}`, child: true, name: `k${idx}`, ...extra })
const thought = (id: string, done = true, text = 'hm'): Entry => ({ id, kind: 'reasoning', text, done })
const note = (id: string, label: string, text = 'details'): Entry => ({ id, kind: 'info', label, text })
const assistant = (id: string, text = 'Done.'): Entry => ({ id, kind: 'assistant', text, open: false })
const user = (id: string, text = 'hi'): Entry => ({ id, kind: 'user', text, turn: 1 })

let unmount = () => {}
beforeEach(() => {
  useToolRuns.setState({ disclosed: {}, thinking: {}, pinned: new Set() })
  useAnimations.getState().setEnabled(false)
})
afterEach(() => {
  act(() => unmount())
  unmount = () => {}
  document.body.innerHTML = ''
  useToolRuns.setState({ disclosed: {}, thinking: {}, pinned: new Set() })
  useAnimations.getState().setEnabled(true)
})

test('foldActivity: owner example — all consecutive activity rows collapse into one group, broken by assistant prose', () => {
  const recalled = note('n1', 'Recalled from log', 'hit 1')
  const t1 = thought('r1')
  const pyFail1 = py('p1', 10, { result: { output: 'ERROR: type check failed at line 3', isError: true, files: [] } })
  const pyFail2 = py('p2', 20, { result: { output: 'ERROR: still failing', isError: true, files: [] } })
  const pyOk4 = [
    py('p3', 30),
    child('p3', 1, 31),
    child('p3', 2, 32),
    child('p3', 3, 33),
    child('p3', 4, 34, { result: { output: '---\n' + 'line\n'.repeat(24), isError: false, files: [] } }),
  ]
  const pyShellFail = [
    py('p4', 40, { result: { output: 'RuntimeError: shell failed', isError: true, files: [] } }),
    child('p4', 1, 41, { name: 'shell', result: { output: 'exit 1', isError: true, files: [] } }),
  ]
  const t2 = thought('r2')
  const pyOk3 = [
    py('p5', 50),
    child('p5', 1, 51),
    child('p5', 2, 52),
    child('p5', 3, 53, { result: { output: 'r1 set: fires at 12:00', isError: false, files: [] } }),
  ]
  const prose = assistant('a1', 'All set.')

  const entries: Entry[] = [recalled, t1, pyFail1, pyFail2, ...pyOk4, ...pyShellFail, t2, ...pyOk3, prose]
  const inner = foldRuns(entries)
  expect(inner).toHaveLength(9) // 8 activity rows + assistant prose

  const outer = foldActivity(inner)
  expect(outer).toHaveLength(2)
  expect(isActivityGroup(outer[0]!)).toBe(true)
  expect(outer[1]).toBe(prose)

  const group = outer[0] as Extract<(typeof outer)[number], { kind: 'activity' }>
  expect(group.items).toHaveLength(8)

  const summary = summarizeActivity(group.items)
  expect(summary).toEqual({
    text: 'Thought · ran code ×2 · 8 tools · recalled from log · 3 failed',
    running: false,
    failed: false,
    hint: '✓ r1 set: fires at 12:00',
  })
})

test('foldActivity: single-item activity runs stay unwrapped (no extra wrapper)', () => {
  const u = user('u1')
  const a = assistant('a1')
  const loneThought = thought('r1')
  const loneNote = note('n1', 'Recalled from log')
  const loneTool = tool(1)
  const loneToolRun = [tool(2), tool(3)]
  const lonePy = [py('p1', 10)]

  expect(foldActivity(foldRuns([u, loneThought, a]))).toEqual([u, loneThought, a])
  expect(foldActivity(foldRuns([u, loneNote, a]))).toEqual([u, loneNote, a])
  expect(foldActivity(foldRuns([u, loneTool, a]))).toEqual([u, loneTool, a])
  expect(foldActivity(foldRuns([u, ...loneToolRun, a]))).toEqual([u, loneToolRun, a])
  expect(foldActivity(foldRuns([u, ...lonePy, a]))).toEqual([u, lonePy, a])
})

test('foldActivity: user, assistant, deliverables, peer conversations, errors, pinned thoughts, tombstones and restart cards break runs', () => {
  const n1 = note('n1', 'Recalled from log')
  const r1 = thought('r1')
  const n2 = note('n2', 'Ledger updated')
  const r2 = thought('r2')

  const show = tool(90, { name: 'show' })
  const ask = tool(91, { name: 'ask_user' })
  const send = tool(92, { name: 'send_message' })
  const restarted = tool(93, {
    restart: { clock: '09:00:00', after: 9, cause: 'restart', replayed: 1, interrupted: 0, text: '' },
  })
  const peerMsg: Entry = { id: 'p1', kind: 'peer', from: 'session:kid', text: 'hi' }
  const peerGroup: Entry[] = [
    { id: 'pg1', kind: 'peer', from: 'session:kid', text: 'one' },
    { id: 'pg2', kind: 'peer', from: 'session:kid', text: 'two' },
  ]
  const err: Entry = { id: 'err1', kind: 'error', text: 'boom' }
  const plainInfo: Entry = { id: 'i1', kind: 'info', text: 'model → opus' }
  const removedNote: Entry = {
    ...note('nr', 'Recalled from log'),
    context: { target: { kind: 'message', seq: 1 }, active: false, removed: true, remove_with: [], attachments: [] },
  }

  for (const breaker of [user('u'), assistant('a'), show, ask, send, restarted, peerMsg, peerGroup, err, plainInfo, removedNote]) {
    const res = foldActivity([n1, r1, breaker, n2, r2])
    expect(res).toHaveLength(3)
    expect(isActivityGroup(res[0]!)).toBe(true)
    expect(res[1]).toBe(breaker)
    expect(isActivityGroup(res[2]!)).toBe(true)
  }

  // A pinned streaming thinking block breaks the activity group so it stays visible in place.
  const streaming = thought('rs', false, 'working')
  const pinned = new Set(['rs'])
  expect(isActivityItem(streaming, pinned)).toBe(false)
  const split = foldActivity([n1, r1, streaming, n2, r2], pinned)
  expect(split).toHaveLength(3)
  expect(isActivityGroup(split[0]!)).toBe(true)
  expect(split[1]).toBe(streaming)
  expect(isActivityGroup(split[2]!)).toBe(true)
})

test('summarizeActivity: failure counting, majority-failed tone, and failure surfaced in status preview', () => {
  // Two failed bare cells: majority failed (2 > 0), red tone when expanded, hint shows last error.
  const f1 = py('p1', 1, { result: { output: 'SyntaxError: bad', isError: true, files: [] } })
  const f2 = py('p2', 2, { result: { output: 'TypeError: nope\nstack', isError: true, files: [] } })
  expect(summarizeActivity([[f1], [f2]])).toEqual({
    text: 'ran code ×2 · 2 failed',
    running: false,
    failed: true,
    hint: '✗ TypeError: nope  (+1 lines)',
  })

  // Tie (1 failed, 1 ok) is not majority failed; a trailing bare ok cell falls back to surface the earlier failure.
  const okPy = py('p3', 3, { result: { output: 'ok', isError: false, files: [] } })
  expect(summarizeActivity([[f1], [okPy]])).toEqual({
    text: 'ran code ×2 · 1 failed',
    running: false,
    failed: false,
    hint: '✗ SyntaxError: bad',
  })

  // Trailing thought after a failed tool surfaces the failure in hint.
  const failTool = tool(4, { name: 'shell', result: { output: 'command not found', isError: true, files: [] } })
  expect(summarizeActivity([failTool, thought('r1')])).toEqual({
    text: 'Thought · 1 tool · 1 failed',
    running: false,
    failed: true,
    hint: '✗ command not found',
  })

  // Python cell with succeeding child tool that then crashes itself counts as 1 failure (not 0).
  const crashedAfterOk = [
    py('p4', 10, { result: { output: 'NameError: x', isError: true, files: [] } }),
    child('p4', 1, 11, { result: { output: 'read ok', isError: false, files: [] } }),
  ]
  expect(summarizeActivity([thought('r2'), crashedAfterOk])).toEqual({
    text: 'Thought · 1 tool · 1 failed',
    running: false,
    failed: false,
    hint: '✗ NameError: x',
  })
})

test('summarizeActivity: live/streaming states show spinner and in-progress status line', () => {
  // Streaming thinking after recalled-from-log.
  expect(summarizeActivity([note('n1', 'Recalled from log'), thought('r1', false, 'line 1\nchecking rows.ts')])).toEqual({
    text: 'Thinking… · recalled from log',
    running: true,
    failed: false,
    hint: 'checking rows.ts',
  })

  // Live tool call running inside a python group after a thought.
  const liveCell = [py('p1', 10, { result: undefined }), child('p1', 1, 11, { name: 'shell', result: undefined })]
  expect(summarizeActivity([thought('r1'), liveCell])).toEqual({
    text: 'Thought · 1 tool',
    running: true,
    failed: false,
    hint: 'running shell…',
  })

  // Live bare python cell (0 calls yet) after a thought: summary says running code, no duplicate hint.
  const bareLive = [py('p2', 20, { result: undefined })]
  expect(summarizeActivity([thought('r1'), bareLive])).toEqual({
    text: 'Thought · running code',
    running: true,
    failed: false,
    hint: null,
  })

  // Live bare python cell after an earlier failed bare cell: summary shows prior count + failure, hint shows running code….
  const prevFail = [py('p1', 10, { result: { output: 'boom', isError: true, files: [] } })]
  expect(summarizeActivity([thought('r1'), prevFail, bareLive])).toEqual({
    text: 'Thought · ran code · 1 failed',
    running: true,
    failed: true,
    hint: 'running code…',
  })
})

test('summarizeActivity: consecutive thoughts, repeated harness notes, job outputs and vision observations', () => {
  expect(summarizeActivity([thought('r1'), thought('r2')])).toEqual({
    text: 'Thought ×2',
    running: false,
    failed: false,
    hint: null,
  })

  expect(summarizeActivity([note('n1', 'Recalled from log'), note('n2', 'Recalled from log')])).toEqual({
    text: 'recalled from log ×2',
    running: false,
    failed: false,
    hint: null,
  })

  const job: Entry = { id: 'j1', kind: 'peer', from: 'job j4', text: 'done' }
  const visionFail: Entry = { id: 'v1', kind: 'vision', model: 'eyes', sources: [], text: '', failed: true }
  expect(summarizeActivity([job, visionFail])).toEqual({
    text: '1 job output · vision · 1 failed',
    running: false,
    failed: true,
    hint: '✗ vision observation failed',
  })
})

test('ActivityGroupCard: collapsed by default; expanded reveals inner rows individually expandable; memberOpen prevents auto-collapse', () => {
  const recalled = note('n1', 'Recalled from log', 'secret log hit')
  const t1 = thought('r1', true, 'inner thought body')
  const run = [tool(1), tool(2)]
  const items = [recalled, t1, run]

  const render = () => renderToStaticMarkup(createElement(ActivityGroupCard, { items, prompts: null, session: 's1' }))

  // Collapsed by default: shows summary + preview hint, hides inner rows.
  const collapsed = render()
  expect(collapsed).toContain('aria-expanded="false"')
  expect(collapsed).toContain('Thought · 2 tools · recalled from log')
  expect(collapsed).toContain('<span class="text-success">✓</span> out 2')
  expect(collapsed).not.toContain('Recalled from log')
  expect(collapsed).not.toContain('inner thought body')
  expect(collapsed).not.toContain('secret log hit')

  // Expanded via its own activityKey: inner rows appear, each still collapsed individually.
  useToolRuns.setState({ disclosed: { [activityKey(items)]: true } })
  const expanded = render()
  expect(expanded).toContain('aria-expanded="true"')
  expect(expanded).toContain('Recalled from log')
  expect(expanded).toContain('2 tools')
  expect(expanded).not.toContain('secret log hit')
  expect(expanded).not.toContain('inner thought body')

  // Inner row individually expanded (harness note via disclosed store; tool run via its own run key).
  useToolRuns.setState({
    disclosed: {
      [activityKey(items)]: true,
      [disclosureKey('n1', 'note')]: true,
      [disclosureKey('run', 'c1')]: true,
    },
  })
  const innerExpanded = render()
  expect(innerExpanded).toContain('secret log hit')
  expect(innerExpanded).toContain('>t1<')
  expect(innerExpanded).toContain('>t2<')
  // Unexpanded inner thought stays collapsed.
  expect(innerExpanded).not.toContain('inner thought body')

  // If a member was already expanded before the outer group formed (outer key unset), the outer group starts open.
  useToolRuns.setState({ disclosed: { [toolKey('c1')]: true }, thinking: {} })
  const memberKeptOpen = render()
  expect(memberKeptOpen).toContain('Recalled from log')
  expect(memberKeptOpen).toContain('>t1<')

  // Explicit close of the outer group overrides memberOpen.
  useToolRuns.setState({ disclosed: { [activityKey(items)]: false, [toolKey('c1')]: true }, thinking: {} })
  const explicitlyClosed = render()
  expect(explicitlyClosed).not.toContain('Recalled from log')
  expect(explicitlyClosed).not.toContain('>t1<')
})

test('ActivityGroupCard: streaming growth keeps user-expanded state and updates summary/status live', () => {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  unmount = () => root.unmount()

  const recalled = note('n1', 'Recalled from log', 'hit')
  const t1 = thought('r1', false, 'thinking step 1')
  act(() => root.render(createElement(ActivityGroupCard, { items: [recalled, t1], prompts: null, session: 's1' })))

  const btn = () => host.querySelector('button[aria-expanded]') as HTMLButtonElement
  expect(btn().getAttribute('aria-expanded')).toBe('false')
  expect(host.textContent).toContain('Thinking… · recalled from log')
  expect(host.textContent).toContain('thinking step 1')

  // User expands the live activity group.
  act(() => btn().click())
  expect(btn().getAttribute('aria-expanded')).toBe('true')
  expect(host.querySelector('[data-activity-fold]')).not.toBeNull()

  // User also expands an inner Thought row individually — its body renders while other rows stay collapsed.
  const thoughtBtn = [...host.querySelector('[data-activity-fold]')!.querySelectorAll('button')].find((b) =>
    b.textContent?.includes('Thinking'),
  ) as HTMLButtonElement
  expect(thoughtBtn).toBeDefined()
  act(() => thoughtBtn.click())
  expect(thoughtBtn.getAttribute('aria-expanded')).toBe('true')
  expect(host.textContent).toContain('thinking step 1')

  // More items stream in: thought completes and a running tool arrives; group stays expanded!
  const t1Done = thought('r1', true, 'thinking step 1')
  const liveTool = tool(1, { name: 'shell', result: undefined })
  act(() => root.render(createElement(ActivityGroupCard, { items: [recalled, t1Done, liveTool], prompts: null, session: 's1' })))
  expect(btn().getAttribute('aria-expanded')).toBe('true')
  expect(host.querySelector('[data-activity-fold]')).not.toBeNull()
  expect(host.textContent).toContain('Thought · 1 tool · recalled from log')

  // User collapses it; a further tool finishes and joins — stays collapsed and updates hint live.
  act(() => btn().click())
  expect(btn().getAttribute('aria-expanded')).toBe('false')
  const doneTool = tool(1, { name: 'shell', result: { output: 'all good', isError: false, files: [] } })
  const secondTool = tool(2, { name: 'read_file', result: { output: 'file contents', isError: false, files: [] } })
  act(() => root.render(createElement(ActivityGroupCard, { items: [recalled, t1Done, [doneTool, secondTool]], prompts: null, session: 's1' })))
  expect(btn().getAttribute('aria-expanded')).toBe('false')
  expect(host.textContent).toContain('Thought · 2 tools · recalled from log')
  expect(host.textContent).toContain('✓ file contents')
})

test('ActivityGroupCard: pending prompts remain visible even while collapsed', () => {
  const recalled = note('n1', 'Recalled from log')
  const liveTool = tool(1, { name: 'shell', result: undefined })
  const prompt: ApprovalRequested = {
    type: 'ApprovalRequested',
    id: 'ap1',
    session: 's1',
    tool: 'shell',
    args: { command: 'rm -rf /tmp/x' },
    risk: 'mutating',
    human_only: false,
  }
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const html = renderToStaticMarkup(
    createElement(
      QueryClientProvider,
      { client: qc },
      createElement(ActivityGroupCard, { items: [recalled, liveTool], prompts: [prompt], session: 's1' }),
    ),
  )
  expect(html).toContain('aria-expanded="false"')
  expect(html).toContain('rm -rf /tmp/x')
})

test('T-892: ActivityGroupCard on a finished turn (live=false) never reports running or renders a spinner', () => {
  const err = 'ERROR: not run: the cell ended before this call was awaited'
  const pyCall = tool(10, { callId: 'p1', name: 'python', result: undefined })
  const shells = [1, 2, 3, 4].map((n) =>
    tool(10 + n, { callId: `p1.${n}`, child: true, name: 'shell', result: { output: err, isError: true, files: [] } }),
  )
  const items = [thought('r1', true, 'check'), [pyCall, ...shells]]
  expect(summarizeActivity(items, false)).toMatchObject({
    text: 'Thought · 4 tools · 4 failed',
    running: false,
    failed: true,
  })
  const html = renderToStaticMarkup(createElement(ActivityGroupCard, { items, prompts: null, session: 's1', live: false }))
  expect(html).not.toContain('animate-spin')
})
