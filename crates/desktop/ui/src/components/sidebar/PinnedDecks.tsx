import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { type MouseEvent, type ReactNode, useMemo } from 'react'
import { useViewDrag } from '@/components/chat/Panes'
import { deckPinColorClass, deckPinDisplayLabel, deckPinIcon, sortPinnedDecks } from '@/components/decks/DeckPinIcons'
import type { DeckSummary } from '@/components/decks/types'
import { useDecksList } from '@/components/decks/useDeckLive'
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from '@/components/ui/sidebar'
import { openTabInActivePane } from '@/lib/panes'
import { canPopout, openPopout } from '@/lib/popout'
import { cn } from '@/lib/utils'
import { deckIdFromPath, deckStatusDot } from './Decks'
import { type OpenMode, openLibraryTarget, resolveOpenMode } from './LibraryPopover'
import { ICON_MARK } from './Rail'
import { openInPaneBeside, SidebarRowActions } from './SidebarRowActions'

/** What the collapsed rail's hover label offers for one pinned deck (the same shape `RailTip` takes). */
export type PinnedDeckTipActions = {
  name: string
  onOpenPane(): void
  onOpenWindow(): void
}

/**
 * Pinned decks in pin order (`sortPinnedDecks`) and the open deck's id, shared by the expanded rows and the rail.
 *
 * The pin lives on the deck list the app already loads: `deck_list(50)` returns the 50 most recently updated decks and
 * the engine joins each deck's pin onto that page (`crates/decks/src/owner.rs` `ListDecks`). A pinned deck older than
 * the 50 most recent is therefore not in this list and cannot show here; no extra fetch is made for it.
 */
function usePinnedDecks(): { pinned: DeckSummary[]; active: string | undefined } {
  const list = useDecksList(50, true)
  const path = useRouterState({ select: (s) => s.location.pathname })
  const pinned = useMemo(() => sortPinnedDecks(list.data ?? []), [list.data])
  return { pinned, active: deckIdFromPath(path) }
}

/** One pinned deck's label, icon, colour, route and every way to open it. */
function usePinnedDeck(deck: DeckSummary) {
  const navigate = useNavigate()
  const { isMobile, setOpenMobile } = useSidebar()
  const label = deckPinDisplayLabel(deck)
  const path = `/decks/${encodeURIComponent(deck.id)}`
  const drag = useViewDrag(path, label)
  const open = (mode: OpenMode) => {
    if (isMobile) setOpenMobile(false)
    openLibraryTarget({
      payload: { kind: 'view', path, title: label },
      popout: { kind: 'deck', deck: deck.id, title: label },
      mode,
      navigate,
      isMobile,
      fallback: () => void navigate({ to: '/decks/$id', params: { id: deck.id } }),
    })
  }
  return {
    label,
    Icon: deckPinIcon(deck.pin?.icon),
    colorClass: deckPinColorClass(deck.pin?.color),
    dot: deckStatusDot(deck),
    drag,
    // Plain click opens as a new tab in the active pane (or follows the link when no pane is open / on phone);
    // ⌘/Ctrl/⌥/⇧ pick the Library open modes, middle click opens beside.
    onClick: (e: MouseEvent<HTMLAnchorElement>) => {
      if (e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) {
        e.preventDefault()
        open(resolveOpenMode(e))
      } else if (isMobile) {
        setOpenMobile(false)
      } else if (!e.defaultPrevented && e.button === 0 && openTabInActivePane({ kind: 'view', path, title: label }) !== null) {
        e.preventDefault()
      }
    },
    onAuxClick: (e: MouseEvent<HTMLAnchorElement>) => {
      if (e.button !== 1) return
      e.preventDefault()
      open('beside')
    },
    openPane: () => {
      if (isMobile) setOpenMobile(false)
      openInPaneBeside({ kind: 'view', path, title: label }, navigate, {
        isMobile,
        fallback: () => void navigate({ to: '/decks/$id', params: { id: deck.id } }),
      })
    },
    openWindow: () => void openPopout({ kind: 'deck', deck: deck.id, title: label }),
  }
}

function PinnedDeckRow({ deck, active, className }: { deck: DeckSummary; active: boolean; className?: string }) {
  const { isMobile } = useSidebar()
  const d = usePinnedDeck(deck)
  const pad = isMobile ? undefined : canPopout() ? 'pr-14' : 'pr-8'
  return (
    <SidebarMenuItem className="group/popout-row" data-pinned-deck-row={deck.id}>
      <SidebarMenuButton asChild isActive={active} className={cn(className, pad)}>
        <Link
          to="/decks/$id"
          params={{ id: deck.id }}
          {...d.drag}
          aria-label={d.label}
          aria-current={active ? 'page' : undefined}
          data-pinned-deck={deck.id}
          onClick={d.onClick}
          onAuxClick={d.onAuxClick}
        >
          <d.Icon className={d.colorClass} aria-hidden />
          <span className="min-w-0 flex-1 truncate">{d.label}</span>
          {d.dot && (
            <span
              className={cn('size-1.5 shrink-0 rounded-full', d.dot.className)}
              aria-label={d.dot.label}
              data-pinned-deck-dot={d.dot.label}
            />
          )}
        </Link>
      </SidebarMenuButton>
      <SidebarRowActions
        name={d.label}
        onOpenPane={d.openPane}
        onOpenWindow={d.openWindow}
        className="absolute top-1.5 right-1.5 z-10"
      />
    </SidebarMenuItem>
  )
}

/** Expanded sidebar: one row per pinned deck, right after the Vault row (before the Desks). Renders nothing when none is pinned. */
export function PinnedDecksRows({ className }: { className?: string }) {
  const { pinned, active } = usePinnedDecks()
  return (
    <>
      {pinned.map((deck) => (
        <PinnedDeckRow key={deck.id} deck={deck} active={active === deck.id} className={className} />
      ))}
    </>
  )
}

function PinnedDeckRailItem({
  deck,
  active,
  itemClass,
  wrap,
}: {
  deck: DeckSummary
  active: boolean
  itemClass: string
  wrap(label: string, actions: PinnedDeckTipActions, trigger: ReactNode): ReactNode
}) {
  const d = usePinnedDeck(deck)
  return wrap(
    d.label,
    { name: d.label, onOpenPane: d.openPane, onOpenWindow: d.openWindow },
    <Link
      to="/decks/$id"
      params={{ id: deck.id }}
      {...d.drag}
      aria-label={d.label}
      aria-current={active ? 'page' : undefined}
      className={itemClass}
      data-active={active || undefined}
      data-pinned-deck-rail={deck.id}
      onClick={d.onClick}
      onAuxClick={d.onAuxClick}
    >
      <span className="relative inline-flex">
        <d.Icon className={cn('size-[18px]', d.colorClass)} aria-hidden />
        {d.dot && (
          <span
            className={cn(ICON_MARK, d.dot.className)}
            aria-label={d.dot.label}
            data-pinned-deck-dot={d.dot.label}
          />
        )}
      </span>
    </Link>,
  )
}

/** Collapsed rail: one icon per pinned deck (its icon and colour) with a hover label, right after the Vault icon. */
export function PinnedDecksRail({
  itemClass,
  wrap,
}: {
  itemClass: string
  wrap(label: string, actions: PinnedDeckTipActions, trigger: ReactNode): ReactNode
}) {
  const { pinned, active } = usePinnedDecks()
  return (
    <>
      {pinned.map((deck) => (
        <PinnedDeckRailItem key={deck.id} deck={deck} active={active === deck.id} itemClass={itemClass} wrap={wrap} />
      ))}
    </>
  )
}
