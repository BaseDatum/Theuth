import { Link, useRouterState } from '@tanstack/react-router'
import {
  ChevronRight,
  LayoutTemplate,
  MoreHorizontal,
  Newspaper,
  Palette,
  Pin,
  PinOff,
  Plus,
  Sparkles,
} from 'lucide-react'
import { type KeyboardEvent, useState } from 'react'
import { useCreateDrag, useViewDrag } from '@/components/chat/Panes'
import { type DeckSummary, safeIsoTimestamp } from '@/components/decks/types'
import { useDecksList } from '@/components/decks/useDeckLive'
import { ago } from '@/components/sidebar/AgentTree'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { type DropPlacement } from '@/lib/panes'
import { cn } from '@/lib/utils'
import { POPOVER_CAP } from './Rail'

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

/** Built-in deck templates offered under "From template" (249 D10). */
export const DECK_TEMPLATES = [
  {
    id: 'front-page',
    title: 'Front page',
    description: 'Personal front page written from your RSS feeds',
  },
] as const

/**
 * The Decks menu: New deck, Workspace Pulse (Example), From template, the newest `POPOVER_CAP` decks, and All decks.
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
  onNewTemplate,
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
  onNewTemplate?(template: string, placement?: DropPlacement): void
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
      {onNewTemplate && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <button
              type="button"
              className={ROW}
              disabled={creating}
              data-decks-from-template
              data-rail-item
            >
              <LayoutTemplate className="size-4 shrink-0" />
              <span className="min-w-0 flex-1 truncate">From template</span>
              <ChevronRight className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent side="right" align="start" className="w-56">
            {DECK_TEMPLATES.map((tpl) => (
              <DropdownMenuItem
                key={tpl.id}
                data-deck-template={tpl.id}
                onSelect={() => onNewTemplate(tpl.id)}
              >
                <Newspaper className="size-4 shrink-0" />
                <div className="min-w-0">
                  <div className="truncate text-xs font-medium">{tpl.title}</div>
                  <div className="truncate text-[11px] text-fg-tertiary">{tpl.description}</div>
                </div>
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>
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

/** True while the open route is a pinned deck: its own sidebar row is the active one, so the Library row is not. */
export function usePinnedDeckOpen(): boolean {
  const open = deckIdFromPath(useRouterState({ select: (s) => s.location.pathname }))
  const list = useDecksList(50, true)
  return Boolean(open && list.data?.some((d) => d.id === open && d.pin != null))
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
