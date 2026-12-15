import '@/components/settings/test-dom'
import { act, createElement as h, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { EntryInfo, ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { FallbackModel } from '@/rpc/bindings/method.roster.input'
import { FallbackModelEditor, fallbackError } from './FallbackModelEditor'

// Stub ModelCombobox into a simple native select in component tests so option selection is direct in happy-dom/jsdom.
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
  }) => {
    const known = models.some((m) => m.id === value)
    return h(
      'select',
      {
        id,
        'aria-label': ariaLabel,
        value: value ?? '',
        onChange: (e: React.ChangeEvent<HTMLSelectElement>) => onChange(e.target.value || null),
      },
      h('option', { value: '' }, 'Pick a model'),
      ...models.map((m) => h('option', { key: m.id, value: m.id }, m.name)),
      value && !known ? h('option', { value }, value) : null,
    )
  },
}))

// Stub Radix Select into a native select for clean value assertions and change events in unit tests.
vi.mock('@/components/ui/select', () => ({
  Select: ({ value, onValueChange, children }: { value: string; onValueChange: (v: string) => void; children: React.ReactNode }) =>
    h(
      'select',
      {
        'data-slot': 'harness-select',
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

import React from 'react'

const MODELS: ModelInfo[] = [
  { id: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-sonnet-5-5', name: 'Claude Sonnet 5.5', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'openai/gpt-5', name: 'GPT-5', provider: 'openai', context: 256_000, reasoning: true, image: true, efforts: ['medium', 'high'], budget_min: null, budget_max: null, local: false },
]

const REPORTS = { permission: true, session_load: true, turn_end: true }
const HARNESSES: EntryInfo[] = [
  { name: 'codex-cli', command: 'codex', args: [], description: 'Codex harness', status: 'ok', auth_methods: [], reports: REPORTS },
  { name: 'pi-acp', command: 'pi', args: [], description: 'Pi harness', status: 'ok', auth_methods: [], reports: REPORTS },
]

let root: Root | undefined
let host: HTMLDivElement | undefined

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  host?.remove()
  host = undefined
})

async function renderEditor(initial: FallbackModel[], harnesses: EntryInfo[] = HARNESSES) {
  let latest: FallbackModel[] = initial
  function Harness() {
    const [list, setList] = useState<FallbackModel[]>(initial)
    return h(FallbackModelEditor, {
      value: list,
      models: MODELS,
      harnesses,
      onChange: (next) => {
        latest = next
        setList(next)
      },
    })
  }
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(h(Harness)))
  return { host, getLatest: () => latest }
}

const click = (el: HTMLElement) => act(async () => el.click())
const changeSelect = (sel: HTMLSelectElement, value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value')!.set!.call(sel, value)
    sel.dispatchEvent(new Event('change', { bubbles: true }))
  })

test('empty list renders a one-line explanation of fallback and no pair rows', async () => {
  const { host } = await renderEditor([])
  expect(host.textContent).toMatch(/usage limit/i)
  expect(host.querySelectorAll('ol[aria-label="Fallback models"] li')).toHaveLength(0)
})

test('renders pairs in order and populates harnesses from engine list without hard-coding agy/omp', async () => {
  const initial: FallbackModel[] = [
    { harness: 'codex-cli', model: 'anthropic/claude-sonnet-5-5' },
    { model: 'openai/gpt-5' },
  ]
  const { host } = await renderEditor(initial)
  const items = host.querySelectorAll('ol[aria-label="Fallback models"] li')
  expect(items).toHaveLength(2)

  const harnessSelects = [...host.querySelectorAll<HTMLSelectElement>('select[data-slot="harness-select"]')]
  expect(harnessSelects).toHaveLength(2)
  const options = [...harnessSelects[0]!.options].map((o) => o.textContent)
  expect(options).toContain('Native')
  expect(options).toContain('codex-cli')
  expect(options).toContain('pi-acp')
  expect(options).not.toContain('agy')
  expect(options).not.toContain('omp')

  expect(harnessSelects[0]!.value).toBe('codex-cli')
  expect(harnessSelects[1]!.value).toBe('__native__')

  const m1 = host.querySelector<HTMLSelectElement>('select[aria-label="Fallback 1 model"]')!
  const m2 = host.querySelector<HTMLSelectElement>('select[aria-label="Fallback 2 model"]')!
  expect(m1.value).toBe('anthropic/claude-sonnet-5-5')
  expect(m2.value).toBe('openai/gpt-5')
})

test('add, edit harness/model, reorder up/down, and remove update the fallback list in order', async () => {
  const { host, getLatest } = await renderEditor([{ model: 'anthropic/claude-sonnet-5-5' }])

  // Add a second pair.
  const addBtn = [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => /add fallback/i.test(b.textContent ?? ''))!
  expect(addBtn).toBeTruthy()
  await click(addBtn)
  expect(host.querySelectorAll('ol[aria-label="Fallback models"] li')).toHaveLength(2)
  expect(fallbackError(getLatest())).toBeTruthy()

  // Pick harness + model for row 2.
  const harnesses = host.querySelectorAll<HTMLSelectElement>('select[data-slot="harness-select"]')
  await changeSelect(harnesses[1]!, 'pi-acp')
  const model2 = host.querySelector<HTMLSelectElement>('select[aria-label="Fallback 2 model"]')!
  await changeSelect(model2, 'openai/gpt-5')
  expect(getLatest()).toEqual([
    { model: 'anthropic/claude-sonnet-5-5' },
    { harness: 'pi-acp', model: 'openai/gpt-5' },
  ])
  expect(fallbackError(getLatest())).toBeNull()

  // Move row 2 up so it becomes row 1.
  const up2 = host.querySelector<HTMLButtonElement>('button[aria-label="Move fallback 2 up"]')!
  await click(up2)
  expect(getLatest()).toEqual([
    { harness: 'pi-acp', model: 'openai/gpt-5' },
    { model: 'anthropic/claude-sonnet-5-5' },
  ])

  // Move row 1 down so order reverts.
  const down1 = host.querySelector<HTMLButtonElement>('button[aria-label="Move fallback 1 down"]')!
  await click(down1)
  expect(getLatest()).toEqual([
    { model: 'anthropic/claude-sonnet-5-5' },
    { harness: 'pi-acp', model: 'openai/gpt-5' },
  ])

  // Remove row 1.
  const remove1 = host.querySelector<HTMLButtonElement>('button[aria-label="Remove fallback 1"]')!
  await click(remove1)
  expect(getLatest()).toEqual([{ harness: 'pi-acp', model: 'openai/gpt-5' }])
})
