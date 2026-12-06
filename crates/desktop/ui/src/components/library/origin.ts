/**
 * "Came from the Library": the full `/library` page opens an item with `?from=library`, and the destination page shows
 * the Library back band (`LibraryBackBand`). The Library's chips and search are kept here (session storage, so a reload
 * of the destination keeps them) and Back navigates to `/library?q=…&sort=…`, which `UnifiedLibrary` reads at mount.
 *
 * Deliberately imports nothing from `libraryFilter`/`librarySources`: `nav/SectionBand` uses this module and must not
 * pull the source adapters into its import graph.
 */

import { type useNavigate, useRouterState } from '@tanstack/react-router'

export const LIBRARY_ORIGIN = 'library' as const

/** The `?from=library` search param every Library-openable destination route accepts. */
export type LibraryOriginSearch = { from?: typeof LIBRARY_ORIGIN }

/** For a destination route's `validateSearch`: `{ ...libraryOriginSearch(s) }`. */
export const libraryOriginSearch = (s: Record<string, unknown>): LibraryOriginSearch =>
  s.from === LIBRARY_ORIGIN ? { from: LIBRARY_ORIGIN } : {}

/** For a function updater on a destination page that rebuilds its search: the previous search's `from=library`, if it had one. */
export const keepLibraryOrigin = (prev: object): LibraryOriginSearch => libraryOriginSearch(prev as Record<string, unknown>)

/**
 * The Library's own search: `q` is the omnibox text (`type:artifact sub:pdf budget`), `sort` a non-default order, `type` a
 * type chip selected at mount (`/library?type=artifact`: what an old `/artifacts` link and "back to the artifacts" mean).
 * Back restores through `q` alone (the chips are tokens in it), so the remembered filter never carries `type`.
 */
export type LibraryReturnSearch = { q?: string; sort?: 'name' | 'type'; type?: string }

export const validateLibrarySearch = (s: Record<string, unknown>): LibraryReturnSearch => ({
  ...(typeof s.q === 'string' && s.q !== '' ? { q: s.q } : {}),
  ...(s.sort === 'name' || s.sort === 'type' ? { sort: s.sort } : {}),
  ...(typeof s.type === 'string' && s.type !== '' ? { type: s.type } : {}),
})

/** The Library with its Artifacts chip selected: where the retired `/artifacts` list now lives. */
export const ARTIFACTS_LIBRARY = { to: '/library', search: { type: 'artifact' } } as const

/** Where "back" from a page goes: the Library's saved filter when it was opened from there, else the Artifacts chip. */
export function libraryBackTarget(fromLibrary: boolean): { to: '/library'; search: LibraryReturnSearch } {
  return fromLibrary ? { to: '/library', search: libraryReturnSearch() } : ARTIFACTS_LIBRARY
}

const STORAGE_KEY = 'theuth.library.return'
/** How long after the Library last opened an item a plain "← Library" (whose `from` was lost) still restores the filter. */
export const FRESH_MS = 30 * 60_000
let remembered: LibraryReturnSearch | null = null
/** When the Library last opened an item (ms since epoch); 0 = never in this tab session. */
let openedAt = 0
let loaded = false

/** One storage entry: the filter, plus `openedAt` beside it (`validateLibrarySearch` ignores the extra key). */
function persist(): void {
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify({ ...remembered, ...(openedAt > 0 ? { openedAt } : {}) }))
  } catch {
    // Storage unavailable (private mode / quota): the in-memory copy still serves this page load.
  }
}

function load(): void {
  if (loaded) return
  loaded = true
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY)
    if (!raw) return
    const entry: unknown = JSON.parse(raw)
    if (typeof entry !== 'object' || entry === null) return
    remembered ??= validateLibrarySearch(entry as Record<string, unknown>)
    const at = (entry as { openedAt?: unknown }).openedAt
    if (typeof at === 'number' && Number.isFinite(at)) openedAt = at
  } catch {
    // Corrupt entry: fall through to defaults.
  }
}

/** Record the Library's current filter so Back from a destination restores it. */
export function rememberLibraryReturn(search: LibraryReturnSearch): void {
  load()
  remembered = search
  persist()
}

/** The Library opened an item (`withLibraryOrigin`): a plain "← Library" on a page that loses `from` may now restore the filter. */
export function markLibraryOpened(): void {
  load()
  openedAt = Date.now()
  persist()
}

/** The filter to restore on Back; empty (Library defaults) when nothing was remembered. */
export function libraryReturnSearch(): LibraryReturnSearch {
  load()
  return remembered ?? {}
}

/**
 * Whether a plain "← Library" (no `from=library` on the page) should still restore the filter: the Library opened an
 * item within `FRESH_MS`. A page reached any other way (a chat link, a citation) long after the Library was left keeps a
 * bare `/library`.
 */
export function libraryReturnFresh(): boolean {
  load()
  return openedAt > 0 && Date.now() - openedAt <= FRESH_MS
}

/** Test seam: forget the remembered filter. */
export function resetLibraryReturn(): void {
  remembered = null
  openedAt = 0
  loaded = false
  try {
    sessionStorage.removeItem(STORAGE_KEY)
  } catch {
    // ignore
  }
}

/** True on a page opened from the full Library (`?from=library`). */
export function useLibraryOrigin(): boolean {
  return useRouterState({ select: (s) => (s.location.search as Record<string, unknown> | undefined)?.from === LIBRARY_ORIGIN })
}

/** The router's `navigate` (generic over every route, so it cannot be spelled any other way); what a `LibrarySource` row opens with. */
export type LibraryNavigate = ReturnType<typeof useNavigate>

function withOrigin(search: unknown): unknown {
  if (typeof search === 'function') {
    return (prev: Record<string, unknown>) => ({ ...(search(prev) as Record<string, unknown>), from: LIBRARY_ORIGIN })
  }
  if (search === true) return (prev: Record<string, unknown>) => ({ ...prev, from: LIBRARY_ORIGIN })
  return { ...(search as Record<string, unknown> | undefined), from: LIBRARY_ORIGIN }
}

/** `navigate` that stamps `from=library` on every destination; what the full Library page hands its sources. */
export function withLibraryOrigin(navigate: LibraryNavigate): LibraryNavigate {
  const stamped = (opts: { search?: unknown }) => {
    markLibraryOpened()
    return navigate({ ...opts, search: withOrigin(opts.search) } as never)
  }
  // The router's `navigate` is generic over every route; the wrapper only adds one search key to whatever it is given.
  return stamped as unknown as LibraryNavigate
}
