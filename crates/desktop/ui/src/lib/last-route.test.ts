import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { forgetLastRoute, hasLastRoute, isRestorableRoute, loadLastRoute, saveLastRoute } from './last-route'

const store = new Map<string, string>()

beforeEach(() => {
  store.clear()
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
    clear: () => store.clear(),
  })
})

afterEach(() => {
  vi.unstubAllGlobals()
})

test('isRestorableRoute allows workspace routes and rejects root, pairing, aux windows and guest shares', () => {
  expect(isRestorableRoute('/c/sess-1')).toBe(true)
  expect(isRestorableRoute('/new')).toBe(true)
  expect(isRestorableRoute('/attention')).toBe(true)
  expect(isRestorableRoute('/tasks')).toBe(true)
  expect(isRestorableRoute('/')).toBe(false)
  expect(isRestorableRoute('/link')).toBe(false)
  expect(isRestorableRoute('/link/pair')).toBe(false)
  expect(isRestorableRoute('/island')).toBe(false)
  expect(isRestorableRoute('/overlay')).toBe(false)
  expect(isRestorableRoute('/d')).toBe(false)
  expect(isRestorableRoute('/d/share-123')).toBe(false)
  expect(isRestorableRoute('c/sess-1')).toBe(false)
})

test('saveLastRoute / loadLastRoute persist per engine, preserve search params, and forgetLastRoute clears one engine', () => {
  expect(loadLastRoute('mesh-1')).toBeNull()
  expect(hasLastRoute('mesh-1')).toBe(false)

  saveLastRoute('mesh-1', '/c/abc', '/c/abc?cell=2')
  saveLastRoute('local', '/tasks', '/tasks?project=work')
  expect(loadLastRoute('mesh-1')).toBe('/c/abc?cell=2')
  expect(hasLastRoute('mesh-1')).toBe(true)
  expect(loadLastRoute('local')).toBe('/tasks?project=work')

  // Non-restorable routes do not overwrite a valid saved route.
  saveLastRoute('mesh-1', '/link', '/link#secret')
  saveLastRoute('mesh-1', '/', '/')
  expect(loadLastRoute('mesh-1')).toBe('/c/abc?cell=2')

  forgetLastRoute('mesh-1')
  expect(loadLastRoute('mesh-1')).toBeNull()
  expect(hasLastRoute('mesh-1')).toBe(false)
  expect(loadLastRoute('local')).toBe('/tasks?project=work')
})
