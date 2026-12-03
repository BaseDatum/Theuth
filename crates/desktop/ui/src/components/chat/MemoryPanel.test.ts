import { readyConnection } from '@/components/settings/test-engine'
import type * as ConnectionModule from '@/store/connection'
import { receiveComponent } from '@/rpc/bindings/receive'
import { MutationObserver, QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { notify as toast } from '@/lib/notify'
import { expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as MemoryDefaultsModule from '@/lib/memoryDefaults'
import type * as Rpc from '@/lib/rpc'
import { queryKeys } from '@/lib/rpc'
import type * as DraftsModule from '@/lib/drafts'
import { useDrafts } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import type { MemoryMode, SessionSummary } from "@/rpc/bindings/method.agent.output"
import type { SessionMemory } from "@/rpc/bindings/method.agent.output"
import type { Stalled } from "@/rpc/bindings/method.agent.output"
import type { ViewLine } from "@/rpc/bindings/method.agent.output"
import { DraftMemoryBody, INITIAL, LineNode, Live, LogLive, LogView, MemoryBadge, MemoryFooter, SummaryModel, TailSize, ViewNote, badgeTip, effortMutation, flatten, foldMutation, highlight, modeMutation, modelMutation, nextTry, parseMarker, pauseMutation, reduce, retryMutation, tailMutation } from './MemoryPanel'
import { isFoldedNote } from '@/lib/endless'
import type { LogIndexStatus } from '@/lib/logIndex'
import type { Backlog as EndlessBacklog } from "@/rpc/bindings/method.agent.output"
import type * as Combobox from './ModelCombobox'

// 177 R1-10: what the summary picker was given (its closed popover renders no list to read the order from).
const pickers = vi.hoisted(() => [] as Parameters<typeof Combobox.ModelCombobox>[0][])
vi.mock('./ModelCombobox', async (original) => {
  const m = await original<typeof Combobox>()
  return { ...m, ModelCombobox: (p: Parameters<typeof m.ModelCombobox>[0]) => (pickers.push(p), createElement(m.ModelCombobox, p)) }
})

const line = (id: number, n: number, text: string, built = true): ViewLine => (receiveComponent("method.agent.output.ViewLine", { id, n, text, built, level: Math.log2(n) }))

const view = [line(0, 64, 'the beginning'), line(64, 2, 'two recent'), line(66, 1, 'the last one', false)]

const memory: SessionMemory = receiveComponent("method.agent.output.SessionMemory", {
  mode: 'endless',
  view,
  settling: false,
  unbuilt: 0,
  units: 67,
  stats: { calls: 12, guard_trips: { copy: 1, grounding: 0, status: 0, format: 2, empty: 0, size: 0 }, input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 0, usd_estimate: 0.12 },
  model: 'anthropic/claude-haiku-4-5',
  view_bytes: 128_000,
  backfill: null,
})

const summary = (memory: 'endless' | 'epochs' | 'log'): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', { id: 's1', title: 'x', memory, created_at: '2026-10-01T00:00:00Z', updated_at: '2026-10-01T00:00:00Z', model: 'm' })

const defaultsMock = vi.hoisted(() => ({
  data: undefined as { chat: MemoryMode; desk: MemoryMode; meeting: MemoryMode } | undefined,
}))

vi.mock('@/lib/drafts', async (original) => {
  const m = await original<typeof DraftsModule>()
  const store = m.useDrafts
  const live = Object.assign((pick?: (s: ReturnType<typeof store.getState>) => unknown) => (pick ? pick(store.getState()) : store.getState()), store) as typeof store
  return { ...m, useDrafts: live }
})
vi.mock('@/lib/memoryDefaults', async (original) => {
  const m = await original<typeof MemoryDefaultsModule>()
  return {
    ...m,
    useMemoryDefaults: (enabled?: boolean) =>
      defaultsMock.data
        ? { data: defaultsMock.data, legacy: false, isLoading: false, isError: false, error: null }
        : m.useMemoryDefaults(enabled),
  }
})

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    session_memory: async () => memory,
    endless_settings_get: async () => ({ default_chat: false, default_desk: true, default_meeting: false, model: null, view_bytes: 128_000 }),
  }),
}))
vi.mock('@/store/connection', async (original) => {
  const m = await original<typeof ConnectionModule>()
  return { ...m, useConnection: readyConnection(m.createConnection()) }
})
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => () => {} }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))

test('expanding a line puts its two children right under it, indented; collapsing hides them but keeps them cached', () => {
  const kids = [line(0, 32, 'first half'), line(32, 32, 'second half')]
  let t = reduce(INITIAL, { type: 'toggle', key: '0+64' })
  expect(flatten(view, t.kids, t.open).map((r) => r.key)).toEqual(['0+64', '64+2', '66+1']) // loading: nothing below yet
  t = reduce(t, { type: 'loaded', key: '0+64', lines: kids })
  expect(flatten(view, t.kids, t.open).map((r) => [r.key, r.depth, r.parent])).toEqual([
    ['0+64', 0, null],
    ['0+32', 1, '0+64'],
    ['32+32', 1, '0+64'],
    ['64+2', 0, null],
    ['66+1', 0, null],
  ])
  // Grandchildren follow their parent, recursively.
  t = reduce(reduce(t, { type: 'toggle', key: '32+32' }), { type: 'loaded', key: '32+32', lines: [line(32, 16, 'a'), line(48, 16, 'b')] })
  expect(flatten(view, t.kids, t.open).map((r) => r.key)).toEqual(['0+64', '0+32', '32+32', '32+16', '48+16', '64+2', '66+1'])
  t = reduce(t, { type: 'toggle', key: '0+64' })
  expect(flatten(view, t.kids, t.open).map((r) => r.key)).toEqual(['0+64', '64+2', '66+1'])
  expect(t.kids['0+64']).toBe(kids)
  expect(t.open.has('32+32')).toBe(true)
  // A failed zoom closes the line again.
  t = reduce(reduce(t, { type: 'toggle', key: '64+2' }), { type: 'failed', key: '64+2' })
  expect(t.open.has('64+2')).toBe(false)
})

test('recall hits lead the keyboard order under their own prefix, so a hit on a line also in the view does not collide', () => {
  const t = reduce(INITIAL, { type: 'hits', hits: { query: 'last', lines: [line(66, 1, 'the last one')] } })
  const rows = [...flatten(t.hits!.lines, t.kids, t.open, 'hit:'), ...flatten(view, t.kids, t.open)]
  expect(rows.map((r) => r.key)).toEqual(['hit:66+1', '0+64', '64+2', '66+1'])
  expect(reduce(t, { type: 'hits', hits: null }).hits).toBeNull()
})

test('highlight marks every query word, case-insensitively, with regex characters taken literally', () => {
  const html = renderToStaticMarkup(createElement('p', null, highlight('Error in src/lib.rs: Index out of range', 'error INDEX lib.rs')))
  expect(html).toBe('<p><mark class="rounded-sm bg-info-bg px-0.5 text-foreground">Error</mark> in src/<mark class="rounded-sm bg-info-bg px-0.5 text-foreground">lib.rs</mark>: <mark class="rounded-sm bg-info-bg px-0.5 text-foreground">Index</mark> out of range</p>')
  expect(highlight('plain', 'zzz')).toBe('plain')
  expect(highlight('plain', 'a')).toBe('plain') // one-letter words do not highlight
})

test('the badge tooltip names size, line count and settle state', () => {
  expect(badgeTip(memory)).toMatch(/^Fractal context · view \d+ B · 3 lines · up to date$/)
  expect(badgeTip({ ...memory, settling: true, unbuilt: 3 })).toContain('· settling 3 lines')
  expect(badgeTip({ ...memory, settling: true, unbuilt: 1 })).toContain('· settling 1 line')
  expect(badgeTip({ ...memory, backfill: { done: 12, total: 80, eta_secs: 300, usd_estimate: 0.4 } })).toContain('· backfill 12/80')
})

const render = (summaryRow: SessionSummary, data: SessionMemory) => {
  const qc = new QueryClient()
  qc.setQueryData(queryKeys.sessionMemory('s1'), data)
  return renderToStaticMarkup(
    createElement(QueryClientProvider, {
      client: qc,
      children: createElement(TooltipProvider, null, createElement(MemoryBadge, { session: 's1', summary: summaryRow, open: false, onToggle() {} }) as ReactNode),
    }),
  )
}

test('the ∞ badge shows for an endless session only, and pulses (motion-safe) while settling', () => {
  expect(render(summary('epochs'), memory)).toBe('')
  const quiet = render(summary('endless'), memory)
  expect(quiet).toMatch(/<button[^>]*aria-label="Fractal context"[^>]*aria-expanded="false"[^>]*>∞<\/button>/)
  expect(quiet).not.toContain('animate-pulse')
  expect(render(summary('endless'), { ...memory, settling: true, unbuilt: 2 })).toContain('motion-safe:animate-pulse')
})

const NOW = Date.parse('2026-11-04T22:00:00Z')
const failing: Stalled = { failures: 4, error: 'ollama/qwen3:8b: request timed out after 120 s', next_retry_at: '2026-11-04T22:00:40Z', model: 'ollama/qwen3:8b', blocking: true }

const footer = (data: SessionMemory) => {
  const qc = new QueryClient()
  return renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(TooltipProvider, null, createElement(MemoryFooter, { session: 's1', m: data })) as ReactNode }))
}

test('a failing settle: warning badge without the pulse, "summaries failing" in tip and menu row; cleared, the pulse is back', () => {
  const stalled = { ...memory, settling: true, unbuilt: 3, stalled: failing }
  const html = render(summary('endless'), stalled)
  expect(html).toContain('text-warning')
  expect(html).not.toContain('animate-pulse')
  expect(badgeTip(stalled)).toMatch(/· summaries failing$/)
  const qc = new QueryClient()
  qc.setQueryData(queryKeys.sessionMemory('s1'), stalled)
  const row = renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(MemoryBadge, { session: 's1', summary: summary('endless'), row: true, open: false, onToggle() {} }) as ReactNode }))
  expect(row).toContain('summaries failing')
  const cleared = render(summary('endless'), { ...stalled, stalled: null })
  expect(cleared).toContain('motion-safe:animate-pulse')
  expect(cleared).not.toContain('text-warning')
})

test('the footer shows the failing row above the settle bar: count, error, next try, model, the blocking line and both actions', () => {
  vi.useFakeTimers({ now: NOW })
  const html = footer({ ...memory, settling: true, unbuilt: 3, stalled: failing })
  vi.useRealTimers()
  expect(html).toContain('Summaries are failing · 4 attempts · ollama/qwen3:8b: request timed out after 120 s')
  expect(html).toContain('Next try in 40 s · model ollama/qwen3:8b')
  expect(html).toContain('Newer lines wait behind this one.')
  expect(html).toContain('>Retry now</button>')
  expect(html).toContain('>Change model</button>')
  // 177 U5: the failing model can be tried once from here.
  expect(html).toContain('>Test summary call</button>')
  expect(html).toContain('Settling 3 lines')
  const below = footer({ ...memory, stalled: { ...failing, failures: 1, blocking: false } })
  expect(below).toContain('· 1 attempt ·')
  expect(below).not.toContain('Newer lines')
  expect(below).not.toContain('Settling')
  // Cleared: back to the plain settle bar, or nothing once settled.
  const settling = footer({ ...memory, settling: true, unbuilt: 3, stalled: null })
  expect(settling).toContain('Settling 3 lines')
  expect(settling).not.toContain('Summaries are failing')
  expect(footer({ ...memory, stalled: null })).toBe('')
})

test('next try: relative while waiting, "in a moment" once due, "Retrying now…" while the retry runs', () => {
  expect(nextTry(failing, NOW)).toBe('Next try in 40 s')
  expect(nextTry({ ...failing, next_retry_at: '2026-11-04T22:03:00Z' }, NOW)).toBe('Next try in 3 min')
  expect(nextTry(failing, NOW + 39_000)).toBe('Next try in a moment')
  expect(nextTry(failing, NOW + 60_000)).toBe('Next try in a moment')
  expect(nextTry({ ...failing, next_retry_at: null }, NOW)).toBe('Retrying now…')
})

test('Retry now: the reply replaces the cached memory; an error toasts and leaves the cache as it was', async () => {
  const qc = new QueryClient()
  const before = { ...memory, stalled: failing }
  qc.setQueryData(queryKeys.sessionMemory('s1'), before)
  const fresh = { ...before, stalled: { ...failing, next_retry_at: null } }
  const endless_retry = vi.fn(async () => fresh)
  await new MutationObserver(qc, retryMutation({ endless_retry } as unknown as Api, qc, 's1')).mutate()
  expect(endless_retry).toHaveBeenCalledWith('s1')
  expect(qc.getQueryData(queryKeys.sessionMemory('s1'))).toEqual(fresh)

  qc.setQueryData(queryKeys.sessionMemory('s1'), before)
  const cached = qc.getQueryData(queryKeys.sessionMemory('s1'))
  const broken = { endless_retry: async () => Promise.reject(new Error('not allowed')) } as unknown as Api
  await expect(new MutationObserver(qc, retryMutation(broken, qc, 's1')).mutate()).rejects.toThrow('not allowed')
  expect(toast.error).toHaveBeenCalledWith('not allowed')
  expect(qc.getQueryData(queryKeys.sessionMemory('s1'))).toBe(cached)
})

// ---------------------------------------------------------------------------------------------------------------- 137G

const waiting: EndlessBacklog = { lines: 4_812, folded: 4_512, eta_secs: 660, paused: false, paused_by: null }
const backlogged: SessionMemory = receiveComponent("method.agent.output.SessionMemory", { ...memory, units: 5_868, settling: true, unbuilt: 4_812, backlog: waiting, spend_today_usd: 5.12 })

/** The footer over a cache that may hold the endless settings (batch size, day cap). */
const footerWith = (data: SessionMemory, settings?: object) => {
  const qc = new QueryClient()
  if (settings) qc.setQueryData(queryKeys.endlessSettings, settings)
  return renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(TooltipProvider, null, createElement(MemoryFooter, { session: 's1', m: data })) as ReactNode }))
}

test('backlog row: count, ETA, batch size, the share of lines summarized, what the view shows, Trim now and Pause settling; it replaces the settle bar', () => {
  const html = footerWith(backlogged)
  expect(html).toContain('Settling 4,812 lines')
  expect(html).toContain('~11 min · batches of 16')
  expect(html).toContain('aria-valuenow="18"')
  expect(html).toContain('Newest 300 lines shown in full; older ones are folded until summarized. Model anthropic/claude-haiku-4-5.')
  expect(html).toContain('>Trim now</button>')
  expect(html).toContain('>Pause settling</button>')
  expect(html).toContain('Trim now: cuts this chat&#x27;s verbatim tail back to its low mark and starts a new generation, at no cost. In meetings and while history is still being summarised this folds the view instead. Recall still finds the originals.')
  expect(html).not.toContain('Settling 4812 lines')
  expect(html).not.toContain('%</span>')
  // The batch size is the setting's; no ETA while unknown.
  expect(footerWith({ ...backlogged, backlog: { ...waiting, eta_secs: 0 } }, { batch_units: 8 })).toContain('>batches of 8</span>')
  // Failing and waiting: the failing block keeps its place above, now with Trim now too.
  const both = footerWith({ ...backlogged, stalled: failing })
  expect(both.indexOf('Summaries are failing')).toBeLessThan(both.indexOf('Settling 4,812 lines'))
  expect(both.match(/>Trim now<\/button>/g)).toHaveLength(2)
  expect(both).toContain('Lines that fail 3 times are folded as excerpts automatically.')
})

test('paused by the user: "Settling paused", the waiting count, Resume settling; the badge says so and stops pulsing', () => {
  const m = { ...backlogged, settling: false, backlog: { ...waiting, eta_secs: 0, paused: true, paused_by: 'user' } }
  const html = footerWith(m)
  expect(html).toContain('Settling paused')
  expect(html).toContain('4,812 lines waiting')
  expect(html).toContain('No summary calls run for this chat. Turns still fit: older waiting lines stay folded.')
  expect(html).toContain('>Resume settling</button>')
  expect(html).toContain('>Trim now</button>')
  expect(html).not.toContain('Pause settling')
  expect(badgeTip(m)).toMatch(/· settling paused$/)
  expect(render(summary('endless'), { ...m, settling: true })).not.toContain('animate-pulse')
})

test("paused by spend: the day's limit (the setting, else $5) and today's spend, Resume for today, the link to the setting", () => {
  const m = { ...backlogged, settling: false, backlog: { ...waiting, eta_secs: 0, paused: true, paused_by: 'spend' } }
  const html = footerWith(m)
  expect(html).toContain('Paused: today&#x27;s summary spend limit ($5.00) reached')
  expect(html).toContain('$5.12 spent')
  expect(html).toContain('>Resume for today</button>')
  expect(html).toContain('>Spend limit settings</button>')
  expect(html).not.toContain('Settling paused')
  expect(footerWith(m, { max_usd_per_session_day: 2.5 })).toContain('($2.50) reached')
})

test('Trim now, Pause/Resume and the summary model call their RPC and write the reply into the cache ("Use default" sends null)', async () => {
  const qc = new QueryClient()
  const key = queryKeys.sessionMemory('s1')
  const reply = (patch: Partial<SessionMemory>) => vi.fn(async () => ({ ...backlogged, ...patch }))
  const api = {
    endless_fold: reply({ backlog: null, settling: false }),
    endless_pause: reply({ backlog: { ...waiting, paused: true, paused_by: 'user' } }),
    set_session_compactor_model: reply({ model: 'openai/gpt-5-mini', model_override: 'openai/gpt-5-mini', model_source: 'chat' }),
    set_session_compactor_effort: reply({ effort: 'high' }),
  }
  qc.setQueryData(key, backlogged)
  await new MutationObserver(qc, foldMutation(api as unknown as Api, qc, 's1')).mutate()
  expect(api.endless_fold).toHaveBeenCalledWith('s1')
  expect(qc.getQueryData<SessionMemory>(key)?.backlog).toBeNull()
  await new MutationObserver(qc, pauseMutation(api as unknown as Api, qc, 's1')).mutate(true)
  expect(api.endless_pause).toHaveBeenCalledWith('s1', true)
  expect(qc.getQueryData<SessionMemory>(key)?.backlog?.paused_by).toBe('user')
  await new MutationObserver(qc, pauseMutation(api as unknown as Api, qc, 's1')).mutate(false)
  expect(api.endless_pause).toHaveBeenLastCalledWith('s1', false)
  await new MutationObserver(qc, modelMutation(api as unknown as Api, qc, 's1')).mutate('openai/gpt-5-mini')
  expect(api.set_session_compactor_model).toHaveBeenCalledWith('s1', 'openai/gpt-5-mini')
  expect(qc.getQueryData<SessionMemory>(key)?.model_source).toBe('chat')
  await new MutationObserver(qc, modelMutation(api as unknown as Api, qc, 's1')).mutate(null)
  expect(api.set_session_compactor_model).toHaveBeenLastCalledWith('s1', null)
  // 194: the effort chips; the Default chip sends null.
  await new MutationObserver(qc, effortMutation(api as unknown as Api, qc, 's1')).mutate('high')
  expect(api.set_session_compactor_effort).toHaveBeenCalledWith('s1', 'high')
  expect(qc.getQueryData<SessionMemory>(key)?.effort).toBe('high')
  await new MutationObserver(qc, effortMutation(api as unknown as Api, qc, 's1')).mutate(null)
  expect(api.set_session_compactor_effort).toHaveBeenLastCalledWith('s1', null)
})

test('the summary model picker shows the model in force and which link chose it', () => {
  const paint = (m: SessionMemory) => {
    const qc = new QueryClient()
    qc.setQueryData(queryKeys.models, [{ id: 'anthropic/claude-haiku-4-5', name: 'Claude Haiku 4.5', provider: 'anthropic', context: 200_000, efforts: [] }])
    return renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(SummaryModel, { session: 's1', m }) as ReactNode }))
  }
  const html = paint({ ...memory, model_source: 'agent' })
  expect(html).toMatch(/<button[^>]*id="memory-summary-model"[^>]*aria-label="Summary model"/)
  expect(html).toContain('Claude Haiku 4.5</span>')
  expect(html).toContain('agent default')
  expect(paint({ ...memory, model_source: 'chat' })).toContain('this chat')
  expect(paint({ ...memory, model_source: 'session' })).toContain('chat model')
  // 177 U4: a local model in force carries the tag.
  const qc = new QueryClient()
  qc.setQueryData(queryKeys.models, [{ id: 'mlx/LFM3', name: 'LFM3', provider: 'mlx', context: 0, efforts: [], local: true }])
  const local = renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(SummaryModel, { session: 's1', m: { ...memory, model: 'mlx/LFM3' } }) as ReactNode }))
  expect(local).toMatch(/LFM3<\/span><span[^>]*>local<\/span>/)
})

test("194: the summary chips belong to the chat's own pick, at its own stored effort; none on \"Use default\" or for a model without efforts", () => {
  const paint = (m: SessionMemory, efforts: string[]) => {
    const qc = new QueryClient()
    qc.setQueryData(queryKeys.models, [{ id: 'anthropic/claude-haiku-4-5', name: 'Claude Haiku 4.5', provider: 'anthropic', context: 200_000, efforts }])
    pickers.length = 0
    renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(SummaryModel, { session: 's1', m }) as ReactNode }))
    return pickers.find((p) => p['aria-label'] === 'Summary model')
  }
  const own: SessionMemory = receiveComponent("method.agent.output.SessionMemory", { ...memory, model_override: 'anthropic/claude-haiku-4-5', effort_override: 'high', effort: 'high' })
  const chips = paint(own, ['low', 'high'])?.effort
  expect(chips?.levels).toEqual(['low', 'high'])
  expect(chips?.current).toBe('high')
  // The effort in force is another link's: this chat's own is the Default chip.
  expect(paint({ ...own, effort_override: null, effort: 'low' }, ['low', 'high'])?.effort?.current).toBeNull()
  // "Use default": the inherited model's chips are not this chat's to set.
  expect(paint({ ...memory, model_override: null, effort: 'high' }, ['low', 'high'])?.effort).toBeUndefined()
  expect(paint(own, [])?.effort).toBeUndefined()
})

test('both placeholder kinds are muted italic notes; a mechanical line carries the excerpt tag, a model line none', () => {
  // `fold.rs` `folded_text` / `prefix_text` (no thousands separator from the engine; the fixture's commas match too).
  expect(isFoldedNote('(4512 lines not yet summarized — recall searches them)')).toBe(true)
  expect(isFoldedNote('(4,512 lines not yet summarized — recall searches them)')).toBe(true)
  expect(isFoldedNote('(1 lines not yet summarized — recall searches them)')).toBe(true)
  expect(isFoldedNote('(300 older lines folded to fit the view — zoom or recall reach them)')).toBe(true)
  expect(isFoldedNote('user: why are 3 lines not yet summarized?')).toBe(false)
  expect(isFoldedNote('(3 older lines were discussed)')).toBe(false)
  const note = renderToStaticMarkup(createElement(ViewNote, { line: line(1_056, 4_512, '(4,512 lines not yet summarized — recall searches them)', false) }))
  expect(note).toMatch(/^<p role="note" class="[^"]*text-fg-tertiary italic/)
  const node = (l: ViewLine) =>
    renderToStaticMarkup(createElement(TooltipProvider, null, createElement(LineNode, { line: l, prefix: '', depth: 0, kids: {}, open: new Set<string>(), cursorKey: undefined, query: '', onToggle() {} })))
  const excerpt = node({ ...line(2, 1, '…desk wake loop: 3 retries …'), mechanical: true })
  expect(excerpt).toContain('aria-label="Excerpt — not a model summary; recall finds the original"')
  expect(excerpt).toContain('>excerpt</span>')
  expect(node(line(2, 1, 'a model summary'))).not.toContain('excerpt')
})

test('after a fold the footer counts the excerpt units from the view itself; none left, no row', () => {
  const folded = { ...memory, units: 70, view: [line(0, 64, 'the beginning'), { ...line(64, 1, '…a … b'), mechanical: true }, { ...line(65, 1, '…c … d'), mechanical: true }, line(66, 1, 'merged')] }
  const html = footerWith(folded)
  expect(html).toContain('Up to date')
  expect(html).toContain('2 lines shown as excerpts')
  expect(footerWith({ ...folded, settling: true, backlog: waiting })).not.toContain('shown as excerpts')
  expect(footerWith(memory)).toBe('')
})

test('the draft summary picker keeps model and effort pending, and a new model drops the old effort', () => {
  const qc = new QueryClient()
  qc.setQueryData(queryKeys.models, [{ id: 'anthropic/claude-haiku-4-5', name: 'Claude Haiku 4.5', provider: 'anthropic', efforts: ['low', 'high'] }])
  useDrafts.setState({ settings: { compactorModel: memory.model, compactorEffort: 'high' } })
  pickers.length = 0
  renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(SummaryModel, { session: '', m: { ...memory, model_override: memory.model, effort_override: 'high' } }) }))
  const picker = pickers.find((p) => p['aria-label'] === 'Summary model')!
  picker.effort!.onSelect('low')
  expect(useDrafts.getState().settings.compactorEffort).toBe('low')
  picker.onChange('other/model')
  expect(useDrafts.getState().settings).toEqual({ compactorModel: 'other/model', compactorEffort: null })
  picker.onChange(null)
  expect(useDrafts.getState().settings.compactorModel).toBeNull()
  useDrafts.setState({ settings: {} })
})

test('201: the live numbers — the tail as a bar against its two marks, the generation, lines on a draft, the resolved profile and why', () => {
  const paint = (m: SessionMemory) => renderToStaticMarkup(createElement(Live, { m }))
  const html = paint({ ...memory, tail_mode: 'fixed', tail_low: 24_000, tail_high: 64_000, tail_bytes: 41_000, generation: 3, drafts: 2, profile: 'small', profile_reason: 'the model is local' })
  expect(html).toContain('tail 41 KB')
  expect(html).toMatch(/role="meter" aria-label="Tail fill" aria-valuemin="0" aria-valuemax="64000" aria-valuenow="41000"/)
  expect(html).not.toContain('aria-label="Tail size setting"')
  expect(html).toContain('24–64 KB')
  expect(html).toContain('generation 3')
  expect(html).toContain('2 on a draft')
  expect(html).toContain('small profile · the model is local')
  // Scaled before the engine knows the allowance: marks 0, the size alone, no bar.
  const scaled = paint({ ...memory, tail_mode: 'scaled', tail_low: 0, tail_high: 0, tail_bytes: 9_000, generation: 0, drafts: 0, profile: 'standard', profile_reason: '' })
  expect(scaled).toContain('tail 9 KB')
  expect(scaled).not.toContain('role="meter"')
  expect(scaled).toContain('standard profile<')
})

test("201: the chat's tail override — the trigger names the chat's own pick or the default in force; clearing sends null and the reply replaces the cache", async () => {
  const paint = (m: SessionMemory) => renderToStaticMarkup(createElement(TailSize, { m, onChange: () => {} }))
  const inherited = paint({ ...memory, tail_mode: 'fixed', tail_low: 24_000, tail_high: 64_000, tail_override: null })
  expect(inherited).toMatch(/aria-label="Tail size setting"/)
  expect(inherited).not.toMatch(/aria-label="Tail fill"/)
  expect(inherited).toContain('tail 24–64 KB')
  expect(inherited).toContain(' · default')
  const own = paint({ ...memory, tail_mode: 'scaled', tail_low: 0, tail_high: 0, tail_override: { mode: 'scaled', low: 0.1, high: 0.25 } })
  expect(own).toContain('tail 10–25 %')
  expect(own).not.toContain(' · default')
  const qc = new QueryClient()
  const key = queryKeys.sessionMemory('s1')
  const set_session_tail = vi.fn(async (_s: string, tail: SessionMemory['tail_override']) => ({ ...memory, tail_override: tail }))
  qc.setQueryData(key, { ...memory, tail_override: { mode: 'fixed', low: 48_000, high: 128_000 } })
  await new MutationObserver(qc, tailMutation({ set_session_tail } as unknown as Api, qc, 's1')).mutate(null)
  expect(set_session_tail).toHaveBeenCalledWith('s1', null)
  expect(qc.getQueryData<SessionMemory>(key)?.tail_override).toBeNull()
  await new MutationObserver(qc, tailMutation({ set_session_tail } as unknown as Api, qc, 's1')).mutate({ mode: 'fixed', low: 16_000, high: 48_000 })
  expect(set_session_tail).toHaveBeenLastCalledWith('s1', { mode: 'fixed', low: 16_000, high: 48_000 })
  expect(qc.getQueryData<SessionMemory>(key)?.tail_override).toEqual({ mode: 'fixed', low: 16_000, high: 48_000 })
})

test('201: the ledger entry — five section counts, suggestions to confirm only when some wait, its size against ledger_bytes; absent when null', () => {
  const paint = (m: SessionMemory, ledgerBytes?: number) => renderToStaticMarkup(createElement(Live, { m, ledgerBytes }))
  const ledger = { goals: 1, decisions: 4, constraints: 2, open_tasks: 3, artefacts: 0, suggested: 2, bytes: 2_300 }
  const html = paint({ ...memory, ledger }, 6_000)
  expect(html).toContain('ledger 1 goal · 4 decisions · 2 constraints · 3 open tasks · 0 artefacts')
  expect(html).toContain(' · 2 to confirm')
  expect(html).toContain('2.3/6.0 KB')
  // No suggestions waiting: no count; no setting known: the default limit.
  const quiet = paint({ ...memory, ledger: { ...ledger, suggested: 0 } })
  expect(quiet).not.toContain('to confirm')
  expect(quiet).toContain('2.3/4.0 KB')
  expect(paint({ ...memory, ledger: null })).not.toContain('ledger')
})

test('201: zooms this generation, and the pending tool-list notice only when true', () => {
  const paint = (m: SessionMemory) => renderToStaticMarkup(createElement(Live, { m }))
  const html = paint({ ...memory, zooms: 12, tools_pending: true })
  expect(html).toContain('12 zooms this generation')
  expect(html).toContain('a high count means the view is folded too tightly')
  expect(html).toContain('A tool-list change is waiting for the next trim')
  expect(paint({ ...memory, zooms: 1, tools_pending: false })).toContain('1 zoom this generation')
  expect(paint({ ...memory, zooms: 0, tools_pending: false })).not.toContain('tool-list change')
})

test('201: an older engine without ledger, zooms or tools_pending renders none of them', () => {
  // `receiveComponent` fills the defaults; an older engine's reply simply lacks the keys.
  const { ledger: _l, zooms: _z, tools_pending: _t, ...older } = memory
  const html = renderToStaticMarkup(createElement(Live, { m: older as SessionMemory }))
  expect(html).not.toContain('ledger')
  expect(html).not.toContain('zoom')
  expect(html).not.toContain('tool-list change')
})

test('235 §9: log mode badge, tooltip, markers (without log_hits), tail fill, trims/coarsenings, index readiness, and mode switch', async () => {
  const marker1 = { ...line(0, 8, '<log seq="1-16" at="2026-12-03 08:41–09:02" turns="8">tools: read_file×4 · user: "check build"</log>\n<log_hits>secret prefetch snippet</log_hits>'), level: 0 }
  const marker2 = { ...line(8, 32, '<log seq="17-64" turns="32">tools: edit×6 · errors: 1 (cargo test)</log>'), level: 1 }
  const logMemory: SessionMemory = { ...memory, mode: 'log', view: [marker1, marker2], generation: 3, tail_mode: 'fixed', tail_low: 24_000, tail_high: 64_000, tail_bytes: 36_000 }
  const ready: LogIndexStatus = { state: 'ready', percent: 100, rows: 9_500, sessions: 30, bytes: 2_097_152, last_optimize: null, error: null, path: '/tmp/log.sqlite' }

  expect(badgeTip(logMemory, ready)).toBe('Log context · 2 markers · ready')
  expect(badgeTip(logMemory, { ...ready, state: 'building', percent: 55 })).toBe('Log context · 2 markers · building (55 %)')

  const badgeHtml = render(summary('log'), logMemory)
  expect(badgeHtml).toMatch(/<button[^>]*aria-label="Log context"[^>]*>log<\/button>/)

  const parsed = parseMarker(marker1.text)
  expect(parsed).toEqual({ seq: '1-16', at: '2026-12-03 08:41–09:02', turns: '8', body: 'tools: read_file×4 · user: "check build"' })
  expect(parsed.body).not.toContain('secret prefetch snippet')

  const liveHtml = renderToStaticMarkup(createElement(LogLive, { m: logMemory, logStatus: ready }))
  expect(liveHtml).toContain('tail 36 KB')
  expect(liveHtml).toContain('24–64 KB')
  expect(liveHtml).toContain('3 trims')
  expect(liveHtml).toContain('1 coarsening')
  expect(liveHtml).toContain('index ready · 9,500 rows')

  const buildingHtml = renderToStaticMarkup(createElement(LogLive, { m: logMemory, logStatus: { ...ready, state: 'building', percent: 45 } }))
  expect(buildingHtml).toContain('aria-valuenow="45"')

  const viewHtml = renderToStaticMarkup(createElement(LogView, { session: 's1', m: logMemory }))
  expect(viewHtml).toContain('2 markers')
  expect(viewHtml).toContain('seq 1-16')
  expect(viewHtml).toContain('tools: read_file×4')
  expect(viewHtml).toContain('coarsened')
  expect(viewHtml).not.toContain('secret prefetch snippet')

  const qc = new QueryClient()
  const set_session_memory = vi.fn(async (_s: string, mode: SessionMemory['mode']) => ({ ...memory, mode }))
  await new MutationObserver(qc, modeMutation({ set_session_memory } as unknown as Api, qc, 's1')).mutate('log')
  expect(set_session_memory).toHaveBeenCalledWith('s1', 'log')
  expect(qc.getQueryData<SessionMemory>(queryKeys.sessionMemory('s1'))?.mode).toBe('log')
})

test('DraftMemoryBody reads 3-way default (epochs | endless | log), renders one-word ModePicker, and disables Log when private', () => {
  const paintDraft = (opts?: { defaults?: { chat: MemoryMode; desk: MemoryMode; meeting: MemoryMode }; endlessDefaultChat?: boolean }) => {
    const qc = new QueryClient()
    defaultsMock.data = opts?.defaults
    if (opts?.endlessDefaultChat !== undefined) {
      qc.setQueryData(queryKeys.endlessSettings, { default_chat: opts.endlessDefaultChat, default_desk: true, default_meeting: false, model: null, view_bytes: 128_000 })
    }
    return renderToStaticMarkup(
      createElement(QueryClientProvider, {
        client: qc,
        children: createElement(TooltipProvider, null, createElement(DraftMemoryBody) as ReactNode),
      }),
    )
  }

  // Legacy default_chat: true selects Fractal.
  useDrafts.setState({ settings: {} })
  const legacyFractal = paintDraft({ endlessDefaultChat: true })
  expect(legacyFractal).toContain('aria-label="Context mode"')
  expect(legacyFractal).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Fractal<\/button>/)
  expect(legacyFractal).not.toMatch(/<button[^>]* disabled=""[^>]*>Log<\/button>/)

  // 3-way default `log` selects Log and shows the log note (no summary model).
  const logDefault = paintDraft({ defaults: { chat: 'log', desk: 'endless', meeting: 'epochs' } })
  expect(logDefault).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Log<\/button>/)
  expect(logDefault).toContain('Raw event log with deterministic markers and full-text search; no summary model.')
  expect(logDefault).not.toContain('Summary model')

  // Private draft disables Log and downgrades a Log default/selection to Epochs.
  useDrafts.setState({ settings: { create: { retention: 'private', memory: 'log' } } })
  const privHtml = paintDraft({ defaults: { chat: 'log', desk: 'endless', meeting: 'epochs' } })
  expect(privHtml).toMatch(/data-state="on"[^>]*aria-checked="true"[^>]*>Epochs<\/button>/)
  expect(privHtml).toMatch(/<button[^>]* disabled=""[^>]*title="Private sessions cannot use Log mode"[^>]*>Log<\/button>/)
  expect(privHtml).not.toContain('Raw event log with deterministic markers')

  defaultsMock.data = undefined
  useDrafts.setState({ settings: {} })
})
