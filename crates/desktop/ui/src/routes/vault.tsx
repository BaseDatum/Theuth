import { withCapability } from '@/rpc/capabilities'
import { secretsRequirements as requirements } from '@/components/library/requirements'
import { createFileRoute } from '@tanstack/react-router'
import { Secrets } from '@/components/library/Secrets'

/** Alias of `/secrets` for the top-level Vault sidebar destination. */
const validateSearch = (s: Record<string, unknown>): { session?: string } => ({
  ...(typeof s.session === 'string' && { session: s.session }),
})

export const Route = createFileRoute('/vault')({ validateSearch, component: withCapability(Secrets, requirements) })
