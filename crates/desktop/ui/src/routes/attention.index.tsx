import { withCapability } from '@/rpc/capabilities'
import { panelRequirements as requirements } from '@/components/attention/requirements'
import { createFileRoute } from '@tanstack/react-router'

/** `/attention` (T-815 Variant B): queue index renders the full-width Design 248 inbox list in `Page`. */
function Index() {
  return null
}

export const Route = createFileRoute('/attention/')({ component: withCapability(Index, requirements) })
