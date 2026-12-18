import { useMutation, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useRouterState } from '@tanstack/react-router'
import {
  observeElementRect as defaultObserveElementRect,
  useVirtualizer,
  type Virtualizer,
} from '@tanstack/react-virtual'
import {
  AppWindow,
  Archive,
  Copy,
  ExternalLink,
  FileText,
  LayoutGrid,
  Layers,
  List as ListIcon,
  Loader2,
  Mic,
  MoreHorizontal,
  Newspaper,
  Notebook,
  Paperclip,
  Plus,
  Presentation,
  RotateCcw,
  Sparkles,
  StickyNote,
  Terminal,
  Trash2,
  type LucideIcon,
} from 'lucide-react'
import {
  type CSSProperties,
  memo,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { useCreateDeck } from '@/components/decks/useDeckLive'
import { useCanRecord } from '@/components/meeting/MeetingList'
import { SidebarLead } from '@/components/nav/SectionBand'
import { useCreateNotebook } from '@/components/notebooks/useNotebooks'
import { ChatPicker } from '@/components/notes/ChatPicker'
import { createNote } from '@/components/notes/create'
import {
  createUserTerminal,
  formatTerminalError,
  terminalNodes,
} from '@/components/sidebar/CreateTerminal'
import { ProjectIcon } from '@/components/sidebar/ProjectStyle'
import { useInsideTile } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { useSidebar } from '@/components/ui/sidebar'
import { useCreateWhiteboard } from '@/components/whiteboard/useWhiteboards'
import type { AttachRef } from '@/lib/attach'
import { isMacDesktop } from '@/lib/hotkeys'
import { notify as toast } from '@/lib/notify'
import { useOnboarding } from '@/lib/onboarding/state'
import { colorFor, iconFor } from '@/lib/project-style'
import { queryKeys, useApi } from '@/lib/rpc'
import { cornerPad } from '@/lib/sidebar-corner'
import { fullAt } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { DocSummary, ProjectStyle } from '@/rpc/bindings/method.agent.output'
import {
  applyLibraryFilter,
  clearSubTokens,
  clearTypeTokens,
  defaultLibraryRegistry,
  type FilterToken,
  filterFromSearch,
  filterToSearch,
  formatRelativeUpdated,
  getSubTypesForTypes,
  INITIAL_FILTER_STATE,
  type LibraryFilterState,
  type LibrarySort,
  readFilterValues,
  setProjectToken,
  setUpdatedToken,
  toggleSubToken,
  toggleTypeToken,
  typeMeta,
  UPDATED_PRESETS,
} from './libraryFilter'
import { LibraryOmnibox } from './LibraryOmnibox'
import { rememberLibraryReturn, validateLibrarySearch } from './origin'
import { type LibraryRow, rowKey } from './librarySources'
import { ScrollableChipRow } from './ScrollableChipRow'
import { useLibraryItems } from './useLibraryItems'
import { WebArchiveGrid } from './WebArchiveGrid'
import { webArchiveRpc } from '@/components/webarchive/types'
import type { WebArchiveListItem } from '@/components/webarchive/types'

/** Derived icon lookup per registered `LibrarySource` type. */
let typeIconsCache: Readonly<Record<string, LucideIcon>> | undefined
export const typeIcons = (): Readonly<Record<string, LucideIcon>> =>
  (typeIconsCache ??= Object.fromEntries(Object.entries(typeMeta()).map(([type, meta]) => [type, meta.icon])))

const FALLBACK_TINT = 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]'
const ALL_VALUE = '__all__'
const EMPTY_PROJECT_STYLES: Readonly<Record<string, ProjectStyle>> = {}

/** Fixed row height (py-2 + size-7 badge + 1px hairline) used by the virtualizer. */
export const LIBRARY_ROW_HEIGHT = 44
const INITIAL_VIEWPORT = { width: 800, height: 600 }

function observeListRect(
  instance: Virtualizer<HTMLDivElement, Element>,
  cb: (rect: { width: number; height: number }) => void,
) {
  return defaultObserveElementRect(instance, (rect) => {
    // In layout-less test environments (jsdom), getBoundingClientRect reports 0×0; fall back to
    // the initial viewport estimate so the windowed slice still renders and stays bounded.
    if (rect.height === 0 && rect.width === 0) {
      cb(INITIAL_VIEWPORT)
    } else {
      cb(rect)
    }
  })
}

/** Lightweight project glyph backed by the hoisted `projectStyles` map (no per-row `useQuery`). */
function RowProjectIcon({ style, className }: { style: ProjectStyle | undefined; className?: string }) {
  const Icon = iconFor(style?.icon)
  return <Icon className={cn('shrink-0', colorFor(style?.color), className)} aria-hidden />
}

/**
 * Lazy row overflow menu: renders a plain lightweight button while closed and only mounts Radix
 * `DropdownMenu` + items when opened, avoiding hundreds/thousands of mounted menu portals.
 */
function RowOverflowMenu({
  item,
  deletePending,
  onOpen,
  onAttach,
  onDelete,
}: {
  item: LibraryRow
  deletePending: boolean
  onOpen: (item: LibraryRow) => void
  onAttach: (ref: AttachRef) => void
  onDelete: (item: LibraryRow) => void
}) {
  const [open, setOpen] = useState(false)

  const triggerClass =
    'inline-flex size-7 items-center justify-center rounded-md text-fg-secondary opacity-0 hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none group-hover:opacity-100 focus:opacity-100 data-[state=open]:opacity-100 pointer-coarse:opacity-100'

  if (!open) {
    return (
      <button
        type="button"
        aria-label={`Actions for ${item.title}`}
        aria-haspopup="menu"
        aria-expanded={false}
        onClick={() => setOpen(true)}
        className={triggerClass}
      >
        <MoreHorizontal className="size-4" aria-hidden />
      </button>
    )
  }

  const attachRef = item.attachRef ?? null
  const allowPopout = Boolean(item.popout)
  const allowDelete = Boolean(item.onDelete)

  return (
    <DropdownMenu open={open} onOpenChange={setOpen}>
      <DropdownMenuTrigger asChild>
        <button type="button" aria-label={`Actions for ${item.title}`} className={triggerClass}>
          <MoreHorizontal className="size-4" aria-hidden />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem onSelect={() => onOpen(item)}>
          <ExternalLink /> Open
        </DropdownMenuItem>
        {allowPopout && (
          <DropdownMenuItem onSelect={() => item.popout?.()}>
            <AppWindow /> Open in new window
          </DropdownMenuItem>
        )}
        {attachRef && (
          <DropdownMenuItem onSelect={() => onAttach(attachRef)}>
            <Paperclip /> Attach to chat…
          </DropdownMenuItem>
        )}
        {item.copyIdToast && (
          <DropdownMenuItem
            onSelect={() => {
              void navigator.clipboard?.writeText(item.id)
              toast(item.copyIdToast!)
            }}
          >
            <Copy /> Copy ID
          </DropdownMenuItem>
        )}
        {allowDelete && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" disabled={deletePending} onSelect={() => onDelete(item)}>
              <Trash2 /> Delete
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

interface LibraryRowItemProps {
  item: LibraryRow
  itemKey: string
  top: number
  now: number
  projectStyle: ProjectStyle | undefined
  deletePending: boolean
  onOpen: (item: LibraryRow) => void
  onSelectProject: (project: string) => void
  onAttach: (ref: AttachRef) => void
  onDelete: (item: LibraryRow) => void
}

const LibraryRowItem = memo(function LibraryRowItem({
  item,
  itemKey,
  top,
  now,
  projectStyle,
  deletePending,
  onOpen,
  onSelectProject,
  onAttach,
  onDelete,
}: LibraryRowItemProps) {
  const meta = typeMeta()[item.type]
  const Icon = meta?.icon ?? FileText
  const singular = meta?.singular ?? item.type
  const tint = meta?.tint ?? FALLBACK_TINT
  const rowStyle: CSSProperties = {
    position: 'absolute',
    top: 0,
    left: 0,
    width: '100%',
    transform: `translateY(${top}px)`,
  }

  return (
    <li
      style={rowStyle}
      data-library-row={itemKey}
      data-library-type={item.type}
      data-library-sub={item.sub || undefined}
      className="group grid h-[44px] grid-cols-[28px_minmax(0,1fr)_auto_32px] items-center gap-2.5 border-b border-border-subtle/70 px-3 [contain:content] hover:bg-layer-2/70 @md:grid-cols-[28px_minmax(0,1.5fr)_110px_76px_32px] @xl:grid-cols-[28px_minmax(0,1.5fr)_minmax(0,1fr)_120px_76px_32px]"
    >
      {/* Type icon badge */}
      <span
        title={singular}
        className={cn('inline-flex size-7 shrink-0 items-center justify-center rounded-md', tint)}
      >
        {item.busy ? <Loader2 className="size-3.5 animate-spin" aria-hidden /> : <Icon className="size-3.5" aria-hidden />}
      </span>

      {/* Clickable title + small type & status pills */}
      <button
        type="button"
        onClick={() => onOpen(item)}
        className="flex min-w-0 items-center gap-2 text-left outline-none focus-visible:underline"
      >
        <span className="min-w-0 truncate text-[13px] font-medium text-foreground">{item.title}</span>
        <span className="shrink-0 rounded-full border border-border-subtle bg-layer-1 px-1.5 py-0.5 text-[10.5px] leading-none text-fg-secondary">
          {item.sub && item.sub !== item.type ? `${singular} · ${item.sub}` : singular}
        </span>
        {item.badge && (
          <span
            className={cn(
              'hidden shrink-0 items-center gap-1 rounded-full px-1.5 py-0.5 text-[10.5px] leading-none font-medium @sm:inline-flex',
              item.statusTone === 'live'
                ? 'bg-success/15 text-success'
                : item.statusTone === 'error'
                  ? 'bg-danger/15 text-danger'
                  : item.statusTone === 'warn'
                    ? 'bg-warning/15 text-warning'
                    : 'bg-layer-2 text-fg-secondary',
            )}
          >
            {item.statusTone === 'live' && <span className="size-1.5 rounded-full bg-current" aria-hidden />}
            {item.badge}
          </span>
        )}
      </button>

      {/* Meta / Details column on wide panes */}
      <div className="hidden min-w-0 items-center gap-1.5 text-xs text-fg-secondary @xl:flex">
        {item.meta ? <span className="truncate">{item.meta}</span> : <span className="text-fg-tertiary">—</span>}
      </div>

      {/* Project column on medium+ panes */}
      <div className="hidden min-w-0 items-center @md:flex">
        {item.project ? (
          <button
            type="button"
            title={`Filter by project ${item.project}`}
            onClick={() => onSelectProject(item.project!)}
            className="inline-flex max-w-full items-center gap-1.5 rounded-md px-1 py-0.5 text-xs text-fg-secondary hover:bg-layer-2 hover:text-foreground"
          >
            <RowProjectIcon style={projectStyle} className="size-3" />
            <span className="truncate">{item.project}</span>
          </button>
        ) : (
          <span className="px-1 text-xs text-fg-tertiary">—</span>
        )}
      </div>

      {/* Relative updated time */}
      <div
        className="shrink-0 text-right text-xs text-fg-tertiary tabular-nums"
        title={item.updatedAt ? fullAt(item.updatedAt) : undefined}
      >
        {formatRelativeUpdated(item.updatedAt, now)}
      </div>

      {/* Lazy row overflow menu */}
      <div className="flex justify-end">
        <RowOverflowMenu
          item={item}
          deletePending={deletePending}
          onOpen={onOpen}
          onAttach={onAttach}
          onDelete={onDelete}
        />
      </div>
    </li>
  )
})

/**
 * `/library`: unified dense Library view combining Design C's token omnibox with Design A's
 * multi-select type chips, Project/Updated/Sort filters, and virtualized scannable item list.
 *
 * Secrets (local vault and external connections) are excluded from the list, chips, counts,
 * tokens, and search; the vault lives in its own sidebar item (`/secrets`).
 */
export function UnifiedLibrary() {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const sidebar = useSidebar()
  const insideTile = useInsideTile()
  const mac = isMacDesktop()
  // 252 §8.3: `type:archive` defaults to a thumbnail grid with a List toggle.
  const [archiveLayout, setArchiveLayout] = useState<'grid' | 'list'>('grid')
  const [archivePromptOpen, setArchivePromptOpen] = useState(false)
  const [archiveUrlInput, setArchiveUrlInput] = useState('')
  const archiveUrlMut = useMutation({
    mutationFn: (url: string) => webArchiveRpc(api).capture({ url }),
    onSuccess: (res) => {
      setArchiveUrlInput('')
      setArchivePromptOpen(false)
      void qc.invalidateQueries({ queryKey: ['web-archive'] })
      toast.success(res.status === 'unchanged' ? 'Already archived (unchanged)' : `Archived ${res.title}`)
    },
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })

  // Back from an opened item lands on `/library?q=&sort=`: start from that filter (none = defaults).
  const search = useRouterState({ select: (s) => s.location.search })
  const [filter, setFilter] = useState<LibraryFilterState>(() =>
    filterFromSearch(validateLibrarySearch(search as Record<string, unknown>)),
  )
  // The full page (not a tile) remembers its filter for the Back band of whatever it opens.
  useEffect(() => {
    if (!insideTile) rememberLibraryReturn(filterToSearch(filter))
  }, [filter, insideTile])
  const deferredFilter = useDeferredValue(filter)
  const [now, setNow] = useState(() => Date.now())
  const [attaching, setAttaching] = useState<AttachRef | null>(null)
  const [launchingLocalTerminal, setLaunchingLocalTerminal] = useState(false)
  const listRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    useOnboarding.getState().markVisited('library')
  }, [])

  // Keep relative timestamps fresh while visible.
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') setNow(Date.now())
    }, 30_000)
    return () => window.clearInterval(id)
  }, [])

  const {
    types: activeTypes,
    subs: activeSubs,
    project: activeProject,
    updated: activeUpdated,
  } = useMemo(() => readFilterValues(filter.tokens), [filter.tokens])

  const deferredUpdated = useMemo(() => readFilterValues(deferredFilter.tokens).updated, [deferredFilter.tokens])

  const {
    items: allItems,
    availableTypes,
    projects,
    projectStyles = EMPTY_PROJECT_STYLES,
    capabilities,
    isLoading,
    loadingNotices,
  } = useLibraryItems({ activeTypes, activeSubs, origin: !insideTile })

  // Only pass ticking `now` into `applyLibraryFilter` when an `updated:` filter is active.
  const filterNow = deferredUpdated ? now : 0
  const { items: rows, counts } = useMemo(
    () => applyLibraryFilter(allItems, deferredFilter, filterNow, defaultLibraryRegistry()),
    [allItems, deferredFilter, filterNow],
  )

  // Only sub-types with matching rows (or already selected, so they stay togglable off). `counts.bySub` ignores the sub filter itself,
  // so picking one chip keeps its siblings.
  const activeSubTypes = useMemo(
    () =>
      activeTypes.size > 0
        ? getSubTypesForTypes(activeTypes, defaultLibraryRegistry()).filter(
            (st) => (counts.bySub[st.value] ?? 0) > 0 || activeSubs.has(st.value),
          )
        : [],
    [activeTypes, activeSubs, counts.bySub],
  )

  const rowVirtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => listRef.current,
    estimateSize: () => LIBRARY_ROW_HEIGHT,
    overscan: 10,
    getItemKey: (index) => {
      const item = rows[index]
      return item ? rowKey(item) : index
    },
    initialRect: INITIAL_VIEWPORT,
    observeElementRect: observeListRect,
  })

  // Reset scroll offset to top when filter criteria or sort change.
  useEffect(() => {
    const el = listRef.current
    if (el && el.scrollTop !== 0) {
      el.scrollTop = 0
    }
  }, [deferredFilter])

  const canRecord = useCanRecord()

  // Creation mutations (reuse exact existing creation helpers)
  const createNoteMut = useMutation({
    mutationFn: () => createNote(api, qc, qc.getQueryData<DocSummary[]>(queryKeys.notes) ?? []),
    onSuccess: (n) => void navigate({ to: '/notes/$id', params: { id: n.id }, search: { new: true } }),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })
  const createWhiteboard = useCreateWhiteboard()
  const createWhiteboardMut = useMutation({
    mutationFn: () => createWhiteboard(),
    onSuccess: (id) => void navigate({ to: '/whiteboards/$id', params: { id } }),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })
  const createDeck = useCreateDeck()
  const createNotebook = useCreateNotebook(
    (id) => void navigate({ to: '/notebooks/$id', params: { id }, search: { new: true } }),
  )

  const launchLocalTerminal = () => {
    const localNode = terminalNodes(undefined)[0]!
    if (launchingLocalTerminal) return
    setLaunchingLocalTerminal(true)
    void createUserTerminal(api, localNode, navigate)
      .catch((e: unknown) => toast.error(formatTerminalError(e, localNode)))
      .finally(() => setLaunchingLocalTerminal(false))
  }

  const deleteItemMut = useMutation({
    mutationFn: async (item: LibraryRow) => {
      await item.onDelete?.()
    },
    onSuccess: (_res, item) => toast(`Deleted ${item.title}`),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })
  const deleteMutateRef = useRef(deleteItemMut.mutate)
  deleteMutateRef.current = deleteItemMut.mutate

  const setTokens = useCallback((tokens: FilterToken[]) => setFilter((prev) => ({ ...prev, tokens })), [])
  const setText = useCallback((text: string) => setFilter((prev) => ({ ...prev, text })), [])
  const setSort = useCallback((sort: LibrarySort) => setFilter((prev) => ({ ...prev, sort })), [])
  const handleOpenRow = useCallback((item: LibraryRow) => item.open(), [])
  const handleSelectProject = useCallback(
    (project: string) => setFilter((prev) => ({ ...prev, tokens: setProjectToken(prev.tokens, project) })),
    [],
  )
  const handleAttach = useCallback((ref: AttachRef) => setAttaching(ref), [])
  const handleDelete = useCallback((item: LibraryRow) => deleteMutateRef.current(item), [])

  const isDirty = filter.tokens.length > 0 || filter.text.trim().length > 0
  const hasCustomUpdated =
    activeUpdated !== null && !UPDATED_PRESETS.some((p) => p.value === activeUpdated)

  const hasAnyCreate =
    capabilities.note ||
    capabilities.whiteboard ||
    capabilities.deck ||
    capabilities.notebook ||
    capabilities.skill ||
    capabilities.terminal ||
    canRecord

  const virtualItems = rowVirtualizer.getVirtualItems()

  return (
    <article className="@container flex min-h-0 min-w-0 flex-1 flex-col" data-unified-library>
      {attaching && <ChatPicker open onOpenChange={(o) => !o && setAttaching(null)} item={attaching} />}

      {/* Top header bar: SidebarLead + Title + Design C Omnibox + New menu */}
      <header
        data-tauri-drag-region={(!insideTile && mac) || undefined}
        className={cn(
          'flex min-w-0 shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle px-3 py-2',
          insideTile ? 'min-h-10' : 'min-h-[52px]',
          !insideTile && mac && cornerPad(sidebar),
        )}
      >
        {!insideTile && <SidebarLead />}
        <h1 className="mr-1 shrink-0 text-sm font-semibold tracking-tight text-foreground">Library</h1>

        <LibraryOmnibox
          tokens={filter.tokens}
          text={filter.text}
          availableTypes={availableTypes}
          projects={projects}
          registry={defaultLibraryRegistry()}
          onTokensChange={setTokens}
          onTextChange={setText}
        />

        <div className="flex shrink-0 items-center gap-1.5">
          {hasAnyCreate && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button size="sm" className="h-8 gap-1 px-2.5 text-xs">
                  <Plus className="size-3.5" aria-hidden />
                  <span>New</span>
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                {capabilities.note && (
                  <DropdownMenuItem disabled={createNoteMut.isPending} onSelect={() => createNoteMut.mutate()}>
                    <StickyNote /> New note
                  </DropdownMenuItem>
                )}
                {capabilities.whiteboard && (
                  <DropdownMenuItem
                    disabled={createWhiteboardMut.isPending}
                    onSelect={() => createWhiteboardMut.mutate()}
                  >
                    <Presentation /> New whiteboard
                  </DropdownMenuItem>
                )}
                {capabilities.deck && (
                  <>
                    <DropdownMenuItem
                      disabled={createDeck.isPending}
                      onSelect={() =>
                        createDeck.mutate(
                          { title: 'Untitled Deck' },
                          {
                            onSuccess: (detail) =>
                              void navigate({ to: '/decks/$id', params: { id: detail.doc.doc_id } }),
                          },
                        )
                      }
                    >
                      <Layers /> New deck
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      disabled={createDeck.isPending}
                      data-library-new-frontpage
                      onSelect={() =>
                        createDeck.mutate(
                          { template: 'front-page' },
                          {
                            onSuccess: (detail) =>
                              void navigate({ to: '/decks/$id', params: { id: detail.doc.doc_id } }),
                          },
                        )
                      }
                    >
                      <Newspaper /> Front page (template)
                    </DropdownMenuItem>
                  </>
                )}
                {capabilities.notebook && (
                  <DropdownMenuItem
                    disabled={createNotebook.isPending}
                    onSelect={() => createNotebook.mutate('Untitled notebook')}
                  >
                    <Notebook /> New notebook
                  </DropdownMenuItem>
                )}
                {capabilities.terminal && (
                  <DropdownMenuItem disabled={launchingLocalTerminal} onSelect={launchLocalTerminal}>
                    <Terminal /> New terminal
                  </DropdownMenuItem>
                )}
                {(canRecord || capabilities.skill) && <DropdownMenuSeparator />}
                {canRecord && (
                  <DropdownMenuItem onSelect={() => void navigate({ to: '/meetings/new' })}>
                    <Mic /> Start meeting…
                  </DropdownMenuItem>
                )}
                {capabilities.skill && (
                  <DropdownMenuItem onSelect={() => void navigate({ to: '/skills' })}>
                    <Sparkles /> Manage skills…
                  </DropdownMenuItem>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      </header>

      {/* Design A multi-select type chip strip with live counts and overflow scroll indicators */}
      <ScrollableChipRow
        aria-label="Filter by item type"
        dataAttr="data-library-type-chips"
        fadeColor="var(--bg-page)"
        className="shrink-0 border-b border-border-subtle"
        trackClassName="gap-1.5 px-3 py-2"
      >
        <button
          type="button"
          data-type-chip="all"
          aria-pressed={activeTypes.size === 0}
          onClick={() => setTokens(clearSubTokens(clearTypeTokens(filter.tokens)))}
          className={cn(
            'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
            activeTypes.size === 0
              ? 'border-[var(--fg-accent)] bg-[var(--fg-accent)]/12 font-semibold text-[var(--fg-accent)]'
              : 'border-border-subtle bg-layer-1 text-fg-secondary hover:bg-layer-2 hover:text-foreground',
          )}
        >
          <span>All</span>
          <span className="text-[11px] opacity-75 tabular-nums">{counts.all}</span>
        </button>

        {availableTypes.map((type) => {
          const meta = typeMeta()[type]
          const Icon = meta?.icon ?? FileText
          const label = meta?.plural ?? type
          const on = activeTypes.has(type)
          return (
            <button
              key={type}
              type="button"
              data-type-chip={type}
              aria-pressed={on}
              onClick={() => setTokens(toggleTypeToken(filter.tokens, type))}
              className={cn(
                'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
                on
                  ? 'border-[var(--fg-accent)] bg-[var(--fg-accent)]/12 font-semibold text-[var(--fg-accent)]'
                  : 'border-border-subtle bg-layer-1 text-fg-secondary hover:bg-layer-2 hover:text-foreground',
              )}
            >
              <Icon className="size-3.5 shrink-0" aria-hidden />
              <span>{label}</span>
              <span className="text-[11px] opacity-75 tabular-nums">{counts.byType[type] ?? 0}</span>
            </button>
          )
        })}
      </ScrollableChipRow>

      {/* Design A secondary filter strip: Sub-type pills (when applicable), Project, Updated, Reset, count, Sort */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle bg-layer-1/60 px-3 py-1.5">
        {activeSubTypes.length > 0 && (
          <ScrollableChipRow
            aria-label="Filter by sub-type"
            dataAttr="data-library-sub-chips"
            fadeColor="var(--bg-layer-1)"
            compact
            className="max-w-full"
            trackClassName="gap-1"
          >
            {activeSubTypes.map((st) => {
              const on = activeSubs.has(st.value)
              return (
                <button
                  key={st.value}
                  type="button"
                  data-sub-chip={st.value}
                  aria-pressed={on}
                  onClick={() => setTokens(toggleSubToken(filter.tokens, st.value))}
                  className={cn(
                    'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 text-[11.5px] outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
                    on
                      ? 'border-[var(--fg-accent)] bg-[var(--fg-accent)]/12 font-semibold text-[var(--fg-accent)]'
                      : 'border-border-subtle bg-layer-1 text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  <span>{st.label}</span>
                  <span className="text-[10.5px] opacity-75 tabular-nums">{counts.bySub[st.value] ?? 0}</span>
                </button>
              )
            })}
          </ScrollableChipRow>
        )}

        <Select
          value={activeProject ?? ALL_VALUE}
          onValueChange={(v) => setTokens(setProjectToken(filter.tokens, v === ALL_VALUE ? null : v))}
        >
          <SelectTrigger size="sm" className="h-7 max-w-[180px] text-xs" aria-label="Filter by project">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL_VALUE}>All projects</SelectItem>
            {projects.map((p) => (
              <SelectItem key={p} value={p}>
                <ProjectIcon project={p} className="size-3.5" />
                {p}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>

        <Select
          value={activeUpdated ?? ALL_VALUE}
          onValueChange={(v) => setTokens(setUpdatedToken(filter.tokens, v === ALL_VALUE ? null : v))}
        >
          <SelectTrigger size="sm" className="h-7 text-xs" aria-label="Filter by updated time">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL_VALUE}>Any time</SelectItem>
            {hasCustomUpdated && activeUpdated && (
              <SelectItem value={activeUpdated}>Updated: {activeUpdated}</SelectItem>
            )}
            {UPDATED_PRESETS.map((preset) => (
              <SelectItem key={preset.value} value={preset.value}>
                {preset.label}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>

        {isDirty && (
          <Button
            variant="ghost"
            size="sm"
            className="h-7 gap-1 px-2 text-xs text-fg-secondary"
            onClick={() => setFilter((prev) => ({ ...INITIAL_FILTER_STATE, sort: prev.sort }))}
          >
            <RotateCcw className="size-3" aria-hidden />
            Reset
          </Button>
        )}

        <div className="ml-auto flex items-center gap-2">
          {activeTypes.size === 1 && activeTypes.has('archive') && (
            <>
              <div
                role="group"
                aria-label="Web archive layout"
                className="inline-flex h-7 overflow-hidden rounded-md border border-border-default bg-layer-1 text-xs"
              >
                <button
                  type="button"
                  data-archive-view="grid"
                  aria-pressed={archiveLayout === 'grid'}
                  onClick={() => setArchiveLayout('grid')}
                  className={cn(
                    'inline-flex items-center gap-1 border-r border-border-default px-2',
                    archiveLayout === 'grid'
                      ? 'bg-layer-2 font-semibold text-foreground'
                      : 'text-fg-secondary hover:text-foreground',
                  )}
                >
                  <LayoutGrid className="size-3.5" aria-hidden />
                  <span className="hidden sm:inline">Grid</span>
                </button>
                <button
                  type="button"
                  data-archive-view="list"
                  aria-pressed={archiveLayout === 'list'}
                  onClick={() => setArchiveLayout('list')}
                  className={cn(
                    'inline-flex items-center gap-1 px-2',
                    archiveLayout === 'list'
                      ? 'bg-layer-2 font-semibold text-foreground'
                      : 'text-fg-secondary hover:text-foreground',
                  )}
                >
                  <ListIcon className="size-3.5" aria-hidden />
                  <span className="hidden sm:inline">List</span>
                </button>
              </div>
              {archivePromptOpen ? (
                <form
                  className="inline-flex items-center gap-1"
                  onSubmit={(e) => {
                    e.preventDefault()
                    const u = archiveUrlInput.trim()
                    if (u) archiveUrlMut.mutate(u)
                  }}
                >
                  <input
                    type="url"
                    required
                    value={archiveUrlInput}
                    onChange={(e) => setArchiveUrlInput(e.target.value)}
                    placeholder="https://example.com/article"
                    aria-label="URL to archive"
                    className="h-7 w-48 rounded-md border border-border-default bg-layer-1 px-2 text-xs text-foreground outline-none focus:border-[var(--fg-accent)] sm:w-64"
                    autoFocus
                  />
                  <Button type="submit" size="sm" className="h-7 px-2 text-xs" disabled={archiveUrlMut.isPending}>
                    {archiveUrlMut.isPending ? <Loader2 className="size-3 animate-spin" /> : 'Save'}
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="h-7 px-1.5 text-xs text-fg-secondary"
                    onClick={() => setArchivePromptOpen(false)}
                  >
                    Cancel
                  </Button>
                </form>
              ) : (
                <Button
                  type="button"
                  size="sm"
                  data-archive-new-url
                  className="h-7 gap-1 px-2.5 text-xs"
                  onClick={() => setArchivePromptOpen(true)}
                >
                  <Archive className="size-3.5" aria-hidden />
                  <span>Archive a URL</span>
                </Button>
              )}
            </>
          )}

          <span className="text-xs text-fg-tertiary tabular-nums" data-library-count>
            {rows.length === allItems.length ? `${rows.length} items` : `${rows.length} of ${allItems.length}`}
          </span>

          <Select value={filter.sort} onValueChange={(v) => setSort(v as LibrarySort)}>
            <SelectTrigger size="sm" className="h-7 text-xs" aria-label="Sort items">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="updated">Sort: Updated</SelectItem>
              <SelectItem value="name">Sort: Name</SelectItem>
              <SelectItem value="type">Sort: Type</SelectItem>
            </SelectContent>
          </Select>
        </div>
      </div>

      {/* Column headers on wider panes (hidden in web archive grid view) */}
      {!(activeTypes.size === 1 && activeTypes.has('archive') && archiveLayout === 'grid') && (
        <div className="hidden shrink-0 grid-cols-[28px_minmax(0,1.5fr)_minmax(0,1fr)_120px_76px_32px] items-center gap-2.5 border-b border-border-subtle px-3 py-1.5 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase @xl:grid">
          <span />
          <span>Item</span>
          <span>Details</span>
          <span>Project</span>
          <span className="text-right">Updated</span>
          <span />
        </div>
      )}

      {/* Main dense unified virtualized list (or thumbnail grid when type:archive is active) */}
      <div ref={listRef} className="min-h-0 flex-1 overflow-y-auto" data-library-list>
        {isLoading ? (
          <div className="space-y-2 p-4">
            <Skeleton className="h-9 w-full" />
            <Skeleton className="h-9 w-11/12" />
            <Skeleton className="h-9 w-10/12" />
            <Skeleton className="h-9 w-9/12" />
          </div>
        ) : rows.length === 0 ? (
          <div className="flex flex-col items-center justify-center gap-2 px-4 py-14 text-center">
            <p className="text-sm text-fg-secondary">
              {isDirty ? 'No library items match the current filters.' : 'Your library is empty.'}
            </p>
            {isDirty && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => setFilter((prev) => ({ ...INITIAL_FILTER_STATE, sort: prev.sort }))}
              >
                Clear filters
              </Button>
            )}
          </div>
        ) : activeTypes.size === 1 && activeTypes.has('archive') && archiveLayout === 'grid' ? (
          <WebArchiveGrid
            items={rows
              .map((r) => (r.raw as { kind?: string; item?: WebArchiveListItem } | undefined)?.item)
              .filter((item): item is WebArchiveListItem => Boolean(item))}
            onOpen={(item) => {
              const row = rows.find((r) => r.id === item.id)
              if (row) handleOpenRow(row)
            }}
          />
        ) : (
          <ul
            className="relative w-full"
            style={{ height: `${rowVirtualizer.getTotalSize()}px` }}
          >
            {virtualItems.map((vItem) => {
              const item = rows[vItem.index]
              if (!item) return null
              const key = rowKey(item)
              return (
                <LibraryRowItem
                  key={key}
                  item={item}
                  itemKey={key}
                  top={vItem.start}
                  now={now}
                  projectStyle={item.project ? projectStyles[item.project] : undefined}
                  deletePending={deleteItemMut.isPending}
                  onOpen={handleOpenRow}
                  onSelectProject={handleSelectProject}
                  onAttach={handleAttach}
                  onDelete={handleDelete}
                />
              )
            })}
          </ul>
        )}

        {loadingNotices.map((notice) => (
          <div key={notice} className="flex items-center justify-center gap-2 py-3 text-xs text-fg-tertiary">
            <Loader2 className="size-3.5 animate-spin" aria-hidden />
            <span>{notice}</span>
          </div>
        ))}
      </div>
    </article>
  )
}
