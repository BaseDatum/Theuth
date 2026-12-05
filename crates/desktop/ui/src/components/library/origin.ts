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

/** The Library's own search: `q` is the omnibox text (`type:artifact sub:pdf budget`), `sort` a non-default order. */
export type LibraryReturnSearch = { q?: string; sort?: 'name' | 'type' }

export const validateLibrarySearch = (s: Record<string, unknown>): LibraryReturnSearch => ({
  ...(typeof s.q === 'string' && s.q !== '' ? { q: s.q } : {}),
  ...(s.sort === 'name' || s.sort === 'type' ? { sort: s.sort } : {}),
})

const STORAGE_KEY = 'theuth.library.return'
let remembered: LibraryReturnSearch | null = null

/** Record the Library's current filter so Back from a destination restores it. */
export function rememberLibraryReturn(search: LibraryReturnSearch): void {
  remembered = search
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(search))
  } catch {
    // Storage unavailable (private mode / quota): the in-memory copy still serves this page load.
  }
}

/** The filter to restore on Back; empty (Library defaults) when nothing was remembered. */
export function libraryReturnSearch(): LibraryReturnSearch {
  if (remembered) return remembered
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY)
    if (raw) remembered = validateLibrarySearch(JSON.parse(raw))
  } catch {
    // Corrupt entry: fall through to defaults.
  }
  return remembered ?? {}
}

/** Test seam: forget the remembered filter. */
export function resetLibraryReturn(): void {
  remembered = null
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
  const stamped = (opts: { search?: unknown }) => navigate({ ...opts, search: withOrigin(opts.search) } as never)
  // The router's `navigate` is generic over every route; the wrapper only adds one search key to whatever it is given.
  return stamped as unknown as LibraryNavigate
}
