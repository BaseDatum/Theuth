import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useMemo, useRef } from 'react'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { useProjects } from '@/components/chat/ProjectPicker'
import { projectChoices } from '@/lib/meeting-project'
import { inLens, type Lens, MAIN_ID, useActiveLens } from '@/lib/lens'
import { canPopout } from '@/lib/popout'
import { useProjectStyles } from '@/lib/project-style'
import { queryKeys, useApi } from '@/lib/rpc'
import type { ProjectStyle, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { LibraryItemType } from './libraryFilter'
import {
  type LibraryRow,
  type LibrarySource,
  type LibrarySourceContext,
  type LibrarySourceResult,
  librarySources,
} from './librarySources'
import { withLibraryOrigin } from './origin'
import { LIBRARY_QUERY_OPTIONS } from './sources/helpers'

const EMPTY_SET: ReadonlySet<string> = new Set()
const EMPTY_PROJECT_MAP: ReadonlyMap<string, string> = new Map()
const EMPTY_PROJECT_STYLES: Readonly<Record<string, ProjectStyle>> = {}

/** Trim `SessionSummary[]` to `[id, project]` pairs so TanStack Query structural sharing ignores non-project updates. */
function selectSessionProjects(sessions: SessionSummary[]): Array<[string, string]> {
  const pairs: Array<[string, string]> = []
  for (const s of sessions) {
    const trimmed = s.project?.trim()
    if (trimmed) pairs.push([s.id, trimmed])
  }
  return pairs
}

function sameStringArray(a: readonly string[], b: readonly string[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false
  }
  return true
}

function sameCtx(a: LibrarySourceContext, b: LibrarySourceContext): boolean {
  return (
    a.active === b.active &&
    a.typeSelected === b.typeSelected &&
    a.activeSubs === b.activeSubs &&
    a.projectsBySession === b.projectsBySession &&
    a.discovery === b.discovery &&
    a.api === b.api &&
    a.queryClient === b.queryClient &&
    a.navigate === b.navigate &&
    a.canPopout === b.canPopout
  )
}

type AggregatedSources = {
  items: LibraryRow[]
  availableTypes: LibraryItemType[]
  capabilities: Readonly<Record<string, boolean>>
  loadingNotices: string[]
  anyLoading: boolean
  anyFetching: boolean
}

type SourceSnapshot = {
  type: string
  rows: LibraryRow[]
  available: boolean
  loading: boolean
  fetching: boolean
  loadingNotice: string | null | undefined
}

export interface UseLibraryItemsOptions {
  /** Explicitly selected `type:` tokens (empty set when "All" is active). */
  activeTypes?: ReadonlySet<string>
  /** Explicitly selected `sub:` tokens (empty set when unfiltered). */
  activeSubs?: ReadonlySet<string>
  /**
   * Optional source list override (defaults to `librarySources`).
   * Callers passing a custom array MUST keep its length and order constant across renders
   * (React Rules of Hooks).
   */
  sources?: readonly LibrarySource[]
  /** The full `/library` page: every row opens its destination with `?from=library` (the Library back band). Off in tiles. */
  origin?: boolean
}

export interface UseLibraryItemsResult {
  items: LibraryRow[]
  /** Deduplicated canonical types whose source capability requirements are satisfied. */
  availableTypes: LibraryItemType[]
  projects: string[]
  /** Styled project lookup hoisted once for the whole list (avoids per-row `useQuery` observers). */
  projectStyles?: Readonly<Record<string, ProjectStyle>>
  /** Map of canonical source `type` -> whether at least one source for that type is available. */
  capabilities: Readonly<Record<string, boolean>>
  isLoading: boolean
  isFetching: boolean
  /** Inline footer loading notices reported by lazy sources (e.g. mesh terminal discovery). */
  loadingNotices: string[]
}

/**
 * Thin aggregator over `librarySources`.
 *
 * Calls `src.useRows(ctx)` unconditionally in fixed registration order for every source,
 * deduplicates `availableTypes` when multiple sources share a `type`, and concatenates rows.
 * Never fetches or exposes local or external secrets.
 */
export function useLibraryItems({
  activeTypes = EMPTY_SET,
  activeSubs = EMPTY_SET,
  sources = librarySources,
  origin = false,
}: UseLibraryItemsOptions = {}): UseLibraryItemsResult {
  const api = useApi()
  const queryClient = useQueryClient()
  const routerNavigate = useNavigate()
  const navigate = useMemo(() => (origin ? withLibraryOrigin(routerNavigate) : routerNavigate), [origin, routerNavigate])
  const discovery = useConnection((s) => s.discovery)
  const activeLens = useActiveLens()

  const canSessions = useQuerySupport(['list_sessions'])
  const canArtifacts = supports(discovery, artifactsRequirements)
  const popoutSupported = canPopout()

  const sessionsQ = useQuery({
    ...LIBRARY_QUERY_OPTIONS,
    enabled: canSessions && canArtifacts,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
    select: selectSessionProjects,
  })

  const projectsBySession = useMemo<ReadonlyMap<string, string>>(() => {
    const pairs = sessionsQ.data
    if (!pairs || pairs.length === 0) return EMPTY_PROJECT_MAP
    return new Map(pairs)
  }, [sessionsQ.data])

  // Stabilize per-source ctx objects across renders so sources receiving ctx don't churn unnecessarily.
  const ctxCacheRef = useRef<LibrarySourceContext[]>([])

  // Call every source's `useRows` unconditionally in fixed registration order (Rules of Hooks).
  const sourceOutputs: Array<{ source: LibrarySource; result: LibrarySourceResult }> = sources.map((source, idx) => {
    const active = activeTypes.size === 0 || activeTypes.has(source.type)
    const typeSelected = activeTypes.has(source.type)
    const nextCtx: LibrarySourceContext = {
      active,
      typeSelected,
      activeSubs,
      projectsBySession,
      discovery,
      api,
      queryClient,
      navigate,
      canPopout: popoutSupported,
    }
    const prevCtx = ctxCacheRef.current[idx]
    const stableCtx = prevCtx && sameCtx(prevCtx, nextCtx) ? prevCtx : (ctxCacheRef.current[idx] = nextCtx)
    return {
      source,
      result: source.useRows(stableCtx),
    }
  })

  // Memoize aggregated arrays/maps across renders when every source's output and the active lens are unchanged.
  const aggCacheRef = useRef<{ lens: Lens; snapshots: SourceSnapshot[]; value: AggregatedSources } | null>(null)
  const prevAgg = aggCacheRef.current
  let unchanged =
    prevAgg !== null &&
    prevAgg.lens === activeLens &&
    prevAgg.snapshots.length === sourceOutputs.length
  if (unchanged && prevAgg) {
    for (let i = 0; i < sourceOutputs.length; i++) {
      const { source, result } = sourceOutputs[i]!
      const snap = prevAgg.snapshots[i]!
      if (
        snap.type !== source.type ||
        snap.rows !== result.rows ||
        snap.available !== (result.available !== false) ||
        snap.loading !== Boolean(result.loading) ||
        snap.fetching !== Boolean(result.fetching) ||
        snap.loadingNotice !== result.loadingNotice
      ) {
        unchanged = false
        break
      }
    }
  }

  let aggregated: AggregatedSources
  if (unchanged && prevAgg) {
    aggregated = prevAgg.value
  } else {
    const items: LibraryRow[] = []
    const availableTypes: LibraryItemType[] = []
    const seenAvailable = new Set<string>()
    const capabilities: Record<string, boolean> = {}
    const loadingNotices: string[] = []
    let anyLoading = false
    let anyFetching = false
    const snapshots: SourceSnapshot[] = new Array(sourceOutputs.length)

    for (let i = 0; i < sourceOutputs.length; i++) {
      const { source, result } = sourceOutputs[i]!
      const available = result.available !== false
      snapshots[i] = {
        type: source.type,
        rows: result.rows,
        available,
        loading: Boolean(result.loading),
        fetching: Boolean(result.fetching),
        loadingNotice: result.loadingNotice,
      }
      capabilities[source.type] = Boolean(capabilities[source.type] || available)
      if (!available) continue

      if (!seenAvailable.has(source.type)) {
        seenAvailable.add(source.type)
        availableTypes.push(source.type)
      }

      const skipLens = Boolean(source.global) || activeLens.id === MAIN_ID || activeLens.projects === null
      for (let j = 0; j < result.rows.length; j++) {
        const row = result.rows[j]!
        if (skipLens || inLens(activeLens, row.project ?? null)) {
          items.push(row)
        }
      }

      if (result.loading) anyLoading = true
      if (result.fetching) anyFetching = true
      if (result.loadingNotice) loadingNotices.push(result.loadingNotice)
    }

    aggregated = { items, availableTypes, capabilities, loadingNotices, anyLoading, anyFetching }
    aggCacheRef.current = { lens: activeLens, snapshots, value: aggregated }
  }

  // Stabilize `useProjects()` and `useProjectStyles()` so unrelated renders don't rebuild `projects`.
  const rawKnownProjects = useProjects()
  const knownProjectsRef = useRef<string[]>(rawKnownProjects)
  if (!sameStringArray(knownProjectsRef.current, rawKnownProjects)) {
    knownProjectsRef.current = rawKnownProjects
  }
  const knownProjects = knownProjectsRef.current

  const rawStyledProjects = useProjectStyles()
  const styledProjects = useMemo<Readonly<Record<string, ProjectStyle>>>(() => {
    return Object.keys(rawStyledProjects).length === 0 ? EMPTY_PROJECT_STYLES : rawStyledProjects
  }, [rawStyledProjects])

  const projects = useMemo(
    () =>
      projectChoices(
        knownProjects,
        Object.keys(styledProjects),
        aggregated.items.map((it) => it.project ?? null),
      ).filter((p) => inLens(activeLens, p)),
    [knownProjects, styledProjects, aggregated.items, activeLens],
  )

  return useMemo(
    () => ({
      items: aggregated.items,
      availableTypes: aggregated.availableTypes,
      projects,
      projectStyles: styledProjects,
      capabilities: aggregated.capabilities,
      isLoading: aggregated.items.length === 0 && aggregated.anyLoading,
      isFetching: aggregated.anyFetching,
      loadingNotices: aggregated.loadingNotices,
    }),
    [aggregated, projects, styledProjects],
  )
}
