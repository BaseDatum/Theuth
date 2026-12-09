import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactElement, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, type Mock, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { queryKeys, useInvalidateOn } from '@/lib/rpc'
import { harnessOptionsKey } from '@/lib/harness-options'
import { notify } from '@/lib/notify'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { ConfigOption } from "@/rpc/bindings/method.agent.output"
import type { ModelInfo } from "@/rpc/bindings/method.agent.output"
import { useConnection } from '@/store/connection'
import { empty } from '@/store/reduce'
import { dispatch, useSessions } from '@/store/sessions'
import { AdvisorCommand, dialogPlacement, HarnessPicker, harnessCurrent, harnessGroups, KnowledgeHarvesterCommand, ComposerModel, type Model, slashTarget } from './ModelMenu'
import { useDrafts } from '@/lib/drafts'
import { getCachedHarnessOptions, rememberHarnessOptions, useHarnessOptionsCache } from '@/lib/harness-options-cache'
import { usePanes } from '@/lib/panes'
import { createOptions, PLAIN_DRAFT } from './Composer'
import { modelRequirements } from './requirements'
import { openSurface } from './slash'
import { phone } from './test-rotate'

const rpc = vi.hoisted(() => ({ api: {} as Record<string, unknown> }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => rpc.api }))

const advisor = vi.hoisted(() => ({ status: undefined as unknown, mutate: (() => {}) as (v: unknown) => void }))
vi.mock('./advisor', () => ({ useAdvisor: () => advisor.status, useSetAdvisor: () => ({ mutate: (v: unknown) => advisor.mutate(v) }) }))

window.HTMLElement.prototype.scrollIntoView = () => {}
const mounted: ReturnType<typeof createRoot>[] = []
afterEach(async () => {
  while (mounted.length) {
    const r = mounted.pop()!
    await act(async () => r.unmount())
  }
  document.body.innerHTML = ''
  useHarnessOptionsCache.getState().clear()
})

const opt = (id: string, category: string | null, current: string, values: [string, string][]): ConfigOption => ({
  id,
  name: id,
  category,
  current,
  options: values.map(([value, name]) => ({ value, name, description: null })),
})

test('harness picker groups the model select and the thought_level option; a queued change shows as pending', () => {
  // omp: mode, model, thinking; opencode without variants: model, mode only.
  const omp = [
    opt('mode', 'mode', 'default', [['default', 'Default']]),
    opt('model', 'model', 'anthropic/claude-opus-4-8', [['anthropic/claude-opus-4-8', 'Claude Opus 4.8'], ['openai/gpt-5.4', 'GPT-5.4']]),
    opt('thinking', 'thought_level', 'high', [['off', 'Off'], ['high', 'High'], ['xhigh', 'Extra high']]),
  ]
  const g = harnessGroups(omp)
  expect(g.model?.id).toBe('model')
  expect(g.effort?.id).toBe('thinking')
  expect(harnessGroups(omp.slice(0, 2)).effort).toBeUndefined()
  // No category: the id/name fallback finds the model select.
  expect(harnessGroups([opt('llm', null, 'x', [['x', 'X']]), opt('Active model', null, 'y', [['y', 'Y']])]).model?.id).toBe('Active model')

  expect(harnessCurrent(g.model, undefined)).toBe('Claude Opus 4.8')
  expect(harnessCurrent(g.model, 'openai/gpt-5.4')).toBe('→ openai/gpt-5.4 (after this turn)')
  expect(harnessCurrent(opt('m', 'model', 'raw/id', []), undefined)).toBe('raw/id')
  expect(harnessCurrent(undefined, undefined)).toBeUndefined()
})

async function mount(el: ReactElement) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  mounted.push(root)
  await act(async () => root.render(el))
  const lead = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent === text)
  /** The chip row right after `row`: labels, the active one starred. */
  const chipsAfter = (row: Element | null | undefined) => {
    const g = row?.nextElementSibling
    return g?.getAttribute('aria-label') === 'Effort' ? [...g.children].map((c) => `${c.textContent}${c.querySelector('svg') ? '*' : ''}`) : null
  }
  const chip = (label: string) => [...host.querySelectorAll<HTMLElement>('[aria-label="Effort"] > *')].find((c) => c.textContent === label)!
  const click = (el: Element) => act(async () => void (el as HTMLElement).click())
  return { host, lead, chipsAfter, chip, click }
}

const omp = [
  opt('mode', 'mode', 'default', [['default', 'Default']]),
  opt('model', 'model', 'anthropic/claude-opus-4-8', [['anthropic/claude-opus-4-8', 'Claude Opus 4.8'], ['openai/gpt-5.4', 'GPT-5.4']]),
  opt('thinking', 'thought_level', 'high', [['off', 'Off'], ['high', 'High'], ['xhigh', 'Extra high']]),
]
const harnessM = (harness: ConfigOption[], pending: Record<string, string> = {}) => ({ agent: 'omp', harnessModel: undefined, harness, pending, setHarnessOption: vi.fn(async () => {}), done: vi.fn() }) as unknown as Model & { setHarnessOption: Mock; done: Mock }

test('the ACP harness body is the standard picker: its model options as rows by provider, its thought_level as chips under the current one (no Default)', async () => {
  const m = harnessM(omp)
  const p = await mount(createElement(HarnessPicker, { m }))
  expect(p.chipsAfter(p.lead('Claude Opus 4.8anthropic'))).toEqual(['Off', 'High*', 'Extra high'])
  expect([...p.host.querySelectorAll('[cmdk-item]')].map((e) => e.getAttribute('data-value'))).toEqual(['provider:anthropic', 'provider:openai'])
  await p.click(p.chip('Extra high'))
  expect(m.setHarnessOption).toHaveBeenCalledWith('thinking', 'xhigh')
  await p.click(p.host.querySelector('[data-value="provider:openai"]')!)
  await p.click(p.host.querySelector('[data-value="model:openai/gpt-5.4"]')!)
  expect(m.setHarnessOption).toHaveBeenLastCalledWith('model', 'openai/gpt-5.4')
})

test('harness picker: a queued value reads "after this turn"; no model select → one row for what it runs, still with chips; no thought_level → no chips', async () => {
  const queued = await mount(createElement(HarnessPicker, { m: harnessM(omp, { thinking: 'off' }) }))
  expect(queued.chipsAfter(queued.lead('Claude Opus 4.8anthropic'))).toEqual(['Off · after this turn', 'High*', 'Extra high'])
  const only = await mount(createElement(HarnessPicker, { m: { ...harnessM([omp[2]!]), harnessModel: 'claude-x' } }))
  expect(only.chipsAfter(only.host.querySelector('[data-value="model:omp"]'))).toEqual(['Off', 'High*', 'Extra high'])
  const plain = await mount(createElement(HarnessPicker, { m: harnessM(omp.slice(0, 2)) }))
  expect(plain.host.querySelector('[aria-label="Effort"]')).toBeNull()
})

const catalog: ModelInfo[] = [
  { id: 'openai/gpt-5.4', name: 'GPT-5.4', provider: 'openai', context: 0, reasoning: true, image: false, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-opus-4-1', name: 'Claude Opus 4.1', provider: 'anthropic', context: 0, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
]

test('125 §8.1 the advisor picker passes the advisor model’s levels: chips under it, a chip re-picks the same model with that effort and closes', async () => {
  advisor.status = { state: 'on', model: 'openai/gpt-5.4', effort: 'low' }
  advisor.mutate = vi.fn()
  const m = { models: catalog, favorites: [], toggleFavorite: async () => {}, done: vi.fn() } as unknown as Model & { done: Mock }
  const p = await mount(createElement(AdvisorCommand, { session: 's1', m, onBack() {} }))
  expect(p.chipsAfter(p.lead('GPT-5.4openai'))).toEqual(['Default', 'low*', 'high'])
  await p.click(p.chip('high'))
  expect(advisor.mutate).toHaveBeenCalledWith({ model: 'openai/gpt-5.4', effort: 'high' })
  expect(m.done).toHaveBeenCalled()
  // Off (no advisor model): the Off row is selected and nothing has levels to show.
  advisor.status = { state: 'off', model: null, effort: null }
  const off = await mount(createElement(AdvisorCommand, { session: 's1', m, onBack() {} }))
  expect(off.host.querySelector('[aria-label="Effort"]')).toBeNull()
})

test('127 §6 dialogPlacement: touch anchors the dialog to the top of the visible band and lets the list fill it; else centred', () => {
  expect(dialogPlacement(false)).toEqual({ content: '', list: '', picker: '', footer: '' })
  const phone = dialogPlacement(true)
  expect(phone.content.split(' ')).toEqual(expect.arrayContaining(['top-[max(0.5rem,env(safe-area-inset-top))]', 'translate-y-0', 'flex', 'flex-col', 'max-h-[calc(var(--visible-band)-1rem)]']))
  expect(phone.content).not.toMatch(/translate-x|left-/)
  expect(phone.list.split(' ')).toEqual(expect.arrayContaining(['max-h-none', 'min-h-0', 'flex-1']))
  // 125 F2: the Command root stops claiming the whole band (`h-full`) so the Advisor row stays a visible footer.
  expect(phone.picker.split(' ')).toEqual(expect.arrayContaining(['h-auto', 'min-h-0', 'flex-1']))
  expect(phone.footer.split(' ')).toContain('shrink-0')
})

test('157 D1 slashTarget: /model reaches the focused pane, any draft, and a page-own picker whatever is focused', () => {
  expect(slashTarget('s1', 's1', false)).toBe(true)
  expect(slashTarget('s1', 's2', false)).toBe(false)
  expect(slashTarget('s1', null, false)).toBe(false)
  expect(slashTarget(null, 's2', false)).toBe(true)
  // The notebook's chat column: no split pane ever focuses its thread, so it answers on its own.
  expect(slashTarget('s1', 's2', true)).toBe(true)
  expect(slashTarget('s1', null, true)).toBe(true)
})

test('the draft advisor picker holds model and effort for creation instead of calling set_advisor', async () => {
  useDrafts.setState({ settings: { create: { advisor: ['openai/gpt-5.4', 'low'] } } })
  advisor.mutate = vi.fn()
  const m = { models: catalog, favorites: [], toggleFavorite: async () => {}, done: vi.fn() } as unknown as Model
  const p = await mount(createElement(AdvisorCommand, { session: '', m, onBack() {} }))
  expect(p.chipsAfter(p.lead('GPT-5.4openai'))).toEqual(['Default', 'low*', 'high'])
  await p.click(p.chip('high'))
  expect(useDrafts.getState().settings.create?.advisor).toEqual(['openai/gpt-5.4', 'high'])
  expect(advisor.mutate).not.toHaveBeenCalled()
  useDrafts.setState({ settings: {} })
})

// ── 2026-11-17 (Sky): picking a model with levels keeps the picker open on its chips, in every wrapper ───────────────

test('harness picker: a model pick keeps it open on the thought_level chips, focused, even queued for the turn’s end; a chip completes it', async () => {
  const setHarnessOption = vi.fn()
  const done = vi.fn()
  function Harness() {
    // set_harness_option answers `pending`: the model is queued, `current` stays.
    const [pending, setPending] = useState<Record<string, string>>({})
    const m = { ...harnessM(omp, pending), done, setHarnessOption: async (id: string, v: string) => (setHarnessOption(id, v), setPending((p) => ({ ...p, [id]: v }))) }
    return createElement(HarnessPicker, { m: m as unknown as Model })
  }
  const p = await mount(createElement(Harness))
  await p.click(p.host.querySelector('[data-value="provider:openai"]')!)
  await p.click(p.host.querySelector('[data-value="model:openai/gpt-5.4"]')!)
  expect(setHarnessOption.mock.calls).toEqual([['model', 'openai/gpt-5.4']])
  expect(done).not.toHaveBeenCalled()
  expect(p.chipsAfter(p.host.querySelector('[data-value="model:openai/gpt-5.4"]'))).toEqual(['Off', 'High*', 'Extra high'])
  expect(document.activeElement?.textContent).toBe('High')
  await p.click(p.chip('Off'))
  expect(setHarnessOption).toHaveBeenLastCalledWith('thinking', 'off')
  expect(done).toHaveBeenCalledTimes(1)
})

/** 215 C1: `ComposerModel` hides without the model methods — an engine whose discovery document lists them, the
 * knowledge harvester's, and the event topic. */
function engine(extra: string[] = []) {
  const methods = [...modelRequirements.methods, ...extra, 'harness_options', 'set_harness_option', 'session_knowledge_harvester', 'set_session_knowledge_harvester', 'knowledge_harvester_model', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() }, info: { favorite_models: [] } as never })
}

test('215 C1: ComposerModel carries its own Capability — an engine without the model methods shows no label (hosts add none)', async () => {
  useConnection.setState({ discovery: { phase: 'ready', capabilities: null, document: { methods: [], 'x-theuth': { subscriptions: [], events: [] } } as never, unavailable: new Set() } })
  const qc = new QueryClient()
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: null })))
  expect(p.host.innerHTML).toBe('')
})

test('215 C1 composer label (ComposerModel): a model with levels is set once and the popover stays on its chips, focused; Escape keeps it; a chip sets the effort once and closes; a model without levels closes at once', async () => {
  engine()
  const slice = (patch: object) => useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...empty('s1'), ...s.sessions.s1, ...patch } as never } }))
  slice({ model: 'anthropic/claude-opus-4-1', effort: null })
  const calls: unknown[][] = []
  rpc.api = {
    list_sessions: async () => [],
    list_models: async () => catalog,
    // The engine's ModelChanged / EffortChanged land in the session's slice.
    set_model: async (s: string, id: string) => (calls.push(['set_model', s, id]), slice({ model: id })),
    set_effort: async (s: string, level: string | null) => (calls.push(['set_effort', s, level]), slice({ effort: level })),
  }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  // `/model` reaches the focused pane's label (`slashTarget`).
  usePanes.setState({ focused: 's1' })
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: 's1' })))
  const trigger = p.host.querySelector('button')!
  await vi.waitFor(() => expect(trigger.textContent).toBe('Claude Opus 4.1'))
  const isOpen = () => document.querySelector('[cmdk-root]') !== null
  const at = (sel: string) => document.querySelector<HTMLElement>(sel)!
  await p.click(trigger)
  // 215 C1: the quiet label opens its popover upward, above the input.
  expect(document.querySelector('[data-slot="popover-content"]')?.getAttribute('data-side')).toBe('top')
  await p.click(at('[data-value="provider:openai"]'))
  await p.click(at('[data-value="model:openai/gpt-5.4"]'))
  await vi.waitFor(() => expect(document.activeElement?.textContent).toBe('Default'))
  expect(calls).toEqual([['set_model', 's1', 'openai/gpt-5.4']])
  expect(isOpen()).toBe(true)
  await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  expect([isOpen(), calls.length, trigger.textContent]).toEqual([false, 1, 'GPT-5.4'])
  await p.click(trigger)
  await p.click(at('[aria-label="Effort"] [data-value="effort:high"]'))
  expect(calls).toEqual([['set_model', 's1', 'openai/gpt-5.4'], ['set_effort', 's1', 'high']])
  expect(isOpen()).toBe(false)
  expect(trigger.textContent).toBe('GPT-5.4· high')
  // `/model` (and the ⋯ menu's `Model: …` row) reopen it: `theuth:open` 'model'.
  await act(async () => openSurface('model'))
  expect(isOpen()).toBe(true)
  await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
  await p.click(trigger)
  await p.click(at('[data-value="provider:anthropic"]'))
  await p.click(at('[data-value="model:anthropic/claude-opus-4-1"]'))
  expect(calls.at(-1)).toEqual(['set_model', 's1', 'anthropic/claude-opus-4-1'])
  expect(calls).toHaveLength(3)
  expect(isOpen()).toBe(false)
})

test('rotating the phone new chat view portrait -> landscape -> portrait does not throw: the model picker (ComposerModel, its open dialog) keeps its hooks across the 768 px layout flip', async () => {
  engine()
  rpc.api = { list_sessions: async () => [], list_models: async () => catalog }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const view = phone({ w: 390, h: 844 })
  try {
    const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: null })))
    const trigger = () => p.host.querySelector('button')
    await vi.waitFor(() => expect(trigger()?.textContent).toBeTruthy())
    // Portrait, picker open: the touch dialog (`PickerDialogContent`) is mounted.
    await p.click(trigger()!)
    expect(document.querySelector('[cmdk-root]')).not.toBeNull()
    for (const [w, h] of [[844, 390], [390, 844], [844, 390]] as const) {
      await view.rotate(w, h)
      expect(trigger(), `${w}x${h}`).not.toBeNull()
      expect(document.querySelector('[cmdk-root]'), `${w}x${h}`).not.toBeNull()
    }
    // iPad: 768 and 1024 are both at or above `md`, so the flip is not crossed there; the same turns stay clean.
    for (const [w, h] of [[768, 1024], [1024, 768], [768, 1024]] as const) {
      await view.rotate(w, h)
      expect(document.querySelector('[cmdk-root]'), `${w}x${h}`).not.toBeNull()
    }
    // Closed too: the label alone survives a flip.
    await act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
    await view.rotate(390, 844)
    expect(trigger()).not.toBeNull()
  } finally {
    view.restore()
  }
})

// ── Knowledge harvester: the knowledge harvest's model, a level beside Advisor ──────────────────────────────────────

test('knowledge harvester row: the default (Helpers pick, else the chat model) until the chat has its own; it opens the level, whose lead row resets the pick', async () => {
  engine()
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1, model: 'anthropic/claude-opus-4-1', effort: null } as never } }))
  let own: { model: string | null; effort: string | null } = { model: null, effort: null }
  let fallback: ModelInfo | null = catalog[1]!
  const set = vi.fn(async (_s: string, model: string | null, effort: string | null) => (own = { model, effort: model ? effort : null }))
  rpc.api = {
    list_sessions: async () => [],
    list_models: async () => catalog,
    session_knowledge_harvester: async () => own,
    knowledge_harvester_model: async () => fallback,
    set_session_knowledge_harvester: set,
  }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: 's1' })))
  const trigger = p.host.querySelector('button')!
  await vi.waitFor(() => expect(trigger.textContent).toBe('Claude Opus 4.1'))
  const row = () => [...document.querySelectorAll('button')].find((b) => b.textContent?.startsWith('Knowledge harvester ·'))
  await p.click(trigger)
  await vi.waitFor(() => expect(row()?.textContent).toBe('Knowledge harvester · Claude Opus 4.1default'))

  // The level: the default leads, selected; a model with levels is this chat's own pick, a chip sets its effort.
  await p.click(row()!)
  const at = (sel: string) => document.querySelector<HTMLElement>(sel)!
  expect([...document.querySelectorAll('button')].some((b) => b.textContent === 'Default · Claude Opus 4.1')).toBe(true)
  await p.click(at('[data-value="provider:openai"]'))
  await p.click(at('[data-value="model:openai/gpt-5.4"]'))
  expect(set).toHaveBeenLastCalledWith('s1', 'openai/gpt-5.4', null)
  await vi.waitFor(() => expect(document.querySelector('[aria-label="Effort"]')).not.toBeNull())
  await p.click(at('[aria-label="Effort"] [data-value="effort:high"]'))
  expect(set).toHaveBeenLastCalledWith('s1', 'openai/gpt-5.4', 'high')
  expect(document.querySelector('[cmdk-root]')).toBeNull()

  // Reopened: the row shows the chat's own pick (no `default`); the lead row resets it.
  await p.click(trigger)
  await vi.waitFor(() => expect(row()?.textContent).toBe('Knowledge harvester · GPT-5.4'))
  await p.click(row()!)
  await p.click([...document.querySelectorAll('button')].find((b) => b.textContent === 'Default · Claude Opus 4.1')!)
  expect(set).toHaveBeenLastCalledWith('s1', null, null)
  expect(qc.getQueryData(['session-knowledge-harvester', 's1'])).toEqual({ model: null, effort: null })

  // No Helpers default: the chat's own model is the default.
  fallback = null
  await act(async () => void (await qc.invalidateQueries({ queryKey: ['knowledge-harvester-model'] })))
  await p.click(trigger)
  await vi.waitFor(() => expect(row()?.textContent).toBe('Knowledge harvester · chat modeldefault'))
})

test('the draft knowledge harvester pick is held for creation (no RPC); the lead row returns it to the default', async () => {
  useDrafts.setState({ settings: {} })
  const set = vi.fn()
  rpc.api = { knowledge_harvester_model: async () => null, set_session_knowledge_harvester: set }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const m = { models: catalog, favorites: [], toggleFavorite: async () => {}, done: vi.fn() } as unknown as Model
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(KnowledgeHarvesterCommand, { session: '', m, onBack() {} })))
  await p.click(p.host.querySelector('[data-value="provider:anthropic"]')!)
  await p.click(p.host.querySelector('[data-value="model:anthropic/claude-opus-4-1"]')!)
  expect(useDrafts.getState().settings.knowledgeHarvester).toEqual(['anthropic/claude-opus-4-1', null])
  useDrafts.getState().setSettings({ knowledgeHarvester: ['openai/gpt-5.4', 'low'] })
  const again = await mount(createElement(QueryClientProvider, { client: qc }, createElement(KnowledgeHarvesterCommand, { session: '', m, onBack() {} })))
  expect(again.chipsAfter(again.lead('GPT-5.4openai'))).toEqual(['Default', 'low*', 'high'])
  await again.click([...again.host.querySelectorAll('button')].find((b) => b.textContent === 'Default · chat model')!)
  expect(useDrafts.getState().settings.knowledgeHarvester).toBeNull()
  expect(set).not.toHaveBeenCalled()
  useDrafts.setState({ settings: {} })
})

test('KnowledgeHarvesterChanged from another client writes the chat’s pick into the cache (no refetch) and leaves the transcript alone', async () => {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  qc.setQueryData(queryKeys.sessionKnowledgeHarvester('s1'), { model: null, effort: null })
  function Listeners() {
    useInvalidateOn()
    return null
  }
  await mount(createElement(QueryClientProvider, { client: qc }, createElement(Listeners)))
  const harvester = { model: 'openai/gpt-5.4', effort: 'low' }
  const before = useSessions.getState().sessions.s1
  await act(async () => dispatch([{ key: 'agent.events@1', event: { type: 'KnowledgeHarvesterChanged', session: 's1', harvester } }]))
  expect(qc.getQueryData(queryKeys.sessionKnowledgeHarvester('s1'))).toEqual(harvester)
  expect(useSessions.getState().sessions.s1).toBe(before)
})

test('setModel and setEffort update the session slice immediately without stream events, and later relayed events do not duplicate info lines', async () => {
  engine()
  const remoteId = 'remote-s1'
  useSessions.setState((s) => ({
    sessions: {
      ...s.sessions,
      [remoteId]: { ...empty(remoteId), model: 'anthropic/claude-opus-4-1', effort: null },
    },
  }))
  // Neither set_model nor set_effort emits any stream event (simulates an inactive/reconnecting follow stream).
  rpc.api = {
    list_sessions: async () => [],
    list_models: async () => catalog,
    set_model: async (_s: string, id: string) => catalog.find((m) => m.id === id)!,
    set_effort: async () => null,
  }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: remoteId })))
  const trigger = p.host.querySelector('button')!
  await vi.waitFor(() => expect(trigger.textContent).toBe('Claude Opus 4.1'))

  const at = (sel: string) => document.querySelector<HTMLElement>(sel)!
  await p.click(trigger)
  await p.click(at('[data-value="provider:openai"]'))
  await p.click(at('[data-value="model:openai/gpt-5.4"]'))

  await vi.waitFor(() => expect(useSessions.getState().sessions[remoteId]?.model).toBe('openai/gpt-5.4'))
  expect(trigger.textContent).toBe('GPT-5.4')
  expect(useSessions.getState().sessions[remoteId]?.entries.filter((e) => e.kind === 'info').map((e) => e.text)).toEqual([
    'model → openai/gpt-5.4',
  ])

  // A matching ModelChanged arriving over the follow stream moments later is a clean no-op (no duplicate entry).
  await act(async () => dispatch([{ key: 'agent.events@1', event: { type: 'ModelChanged', session: remoteId, model: 'openai/gpt-5.4' } }]))
  expect(useSessions.getState().sessions[remoteId]?.entries.filter((e) => e.kind === 'info').map((e) => e.text)).toEqual([
    'model → openai/gpt-5.4',
  ])

  // Effort chip updates the slice and composer label immediately without waiting for EffortChanged over the stream.
  await p.click(at('[aria-label="Effort"] [data-value="effort:high"]'))
  await vi.waitFor(() => expect(useSessions.getState().sessions[remoteId]?.effort).toBe('high'))
  expect(trigger.textContent).toBe('GPT-5.4· high')
  expect(useSessions.getState().sessions[remoteId]?.entries.filter((e) => e.kind === 'info').map((e) => e.text)).toEqual([
    'model → openai/gpt-5.4',
    'effort → high',
  ])

  // A matching EffortChanged arriving later is also a clean no-op.
  await act(async () => dispatch([{ key: 'agent.events@1', event: { type: 'EffortChanged', session: remoteId, effort: 'high' } }]))
  expect(useSessions.getState().sessions[remoteId]?.entries.filter((e) => e.kind === 'info').map((e) => e.text)).toEqual([
    'model → openai/gpt-5.4',
    'effort → high',
  ])
})

test('before a harness session opens, ComposerModel shows "harness default" (or draft model/effort) without opening the native picker', async () => {
  engine()
  rpc.api = { list_sessions: async () => [], list_models: async () => catalog }
  useDrafts.setState({ pick: { model: null, effort: null }, settings: { create: { harness: 'omp' } } })
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  try {
    const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: null })))
    expect(p.host.textContent).toContain('omp · harness default')
    expect(p.host.querySelector('button')).toBeNull()

    await act(async () => useDrafts.getState().setPick({ model: 'gpt-5.4', effort: 'high' }))
    expect(p.host.textContent).toContain('omp · gpt-5.4 · high')
  } finally {
    useDrafts.setState({ pick: { model: null, effort: null }, settings: {} })
  }
})

test('live harness session caches harness_options under the harness name; a draft with that harness lists cached models and writes picks without calling set_harness_option', async () => {
  engine()
  useSessions.setState((s) => ({
    sessions: { ...s.sessions, h1: { ...empty('h1'), agent: 'omp', harnessModel: 'Claude Opus 4.8' } as never },
  }))
  const harness_options = vi.fn(async () => omp)
  const set_harness_option = vi.fn(async () => ({ options: omp, pending: false }))
  rpc.api = {
    list_sessions: async () => [],
    list_models: async () => catalog,
    harness_options,
    set_harness_option,
  }
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  try {
    // (a) Live harness session populates the persisted harness-options cache.
    const live = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: 'h1' })))
    await vi.waitFor(() => expect(getCachedHarnessOptions('omp')).toEqual(omp))
    await vi.waitFor(() => expect(live.host.querySelector('[data-tour="chat-model"]')?.textContent).toContain('omp · Claude Opus 4.8'))

    // (b) A draft with that harness renders the picker trigger using the cached options.
    // A leaked native catalog model in the draft pick is ignored in favour of the cached current value.
    useDrafts.setState({ pick: { model: 'google/gemini-2.5-pro', effort: 'bogus' }, settings: { create: { harness: 'omp' } } })
    const draft = await mount(createElement(QueryClientProvider, { client: qc }, createElement(ComposerModel, { session: null })))
    const trigger = draft.host.querySelector('button')!
    expect(trigger).not.toBeNull()
    expect(trigger.textContent).toContain('omp · Claude Opus 4.8')
    expect(trigger.textContent).toContain('High')

    const at = (sel: string) => document.querySelector<HTMLElement>(sel)!
    await draft.click(trigger)
    expect([...document.querySelectorAll('[cmdk-item]')].map((e) => e.getAttribute('data-value'))).toEqual(['provider:anthropic', 'provider:openai'])

    // (c) Picking a model and effort in a draft updates useDrafts.pick and never calls set_harness_option.
    await draft.click(at('[data-value="provider:openai"]'))
    await draft.click(at('[data-value="model:openai/gpt-5.4"]'))
    expect(useDrafts.getState().pick).toEqual({ model: 'openai/gpt-5.4', effort: null })
    expect(set_harness_option).not.toHaveBeenCalled()
    expect(trigger.textContent).toContain('omp · GPT-5.4')

    await draft.click(at('[aria-label="Effort"] [data-value="effort:xhigh"]'))
    expect(useDrafts.getState().pick).toEqual({ model: 'openai/gpt-5.4', effort: 'xhigh' })
    expect(set_harness_option).not.toHaveBeenCalled()
    expect(trigger.textContent).toContain('Extra high')
  } finally {
    useDrafts.setState({ pick: { model: null, effort: null }, settings: {} })
  }
})

test('HarnessPicker with no cached options (harness: null) renders a single stub row and ignores clicks', async () => {
  const m = { ...harnessM([]), harness: null } as unknown as Model & { setHarnessOption: Mock }
  const p = await mount(createElement(HarnessPicker, { m }))
  const items = [...p.host.querySelectorAll('[cmdk-item]')].map((e) => e.getAttribute('data-value'))
  expect(items).toEqual(['model:omp'])
  await p.click(p.host.querySelector('[data-value="model:omp"]')!)
  expect(m.setHarnessOption).not.toHaveBeenCalled()
})

test('createOptions forwards cached harness model/effort picks and drops models or efforts not in the cached harness options', () => {
  // No cache -> model/effort dropped.
  expect(createOptions({ ...PLAIN_DRAFT, harness: 'omp' }, { model: 'openai/gpt-5.4', effort: 'high' })).toMatchObject({
    harness: 'omp',
    model: null,
    effort: null,
  })

  rememberHarnessOptions('omp', omp)
  // Valid cached harness values pass through to create_session.
  expect(createOptions({ ...PLAIN_DRAFT, harness: 'omp' }, { model: 'openai/gpt-5.4', effort: 'xhigh' })).toMatchObject({
    harness: 'omp',
    model: 'openai/gpt-5.4',
    effort: 'xhigh',
  })
  // Native catalog model ID not in cached harness options is dropped; valid cached effort passes.
  expect(createOptions({ ...PLAIN_DRAFT, harness: 'omp' }, { model: 'anthropic/claude-opus-4-1', effort: 'high' })).toMatchObject({
    harness: 'omp',
    model: null,
    effort: 'high',
  })
  // Unsupported effort is dropped; valid cached model passes.
  expect(createOptions({ ...PLAIN_DRAFT, harness: 'omp' }, { model: 'openai/gpt-5.4', effort: 'max' })).toMatchObject({
    harness: 'omp',
    model: 'openai/gpt-5.4',
    effort: null,
  })
})

// ── a session that runs on another machine: its real model and the machine, never the machine as a model ──────────────

const P50 = 'engine-p50'
const ME = 'engine-me'
const mesh = { self_id: ME, self_name: 'eng-lead', peers: [{ id: P50, name: 'P50' }] }
const OPUS55 = 'anthropic/claude-opus-5-5'
/** P50's own catalog, as `list_models(P50)` returns it — with a stray entry named after the machine itself. */
const p50Catalog: ModelInfo[] = [
  { id: OPUS55, name: 'Claude Opus 5.5', provider: 'anthropic', context: 0, reasoning: true, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
  { id: 'openai/gpt-5.4', name: 'GPT-5.4', provider: 'openai', context: 0, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
  { id: 'P50', name: 'P50', provider: 'P50', context: 0, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: false },
]
const row = (over: object) => ({ id: 'r1', title: '', here: true, owner: ME, agent: null, ...over })
const qcFor = () => new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
const seed = (id: string, patch: object) => useSessions.setState((s) => ({ sessions: { ...s.sessions, [id]: { ...empty(id), ...patch } as never } }))
const chipText = (host: HTMLElement) => host.querySelector('[data-tour="chat-model"]')?.textContent ?? host.textContent

test('a helper spawned on another machine (agent = the node name, a proxy row here) shows its real model only — no machine text in the chip, never the machine as a model', async () => {
  engine(['mesh_status'])
  const harness_options = vi.fn(async () => [])
  const list_models = vi.fn(async (e?: string | null) => (e === P50 ? p50Catalog : catalog))
  rpc.api = { list_sessions: async () => [row({ id: 'p1', agent: 'P50', remote_engine: P50 })], mesh_status: async () => mesh, list_models, harness_options }
  // The stored row: the node's name in both `agent` and `model`; the node reported no model yet.
  seed('p1', { agent: 'P50', model: 'P50', harnessModel: null, running: false })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'p1' })))
  // Model not reported yet: a neutral dash, not the engine name — and no machine text.
  await vi.waitFor(() => expect(list_models).toHaveBeenCalledWith(P50))
  expect(chipText(p.host)).toMatch(/^—$/)
  // The node is no harness: nothing to query or resume.
  expect(harness_options).not.toHaveBeenCalled()
  // The model arrives (HarnessModelChanged): its catalog name, from the machine's own list.
  await act(async () => seed('p1', { agent: 'P50', model: 'P50', harnessModel: OPUS55, running: false }))
  await vi.waitFor(() => expect(chipText(p.host)).toBe('Claude Opus 5.5'))
  expect(p.host.textContent).not.toMatch(/P50|\bon\b/)
})

test('a helper spawned on another machine switches its model: the picker lists the host\'s models (no machine group or entry), a pick calls set_model for that session, and the chip then shows the new model', async () => {
  engine(['mesh_status'])
  const set_model = vi.fn(async (_s: string, id: string) => p50Catalog.find((m) => m.id === id)!)
  const harness_options = vi.fn(async () => [])
  const list_models = vi.fn(async (e?: string | null) => (e === P50 ? p50Catalog : catalog))
  rpc.api = { list_sessions: async () => [row({ id: 'p3', agent: 'P50', remote_engine: P50 })], mesh_status: async () => mesh, list_models, set_model, harness_options }
  seed('p3', { agent: 'P50', model: 'P50', harnessModel: OPUS55, running: false })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'p3' })))
  const trigger = () => p.host.querySelector<HTMLElement>('[data-tour="chat-model"]')!
  await vi.waitFor(() => expect(trigger().textContent).toBe('Claude Opus 5.5'))
  await p.click(trigger())
  const values = [...document.querySelectorAll('[cmdk-item]')].map((e) => e.getAttribute('data-value'))
  expect(values).toEqual(['provider:anthropic', 'provider:openai'])
  expect([...document.querySelectorAll('[cmdk-item]')].some((e) => /^P50$/i.test(e.textContent ?? ''))).toBe(false)
  await p.click(document.querySelector('[data-value="provider:openai"]')!)
  await p.click(document.querySelector('[data-value="model:openai/gpt-5.4"]')!)
  expect(set_model).toHaveBeenCalledWith('p3', 'openai/gpt-5.4', true)
  expect(harness_options).not.toHaveBeenCalled()
  await vi.waitFor(() => expect(trigger().textContent).toBe('GPT-5.4'))
  expect(useSessions.getState().sessions.p3?.harnessModel).toBe('openai/gpt-5.4')
  // The node's name stays in `agent` and `model`; it never became a model.
  expect(useSessions.getState().sessions.p3?.model).toBe('P50')
})

test('a helper already stored with the machine name as its model (or harnessModel): the name is never the model, even before the mesh roster is known', async () => {
  engine(['mesh_status'])
  rpc.api = { list_sessions: async () => [row({ id: 'p2', agent: 'P50', remote_engine: P50 })], mesh_status: async () => mesh, list_models: async () => catalog, harness_options: async () => [] }
  seed('p2', { agent: 'P50', model: 'P50', harnessModel: 'P50', running: true })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'p2' })))
  await vi.waitFor(() => expect(chipText(p.host)).toBe('—'))
})

test('a chat homed on another machine: the chip shows its model only (the machine is the header badge, not the chip); the picker lists that machine\'s models and nothing named after a machine', async () => {
  engine(['mesh_status'])
  const set_model = vi.fn(async (_s: string, id: string) => p50Catalog.find((m) => m.id === id)!)
  const list_models = vi.fn(async (e?: string | null) => (e === P50 ? p50Catalog : catalog))
  rpc.api = { list_sessions: async () => [row({ id: 'r1', here: false, owner: P50 })], mesh_status: async () => mesh, list_models, set_model }
  seed('r1', { model: OPUS55, agent: null })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'r1' })))
  const trigger = () => p.host.querySelector<HTMLElement>('[data-tour="chat-model"]')!
  await vi.waitFor(() => expect(trigger().textContent).toBe('Claude Opus 5.5'))
  expect(list_models).toHaveBeenCalledWith(P50)
  await p.click(trigger())
  const values = [...document.querySelectorAll('[cmdk-item]')].map((e) => e.getAttribute('data-value'))
  expect(values).toEqual(['provider:anthropic', 'provider:openai'])
  expect(document.body.textContent).not.toMatch(/\bP50\b(?!\s*$)/)
  expect([...document.querySelectorAll('[cmdk-item]')].some((e) => /^P50$/i.test(e.textContent ?? ''))).toBe(false)
  // Switching is routed to the owner, as before.
  await p.click(document.querySelector('[data-value="provider:openai"]')!)
  await p.click(document.querySelector('[data-value="model:openai/gpt-5.4"]')!)
  expect(set_model).toHaveBeenCalledWith('r1', 'openai/gpt-5.4', true)
})

test('a chat homed on another machine whose stored model is the machine name shows a dash, not the name', async () => {
  engine(['mesh_status'])
  rpc.api = { list_sessions: async () => [row({ id: 'r2', here: false, owner: P50 })], mesh_status: async () => mesh, list_models: async () => p50Catalog }
  seed('r2', { model: 'P50', agent: null })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'r2' })))
  await vi.waitFor(() => expect(chipText(p.host)).toBe('—'))
})

test('a local chat is unchanged: its model alone, no machine marker, the engine\'s own list, set_model as before', async () => {
  engine(['mesh_status'])
  const list_models = vi.fn(async (e?: string | null) => (e ? p50Catalog : catalog))
  rpc.api = { list_sessions: async () => [row({ id: 'l1' })], mesh_status: async () => mesh, list_models }
  seed('l1', { model: 'anthropic/claude-opus-4-1', agent: null })
  const p = await mount(createElement(QueryClientProvider, { client: qcFor() }, createElement(ComposerModel, { session: 'l1' })))
  await vi.waitFor(() => expect(chipText(p.host)).toBe('Claude Opus 4.1'))
  expect(list_models).toHaveBeenCalledWith(null)
  expect(p.host.textContent).not.toMatch(/\bon\b/)
})

// ── an idle external-harness session: the picker is always the picker ─────────────────────────────────────────────

const idleHarness = async (api: Record<string, unknown>, running: boolean, room?: number) => {
  engine()
  seed('h1', { agent: 'omp', harnessModel: 'Claude Opus 4.8', running })
  rpc.api = { list_sessions: async () => [], list_models: async () => catalog, ...api }
  const qc = qcFor()
  const p = await mount(createElement(QueryClientProvider, { client: qc }, createElement(TooltipProvider, null, createElement(ComposerModel, { session: 'h1', room }))))
  const buttons = () => [...p.host.querySelectorAll('button')]
  const resume = () => buttons().find((b) => b.textContent?.trim() === 'Resume')
  return { p, qc, buttons, resume, trigger: () => p.host.querySelector<HTMLElement>('[data-tour="chat-model"]') }
}
const PLAIN = /harness process not running|External harness/

for (const [name, size] of [['desktop', null], ['phone 390 px (touch dialog)', { w: 390, h: 844 }]] as const) {
  test(`${name}: a turn ends on an external-harness session whose options refetch fails: the picker stays (cached options), opens, sets the model while idle, and Resume sits beside it`, async () => {
    const view = size ? phone(size) : null
    try {
      let down = false
      const harness_options = vi.fn(async () => {
        if (down) throw new Error('omp: harness process not running')
        return omp
      })
      const set_harness_option = vi.fn(async () => ({ options: omp, pending: false }))
      const { p, qc, buttons, resume, trigger } = await idleHarness({ harness_options, set_harness_option }, true)
      await vi.waitFor(() => expect(trigger()?.textContent).toContain('omp · Claude Opus 4.8'))
      expect(resume()).toBeUndefined()
      // The turn ends; the TurnFinished refresh finds the process gone.
      down = true
      await act(async () => seed('h1', { agent: 'omp', harnessModel: 'Claude Opus 4.8', running: false }))
      await act(async () => void (await qc.invalidateQueries({ queryKey: harnessOptionsKey('h1') })))
      await vi.waitFor(() => expect(resume()).toBeDefined())
      // Not the plain-text label: the trigger is there, a button, and Resume is its sibling right after it.
      expect(trigger()?.tagName).toBe('BUTTON')
      expect(p.host.querySelector(`[title*="harness process not running"], [title="External harness"]`)).toBeNull()
      expect(buttons().map((b) => b.textContent?.trim())).toEqual([expect.stringContaining('omp · Claude Opus 4.8'), 'Resume'])
      // It opens (popover, or the touch dialog on a phone) on the cached options, and a pick while idle reaches the engine.
      await p.click(trigger()!)
      await p.click(document.querySelector('[data-value="provider:openai"]')!)
      await p.click(document.querySelector('[data-value="model:openai/gpt-5.4"]')!)
      expect(set_harness_option).toHaveBeenCalledWith('h1', 'model', 'openai/gpt-5.4')
      expect(PLAIN.test(p.host.textContent ?? '')).toBe(false)
    } finally {
      view?.restore()
    }
  })
}

test('a failing set_harness_option while idle shows the failure as a toast (the pick is not swallowed)', async () => {
  const error = vi.spyOn(notify, 'error').mockImplementation((() => '') as never)
  const set_harness_option = vi.fn(async () => {
    throw new Error('omp: harness process not running')
  })
  const { p, trigger } = await idleHarness({ harness_options: async () => omp, set_harness_option }, false)
  await vi.waitFor(() => expect(trigger()?.tagName).toBe('BUTTON'))
  await p.click(trigger()!)
  await p.click(document.querySelector('[data-value="provider:openai"]')!)
  await p.click(document.querySelector('[data-value="model:openai/gpt-5.4"]')!)
  expect(set_harness_option).toHaveBeenCalledWith('h1', 'model', 'openai/gpt-5.4')
  expect(error).toHaveBeenCalledWith('omp: harness process not running')
  error.mockRestore()
})

test('options never loaded and the process is gone: the plain label with Resume; a successful Resume press reads the options again (the harness connects a moment later) and the picker replaces the label', async () => {
  let resumed = false
  let connected = false
  const harness_options = vi.fn(async () => {
    if (!connected) throw new Error('omp: harness process not running')
    return omp
  })
  const resume_child = vi.fn(async () => {
    resumed = true
    // The process answers only on the read after the next one: `resume_child` returned before it connected.
    setTimeout(() => (connected = true), 100)
    return 'idle' as const
  })
  const { p, resume, trigger } = await idleHarness({ harness_options, resume_child }, false)
  await vi.waitFor(() => expect(resume()).toBeDefined())
  expect(trigger()).toBeNull()
  await p.click(resume()!)
  expect(resume_child).toHaveBeenCalledWith('h1')
  expect(resumed).toBe(true)
  await vi.waitFor(() => expect(trigger()?.tagName).toBe('BUTTON'), { timeout: 4000 })
  await vi.waitFor(() => expect(resume()).toBeUndefined())
  expect(trigger()?.textContent).toContain('omp · Claude Opus 4.8')
  expect(harness_options.mock.calls.length).toBeGreaterThan(2)
})

test('a bar with room for the icon only: Resume does not crowd the sparkle trigger; it is the last row of the open picker and presses resume_child', async () => {
  let down = false
  const resume_child = vi.fn(async () => 'idle' as const)
  const harness_options = async () => {
    if (down) throw new Error('omp: harness process not running')
    return omp
  }
  const { p, qc, buttons, trigger } = await idleHarness({ harness_options, resume_child }, false, 40)
  await vi.waitFor(() => expect(trigger()?.getAttribute('data-step')).toBe('3'))
  down = true
  await act(async () => void (await qc.invalidateQueries({ queryKey: harnessOptionsKey('h1') })))
  await vi.waitFor(() => expect(qc.getQueryState(harnessOptionsKey('h1'))?.status).toBe('error'))
  expect(buttons()).toHaveLength(1)
  await p.click(trigger()!)
  const row = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Resume')!
  expect(row).toBeDefined()
  await p.click(row)
  expect(resume_child).toHaveBeenCalledWith('h1')
})
