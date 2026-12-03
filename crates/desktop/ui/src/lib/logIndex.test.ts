import { expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import {
  LOG_DEFAULTS,
  LOG_RANGES,
  type LogConfig,
  type LogIndexStatus,
  logIndexDelete,
  logIndexRebuild,
  logIndexStateLabel,
  logIndexStatus,
  logSettingsGet,
  logSettingsSet,
  stripLogHits,
} from './logIndex'

const STATUS: LogIndexStatus = {
  state: 'ready',
  percent: 100,
  rows: 12_345,
  sessions: 42,
  bytes: 1_048_576,
  last_optimize: '2026-12-03T06:00:00Z',
  error: null,
  path: '/tmp/log.sqlite',
}

test('235 §D: logIndex RPC helpers forward to the five log_* RPC methods', async () => {
  const api = {
    log_settings_get: vi.fn(async () => ({ ...LOG_DEFAULTS })),
    log_settings_set: vi.fn(async (cfg: LogConfig) => cfg),
    log_index_status: vi.fn(async () => STATUS),
    log_index_rebuild: vi.fn(async () => ({ ...STATUS, state: 'rebuilding' as const, percent: 0 })),
    log_index_delete: vi.fn(async () => ({ ...STATUS, state: 'off' as const, rows: 0, sessions: 0, bytes: 0 })),
  } as unknown as Api

  expect(await logSettingsGet(api)).toEqual(LOG_DEFAULTS)
  const next: LogConfig = { ...LOG_DEFAULTS, marker_turns: 16, trigram: false }
  expect(await logSettingsSet(api, next)).toEqual(next)
  expect(api.log_settings_set).toHaveBeenCalledWith(next)
  expect(await logIndexStatus(api)).toEqual(STATUS)
  expect((await logIndexRebuild(api)).state).toBe('rebuilding')
  expect((await logIndexDelete(api)).state).toBe('off')
})

test('235 §8: LOG_DEFAULTS values sit inside LOG_RANGES', () => {
  for (const [k, [min, max]] of Object.entries(LOG_RANGES) as [keyof typeof LOG_RANGES, readonly [number, number]][]) {
    expect(LOG_DEFAULTS[k], k).toBeGreaterThanOrEqual(min)
    expect(LOG_DEFAULTS[k], k).toBeLessThanOrEqual(max)
  }
})

test('logIndexStateLabel formats every LogIndexState', () => {
  expect(logIndexStateLabel({ state: 'off', percent: 0 })).toBe('Off')
  expect(logIndexStateLabel({ state: 'building', percent: 37 })).toBe('Building (37 %)')
  expect(logIndexStateLabel({ state: 'rebuilding', percent: 80 })).toBe('Rebuilding (80 %)')
  expect(logIndexStateLabel({ state: 'ready', percent: 100 })).toBe('Ready')
  expect(logIndexStateLabel({ state: 'error', percent: 0 })).toBe('Error')
})

test('stripLogHits removes <log_hits> blocks while keeping marker text intact', () => {
  const raw = '<log seq="1-10" turns="4">tools: read_file×3</log>\n<log_hits>hit 1\nhit 2</log_hits>'
  expect(stripLogHits(raw)).toBe('<log seq="1-10" turns="4">tools: read_file×3</log>')
  expect(stripLogHits('plain marker')).toBe('plain marker')
})
