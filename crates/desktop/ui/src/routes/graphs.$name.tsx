import { createFileRoute } from '@tanstack/react-router'
import { GraphsView } from '@/components/graphs/GraphsView'
import { requirements } from '@/components/graphs/requirements'
import { withCapability } from '@/rpc/capabilities'

export const Route = createFileRoute('/graphs/$name')({ component: withCapability(Page, requirements) })

function Page() {
  const { name } = Route.useParams()
  return <GraphsView selectedName={name} />
}
