import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/agents/requirements'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { AgentsView } from '@/components/agents/AgentsView'

const TAB_REDIRECTS: Readonly<Record<string, '/activity' | '/costs' | '/routines' | '/graphs' | '/autoresearch'>> = {
  activity: '/activity',
  costs: '/costs',
  routines: '/routines',
  graphs: '/graphs',
  autoresearch: '/autoresearch',
}

export const Route = createFileRoute('/agents/')({
  validateSearch: (s: Record<string, unknown>): { tab?: string } => (typeof s.tab === 'string' && s.tab !== '' ? { tab: s.tab } : {}),
  beforeLoad: ({ search }) => {
    const to = search.tab ? TAB_REDIRECTS[search.tab] : undefined
    if (to) throw redirect({ to, replace: true })
  },
  component: withCapability(AgentsView, requirements),
})
