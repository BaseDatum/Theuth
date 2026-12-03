import { keepPreviousData } from '@tanstack/react-query'
import type { Api } from '@/rpc/bindings/client'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import type { LibraryRow } from '../librarySources'

/** Shared React Query defaults for Library sources: instant cache revisit, no focus refetch storm. */
export const LIBRARY_QUERY_OPTIONS = {
  staleTime: 60_000,
  refetchOnWindowFocus: false,
  placeholderData: keepPreviousData,
} as const

/** Stable empty array reused by unavailable/empty sources so memoization doesn't churn. */
export const EMPTY_ROWS: LibraryRow[] = []

/** Shared fetcher matching `useNotes` (`queryKeys.notes`) so notes and boards share one cache entry. */
export async function fetchNotesAndBoards(api: Pick<Api, 'doc_list'>): Promise<DocSummary[]> {
  const [notes, boards] = await Promise.all([api.doc_list('note', 500), api.doc_list('board', 500)])
  return [...notes, ...boards].sort((a, b) => Number(b.updated_ms - a.updated_ms))
}

/** Parse an ISO timestamp string into Unix ms, returning `0` when missing or invalid. */
export function parseDateMs(value: string | null | undefined): number {
  if (!value) return 0
  const parsed = Date.parse(value)
  return Number.isFinite(parsed) ? parsed : 0
}
