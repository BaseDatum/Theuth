import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import React, { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import type { EntryInfo, ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { AgentFile, AgentSummary } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { AgentDetail } from './AgentDetail'

// Real `makeApi` over a recording transport: pins the JSON-RPC `agent_put([AgentFile])` payload
// when fallback model pairs are added, edited, reordered, and saved in AgentDetail's Runtime tab.
vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn() }) }))
window.HTMLElement.prototype.scrollIntoView = () => {}
notifyManager.setScheduler(queueMicrotask)

// Stub ModelCombobox and Select for deterministic selection in happy-dom while keeping the real AgentDetail,
// RuntimeFields, FallbackModelEditor, and `makeApi` wire layer intact.
vi.mock('@/components/chat/ModelCombobox', () => ({
  ModelCombobox: ({
    models,
    value,
    onChange,
    id,
    'aria-label': ariaLabel,
  }: {
    models: ModelInfo[]
    value: string | null | undefined
    onChange: (id: string | null) => void
    id?: string
    'aria-label'?: string
  }) =>
    h(
      'select',
      {
        id,
        'aria-label': ariaLabel,
        value: value ?? '',
        onChange: (e: React.ChangeEvent<HTMLSelectElement>) => onChange(e.target.value || null),
      },
      h('option', { value: '' }, 'Pick a model'),
      ...models.map((m) => h('option', { key: m.id, value: m.id }, m.name)),
    ),
}))

vi.mock('@/components/ui/select', () => ({
  Select: ({ value, onValueChange, children }: { value: string; onValueChange: (v: string) => void; children: React.ReactNode }) =>
    h(
      'select',
      {
        'data-slot': 'wire-select',
        value,
        onChange: (e: React.ChangeEvent<HTMLSelectElement>) => onValueChange(e.target.value),
      },
      children,
    ),
  SelectTrigger: () => null,
  SelectValue: () => null,
  SelectContent: ({ children }: { children: React.ReactNode }) => h(React.Fragment, null, children),
  SelectItem: ({ value, children }: { value: string; children: React.ReactNode }) => h('option', { value }, children),
}))

const MODELS: ModelInfo[] = [
  { id: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-sonnet-5-5', name: 'Claude Sonnet 5.5', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'openai/gpt-5', name: 'GPT-5', provider: 'openai', context: 256_000, reasoning: true, image: true, efforts: ['medium', 'high'], budget_min: null, budget_max: null, local: false },
]

const HARNESSES: EntryInfo[] = [
  { name: 'codex-acp', command: 'codex', args: [], description: 'Codex ACP', status: 'ok', auth_methods: [], reports: { permission: true, session_load: true, turn_end: true } },
]

function makeOpsFile(): AgentFile {
  return {
    name: 'ops',
    title: 'Operations',
    reports_to: 'theuth',
    model: 'anthropic/claude-opus-4-8',
    effort: 'high',
    tools: 'destructive',
    mcp: null,
    budget: { type: 'none' },
    capabilities: 'Ops work.',
    paused: false,
    proposed_by: null,
    runs_in: 'any',
    isolated_memory: false,
    limits: null,
    memory: 'log',
    memory_effort: null,
    memory_model: null,
    profile: null,
    streams: 1,
    suggestions: false,
    subagents_exceed_parent: false,
    fallback: [{ model: 'anthropic/claude-sonnet-5-5', harness: null }],
    tail_high_bytes: null,
    tail_high_share: null,
    tail_low_bytes: null,
    tail_low_share: null,
    tail_mode: null,
    view_bytes: null,
    body: 'Operations charter.',
  }
}

let root: Root | undefined
let qc: QueryClient | undefined
let host: HTMLDivElement | undefined

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  qc = undefined
  host?.remove()
  host = undefined
})

const click = (el: HTMLElement) => act(async () => el.click())
const changeSelect = (sel: HTMLSelectElement, value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value')!.set!.call(sel, value)
    sel.dispatchEvent(new Event('change', { bubbles: true }))
  })

test('Save sends agent_put over makeApi with edited fallback pairs on the wire', async () => {
  const calls: { method: string; params: unknown[] }[] = []
  let stored = makeOpsFile()
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      calls.push({ method, params })
      switch (method) {
        case 'agent_get':
          return stored as T
        case 'agents_list':
          return [{ file: stored, status: 'idle', desk: null, error: null, held_wakes: 0, isolated_memory: false, open_tasks: 0, spent_month: 0, suspended: false } satisfies AgentSummary] as T
        case 'agent_put': {
          stored = { ...stored, ...(params[0] as Partial<AgentFile>) }
          return null as T
        }
        case 'list_models':
          return MODELS as T
        case 'list_acp':
          return HARNESSES as T
        case 'list_mcp':
        case 'tasks_list':
        case 'list_sessions':
        case 'sandboxes_list':
        case 'engine_agents_list':
          return [] as T
        default:
          return [] as T
      }
    },
  }
  useConnection.setState({ api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })

  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const router = createRouter({
    routeTree: createRootRoute({ component: () => h(AgentDetail, { name: 'ops', tab: 'runtime' }) }),
    history: createMemoryHistory(),
  })
  await act(async () => root!.render(h(QueryClientProvider, { client: qc! }, h(TooltipProvider, null, h(SidebarProvider, null, h(RouterProvider, { router }))))))

  await vi.waitFor(() => expect(host!.querySelector('ol[aria-label="Fallback models"]')).toBeTruthy())

  // Add a second fallback entry, set harness to codex-acp and model to openai/gpt-5, then move it to position 1.
  const addBtn = [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => /add fallback/i.test(b.textContent ?? ''))!
  await click(addBtn)

  const listEl = host.querySelector('ol[aria-label="Fallback models"]')!
  const harnessSelects = listEl.querySelectorAll<HTMLSelectElement>('select[data-slot="wire-select"]')
  await changeSelect(harnessSelects[1]!, 'codex-acp')
  const model2 = host.querySelector<HTMLSelectElement>('select[aria-label="Fallback 2 model"]')!
  await changeSelect(model2, 'openai/gpt-5')

  const up2 = host.querySelector<HTMLButtonElement>('button[aria-label="Move fallback 2 up"]')!
  await click(up2)

  const saveBtn = [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Save changes')!
  expect(saveBtn.disabled).toBe(false)
  await click(saveBtn)

  await vi.waitFor(() => expect(calls.filter((c) => c.method === 'agent_put')).toHaveLength(1))
  const putCall = calls.find((c) => c.method === 'agent_put')!
  const wirePayload = JSON.parse(JSON.stringify(putCall.params[0])) as { name: string; fallback: unknown }
  expect(wirePayload.name).toBe('ops')
  expect(wirePayload.fallback).toEqual([
    { harness: 'codex-acp', model: 'openai/gpt-5' },
    { harness: null, model: 'anthropic/claude-sonnet-5-5' },
  ])
})
