import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  AppWindow,
  Copy,
  ExternalLink,
  FileText,
  Layers,
  Loader2,
  Lock,
  Mic,
  MoreHorizontal,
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
import { useEffect, useMemo, useState } from 'react'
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
import { queryKeys, useApi } from '@/lib/rpc'
import { cornerPad } from '@/lib/sidebar-corner'
import { fullAt } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import {
  applyLibraryFilter,
  clearSubTokens,
  clearTypeTokens,
  DEFAULT_LIBRARY_REGISTRY,
  type FilterToken,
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
  TYPE_META,
  UPDATED_PRESETS,
} from './libraryFilter'
import { LibraryOmnibox } from './LibraryOmnibox'
import { type LibraryRow, rowKey } from './librarySources'
import { useLibraryItems } from './useLibraryItems'

/** Derived icon lookup per registered `LibrarySource` type. */
export const TYPE_ICON: Readonly<Record<string, LucideIcon>> = Object.fromEntries(
  Object.entries(TYPE_META).map(([type, meta]) => [type, meta.icon]),
)

const FALLBACK_TINT = 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]'
const ALL_VALUE = '__all__'

/**
 * `/library`: unified dense Library view combining Design C's token omnibox with Design A's
 * multi-select type chips, Project/Updated/Sort filters, and scannable item list.
 *
 * Secrets (local vault and external connections) are excluded from the list, chips, counts,
 * tokens, and search; only a quiet lock-icon "Secrets vault →" link opens `/secrets`.
 */
export function UnifiedLibrary() {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const sidebar = useSidebar()
  const insideTile = useInsideTile()
  const mac = isMacDesktop()

  const [filter, setFilter] = useState<LibraryFilterState>(INITIAL_FILTER_STATE)
  const [now, setNow] = useState(() => Date.now())
  const [attaching, setAttaching] = useState<AttachRef | null>(null)
  const [launchingLocalTerminal, setLaunchingLocalTerminal] = useState(false)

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

  const {
    items: allItems,
    availableTypes,
    projects,
    canSecrets,
    capabilities,
    isLoading,
    loadingNotices,
  } = useLibraryItems({ activeTypes, activeSubs })

  const { items: rows, counts } = useMemo(
    () => applyLibraryFilter(allItems, filter, now, DEFAULT_LIBRARY_REGISTRY),
    [allItems, filter, now],
  )

  const activeSubTypes = useMemo(
    () => (activeTypes.size > 0 ? getSubTypesForTypes(activeTypes, DEFAULT_LIBRARY_REGISTRY) : []),
    [activeTypes],
  )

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

  const setTokens = (tokens: FilterToken[]) => setFilter((prev) => ({ ...prev, tokens }))
  const setText = (text: string) => setFilter((prev) => ({ ...prev, text }))
  const setSort = (sort: LibrarySort) => setFilter((prev) => ({ ...prev, sort }))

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

  return (
    <article className="@container flex min-h-0 min-w-0 flex-1 flex-col" data-unified-library>
      {attaching && <ChatPicker open onOpenChange={(o) => !o && setAttaching(null)} item={attaching} />}

      {/* Top header bar: SidebarLead + Title + Design C Omnibox + quiet Secrets vault link + New menu */}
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
          registry={DEFAULT_LIBRARY_REGISTRY}
          onTokensChange={setTokens}
          onTextChange={setText}
        />

        <div className="flex shrink-0 items-center gap-1.5">
          {canSecrets && (
            <Link
              to="/secrets"
              data-secrets-vault-link
              className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
            >
              <Lock className="size-3.5 shrink-0" aria-hidden />
              <span className="hidden @md:inline">Secrets vault</span>
              <span className="@md:hidden">Secrets</span>
              <span aria-hidden>→</span>
            </Link>
          )}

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

      {/* Design A multi-select type chip strip with live counts */}
      <div
        role="group"
        aria-label="Filter by item type"
        data-library-type-chips
        className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-border-subtle px-3 py-2 [scrollbar-width:none]"
      >
        <button
          type="button"
          data-type-chip="all"
          aria-pressed={activeTypes.size === 0}
          onClick={() => setTokens(clearSubTokens(clearTypeTokens(filter.tokens)))}
          className={cn(
            'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
            activeTypes.size === 0
              ? 'border-[var(--fg-accent)] bg-[var(--fg-accent)]/12 font-semibold text-[var(--fg-accent)]'
              : 'border-border-subtle bg-layer-1 text-fg-secondary hover:bg-layer-2 hover:text-foreground',
          )}
        >
          <span>All</span>
          <span className="text-[11px] opacity-75 tabular-nums">{counts.all}</span>
        </button>

        {availableTypes.map((type) => {
          const meta = TYPE_META[type]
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
                'inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-xs transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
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
      </div>

      {/* Design A secondary filter strip: Sub-type pills (when applicable), Project, Updated, Reset, count, Sort */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle bg-layer-1/60 px-3 py-1.5">
        {activeSubTypes.length > 0 && (
          <div role="group" aria-label="Filter by sub-type" data-library-sub-chips className="flex items-center gap-1">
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
                    'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 text-[11.5px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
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
          </div>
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

      {/* Column headers on wider panes */}
      <div className="hidden shrink-0 grid-cols-[28px_minmax(0,1.5fr)_minmax(0,1fr)_120px_76px_32px] items-center gap-2.5 border-b border-border-subtle px-3 py-1.5 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase @xl:grid">
        <span />
        <span>Item</span>
        <span>Details</span>
        <span>Project</span>
        <span className="text-right">Updated</span>
        <span />
      </div>

      {/* Main dense unified list */}
      <div className="min-h-0 flex-1 overflow-y-auto" data-library-list>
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
        ) : (
          <ul className="divide-y divide-border-subtle/70">
            {rows.map((item) => {
              const meta = TYPE_META[item.type]
              const Icon = meta?.icon ?? FileText
              const singular = meta?.singular ?? item.type
              const tint = meta?.tint ?? FALLBACK_TINT
              const key = rowKey(item)
              const attachRef = item.attachRef ?? null
              const allowPopout = Boolean(item.popout)
              const allowDelete = Boolean(item.onDelete)

              return (
                <li
                  key={key}
                  data-library-row={key}
                  data-library-type={item.type}
                  data-library-sub={item.sub || undefined}
                  className="group relative grid grid-cols-[28px_minmax(0,1fr)_auto_32px] items-center gap-2.5 px-3 py-2 transition-colors hover:bg-layer-2/70 @md:grid-cols-[28px_minmax(0,1.5fr)_110px_76px_32px] @xl:grid-cols-[28px_minmax(0,1.5fr)_minmax(0,1fr)_120px_76px_32px]"
                >
                  {/* Type icon badge */}
                  <span
                    title={singular}
                    className={cn(
                      'inline-flex size-7 shrink-0 items-center justify-center rounded-md',
                      tint,
                    )}
                  >
                    {item.busy ? (
                      <Loader2 className="size-3.5 animate-spin" aria-hidden />
                    ) : (
                      <Icon className="size-3.5" aria-hidden />
                    )}
                  </span>

                  {/* Clickable title + small type & status pills */}
                  <button
                    type="button"
                    onClick={() => item.open()}
                    className="flex min-w-0 items-center gap-2 text-left outline-none focus-visible:underline"
                  >
                    <span className="min-w-0 truncate text-[13px] font-medium text-foreground">
                      {item.title}
                    </span>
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
                        {item.statusTone === 'live' && (
                          <span className="size-1.5 rounded-full bg-current" aria-hidden />
                        )}
                        {item.badge}
                      </span>
                    )}
                  </button>

                  {/* Meta / Details column on wide panes */}
                  <div className="hidden min-w-0 items-center gap-1.5 text-xs text-fg-secondary @xl:flex">
                    {item.meta ? (
                      <span className="truncate">{item.meta}</span>
                    ) : (
                      <span className="text-fg-tertiary">—</span>
                    )}
                  </div>

                  {/* Project column on medium+ panes */}
                  <div className="hidden min-w-0 items-center @md:flex">
                    {item.project ? (
                      <button
                        type="button"
                        title={`Filter by project ${item.project}`}
                        onClick={() => setTokens(setProjectToken(filter.tokens, item.project ?? null))}
                        className="inline-flex max-w-full items-center gap-1.5 rounded-md px-1 py-0.5 text-xs text-fg-secondary hover:bg-layer-2 hover:text-foreground"
                      >
                        <ProjectIcon project={item.project} className="size-3 shrink-0" />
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

                  {/* Row overflow menu */}
                  <div className="flex justify-end">
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          aria-label={`Actions for ${item.title}`}
                          className="size-7 opacity-0 group-hover:opacity-100 focus:opacity-100 data-[state=open]:opacity-100 pointer-coarse:opacity-100"
                        >
                          <MoreHorizontal className="size-4" />
                        </Button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent align="end">
                        <DropdownMenuItem onSelect={() => item.open()}>
                          <ExternalLink /> Open
                        </DropdownMenuItem>
                        {allowPopout && (
                          <DropdownMenuItem onSelect={() => item.popout?.()}>
                            <AppWindow /> Open in new window
                          </DropdownMenuItem>
                        )}
                        {attachRef && (
                          <DropdownMenuItem onSelect={() => setAttaching(attachRef)}>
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
                            <DropdownMenuItem
                              variant="destructive"
                              disabled={deleteItemMut.isPending}
                              onSelect={() => deleteItemMut.mutate(item)}
                            >
                              <Trash2 /> Delete
                            </DropdownMenuItem>
                          </>
                        )}
                      </DropdownMenuContent>
                    </DropdownMenu>
                  </div>
                </li>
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
