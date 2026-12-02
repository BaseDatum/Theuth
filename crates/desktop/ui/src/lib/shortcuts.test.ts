import { afterEach, beforeEach, expect, test } from 'vitest'
import { label } from './chord'
import { DEFS, SHORTCUTS_SCHEMA_VERSION, SHORTCUTS_VERSION_KEY, fallback, loadShortcuts, migrateShortcuts } from './shortcuts'

function makeStorage(initial: Record<string, string> = {}) {
  const data = new Map<string, string>(Object.entries(initial))
  return {
    data,
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => {
      data.set(k, String(v))
    },
  }
}

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')

function setPlatform(mac: boolean) {
  Object.defineProperty(navigator, 'platform', { configurable: true, value: mac ? 'MacIntel' : 'Linux x86_64' })
  Object.defineProperty(navigator, 'userAgent', { configurable: true, value: mac ? 'Macintosh' : 'X11; Linux x86_64' })
}

beforeEach(() => {
  setPlatform(true)
})

afterEach(() => {
  if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
  if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
})

test('dictate defaults to Mod+D (Super+D / ⌘D on Apple, Control+D / Ctrl+D elsewhere)', () => {
  expect(DEFS.dictate.chord).toBe('Mod+D')
  expect(DEFS.dictate.scope).toBe('window')
  expect(DEFS.dictate.inEditable).toBe(true)

  setPlatform(true)
  expect(fallback('dictate')).toBe('Super+D')
  expect(label(fallback('dictate'))).toBe('⌘D')

  setPlatform(false)
  expect(fallback('dictate')).toBe('Control+D')
  expect(label(fallback('dictate'))).toBe('Ctrl+D')
})

test('migration: stored legacy Control+D moves to ⌘D (Super+D) while keeping other shortcuts', () => {
  const storage = makeStorage({
    shortcuts: JSON.stringify({ dictate: 'Control+D', search: 'Alt+K' }),
  })
  const chords = loadShortcuts(storage)
  expect(chords.dictate).toBe('Super+D')
  expect(label(chords.dictate)).toBe('⌘D')
  expect(chords.search).toBe('Alt+K')
  expect(JSON.parse(storage.getItem('shortcuts')!)).toEqual({ search: 'Alt+K' })
  expect(storage.getItem(SHORTCUTS_VERSION_KEY)).toBe(String(SHORTCUTS_SCHEMA_VERSION))
})

test('migration: custom dictate chord is kept untouched', () => {
  const storage = makeStorage({
    shortcuts: JSON.stringify({ dictate: 'Alt+D' }),
  })
  const chords = loadShortcuts(storage)
  expect(chords.dictate).toBe('Alt+D')
  expect(JSON.parse(storage.getItem('shortcuts')!)).toEqual({ dictate: 'Alt+D' })
  expect(storage.getItem(SHORTCUTS_VERSION_KEY)).toBe(String(SHORTCUTS_SCHEMA_VERSION))
})

test('migration: missing value uses the new ⌘D default', () => {
  const empty = makeStorage()
  expect(loadShortcuts(empty).dictate).toBe('Super+D')
  expect(empty.getItem(SHORTCUTS_VERSION_KEY)).toBe(String(SHORTCUTS_SCHEMA_VERSION))

  const partial = makeStorage({ shortcuts: JSON.stringify({ search: 'Alt+K' }) })
  expect(loadShortcuts(partial).dictate).toBe('Super+D')
  expect(partial.getItem(SHORTCUTS_VERSION_KEY)).toBe(String(SHORTCUTS_SCHEMA_VERSION))
})

test('migration is idempotent and preserves a deliberate rebind back to Control+D after v1', () => {
  const storage = makeStorage({
    shortcuts: JSON.stringify({ dictate: 'Control+D' }),
  })
  expect(migrateShortcuts(storage)).toBe(true)
  expect(loadShortcuts(storage).dictate).toBe('Super+D')

  // Second run is a no-op.
  expect(migrateShortcuts(storage)).toBe(false)

  // User explicitly rebinds dictate back to Control+D after migration has already run: preserved.
  storage.setItem('shortcuts', JSON.stringify({ dictate: 'Control+D' }))
  expect(migrateShortcuts(storage)).toBe(false)
  expect(loadShortcuts(storage).dictate).toBe('Control+D')
})
