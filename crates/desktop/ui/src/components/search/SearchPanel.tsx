import { useQuerySupport } from '@/rpc/capabilities'
import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useParams } from '@tanstack/react-router'
import { Command as CommandPrimitive } from 'cmdk'
import { Check, CheckSquare, ChevronDown, FileText, FolderKanban, History, MessageSquare, Mic, Paperclip, RefreshCw, Search, SquarePen, StickyNote, Terminal } from 'lucide-react'
import { type ReactNode, type RefObject, useEffect, useRef, useState } from 'react'
import { VoiceWave, useVoiceSource } from '@/components/voice/VoiceWave'
import { Button } from '@/components/ui/button'
import { Command, CommandGroup, CommandItem, CommandList } from '@/components/ui/command'
import { machineRows, openNewChatOn } from '@/components/chat/NewChatPane'
import { useMesh } from '@/components/tasks/queries'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { useTileHost } from '@/components/tiles/host'
import { openViewTile } from '@/components/tiles/open'
import { type AttachRef, attachTo, chatName, cleanTitle, toRef } from '@/lib/attach'
import { previewText, stripSnippet } from '@/lib/channel-origin'
import { type CrossSpaceTarget, openAcrossLenses } from '@/lib/cross-space'
import * as dictation from '@/lib/dictation'
import { MAIN_ID, inLens, useActiveLens } from '@/lib/lens'
import { isDraft, makeTileId, tileLeaf, tileType, usePanes } from '@/lib/panes'
import { queryKeys, useApi } from '@/lib/rpc'
import * as speech from '@/lib/speech'
import { tapOrLevels } from '@/lib/visual-source'
import {
  CATEGORIES,
  CATEGORY_LABEL,
  CHIP_DEBOUNCE_MS,
  LIMITS,
  MAX_QUERY_CHARS,
  type SearchDestination,
  type SearchView,
  callScopedSearch,
  canonical,
  indexing,
  patch,
  sameCategories,
  scopedSearchQueryKey,
  searchScopeForLens,
  useSearchState,
} from '@/lib/search'
import { filterSessionsByLens } from '@/components/sidebar/SessionList'
import { SearchQueue } from '@/lib/search-queue'
import { LOCAL, useEngines } from '@/link/engines'
import { cn } from '@/lib/utils'
import type {
  ArtifactSearchHit,
  ConceptSearchHit,
  HistorySearchHit,
  MeetingSearchHit,
  NoteSearchHit,
  SearchGroup,
  SearchHit,
  SearchResponse,
  TerminalKind,
  TerminalSearchHit,
} from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { BlockHit } from '@/rpc/bindings/method.document.output'
import type { SearchCategory } from '@/rpc/bindings/method.rpc_2dcompose.input'
import type { MatchRange } from '@/rpc/bindings/method.artifact.output'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item as TaskItem } from '@/rpc/bindings/method.tasks.output'
import { Archived, Notice, Notices, Section, Snippet, status } from '@/components/search/parts'
import { ago } from '@/components/sidebar/AgentTree'

const INDEXING_POLL_MS = 500
const RECENT = 10

const ICON: Record<SearchCategory, typeof Search> = {
  sessions: MessageSquare,
  artifacts: FileText,
  knowledge: Search,
  knowledge_history: History,
  notes: StickyNote,
  meetings: Mic,
  // 144 §7.4: rows for the two block-level groups land with the notebook UI (W4).
  sources: FileText,
  notebooks: StickyNote,
  terminals: Terminal,
}

/** Show more steps 10 → 30 → 50; the cap stays put. */
const NEXT_LIMIT: Record<number, number> = { 10: 30, 30: 50 }

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** Route path (with optional query/hash) for a non-session or session search destination. */
export function destinationHref(dest: SearchDestination): string {
  switch (dest.category) {
    case 'sessions':
      return dest.seq === null
        ? `/c/${encodeURIComponent(dest.session)}`
        : `/c/${encodeURIComponent(dest.session)}?seq=${dest.seq}`
    case 'artifacts':
      return `/artifacts/${encodeURIComponent(dest.callId)}`
    case 'knowledge':
      return `/knowledge/${dest.id.split('/').map(encodeURIComponent).join('/')}`
    case 'knowledge_history': {
      const base = `/knowledge/${dest.id.split('/').map(encodeURIComponent).join('/')}`
      const params = new URLSearchParams({ change: dest.commit })
      if (dest.snapshot !== null) params.set('snapshot', dest.snapshot)
      return `${base}?${params.toString()}`
    }
    case 'notes':
      return `/notes/${encodeURIComponent(dest.id)}${dest.block ? `#${dest.block}` : ''}`
    case 'meetings':
      return `/meetings/${encodeURIComponent(dest.id)}`
    case 'sources':
      return `/sources/${encodeURIComponent(dest.id)}${dest.block ? `#${dest.block}` : ''}`
    case 'notebooks':
      return `/notebooks/${encodeURIComponent(dest.id)}`
    case 'terminals': {
      const hash =
        dest.commandSeq != null ? `#cmd-${dest.commandSeq}` : dest.line != null ? `#L${dest.line}` : ''
      return `/terminals/${encodeURIComponent(dest.id)}${hash}`
    }
  }
}

/**
 * Open a non-session search result in another pane of the mounted workspace while leaving the search pane (`selfLeaf`)
 * open and untouched. Reuses an already-open tile, else tabs onto an existing non-search view tile panel, else splits
 * right of the search pane. Returns `false` when no workspace is mounted.
 */
export function openResultInPane(dest: SearchDestination, selfLeaf: string | null): boolean {
  const { ws, leaves, views } = usePanes.getState()
  if (!ws) return false
  const path = destinationHref(dest)
  const targetLeaf = tileLeaf(makeTileId('view', '', path))
  if (leaves.includes(targetLeaf)) {
    const id = openViewTile({ path })
    if (id) usePanes.getState().select(tileLeaf(id))
    return id !== null
  }
  const otherView = leaves.find((l) => l !== selfLeaf && views[l]?.type === tileType('view'))
  const id = otherView
    ? openViewTile({ path }, { target: otherView, edge: 'tab' })
    : selfLeaf && leaves.includes(selfLeaf)
      ? openViewTile({ path }, { target: selfLeaf, edge: 'right' })
      : openViewTile({ path })
  if (id) usePanes.getState().select(tileLeaf(id))
  return id !== null
}

/** One activatable row: cmdk value/React key is the stable source identity (49 §2.3), never a row index. `ref` is the row as an attachment (66 §7.8). */
type Item = { key: string; dest: SearchDestination; node: ReactNode; ref: AttachRef; project?: string | null; title?: string }

function hitProject(v: unknown): string | null | undefined {
  if (!v || typeof v !== 'object') return undefined
  const p = (v as { project?: unknown }).project
  if (typeof p === 'string') return p
  if (p === null) return null
  return undefined
}

function items(g: SearchGroup): Item[] {
  switch (g.category) {
    case 'sessions':
      return g.page.hits.map((h) => ({
        key: `sessions:${h.session}:${h.seq ?? 'title'}`,
        dest: { category: 'sessions', session: h.session, seq: h.seq },
        node: <SessionRow hit={h} />,
        ref: toRef({ kind: 'session', hit: h }),
        project: hitProject(h),
        title: cleanTitle(h.title),
      }))
    case 'artifacts':
      return g.page.hits.map((h) => ({
        key: `artifacts:${h.artifact.call_id}`,
        dest: { category: 'artifacts', callId: h.artifact.call_id },
        node: <ArtifactRow hit={h} />,
        ref: toRef({ kind: 'artifact', artifact: h.artifact }),
        project: hitProject(h) ?? hitProject(h.artifact),
        title: h.artifact.title || h.artifact.name,
      }))
    case 'knowledge':
      return g.page.hits.map((h) => ({
        key: `knowledge:${h.meta.id}`,
        dest: { category: 'knowledge', id: h.meta.id },
        node: <ConceptRow hit={h} />,
        ref: toRef({ kind: 'knowledge', meta: h.meta }),
        title: h.meta.title,
      }))
    case 'knowledge_history':
      return g.page.hits.map((h) => ({
        key: `knowledge_history:${h.commit}:${h.id}`,
        dest: { category: 'knowledge_history', id: h.id, commit: h.commit, snapshot: h.snapshot_commit },
        node: <HistoryRow hit={h} />,
        ref: toRef({ kind: 'knowledge', revision: h }),
        title: h.title,
      }))
    case 'notes':
      return g.page.hits.map((h) => ({
        key: `notes:${h.doc.id}:${h.block}`,
        dest: { category: 'notes', id: h.doc.id, block: h.block },
        node: <NoteRow hit={h} />,
        ref: toRef({ kind: 'note', doc: h.doc }),
        project: hitProject(h) ?? hitProject(h.doc),
        title: h.doc.title || 'Untitled note',
      }))
    case 'meetings':
      return g.page.hits.map((h) => ({
        key: `meetings:${h.meeting.id}`,
        dest: { category: 'meetings', id: h.meeting.id },
        node: <MeetingRow hit={h} />,
        ref: toRef({ kind: 'meeting', meeting: h.meeting }),
        project: hitProject(h) ?? hitProject(h.meeting),
        title: h.meeting.title || h.meeting.process_name,
      }))
    case 'sources':
      return g.page.hits.map((h) => ({
        key: `sources:${h.doc}:${h.block}`,
        dest: { category: 'sources', id: h.doc, block: h.block },
        node: <BlockRow hit={h} kind="source" />,
        ref: toRef({ kind: 'source', hit: h }),
        project: hitProject(h),
        title: h.title || 'Untitled source',
      }))
    case 'notebooks':
      return g.page.hits.map((h) => ({
        key: `notebooks:${h.doc}:${h.block}`,
        dest: { category: 'notebooks', id: h.doc, block: h.block },
        node: <BlockRow hit={h} kind="notebook" />,
        ref: toRef({ kind: 'notebook', hit: h }),
        project: hitProject(h),
        title: h.title || 'Untitled notebook',
      }))
    case 'terminals':
      return g.page.hits.map((h) => ({
        key: `terminals:${h.id}:${h.command_seq ?? 'record'}`,
        dest: { category: 'terminals', id: h.id, commandSeq: h.command_seq },
        node: <TerminalRow hit={h} />,
        ref: {
          kind: 'terminal',
          id: h.id,
          title: h.name || h.command,
          meta: [h.cwd, h.engine || 'local'].filter(Boolean).join(' · '),
        },
      }))
  }
}

function destinationTarget(
  dest: SearchDestination,
  extra?: { project?: string | null; title?: string; open?: () => void },
): CrossSpaceTarget {
  const href = destinationHref(dest)
  const base = {
    ...(extra?.project !== undefined ? { project: extra.project } : {}),
    ...(extra?.title ? { title: extra.title } : {}),
    href,
    open: extra?.open,
  }
  switch (dest.category) {
    case 'sessions':
      return { kind: 'session', id: dest.session, ...base }
    case 'artifacts':
      return { kind: 'artifact', id: dest.callId, ...base }
    case 'knowledge':
    case 'knowledge_history':
      return { kind: 'knowledge', id: dest.id, ...base }
    case 'notes':
      return { kind: 'note', id: dest.id, ...base }
    case 'meetings':
      return { kind: 'meeting', id: dest.id, ...base }
    case 'sources':
      return { kind: 'source', id: dest.id, ...base }
    case 'notebooks':
      return { kind: 'notebook', id: dest.id, ...base }
    case 'terminals':
      return { kind: 'terminal', id: dest.id, ...base }
  }
}

export type SearchPanelMode = 'dialog' | 'pane' | 'page'

export type SearchHeaderControls = {
  refreshing: SearchCategory[] | null
  help: boolean
  cats: SearchCategory[]
  onRefresh: () => void
  onToggleHelp: () => void
}

export type SearchPanelProps = {
  mode: SearchPanelMode
  /** True while visible; false when the enclosing dialog is closed. */
  active: boolean
  /** Called when an action should dismiss the dialog (result click, attach, new-chat-on). */
  onClose?: () => void
  /** Called when a result is activated (lets Dialog suppress focus return to its trigger). */
  onActivate?: () => void
  /** Optional ref forwarded to the query input (used by Dialog autofocus). */
  inputRef?: RefObject<HTMLInputElement | null>
  /** Optional top header rendered above the search input (used by Dialog and standalone page). */
  renderHeader?: (controls: SearchHeaderControls) => ReactNode
}

/**
 * Shared search surface used by both the ⌘K dialog (`SearchDialog`) and the `/search` pane/page.
 * Bound to the per-engine `useSearchState` store so query, chips, results, selection and scroll
 * survive close/reopen and unmount/remount. Category chip toggles are debounced (`CHIP_DEBOUNCE_MS`)
 * with a fixed-size chip layout so rapid toggling never shifts chips or flashes the results list.
 */
export function SearchPanel({ mode, active, onClose, onActivate, inputRef: externalInputRef, renderHeader }: SearchPanelProps) {
  const canQuery1 = useQuerySupport(['search'])
  const canQuery1_2 = useQuerySupport(['search'])
  const canQuery1_3 = useQuerySupport(['search'])
  const canQuery1_4 = useQuerySupport(['list_sessions'])
  const canQueryTasks = useQuerySupport(['tasks_list'])
  const canQueryItems = useQuerySupport(['item_list'])
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const selfLeaf = useTileHost()
  const focusedPane = usePanes((s) => s.focused)
  // 66 §7.8: with a chat open, every row offers "Attach to current chat".
  const routeSession = useParams({ strict: false }).session ?? null
  const currentChat = routeSession ?? (mode === 'pane' && focusedPane && !isDraft(focusedPane) ? focusedPane : null)

  const activeLens = useActiveLens()
  const remembered = useSearchState((s) => s.categories)
  const override = useSearchState((s) => s.overrideCategories)
  const everywhere = useSearchState((s) => s.everywhere)
  const typed = useSearchState((s) => s.query)
  const debounced = useSearchState((s) => s.debouncedQuery)
  const debouncedCats = useSearchState((s) => s.debouncedCategories)
  const limits = useSearchState((s) => s.limits)
  const storedGroups = useSearchState((s) => s.groups)
  const groupsAt = useSearchState((s) => s.groupsAt)
  const groupsQuery = useSearchState((s) => s.groupsQuery)
  const groupsCategories = useSearchState((s) => s.groupsCategories)
  const groupsScope = useSearchState((s) => s.groupsScope)
  const selected = useSearchState((s) => s.selected)
  const restoreGeneration = useSearchState((s) => s.restoreGeneration)

  const setRemembered = useSearchState((s) => s.setCategories)
  const setEverywhere = useSearchState((s) => s.setEverywhere)
  const setTyped = useSearchState((s) => s.setQuery)
  const setDebouncedQuery = useSearchState((s) => s.setDebouncedQuery)
  const setDebouncedCategories = useSearchState((s) => s.setDebouncedCategories)
  const setLimits = useSearchState((s) => s.setLimits)
  const setGroups = useSearchState((s) => s.setGroups)
  const setSelected = useSearchState((s) => s.setSelected)
  const setScroll = useSearchState((s) => s.setScroll)
  const clearQuery = useSearchState((s) => s.clearQuery)
  const leave = useSearchState((s) => s.leave)

  const showScopeToggle = activeLens.id !== MAIN_ID
  const scope = searchScopeForLens(activeLens, everywhere)
  const prevSpaceIdRef = useRef(activeLens.id)
  useEffect(() => {
    if (prevSpaceIdRef.current !== activeLens.id) {
      prevSpaceIdRef.current = activeLens.id
      if (useSearchState.getState().everywhere) {
        setEverywhere(false)
      }
    }
  }, [activeLens.id, setEverywhere])

  const [composing, setComposing] = useState(false)
  const [refreshing, setRefreshing] = useState<SearchCategory[] | null>(null)
  const [refreshError, setRefreshError] = useState<string | null>(null)
  const [help, setHelp] = useState(false)
  const internalInputRef = useRef<HTMLInputElement>(null)
  const inputRef = externalInputRef ?? internalInputRef
  const listRef = useRef<HTMLDivElement>(null)
  const wasActive = useRef(false)
  const pendingScroll = useRef<number | null>(null)
  const refreshGen = useRef(0)
  const chipTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  // Dictation into the query (54; `dictation.useBox`): the finished text lands through `setTyped` like typing.
  const voice = speech.useVoice()
  const mic = useEngines((s) => s.active) !== LOCAL
  const dict = dictation.useBox(api, typed, setTyped, inputRef, mic)
  // 82 §B as in the composer pill: the dictation tap's analyser (remote engine) or frames from the engine's level packets.
  const dictSource = useVoiceSource(dict.dictating && dict.dict.phase === 'dictating', () => tapOrLevels(dictation.tap(), dictation.onLevels))
  /** This surface's request discipline (lib/search-queue): resetting debounce, one `search` in flight, latest settled query pending. */
  const queue = useRef(new SearchQueue()).current

  const cats = override ?? remembered
  const query = typed.trim()
  /** UTF-16 length bounds the scalar count; only an over-long string pays for the exact count. */
  const tooLong = query.length > MAX_QUERY_CHARS && Array.from(query).length > MAX_QUERY_CHARS
  const queryPending = query !== debounced
  const catsPending = !sameCategories(cats, debouncedCats)
  /** Edits or chip toggles not yet requested: rows on screen belong to the previous request and stay dimmed. */
  const pending = queryPending || catsPending
  const searching = active && debounced !== '' && debouncedCats.length > 0 && !tooLong
  const requestKey = `${debounced}\0${debouncedCats.join(',')}\0${scope.scopeKey}`

  // Typing debounce (200 ms via SearchQueue.type); emptying the box resets retained results at once.
  useEffect(() => {
    if (!active || composing || query === debounced) return
    if (query === '') {
      queue.clear()
      clearQuery()
      return
    }
    queue.type(query, (q) => setDebouncedQuery(q))
    return () => queue.cancel()
  }, [active, query, debounced, composing, queue, clearQuery, setDebouncedQuery])

  // Category chip debounce (600 ms after the last toggle): avoids re-searching on each rapid click.
  useEffect(() => {
    clearTimeout(chipTimer.current)
    chipTimer.current = undefined
    if (!active || !catsPending) return
    chipTimer.current = setTimeout(() => {
      chipTimer.current = undefined
      setDebouncedCategories(cats)
    }, CHIP_DEBOUNCE_MS)
    return () => {
      clearTimeout(chipTimer.current)
      chipTimer.current = undefined
    }
  }, [active, cats, catsPending, setDebouncedCategories])

  useEffect(() => {
    if (!active) {
      queue.clear()
      clearTimeout(chipTimer.current)
      chipTimer.current = undefined
    }
  }, [active, queue])

  const refresh = async (which: SearchCategory[]) => {
    if (which.length === 0) return
    const gen = ++refreshGen.current
    setRefreshing(which)
    setRefreshError(null)
    try {
      await api.search_refresh(which)
    } catch (e) {
      if (gen === refreshGen.current) setRefreshError(errorText(e))
    } finally {
      // Owner caches changed whether or not this open still cares; only the status line is generation-gated.
      void qc.invalidateQueries({ queryKey: queryKeys.searchAll })
      if (gen === refreshGen.current) setRefreshing(null)
    }
  }

  /** Put retained groups into the React Query cache under their query keys, keeping their original fetch time. */
  const seedFromStore = () => {
    const s = useSearchState.getState()
    if (!s.debouncedQuery || s.groups.length === 0) return
    if (s.groupsScope !== scope.scopeKey) return
    if (s.groupsQuery !== s.debouncedQuery || !sameCategories(s.groupsCategories, s.debouncedCategories)) return
    const seedBaseKey = scopedSearchQueryKey(s.debouncedQuery, s.debouncedCategories, LIMITS[0], 0, scope.scopeKey)
    if (!qc.getQueryData(seedBaseKey)) {
      qc.setQueryData(seedBaseKey, { groups: s.groups }, { updatedAt: s.groupsAt || Date.now() })
    }
    for (const g of s.groups) {
      const limit = s.limits[g.category]
      if (limit === LIMITS[0]) continue
      const key = scopedSearchQueryKey(s.debouncedQuery, [g.category], limit, 0, scope.scopeKey)
      if (!qc.getQueryData(key)) {
        qc.setQueryData(key, { groups: [g] }, { updatedAt: s.groupsAt || Date.now() })
      }
    }
  }

  // On open / mount / restore: reseed cache from retained store, queue scroll restoration, and sync knowledge on blank opens.
  useEffect(() => {
    const opening = active && !wasActive.current
    wasActive.current = active
    if (!active) {
      if (listRef.current) setScroll(listRef.current.scrollTop)
      refreshGen.current++
      setRefreshing(null)
      setRefreshError(null)
      return
    }
    seedFromStore()
    const st = useSearchState.getState()
    pendingScroll.current = st.scroll
    // Only auto-refresh knowledge on a fresh blank open so returning to retained results never flickers/refetches them.
    if (opening && st.debouncedQuery === '' && st.groups.length === 0 && st.debouncedCategories.includes('knowledge')) {
      void refresh(['knowledge'])
    }
    if (opening && mode !== 'dialog') {
      inputRef.current?.focus()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- run on open/close and explicit restore generations
  }, [active, restoreGeneration])

  // Save scroll position on unmount (e.g. when a Search pane unmounts during workspace/route switch).
  useEffect(() => {
    const el = listRef.current
    return () => {
      if (el) useSearchState.getState().setScroll(el.scrollTop)
    }
  }, [])

  const baseKey = scopedSearchQueryKey(debounced, debouncedCats, LIMITS[0], 0, scope.scopeKey)
  const base = useQuery<SearchResponse>({
    queryKey: baseKey,
    queryFn: () => queue.run(requestKey, () => callScopedSearch(api, debounced, debouncedCats, LIMITS[0], scope.params)),
    enabled: canQuery1 && searching,
  })
  const moreCats = debouncedCats.filter((c) => limits[c] > LIMITS[0])
  const more = useQueries({
    queries: moreCats.map((c) => ({
      queryKey: scopedSearchQueryKey(debounced, [c], limits[c], 0, scope.scopeKey),
      queryFn: () => queue.run(requestKey, () => callScopedSearch(api, debounced, [c], limits[c], scope.params)),
      enabled: canQuery1_2 && searching,
      // A one-category page re-asks only itself while it indexes.
      refetchInterval: (q: { state: { data?: { groups: SearchGroup[] } } }) =>
        q.state.data?.groups[0]?.page.state === 'indexing' ? INDEXING_POLL_MS : false,
      refetchIntervalInBackground: false,
    })),
  })
  // 49 §4.5: while some selected groups build, reissue only those every 500 ms under the same request identity and
  // fold each answer into the base page; ready groups are never re-matched. Disabling (close, edit, chip, all settled) stops the poll.
  const building = indexing(debouncedCats, base.data?.groups, limits)
  useQuery({
    queryKey: scopedSearchQueryKey(debounced, building, LIMITS[0], 0, scope.scopeKey),
    queryFn: async () => {
      const fresh = await queue.run(requestKey, () => callScopedSearch(api, debounced, building, LIMITS[0], scope.params))
      qc.setQueryData<SearchResponse>(baseKey, (old) => old && { groups: patch(old.groups, fresh.groups) })
      return fresh
    },
    enabled: canQuery1_3 && searching && !pending && building.length > 0,
    refetchInterval: INDEXING_POLL_MS,
    refetchIntervalInBackground: false,
  })
  const recent = useQuery({
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
    enabled: canQuery1_4 && active && debounced === '' && debouncedCats.includes('sessions'),
  })
  const tasksQuery = useQuery<Task[]>({
    queryKey: ['tasks', 'list', { owner: null, state: null, engine: null, project: null }],
    queryFn: () => api.tasks_list({ owner: null, state: null, engine: null, project: null }),
    enabled: canQueryTasks && active && debounced !== '' && typeof api.tasks_list === 'function',
    staleTime: 30_000,
  })
  const itemsQuery = useQuery<TaskItem[]>({
    queryKey: ['tasks', 'items', 'list', { include_closed: true, project: null }],
    queryFn: () => api.item_list({ include_closed: true, project: null }),
    enabled: canQueryItems && active && debounced !== '' && typeof api.item_list === 'function',
    staleTime: 30_000,
  })
  const matchingTasks = (() => {
    if (!active || debounced === '' || !tasksQuery.data) return []
    const q = debounced.toLowerCase()
    return tasksQuery.data
      .filter((t) => {
        if (scope.scoped && !inLens(activeLens, t.project ?? null)) return false
        return (
          t.title.toLowerCase().includes(q) ||
          (t.key !== null && t.key !== undefined && t.key.toLowerCase().includes(q))
        )
      })
      .sort((a, b) => {
        const aExact = a.key?.toLowerCase() === q ? 1 : 0
        const bExact = b.key?.toLowerCase() === q ? 1 : 0
        return bExact - aExact || b.updated_ms - a.updated_ms
      })
      .slice(0, 8)
  })()
  const matchingItems = (() => {
    if (!active || debounced === '' || !itemsQuery.data) return []
    const q = debounced.toLowerCase()
    return itemsQuery.data
      .filter((it) => {
        if (scope.scoped && !inLens(activeLens, it.project ?? null)) return false
        return (
          it.name.toLowerCase().includes(q) ||
          (it.key !== null && it.key !== undefined && it.key.toLowerCase().includes(q))
        )
      })
      .sort((a, b) => {
        const aExact = a.key?.toLowerCase() === q ? 1 : 0
        const bExact = b.key?.toLowerCase() === q ? 1 : 0
        return bExact - aExact || Number(b.created_ms) - Number(a.created_ms)
      })
      .slice(0, 6)
  })()
  const scopedRecent = (
    scope.scoped ? filterSessionsByLens(recent.data ?? [], activeLens) : (recent.data ?? [])
  ).filter((s) => !(s.parent !== null && s.archived))
  // 183 §12.5: "New chat on <machine>" for each paired engine (this machine is the plain New chat).
  const machines = machineRows(useMesh().data).filter((m): m is typeof m & { id: string } => m.id !== null)

  /**
   * Per settled category: the displayed group (a Show more page wins once it arrived), that page's fetch, and
   * whether its rows may open. Rows stay non-activatable and dimmed while query/chip changes are pending or while
   * the page is refetching. When a new debounced query/chip search is in flight and has not returned yet, previous
   * retained groups stay visible (dimmed) ONLY when they belong to the same Space/scope so switching Spaces never
   * flashes stale hits.
   */
  const scopeMatchesStored = groupsScope === scope.scopeKey
  const exactStoredMatch =
    storedGroups.length > 0 &&
    scopeMatchesStored &&
    groupsQuery === debounced &&
    sameCategories(groupsCategories, debouncedCats)
  const showingStored = searching && !base.data && !base.error && storedGroups.length > 0 && scopeMatchesStored
  const display = showingStored
    ? storedGroups.map((group) => ({
        category: group.category,
        group,
        more: undefined,
        stale: pending || !exactStoredMatch || base.isFetching,
      }))
    : debouncedCats.map((c) => {
        const m = more[moreCats.indexOf(c)]
        const group = m?.data?.groups[0] ?? base.data?.groups.find((g) => g.category === c)
        return { category: c, group, more: m, stale: pending || (m?.data ? m.isFetching : base.isFetching) }
      })

  // Persist resolved groups into the retained store so unmount/remount and chip debouncing always have them.
  const moreUpdatedAt = more.map((m) => m.dataUpdatedAt).join(',')
  useEffect(() => {
    if (!active || !searching || !base.data) return
    const resolved = debouncedCats.flatMap((c) => {
      const m = more[moreCats.indexOf(c)]
      const g = m?.data?.groups[0] ?? base.data?.groups.find((x) => x.category === c)
      return g ? [g] : []
    })
    setGroups(resolved, base.dataUpdatedAt || Date.now(), debounced, debouncedCats, scope.scopeKey)
    // eslint-disable-next-line react-hooks/exhaustive-deps -- sync whenever fetched search groups update
  }, [active, searching, base.data, base.dataUpdatedAt, debounced, debouncedCats, moreUpdatedAt, scope.scopeKey])

  // Restore saved scroll position once results (live or retained) are rendered.
  const hasDisplayResults = Boolean(base.data) || showingStored
  useEffect(() => {
    if (pendingScroll.current === null || !listRef.current) return
    if (debounced !== '' && !hasDisplayResults) return
    listRef.current.scrollTop = pendingScroll.current
    pendingScroll.current = null
  }, [debounced, hasDisplayResults, restoreGeneration])

  const select = (next: SearchCategory[]) => {
    setRemembered(next)
  }

  const navigateDestination = (dest: SearchDestination) => {
    switch (dest.category) {
      case 'sessions':
        return navigate({
          to: '/c/$session',
          params: { session: dest.session },
          search: dest.seq === null ? {} : { seq: dest.seq },
        })
      case 'artifacts':
        return navigate({ to: '/artifacts/$callId', params: { callId: dest.callId } })
      case 'knowledge':
        return navigate({ to: '/knowledge/$', params: { _splat: dest.id }, search: {} })
      case 'knowledge_history':
        return navigate({
          to: '/knowledge/$',
          params: { _splat: dest.id },
          search: dest.snapshot === null ? { change: dest.commit } : { change: dest.commit, snapshot: dest.snapshot },
        })
      case 'notes':
        return navigate({ to: '/notes/$id', params: { id: dest.id }, search: {}, hash: dest.block })
      case 'meetings':
        return navigate({ to: '/meetings/$id', params: { id: dest.id } })
      case 'sources':
        return navigate({ to: '/sources/$id', params: { id: dest.id }, search: {}, hash: dest.block })
      case 'notebooks':
        return navigate({ to: '/notebooks/$id', params: { id: dest.id }, search: {} })
      case 'terminals':
        return navigate({
          to: '/terminals/$id',
          params: { id: dest.id },
          hash:
            dest.commandSeq != null ? `cmd-${dest.commandSeq}` : dest.line != null ? `L${dest.line}` : undefined,
        })
    }
  }

  const go = (dest: SearchDestination, meta?: { project?: string | null; title?: string }) => {
    const view: SearchView = {
      query: debounced,
      categories: debouncedCats,
      limits,
      groups: display.flatMap((d) => (d.group ? [d.group] : [])),
      at: base.dataUpdatedAt || groupsAt || Date.now(),
      selected,
      scroll: listRef.current?.scrollTop ?? useSearchState.getState().scroll,
      scopeKey: scope.scopeKey,
      everywhere,
    }
    leave(view, { query: debounced, destination: dest })
    onActivate?.()
    if (mode === 'dialog') onClose?.()
    const performOpen = () => {
      if (mode === 'pane') {
        // Sessions are intercepted by ViewTile into the outer workspace chat pane; all other views open in another pane
        // so the Search pane stays visible with its retained state intact.
        if (dest.category === 'sessions') return navigateDestination(dest)
        return openResultInPane(dest, selfLeaf) ? undefined : navigateDestination(dest)
      }
      return navigateDestination(dest)
    }
    openAcrossLenses(
      destinationTarget(dest, { project: meta?.project, title: meta?.title, open: performOpen }),
      { navigate: (href) => navigate({ href }) },
    )
  }

  const flush = () => {
    if (!pending) return
    if (queryPending) {
      queue.cancel()
      if (query === '') clearQuery()
      else setDebouncedQuery(query)
    }
    if (catsPending) {
      clearTimeout(chipTimer.current)
      chipTimer.current = undefined
      setDebouncedCategories(cats)
    }
  }

  const allSelected = cats.length === CATEGORIES.length
  const settled = searching && !pending && !!base.data && more.every((m) => m.data || m.error)
  const hits = display.reduce((n, d) => n + (d.group?.page.hits.length ?? 0), 0) + matchingTasks.length + matchingItems.length
  const complete = display.every((d) => d.group?.page.state === 'ready' && d.group.page.coverage === 'complete')
  const announce = !settled
    ? ''
    : display
        .map((d) => `${CATEGORY_LABEL[d.category]}: ${d.group ? status(d.group.page) : 'no answer'}`)
        .join('. ')

  const headerControls: SearchHeaderControls = {
    refreshing,
    help,
    cats,
    onRefresh: () => void refresh(cats),
    onToggleHelp: () => setHelp((h) => !h),
  }

  const showInlineChipsAlways = mode === 'pane'

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {renderHeader?.(headerControls)}
      <Command
        label="Search"
        shouldFilter={false}
        loop
        disablePointerSelection
        value={selected}
        onValueChange={setSelected}
        className="min-h-0 flex-1 rounded-none bg-transparent"
      >
        <div className="flex min-h-11 shrink-0 items-center gap-2 border-b px-3">
          <Search className="size-4 shrink-0 opacity-50" aria-hidden />
          <CommandPrimitive.Input
            ref={inputRef}
            value={dict.shown}
            readOnly={dict.dictating}
            onValueChange={setTyped}
            onCompositionStart={() => setComposing(true)}
            onCompositionEnd={() => setComposing(false)}
            onKeyDown={(e) => {
              // Home/End edit the query (cmdk would jump rows); Enter first flushes pending edits/chip toggles and never
              // opens a row from the previous search.
              if (e.key === 'Home' || e.key === 'End') e.stopPropagation()
              if (e.key === 'Enter' && pending && !e.nativeEvent.isComposing) {
                e.stopPropagation()
                flush()
              }
            }}
            placeholder="Search…"
            aria-label="Search query"
            aria-invalid={tooLong || undefined}
            aria-describedby="search-query-hint"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            className="h-11 w-full bg-transparent text-base outline-hidden placeholder:text-muted-foreground md:text-sm"
          />
          {typed !== '' && (
            <Button
              variant="ghost"
              size="sm"
              aria-label="Clear query"
              className="pointer-coarse:min-h-11"
              onClick={() => {
                queue.clear()
                clearQuery()
                inputRef.current?.focus()
              }}
            >
              Clear
            </Button>
          )}
          {voice && (
            <Button
              variant="ghost"
              className={cn(
                'shrink-0 rounded-full',
                dict.dictating ? 'h-8 w-20 bg-transparent p-0' : 'size-8',
                dict.reason && !dict.dictating && 'opacity-50',
              )}
              aria-label={dict.dictating ? 'Stop dictation' : 'Dictate'}
              aria-disabled={dict.reason !== null && !dict.dictating}
              title={dict.reason ?? undefined}
              onClick={dict.toggle}
            >
              {dict.dictating ? <VoiceWave state="listening" source={dictSource} label="Dictation level" className="h-6 w-16" /> : <Mic className="size-4" />}
            </Button>
          )}
        </div>
        {/* Source controls: fixed order & fixed per-chip indicator width so toggling never shifts chips. Keydown does not reach cmdk's root. */}
        <div
          data-search-chips=""
          className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-2"
          onKeyDown={(e) => e.stopPropagation()}
        >
          {showScopeToggle && (
            <ToggleGroup
              type="single"
              value={everywhere ? 'everywhere' : 'space'}
              onValueChange={(v) => {
                if (!v) return
                setEverywhere(v === 'everywhere')
              }}
              aria-label="Search scope"
              className="mr-1 rounded-full border border-border-subtle p-0.5"
            >
              <ToggleGroupItem
                value="space"
                data-testid="search-scope-space"
                className="h-7 rounded-full px-2.5 text-xs font-medium text-fg-secondary data-[state=on]:bg-accent data-[state=on]:text-foreground"
              >
                {activeLens.name}
              </ToggleGroupItem>
              <ToggleGroupItem
                value="everywhere"
                data-testid="search-scope-everywhere"
                className="h-7 rounded-full px-2.5 text-xs font-medium text-fg-secondary data-[state=on]:bg-accent data-[state=on]:text-foreground"
              >
                Everywhere
              </ToggleGroupItem>
            </ToggleGroup>
          )}
          <span id="search-in" className="shrink-0 text-xs text-fg-tertiary">
            Search in
          </span>
          {!showInlineChipsAlways && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button variant="outline" size="sm" className="md:hidden">
                  {allSelected ? 'All' : cats.length === 0 ? 'Nothing' : cats.map((c) => CATEGORY_LABEL[c]).join(', ')}
                  <ChevronDown aria-hidden />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start">
                <DropdownMenuCheckboxItem
                  checked={allSelected}
                  onSelect={(e) => e.preventDefault()}
                  onCheckedChange={() => {
                    if (!allSelected) select([...CATEGORIES])
                  }}
                >
                  All
                </DropdownMenuCheckboxItem>
                <DropdownMenuSeparator />
                {CATEGORIES.map((c) => (
                  <DropdownMenuCheckboxItem
                    key={c}
                    checked={cats.includes(c)}
                    onSelect={(e) => e.preventDefault()}
                    onCheckedChange={(on) => select(canonical(on ? [...cats, c] : cats.filter((x) => x !== c)))}
                  >
                    {CATEGORY_LABEL[c]}
                  </DropdownMenuCheckboxItem>
                ))}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
          <button
            type="button"
            aria-pressed={allSelected}
            onClick={() => {
              if (!allSelected) select([...CATEGORIES])
            }}
            className={cn(chip(allSelected), showInlineChipsAlways ? 'inline-flex' : 'hidden md:inline-flex')}
          >
            <ChipMark on={allSelected} />
            All
          </button>
          <ToggleGroup
            type="multiple"
            aria-labelledby="search-in"
            value={cats}
            onValueChange={(v) => select(canonical(v as SearchCategory[]))}
            spacing={2}
            className={cn('flex-wrap', showInlineChipsAlways ? 'flex' : 'hidden md:flex')}
          >
            {CATEGORIES.map((c) => {
              const on = cats.includes(c)
              const d = display.find((x) => x.category === c)
              const failed = d?.group && d.group.page.state !== 'ready' && d.group.page.state !== 'indexing'
              return (
                <ToggleGroupItem
                  key={c}
                  value={c}
                  aria-label={CATEGORY_LABEL[c]}
                  aria-describedby={failed ? `search-state-${c}` : undefined}
                  className={chip(on)}
                >
                  <ChipMark on={on} />
                  {CATEGORY_LABEL[c]}
                </ToggleGroupItem>
              )
            })}
          </ToggleGroup>
        </div>
        {refreshError && (
          <div role="alert" className="shrink-0 border-b px-3 py-2 text-xs text-destructive">
            Refresh failed: {refreshError}
          </div>
        )}
        {help && (
          <div id="search-help" className="shrink-0 space-y-1 border-b px-3 py-2 text-xs text-fg-secondary">
            <p>
              Fuzzy by default; space separates terms. <code>'exact</code>, <code>^prefix</code>,{' '}
              <code>suffix$</code>, <code>!not</code>. Smart case: lowercase matches any case.
            </p>
            <p>
              Each term matches one candidate text at a time: a title, one message, one artifact body, or one
              side of a knowledge change. <code>!old</code> excludes candidates containing “old”, not every record
              that mentions it somewhere.
            </p>
            <p>
              Knowledge is synced when search opens; edits made while it stays open need Refresh. Artifacts and
              history index on first use.
            </p>
          </div>
        )}
        <div id="search-query-hint" className="sr-only">
          Fuzzy match; 'exact, ^prefix, suffix$, !not. Each term applies to one title or one body at a time.
        </div>
        <div aria-live="polite" className="sr-only">
          {announce}
        </div>
        <CommandList
          ref={listRef}
          onScroll={(e) => setScroll(e.currentTarget.scrollTop)}
          className="max-h-none min-h-0 flex-1 overscroll-contain md:min-h-[200px]"
          aria-busy={searching && (base.isFetching || pending)}
        >
          {debouncedCats.length === 0 ? (
            <Notice>Select at least one category.</Notice>
          ) : tooLong ? (
            <Notice tone="error">Query is longer than {MAX_QUERY_CHARS} characters.</Notice>
          ) : debounced === '' ? (
            <>
              <Notice>Type to search {debouncedCats.map((c) => CATEGORY_LABEL[c].toLowerCase()).join(', ')}.</Notice>
              {debouncedCats.includes('sessions') && scopedRecent.length > 0 && (
                <CommandGroup heading="Recent sessions · not matches">
                  {scopedRecent.slice(0, RECENT).map((s) => (
                    <CommandItem
                      key={s.id}
                      value={`recent:${s.id}`}
                      disabled={pending}
                      onSelect={() =>
                        go(
                          { category: 'sessions', session: s.id, seq: null },
                          { project: s.project ?? null, title: chatName(s) },
                        )
                      }
                      className="min-h-11 gap-3"
                    >
                      <MessageSquare aria-hidden />
                      <span className="min-w-0 flex-1 truncate">
                        {s.name ? `↳ ${s.name}` : chatName(s)}
                        {s.archived && <Archived />}
                      </span>
                      <span className="text-xs text-fg-tertiary">{ago(s.updated_at)}</span>
                    </CommandItem>
                  ))}
                </CommandGroup>
              )}
              {machines.length > 0 && (
                <CommandGroup heading="New chat on">
                  {machines.map((m) => (
                    <CommandItem
                      key={m.id}
                      value={`new-chat-on:${m.id}`}
                      disabled={!m.online}
                      onSelect={() => {
                        if (mode === 'dialog') onClose?.()
                        openNewChatOn(navigate, m.id)
                      }}
                      className="min-h-11 gap-3"
                    >
                      <SquarePen aria-hidden />
                      <span className="min-w-0 flex-1 truncate">New chat on {m.name}</span>
                      <span className="text-xs text-fg-tertiary">{m.status}</span>
                    </CommandItem>
                  ))}
                </CommandGroup>
              )}
            </>
          ) : base.error ? (
            <Notice tone="error">
              Search failed: {errorText(base.error)}
              <Button variant="outline" size="sm" className="ml-2" onClick={() => void base.refetch()}>
                Retry
              </Button>
            </Notice>
          ) : !base.data && !showingStored ? (
            <Notice>Searching…</Notice>
          ) : (
            <>
              {settled && hits === 0 && (
                <Notice>
                  {complete
                    ? 'No matches in selected categories.'
                    : 'No matches shown; some selected content was not searched.'}
                </Notice>
              )}
              {matchingTasks.length > 0 && (
                <CommandGroup heading="Tasks">
                  {matchingTasks.map((t) => {
                    const target = t.key ?? t.id
                    return (
                      <CommandItem
                        key={`tasks:${t.id}`}
                        value={`tasks:${t.id}`}
                        disabled={pending}
                        onSelect={() => {
                          onActivate?.()
                          if (mode === 'dialog') onClose?.()
                          const href = `/tasks/${encodeURIComponent(target)}`
                          if (mode === 'pane') {
                            const opened = openViewTile({ path: href })
                            if (opened) {
                              usePanes.getState().select(tileLeaf(opened))
                              return
                            }
                          }
                          void navigate({ to: '/tasks/$id', params: { id: target } })
                        }}
                        className="min-h-11 gap-2.5"
                      >
                        <CheckSquare className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
                        {t.key && (
                          <span data-slot="task-key" className="shrink-0 rounded bg-layer-2 px-1.5 py-px font-mono text-xs font-medium text-fg-secondary">
                            {t.key}
                          </span>
                        )}
                        <span className="min-w-0 flex-1 truncate">{t.title}</span>
                        <span className="shrink-0 text-xs text-fg-tertiary">{t.state}</span>
                      </CommandItem>
                    )
                  })}
                </CommandGroup>
              )}
              {matchingItems.length > 0 && (
                <CommandGroup heading="Items">
                  {matchingItems.map((it) => {
                    const target = it.key ?? it.id
                    return (
                      <CommandItem
                        key={`items:${it.id}`}
                        value={`items:${it.id}`}
                        disabled={pending}
                        onSelect={() => {
                          onActivate?.()
                          if (mode === 'dialog') onClose?.()
                          void navigate({ to: '/tasks', search: { view: 'items', q: target } })
                        }}
                        className="min-h-11 gap-2.5"
                      >
                        <FolderKanban className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
                        {it.key && (
                          <span data-slot="item-key" className="shrink-0 rounded bg-layer-2 px-1.5 py-px font-mono text-xs font-medium text-fg-secondary">
                            {it.key}
                          </span>
                        )}
                        <span className="min-w-0 flex-1 truncate">{it.name}</span>
                        <span className="shrink-0 text-xs text-fg-tertiary">{it.status}</span>
                      </CommandItem>
                    )
                  })}
                </CommandGroup>
              )}
              {display.map(({ category, group, more: m, stale }) =>
                group ? (
                  <Group
                    key={category}
                    group={group}
                    stale={stale}
                    limit={limits[category]}
                    loadingMore={!!m && !m.data && !m.error}
                    moreError={m?.error ? errorText(m.error) : null}
                    refreshing={!!refreshing?.includes(category)}
                    onMore={() => setLimits((l) => ({ ...l, [category]: NEXT_LIMIT[l[category]] ?? l[category] }))}
                    onRetryMore={() => void m?.refetch()}
                    onRetry={() => void refresh([category])}
                    onOpen={go}
                    onAttach={
                      currentChat
                        ? (ref) => {
                            attachTo(currentChat, ref)
                            if (mode === 'dialog') onClose?.()
                          }
                        : undefined
                    }
                  />
                ) : (
                  <Section key={category} category={category} state="No answer for this category." />
                ),
              )}
            </>
          )}
        </CommandList>
      </Command>
      <div className={cn('shrink-0 items-center gap-x-3 border-t px-3 py-2 text-xs text-fg-tertiary', showInlineChipsAlways ? 'flex' : 'hidden md:flex')}>
        <Button
          variant="ghost"
          size="sm"
          disabled={refreshing !== null || cats.length === 0}
          aria-busy={refreshing !== null}
          aria-label={refreshing ? 'Refreshing search sources' : 'Refresh search sources'}
          onClick={() => void refresh(cats)}
        >
          <RefreshCw className={cn('size-3.5', refreshing && 'motion-safe:animate-spin')} aria-hidden />
          {refreshing ? 'Refreshing…' : 'Refresh'}
        </Button>
        {refreshing?.includes('knowledge') && (
          <span className="truncate text-xs text-fg-tertiary" role="status">
            Updating knowledge…
          </span>
        )}
        <span className="ml-auto">Arrow keys · Enter open</span>
        <Button variant="ghost" size="sm" aria-expanded={help} aria-controls="search-help" onClick={() => setHelp((h) => !h)}>
          Search help
        </Button>
      </div>
    </div>
  )
}

/** Fixed-width leading indicator inside each category chip so toggling never changes chip width or reflows the row. */
function ChipMark({ on }: { on: boolean }) {
  return (
    <span className="inline-flex size-3.5 shrink-0 items-center justify-center" aria-hidden>
      {on ? <Check className="size-3.5" /> : <span className="size-2.5 rounded-full border border-current opacity-35" />}
    </span>
  )
}

const chip = (on: boolean) =>
  cn(
    'inline-flex h-8 shrink-0 items-center gap-1 rounded-full border px-3 text-xs font-medium transition-colors pointer-coarse:min-h-11 focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:outline-none data-[state=on]:bg-accent data-[state=on]:text-accent-foreground',
    on ? 'border-fg-accent bg-accent text-foreground' : 'border-border-subtle text-fg-secondary hover:bg-accent/60',
  )

function Group({
  group,
  stale,
  limit,
  loadingMore,
  moreError,
  refreshing,
  onMore,
  onRetryMore,
  onRetry,
  onOpen,
  onAttach,
}: {
  group: SearchGroup
  stale: boolean
  limit: number
  loadingMore: boolean
  moreError: string | null
  refreshing: boolean
  onMore(): void
  onRetryMore(): void
  onRetry(): void
  onOpen(dest: SearchDestination, meta?: { project?: string | null; title?: string }): void
  /** Present while a chat is open: the row action that attaches the hit to it (66 §7.8). */
  onAttach?(ref: AttachRef): void
}) {
  const { category, page } = group
  if (page.state !== 'ready') {
    return (
      <Section category={category} state={status(page)}>
        <Notices notices={page.notices} />
        {page.state === 'error' && (
          <div className="px-2 pb-2">
            <Button variant="outline" size="sm" onClick={onRetry} disabled={refreshing}>
              {refreshing ? 'Retrying…' : 'Retry'}
            </Button>
          </div>
        )}
        {page.state === 'indexing' && (
          <p className="px-2 pb-2 text-xs text-fg-tertiary" role="status">
            Indexing {CATEGORY_LABEL[category].toLowerCase()}; results appear when it finishes.
          </p>
        )}
      </Section>
    )
  }
  const Icon = ICON[category]
  const harnessWide = category === 'knowledge' || category === 'knowledge_history'
  const heading = `${CATEGORY_LABEL[category]}${harnessWide ? ' · Harness-wide' : ''} · ${status(page)}${page.coverage === 'partial' ? ' · some content not searched' : ''}${refreshing ? ' · updating…' : ''}`
  const atCap = !(limit in NEXT_LIMIT)
  return (
    <CommandGroup heading={heading} className={cn('pt-2', stale && 'opacity-50')}>
      <Notices notices={page.notices} />
      {items(group).map((it) => (
        <CommandItem
          key={it.key}
          value={it.key}
          disabled={stale}
          onSelect={() => onOpen(it.dest, { project: it.project, title: it.title })}
          className="group/hit min-h-11 items-start gap-3 py-2"
        >
          <Icon className="mt-0.5" aria-hidden />
          {it.node}
          {onAttach && (
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={`Attach ${it.ref.title} to current chat`}
              title="Attach to current chat"
              className="shrink-0 opacity-0 group-data-[selected=true]/hit:opacity-100 hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100"
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation()
                onAttach(it.ref)
              }}
            >
              <Paperclip />
            </Button>
          )}
        </CommandItem>
      ))}
      {page.has_more && (
        <div className="px-2 pt-1 pb-2 text-xs text-fg-tertiary">
          {atCap ? (
            'More matches; refine your query or categories.'
          ) : moreError ? (
            <>
              Show more failed: {moreError}
              <Button variant="outline" size="sm" className="ml-2" onClick={onRetryMore}>
                Retry
              </Button>
            </>
          ) : (
            <Button
              variant="outline"
              size="sm"
              className="pointer-coarse:min-h-11"
              disabled={loadingMore || stale}
              aria-busy={loadingMore}
              onClick={onMore}
            >
              {loadingMore ? 'Loading more…' : 'Show more'}
            </Button>
          )}
        </div>
      )}
    </CommandGroup>
  )
}

/** Title, up to two snippet lines and muted provenance; renders text only, never snippet HTML. */
function Lines({ title, snippet, meta }: { title: ReactNode; snippet: ReactNode; meta: (string | null)[] }) {
  return (
    <div className="min-w-0 flex-1">
      <div className="truncate text-sm">{title}</div>
      {snippet && <div className="line-clamp-2 text-xs break-words text-fg-secondary">{snippet}</div>}
      <div className="truncate text-xs text-fg-tertiary">{meta.filter(Boolean).join(' · ')}</div>
    </div>
  )
}

/** A session hit's highlighted text without a leading Slack marker (172); a marker-only text as its label. */
function SessionSnippet({ text, ranges }: { text: string; ranges: MatchRange[] }) {
  const s = stripSnippet(text, ranges)
  return s.text.trim() ? <Snippet text={s.text} ranges={s.ranges} /> : previewText(text)
}

function SessionRow({ hit }: { hit: SearchHit }) {
  // 183 R2: a wrapper-seeded title is shown cleaned, never highlighted raw.
  const raw = hit.title.trimStart().startsWith('<message ')
  const title = hit.kind === 'title' && !raw ? <SessionSnippet text={hit.snippet} ranges={hit.ranges} /> : previewText(cleanTitle(hit.title))
  return (
    <Lines
      title={
        <>
          {title}
          {hit.archived && <Archived />}
        </>
      }
      snippet={hit.kind === 'message' ? <SessionSnippet text={hit.snippet} ranges={hit.ranges} /> : null}
      meta={[
        hit.kind === 'title' ? 'title' : hit.role,
        hit.matches > 1 ? `${hit.matches} matching messages` : '',
        ago(hit.updated_at),
        hit.context_removed ? 'Removed from context' : '',
      ]}
    />
  )
}

const FIELD: Record<string, string> = { content: 'Content match', source: 'Source match' }

function ArtifactRow({ hit }: { hit: ArtifactSearchHit }) {
  const a = hit.artifact
  const m = hit.match
  // The sidebar keeps `list_sessions` warm; a chat the cache lacks shows no provenance rather than an id.
  const chat = useQueryClient().getQueryData<SessionSummary[]>(queryKeys.sessions)?.find((s) => s.id === a.session)
  // A title hit is shown highlighted in the title line itself; anything else keeps the title and shows the match below.
  const titled = m.field === 'title'
  return (
    <Lines
      title={titled ? <Snippet text={m.snippet} ranges={m.ranges} /> : a.title || a.name}
      snippet={titled ? null : <Snippet text={m.snippet} ranges={m.ranges} />}
      meta={[
        a.name,
        a.kind,
        `v${a.version}`,
        chat ? `in "${chatName(chat)}"` : '',
        ago(new Date(Number(a.created_at) * 1000).toISOString()),
        FIELD[m.field] ?? 'Metadata match',
        hit.content_coverage === 'metadata_only' ? 'Content not searchable' : '',
      ]}
    />
  )
}

function ConceptRow({ hit }: { hit: ConceptSearchHit }) {
  const m = hit.match
  return (
    <Lines
      title={hit.meta.title}
      snippet={<Snippet text={m.snippet} ranges={m.ranges} />}
      meta={[hit.meta.id, hit.meta.type, hit.meta.tags.join(', '), m.field === 'body' ? '' : 'Metadata match']}
    />
  )
}

const SIDE = { before: 'Before change', after: 'After change', metadata: 'Metadata match' } as const

function HistoryRow({ hit }: { hit: HistorySearchHit }) {
  const m = hit.match
  return (
    <Lines
      title={hit.title}
      snippet={<Snippet text={m.snippet} ranges={m.ranges} />}
      meta={[hit.id, hit.status, hit.commit.slice(0, 8), ago(hit.time), hit.message, SIDE[hit.side]]}
    />
  )
}

function NoteRow({ hit }: { hit: NoteSearchHit }) {
  const m = hit.match
  const titled = m.field === 'title'
  return (
    <Lines
      title={titled ? <Snippet text={m.snippet} ranges={m.ranges} /> : hit.doc.title || 'Untitled note'}
      snippet={titled ? null : <Snippet text={m.snippet} ranges={m.ranges} />}
      meta={['note', hit.heading && hit.heading !== m.snippet ? hit.heading : '', ago(new Date(Number(hit.doc.updated_ms)).toISOString())]}
    />
  )
}

/** 144 §7.4: one block of a source or a notebook description — title row or the block's snippet under its heading. */
function BlockRow({ hit, kind }: { hit: BlockHit; kind: 'source' | 'notebook' }) {
  const m = hit.match
  const titled = m.field === 'title'
  return (
    <Lines
      title={titled ? <Snippet text={m.snippet} ranges={m.ranges} /> : hit.title || `Untitled ${kind}`}
      snippet={titled ? null : <Snippet text={m.snippet} ranges={m.ranges} />}
      meta={[kind, hit.heading && hit.heading !== m.snippet ? hit.heading : '', hit.notebooks.length > 1 ? `in ${hit.notebooks.length} notebooks` : '']}
    />
  )
}

function MeetingRow({ hit }: { hit: MeetingSearchHit }) {
  const m = hit.match
  const mt = hit.meeting
  const titled = m.field === 'title'
  const title = mt.title || mt.process_name
  return (
    <Lines
      title={titled ? <Snippet text={m.snippet} ranges={m.ranges} /> : title}
      snippet={titled ? null : <Snippet text={m.snippet} ranges={m.ranges} />}
      meta={[
        'meeting',
        ago(mt.started_at),
        mt.duration_ms === null ? '' : `${Math.round(Number(mt.duration_ms) / 60000)} min`,
        typeof mt.state === 'string' ? mt.state : 'Post',
      ]}
    />
  )
}

const TERMINAL_KIND_LABEL: Record<TerminalKind, string> = {
  agent_pty: 'agent PTY',
  owner_pty: 'owner terminal',
  shell_job: 'shell job',
}

function TerminalRow({ hit }: { hit: TerminalSearchHit }) {
  return (
    <Lines
      title={hit.name || hit.command}
      snippet={hit.snippet ? <Snippet text={hit.snippet} ranges={hit.ranges} /> : null}
      meta={[
        TERMINAL_KIND_LABEL[hit.kind],
        hit.engine || 'local',
        hit.command_seq != null ? `cmd #${hit.command_seq}` : '',
        hit.exit ?? hit.state,
        hit.cwd,
        ago(new Date(Number(hit.started_ms)).toISOString()),
        !hit.is_local_transcript ? 'replicated summary' : '',
      ]}
    />
  )
}
