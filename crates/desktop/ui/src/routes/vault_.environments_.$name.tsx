import { createFileRoute } from '@tanstack/react-router'
import { EnvironmentDetailPage } from '@/components/environments/EnvironmentDetailPage'
import { environmentsRequirements } from '@/components/environments/requirements'
import { withCapability } from '@/rpc/capabilities'

export const Route = createFileRoute('/vault_/environments_/$name')({
  component: withCapability(Page, environmentsRequirements),
})

function Page() {
  const { name } = Route.useParams()
  return <EnvironmentDetailPage name={name} />
}
