import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import {
  ArrowDown,
  ArrowUp,
  Layers,
  MoreHorizontal,
  Palette,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Sparkles,
} from 'lucide-react'
import { type KeyboardEvent, type MouseEvent, type ReactNode, useEffect, useMemo, useRef, useState } from 'react'
import { openCreatedInPane, useCreateDrag, useViewDrag } from '@/components/chat/Panes'
import { DeckPinDialog, type DeckPinSaveValues } from '@/components/decks/DeckPinDialog'
import {
  deckPinColorClass,
  deckPinDisplayLabel,
  deckPinIcon,
  sortPinnedDecks,
} from '@/components/decks/DeckPinIcons'
import { type DeckSummary, safeIsoTimestamp } from '@/components/decks/types'
import { useCreateDeck, useDecksList, useSetDeckPin } from '@/components/decks/useDeckLive'
import { ago } from '@/components/sidebar/AgentTree'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { SidebarMenuAction, SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar'
import { isMobileLayout } from '@/hooks/use-mobile'
import { notify } from '@/lib/notify'
import { type DropPlacement, INSET_TARGET, usePanes } from '@/lib/panes'
import { cn } from '@/lib/utils'
import { ICON_MARK, POPOVER_CAP } from './Rail'

const ROW =
  'flex h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-sm outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent pointer-coarse:h-10'

type LiveDot = {
  className: string
  label: string
}

/** Small live/error/pending status dot for a Deck in sidebar rows, rail icons, and popover rows. */
export function deckStatusDot(d: Pick<DeckSummary, 'state' | 'active_rev' | 'pending_rev'>): LiveDot | null {
  if (d.state === 'error') {
    return { className: 'bg-danger', label: 'error' }
  }
  if (d.state === 'streaming' || d.state === 'starting' || d.state === 'scheduled_idle') {
    return { className: 'bg-success', label: 'live' }
  }
  if (d.state === 'waiting_approval' || (d.pending_rev && !d.active_rev)) {
    return { className: 'bg-warning', label: 'awaiting approval' }
  }
  return null
}

/** ↑/↓ (and Home/End) between popover rows, wrapping (mirrors `Rail.tsx`). */
function handleMenuArrows(e: KeyboardEvent<HTMLElement>) {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return
  const target = e.target as HTMLElement
  if (e.defaultPrevented || !e.currentTarget.contains(target) || target.tagName === 'INPUT') return
  const items = [...e.currentTarget.querySelectorAll<HTMLElement>('[data-rail-item]:not([disabled])')]
  if (!items.length) return
  e.preventDefault()
  const i = items.indexOf(document.activeElement as HTMLElement)
  const n = items.length
  const next = e.key === 'Home' ? 0 : e.key === 'End' ? n - 1 : e.key === 'ArrowDown' ? (i + 1) % n : i <= 0 ? n - 1 : i - 1
  items[next]?.focus()
}

function DeckMenuItem({
  d,
  active,
  onPick,
  onPin,
  onCustomizePin,
  onUnpin,
}: {
  d: DeckSummary
  active?: string
  onPick(): void
  onPin?(deck: DeckSummary): void
  onCustomizePin?(deck: DeckSummary): void
  onUnpin?(deck: DeckSummary): void
}) {
  const title = d.title || 'Untitled Deck'
  const drag = useViewDrag(`/decks/${encodeURIComponent(d.id)}`, title)
  const iso = safeIsoTimestamp(d.updated_ms)
  const dot = deckStatusDot(d)
  const [menuOpen, setMenuOpen] = useState(false)
  const hasPinMenu = Boolean(onPin || onCustomizePin || onUnpin)
  const isPinned = Boolean(d.pin)

  return (
    <li className="group/deck-pop-row relative flex items-center">
      <Link
        to="/decks/$id"
        params={{ id: d.id }}
        {...drag}
        className={cn(ROW, 'min-w-0 flex-1', d.id === active && 'bg-accent')}
        onClick={onPick}
        onContextMenu={(e) => {
          if (!hasPinMenu) return
          e.preventDefault()
          setMenuOpen(true)
        }}
        data-deck={d.id}
        data-rail-item
      >
        {isPinned && <Pin className="size-3 shrink-0 text-fg-tertiary" aria-hidden />}
        <span className="min-w-0 flex-1 truncate">{title}</span>
        {dot && <span className={cn('size-1.5 shrink-0 rounded-full', dot.className)} aria-label={dot.label} />}
        {iso && <span className="shrink-0 text-[11px] text-fg-tertiary">{ago(iso)}</span>}
      </Link>
      {hasPinMenu && (
        <DropdownMenu open={menuOpen} onOpenChange={setMenuOpen}>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              aria-label={`Deck options for ${title}`}
              className="flex size-6 shrink-0 items-center justify-center rounded-md text-fg-tertiary outline-hidden hover:bg-accent hover:text-accent-foreground pointer-fine:opacity-0 pointer-fine:group-hover/deck-pop-row:opacity-100 pointer-fine:group-focus-within/deck-pop-row:opacity-100 data-[state=open]:opacity-100"
              data-deck-pop-menu-trigger={d.id}
            >
              <MoreHorizontal className="size-3.5" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            {!isPinned && onPin && (
              <DropdownMenuItem
                onSelect={() => {
                  setMenuOpen(false)
                  onPin(d)
                }}
                data-deck-pop-pin={d.id}
              >
                <Pin /> Pin to sidebar
              </DropdownMenuItem>
            )}
            {isPinned && onCustomizePin && (
              <DropdownMenuItem
                onSelect={() => {
                  setMenuOpen(false)
                  onCustomizePin(d)
                }}
                data-deck-pop-customize={d.id}
              >
                <Palette /> Change icon…
              </DropdownMenuItem>
            )}
            {isPinned && onUnpin && (
              <DropdownMenuItem
                variant="destructive"
                onSelect={() => {
                  setMenuOpen(false)
                  onUnpin(d)
                }}
                data-deck-pop-unpin={d.id}
              >
                <PinOff /> Unpin
              </DropdownMenuItem>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
      )}
    </li>
  )
}

/**
 * The Decks popover menu: New deck, Workspace Pulse (Example), the newest `POPOVER_CAP` decks, and All decks.
 * Pure, directly unit-tested.
 */
export function DecksMenu({
  rows,
  active,
  creating,
  isPending,
  isError,
  errorMessage,
  onNew,
  onNewExample,
  onPick,
  onPin,
  onCustomizePin,
  onUnpin,
}: {
  rows: readonly DeckSummary[]
  active?: string
  creating?: boolean
  isPending?: boolean
  isError?: boolean
  errorMessage?: string
  onNew(placement?: DropPlacement): void
  onNewExample?(placement?: DropPlacement): void
  onPick(): void
  onPin?(deck: DeckSummary): void
  onCustomizePin?(deck: DeckSummary): void
  onUnpin?(deck: DeckSummary): void
}) {
  const dragNew = useCreateDrag(
    'New deck',
    (placement) => {
      onNew(placement)
    },
    { disabled: creating },
  )
  const dragExample = useCreateDrag(
    'Workspace Pulse (Example)',
    (placement) => {
      onNewExample?.(placement)
    },
    { disabled: creating || !onNewExample },
  )
  const dragAll = useViewDrag('/decks', 'Decks')
  return (
    <div className="flex flex-col gap-0.5" data-decks-menu onKeyDown={handleMenuArrows}>
      <button type="button" className={ROW} disabled={creating} {...dragNew} onClick={() => onNew()} data-rail-item>
        <Plus className="size-4 shrink-0" /> <span className="truncate">New deck</span>
      </button>
      {onNewExample && (
        <button type="button" className={ROW} disabled={creating} {...dragExample} onClick={() => onNewExample()} data-rail-item>
          <Sparkles className="size-4 shrink-0" /> <span className="truncate">Workspace Pulse (Example)</span>
        </button>
      )}
      {rows.length > 0 && (
        <>
          <div className="my-1 h-px bg-border" />
          <ul>
            {rows.slice(0, POPOVER_CAP).map((d) => (
              <DeckMenuItem
                key={d.id}
                d={d}
                active={active}
                onPick={onPick}
                onPin={onPin}
                onCustomizePin={onCustomizePin}
                onUnpin={onUnpin}
              />
            ))}
          </ul>
        </>
      )}
      {rows.length === 0 && isPending && (
        <p className="px-2 py-1.5 text-xs text-fg-tertiary" data-decks-loading>
          Loading decks…
        </p>
      )}
      {rows.length === 0 && isError && (
        <p className="px-2 py-1.5 text-xs text-danger" data-decks-error>
          {errorMessage || 'Could not load decks.'}
        </p>
      )}
      <div className="my-1 h-px bg-border" />
      <Link to="/decks" {...dragAll} className={cn(ROW, 'text-xs text-fg-secondary')} onClick={onPick} data-rail-item>
        All decks{rows.length > POPOVER_CAP ? ` (${rows.length})` : ''} →
      </Link>
    </div>
  )
}

/** Extract the open deck's id from a pathname (`/decks/<id>`), `''` on `/decks`, undefined elsewhere. */
export function deckIdFromPath(path: string): string | undefined {
  if (path === '/decks') return ''
  if (!path.startsWith('/decks/')) return undefined
  const raw = path.slice('/decks/'.length)
  try {
    return decodeURIComponent(raw)
  } catch {
    return raw
  }
}

/** The open deck's id (`/decks/<id>`), `''` on the list page, undefined elsewhere. */
function useDeckHere(): string | undefined {
  const path = useRouterState({ select: (s) => s.location.pathname })
  return deckIdFromPath(path)
}

/** One popover listing recent decks around `trigger` (expanded row or collapsed rail button). */
function DecksPopover({
  trigger,
  side,
  active,
  wrap = (t) => t,
}: {
  trigger: ReactNode
  side: 'right' | 'bottom'
  active: string | undefined
  wrap?(trigger: ReactNode): ReactNode
}) {
  const [open, setOpen] = useState(false)
  const [pinTarget, setPinTarget] = useState<DeckSummary | null>(null)
  const dragging = usePanes((s) => s.drag !== null)
  const dragged = useRef(false)
  useEffect(() => {
    if (dragging) dragged.current = open
    else if (dragged.current) {
      dragged.current = false
      setOpen(false)
    }
  }, [dragging, open])
  const navigate = useNavigate()
  const list = useDecksList()
  const create = useCreateDeck()
  const setPin = useSetDeckPin()

  const createAndOpen = (example: boolean, placement?: DropPlacement) => {
    create.mutate(example ? { example: true } : { title: 'Untitled Deck' }, {
      onSuccess: (detail) => {
        setOpen(false)
        if (placement) {
          openCreatedInPane(
            { kind: 'view', path: `/decks/${encodeURIComponent(detail.doc.doc_id)}`, title: detail.doc.title || 'Untitled Deck' },
            navigate,
            {
              placement,
              isMobile: isMobileLayout(),
              fallback: () => void navigate({ to: '/decks/$id', params: { id: detail.doc.doc_id } }),
            },
          )
        } else {
          void navigate({ to: '/decks/$id', params: { id: detail.doc.doc_id } })
        }
      },
    })
  }

  return (
    <>
      <Popover
        open={open}
        onOpenChange={(next) => {
          if (next && usePanes.getState().drag !== null) return
          setOpen(next)
        }}
      >
        {wrap(
          <PopoverTrigger
            asChild
            onKeyDown={(e) => {
              if (e.key === 'ArrowRight' && !open && usePanes.getState().drag === null) {
                e.preventDefault()
                setOpen(true)
              }
            }}
          >
            {trigger}
          </PopoverTrigger>,
        )}
        <PopoverContent
          side={side}
          align="start"
          aria-label="Decks"
          className={cn('w-64 p-1', dragging && 'pointer-events-none invisible')}
        >
          <DecksMenu
            rows={list.data ?? []}
            active={active}
            creating={create.isPending}
            isPending={list.isPending}
            isError={list.isError}
            errorMessage={list.error?.message}
            onNew={(placement) => createAndOpen(false, placement)}
            onNewExample={(placement) => createAndOpen(true, placement)}
            onPick={() => setOpen(false)}
            onPin={(deck) => {
              setOpen(false)
              setPinTarget(deck)
            }}
            onCustomizePin={(deck) => {
              setOpen(false)
              setPinTarget(deck)
            }}
            onUnpin={(deck) => {
              setOpen(false)
              setPin.mutate({ deck_id: deck.id, pinned: false })
            }}
          />
        </PopoverContent>
      </Popover>

      {pinTarget && (
        <DeckPinDialog
          open={Boolean(pinTarget)}
          onOpenChange={(next) => {
            if (!next) setPinTarget(null)
          }}
          deckTitle={pinTarget.title || 'Untitled Deck'}
          pin={pinTarget.pin}
          busy={setPin.isPending}
          onSave={(values) => {
            setPin.mutate(
              {
                deck_id: pinTarget.id,
                pinned: true,
                icon: values.icon,
                color: values.color ?? '',
                label: values.label ?? '',
              },
              {
                onSuccess: () => {
                  setPinTarget(null)
                  notify(pinTarget.pin ? 'Updated pinned deck' : 'Pinned to sidebar')
                },
              },
            )
          }}
          onUnpin={() => {
            setPin.mutate(
              { deck_id: pinTarget.id, pinned: false },
              {
                onSuccess: () => {
                  setPinTarget(null)
                  notify('Unpinned from sidebar')
                },
              },
            )
          }}
        />
      )}
    </>
  )
}

/** Expanded sidebar Decks row (beside Whiteboards); click opens popover, drag creates `/decks` pane. */
export function DecksRow({ className }: { className?: string }) {
  const active = useDeckHere()
  const list = useDecksList()
  const activeIsPinned = Boolean(
    active && list.data?.some((d) => d.id === active && d.pin != null),
  )
  const drag = useViewDrag('/decks', 'Decks')
  return (
    <SidebarMenuItem>
      <DecksPopover
        side="right"
        active={active}
        trigger={
          <SidebarMenuButton
            {...drag}
            isActive={active !== undefined && !activeIsPinned}
            className={className}
            aria-label="Decks"
            data-decks-row-button
          >
            <Layers /> <span>Decks</span>
          </SidebarMenuButton>
        }
      />
    </SidebarMenuItem>
  )
}

/**
 * Collapsed left rail Decks button: ALWAYS exactly ONE Decks button in the rail regardless of how
 * many Decks exist. Clicking opens the Decks popover; dragging creates a `/decks` pane.
 */
export function DecksRail({ itemClass, wrap }: { itemClass: string; wrap(trigger: ReactNode): ReactNode }) {
  const active = useDeckHere()
  const list = useDecksList()
  const activeIsPinned = Boolean(
    active && list.data?.some((d) => d.id === active && d.pin != null),
  )
  const drag = useViewDrag('/decks', 'Decks')
  return (
    <DecksPopover
      side="right"
      active={active}
      wrap={wrap}
      trigger={
        <button
          type="button"
          {...drag}
          aria-label="Decks"
          data-decks-rail-button
          className={itemClass}
          data-active={(active !== undefined && !activeIsPinned) || undefined}
        >
          <Layers className="size-[18px]" />
        </button>
      }
    />
  )
}

/** Compute the minimal `(deck_id, order)` updates needed to move pinned item `index` by `delta` (`-1` or `+1`). */
export function computePinMoveUpdates(
  pinned: readonly DeckSummary[],
  index: number,
  delta: -1 | 1,
): Array<{ deck_id: string; order: number }> {
  const target = index + delta
  if (index < 0 || target < 0 || index >= pinned.length || target >= pinned.length) return []
  const reordered = pinned.slice()
  const [moved] = reordered.splice(index, 1)
  if (!moved) return []
  reordered.splice(target, 0, moved)
  const updates: Array<{ deck_id: string; order: number }> = []
  reordered.forEach((deck, idx) => {
    if (deck.pin?.order !== idx) {
      updates.push({ deck_id: deck.id, order: idx })
    }
  })
  return updates
}

function PinnedDeckMenuContent({
  canMoveUp,
  canMoveDown,
  onChangeIcon,
  onRenameLabel,
  onMoveUp,
  onMoveDown,
  onUnpin,
}: {
  canMoveUp: boolean
  canMoveDown: boolean
  onChangeIcon(): void
  onRenameLabel(): void
  onMoveUp(): void
  onMoveDown(): void
  onUnpin(): void
}) {
  return (
    <DropdownMenuContent align="end" data-pinned-deck-menu>
      <DropdownMenuItem onSelect={onChangeIcon} data-pinned-deck-action="change-icon">
        <Palette /> Change icon…
      </DropdownMenuItem>
      <DropdownMenuItem onSelect={onRenameLabel} data-pinned-deck-action="rename-label">
        <Pencil /> Rename label
      </DropdownMenuItem>
      {canMoveUp && (
        <DropdownMenuItem onSelect={onMoveUp} data-pinned-deck-action="move-up">
          <ArrowUp /> Move up
        </DropdownMenuItem>
      )}
      {canMoveDown && (
        <DropdownMenuItem onSelect={onMoveDown} data-pinned-deck-action="move-down">
          <ArrowDown /> Move down
        </DropdownMenuItem>
      )}
      <DropdownMenuSeparator />
      <DropdownMenuItem variant="destructive" onSelect={onUnpin} data-pinned-deck-action="unpin">
        <PinOff /> Unpin
      </DropdownMenuItem>
    </DropdownMenuContent>
  )
}

function openDeckBeside(
  deckId: string,
  title: string,
  navigate: ReturnType<typeof useNavigate>,
  isMobile: boolean,
) {
  const focused = usePanes.getState().focused
  openCreatedInPane(
    { kind: 'view', path: `/decks/${encodeURIComponent(deckId)}`, title },
    navigate,
    {
      placement: { target: focused ?? INSET_TARGET, edge: 'right' },
      isMobile,
      fallback: () => void navigate({ to: '/decks/$id', params: { id: deckId } }),
    },
  )
}

function PinnedDeckExpandedRow({
  deck,
  active,
  className,
  canMoveUp,
  canMoveDown,
  onChangeIcon,
  onRenameLabel,
  onMoveUp,
  onMoveDown,
  onUnpin,
}: {
  deck: DeckSummary
  active: boolean
  className?: string
  canMoveUp: boolean
  canMoveDown: boolean
  onChangeIcon(): void
  onRenameLabel(nextLabel: string): void
  onMoveUp(): void
  onMoveDown(): void
  onUnpin(): void
}) {
  const navigate = useNavigate()
  const { isMobile, setOpenMobile } = useSidebar()
  const [menuOpen, setMenuOpen] = useState(false)
  const [renaming, setRenaming] = useState<string | null>(null)
  const label = deckPinDisplayLabel(deck)
  const Icon = deckPinIcon(deck.pin?.icon)
  const colorClass = deckPinColorClass(deck.pin?.color)
  const dot = deckStatusDot(deck)
  const drag = useViewDrag(`/decks/${encodeURIComponent(deck.id)}`, label)

  const commitRename = () => {
    const next = renaming
    setRenaming(null)
    if (next === null) return
    const trimmed = next.trim()
    const currentCustom = deck.pin?.label?.trim() ?? ''
    if (trimmed !== currentCustom) {
      onRenameLabel(trimmed)
    }
  }

  const handleClick = (e: MouseEvent<HTMLAnchorElement>) => {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey) {
      e.preventDefault()
      if (isMobile) setOpenMobile(false)
      openDeckBeside(deck.id, label, navigate, isMobile)
      return
    }
    if (isMobile) setOpenMobile(false)
  }

  const handleAuxClick = (e: MouseEvent<HTMLAnchorElement>) => {
    if (e.button === 1) {
      e.preventDefault()
      if (isMobile) setOpenMobile(false)
      openDeckBeside(deck.id, label, navigate, isMobile)
    }
  }

  return (
    <SidebarMenuItem className="group/pinned-deck relative" data-pinned-deck-row={deck.id}>
      {renaming !== null ? (
        <div className="flex h-9 items-center gap-2 rounded-[10px] px-2.5">
          <Icon className={cn('size-4 shrink-0', colorClass ?? 'text-fg-secondary')} aria-hidden />
          <input
            autoFocus
            aria-label={`Rename label for ${deck.title || 'Untitled Deck'}`}
            placeholder={deck.title || 'Untitled Deck'}
            maxLength={80}
            value={renaming}
            onChange={(e) => setRenaming(e.target.value)}
            onBlur={commitRename}
            onKeyDown={(e) => {
              if (e.key === 'Enter') e.currentTarget.blur()
              else if (e.key === 'Escape') {
                setRenaming(null)
                e.currentTarget.blur()
              }
            }}
            className="h-7 min-w-0 flex-1 rounded-md border border-fg-accent bg-background px-1.5 text-sm outline-none"
            data-pinned-deck-rename-input={deck.id}
          />
        </div>
      ) : (
        <>
          <SidebarMenuButton
            asChild
            isActive={active}
            className={cn(className, 'pointer-fine:pr-8')}
          >
            <Link
              to="/decks/$id"
              params={{ id: deck.id }}
              {...drag}
              aria-label={label}
              title={label}
              data-pinned-deck={deck.id}
              onClick={handleClick}
              onAuxClick={handleAuxClick}
              onContextMenu={(e) => {
                e.preventDefault()
                setMenuOpen(true)
              }}
            >
              <Icon className={cn('size-4 shrink-0', colorClass)} aria-hidden />
              <span className="min-w-0 flex-1 truncate">{label}</span>
              {dot && (
                <span
                  className={cn('size-1.5 shrink-0 rounded-full', dot.className)}
                  aria-label={dot.label}
                  data-pinned-deck-dot={dot.label}
                />
              )}
            </Link>
          </SidebarMenuButton>
          <DropdownMenu open={menuOpen} onOpenChange={setMenuOpen}>
            <DropdownMenuTrigger asChild>
              <SidebarMenuAction
                showOnHover
                aria-label={`Pinned deck options for ${label}`}
                className="top-2 right-2"
                data-pinned-deck-menu-trigger={deck.id}
              >
                <MoreHorizontal />
              </SidebarMenuAction>
            </DropdownMenuTrigger>
            <PinnedDeckMenuContent
              canMoveUp={canMoveUp}
              canMoveDown={canMoveDown}
              onChangeIcon={() => {
                setMenuOpen(false)
                onChangeIcon()
              }}
              onRenameLabel={() => {
                setMenuOpen(false)
                setRenaming(deck.pin?.label ?? '')
              }}
              onMoveUp={() => {
                setMenuOpen(false)
                onMoveUp()
              }}
              onMoveDown={() => {
                setMenuOpen(false)
                onMoveDown()
              }}
              onUnpin={() => {
                setMenuOpen(false)
                onUnpin()
              }}
            />
          </DropdownMenu>
        </>
      )}
    </SidebarMenuItem>
  )
}

/**
 * Expanded sidebar pinned Deck rows, rendered directly below the `Decks` row.
 * Renders nothing when no Decks are pinned.
 */
export function PinnedDecksRows({
  className,
  decks: decksOverride,
}: {
  className?: string
  /** Optional decks override for unit tests. */
  decks?: readonly DeckSummary[]
}) {
  const active = useDeckHere()
  const list = useDecksList(50, decksOverride === undefined)
  const setPin = useSetDeckPin()
  const [editingDeck, setEditingDeck] = useState<DeckSummary | null>(null)

  const pinned = useMemo(
    () => sortPinnedDecks(decksOverride ?? list.data ?? []),
    [decksOverride, list.data],
  )

  if (pinned.length === 0) return null

  const move = (index: number, delta: -1 | 1) => {
    for (const u of computePinMoveUpdates(pinned, index, delta)) {
      setPin.mutate({ deck_id: u.deck_id, pinned: true, order: u.order })
    }
  }

  return (
    <>
      {pinned.map((d, i) => (
        <PinnedDeckExpandedRow
          key={d.id}
          deck={d}
          active={active === d.id}
          className={className}
          canMoveUp={i > 0}
          canMoveDown={i < pinned.length - 1}
          onChangeIcon={() => setEditingDeck(d)}
          onRenameLabel={(nextLabel) => {
            setPin.mutate({ deck_id: d.id, pinned: true, label: nextLabel })
          }}
          onMoveUp={() => move(i, -1)}
          onMoveDown={() => move(i, 1)}
          onUnpin={() => {
            setPin.mutate({ deck_id: d.id, pinned: false })
          }}
        />
      ))}
      {editingDeck && (
        <DeckPinDialog
          open={Boolean(editingDeck)}
          onOpenChange={(next) => {
            if (!next) setEditingDeck(null)
          }}
          deckTitle={editingDeck.title || 'Untitled Deck'}
          pin={editingDeck.pin}
          busy={setPin.isPending}
          onSave={(values: DeckPinSaveValues) => {
            setPin.mutate(
              {
                deck_id: editingDeck.id,
                pinned: true,
                icon: values.icon,
                color: values.color ?? '',
                label: values.label ?? '',
              },
              {
                onSuccess: () => {
                  setEditingDeck(null)
                  notify('Updated pinned deck')
                },
              },
            )
          }}
          onUnpin={() => {
            setPin.mutate(
              { deck_id: editingDeck.id, pinned: false },
              {
                onSuccess: () => {
                  setEditingDeck(null)
                  notify('Unpinned from sidebar')
                },
              },
            )
          }}
        />
      )}
    </>
  )
}

function PinnedDeckRailItem({
  deck,
  active,
  itemClass,
  wrap,
  canMoveUp,
  canMoveDown,
  onChangeIcon,
  onRenameLabel,
  onMoveUp,
  onMoveDown,
  onUnpin,
}: {
  deck: DeckSummary
  active: boolean
  itemClass: string
  wrap(label: string, trigger: ReactNode): ReactNode
  canMoveUp: boolean
  canMoveDown: boolean
  onChangeIcon(): void
  onRenameLabel(): void
  onMoveUp(): void
  onMoveDown(): void
  onUnpin(): void
}) {
  const navigate = useNavigate()
  const [menuOpen, setMenuOpen] = useState(false)
  const label = deckPinDisplayLabel(deck)
  const Icon = deckPinIcon(deck.pin?.icon)
  const colorClass = deckPinColorClass(deck.pin?.color)
  const dot = deckStatusDot(deck)
  const drag = useViewDrag(`/decks/${encodeURIComponent(deck.id)}`, label)

  const handleClick = (e: MouseEvent<HTMLAnchorElement>) => {
    if ((e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey) {
      e.preventDefault()
      openDeckBeside(deck.id, label, navigate, isMobileLayout())
    }
  }

  const handleAuxClick = (e: MouseEvent<HTMLAnchorElement>) => {
    if (e.button === 1) {
      e.preventDefault()
      openDeckBeside(deck.id, label, navigate, isMobileLayout())
    }
  }

  return (
    <DropdownMenu open={menuOpen} onOpenChange={setMenuOpen}>
      {wrap(
        label,
        <DropdownMenuTrigger asChild>
          <Link
            to="/decks/$id"
            params={{ id: deck.id }}
            {...drag}
            aria-label={label}
            className={itemClass}
            data-active={active || undefined}
            data-pinned-deck-rail={deck.id}
            onPointerDown={(e) => {
              // Prevent Radix DropdownMenuTrigger from opening the menu on left-click; only right-click opens it.
              if (e.button === 0) {
                drag.onPointerDown?.(e)
              }
            }}
            onClick={handleClick}
            onAuxClick={handleAuxClick}
            onContextMenu={(e) => {
              e.preventDefault()
              setMenuOpen(true)
            }}
          >
            <span className="relative inline-flex">
              <Icon className={cn('size-[18px]', colorClass)} aria-hidden />
              {dot && (
                <span
                  className={cn(ICON_MARK, dot.className)}
                  aria-label={dot.label}
                  data-pinned-deck-dot={dot.label}
                />
              )}
            </span>
          </Link>
        </DropdownMenuTrigger>,
      )}
      <PinnedDeckMenuContent
        canMoveUp={canMoveUp}
        canMoveDown={canMoveDown}
        onChangeIcon={() => {
          setMenuOpen(false)
          onChangeIcon()
        }}
        onRenameLabel={() => {
          setMenuOpen(false)
          onRenameLabel()
        }}
        onMoveUp={() => {
          setMenuOpen(false)
          onMoveUp()
        }}
        onMoveDown={() => {
          setMenuOpen(false)
          onMoveDown()
        }}
        onUnpin={() => {
          setMenuOpen(false)
          onUnpin()
        }}
      />
    </DropdownMenu>
  )
}

/**
 * Collapsed left rail pinned Deck icon buttons, rendered directly below the `Decks` rail icon.
 * Renders nothing when no Decks are pinned.
 */
export function PinnedDecksRail({
  itemClass,
  wrap,
  decks: decksOverride,
}: {
  itemClass: string
  wrap(label: string, trigger: ReactNode): ReactNode
  /** Optional decks override for unit tests. */
  decks?: readonly DeckSummary[]
}) {
  const active = useDeckHere()
  const list = useDecksList(50, decksOverride === undefined)
  const setPin = useSetDeckPin()
  const [editing, setEditing] = useState<{ deck: DeckSummary; focusLabel: boolean } | null>(null)

  const pinned = useMemo(
    () => sortPinnedDecks(decksOverride ?? list.data ?? []),
    [decksOverride, list.data],
  )

  if (pinned.length === 0) return null

  const move = (index: number, delta: -1 | 1) => {
    for (const u of computePinMoveUpdates(pinned, index, delta)) {
      setPin.mutate({ deck_id: u.deck_id, pinned: true, order: u.order })
    }
  }

  return (
    <>
      {pinned.map((d, i) => (
        <PinnedDeckRailItem
          key={d.id}
          deck={d}
          active={active === d.id}
          itemClass={itemClass}
          wrap={wrap}
          canMoveUp={i > 0}
          canMoveDown={i < pinned.length - 1}
          onChangeIcon={() => setEditing({ deck: d, focusLabel: false })}
          onRenameLabel={() => setEditing({ deck: d, focusLabel: true })}
          onMoveUp={() => move(i, -1)}
          onMoveDown={() => move(i, 1)}
          onUnpin={() => {
            setPin.mutate({ deck_id: d.id, pinned: false })
          }}
        />
      ))}
      {editing && (
        <DeckPinDialog
          open={Boolean(editing)}
          onOpenChange={(next) => {
            if (!next) setEditing(null)
          }}
          deckTitle={editing.deck.title || 'Untitled Deck'}
          pin={editing.deck.pin}
          focusLabel={editing.focusLabel}
          busy={setPin.isPending}
          onSave={(values: DeckPinSaveValues) => {
            setPin.mutate(
              {
                deck_id: editing.deck.id,
                pinned: true,
                icon: values.icon,
                color: values.color ?? '',
                label: values.label ?? '',
              },
              {
                onSuccess: () => {
                  setEditing(null)
                  notify('Updated pinned deck')
                },
              },
            )
          }}
          onUnpin={() => {
            setPin.mutate(
              { deck_id: editing.deck.id, pinned: false },
              {
                onSuccess: () => {
                  setEditing(null)
                  notify('Unpinned from sidebar')
                },
              },
            )
          }}
        />
      )}
    </>
  )
}
