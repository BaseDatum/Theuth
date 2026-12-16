import { withCapability } from '@/rpc/capabilities'
import { panelRequirements as requirements } from '@/components/attention/requirements'
import { createFileRoute } from '@tanstack/react-router'
import { entryHead } from '@/components/attention/model'
import { useAttentionView } from '@/components/attention/Page'
import { PeekPane } from '@/components/attention/PeekPane'

/** `/attention` (Design 248 §4.1): desktop peek pane shows the first entry in engine order without redirecting. */
function Index() {
  const view = useAttentionView()
  const first = view?.entries[0]
  return first ? <PeekPane item={entryHead(first)} now={view.now} /> : null
}

export const Route = createFileRoute('/attention/')({ component: withCapability(Index, requirements) })
