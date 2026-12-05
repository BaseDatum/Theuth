// 97b: the tabs ARE the title bar. Every page of a grouped section (Agents · Tasks · Routines, or the seven Library
// pages, or a Settings category) starts with this 52 px band: the sidebar toggle + search when the rail is closed or on
// a phone, then the section's tabs filling the width. No TabsContent: the page below IS the content; a tab is a
// navigation to its route. A popped window has no sidebar and its own OS title bar, so it renders nothing — except a
// page window (`page` popout), whose tabs are how it moves between the section's pages.

import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { ArrowLeft, type LucideIcon, Vault } from 'lucide-react'
import type { ReactNode } from 'react'
import { useViewDrag } from '@/components/chat/Panes'
import { libraryReturnFresh, libraryReturnSearch, useLibraryOrigin } from '@/components/library/origin'
import { SidebarToggleIcon } from '@/components/icons/SidebarToggleIcon'
import { SearchTrigger } from '@/components/sidebar/SearchTrigger'
import { Button } from '@/components/ui/button'
import { useSidebar } from '@/components/ui/sidebar'
import { cornerPad, headerToggle } from '@/lib/sidebar-corner'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { isMacDesktop } from '@/lib/hotkeys'
import { GROUPS, type Group, type Tab, sectionOf, tabOf } from '@/lib/nav'
import { POPOUT, isPopout } from '@/lib/popout'
import { useInsideTile } from '@/components/tiles/tile-context'
import { cn } from '@/lib/utils'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

/** One tab of a band: `id` is what `onValueChange` receives. `tag` trails the label where labels show; `dim` greys a
 * tab that still opens (Settings: not on this machine), and `hint` replaces its tooltip. */
export type BandTab = { id: string; label: string; icon: LucideIcon; tag?: ReactNode; dim?: boolean; hint?: string }

/**
 * Compact header bar for Library sub-pages (detail views).
 * Replaces the former 10-tab Library strip now that `/library` hosts the unified Library view.
 */
export function LibraryBackBand({ pathname, restore = false }: { pathname: string; restore?: boolean }) {
  const sidebar = useSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  if (!insideTile && isPopout() && POPOUT?.kind !== 'page') return null
  const activeTab = tabOf('library', pathname)
  const meta = activeTab ? GROUPS.library.find((t) => t.to === activeTab) : undefined
  const Icon = meta?.icon
  const label = meta?.label
  return (
    <header
      data-tauri-drag-region={(!insideTile && mac) || undefined}
      data-library-back-band
      className={cn(
        'flex min-w-0 shrink-0 items-center gap-2 border-b border-border-subtle px-3',
        insideTile ? 'h-10' : 'h-[52px]',
        !insideTile && mac && cornerPad(sidebar),
      )}
    >
      {!insideTile && <SidebarLead />}
      <Link
        to="/library"
        // `restore`: the page was opened from the full Library, so Back brings its chips and search with it.
        search={restore ? libraryReturnSearch() : undefined}
        className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2 text-xs font-medium text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
      >
        <ArrowLeft className="size-3.5 shrink-0" aria-hidden />
        <span>Library</span>
      </Link>
      {label && (
        <>
          <span className="text-xs text-fg-tertiary" aria-hidden>/</span>
          <span className="inline-flex min-w-0 items-center gap-1.5 text-sm font-semibold text-foreground">
            {Icon && <Icon className="size-4 shrink-0 text-fg-tertiary" aria-hidden />}
            <span className="truncate">{label}</span>
          </span>
        </>
      )}
    </header>
  )
}

/** True where the shell draws the Library band (`LibraryOriginBand`): the page was opened from the full Library, in the main window. A page there needs no back control of its own. */
export function useOriginBandShown(): boolean {
  const origin = useLibraryOrigin()
  const insideTile = useInsideTile()
  // Tiles and pop-outs are not the Library's pages: no band (a page pop-out is outside the shell and never carries the origin).
  return origin && !insideTile && !isPopout()
}

/**
 * The Library back band over any page opened from the full Library (`?from=library`), rendered once by the shell above the
 * routed page. Pages that draw their own `SectionBand group="library"` defer to it (see `SectionBand`). Nothing otherwise.
 */
export function LibraryOriginBand() {
  const shown = useOriginBandShown()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  return shown ? <LibraryBackBand pathname={pathname} restore /> : null
}

/** Top-level header bar for the Vault screen (`/secrets` / `/vault`): no Library back-bar. */
function VaultBand() {
  const sidebar = useSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  if (!insideTile && isPopout() && POPOUT?.kind !== 'page') return null
  return (
    <header
      data-tauri-drag-region={(!insideTile && mac) || undefined}
      data-vault-band
      className={cn(
        'flex min-w-0 shrink-0 items-center gap-2 border-b border-border-subtle px-3',
        insideTile ? 'h-10' : 'h-[52px]',
        !insideTile && mac && cornerPad(sidebar),
      )}
    >
      {!insideTile && <SidebarLead />}
      <span className="inline-flex min-w-0 items-center gap-1.5 text-sm font-semibold text-foreground">
        <Vault className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
        <span className="truncate">Vault</span>
      </span>
    </header>
  )
}

/** The band of a sidebar group (Agents, Projects, or Library's back-bar on detail routes; Vault uses a top-level header). */
export function SectionBand({ group }: { group: Group }) {
  const discovery = useConnection(s => s.discovery)
  const navigate = useNavigate()
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  // Every hook first, unconditionally; only then the values are combined (rules of hooks).
  const originBandShown = useOriginBandShown()
  const origin = useLibraryOrigin()
  if (sectionOf(pathname) === 'vault') {
    return <VaultBand />
  }
  if (group === 'library') {
    // The shell's `LibraryOriginBand` already shows the Library band (with Back restoring the filter) on this page.
    if (originBandShown) return null
    // `from` was lost (an in-page navigation that did not keep it) or there is no shell band (a tile / page pop-out with it):
    // Back still restores the saved filter when `from=library` is there, or the Library opened an item a moment ago.
    return <LibraryBackBand pathname={pathname} restore={origin || libraryReturnFresh()} />
  }
  return (
    <TabBand
      tabs={GROUPS[group].filter(tab => supports(discovery, tab.required)).map(({ to, label, icon }) => ({ id: to, label, icon }))}
      value={tabOf(group, pathname) ?? ''}
      onValueChange={(to) => void navigate({ to: to as Tab })}
      draggable
    />
  )
}

/**
 * The band itself, for any set of tabs (188: a Settings category). `inset: false` where the band does not start at the
 * window's left edge (beside Settings' categories column), so the macOS traffic lights are not its to clear.
 */
function DraggableTabTrigger({ id, label, icon: Icon, insideTile }: BandTab & { insideTile: boolean }) {
  const drag = useViewDrag(id, label)
  return (
    <TabsTrigger
      value={id}
      title={label}
      aria-label={label}
      {...drag}
      className={cn(
        'h-full flex-1 rounded-none text-fg-tertiary hover:text-foreground data-[state=active]:text-foreground dark:text-fg-tertiary dark:hover:text-foreground group-data-[orientation=horizontal]/tabs:after:bottom-0 max-lg:min-w-10 max-lg:flex-auto',
        insideTile ? 'max-lg:h-10' : 'max-lg:h-[52px]',
      )}
    >
      <Icon />
      <span className="hidden md:inline">{label}</span>
    </TabsTrigger>
  )
}

export function TabBand({
  tabs,
  value,
  onValueChange,
  inset = true,
  tour,
  draggable = false,
}: {
  tabs: readonly BandTab[]
  value: string
  onValueChange: (id: string) => void
  inset?: boolean
  /** 215: the band's `data-tour` anchor. */
  tour?: string
  /** When true, each tab's `id` is a route path that can be dragged into a pane (`useViewDrag`). */
  draggable?: boolean
}) {
  const sidebar = useSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  if (!insideTile && isPopout() && POPOUT?.kind !== 'page') return null
  return (
    <header
      data-tauri-drag-region={(!insideTile && mac) || undefined}
      data-tour={tour}
      className={cn(
        'flex min-w-0 shrink-0 items-center gap-1 overflow-x-auto border-b border-border-subtle px-3 max-lg:h-auto @max-[900px]/settings:h-auto',
        insideTile ? 'h-10 max-lg:min-h-10' : 'h-[52px] max-lg:min-h-[52px]',
        !insideTile && inset && mac && cornerPad(sidebar),
      )}
    >
      {!insideTile && <SidebarLead />}
      <Tabs value={value} onValueChange={onValueChange} className="h-full min-w-0 flex-1 gap-0 max-lg:h-auto">
        <TabsList variant="line" className="w-full gap-0 rounded-none bg-transparent p-0 group-data-[orientation=horizontal]/tabs:h-full max-lg:flex-wrap max-lg:group-data-[orientation=horizontal]/tabs:h-auto @max-[900px]/settings:flex-wrap @max-[900px]/settings:group-data-[orientation=horizontal]/tabs:h-auto">
          {tabs.map((tab) =>
            draggable ? (
              <DraggableTabTrigger key={tab.id} {...tab} insideTile={insideTile} />
            ) : (
              <TabsTrigger
                key={tab.id}
                value={tab.id}
                title={tab.hint ?? tab.label}
                aria-label={tab.label}
                data-dim={tab.dim || undefined}
                className={cn(
                  'h-full min-w-0 flex-1 rounded-none text-fg-tertiary hover:text-foreground data-[state=active]:text-foreground dark:text-fg-tertiary dark:hover:text-foreground group-data-[orientation=horizontal]/tabs:after:bottom-0 max-lg:min-w-10 max-lg:flex-auto',
                  insideTile ? 'max-lg:h-10' : 'max-lg:h-[52px]',
                  tab.dim && 'opacity-60',
                )}
              >
                <tab.icon />
                <span className="hidden min-w-0 truncate md:inline">{tab.label}</span>
                {tab.tag && <span className="hidden md:inline-flex">{tab.tag}</span>}
              </TabsTrigger>
            ),
          )}
        </TabsList>
      </Tabs>
    </header>
  )
}

/** Search and the sidebar toggle, at the left of a page's top bar while the rail is closed or a sheet (phone); never in a popped window, which has no rail. */
export function SidebarLead() {
  const sidebar = useSidebar()
  const insideTile = useInsideTile()
  if (insideTile || isPopout() || !headerToggle(sidebar)) return null
  return (
    <div className="flex shrink-0 items-center">
      <SearchTrigger />
      <Button variant="ghost" size="icon-sm" className="group/sidebar-toggle" aria-label="Show sidebar" title="Expand sidebar" onClick={sidebar.toggleSidebar}>
        <SidebarToggleIcon collapsed />
      </Button>
    </div>
  )
}
