// Search's shared frontend contract (49 §2, §5, §7): how anything opens the one
// root-mounted dialog, and the transient per-engine state a search-opened
// destination reads to offer Back to results. No corpora live here; results are
// cached per engine by TanStack Query under `queryKeys.search`.

import { type StoreApi, createStore } from 'zustand'
import type { Lens } from '@/lib/lens'
import type { Api } from '@/rpc/bindings/client'
import type { SearchCategory, SearchScope } from '@/rpc/bindings/method.rpc_2dcompose.input'
import type { SearchGroup, SearchResponse } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { scoped } from '@/store/engine-scope'

const MAIN_SPACE_ID = 'main'

/** Scope parameters forwarded to the `search` RPC (233 §8.1). */
export type SearchScopeParams = {
  /** `null` when unscoped (Main or Everywhere); otherwise the sorted Space project labels. */
  projects: string[] | null
  /** Include items with `project IS NULL` (`true` for Main/Everywhere, `false` when scoped to a Space). */
  include_unfiled: boolean
}

export type ResolvedSearchScope = {
  /** Stable cache key covering active Space id, toggle state, and project membership. */
  scopeKey: string
  /** True when results are restricted to a non-Main Space's project set. */
  scoped: boolean
  params: SearchScopeParams
}

/** Resolve search RPC params and cache key for `(lens, everywhere)`. */
export function searchScopeForLens(lens: Lens, everywhere: boolean): ResolvedSearchScope {
  if (lens.id === MAIN_SPACE_ID || lens.projects === null) {
    return {
      scopeKey: MAIN_SPACE_ID,
      scoped: false,
      params: { projects: null, include_unfiled: true },
    }
  }
  if (everywhere) {
    return {
      scopeKey: `${lens.id}:everywhere`,
      scoped: false,
      params: { projects: null, include_unfiled: true },
    }
  }
  const projects = [...lens.projects].sort()
  return {
    scopeKey: `${lens.id}:space:${projects.join('\u001f')}`,
    scoped: true,
    params: { projects, include_unfiled: false },
  }
}

/** React Query key for a Space-scoped `search` call (matches `queryKeys.search` prefix `['search', ...]`). */
export function scopedSearchQueryKey(
  q: string,
  categories: readonly SearchCategory[],
  limit: number,
  gen: number,
  scopeKey: string,
) {
  return ['search', q, categories, limit, gen, scopeKey] as const
}

/** Invoke `api.search`, passing a `SearchScope` when scoped to a non-Main Space. */
export function callScopedSearch(
  api: Pick<Api, 'search'>,
  query: string,
  categories: SearchCategory[] | null,
  limit: number | null,
  scope: SearchScopeParams,
): Promise<SearchResponse> {
  if (scope.projects === null) {
    return api.search(query, categories, limit)
  }
  const wireScope: SearchScope = {
    projects: scope.projects,
    include_unfiled: scope.include_unfiled,
  }
  return api.search(query, categories, limit, wireScope)
}

/** Display and wire order of the categories; also the canonical order of a selection. */
export const CATEGORIES: readonly SearchCategory[] = [
  'sessions',
  'artifacts',
  'knowledge',
  'knowledge_history',
  'notes',
  'meetings',
  'sources',
  'notebooks',
  'terminals',
]

export const CATEGORY_LABEL: Record<SearchCategory, string> = {
  sessions: 'Sessions',
  artifacts: 'Artifacts',
  knowledge: 'Knowledge',
  knowledge_history: 'Knowledge history',
  notes: 'Notes',
  meetings: 'Meetings',
  sources: 'Sources',
  notebooks: 'Notebooks',
  terminals: 'Terminals',
}

/** Per-group page sizes Show more steps through (49 §2.3); the last is the backend cap. */
export const LIMITS = [10, 30, 50] as const
export const MAX_QUERY_CHARS = 1024
/** Debounce delay (ms) after the last category chip toggle before issuing a new search. */
export const CHIP_DEBOUNCE_MS = 600

export type Limits = Record<SearchCategory, number>
export const DEFAULT_LIMITS: Limits = {
  sessions: 10,
  artifacts: 10,
  knowledge: 10,
  knowledge_history: 10,
  notes: 10,
  meetings: 10,
  sources: 10,
  notebooks: 10,
  terminals: 10,
}

/** Dedupe into fixed order, dropping unknown values — the request identity the backend also computes. */
export function canonical(categories: readonly string[]): SearchCategory[] {
  return CATEGORIES.filter((c) => categories.includes(c))
}

/** Whether two canonical category lists contain the exact same categories in order. */
export function sameCategories(a: readonly SearchCategory[], b: readonly SearchCategory[]): boolean {
  return a.length === b.length && a.every((c, i) => c === b[i])
}

/**
 * Selected groups still building at the base limit (49 §4.5): the only ones a poll re-asks, so ready, failed and
 * unavailable groups are never re-matched. A category with its own Show more page polls that page instead.
 */
export function indexing(
  categories: readonly SearchCategory[],
  groups: readonly SearchGroup[] | undefined,
  limits: Limits,
): SearchCategory[] {
  if (!groups) return []
  return categories.filter(
    (c) => limits[c] === LIMITS[0] && groups.find((g) => g.category === c)?.page.state === 'indexing',
  )
}

/** A poll reply replaces the groups it re-asked; every other group keeps the page it already had. */
export function patch(groups: readonly SearchGroup[], fresh: readonly SearchGroup[]): SearchGroup[] {
  return groups.map((g) => fresh.find((f) => f.category === g.category) ?? g)
}

/** Where a result opens: the stable source identity, never a row index. */
export type SearchDestination =
  | { category: 'sessions'; session: string; seq: number | null }
  | { category: 'artifacts'; callId: string }
  | { category: 'knowledge'; id: string }
  | { category: 'knowledge_history'; id: string; commit: string; snapshot: string | null }
  | { category: 'notes'; id: string; block: string }
  | { category: 'meetings'; id: string }
  | { category: 'sources'; id: string; block: string }
  | { category: 'notebooks'; id: string; block: string }
  | { category: 'terminals'; id: string; commandSeq?: number | null; line?: number | null }

/** The search a destination was opened from; the query stays out of the URL. */
export type SearchOrigin = { query: string; destination: SearchDestination }

/** What `openSearch` asks of the dialog. */
export type SearchRequest = {
  /** Prefill and run this query (`/search <query>`). */
  query?: string
  /** One-open selection override (`/sessions`); not remembered. */
  categories?: SearchCategory[]
  /** Back to results: restore the last view instead of starting blank. */
  restore?: boolean
}

/** Everything the dialog showed at activation, so Back to results can put it back. */
export type SearchView = {
  query: string
  categories: SearchCategory[]
  limits: Limits
  /** Displayed groups (base plus any Show more pages), used to reseed the query cache. */
  groups: SearchGroup[]
  /** Fetched-at of `groups`, so the reseeded cache keeps honest staleness. */
  at: number
  /** cmdk value of the active row. */
  selected: string | null
  scroll: number
  /** Scope key `(space, everywhere)` that produced `groups`. */
  scopeKey?: string
  /** Whether Everywhere was toggled when this view was captured. */
  everywhere?: boolean
}

export type SearchState = {
  /** Remembered selection (49 §2.1): any subset, first open all categories. */
  categories: SearchCategory[]
  /** One-off selection override (`/sessions`, restored view); `null` means the remembered set. */
  overrideCategories: SearchCategory[] | null
  /** Whether the Space scope toggle is set to "Everywhere" (default `false` = active Space). */
  everywhere: boolean
  /** Current text in the search input, retained across close/unmount. */
  query: string
  /** Settled trimmed query used for searching (after typing debounce). */
  debouncedQuery: string
  /** Settled categories used for searching (after chip toggle debounce). */
  debouncedCategories: SearchCategory[]
  /** Per-category page limits (Show more). */
  limits: Limits
  /** Last received search groups, retained across close/unmount and shown dimmed while debouncing/fetching. */
  groups: SearchGroup[]
  /** Fetched-at timestamp of `groups`, used to reseed the React Query cache with honest staleness. */
  groupsAt: number
  /** The trimmed query that produced `groups`. */
  groupsQuery: string
  /** The categories that produced `groups`. */
  groupsCategories: SearchCategory[]
  /** The Space/toggle scope key that produced `groups`, preventing stale hits across Space switches. */
  groupsScope: string
  /** Active cmdk row key. */
  selected: string
  /** Last scrollTop of the results list. */
  scroll: number
  view: SearchView | null
  origin: SearchOrigin | null
  /** Bumped per `restore` request so a restore while already open still applies. */
  restoreGeneration: number
  setCategories(categories: readonly SearchCategory[]): void
  setEverywhere(everywhere: boolean): void
  setQuery(query: string): void
  setDebouncedQuery(query: string): void
  setDebouncedCategories(categories: readonly SearchCategory[]): void
  setLimits(limits: Limits | ((prev: Limits) => Limits)): void
  setGroups(
    groups: SearchGroup[],
    at: number,
    query: string,
    categories: readonly SearchCategory[],
    scopeKey?: string,
  ): void
  setSelected(selected: string): void
  setScroll(scroll: number): void
  /** Clear the query and retained results while keeping the user's selected categories. */
  clearQuery(): void
  /** Apply an `openSearch` request: overrides explicit `query`/`categories`, restores `view` on `restore`, or retains current state when empty. */
  applyRequest(request: SearchRequest): void
  /** A result was activated: remember the view and where it went. */
  leave(view: SearchView, origin: SearchOrigin): void
  restored(): void
}

/** Active chip selection: explicit one-off override if present, else the remembered categories. */
export function activeCategories(state: Pick<SearchState, 'categories' | 'overrideCategories'>): SearchCategory[] {
  return state.overrideCategories ?? state.categories
}

export type SearchApi = StoreApi<SearchState>

const EMPTY_RESULTS = {
  limits: { ...DEFAULT_LIMITS },
  groups: [] as SearchGroup[],
  groupsAt: 0,
  groupsQuery: '',
  groupsCategories: [] as SearchCategory[],
  groupsScope: '',
  selected: '',
  scroll: 0,
  view: null as SearchView | null,
  origin: null as SearchOrigin | null,
}

/** One engine's search state (31 §7.4); `useSearchState` reads the enclosing engine's. */
export const createSearchState = (): SearchApi =>
  createStore<SearchState>()((set) => ({
    categories: [...CATEGORIES],
    overrideCategories: null,
    everywhere: false,
    query: '',
    debouncedQuery: '',
    debouncedCategories: [...CATEGORIES],
    limits: { ...DEFAULT_LIMITS },
    groups: [],
    groupsAt: 0,
    groupsQuery: '',
    groupsCategories: [],
    groupsScope: '',
    selected: '',
    scroll: 0,
    view: null,
    origin: null,
    restoreGeneration: 0,
    setCategories: (categories) => set({ categories: canonical(categories), overrideCategories: null }),
    setEverywhere: (everywhere) =>
      set((s) =>
        s.everywhere === everywhere
          ? s
          : {
              everywhere,
              limits: { ...DEFAULT_LIMITS },
              groups: [],
              groupsAt: 0,
              groupsQuery: '',
              groupsCategories: [],
              groupsScope: '',
            },
      ),
    setQuery: (query) => set({ query }),
    setDebouncedQuery: (q) =>
      set((s) => {
        if (q === '') return { debouncedQuery: '', ...EMPTY_RESULTS, limits: { ...DEFAULT_LIMITS } }
        if (s.debouncedQuery === q) return s
        return { debouncedQuery: q, limits: { ...DEFAULT_LIMITS } }
      }),
    setDebouncedCategories: (categories) =>
      set((s) => {
        const next = canonical(categories)
        if (sameCategories(s.debouncedCategories, next)) return s
        return { debouncedCategories: next, limits: { ...DEFAULT_LIMITS } }
      }),
    setLimits: (limits) =>
      set((s) => ({
        limits: typeof limits === 'function' ? limits(s.limits) : { ...limits },
      })),
    setGroups: (groups, at, query, categories, scopeKey = '') =>
      set({
        groups,
        groupsAt: at,
        groupsQuery: query,
        groupsCategories: canonical(categories),
        groupsScope: scopeKey,
      }),
    setSelected: (selected) => set((s) => (s.selected === selected ? s : { selected })),
    setScroll: (scroll) => set((s) => (s.scroll === scroll ? s : { scroll })),
    clearQuery: () => set({ query: '', debouncedQuery: '', ...EMPTY_RESULTS, limits: { ...DEFAULT_LIMITS } }),
    applyRequest: (request) =>
      set((s) => {
        if (request.restore) {
          const view = s.view
          if (!view) return { restoreGeneration: s.restoreGeneration + 1 }
          const cats = canonical(view.categories)
          const isOverride = !sameCategories(cats, s.categories)
          return {
            query: view.query,
            debouncedQuery: view.query,
            overrideCategories: isOverride ? cats : null,
            debouncedCategories: cats,
            everywhere: view.everywhere ?? s.everywhere,
            limits: { ...view.limits },
            groups: view.groups,
            groupsAt: view.at,
            groupsQuery: view.query,
            groupsCategories: cats,
            groupsScope: view.scopeKey ?? '',
            selected: view.selected ?? '',
            scroll: view.scroll,
            restoreGeneration: s.restoreGeneration + 1,
          }
        }
        const hasQuery = request.query !== undefined
        const hasCats = request.categories !== undefined
        if (!hasQuery && !hasCats) return s
        const nextQuery = hasQuery ? request.query! : s.query
        const nextDebouncedQuery = hasQuery ? nextQuery.trim() : s.debouncedQuery
        const nextOverride = hasCats ? canonical(request.categories!) : hasQuery ? null : s.overrideCategories
        const nextDebouncedCats = nextOverride ?? s.categories
        const clearing = hasQuery && nextDebouncedQuery === ''
        const queryChanged = hasQuery && nextDebouncedQuery !== s.groupsQuery
        return {
          query: nextQuery,
          debouncedQuery: nextDebouncedQuery,
          overrideCategories: nextOverride,
          debouncedCategories: nextDebouncedCats,
          limits: { ...DEFAULT_LIMITS },
          selected: '',
          scroll: 0,
          ...(clearing
            ? { groups: [], groupsAt: 0, groupsQuery: '', groupsCategories: [], groupsScope: '', view: null, origin: null }
            : queryChanged
              ? { groups: [], groupsAt: 0, groupsQuery: '', groupsCategories: [], groupsScope: '' }
              : {}),
        }
      }),
    leave: (view, origin) =>
      set({
        view,
        origin,
        selected: view.selected ?? '',
        scroll: view.scroll,
        groups: view.groups,
        groupsAt: view.at,
        groupsQuery: view.query,
        groupsCategories: canonical(view.categories),
        groupsScope: view.scopeKey ?? '',
      }),
    restored: () => set((s) => ({ restoreGeneration: s.restoreGeneration + 1 })),
  }))

export const useSearchState = scoped((st) => st.search)

/** The search the current screen was opened from, if any; `null` after an ordinary navigation. */
export function useSearchOrigin(): SearchOrigin | null {
  return useSearchState((s) => s.origin)
}

const appliedEvents = new WeakSet<Event>()

/** Whether `e` was already applied to the search store by `openSearch`. */
export function isAppliedSearchEvent(e: Event): boolean {
  return appliedEvents.has(e)
}

/** Open the one search instance (root listens). Plain `theuth:search` events from hotkeys/triggers mean `{}`. */
export function openSearch(options: SearchRequest = {}): void {
  useSearchState.getState().applyRequest(options)
  if (typeof window !== 'undefined') {
    const event = new CustomEvent<SearchRequest>('theuth:search', { detail: options })
    appliedEvents.add(event)
    window.dispatchEvent(event)
  }
}

/** Back to results: reopen search exactly as it was at activation. */
export function backToSearch(): void {
  openSearch({ restore: true })
}

/** Whether `origin` opened exactly `destination` (immutable key compare). */
export function isSearchDestination(origin: SearchOrigin | null, destination: SearchDestination): boolean {
  const o = origin?.destination
  if (!o || o.category !== destination.category) return false
  switch (destination.category) {
    case 'sessions':
      return o.category === 'sessions' && o.session === destination.session && o.seq === destination.seq
    case 'artifacts':
      return o.category === 'artifacts' && o.callId === destination.callId
    case 'knowledge':
      return o.category === 'knowledge' && o.id === destination.id
    case 'knowledge_history':
      return (
        o.category === 'knowledge_history' &&
        o.id === destination.id &&
        o.commit === destination.commit &&
        o.snapshot === destination.snapshot
      )
    case 'notes':
    case 'sources':
    case 'notebooks':
      return o.category === destination.category && o.id === destination.id && o.block === destination.block
    case 'meetings':
      return o.category === 'meetings' && o.id === destination.id
    case 'terminals':
      return (
        o.category === 'terminals' &&
        o.id === destination.id &&
        (o.commandSeq ?? null) === (destination.commandSeq ?? null) &&
        (o.line ?? null) === (destination.line ?? null)
      )
  }
}
