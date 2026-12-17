import { describe, expect, test, vi } from 'vitest'

const storage = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (k: string) => storage.get(k) ?? null,
  setItem: (k: string, v: string) => {
    storage.set(k, v)
  },
})

import {
  COMPOSER_COLLAPSED_KEY,
  DEFAULT_CUE_MODE,
  DEFAULT_CUE_VOLUME_DB,
  MAX_CUE_VOLUME_DB,
  MIN_CUE_VOLUME_DB,
  clampCueVolumeDb,
  parseComposerCollapsed,
  parseCueMode,
  useTalkSettings,
} from './talk-settings'

describe('talk-settings', () => {
  test('parseCueMode defaults to full and migrates legacy boolean switch values', () => {
    expect(parseCueMode(null)).toBe('full')
    expect(parseCueMode(undefined)).toBe('full')
    expect(parseCueMode('true')).toBe('full')
    expect(parseCueMode('false')).toBe('off')
    expect(parseCueMode('off')).toBe('off')
    expect(parseCueMode('minimal')).toBe('minimal')
    expect(parseCueMode('full')).toBe('full')
    expect(parseCueMode('garbage')).toBe('full')
  })

  test('clampCueVolumeDb bounds to [-12, +6] integer dB and defaults invalid inputs to 0', () => {
    expect(clampCueVolumeDb(null)).toBe(DEFAULT_CUE_VOLUME_DB)
    expect(clampCueVolumeDb('')).toBe(DEFAULT_CUE_VOLUME_DB)
    expect(clampCueVolumeDb('abc')).toBe(DEFAULT_CUE_VOLUME_DB)
    expect(clampCueVolumeDb(-30)).toBe(MIN_CUE_VOLUME_DB)
    expect(clampCueVolumeDb(20)).toBe(MAX_CUE_VOLUME_DB)
    expect(clampCueVolumeDb('-3')).toBe(-3)
    expect(clampCueVolumeDb(2.6)).toBe(3)
  })

  test('useTalkSettings persists cueMode and cueVolumeDb', () => {
    expect(useTalkSettings.getState().cueMode).toBe(DEFAULT_CUE_MODE)
    expect(useTalkSettings.getState().cueVolumeDb).toBe(DEFAULT_CUE_VOLUME_DB)

    useTalkSettings.getState().setCueMode('minimal')
    expect(useTalkSettings.getState().cueMode).toBe('minimal')
    expect(storage.get('talk-cue')).toBe('minimal')

    useTalkSettings.getState().setCueVolumeDb(-5)
    expect(useTalkSettings.getState().cueVolumeDb).toBe(-5)
    expect(storage.get('talk-cue-volume')).toBe('-5')

    useTalkSettings.getState().setCueVolumeDb(99)
    expect(useTalkSettings.getState().cueVolumeDb).toBe(MAX_CUE_VOLUME_DB)
    expect(storage.get('talk-cue-volume')).toBe('6')

    useTalkSettings.getState().setCueMode('full')
    useTalkSettings.getState().setCueVolumeDb(0)
  })

  test('parseComposerCollapsed defaults to false and only accepts literal true', () => {
    expect(parseComposerCollapsed(null)).toBe(false)
    expect(parseComposerCollapsed(undefined)).toBe(false)
    expect(parseComposerCollapsed('')).toBe(false)
    expect(parseComposerCollapsed('false')).toBe(false)
    expect(parseComposerCollapsed('1')).toBe(false)
    expect(parseComposerCollapsed('true')).toBe(true)
  })

  test('useTalkSettings persists composerCollapsed via setComposerCollapsed and toggleComposerCollapsed', () => {
    expect(useTalkSettings.getState().composerCollapsed).toBe(false)

    useTalkSettings.getState().setComposerCollapsed(true)
    expect(useTalkSettings.getState().composerCollapsed).toBe(true)
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('true')

    useTalkSettings.getState().toggleComposerCollapsed()
    expect(useTalkSettings.getState().composerCollapsed).toBe(false)
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('false')

    useTalkSettings.getState().toggleComposerCollapsed()
    expect(useTalkSettings.getState().composerCollapsed).toBe(true)
    expect(storage.get(COMPOSER_COLLAPSED_KEY)).toBe('true')

    useTalkSettings.getState().setComposerCollapsed(false)
  })
})
