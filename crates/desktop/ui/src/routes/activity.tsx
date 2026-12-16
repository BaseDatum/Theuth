import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/attention/requirements'
import { SectionBand } from '@/components/nav/SectionBand'
import { createFileRoute } from '@tanstack/react-router'
import { lazy, Suspense } from 'react'

const GraphWindow = lazy(() => import('@/components/attention/graph/Window'))

/**
 * Design 248 D1 / §4.5 / §7: `/activity` — the live agent graph moved out of the Inbox
 * into its own view, reusing `graph/Window.tsx` and `graph/prefs.ts`.
 * T-814: lives as the Activity tab under Agents (`SectionBand group="agents"`).
 */
export const Route = createFileRoute('/activity')({
  component: withCapability(ActivityPage, requirements),
})

function ActivityPage() {
  return (
    <article className="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">
      <SectionBand group="agents" />
      <div className="relative min-h-0 flex-1 overflow-hidden">
        <Suspense fallback={<div className="size-full bg-background" />}>
          <GraphWindow />
        </Suspense>
      </div>
    </article>
  )
}
