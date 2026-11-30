import { expect, test } from 'vitest'
import type { PageState, SearchGroup } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { SearchCategory } from '@/rpc/bindings/method.rpc_2dcompose.input'
import {
  CATEGORIES,
  DEFAULT_LIMITS,
  activeCategories,
  createSearchState,
  indexing,
  openSearch,
  patch,
  useSearchState,
} from './search'

const group = (category: SearchCategory, state: PageState): SearchGroup =>
  ({ category, page: { state, hits: [], has_more: false, coverage: 'complete', notices: [] } }) as SearchGroup

test('indexing: only selected, still-building groups at the base limit are re-asked', () => {
  const groups = [
    group('sessions', 'ready'),
    group('artifacts', 'indexing'),
    group('knowledge', 'error'),
    group('knowledge_history', 'indexing'),
  ]
  const all: SearchCategory[] = ['sessions', 'artifacts', 'knowledge', 'knowledge_history']
  // Ready and failed groups are never re-matched; unavailable stops too.
  expect(indexing(all, groups, DEFAULT_LIMITS)).toEqual(['artifacts', 'knowledge_history'])
  expect(indexing(all, [group('artifacts', 'unavailable')], DEFAULT_LIMITS)).toEqual([])
  // A deselected category is not polled even if its old group still sits in the page.
  expect(indexing(['sessions', 'knowledge_history'], groups, DEFAULT_LIMITS)).toEqual(['knowledge_history'])
  // A category with its own Show more page polls that page, not the base.
  expect(indexing(all, groups, { ...DEFAULT_LIMITS, artifacts: 30 })).toEqual(['knowledge_history'])
  // Before the first answer there is nothing to poll.
  expect(indexing(all, undefined, DEFAULT_LIMITS)).toEqual([])
})

test('patch: a poll answer replaces exactly the groups it re-asked', () => {
  const old = [group('sessions', 'ready'), group('artifacts', 'indexing'), group('knowledge_history', 'indexing')]
  const fresh = [group('artifacts', 'ready'), group('knowledge', 'ready')]
  const out = patch(old, fresh)
  expect(out.map((g) => [g.category, g.page.state])).toEqual([
    ['sessions', 'ready'],
    ['artifacts', 'ready'],
    ['knowledge_history', 'indexing'],
  ])
  // Untouched groups keep identity (structural sharing, no spurious re-render); a reply for a category the page
  // no longer holds is dropped rather than appended.
  expect(out[0]).toBe(old[0])
  expect(out.some((g) => g.category === 'knowledge')).toBe(false)
})

test('search store retains query, categories, results, selection and scroll across empty opens and resets on clearQuery', () => {
  const store = createSearchState()
  const g = [group('sessions', 'ready'), group('notes', 'ready')]

  store.getState().setQuery('quarterly')
  store.getState().setDebouncedQuery('quarterly')
  store.getState().setCategories(['sessions', 'notes'])
  store.getState().setDebouncedCategories(['sessions', 'notes'])
  store.getState().setGroups(g, 12345, 'quarterly', ['sessions', 'notes'])
  store.getState().setSelected('sessions:s1:title')
  store.getState().setScroll(180)

  // Plain openSearch({}) retains all current search state.
  store.getState().applyRequest({})
  expect(store.getState().query).toBe('quarterly')
  expect(store.getState().debouncedQuery).toBe('quarterly')
  expect(activeCategories(store.getState())).toEqual(['sessions', 'notes'])
  expect(store.getState().debouncedCategories).toEqual(['sessions', 'notes'])
  expect(store.getState().groups).toEqual(g)
  expect(store.getState().selected).toBe('sessions:s1:title')
  expect(store.getState().scroll).toBe(180)

  // clearQuery clears query, results, selection and scroll while keeping selected categories.
  store.getState().clearQuery()
  expect(store.getState().query).toBe('')
  expect(store.getState().debouncedQuery).toBe('')
  expect(store.getState().groups).toEqual([])
  expect(store.getState().selected).toBe('')
  expect(store.getState().scroll).toBe(0)
  expect(store.getState().categories).toEqual(['sessions', 'notes'])
})

test('openSearch overrides query and categories while plain openSearch retains state', () => {
  const st = useSearchState
  st.getState().clearQuery()
  st.getState().setCategories(['notes', 'meetings'])
  st.getState().setDebouncedCategories(['notes', 'meetings'])

  openSearch({ query: 'roadmap' })
  expect(st.getState().query).toBe('roadmap')
  expect(st.getState().debouncedQuery).toBe('roadmap')
  expect(activeCategories(st.getState())).toEqual(['notes', 'meetings'])

  // Category override (`/sessions`) overrides active categories without clobbering remembered categories.
  openSearch({ categories: ['sessions'] })
  expect(activeCategories(st.getState())).toEqual(['sessions'])
  expect(st.getState().debouncedCategories).toEqual(['sessions'])
  expect(st.getState().categories).toEqual(['notes', 'meetings'])
  expect(st.getState().query).toBe('roadmap')

  // Plain openSearch() keeps the retained state.
  openSearch()
  expect(st.getState().query).toBe('roadmap')
  expect(activeCategories(st.getState())).toEqual(['sessions'])

  // Explicit query override clears one-off category override back to remembered categories.
  openSearch({ query: 'design doc' })
  expect(st.getState().query).toBe('design doc')
  expect(st.getState().debouncedQuery).toBe('design doc')
  expect(activeCategories(st.getState())).toEqual(['notes', 'meetings'])
  expect(st.getState().debouncedCategories).toEqual(['notes', 'meetings'])

  // Cleanup shared store for subsequent tests.
  st.getState().clearQuery()
  st.getState().setCategories([...CATEGORIES])
  st.getState().setDebouncedCategories([...CATEGORIES])
})

test('applyRequest({ restore: true }) restores the saved activation view', () => {
  const store = createSearchState()
  const savedGroups = [group('notes', 'ready')]
  store.getState().leave(
    {
      query: 'architecture',
      categories: ['notes'],
      limits: { ...DEFAULT_LIMITS, notes: 30 },
      groups: savedGroups,
      at: 999,
      selected: 'notes:n1:b1',
      scroll: 240,
    },
    { query: 'architecture', destination: { category: 'notes', id: 'n1', block: 'b1' } },
  )

  // Even if state drifted, restore puts back the saved activation view and bumps restoreGeneration.
  const prevGen = store.getState().restoreGeneration
  store.getState().setQuery('other')
  store.getState().applyRequest({ restore: true })
  expect(store.getState().query).toBe('architecture')
  expect(store.getState().debouncedQuery).toBe('architecture')
  expect(activeCategories(store.getState())).toEqual(['notes'])
  expect(store.getState().limits.notes).toBe(30)
  expect(store.getState().groups).toEqual(savedGroups)
  expect(store.getState().selected).toBe('notes:n1:b1')
  expect(store.getState().scroll).toBe(240)
  expect(store.getState().restoreGeneration).toBe(prevGen + 1)
})
