import { createFileRoute, redirect } from '@tanstack/react-router'

/** Legacy route: environment detail pages moved to Vault (`/vault/environments/$name`). */
export const Route = createFileRoute('/settings/environments/$name')({
  beforeLoad: ({ params }) => {
    throw redirect({ to: '/vault/environments/$name', params: { name: params.name }, replace: true })
  },
})
