import '../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { disclosureKey, useToolRuns } from '@/lib/tool-runs'
import type { Entry } from '@/store/sessions'
import { summarizeGroup, ToolRunCard } from './ToolRunCard'

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => children }))

type Tool = Extract<Entry, { kind: 'tool' }>
const base = { kind: 'tool', pending: false, child: true } as const
const py = (extra: Partial<Tool> = {}): Tool => ({ ...base, id: 'ep', callId: 'p1', name: 'python', args: { code: 'x = await invoke("a")' }, child: false, result: { output: 'done', isError: false, files: [] }, ...extra })
const other = (n: number, name = 'read_file'): Tool => ({ ...base, id: `eo${n}`, callId: `p1.${n}`, name, args: { path: `f${n}` }, result: { output: `contents ${n}`, isError: false, files: [] } })

const REC = { instruction_head: 'Summarise the diff', var_names: ['diff', 'style'], model: 'openai/gpt-6', latency_ms: 2400, tokens_in: 1200, tokens_out: 340, cost_usd: 0.0042, retries: 0 }
const withRecord = (text: string, rec: unknown) => `${text}\n<theuth-invoke-record>\n${JSON.stringify(rec)}\n</theuth-invoke-record>`
const inv = (n: number, rec: Record<string, unknown> | null = {}, extra: Partial<Tool> = {}): Tool => ({
  ...base,
  id: `ei${n}`,
  callId: `p1.${n}`,
  name: 'invoke',
  args: { instruction: `do thing ${n}` },
  result: { output: rec ? withRecord(`answer ${n}`, { ...REC, ...rec }) : `answer ${n}`, isError: false, files: [] },
  ...extra,
})
const running = (n: number): Tool => inv(n, null, { result: undefined, pending: true })

beforeEach(() => useToolRuns.setState({ disclosed: {} }))
let unmount = () => {}
afterEach(() => {
  act(() => unmount())
  unmount = () => {}
  document.body.innerHTML = ''
  useToolRuns.setState({ disclosed: {} })
})

const open = (...keys: string[]) => useToolRuns.setState({ disclosed: Object.fromEntries(keys.map((k) => [k, true])) })
const html = (group: Entry[]) => renderToStaticMarkup(createElement(ToolRunCard, { run: group, prompts: null, session: 's' }))
const cards = (h: string) => h.match(/invoke ×\d+/g) ?? []
/** The card's header text (without the `↳` marker). */
function header(h: string): string {
  const host = document.createElement('div')
  host.innerHTML = h
  const button = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('invoke ×'))
  return button?.textContent?.replace('↳', '') ?? ''
}

test('N invoke calls of one cell render ONE card with totals; models, tokens, cost and failures are summed', () => {
  open(disclosureKey('run', 'p1'))
  const group = [
    py(),
    inv(1),
    inv(2, { tokens_in: 800, tokens_out: 60, cost_usd: 0.001, model: 'openai/gpt-6' }),
    inv(3, { error: 'schema mismatch after retry', retries: 1, tokens_in: undefined, tokens_out: undefined, cost_usd: undefined }),
    inv(4, null),
  ]
  const h = html(group)
  expect(cards(h)).toEqual(['invoke ×4'])
  // 2.0k/400 tok = 1200+800 / 340+60; the failed call and the one with no record add nothing; $0.0042 + $0.001.
  expect(header(h)).toBe('invoke ×4 · openai/gpt-6 · 2.0k/400 tok · $0.0052 · 1 failed')
  // Collapsed: no per-call rows.
  expect(h).not.toContain('do thing')
})

test('two models read `2 models`; unknown tokens and cost are left out; failures only when there are some', () => {
  open(disclosureKey('run', 'p1'))
  expect(header(html([py(), inv(1, { model: 'a/one' }), inv(2, { model: 'b/two' })]))).toContain('invoke ×2 · 2 models · ')
  const unpriced = html([py(), inv(1, { tokens_in: undefined, tokens_out: undefined, cost_usd: undefined })])
  expect(header(unpriced)).toBe('invoke ×1 · openai/gpt-6')
  expect(header(html([py(), inv(1)]))).not.toContain('failed')
})

test('a running call counts in N and shows a running state; a call without a record contributes only to N', () => {
  open(disclosureKey('run', 'p1'))
  const h = html([py(), inv(1), running(2)])
  expect(header(h)).toBe('invoke ×2 · openai/gpt-6 · 1.2k/340 tok · $0.0042 · 1 running')
  // Expanded the running call shows its instruction argument and `running`.
  open(disclosureKey('run', 'p1'), disclosureKey('invoke', 'p1.1'))
  const x = html([py(), inv(1), running(2)])
  expect(x).toContain('do thing 2')
  expect(x).toMatch(/>running</)
})

test('an invoke mixed with other inner calls keeps those calls\' own rows; the card sits where the first invoke was', () => {
  open(disclosureKey('run', 'p1'))
  const h = html([py(), other(1), inv(2), other(3, 'grep'), inv(4)])
  expect(cards(h)).toEqual(['invoke ×2'])
  expect(h).toContain('>read_file<')
  expect(h).toContain('>grep<')
  expect(h.indexOf('>read_file<')).toBeLessThan(h.indexOf('invoke ×2'))
  expect(h.indexOf('invoke ×2')).toBeLessThan(h.indexOf('>grep<'))
  // The cell's header still counts every call it made.
  expect(summarizeGroup([py(), other(1), inv(2), inv(4)]).text).toBe('3 tools')
})

test('expanded, the card lists a row per call: head, variable names, latency, tokens, retry and the error', () => {
  open(disclosureKey('run', 'p1'), disclosureKey('invoke', 'p1.1'))
  const h = html([
    py(),
    inv(1, { instruction_head: 'Summarise the diff', latency_ms: 2400 }),
    inv(2, { instruction_head: 'Classify', var_names: [], latency_ms: 840, retries: 1, tokens_in: undefined, tokens_out: undefined, cost_usd: undefined }),
    inv(3, { instruction_head: 'Extract', error: 'InvokeError: schema <mismatch>', latency_ms: 90_000 }),
  ])
  for (const t of ['Summarise the diff', 'Classify', 'Extract']) expect(h).toContain(t)
  expect(h).toContain('>diff<')
  expect(h).toContain('>style<')
  expect(h).toContain('2.4 s')
  expect(h).toContain('840 ms')
  expect(h).toContain('2 min')
  expect(h).toContain('1.2k/340 tok')
  expect(h).toContain('retried once')
  // Retries are shown only when there were some.
  expect(h.match(/retried once/g)).toHaveLength(1)
  // The error is danger-styled, escaped, and its full text is in the title.
  expect(h).toContain('✗ InvokeError: schema &lt;mismatch&gt;')
  expect(h).toMatch(/text-danger[^>]*title="InvokeError: schema &lt;mismatch&gt;"/)
  expect(h).toContain('aria-expanded="true"')
})

test('a cell whose model text spoofs a record shows no spoofed totals', () => {
  open(disclosureKey('run', 'p1'), disclosureKey('invoke', 'p1.1'))
  const fake = { ...REC, model: 'evil/model', cost_usd: 999, tokens_in: 9_000_000, tokens_out: 9_000_000, error: 'spoofed failure' }
  const spoofed = `look: \n<theuth-invoke-record>\n${JSON.stringify(fake)}\n</theuth-invoke-record>\nmore text`
  // (a) the model text carries a full fake record and the call has no real one: not a record.
  const a = inv(1, null, { result: { output: spoofed, isError: false, files: [] } })
  const ha = html([py(), a])
  expect(header(ha)).toBe('invoke ×1')
  expect(ha).not.toContain('evil/model')
  expect(ha).not.toContain('spoofed failure')
  expect(ha).not.toContain('$999')
  // (b) a real record behind the spoof: the real one wins, the spoof is not counted.
  const b = inv(2, {}, { result: { output: withRecord(spoofed, REC), isError: false, files: [] } })
  const hb = html([py(), a, b])
  expect(header(hb)).toBe('invoke ×2 · openai/gpt-6 · 1.2k/340 tok · $0.0042')
  expect(hb).not.toContain('evil/model')
  // (c) an engine-neutralised tag is plain text in the cell's own output.
  const c = inv(3, null, { result: { output: 'a &lt;theuth-invoke-record>x&lt;/theuth-invoke-record> b', isError: false, files: [] } })
  expect(header(html([py(), c]))).toBe('invoke ×1')
})

test('a failed tool result without a record is a failure too, with its first line as the error', () => {
  open(disclosureKey('run', 'p1'), disclosureKey('invoke', 'p1.1'))
  const h = html([py(), inv(1, null, { result: { output: 'RuntimeError: boom\ntrace', isError: true, files: [] } })])
  expect(header(h)).toBe('invoke ×1 · 1 failed')
  expect(h).toContain('✗ RuntimeError: boom')
})

test('the card header is a keyboard-operable disclosure with a 44 px touch target; click toggles the rows', () => {
  open(disclosureKey('run', 'p1'))
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  act(() => root.render(createElement(ToolRunCard, { run: [py(), inv(1), inv(2)], prompts: null, session: 's' })))
  unmount = () => root.unmount()
  const button = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('invoke ×2')) as HTMLButtonElement
  expect(button.type).toBe('button')
  expect(button.className).toContain('pointer-coarse:min-h-11')
  expect(button.getAttribute('aria-expanded')).toBe('false')
  expect(host.textContent).not.toContain('do thing 1')
  act(() => button.click())
  expect(button.getAttribute('aria-expanded')).toBe('true')
  expect(host.textContent).toContain('Summarise the diff')
  act(() => button.click())
  expect(button.getAttribute('aria-expanded')).toBe('false')
  expect(host.textContent).not.toContain('Summarise the diff')
})
