import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useMemo } from 'react'
import { requirements as artifactsRequirements } from '@/components/artifacts/requirements'
import { useProjects } from '@/components/chat/ProjectPicker'
import { secretsRequirements } from '@/components/library/requirements'
import { projectChoices } from '@/lib/meeting-project'
import { canPopout } from '@/lib/popout'
import { useProjectStyles } from '@/lib/project-style'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { LibraryItemType } from './libraryFilter'
import {
  type LibraryRow,
  type LibrarySource,
  type LibrarySourceResult,
  librarySources,
} from './librarySources'

const EMPTY_SET: ReadonlySet<string> = new Set()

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
}

export interface UseLibraryItemsResult {
  items: LibraryRow[]
  /** Deduplicated canonical types whose source capability requirements are satisfied. */
  availableTypes: LibraryItemType[]
  projects: string[]
  /** Whether `/secrets` is available (used only for the quiet header link — secrets never appear in `items`). */
  canSecrets: boolean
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
}: UseLibraryItemsOptions = {}): UseLibraryItemsResult {
  const api = useApi()
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const discovery = useConnection((s) => s.discovery)

  const canSessions = useQuerySupport(['list_sessions'])
  const canArtifacts = supports(discovery, artifactsRequirements)
  const canSecrets = supports(discovery, secretsRequirements)
  const popoutSupported = canPopout()

  const sessionsQ = useQuery({
    enabled: canSessions && canArtifacts,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
  })

  const projectsBySession = useMemo(() => {
    const map = new Map<string, string>()
    for (const s of sessionsQ.data ?? []) {
      if (s.project?.trim()) map.set(s.id, s.project.trim())
    }
    return map
  }, [sessionsQ.data])

  // Call every source's `useRows` unconditionally in fixed registration order (Rules of Hooks).
  const sourceOutputs: Array<{ source: LibrarySource; result: LibrarySourceResult }> = sources.map((source) => {
    const active = activeTypes.size === 0 || activeTypes.has(source.type)
    const typeSelected = activeTypes.has(source.type)
    return {
      source,
      result: source.useRows({
        active,
        typeSelected,
        activeSubs,
        projectsBySession,
        discovery,
        api,
        queryClient,
        navigate,
        canPopout: popoutSupported,
      }),
    }
  })

  const items: LibraryRow[] = []
  const availableTypes: LibraryItemType[] = []
  const seenAvailable = new Set<string>()
  const capabilities: Record<string, boolean> = {}
  const loadingNotices: string[] = []
  let anyLoading = false
  let anyFetching = false

  for (const { source, result } of sourceOutputs) {
    const available = result.available !== false
    capabilities[source.type] = Boolean(capabilities[source.type] || available)
    if (!available) continue

    if (!seenAvailable.has(source.type)) {
      seenAvailable.add(source.type)
      availableTypes.push(source.type)
    }

    for (const row of result.rows) {
      items.push(row)
    }

    if (result.loading) anyLoading = true
    if (result.fetching) anyFetching = true
    if (result.loadingNotice) loadingNotices.push(result.loadingNotice)
  }

  const knownProjects = useProjects()
  const styledProjects = useProjectStyles()
  const projects = useMemo(
    () =>
      projectChoices(
        knownProjects,
        Object.keys(styledProjects),
        items.map((it) => it.project ?? null),
      ),
    [knownProjects, styledProjects, items],
  )

  return {
    items,
    availableTypes,
    projects,
    canSecrets,
    capabilities,
    isLoading: items.length === 0 && anyLoading,
    isFetching: anyFetching,
    loadingNotices,
  }
}
