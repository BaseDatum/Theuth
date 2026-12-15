import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { createRoot } from 'react-dom/client'
import { AgentDetail, type Tab } from '@/components/agents/AgentDetail'
import { Profiles } from '@/components/settings/Profiles'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import type { GroupState, Profile } from '@/rpc/bindings/method.agent.input'
import type { BuiltinCategory, ProfileMeasureResult, ProfileSummary, SkillMeta } from '@/rpc/bindings/method.agent.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { active } from '@/store/engine-scope'

// Dev-only: /src/dev/profiles-gaps-fixture.html?view=settings|agent&agent=writer|theuth&theme=dark
const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const CATEGORIES: BuiltinCategory[] = [
  { id: 'files', label: 'Files', description: 'Read, write, and edit files in workspaces', tools: [{ name: 'read_file', description: 'Read a file' } as never, { name: 'grep', description: 'Search text' } as never] },
  { id: 'shell', label: 'Shell', description: 'Run shell commands and background processes', tools: [{ name: 'shell_exec', description: 'Execute shell command' } as never] },
  { id: 'code', label: 'Code index', description: 'Symbol search, references, and call graphs', tools: [] },
  { id: 'web', label: 'Web', description: 'Search and fetch pages from the web', tools: [] },
  { id: 'browser', label: 'Browser', description: 'Automate a headless browser session', tools: [] },
  { id: 'knowledge', label: 'Knowledge', description: 'Read and write durable knowledge notes', tools: [] },
  { id: 'sandbox', label: 'Sandbox', description: 'Spin up isolated micro-VM sandboxes', tools: [] },
]

const GROUP_IDS = CATEGORIES.map((c) => c.id)

const SKILLS: SkillMeta[] = [
  { name: 'rust', description: 'Rust idioms and Cargo tooling', always: false, path: '/skills/rust.md', repo: null },
  { name: 'board', description: 'Whiteboard layouts and diagrams', always: false, path: '/skills/board.md', repo: null },
  { name: 'notes', description: 'Structured meeting and project notes', always: false, path: '/skills/notes.md', repo: null },
]

function measureProfile(p: Profile): ProfileMeasureResult {
  const inc = Object.values(p.groups ?? {}).filter((s) => s === 'included').length
  const onReq = Object.values(p.groups ?? {}).filter((s) => s === 'on_request').length
  const skillCount = (p.skills ?? []).includes('*') ? SKILLS.length : (p.skills ?? []).length
  const mcpCount = (p.mcp ?? []).includes('*') ? 3 : (p.mcp ?? []).length
  const toolCount = (p.tools ?? []).length
  const token_size = 2_400 + inc * 3_100 + onReq * 450 + skillCount * 650 + mcpCount * 1_400 + toolCount * 350
  return {
    token_size,
    measured_bytes: token_size * 4,
    everything_size: 42_600,
    everything_measured_bytes: 170_400,
    token_model: 'claude-sonnet-4',
  }
}

function mkSummary(
  name: string,
  opts: {
    builtin?: boolean
    description: string
    groups: Partial<Record<string, GroupState>>
    skills?: string[]
    mcp?: string[]
    tools?: string[]
  },
): ProfileSummary {
  const fullGroups = Object.fromEntries(GROUP_IDS.map((id) => [id, opts.groups[id] ?? 'off'])) as Record<string, GroupState>
  const profile: Profile = {
    name,
    description: opts.description,
    groups: opts.groups as Record<string, GroupState>,
    skills: opts.skills ?? [],
    mcp: opts.mcp ?? [],
    tools: opts.tools ?? [],
  }
  const m = measureProfile(profile)
  return {
    name,
    builtin: opts.builtin ?? false,
    source: opts.builtin ? 'builtin' : 'user',
    description: opts.description,
    groups: fullGroups,
    skills: (opts.skills ?? []).includes('*') ? SKILLS.map((s) => s.name) : (opts.skills ?? []),
    mcp: opts.mcp ?? [],
    tools: opts.tools ?? [],
    prompt_sections: ['core.header'],
    measured_bytes: m.measured_bytes,
    token_size: m.token_size,
    token_model: m.token_model,
  }
}

const profiles: ProfileSummary[] = [
  mkSummary('coding', {
    builtin: true,
    description: 'Software development: files, shell, and code index, with sandbox and browser on request.',
    groups: { files: 'included', shell: 'included', code: 'included', sandbox: 'on_request', browser: 'on_request' },
    skills: ['rust'],
    mcp: ['mcp:github'],
    tools: [],
  }),
  mkSummary('testing', {
    builtin: true,
    description: 'QA and verification: files, shell, code index, browser, and sandbox.',
    groups: { files: 'included', shell: 'included', code: 'included', browser: 'included', sandbox: 'included' },
    skills: [],
    mcp: [],
    tools: [],
  }),
  mkSummary('research', {
    builtin: true,
    description: 'Web search, browser automation, and knowledge base.',
    groups: { web: 'included', browser: 'on_request', knowledge: 'included' },
    skills: ['notes'],
    mcp: ['mcp:linear'],
    tools: ['grep'],
  }),
  mkSummary('docs-triage', {
    builtin: false,
    description: 'Focused documentation edits with knowledge lookup.',
    groups: { files: 'included', knowledge: 'included', web: 'on_request' },
    skills: ['board', 'notes'],
    mcp: [],
    tools: [],
  }),
]

const mkAgent = (name: string, title: string, over: Record<string, unknown> = {}) =>
  receiveComponent('method.roster.output.AgentFile', {
    name,
    title,
    reports_to: name === 'theuth' ? 'user' : 'theuth',
    model: null,
    effort: null,
    tools: null,
    mcp: null,
    budget: { type: 'none' },
    capabilities: `${title} specialist.`,
    paused: false,
    proposed_by: null,
    runs_in: 'any',
    isolated_memory: false,
    memory: 'log',
    streams: 1,
    body: `Charter of ${title}.`,
    ...over,
  } as never)

const agents = Object.fromEntries(
  [
    mkAgent('theuth', 'theuth', { profiles: null, tools_extra: [], never: [] }),
    mkAgent('writer', 'Technical writer', { profiles: ['research', 'docs-triage'], tools_extra: ['browser'], never: ['shell'] }),
    mkAgent('ops', 'Operations lead', { profiles: ['coding', 'testing'], tools_extra: ['web'], never: ['sandbox'] }),
    mkAgent('qa', 'QA verifier', { profiles: ['testing'], tools_extra: [], never: [] }),
  ].map((f) => [f.name, f]),
)

const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    switch (method) {
      case 'profiles_list':
        return structuredClone(profiles) as T
      case 'profile_measure':
        return measureProfile(params[0] as Profile) as T
      case 'profile_put': {
        const p = params[0] as Profile
        const idx = profiles.findIndex((x) => x.name === p.name)
        const next = mkSummary(p.name ?? 'unnamed', {
          builtin: idx >= 0 ? profiles[idx]!.builtin : false,
          description: p.description ?? '',
          groups: p.groups ?? {},
          skills: p.skills ?? [],
          mcp: p.mcp ?? [],
          tools: p.tools ?? [],
        })
        if (idx >= 0) profiles[idx] = next
        else profiles.push(next)
        return p as T
      }
      case 'profile_delete': {
        const name = String(params[0])
        const idx = profiles.findIndex((x) => x.name === name)
        if (idx >= 0) profiles.splice(idx, 1)
        return null as T
      }
      case 'profile_offers_list':
        return [] as T
      case 'agents_list':
        return Object.values(agents).map((file) =>
          receiveComponent('method.roster.output.AgentSummary', {
            file,
            status: 'idle',
            desk: null,
            open_tasks: 0,
            spent_month: 0,
          } as never),
        ) as T
      case 'agent_get':
        return agents[String(params[0])] as T
      case 'agent_profiles_set': {
        const [name, p, extra, never] = params as [string, string[] | null, string[], string[]]
        agents[name] = { ...agents[name]!, profiles: p, tools_extra: extra, never }
        return agents[name] as T
      }
      case 'list_builtins':
        return CATEGORIES as T
      case 'list_skills':
        return SKILLS as T
      case 'list_mcp':
        return [{ name: 'github' }, { name: 'linear' }, { name: 'grafana' }] as T
      case 'list_tools':
        return [{ name: 'read_file' }, { name: 'grep' }, { name: 'shell_exec' }] as T
      case 'theuth_agent_model':
        return { id: 'claude-sonnet-4' } as T
      case 'theuth_agent_effort':
        return 'high' as T
      default:
        return [] as T
    }
  },
})

active().connection.setState({ api, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const view = query.get('view') ?? 'settings'
const agent = query.get('agent') ?? 'writer'

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex min-h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})

const settingsRoute = createRoute({
  getParentRoute: () => root,
  path: '/settings',
  component: () => (
    <main className="mx-auto w-full max-w-6xl p-4 sm:p-6">
      <h1 className="mb-4 text-lg font-semibold">Settings › Agent › Profiles</h1>
      <Profiles />
    </main>
  ),
})

const agentRoute = createRoute({
  getParentRoute: () => root,
  path: '/agents/$name/$tab',
  component: () => {
    const { name, tab } = agentRoute.useParams()
    return <AgentDetail name={name} tab={tab as Tab} />
  },
})

const newRoute = createRoute({
  getParentRoute: () => root,
  path: '/new',
  component: () => <div className="p-6 text-sm">New chat route</div>,
})

const initial = view === 'agent' ? `/agents/${agent}/profiles` : '/settings'
const router = createRouter({
  routeTree: root.addChildren([settingsRoute, agentRoute, newRoute]),
  history: createMemoryHistory({ initialEntries: [initial] }),
})

createRoot(document.getElementById('root')!).render(
  <QueryClientProvider client={active().qc}>
    <RouterProvider router={router} />
  </QueryClientProvider>,
)
