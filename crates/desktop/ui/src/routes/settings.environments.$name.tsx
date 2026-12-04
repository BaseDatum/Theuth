import { createFileRoute } from '@tanstack/react-router'
import { EnvironmentDetailPage } from '@/components/environments/EnvironmentDetailPage'
import { environmentsRequirements } from '@/components/environments/api'
import { withCapability } from '@/rpc/capabilities'

export const Route = createFileRoute('/settings/environments/$name')({
  component: withCapability(Page, environmentsRequirements),
})

function Page() {
  const { name } = Route.useParams()
  return <EnvironmentDetailPage name={name} />
}
