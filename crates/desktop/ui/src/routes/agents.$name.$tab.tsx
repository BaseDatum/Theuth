import { withCapability } from '@/rpc/capabilities'
import { panelRequirements as requirements } from '@/components/agents/requirements'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { AgentDetail } from '@/components/agents/AgentDetail'
import { resolveTab, type Tab } from '@/components/agents/tabs'

export const Route = createFileRoute('/agents/$name/$tab')({
  beforeLoad: ({ params }) => {
    const resolved = resolveTab(params.tab)
    if (!resolved)
      throw redirect({ to: '/agents/$name/$tab', params: { name: params.name, tab: 'overview' }, replace: true })
    if (resolved !== params.tab)
      throw redirect({ to: '/agents/$name/$tab', params: { name: params.name, tab: resolved }, replace: true })
  },
  component: withCapability(Page, requirements),
})

function Page() {
  const { name, tab } = Route.useParams()
  return <AgentDetail name={name} tab={tab as Tab} />
}
