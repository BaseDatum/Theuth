import { beforeEach, expect, test, vi } from 'vitest'
import type { ConfigOption } from '@/rpc/bindings/method.agent.output'
import {
  HARNESS_OPTIONS_CACHE_KEY,
  getCachedHarnessOptions,
  loadHarnessOptionsCache,
  rememberHarnessOptions,
  sanitizeHarnessPick,
  useHarnessOptionsCache,
} from './harness-options-cache'

const mem = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (k: string) => mem.get(k) ?? null,
  setItem: (k: string, v: string) => void mem.set(k, v),
  clear: () => mem.clear(),
})

const ompOptions: ConfigOption[] = [
  { id: 'mode', name: 'Mode', category: 'mode', current: 'default', options: [{ value: 'default', name: 'Default', description: null }] },
  {
    id: 'model',
    name: 'Model',
    category: 'model',
    current: 'anthropic/claude-opus-4-8',
    options: [
      { value: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', description: null },
      { value: 'openai/gpt-5.4', name: 'GPT-5.4', description: null },
    ],
  },
  {
    id: 'thinking',
    name: 'Thinking',
    category: 'thought_level',
    current: 'high',
    options: [
      { value: 'off', name: 'Off', description: null },
      { value: 'high', name: 'High', description: null },
      { value: 'xhigh', name: 'Extra high', description: null },
    ],
  },
]

beforeEach(() => {
  localStorage.clear()
  useHarnessOptionsCache.setState({ by: {} })
})

test('rememberHarnessOptions persists options under the trimmed harness name and reloads cleanly', () => {
  expect(getCachedHarnessOptions('omp')).toBeNull()
  rememberHarnessOptions('  omp  ', ompOptions)
  expect(getCachedHarnessOptions('omp')).toEqual(ompOptions)
  expect(loadHarnessOptionsCache()).toEqual({ omp: ompOptions })

  // Empty option lists or blank names are ignored and do not wipe an existing entry.
  rememberHarnessOptions('omp', [])
  rememberHarnessOptions('   ', ompOptions)
  expect(getCachedHarnessOptions('omp')).toEqual(ompOptions)

  // Clear one harness or all.
  useHarnessOptionsCache.getState().clear('omp')
  expect(getCachedHarnessOptions('omp')).toBeNull()
  expect(loadHarnessOptionsCache()).toEqual({})
})

test('loadHarnessOptionsCache tolerates corrupt JSON or invalid entries in localStorage', () => {
  localStorage.setItem(HARNESS_OPTIONS_CACHE_KEY, '{not json')
  expect(loadHarnessOptionsCache()).toEqual({})

  localStorage.setItem(HARNESS_OPTIONS_CACHE_KEY, JSON.stringify({ omp: [null, { bad: true }], empty: [] }))
  expect(loadHarnessOptionsCache()).toEqual({})
})

test('sanitizeHarnessPick keeps cached harness model/effort values and drops native or unknown values', () => {
  // No cache -> both dropped so the harness default applies.
  expect(sanitizeHarnessPick('omp', { model: 'openai/gpt-5.4', effort: 'high' })).toEqual({ model: null, effort: null })

  rememberHarnessOptions('omp', ompOptions)
  expect(sanitizeHarnessPick('omp', { model: 'openai/gpt-5.4', effort: 'xhigh' })).toEqual({
    model: 'openai/gpt-5.4',
    effort: 'xhigh',
  })
  // Native catalog model ID not in cached harness options is dropped; valid effort is kept.
  expect(sanitizeHarnessPick('omp', { model: 'google/gemini-2.5-pro', effort: 'high' })).toEqual({
    model: null,
    effort: 'high',
  })
  // Unknown effort is dropped; valid model is kept.
  expect(sanitizeHarnessPick('omp', { model: 'anthropic/claude-opus-4-8', effort: 'max' })).toEqual({
    model: 'anthropic/claude-opus-4-8',
    effort: null,
  })
})
