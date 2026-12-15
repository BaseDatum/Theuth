// profile_draft card live proof, dev only:
// `bunx vite` then open `/src/dev/profile-draft-fixture.html` (`?theme=dark`, `?outcome=saved|assigned|discarded`).
import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { ProfileDraftCard } from '@/components/profiles/ProfileDraftCard'
import { useProfileDraftStore } from '@/components/profiles/profile-draft'
import { Profiles } from '@/components/settings/Profiles'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import type { BuiltinCategory, ProfileSummary, SkillMeta } from '@/rpc/bindings/method.agent.output'
import type { ProfileDraftCard as WireProfileDraftCard, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { Entry } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const FIXTURE_CARD: WireProfileDraftCard = {
  draft_id: 'pd-3dprint4201a',
  name: '3d-printing',
  description: '3D model inspection, STL slicing workflows, and live OctoPrint printer control.',
  groups: {
    media: 'included',
    files: 'included',
    web: 'on_request',
    harness: 'off',
    shell: 'off',
  },
  skills: ['cad-review'],
  mcp: ['mcp:octoprint'],
  tools: ['show_file'],
  assign_to: 'maker',
  exists: false,
  token_size: 3_840,
  measured_bytes: 15_360,
  everything_token_size: 21_600,
  everything_measured_bytes: 86_400,
  token_model: 'claude-sonnet-4',
}

const BUILTIN_CATEGORIES: BuiltinCategory[] = [
  { id: 'media', label: '3D & media', description: 'Inspect images, video, audio, and 3D models.', tools: [] },
  { id: 'files', label: 'Files', description: 'Read, write, and search project files.', tools: [] },
  { id: 'web', label: 'Web', description: 'Search and fetch documentation from the web.', tools: [] },
  { id: 'harness', label: 'Harness', description: 'External coding harness orchestration.', tools: [] },
  { id: 'shell', label: 'Shell', description: 'Run local shell commands.', tools: [] },
]

const EXISTING_PROFILES: ProfileSummary[] = [
  {
    name: 'research',
    builtin: true,
    source: 'builtin',
    description: 'Web search and reading without shell access.',
    groups: { files: 'included', web: 'included', media: 'on_request', harness: 'off', shell: 'off' },
    mcp: [],
    skills: [],
    tools: [],
    prompt_sections: ['core.header'],
    measured_bytes: 28_400,
    token_size: 7_100,
    token_model: 'claude-sonnet-4',
  },
]

const INSTALLED_SKILLS: SkillMeta[] = [
  { name: 'cad-review', description: 'Review STL/STEP parts for printability.', always: false, path: '/skills/cad-review.md', repo: null },
]

const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    switch (method) {
      case 'list_builtins':
        return BUILTIN_CATEGORIES as T
      case 'profiles_list':
        return EXISTING_PROFILES as T
      case 'profile_offers_list':
        return [] as T
      case 'list_skills':
        return INSTALLED_SKILLS as T
      case 'list_mcp':
        return [{ name: 'octoprint', enabled: true, transport: 'stdio', tools: 6 }] as T
      case 'list_tools':
        return [{ name: 'show_file', description: 'Show a file preview card' }] as T
      case 'profile_draft_decide': {
        const [draftId, choice, assignTo, edited] = params
        const editedObj = typeof edited === 'object' && edited !== null ? (edited as Record<string, unknown>) : null
        const savedName = typeof editedObj?.name === 'string' ? editedObj.name : FIXTURE_CARD.name
        const reply: ProfileDraftDecideResult = {
          draft_id: String(draftId),
          choice: choice as ProfileDraftDecideResult['choice'],
          saved_profile: choice === 'discard' ? null : savedName,
          profile:
            choice === 'discard'
              ? null
              : {
                  name: savedName,
                  description: typeof editedObj?.description === 'string' ? editedObj.description : FIXTURE_CARD.description ?? null,
                  groups: FIXTURE_CARD.groups,
                  skills: FIXTURE_CARD.skills,
                  mcp: FIXTURE_CARD.mcp,
                  tools: FIXTURE_CARD.tools,
                },
          assigned_to: choice === 'save_and_assign' ? (typeof assignTo === 'string' ? assignTo : FIXTURE_CARD.assign_to ?? null) : null,
          agent_profiles: choice === 'save_and_assign' ? [savedName] : null,
          card: FIXTURE_CARD,
        }
        return reply as T
      }
      default:
        return [] as T
    }
  },
}

useConnection.setState({
  api: makeApi(transport),
  discovery: { ...disconnected(), phase: 'legacy' },
})

const initialOutcome = query.get('outcome')
if (initialOutcome === 'saved') {
  useProfileDraftStore.getState().setOutcome(FIXTURE_CARD.draft_id, { kind: 'saved', profileName: FIXTURE_CARD.name })
} else if (initialOutcome === 'assigned') {
  useProfileDraftStore.getState().setOutcome(FIXTURE_CARD.draft_id, { kind: 'saved_and_assigned', profileName: FIXTURE_CARD.name, agent: 'maker' })
} else if (initialOutcome === 'discarded') {
  useProfileDraftStore.getState().setOutcome(FIXTURE_CARD.draft_id, { kind: 'discarded' })
}

type Tool = Extract<Entry, { kind: 'tool' }>
const FIXTURE_TOOL: Tool = {
  id: 'e-3d-printing',
  kind: 'tool',
  callId: 'c-3d-printing',
  name: 'profile_draft',
  args: {
    name: FIXTURE_CARD.name,
    description: FIXTURE_CARD.description,
    groups: FIXTURE_CARD.groups,
    skills: FIXTURE_CARD.skills,
    mcp: FIXTURE_CARD.mcp,
    tools: FIXTURE_CARD.tools,
    assign_to: FIXTURE_CARD.assign_to,
  },
  pending: false,
  child: false,
  result: { output: JSON.stringify(FIXTURE_CARD), isError: false, files: [] },
}

function ChatScene() {
  return (
    <main className="min-h-screen bg-background text-foreground">
      <div className="mx-auto flex w-full max-w-3xl flex-col gap-5 px-4 py-6 sm:px-6 sm:py-8">
        {/* User message */}
        <div className="flex justify-end">
          <div className="max-w-[85%] rounded-2xl bg-layer-2 px-4 py-2.5 text-sm text-foreground">
            set me up for 3D printing
          </div>
        </div>

        {/* Assistant lead-in + profile_draft deliverable card */}
        <div className="flex min-w-0 flex-col gap-2">
          <p className="text-sm leading-relaxed text-fg-primary">
            I drafted a <code className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs">3d-printing</code> profile for{' '}
            <code className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs">maker</code> — it includes 3D &amp; media and files up front, keeps web on request, turns off harness and shell overhead, and wires in{' '}
            <code className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs">cad-review</code> and{' '}
            <code className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs">octoprint</code>. Nothing has been saved yet:
          </p>
          <ProfileDraftCard tool={FIXTURE_TOOL} session="s-fixture" />
        </div>
      </div>
    </main>
  )
}

function SettingsProfilesScene() {
  return (
    <main className="min-h-screen bg-background p-4 text-foreground sm:p-6">
      <div className="mx-auto max-w-4xl">
        <Profiles />
      </div>
    </main>
  )
}

const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
const rootRoute = createRootRoute({ component: () => <Outlet /> })
const indexRoute = createRoute({ getParentRoute: () => rootRoute, path: '/', component: ChatScene })
const settingsRoute = createRoute({ getParentRoute: () => rootRoute, path: '/settings/$tab', component: SettingsProfilesScene })
const router = createRouter({
  routeTree: rootRoute.addChildren([indexRoute, settingsRoute]),
  history: createMemoryHistory({ initialEntries: ['/'] }),
})

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <TooltipProvider>
        <RouterProvider router={router} />
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
)
