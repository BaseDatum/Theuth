import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/attention/requirements'
import { createFileRoute } from '@tanstack/react-router'
import { lazy, Suspense } from 'react'

const GraphWindow = lazy(() => import('@/components/attention/graph/Window'))

/** `/agent-graph`: the Inbox's agent graph alone — its pop-out window (`components/attention/graph/popout.ts`). */
export const Route = createFileRoute('/agent-graph')({
  component: withCapability(Page, requirements),
})

function Page() {
  return (
    <Suspense fallback={<div className="size-full bg-background" />}>
      <GraphWindow />
    </Suspense>
  )
}
