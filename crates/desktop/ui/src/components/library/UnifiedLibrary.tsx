import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  AppWindow,
  BookOpen,
  Copy,
  ExternalLink,
  FileText,
  FolderOpen,
  Layers,
  LayoutPanelTop,
  Loader2,
  Lock,
  MessageSquareQuote,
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
import { decksKey, useCreateDeck } from '@/components/decks/useDeckLive'
import { useCanRecord } from '@/components/meeting/MeetingList'
import { SidebarLead } from '@/components/nav/SectionBand'
import { useCreateNotebook } from '@/components/notebooks/useNotebooks'
import { ChatPicker } from '@/components/notes/ChatPicker'
import { createNote } from '@/components/notes/create'
import {
  createUserTerminal,
  formatTerminalError,
  openTerminalPane,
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
import { useCreateWhiteboard, whiteboardsKey } from '@/components/whiteboard/useWhiteboards'
import { type AttachRef, toRef } from '@/lib/attach'
import { isMacDesktop } from '@/lib/hotkeys'
import { notify as toast } from '@/lib/notify'
import { useOnboarding } from '@/lib/onboarding/state'
import { canPopout, openPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { cornerPad } from '@/lib/sidebar-corner'
import { fullAt } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import {
  applyLibraryFilter,
  clearTypeTokens,
  type FilterToken,
  formatRelativeUpdated,
  INITIAL_FILTER_STATE,
  type LibraryFilterState,
  type LibraryItem,
  type LibraryItemType,
  type LibrarySort,
  readFilterValues,
  setProjectToken,
  setUpdatedToken,
  toggleTypeToken,
  TYPE_META,
  UPDATED_PRESETS,
} from './libraryFilter'
import { LibraryOmnibox } from './LibraryOmnibox'
import { type LibraryRawPayload, useLibraryItems } from './useLibraryItems'

export const TYPE_ICON: Readonly<Record<LibraryItemType, LucideIcon>> = {
  artifact: FolderOpen,
  knowledge: BookOpen,
  skill: Sparkles,
  note: StickyNote,
  board: LayoutPanelTop,
  whiteboard: Presentation,
  deck: Layers,
  terminal: Terminal,
  notebook: Notebook,
  ask: MessageSquareQuote,
  meeting: Mic,
  brief: FileText,
}

/** Subtle mineral tint classes per item type using existing theme palette tokens. */
const TYPE_TINT: Readonly<Record<LibraryItemType, string>> = {
  artifact: 'bg-[var(--project-ochre)]/14 text-[var(--project-ochre)]',
  knowledge: 'bg-[var(--project-faience)]/14 text-[var(--project-faience)]',
  skill: 'bg-[var(--project-plum)]/14 text-[var(--project-plum)]',
  note: 'bg-[var(--project-sand)]/16 text-[var(--project-sand)]',
  board: 'bg-[var(--project-umber)]/14 text-[var(--project-umber)]',
  whiteboard: 'bg-[var(--project-lapis)]/14 text-[var(--project-lapis)]',
  deck: 'bg-[var(--project-malachite)]/14 text-[var(--project-malachite)]',
  terminal: 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]',
  notebook: 'bg-[var(--project-nile)]/14 text-[var(--project-nile)]',
  ask: 'bg-[var(--project-nile)]/14 text-[var(--project-nile)]',
  meeting: 'bg-[var(--project-carnelian)]/14 text-[var(--project-carnelian)]',
  brief: 'bg-[var(--project-carnelian)]/14 text-[var(--project-carnelian)]',
}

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
  const [launchingNode, setLaunchingNode] = useState<string | null>(null)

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

  const { types: activeTypes, project: activeProject, updated: activeUpdated } = useMemo(
    () => readFilterValues(filter.tokens),
    [filter.tokens],
  )

  const loadMeshTerminals = activeTypes.has('terminal')

  const {
    items: allItems,
    availableTypes,
    projects,
    canSecrets,
    capabilities,
    isLoading,
    meshTerminalsLoading,
  } = useLibraryItems({ loadMeshTerminals })

  const { items: rows, counts } = useMemo(
    () => applyLibraryFilter(allItems, filter, now),
    [allItems, filter, now],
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
  const createNotebook = useCreateNotebook((id) =>
    void navigate({ to: '/notebooks/$id', params: { id }, search: { new: true } }),
  )

  const launchLocalTerminal = () => {
    const localNode = terminalNodes(undefined)[0]!
    if (launchingNode !== null) return
    setLaunchingNode('self')
    void createUserTerminal(api, localNode, navigate)
      .catch((e: unknown) => toast.error(formatTerminalError(e, localNode)))
      .finally(() => setLaunchingNode(null))
  }

  // Deletion mutation for types that have cheap direct RPC deletion
  const deleteItemMut = useMutation({
    mutationFn: async (item: LibraryItem) => {
      const raw = item.raw as LibraryRawPayload | undefined
      if (!raw) return
      switch (raw.kind) {
        case 'note':
        case 'board':
          await api.doc_delete(raw.doc.id)
          void qc.invalidateQueries({ queryKey: queryKeys.notes })
          break
        case 'whiteboard':
          await api.doc_delete(raw.doc.id)
          void qc.invalidateQueries({ queryKey: whiteboardsKey })
          break
        case 'deck':
          await api.doc_delete(raw.deck.id)
          void qc.invalidateQueries({ queryKey: decksKey })
          break
        case 'meeting':
          await api.meeting_delete(raw.meeting.id)
          void qc.invalidateQueries({ queryKey: queryKeys.meetings })
          break
        case 'brief':
          await api.brief_delete(raw.brief.id)
          void qc.invalidateQueries({ queryKey: queryKeys.briefs })
          break
      }
    },
    onSuccess: (_res, item) => toast(`Deleted ${item.title}`),
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })

  /** Open an item using the exact existing route / handler for its type. */
  const openItem = (item: LibraryItem) => {
    const raw = item.raw as LibraryRawPayload | undefined
    switch (item.type) {
      case 'artifact':
        void navigate({ to: '/artifacts/$callId', params: { callId: item.id } })
        return
      case 'knowledge':
        void navigate({ to: '/knowledge/$', params: { _splat: item.id } })
        return
      case 'skill':
        void navigate({ to: '/skills/$name', params: { name: item.id } })
        return
      case 'note':
      case 'board':
        void navigate({ to: '/notes/$id', params: { id: item.id } })
        return
      case 'whiteboard':
        void navigate({ to: '/whiteboards/$id', params: { id: item.id } })
        return
      case 'deck':
        void navigate({ to: '/decks/$id', params: { id: item.id } })
        return
      case 'notebook':
        void navigate({ to: '/notebooks/$id', params: { id: item.id } })
        return
      case 'ask':
        void navigate({ to: '/ask/$session', params: { session: item.id } })
        return
      case 'meeting':
        void navigate({ to: '/meetings/$id', params: { id: item.id } })
        return
      case 'brief':
        void navigate({ to: '/meetings/briefs', search: { id: item.id } })
        return
      case 'terminal':
        if (raw?.kind === 'terminal-session') {
          openTerminalPane(raw.terminal, navigate)
        } else if (raw?.kind === 'terminal-node') {
          if (!raw.node.reachable || launchingNode !== null) return
          const key = raw.node.self ? 'self' : raw.node.id
          setLaunchingNode(key)
          void createUserTerminal(api, raw.node, navigate)
            .catch((e: unknown) => toast.error(formatTerminalError(e, raw.node)))
            .finally(() => setLaunchingNode(null))
        }
    }
  }

  const popoutItem = (item: LibraryItem) => {
    const raw = item.raw as LibraryRawPayload | undefined
    if (!raw) return
    switch (raw.kind) {
      case 'note':
      case 'board':
        void openPopout({ kind: 'note', doc: raw.doc.id })
        break
      case 'whiteboard':
        void openPopout({ kind: 'page', path: `/whiteboards/${encodeURIComponent(raw.doc.id)}` })
        break
      case 'deck':
        void openPopout({ kind: 'deck', deck: raw.deck.id, title: raw.deck.title || 'Untitled Deck' })
        break
      case 'artifact':
        void openPopout({ kind: 'artifact', callId: raw.artifact.call_id })
        break
      case 'notebook':
        void openPopout({ kind: 'page', path: `/notebooks/${encodeURIComponent(raw.notebook.doc.id)}` })
        break
      case 'meeting':
        void openPopout({ kind: 'page', path: `/meetings/${encodeURIComponent(raw.meeting.id)}` })
        break
      case 'terminal-session':
        void openPopout({
          kind: 'node-terminal',
          engine: raw.terminal.engine,
          shell: raw.terminal.shell,
          name: raw.terminal.name,
        })
        break
    }
  }

  const canPopoutItem = (item: LibraryItem): boolean => {
    if (!canPopout()) return false
    const raw = item.raw as LibraryRawPayload | undefined
    if (!raw) return false
    return (
      raw.kind === 'note' ||
      raw.kind === 'board' ||
      raw.kind === 'whiteboard' ||
      raw.kind === 'deck' ||
      raw.kind === 'artifact' ||
      raw.kind === 'notebook' ||
      raw.kind === 'meeting' ||
      raw.kind === 'terminal-session'
    )
  }

  const attachRefFor = (item: LibraryItem): AttachRef | null => {
    const raw = item.raw as LibraryRawPayload | undefined
    if (!raw) return null
    if (raw.kind === 'note' || raw.kind === 'board') return toRef({ kind: 'note', doc: raw.doc })
    if (raw.kind === 'knowledge') return toRef({ kind: 'knowledge', meta: raw.meta })
    if (raw.kind === 'whiteboard') return toRef({ kind: 'whiteboard', doc: raw.doc })
    if (raw.kind === 'artifact') return toRef({ kind: 'artifact', artifact: raw.artifact })
    if (raw.kind === 'meeting') return toRef({ kind: 'meeting', meeting: raw.meeting })
    if (raw.kind === 'terminal-session') return toRef({ kind: 'terminal', terminal: raw.terminal })
    return null
  }

  const canDeleteItem = (item: LibraryItem): boolean => {
    const raw = item.raw as LibraryRawPayload | undefined
    if (!raw) return false
    return (
      raw.kind === 'note' ||
      raw.kind === 'board' ||
      raw.kind === 'whiteboard' ||
      raw.kind === 'deck' ||
      raw.kind === 'meeting' ||
      raw.kind === 'brief'
    )
  }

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
                  <DropdownMenuItem disabled={launchingNode !== null} onSelect={launchLocalTerminal}>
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
          onClick={() => setTokens(clearTypeTokens(filter.tokens))}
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
          const Icon = TYPE_ICON[type]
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
              <span>{TYPE_META[type].plural}</span>
              <span className="text-[11px] opacity-75 tabular-nums">{counts.byType[type]}</span>
            </button>
          )
        })}
      </div>

      {/* Design A secondary filter strip: Project, Updated, Reset, count, Sort */}
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle bg-layer-1/60 px-3 py-1.5">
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
              const Icon = TYPE_ICON[item.type]
              const attachRef = attachRefFor(item)
              const allowPopout = canPopoutItem(item)
              const allowDelete = canDeleteItem(item)
              const isDeck = item.type === 'deck'
              const isNodeBusy =
                item.type === 'terminal' &&
                (item.raw as LibraryRawPayload | undefined)?.kind === 'terminal-node' &&
                launchingNode === ((item.raw as Extract<LibraryRawPayload, { kind: 'terminal-node' }>).node.self ? 'self' : item.id)

              return (
                <li
                  key={item.key}
                  data-library-row={item.key}
                  data-library-type={item.type}
                  className="group relative grid grid-cols-[28px_minmax(0,1fr)_auto_32px] items-center gap-2.5 px-3 py-2 transition-colors hover:bg-layer-2/70 @md:grid-cols-[28px_minmax(0,1.5fr)_110px_76px_32px] @xl:grid-cols-[28px_minmax(0,1.5fr)_minmax(0,1fr)_120px_76px_32px]"
                >
                  {/* Type icon badge */}
                  <span
                    title={TYPE_META[item.type].singular}
                    className={cn(
                      'inline-flex size-7 shrink-0 items-center justify-center rounded-md',
                      TYPE_TINT[item.type],
                    )}
                  >
                    {isNodeBusy ? (
                      <Loader2 className="size-3.5 animate-spin" aria-hidden />
                    ) : (
                      <Icon className="size-3.5" aria-hidden />
                    )}
                  </span>

                  {/* Clickable title + small type & status pills */}
                  <button
                    type="button"
                    onClick={() => openItem(item)}
                    className="flex min-w-0 items-center gap-2 text-left outline-none focus-visible:underline"
                  >
                    <span className="min-w-0 truncate text-[13px] font-medium text-foreground">
                      {item.title}
                    </span>
                    <span className="shrink-0 rounded-full border border-border-subtle bg-layer-1 px-1.5 py-0.5 text-[10.5px] leading-none text-fg-secondary">
                      {item.subLabel && item.subLabel !== item.type
                        ? `${TYPE_META[item.type].singular} · ${item.subLabel}`
                        : TYPE_META[item.type].singular}
                    </span>
                    {item.statusLabel && (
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
                        {item.statusLabel}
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
                        onClick={() => setTokens(setProjectToken(filter.tokens, item.project))}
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
                    title={item.updatedMs ? fullAt(item.updatedMs) : undefined}
                  >
                    {formatRelativeUpdated(item.updatedMs, now)}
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
                        <DropdownMenuItem onSelect={() => openItem(item)}>
                          <ExternalLink /> Open
                        </DropdownMenuItem>
                        {allowPopout && (
                          <DropdownMenuItem onSelect={() => popoutItem(item)}>
                            <AppWindow /> Open in new window
                          </DropdownMenuItem>
                        )}
                        {attachRef && (
                          <DropdownMenuItem onSelect={() => setAttaching(attachRef)}>
                            <Paperclip /> Attach to chat…
                          </DropdownMenuItem>
                        )}
                        {isDeck && (
                          <DropdownMenuItem
                            onSelect={() => {
                              void navigator.clipboard?.writeText(item.id)
                              toast('Copied Deck ID')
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

        {meshTerminalsLoading && (
          <div className="flex items-center justify-center gap-2 py-3 text-xs text-fg-tertiary">
            <Loader2 className="size-3.5 animate-spin" aria-hidden />
            <span>Loading mesh terminal nodes…</span>
          </div>
        )}
      </div>
    </article>
  )
}
