import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/attention/requirements'
import { SidebarLead } from '@/components/nav/SectionBand'
import { useInsideTile } from '@/components/tiles/tile-context'
import { SafeChrome } from '@/components/ui/safe-chrome'
import { useSidebar } from '@/components/ui/sidebar'
import { useIsMobile } from '@/hooks/use-mobile'
import { isMacDesktop } from '@/lib/hotkeys'
import { cornerPad } from '@/lib/sidebar-corner'
import { cn } from '@/lib/utils'
import { createFileRoute } from '@tanstack/react-router'
import { lazy, Suspense } from 'react'

const GraphWindow = lazy(() => import('@/components/attention/graph/Window'))

/**
 * Design 248 D1 / §4.5 / §7: `/activity` — the live agent graph moved out of the Inbox
 * into its own view, reusing `graph/Window.tsx` and `graph/prefs.ts`.
 */
export const Route = createFileRoute('/activity')({
  component: withCapability(ActivityPage, requirements),
})

function ActivityPage() {
  const sidebar = useSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  const mobile = useIsMobile()

  const content = (
    <article className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">
      <header
        data-tauri-drag-region={(!insideTile && mac) || undefined}
        className={cn(
          'flex shrink-0 items-center gap-2 border-b border-border-subtle px-3',
          insideTile ? 'h-10' : 'h-[52px]',
          !insideTile && mac && cornerPad(sidebar),
        )}
      >
        {!insideTile && <SidebarLead />}
        <h1 className="min-w-0 flex-1 truncate text-sm font-semibold text-foreground">Activity</h1>
      </header>
      <div className="relative min-h-0 flex-1 overflow-hidden">
        <Suspense fallback={<div className="size-full bg-background" />}>
          <GraphWindow />
        </Suspense>
      </div>
    </article>
  )

  if (mobile) {
    return (
      <SafeChrome edges={['top', 'bottom', 'left', 'right']} className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
        {content}
      </SafeChrome>
    )
  }

  return content
}
