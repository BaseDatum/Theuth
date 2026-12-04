import { createFileRoute } from '@tanstack/react-router'
import { environmentsRequirements } from '@/components/environments/requirements'
import { Secrets } from '@/components/library/Secrets'
import { withCapability } from '@/rpc/capabilities'

/** `?session=<id>`: carried over on redirects from `/settings/environments` when opened from a chat. */
const validateSearch = (s: Record<string, unknown>): { session?: string } => ({
  ...(typeof s.session === 'string' && { session: s.session }),
})

function VaultEnvironmentsPage() {
  return <Secrets tab="environments" />
}

export const Route = createFileRoute('/vault_/environments')({
  validateSearch,
  component: withCapability(VaultEnvironmentsPage, environmentsRequirements),
})
