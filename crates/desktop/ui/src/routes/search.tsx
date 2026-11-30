import { createFileRoute } from '@tanstack/react-router'
import { CircleHelp, RefreshCw } from 'lucide-react'
import { useEffect } from 'react'
import { SidebarToggle } from '@/components/chat/SidebarToggle'
import { SearchPanel } from '@/components/search/SearchPanel'
import { searchRequirements } from '@/components/sidebar/requirements'
import { useInsideTile } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import { useSidebar } from '@/components/ui/sidebar'
import { isMacDesktop } from '@/lib/hotkeys'
import { cornerPad, headerToggle } from '@/lib/sidebar-corner'
import { cn } from '@/lib/utils'
import { withCapability } from '@/rpc/capabilities'

/**
 * `/search`: renders the shared `SearchPanel` bound to the retained per-engine search store.
 * Inside a workspace `ViewTile` (`useInsideTile()`) `TileFrame` supplies the 52 px pane header;
 * visited as a standalone route or popped-out page it renders its own window header.
 */
export const Route = createFileRoute('/search')({
  component: withCapability(SearchRoute, searchRequirements),
})

function SearchRoute() {
  const insideTile = useInsideTile()
  const sidebar = useSidebar()
  const mac = isMacDesktop()

  useEffect(() => {
    if (!insideTile) document.title = 'Search'
  }, [insideTile])

  if (insideTile) {
    return <SearchPanel mode="pane" active />
  }

  return (
    <SearchPanel
      mode="page"
      active
      renderHeader={({ refreshing, help, cats, onRefresh, onToggleHelp }) => (
        <header
          data-tauri-drag-region={mac || undefined}
          className={cn('flex h-[52px] shrink-0 items-center gap-2 border-b px-3', mac && cornerPad(sidebar))}
        >
          {headerToggle(sidebar) && <SidebarToggle />}
          <h1 className="mr-auto text-sm font-medium">Search</h1>
          <Button
            variant="ghost"
            size="icon"
            className="md:hidden"
            disabled={refreshing !== null || cats.length === 0}
            aria-busy={refreshing !== null}
            aria-label={refreshing ? 'Refreshing search sources' : 'Refresh search sources'}
            onClick={onRefresh}
          >
            <RefreshCw className={cn('size-[18px]', refreshing && 'motion-safe:animate-spin')} aria-hidden />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            className="md:hidden"
            aria-label="Search help"
            aria-expanded={help}
            aria-controls="search-help"
            onClick={onToggleHelp}
          >
            <CircleHelp className="size-[18px]" aria-hidden />
          </Button>
        </header>
      )}
    />
  )
}
