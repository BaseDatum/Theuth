import '../components/settings/test-dom'
import { readFileSync } from 'node:fs'
import { afterEach, expect, test, vi } from 'vitest'
import { TRANSCRIPT_MAX_WIDTH, TRANSCRIPT_WIDE_MAX_WIDTH, useTranscriptWidth } from './transcript-width'

afterEach(() => {
  localStorage.clear()
  useTranscriptWidth.setState({ wide: false })
  vi.restoreAllMocks()
})

test('defaults to false, exports width constants, and persists setWide/toggle under ui.transcript-wide', () => {
  expect(TRANSCRIPT_MAX_WIDTH).toBe(768)
  expect(TRANSCRIPT_WIDE_MAX_WIDTH).toBe(1229)
  expect(useTranscriptWidth.getState().wide).toBe(false)

  useTranscriptWidth.getState().setWide(true)
  expect(useTranscriptWidth.getState().wide).toBe(true)
  expect(localStorage.getItem('ui.transcript-wide')).toBe('true')

  useTranscriptWidth.getState().toggle()
  expect(useTranscriptWidth.getState().wide).toBe(false)
  expect(localStorage.getItem('ui.transcript-wide')).toBe('false')

  useTranscriptWidth.getState().toggle()
  expect(useTranscriptWidth.getState().wide).toBe(true)
  expect(localStorage.getItem('ui.transcript-wide')).toBe('true')
})

test('hydrates persisted preference from localStorage on load and tolerates write errors', async () => {
  localStorage.setItem('ui.transcript-wide', 'true')
  vi.resetModules()
  const mod = await import('./transcript-width')
  expect(mod.useTranscriptWidth.getState().wide).toBe(true)

  vi.spyOn(localStorage, 'setItem').mockImplementation(() => {
    throw new Error('QuotaExceededError')
  })
  expect(() => mod.useTranscriptWidth.getState().setWide(false)).not.toThrow()
  expect(mod.useTranscriptWidth.getState().wide).toBe(false)
})

test('syncs wide state from cross-window storage events and ignores unrelated keys', () => {
  expect(useTranscriptWidth.getState().wide).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'other.key', newValue: 'true' }))
  expect(useTranscriptWidth.getState().wide).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: 'true' }))
  expect(useTranscriptWidth.getState().wide).toBe(true)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: 'false' }))
  expect(useTranscriptWidth.getState().wide).toBe(false)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: 'true' }))
  expect(useTranscriptWidth.getState().wide).toBe(true)

  window.dispatchEvent(new window.StorageEvent('storage', { key: 'ui.transcript-wide', newValue: null }))
  expect(useTranscriptWidth.getState().wide).toBe(false)
})

test('Transcript emits wide column class while Composer keeps its 768 px cap', () => {
  const transcript = readFileSync(new URL('../components/chat/Transcript.tsx', import.meta.url), 'utf8')
  const composer = readFileSync(new URL('../components/chat/Composer.tsx', import.meta.url), 'utf8')
  expect(transcript).toContain('md:max-w-[1229px]')
  expect(transcript).toContain('md:max-w-[768px]')
  expect(composer).toContain('max-w-[768px]')
  expect(composer).not.toContain('1229')
})
