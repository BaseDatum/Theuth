// React bindings of the disassembly tile's queries: one react-query entry per contract call, keyed by the file (and
// slice), never refetched on focus (a binary does not change under the viewer; the tile's Refresh drops them all).

import { useQuery, type UseQueryResult } from '@tanstack/react-query'
import { useMemo, useSyncExternalStore } from 'react'
import type { BinaryClient, Cfg, FunctionRow, HexDump, NamedRow, SectionRow, StringRow, Table } from './api'
import { EMPTY_LISTING, type FunctionIndex, Listing, type ListingOptions, type ListingState, type Sect } from './listing'

const OPTS = { staleTime: Infinity, gcTime: 10 * 60_000, retry: false, refetchOnWindowFocus: false } as const

/** Rows listed in the side pane per kind; a longer list says so and the search goes to the engine (`pattern`). */
export const SIDE_ROWS = 20_000
export const STRING_ROWS = 5_000

export const binaryKey = (scope: string, path: string, arch: string | undefined) => ['disasm', scope, path, arch ?? ''] as const

export function useInspect(scope: string, c: BinaryClient, enabled = true) {
  return useQuery({ ...OPTS, enabled, queryKey: [...binaryKey(scope, c.path, c.arch), 'inspect'], queryFn: () => c.inspect() })
}

/** A side-pane list and whether the engine cut it at `max_rows`. */
export type Listed<R> = Table<R> & { truncated: boolean }
export type FunctionsResult = UseQueryResult<Listed<FunctionRow>>

/** `functions` (or every symbol), `pattern` only when the unfiltered list was truncated. */
export function useFunctions(scope: string, c: BinaryClient, enabled: boolean, all = false, pattern = ''): FunctionsResult {
  return useQuery({
    ...OPTS,
    enabled,
    queryKey: [...binaryKey(scope, c.path, c.arch), all ? 'symbols' : 'functions', pattern],
    queryFn: () =>
      c.query<Table<FunctionRow>>({ kind: all ? 'symbols' : 'functions', ...(pattern ? { pattern } : {}) }, SIDE_ROWS).then((e) => ({ ...e.summary, truncated: e.truncated })),
  })
}

export function useSections(scope: string, c: BinaryClient, enabled: boolean) {
  return useQuery({
    ...OPTS,
    enabled,
    queryKey: [...binaryKey(scope, c.path, c.arch), 'sections'],
    queryFn: () => c.query<Table<SectionRow>>({ kind: 'sections' }, SIDE_ROWS).then((e) => e.summary),
  })
}

export function useNamed(scope: string, c: BinaryClient, kind: 'imports' | 'exports', enabled: boolean, pattern = '') {
  return useQuery({
    ...OPTS,
    enabled,
    queryKey: [...binaryKey(scope, c.path, c.arch), kind, pattern],
    queryFn: () => c.query<Table<NamedRow>>({ kind, ...(pattern ? { pattern } : {}) }, SIDE_ROWS).then((e) => ({ ...e.summary, truncated: e.truncated })),
  })
}

export function useStrings(scope: string, c: BinaryClient, enabled: boolean, pattern: string) {
  return useQuery({
    ...OPTS,
    enabled,
    queryKey: [...binaryKey(scope, c.path, c.arch), 'strings', pattern],
    queryFn: () => c.query<Table<StringRow>>({ kind: 'strings', ...(pattern ? { pattern } : {}) }, STRING_ROWS).then((e) => ({ ...e.summary, truncated: e.truncated })),
  })
}

/** The CFG of the function `symbol` (raw name), else from `address` in `section` (bounds then heuristic). */
export function useCfg(scope: string, c: BinaryClient, target: { symbol?: string; section?: string; address?: string } | null, opts: ListingOptions) {
  return useQuery({
    ...OPTS,
    enabled: target !== null,
    queryKey: [...binaryKey(scope, c.path, c.arch), 'cfg', target, opts.syntax ?? '', opts.mode ?? ''],
    queryFn: () =>
      c
        .query<Cfg>(
          {
            kind: 'cfg',
            include_insns: true,
            ...(target?.symbol ? { symbol: target.symbol } : { section: target?.section, address: target?.address }),
            ...(opts.syntax ? { syntax: opts.syntax } : {}),
            ...(opts.mode ? { mode: opts.mode } : {}),
          },
          2000,
        )
        .then((e) => e.summary),
  })
}

/** Bytes per Hex-tab fetch (256 rows of 16). */
export const HEX_CHUNK = 4096

/** Hex chunk `chunk` (`HEX_CHUNK` bytes from `chunk * HEX_CHUNK`). */
export const fetchHexChunk = (c: BinaryClient, chunk: number): Promise<HexDump> =>
  c.query<HexDump>({ kind: 'hexdump', format: 'rows', offset: `0x${(chunk * HEX_CHUNK).toString(16)}`, length: HEX_CHUNK }).then((e) => e.summary)

/** A wasm function as WAT. */
export interface Wat {
  listing?: string
  function_index?: number
  truncated: boolean
}
export type WatResult = UseQueryResult<Wat>

export function useWat(scope: string, c: BinaryClient, fn: string | null): WatResult {
  return useQuery({
    ...OPTS,
    enabled: fn !== null,
    queryKey: [...binaryKey(scope, c.path, c.arch), 'wat', fn],
    queryFn: () => c.query<Omit<Wat, 'truncated'>>({ kind: 'disasm', function: fn }).then((e) => ({ ...e.summary, truncated: e.truncated })),
  })
}

/** The listing of one (file, slice, syntax, mode, index): a new one whenever any of them changes. */
export function useListing(c: BinaryClient, fns: FunctionIndex | null, sections: readonly Sect[] | null, opts: ListingOptions): Listing | null {
  return useMemo(
    () => (fns && sections ? new Listing(c, fns, sections, opts) : null),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [c, fns, sections, opts.syntax, opts.mode, opts.page],
  )
}

const noSubscribe = () => () => {}
const idle = () => EMPTY_LISTING

export function useListingState(l: Listing | null): ListingState {
  return useSyncExternalStore(l?.subscribe ?? noSubscribe, l?.getSnapshot ?? idle, l?.getSnapshot ?? idle)
}
