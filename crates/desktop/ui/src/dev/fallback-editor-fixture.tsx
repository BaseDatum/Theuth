import '@/openui-devtools-off'
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter, Outlet } from '@tanstack/react-router'
import { createRoot } from 'react-dom/client'
import { AgentDetail, type Tab } from '@/components/agents/AgentDetail'
import { Message } from '@/components/chat/Message'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import type { EntryInfo, ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { AgentFile, AgentSummary } from '@/rpc/bindings/method.roster.output'
import { active } from '@/store/engine-scope'
import type { Entry } from '@/store/sessions'

// Dev-only: /src/dev/fallback-editor-fixture.html?view=agent|chat&theme=light|dark
const query = new URLSearchParams(location.search)
const view = query.get('view') ?? 'agent'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const MODELS: ModelInfo[] = [
  { id: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'medium', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-sonnet-5-5', name: 'Claude Sonnet 5.5', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'medium', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'openai/gpt-5', name: 'GPT-5', provider: 'openai', context: 256_000, reasoning: true, image: true, efforts: ['low', 'medium', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'gemini/gemini-2.5-pro', name: 'Gemini 2.5 Pro', provider: 'gemini', context: 1_000_000, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
]

const REPORTS = { permission: true, session_load: true, turn_end: true }
const HARNESSES: EntryInfo[] = [
  { name: 'agy', command: 'agy', args: [], description: 'Antigravity ACP harness', status: 'ok', auth_methods: [], reports: REPORTS },
  { name: 'omp', command: 'omp', args: [], description: 'Open Multi-Provider harness', status: 'ok', auth_methods: [], reports: REPORTS },
]

const mkFile = (name: string, title: string, reports_to: string, extra: Partial<AgentFile> = {}): AgentFile => ({
  name,
  title,
  reports_to,
  model: 'anthropic/claude-opus-4-8',
  effort: 'high',
  tools: 'destructive',
  mcp: null,
  budget: { type: 'none' },
  capabilities: `${title} work.`,
  paused: false,
  proposed_by: null,
  runs_in: 'any',
  isolated_memory: false,
  limits: null,
  memory: 'log',
  memory_effort: null,
  memory_model: null,
  profile: null,
  streams: 2,
  suggestions: false,
  subagents_exceed_parent: false,
  fallback: [],
  tail_high_bytes: null,
  tail_high_share: null,
  tail_low_bytes: null,
  tail_low_share: null,
  tail_mode: null,
  view_bytes: null,
  body: `${title} charter.`,
  ...extra,
})

const files: Record<string, AgentFile> = {
  theuth: mkFile('theuth', 'theuth', 'user'),
  ops: mkFile('ops', 'Operations lead', 'theuth', {
    fallback: [
      { harness: 'agy', model: 'claude-sonnet-5-5' },
      { harness: null, model: 'anthropic/claude-sonnet-5-5' },
    ],
  }),
}

const api = makeApi({
  async call<T>(method: string, params: unknown[]): Promise<T> {
    switch (method) {
      case 'agent_get':
        return files[String(params[0])] as T
      case 'agents_list':
        return Object.values(files).map((file): AgentSummary => ({
          file,
          status: 'idle',
          desk: null,
          error: null,
          held_wakes: 0,
          isolated_memory: false,
          open_tasks: 0,
          spent_month: 0,
          suspended: false,
        })) as T
      case 'agent_put': {
        const next = params[0] as AgentFile
        files[next.name] = { ...files[next.name]!, ...next }
        return null as T
      }
      case 'list_models':
        return MODELS as T
      case 'list_acp':
        return HARNESSES as T
      case 'list_mcp':
      case 'tasks_list':
      case 'list_sessions':
      case 'sandboxes_list':
      case 'engine_agents_list':
        return [] as T
      default:
        return null as T
    }
  },
})

active().connection.setState({ api, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const CHAT_SESSION = '00000000-0000-4000-8000-000000002807'
const now = Date.now()
const CHAT_ENTRIES: Entry[] = [
  { id: 'u1', kind: 'user', text: 'Run the nightly migration verification and summarize any schema diffs.', at: now - 90_000, turn: 1 },
  {
    id: 'a1',
    kind: 'assistant',
    text: 'Starting verification against staging snapshot `2026-12-14`. Checking index parity across all three shards.',
    open: false,
    at: now - 70_000,
    turn: 1,
  },
  {
    id: 'e-fallback',
    kind: 'error',
    text: 'model fallback: anthropic/claude-opus-4-8 hit a usage limit; continuing on anthropic/claude-sonnet-5-5 (fallback 1 of 2)',
    at: now - 50_000,
  },
  {
    id: 'a2',
    kind: 'assistant',
    text: 'Continued on Claude Sonnet 5.5 — shards 1 and 2 match the expected migration state. Checking shard 3 next.',
    open: false,
    at: now - 35_000,
    turn: 1,
  },
  {
    id: 'e-real',
    kind: 'error',
    text: `model: Web stream error for model 'anthropic::claude-sonnet-5-5 (adapter: Anthropic)'.\nCause: HTTP error.\nStatus: 503 Service Unavailable\nBody: {"error":{"code":503,"message":"Service temporarily overloaded. Please retry shortly.","status":"UNAVAILABLE"}}`,
    at: now - 10_000,
  },
]

function ChatFixture() {
  return (
    <main className="mx-auto flex h-dvh w-full max-w-3xl flex-col gap-1 overflow-y-auto px-4 py-6">
      <header className="mb-2 border-b border-border-subtle pb-2">
        <h1 className="text-sm font-semibold">Operations lead · Staging verification</h1>
        <p className="text-xs text-fg-tertiary">Fallback switch notice next to a real provider error</p>
      </header>
      {CHAT_ENTRIES.map((entry) => (
        <Message key={entry.id} entry={entry} prompts={null} session={CHAT_SESSION} readOnly />
      ))}
    </main>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const detail = createRoute({
  getParentRoute: () => root,
  path: '/agents/$name/$tab',
  component: () => {
    const { name, tab } = detail.useParams()
    return <AgentDetail name={name} tab={tab as Tab} />
  },
})
const chat = createRoute({
  getParentRoute: () => root,
  path: '/chat-fixture',
  component: ChatFixture,
})

const router = createRouter({
  routeTree: root.addChildren([detail, chat]),
  history: createMemoryHistory({
    initialEntries: [view === 'chat' ? '/chat-fixture' : '/agents/ops/runtime'],
  }),
})

createRoot(document.getElementById('root')!).render(
  <QueryClientProvider client={active().qc}>
    <RouterProvider router={router} />
  </QueryClientProvider>,
)
