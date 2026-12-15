import { useMutation, useQueryClient } from '@tanstack/react-query'
import { useNavigate, useRouterState } from '@tanstack/react-router'
import {
  ArrowLeft,
  ChevronRight,
  Landmark,
  Layers,
  Loader2,
  Plus,
  Presentation,
  Search,
  StickyNote,
  Terminal,
} from 'lucide-react'
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { openCreatedInPane, useCreateDrag, useTileDrag, useViewDrag } from '@/components/chat/Panes'
import { nodeTerminalRequirements } from '@/components/cloud/requirements'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { safeIsoTimestamp } from '@/components/decks/types'
import { useCreateDeck, useDecksList } from '@/components/decks/useDeckLive'
import { createNote } from '@/components/notes/create'
import { requirements as noteRequirements } from '@/components/notes/requirements'
import { useNotes } from '@/components/notes/useNotes'
import { errorText } from '@/components/settings/shared'
import { useMesh } from '@/components/tasks/queries'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { useCreateWhiteboard, useWhiteboards } from '@/components/whiteboard/useWhiteboards'
import { usePointerCoarse } from '@/lib/mobile'
import { GROUPS, sectionOf } from '@/lib/nav'
import { resolveDefaultProject } from '@/lib/cross-space'
import { inLens, lastProject, useActiveLens } from '@/lib/lens'
import { notify as toast } from '@/lib/notify'
import { type DragPayload, type DropPlacement, INSET_TARGET, openTabInActivePane, usePanes } from '@/lib/panes'
import { canPopout, openPopout, type PopoutTarget } from '@/lib/popout'
import { useLiveUserTerminals } from '@/lib/liveTerminals'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { terminalKey, terminalName, terminalPath, type UserTerminal } from '@/store/terminals'
import { ago } from './AgentTree'
import {
  createUserTerminal,
  formatTerminalError,
  type TerminalNode,
  terminalNodes,
} from './CreateTerminal'
import { usePinnedDeckOpen } from './Decks'
import { CLOSE_DELAY, POPOVER_CAP } from './Rail'
import {
  currentPaneTarget,
  openInPaneBeside,
  SIDEBAR_ROW_ACTION_CLASS,
  SidebarRowActions,
} from './SidebarRowActions'

export { currentPaneTarget }

export type OpenMode = 'beside' | 'replace' | 'tab' | 'window'
export type LibraryItemKind = 'note' | 'board' | 'deck' | 'terminal'

export type LibraryNewItem = {
  id: `new-${LibraryItemKind}`
  section: 'new'
  kind: LibraryItemKind
  title: string
}

export type LibraryRecentItem =
  | { id: string; section: 'recent'; kind: 'note'; title: string; updatedMs: number }
  | { id: string; section: 'recent'; kind: 'board'; title: string; updatedMs: number }
  | { id: string; section: 'recent'; kind: 'deck'; title: string; updatedMs: number }
  | { id: string; section: 'recent'; kind: 'terminal'; title: string; updatedMs: number; terminal: UserTerminal }

export type LibraryRowItem = LibraryNewItem | LibraryRecentItem

const POP_ROW =
  'flex h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-[13px] text-fg-secondary outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground data-[highlighted=true]:bg-accent data-[highlighted=true]:text-accent-foreground disabled:pointer-events-none disabled:opacity-50 pointer-coarse:h-10'

/** Map modifier keys on click or Enter to one of the four Library open modes. */
export function resolveOpenMode(e: {
  metaKey?: boolean
  ctrlKey?: boolean
  altKey?: boolean
  shiftKey?: boolean
}): OpenMode {
  if (e.shiftKey) return 'window'
  if (e.metaKey || e.ctrlKey) return 'replace'
  if (e.altKey) return 'beside'
  return 'tab'
}

/** Convert an `OpenMode` (other than `'window'`) into a `DropPlacement` targeting the current pane. */
export function placementForMode(mode: Exclude<OpenMode, 'window'>): DropPlacement {
  const target = currentPaneTarget()
  if (mode === 'replace') return { target, edge: 'center' }
  if (mode === 'tab') return { target, edge: 'tab' }
  return { target, edge: 'right' }
}

/**
 * Shared open helper for every Library popover row (new or recent).
 * - On mobile: runs `fallback()` (classic full-route open) and closes the sheet via caller.
 * - `'window'` when `canPopout()` is true: calls `openPopout(popout)`.
 * - `'tab'` (plain click / Enter): adds a new tab to the active pane (or focuses it if already open without duplicating);
 *   when no pane is open, falls back to entering the workspace / full-route open as today.
 * - Otherwise (`'beside'`, `'replace'`, drag-drop `placement`, or `'window'` when `!canPopout()`): opens in a pane using
 *   explicit placement (`right` for beside, `center` for replace, or the drag-drop `placement`).
 */
export function openLibraryTarget({
  payload,
  popout,
  mode,
  placement,
  navigate,
  isMobile,
  fallback,
}: {
  payload: DragPayload
  popout: PopoutTarget
  mode: OpenMode
  placement?: DropPlacement
  navigate: ReturnType<typeof useNavigate>
  isMobile: boolean
  fallback(): void
}): void {
  if (isMobile) {
    fallback()
    return
  }
  if (!placement && mode === 'window' && canPopout()) {
    void openPopout(popout)
    return
  }
  if (!placement && mode === 'tab') {
    if (openTabInActivePane(payload) !== null) return
    openCreatedInPane(payload, navigate, {
      placement: { target: INSET_TARGET, edge: 'tab' },
      isMobile: false,
      fallback,
    })
    return
  }
  const effectivePlacement =
    placement ?? placementForMode(mode === 'window' ? 'beside' : mode)
  openCreatedInPane(payload, navigate, {
    placement: effectivePlacement,
    isMobile: false,
    fallback,
  })
}

function KindIcon({ kind, className = 'size-3.5 shrink-0 text-fg-tertiary' }: { kind: LibraryItemKind; className?: string }) {
  if (kind === 'note') return <StickyNote className={className} aria-hidden />
  if (kind === 'board') return <Presentation className={className} aria-hidden />
  if (kind === 'deck') return <Layers className={className} aria-hidden />
  return <Terminal className={className} aria-hidden />
}

const KIND_LABEL: Record<LibraryItemKind, string> = {
  note: 'Note',
  board: 'Board',
  deck: 'Deck',
  terminal: 'Terminal',
}

function recentMeta(item: LibraryRecentItem): string {
  if (item.kind === 'terminal') {
    return item.terminal.node ? `Terminal · ${item.terminal.node}` : 'Terminal'
  }
  const iso = safeIsoTimestamp(item.updatedMs)
  return iso ? `${KIND_LABEL[item.kind]} · ${ago(iso)}` : KIND_LABEL[item.kind]
}

// Track first-seen timestamps for session-local terminals so they sort stably among recent items.
const terminalSeenAt = new Map<string, number>()
function terminalSortMs(t: UserTerminal, index: number): number {
  const k = terminalKey(t)
  let ms = terminalSeenAt.get(k)
  if (ms === undefined) {
    ms = Date.now() - index
    terminalSeenAt.set(k, ms)
  }
  return ms
}

type RowActionProps = {
  highlighted: boolean
  menuOpen: boolean
  onMenuOpenChange(open: boolean): void
  onHighlight(): void
  onOpen(mode: OpenMode): void
  disabled?: boolean
}

function OpenModeMenu({
  open,
  onOpenChange,
  onSelect,
  title,
  trigger,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  onSelect(mode: OpenMode): void
  title: string
  trigger: ReactNode
}) {
  const allowWindow = canPopout()
  return (
    <DropdownMenu open={open} onOpenChange={onOpenChange}>
      <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
      <DropdownMenuContent align="end" side="right" collisionPadding={8} className="max-w-[calc(100vw-1rem)]" aria-label={`Open options for ${title}`} data-library-row-menu>
        <DropdownMenuItem
          data-open-mode="beside"
          className="pointer-coarse:min-h-11"
          onSelect={() => {
            onOpenChange(false)
            onSelect('beside')
          }}
        >
          New pane beside
        </DropdownMenuItem>
        <DropdownMenuItem
          data-open-mode="replace"
          className="pointer-coarse:min-h-11"
          onSelect={() => {
            onOpenChange(false)
            onSelect('replace')
          }}
        >
          Replace this pane
        </DropdownMenuItem>
        <DropdownMenuItem
          data-open-mode="tab"
          className="pointer-coarse:min-h-11"
          onSelect={() => {
            onOpenChange(false)
            onSelect('tab')
          }}
        >
          Tab in this pane
        </DropdownMenuItem>
        <DropdownMenuItem
          data-open-mode="window"
          disabled={!allowWindow}
          className="pointer-coarse:min-h-11"
          onSelect={() => {
            onOpenChange(false)
            onSelect('window')
          }}
        >
          New window
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function RowHoverButtons({
  title,
  disabled,
  onOpen,
  menuOpen,
  onMenuOpenChange,
  extra,
}: {
  title: string
  disabled?: boolean
  onOpen(mode: OpenMode): void
  menuOpen: boolean
  onMenuOpenChange(open: boolean): void
  extra?: ReactNode
}) {
  const { isMobile } = useSidebar()
  if (isMobile) return extra ? <div className="flex shrink-0 items-center">{extra}</div> : null
  return (
    <SidebarRowActions
      disabled={disabled}
      tabIndex={-1}
      group="lib-row"
      actionAttr="library"
      forceVisible={menuOpen}
      extra={extra}
      onOpenPane={() => onOpen('beside')}
      onOpenWindow={() => onOpen('window')}
      wrapPaneButton={(button) => (
        <OpenModeMenu
          open={menuOpen}
          onOpenChange={onMenuOpenChange}
          onSelect={onOpen}
          title={title}
          trigger={button}
        />
      )}
    />
  )
}

function NewRow({
  item,
  busy,
  hasMultipleNodes,
  onShowNodes,
  onCreateDrop,
  highlighted,
  menuOpen,
  onMenuOpenChange,
  onHighlight,
  onOpen,
}: RowActionProps & {
  item: LibraryNewItem
  busy: boolean
  hasMultipleNodes?: boolean
  onShowNodes?(): void
  onCreateDrop(placement: DropPlacement): void
}) {
  const drag = useCreateDrag(item.title, onCreateDrop, { disabled: busy })
  return (
    <li className="group/lib-row relative flex items-center gap-0.5 rounded-md">
      <button
        type="button"
        disabled={busy}
        data-library-item={item.id}
        data-library-new={item.kind}
        data-highlighted={highlighted || undefined}
        className={cn(POP_ROW, 'flex-1')}
        {...drag}
        onPointerEnter={onHighlight}
        onFocus={onHighlight}
        onClick={(e) => onOpen(resolveOpenMode(e))}
        onAuxClick={(e) => {
          if (e.button !== 1) return
          e.preventDefault()
          onOpen('beside')
        }}
        onContextMenu={(e) => {
          e.preventDefault()
          onHighlight()
          onMenuOpenChange(true)
        }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowRight') {
            e.preventDefault()
            onMenuOpenChange(true)
          } else if (e.key === 'Enter') {
            e.preventDefault()
            onOpen(resolveOpenMode(e))
          }
        }}
      >
        {busy ? (
          <Loader2 className="size-3.5 shrink-0 animate-spin text-fg-secondary" aria-hidden />
        ) : (
          <Plus className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
        )}
        <KindIcon kind={item.kind} />
        <span className="min-w-0 flex-1 truncate">{item.title}</span>
      </button>
      <RowHoverButtons
        title={item.title}
        disabled={busy}
        onOpen={onOpen}
        menuOpen={menuOpen}
        onMenuOpenChange={onMenuOpenChange}
        extra={
          hasMultipleNodes && onShowNodes ? (
            <button
              type="button"
              tabIndex={-1}
              disabled={busy}
              aria-label="Choose terminal node"
              title="Choose node…"
              data-library-terminal-nodes
              className={SIDEBAR_ROW_ACTION_CLASS}
              onClick={(e) => {
                e.stopPropagation()
                onShowNodes()
              }}
            >
              <ChevronRight className="size-3.5" aria-hidden />
            </button>
          ) : undefined
        }
      />
    </li>
  )
}

function RecentRow({
  item,
  highlighted,
  menuOpen,
  onMenuOpenChange,
  onHighlight,
  onOpen,
}: RowActionProps & { item: LibraryRecentItem }) {
  const noteDrag = useTileDrag(
    'note',
    item.kind === 'note' ? { doc: item.id, title: item.title } : {},
    item.title,
    item.kind === 'note' ? item.id : undefined,
  )
  const viewPath =
    item.kind === 'board'
      ? `/whiteboards/${encodeURIComponent(item.id)}`
      : item.kind === 'deck'
        ? `/decks/${encodeURIComponent(item.id)}`
        : item.kind === 'terminal'
          ? terminalPath(item.terminal)
          : ''
  const viewDrag = useViewDrag(viewPath, item.title)
  const drag = item.kind === 'note' ? noteDrag : viewDrag

  return (
    <li className="group/lib-row relative flex items-center gap-0.5 rounded-md">
      <button
        type="button"
        data-library-item={`${item.kind}:${item.id}`}
        data-library-recent={item.kind}
        data-highlighted={highlighted || undefined}
        title={item.title}
        className={cn(POP_ROW, 'flex-1')}
        {...drag}
        onPointerEnter={onHighlight}
        onFocus={onHighlight}
        onClick={(e) => onOpen(resolveOpenMode(e))}
        onAuxClick={(e) => {
          if (e.button !== 1) return
          e.preventDefault()
          onOpen('beside')
        }}
        onContextMenu={(e) => {
          e.preventDefault()
          onHighlight()
          onMenuOpenChange(true)
        }}
        onKeyDown={(e) => {
          if (e.key === 'ArrowRight') {
            e.preventDefault()
            onMenuOpenChange(true)
          } else if (e.key === 'Enter') {
            e.preventDefault()
            onOpen(resolveOpenMode(e))
          }
        }}
      >
        <KindIcon kind={item.kind} />
        <span className="min-w-0 flex-1 truncate">{item.title}</span>
        <span className="shrink-0 text-[11px] text-fg-tertiary tabular-nums">{recentMeta(item)}</span>
      </button>
      <RowHoverButtons
        title={item.title}
        onOpen={onOpen}
        menuOpen={menuOpen}
        onMenuOpenChange={onMenuOpenChange}
      />
    </li>
  )
}

function TerminalNodeRow({
  node,
  busy,
  disabled,
  onCreate,
}: {
  node: TerminalNode
  busy: boolean
  disabled: boolean
  onCreate(node: TerminalNode, mode: OpenMode, placement?: DropPlacement): void
}) {
  const drag = useCreateDrag(
    terminalName(node.name),
    (placement) => onCreate(node, 'beside', placement),
    { disabled },
  )
  return (
    <li>
      <button
        type="button"
        data-terminal-node={node.id || 'self'}
        disabled={disabled}
        className={POP_ROW}
        {...drag}
        onClick={(e) => onCreate(node, resolveOpenMode(e))}
        onAuxClick={(e) => {
          if (e.button !== 1) return
          e.preventDefault()
          onCreate(node, 'beside')
        }}
      >
        {busy ? (
          <Loader2 className="size-3 shrink-0 animate-spin text-fg-secondary" aria-hidden />
        ) : (
          <span
            className={cn(
              'size-1.5 shrink-0 rounded-full',
              node.reachable ? 'bg-success' : 'ring-1 ring-fg-tertiary ring-inset',
            )}
            aria-hidden
          />
        )}
        <span className="min-w-0 flex-1 truncate">{node.name}</span>
        {node.status && (
          <span
            className={cn(
              'shrink-0 text-[11px] text-fg-tertiary',
              node.status === 'via relay' && 'rounded-full border border-border px-1.5',
            )}
          >
            {node.status}
          </span>
        )}
      </button>
    </li>
  )
}

/**
 * Pure/controlled body of the Library popover (search input, New actions, up to 8 Recent items, footer).
 * Liquid glass compliant: `overflow-y-auto` lives on the inner list, never on `<PopoverContent>`.
 */
export function LibraryPopoverBody({
  open,
  libraryPath,
  onClose,
  onSubmenuChange,
}: {
  open: boolean
  libraryPath: string
  onClose(): void
  onSubmenuChange?(open: boolean): void
}) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const discovery = useConnection((s) => s.discovery)
  const { isMobile, setOpenMobile } = useSidebar()
  const coarse = usePointerCoarse()

  const [query, setQuery] = useState('')
  const [highlightedIndex, setHighlightedIndex] = useState(0)
  const [openMenuId, setOpenMenuId] = useState<string | null>(null)
  const [choosingNode, setChoosingNode] = useState(false)
  const [terminalPending, setTerminalPending] = useState<string | null>(null)
  const [terminalError, setTerminalError] = useState<string | null>(null)
  const inputRef = useRef<HTMLInputElement | null>(null)

  const canNote = supports(discovery, noteRequirements)
  const canBoard = supports(discovery, whiteboardRequirements)
  const canDeck = supports(discovery, deckRequirements)
  const canTerminal = supports(discovery, nodeTerminalRequirements)

  const notesQuery = useNotes(open && canNote)
  const boardsQuery = useWhiteboards(500, open && canBoard)
  const decksQuery = useDecksList(50, open && canDeck)
  const userTerminals = useLiveUserTerminals(api, open && canTerminal)
  const { data: mesh } = useMesh()
  const nodes = useMemo(() => terminalNodes(mesh), [mesh])
  const localNode = nodes[0]!

  const createWhiteboard = useCreateWhiteboard()
  const createDeck = useCreateDeck()

  useEffect(() => {
    if (open) {
      setQuery('')
      setHighlightedIndex(0)
      setOpenMenuId(null)
      setChoosingNode(false)
      setTerminalError(null)
    }
  }, [open])

  const setRowMenu = (id: string | null) => {
    setOpenMenuId(id)
    onSubmenuChange?.(id !== null)
  }

  const finishOpen = () => {
    setRowMenu(null)
    if (isMobile) setOpenMobile(false)
    onClose()
  }

  const activeLens = useActiveLens()
  const defaultProject = resolveDefaultProject(activeLens, { lastProject: lastProject(activeLens.id) })

  const createNoteMutation = useMutation({
    mutationFn: (_opts: { mode: OpenMode; placement?: DropPlacement }) =>
      createNote(api, qc, qc.getQueryData<DocSummary[]>(queryKeys.notes) ?? [], defaultProject),
    onSuccess: (n, opts) => {
      finishOpen()
      const title = n.title || 'Untitled'
      openLibraryTarget({
        payload: {
          kind: 'tile',
          tileKind: 'note',
          key: n.id,
          props: { doc: n.id, title: n.title, isNew: true },
          title,
        },
        popout: { kind: 'note', doc: n.id, fresh: true },
        mode: opts.mode,
        placement: opts.placement,
        navigate,
        isMobile,
        fallback: () => void navigate({ to: '/notes/$id', params: { id: n.id }, search: { new: true } }),
      })
    },
    onError: (e) => toast.error(errorText(e)),
  })

  const createBoardMutation = useMutation({
    mutationFn: (_opts: { mode: OpenMode; placement?: DropPlacement }) => createWhiteboard(),
    onSuccess: (id, opts) => {
      finishOpen()
      const path = `/whiteboards/${encodeURIComponent(id)}`
      openLibraryTarget({
        payload: { kind: 'view', path, title: 'Untitled whiteboard' },
        popout: { kind: 'page', path },
        mode: opts.mode,
        placement: opts.placement,
        navigate,
        isMobile,
        fallback: () => void navigate({ to: '/whiteboards/$id', params: { id } }),
      })
    },
    onError: (e) => toast.error(errorText(e)),
  })

  const createNewDeck = (mode: OpenMode, placement?: DropPlacement) => {
    createDeck.mutate(
      { title: 'Untitled Deck' },
      {
        onSuccess: (detail) => {
          finishOpen()
          const id = detail.doc.doc_id
          const title = detail.doc.title || 'Untitled Deck'
          openLibraryTarget({
            payload: { kind: 'view', path: `/decks/${encodeURIComponent(id)}`, title },
            popout: { kind: 'deck', deck: id, title },
            mode,
            placement,
            navigate,
            isMobile,
            fallback: () => void navigate({ to: '/decks/$id', params: { id } }),
          })
        },
      },
    )
  }

  const createNewTerminal = (node: TerminalNode, mode: OpenMode, placement?: DropPlacement) => {
    if (!node.reachable || terminalPending !== null) return
    const key = node.self ? 'self' : node.id
    setTerminalPending(key)
    setTerminalError(null)
    void createUserTerminal(api, node, navigate, { skipOpen: true })
      .then(
        (terminal) => {
          finishOpen()
          openLibraryTarget({
            payload: { kind: 'view', path: terminalPath(terminal), title: terminal.name },
            popout: { kind: 'node-terminal', engine: terminal.engine, shell: terminal.shell, name: terminal.name },
            mode,
            placement,
            navigate,
            isMobile,
            fallback: () =>
              void navigate({
                to: '/terminal/$engine/$shell',
                params: { engine: terminal.engine, shell: terminal.shell },
                search: { name: terminal.name },
              }),
          })
        },
        (e: unknown) => {
          setTerminalError(formatTerminalError(e, node))
        },
      )
      .finally(() => {
        setTerminalPending(null)
      })
  }

  const triggerNew = (kind: LibraryItemKind, mode: OpenMode, placement?: DropPlacement) => {
    if (kind === 'note') {
      if (!createNoteMutation.isPending) createNoteMutation.mutate({ mode, placement })
    } else if (kind === 'board') {
      if (!createBoardMutation.isPending) createBoardMutation.mutate({ mode, placement })
    } else if (kind === 'deck') {
      if (!createDeck.isPending) createNewDeck(mode, placement)
    } else {
      createNewTerminal(localNode, mode, placement)
    }
  }

  const openRecent = (item: LibraryRecentItem, mode: OpenMode) => {
    finishOpen()
    if (item.kind === 'note') {
      openLibraryTarget({
        payload: {
          kind: 'tile',
          tileKind: 'note',
          key: item.id,
          props: { doc: item.id, title: item.title },
          title: item.title,
        },
        popout: { kind: 'note', doc: item.id },
        mode,
        navigate,
        isMobile,
        fallback: () => void navigate({ to: '/notes/$id', params: { id: item.id } }),
      })
    } else if (item.kind === 'board') {
      const path = `/whiteboards/${encodeURIComponent(item.id)}`
      openLibraryTarget({
        payload: { kind: 'view', path, title: item.title },
        popout: { kind: 'page', path },
        mode,
        navigate,
        isMobile,
        fallback: () => void navigate({ to: '/whiteboards/$id', params: { id: item.id } }),
      })
    } else if (item.kind === 'deck') {
      openLibraryTarget({
        payload: { kind: 'view', path: `/decks/${encodeURIComponent(item.id)}`, title: item.title },
        popout: { kind: 'deck', deck: item.id, title: item.title },
        mode,
        navigate,
        isMobile,
        fallback: () => void navigate({ to: '/decks/$id', params: { id: item.id } }),
      })
    } else {
      openLibraryTarget({
        payload: { kind: 'view', path: terminalPath(item.terminal), title: item.title },
        popout: {
          kind: 'node-terminal',
          engine: item.terminal.engine,
          shell: item.terminal.shell,
          name: item.terminal.name,
          ownsShell: false,
        },
        mode,
        navigate,
        isMobile,
        fallback: () =>
          void navigate({
            to: '/terminal/$engine/$shell',
            params: { engine: item.terminal.engine, shell: item.terminal.shell },
            search: { name: item.terminal.name },
          }),
      })
    }
  }

  const allNewItems = useMemo<LibraryNewItem[]>(() => {
    const out: LibraryNewItem[] = []
    if (canNote) out.push({ id: 'new-note', section: 'new', kind: 'note', title: 'New note' })
    if (canBoard) out.push({ id: 'new-board', section: 'new', kind: 'board', title: 'New board' })
    if (canDeck) out.push({ id: 'new-deck', section: 'new', kind: 'deck', title: 'New deck' })
    if (canTerminal) out.push({ id: 'new-terminal', section: 'new', kind: 'terminal', title: 'New terminal' })
    return out
  }, [canNote, canBoard, canDeck, canTerminal])

  const allRecentItems = useMemo<LibraryRecentItem[]>(() => {
    const out: LibraryRecentItem[] = []
    if (canNote) {
      for (const n of notesQuery.data ?? []) {
        if (!inLens(activeLens, n.project ?? null)) continue
        out.push({
          id: n.id,
          section: 'recent',
          kind: 'note',
          title: n.title || 'Untitled',
          updatedMs: Number(n.updated_ms),
        })
      }
    }
    if (canBoard) {
      for (const w of boardsQuery.data ?? []) {
        if (!inLens(activeLens, w.project ?? null)) continue
        out.push({
          id: w.id,
          section: 'recent',
          kind: 'board',
          title: w.title || 'Untitled whiteboard',
          updatedMs: Number(w.updated_ms),
        })
      }
    }
    if (canDeck) {
      for (const d of decksQuery.data ?? []) {
        if (!inLens(activeLens, d.project ?? null)) continue
        out.push({
          id: d.id,
          section: 'recent',
          kind: 'deck',
          title: d.title || 'Untitled Deck',
          updatedMs: Number(d.updated_ms),
        })
      }
    }
    if (canTerminal) {
      userTerminals.forEach((t, idx) => {
        out.push({
          id: terminalKey(t),
          section: 'recent',
          kind: 'terminal',
          title: t.name,
          updatedMs: terminalSortMs(t, idx),
          terminal: t,
        })
      })
    }
    out.sort((a, b) => b.updatedMs - a.updatedMs)
    return out
  }, [activeLens, canNote, canBoard, canDeck, canTerminal, notesQuery.data, boardsQuery.data, decksQuery.data, userTerminals])

  const needle = query.trim().toLowerCase()
  const filteredNew = useMemo(
    () => (needle ? allNewItems.filter((i) => i.title.toLowerCase().includes(needle)) : allNewItems),
    [allNewItems, needle],
  )
  const filteredRecent = useMemo(
    () =>
      (needle
        ? allRecentItems.filter((i) => i.title.toLowerCase().includes(needle))
        : allRecentItems
      ).slice(0, POPOVER_CAP),
    [allRecentItems, needle],
  )

  const flatItems = useMemo<LibraryRowItem[]>(
    () => [...filteredNew, ...filteredRecent],
    [filteredNew, filteredRecent],
  )

  const activeIdx = flatItems.length === 0 ? -1 : Math.min(highlightedIndex, flatItems.length - 1)

  const rowKey = (item: LibraryRowItem) =>
    item.section === 'new' ? item.id : `${item.kind}:${item.id}`

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (choosingNode || openMenuId !== null) return
    if (e.key === 'ArrowDown') {
      if (flatItems.length === 0) return
      e.preventDefault()
      setHighlightedIndex((i) => (i + 1) % flatItems.length)
      return
    }
    if (e.key === 'ArrowUp') {
      if (flatItems.length === 0) return
      e.preventDefault()
      setHighlightedIndex((i) => (i <= 0 ? flatItems.length - 1 : i - 1))
      return
    }
    if (e.key === 'Enter' && activeIdx >= 0) {
      const target = e.target as HTMLElement | null
      // Let footer button handle its own Enter.
      if (target?.dataset.libraryFooter !== undefined) return
      e.preventDefault()
      const item = flatItems[activeIdx]
      if (!item) return
      const mode = resolveOpenMode(e)
      if (item.section === 'new') triggerNew(item.kind, mode)
      else openRecent(item, mode)
      return
    }
    if (e.key === 'ArrowRight' && activeIdx >= 0) {
      const input = inputRef.current
      if (e.target === input && input && (input.selectionStart !== query.length || input.selectionEnd !== query.length)) {
        return
      }
      const item = flatItems[activeIdx]
      if (!item) return
      e.preventDefault()
      setRowMenu(rowKey(item))
    }
  }

  const dragFullLibrary = useViewDrag(libraryPath, 'Library')

  const isKindBusy = (kind: LibraryItemKind) => {
    if (kind === 'note') return createNoteMutation.isPending
    if (kind === 'board') return createBoardMutation.isPending
    if (kind === 'deck') return createDeck.isPending
    return terminalPending !== null
  }

  if (choosingNode) {
    return (
      <div className="flex flex-col gap-1" data-library-popover data-library-node-picker>
        <div className="flex items-center gap-1 border-b border-border-subtle px-1 pb-1.5">
          <button
            type="button"
            className={SIDEBAR_ROW_ACTION_CLASS}
            aria-label="Back to library"
            onClick={() => {
              setChoosingNode(false)
              setTerminalError(null)
            }}
          >
            <ArrowLeft className="size-3.5" aria-hidden />
          </button>
          <span className="text-xs font-medium text-fg-secondary">New terminal on</span>
        </div>
        <div className="max-h-72 overflow-y-auto">
          <ul className="flex flex-col gap-0.5">
            {nodes.map((node) => {
              const key = node.self ? 'self' : node.id
              return (
                <TerminalNodeRow
                  key={key}
                  node={node}
                  busy={terminalPending === key}
                  disabled={!node.reachable || terminalPending !== null}
                  onCreate={(n, mode, placement) => createNewTerminal(n, mode, placement)}
                />
              )
            })}
          </ul>
          {terminalError && (
            <div
              role="alert"
              className="mt-1 rounded-md border border-danger-border/40 bg-danger-bg px-2 py-1.5 font-mono text-xs break-words text-danger"
            >
              {terminalError}
            </div>
          )}
        </div>
      </div>
    )
  }

  return (
    <div className="flex flex-col" data-library-popover onKeyDown={handleKeyDown}>
      <div className="mb-1 flex items-center gap-1.5 border-b border-border-subtle px-2 pb-1.5">
        <Search className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
        <input
          ref={inputRef}
          autoFocus={!coarse}
          type="text"
          value={query}
          aria-label="Search library or create"
          placeholder="Search library or create…"
          className="h-9 min-w-0 flex-1 bg-transparent text-base text-foreground placeholder:text-fg-tertiary outline-none md:h-7 md:text-[13px]"
          onChange={(e) => {
            setQuery(e.target.value)
            setHighlightedIndex(0)
          }}
        />
      </div>

      {/* Liquid Glass: keep overflow-y-auto on the inner list, never on PopoverContent. */}
      <div className="max-h-[min(20rem,calc(var(--visible-band,100dvh)-12rem))] overflow-y-auto overscroll-contain" data-library-scroll>
        {filteredNew.length > 0 && (
          <div className="mb-1">
            <div className="px-2 py-1 text-[11px] font-medium text-fg-tertiary">New</div>
            <ul className="flex flex-col gap-0.5" data-library-section="new">
              {filteredNew.map((item, idx) => {
                const key = rowKey(item)
                return (
                  <NewRow
                    key={key}
                    item={item}
                    busy={isKindBusy(item.kind)}
                    hasMultipleNodes={item.kind === 'terminal' && nodes.length > 1}
                    onShowNodes={item.kind === 'terminal' ? () => setChoosingNode(true) : undefined}
                    onCreateDrop={(placement) => triggerNew(item.kind, 'beside', placement)}
                    highlighted={activeIdx === idx}
                    menuOpen={openMenuId === key}
                    onMenuOpenChange={(o) => setRowMenu(o ? key : null)}
                    onHighlight={() => setHighlightedIndex(idx)}
                    onOpen={(mode) => triggerNew(item.kind, mode)}
                  />
                )
              })}
            </ul>
          </div>
        )}

        {terminalError && (
          <div
            role="alert"
            className="mx-1 my-1 rounded-md border border-danger-border/40 bg-danger-bg px-2 py-1.5 font-mono text-xs break-words text-danger"
          >
            {terminalError}
          </div>
        )}

        {filteredRecent.length > 0 && (
          <div className="mb-1">
            {filteredNew.length > 0 && <div className="my-1 h-px bg-border-subtle" />}
            <div className="px-2 py-1 text-[11px] font-medium text-fg-tertiary">Recent</div>
            <ul className="flex flex-col gap-0.5" data-library-section="recent">
              {filteredRecent.map((item, idx) => {
                const flatIdx = filteredNew.length + idx
                const key = rowKey(item)
                return (
                  <RecentRow
                    key={key}
                    item={item}
                    highlighted={activeIdx === flatIdx}
                    menuOpen={openMenuId === key}
                    onMenuOpenChange={(o) => setRowMenu(o ? key : null)}
                    onHighlight={() => setHighlightedIndex(flatIdx)}
                    onOpen={(mode) => openRecent(item, mode)}
                  />
                )
              })}
            </ul>
          </div>
        )}

        {flatItems.length === 0 && (
          <p className="px-2 py-3 text-center text-xs text-fg-tertiary" data-library-empty>
            No matches
          </p>
        )}
      </div>

      <div className="mt-1 border-t border-border-subtle pt-1">
        <div className="group/lib-row relative flex items-center gap-0.5 rounded-md">
          <button
            type="button"
            data-library-footer
            className={cn(POP_ROW, 'h-7 flex-1 text-xs text-fg-secondary')}
            {...dragFullLibrary}
            onClick={(e) => {
              finishOpen()
              if (!isMobile && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openTabInActivePane({ kind: 'view', path: libraryPath, title: 'Library' }) !== null) {
                return
              }
              void navigate({ to: libraryPath })
            }}
          >
            <Landmark className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
            <span className="min-w-0 flex-1 truncate">Open full Library</span>
          </button>
          <SidebarRowActions
            name="Library"
            tabIndex={-1}
            group="lib-row"
            onOpenPane={() => {
              finishOpen()
              openInPaneBeside({ kind: 'view', path: libraryPath, title: 'Library' }, navigate, {
                isMobile,
                fallback: () => void navigate({ to: libraryPath }),
              })
            }}
            onOpenWindow={() => {
              finishOpen()
              void openPopout({ kind: 'page', path: libraryPath })
            }}
          />
        </div>
        {!isMobile && (
          <div
            className="px-2 pt-1 pb-0.5 text-[10px] text-fg-tertiary"
            data-library-hint
          >
            ↵ tab · ⌘↵ replace · ⌥↵ pane · ⇧↵ window
          </div>
        )}
      </div>
    </div>
  )
}

function useLibraryLanding() {
  const discovery = useConnection((s) => s.discovery)
  return GROUPS.library.find((tab) => supports(discovery, tab.required))
}

function useLibrarySectionActive() {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const pinnedDeckOpen = usePinnedDeckOpen()
  return sectionOf(pathname) === 'library' && !pinnedDeckOpen
}

function useDragHideClose(open: boolean, close: () => void) {
  const dragging = usePanes((s) => s.drag !== null)
  const dragged = useRef(false)
  useEffect(() => {
    if (dragging) dragged.current = open
    else if (dragged.current) {
      dragged.current = false
      close()
    }
  }, [dragging, open, close])
  return dragging
}

/** Expanded sidebar Library row: click opens the Library popover; hover/focus actions open `/library` in a new pane or window; drag opens the unified Library view pane. */
export function LibraryRow({ className }: { className?: string }) {
  const libraryTab = useLibraryLanding()
  const active = useLibrarySectionActive()
  const navigate = useNavigate()
  const { isMobile, setOpenMobile } = useSidebar()
  const coarse = usePointerCoarse()
  const [open, setOpen] = useState(false)
  const path = '/library'
  const drag = useViewDrag(path, 'Library')
  const dragging = useDragHideClose(open, () => setOpen(false))

  // The phone sidebar is a Sheet ~70% of the screen: a 20rem popover to its right is clipped off the screen and, with
  // the keyboard up, leaves two dead surfaces. Like the Spaces row, a phone taps straight through: close the Sheet and
  // open the full Library (which has its own New menu and an updated-first list).
  useEffect(() => {
    if (isMobile) setOpen(false)
  }, [isMobile])

  if (!libraryTab) return null

  if (isMobile) {
    return (
      <SidebarMenuItem className="group/popout-row" data-tour="nav-library">
        <SidebarMenuButton
          type="button"
          isActive={active}
          className={className}
          aria-label="Library"
          onClick={() => {
            setOpenMobile(false)
            void navigate({ to: path })
          }}
        >
          <Landmark />
          <span>Library</span>
        </SidebarMenuButton>
      </SidebarMenuItem>
    )
  }

  return (
    <SidebarMenuItem className="group/popout-row" data-tour="nav-library">
      <Popover
        open={open}
        onOpenChange={(next) => {
          if (next && usePanes.getState().drag !== null) return
          setOpen(next)
        }}
      >
        <PopoverTrigger
          asChild
          onKeyDown={(e) => {
            if (e.key === 'ArrowRight' && !open && usePanes.getState().drag === null) {
              e.preventDefault()
              setOpen(true)
            }
          }}
        >
          <SidebarMenuButton
            type="button"
            isActive={active}
            className={cn(className, !isMobile && (canPopout() ? 'pr-14' : 'pr-8'))}
            aria-label="Library"
            {...drag}
            onClick={(e: ReactMouseEvent<HTMLButtonElement>) => {
              if (usePanes.getState().drag !== null) {
                e.preventDefault()
              }
            }}
          >
            <Landmark />
            <span>Library</span>
          </SidebarMenuButton>
        </PopoverTrigger>
        <PopoverContent
          side="right"
          align="start"
          sideOffset={8}
          collisionPadding={8}
          aria-label="Library"
          // Radix focuses the first tabbable on open, which is the search field: on a finger that raises the keyboard.
          onOpenAutoFocus={coarse ? (e) => e.preventDefault() : undefined}
          data-dragging={dragging || undefined}
          className={cn('w-80 max-w-[calc(100vw-1rem)] rounded-xl p-1.5', dragging && 'pointer-events-none invisible')}
        >
          <LibraryPopoverBody open={open} libraryPath={path} onClose={() => setOpen(false)} />
        </PopoverContent>
      </Popover>
      <SidebarRowActions
        name="Library"
        className="absolute top-1.5 right-1.5 z-10"
        onOpenPane={() => {
          setOpen(false)
          if (isMobile) setOpenMobile(false)
          openInPaneBeside({ kind: 'view', path, title: 'Library' }, navigate, {
            isMobile,
            fallback: () => void navigate({ to: path }),
          })
        }}
        onOpenWindow={() => {
          setOpen(false)
          void openPopout({ kind: 'page', path })
        }}
      />
    </SidebarMenuItem>
  )
}

/** Collapsed icon rail Library trigger: hover opens the popover (with `CLOSE_DELAY`), click pins/toggles it; drag opens a Library view pane. */
export function LibraryRail({ itemClass, wrap }: { itemClass: string; wrap(trigger: ReactNode): ReactNode }) {
  const libraryTab = useLibraryLanding()
  const active = useLibrarySectionActive()
  const coarse = usePointerCoarse()
  const [open, setOpen] = useState(false)
  const pinnedRef = useRef(false)
  const submenuOpenRef = useRef(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const path = '/library'
  const drag = useViewDrag(path, 'Library')

  const cancel = () => clearTimeout(timer.current)
  const close = () => {
    cancel()
    pinnedRef.current = false
    setOpen(false)
  }

  useEffect(() => () => clearTimeout(timer.current), [])
  const dragging = useDragHideClose(open, close)

  if (!libraryTab) return null

  const onEnter = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse' || usePanes.getState().drag !== null) return
    cancel()
    setOpen(true)
  }

  const onLeave = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse') return
    cancel()
    timer.current = setTimeout(() => {
      if (usePanes.getState().drag !== null || submenuOpenRef.current || pinnedRef.current) return
      setOpen(false)
    }, CLOSE_DELAY)
  }

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next && usePanes.getState().drag !== null) return
        if (!next) {
          cancel()
          pinnedRef.current = false
        }
        setOpen(next)
      }}
    >
      {wrap(
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label="Library"
            className={itemClass}
            data-active={active || undefined}
            data-tour="nav-library"
            {...drag}
            onPointerEnter={onEnter}
            onPointerLeave={onLeave}
            onKeyDown={(e) => {
              if (e.key === 'ArrowRight' && !open && usePanes.getState().drag === null) {
                e.preventDefault()
                cancel()
                pinnedRef.current = true
                setOpen(true)
              }
            }}
            onClick={(e) => {
              e.preventDefault()
              if (usePanes.getState().drag !== null) return
              cancel()
              if (open && pinnedRef.current) {
                pinnedRef.current = false
                setOpen(false)
              } else {
                pinnedRef.current = true
                setOpen(true)
              }
            }}
          >
            <Landmark className="size-[18px]" />
          </button>
        </PopoverTrigger>,
      )}
      <PopoverContent
        side="right"
        align="start"
        sideOffset={10}
        alignOffset={-6}
        collisionPadding={8}
        aria-label="Library"
        onOpenAutoFocus={coarse ? (e) => e.preventDefault() : undefined}
        data-dragging={dragging || undefined}
        className={cn('w-80 max-w-[calc(100vw-1rem)] rounded-xl p-1.5', dragging && 'pointer-events-none invisible')}
        onPointerEnter={onEnter}
        onPointerLeave={onLeave}
      >
        <LibraryPopoverBody
          open={open}
          libraryPath={path}
          onClose={close}
          onSubmenuChange={(sub) => {
            submenuOpenRef.current = sub
            if (sub) {
              cancel()
              pinnedRef.current = true
            }
          }}
        />
      </PopoverContent>
    </Popover>
  )
}
