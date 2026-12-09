import '../components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { MEMORY_CAP, parseSidebarMemory, toggleIn } from './sidebar-memory'

const KEY = 'ui.sidebar-memory'

/** A fresh module reads what is in storage now, as a relaunch does. */
async function relaunch() {
  vi.resetModules()
  return (await import('./sidebar-memory')).useSidebarMemory
}

beforeEach(() => {
  localStorage.clear()
  vi.useFakeTimers()
})
afterEach(() => {
  vi.useRealTimers()
})

test('folds, Archived, expanded trees and the scroll offset survive a relaunch', async () => {
  const a = await relaunch()
  a.getState().toggleFolded('alpha')
  a.getState().toggleFolded('')
  a.getState().toggleArchived()
  a.getState().toggleBranch('root-1')
  a.getState().setScroll('main', 412.6)
  vi.advanceTimersByTime(400)
  const b = await relaunch()
  expect(b.getState().folded).toEqual(['alpha', ''])
  expect(b.getState().archivedOpen).toBe(true)
  expect(b.getState().branches).toEqual(['root-1'])
  expect(b.getState().scroll).toEqual({ space: 'main', top: 413 })
  b.getState().toggleFolded('alpha')
  b.getState().toggleBranch('root-1')
  const c = await relaunch()
  expect(c.getState().folded).toEqual([''])
  expect(c.getState().branches).toEqual([])
})

test('scrolling updates memory at once but writes to disk only once it settles; flush writes now', async () => {
  const s = await relaunch()
  s.getState().setScroll('main', 10)
  s.getState().setScroll('main', 80)
  expect(s.getState().scroll).toEqual({ space: 'main', top: 80 })
  expect(localStorage.getItem(KEY)).toBeNull()
  s.getState().flush()
  expect(JSON.parse(localStorage.getItem(KEY)!).scroll).toEqual({ space: 'main', top: 80 })
  s.getState().setScroll('main', 90)
  vi.advanceTimersByTime(400)
  expect(JSON.parse(localStorage.getItem(KEY)!).scroll.top).toBe(90)
})

test.each([
  ['malformed JSON', '{nope'],
  ['an array', '[1,2]'],
  ['null', 'null'],
  ['a legacy bare boolean', 'true'],
  ['empty', ''],
])('%s reads as the empty memory', (_, raw) => {
  expect(parseSidebarMemory(raw)).toEqual({ folded: [], archivedOpen: false, branches: [], scroll: null })
})

test('wrong-typed and unknown fields are ignored one by one; valid ones are kept', () => {
  const got = parseSidebarMemory(
    JSON.stringify({
      folded: ['ok', 3, null, 'ok', '__proto__', 'x'.repeat(300), ''],
      archivedOpen: 'yes',
      branches: 'root',
      scroll: { space: 'main', top: -5 },
      selected: ['a'],
      legacy: 1,
    }),
  )
  expect(got).toEqual({ folded: ['ok', ''], archivedOpen: false, branches: [], scroll: null })
  expect(parseSidebarMemory(JSON.stringify({ scroll: { space: 'main', top: 'far' } })).scroll).toBeNull()
  expect(parseSidebarMemory(JSON.stringify({ scroll: { space: 7, top: 3 } })).scroll).toBeNull()
  expect(parseSidebarMemory(JSON.stringify({ archivedOpen: true, scroll: { space: 'w', top: 9 } }))).toMatchObject({ archivedOpen: true, scroll: { space: 'w', top: 9 } })
})

test('sets are capped, oldest dropped first, on write and on read', () => {
  let list: string[] = []
  for (let i = 0; i < MEMORY_CAP + 25; i++) list = toggleIn(list, `p${i}`)
  expect(list).toHaveLength(MEMORY_CAP)
  expect(list[0]).toBe('p25')
  expect(list.at(-1)).toBe(`p${MEMORY_CAP + 24}`)
  expect(toggleIn(['a', 'b'], 'a')).toEqual(['b'])
  const read = parseSidebarMemory(JSON.stringify({ folded: Array.from({ length: MEMORY_CAP + 10 }, (_, i) => `p${i}`) }))
  expect(read.folded).toHaveLength(MEMORY_CAP)
  expect(read.folded[0]).toBe('p10')
})

test('another window changing the stored memory is followed; clearing storage empties it', async () => {
  const s = await relaunch()
  window.dispatchEvent(Object.assign(new Event('storage'), { key: KEY, newValue: JSON.stringify({ folded: ['x'] }) }))
  expect(s.getState().folded).toEqual(['x'])
  window.dispatchEvent(Object.assign(new Event('storage'), { key: null, newValue: null }))
  expect(s.getState().folded).toEqual([])
})
