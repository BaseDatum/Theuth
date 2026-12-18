// Dev proof fixture for NewChat with LOCAL selected and 2+ paired meshes across phone, iPad, and desktop viewports.
// Run `bunx vite`, then open `/src/dev/phone-newchat-mesh-fixture.html` (dark; supports `?container=ios|macos&name=...`).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { Component, type ReactNode, StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { NewChat } from '@/components/chat/NewChatPane'
import { modelRequirements } from '@/components/chat/requirements'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.dataset.container = query.get('container') ?? 'ios'
document.documentElement.classList.toggle('dark', query.get('theme') !== 'light')

const model = (id: string, name: string, efforts: string[]): ModelInfo => ({
  id,
  name,
  provider: id.split('/')[0]!,
  context: 200_000,
  reasoning: efforts.length > 0,
  image: true,
  efforts,
  budget_min: null,
  budget_max: null,
  local: false,
})
const OPUS = model('anthropic/claude-opus-4-8', 'Claude Opus 4.8', ['low', 'medium', 'high'])
const SONNET = model('anthropic/claude-sonnet-4-6', 'Claude Sonnet 4.6', ['low', 'medium', 'high'])
const CATALOG = [OPUS, SONNET]

const PAIRED_MESHES: Engine[] = [
  {
    id: 'mesh-main',
    name: 'Main Hub',
    kind: 'mesh',
    meshName: 'Main',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 1,
    lastSeen: 1,
    order: 0,
  },
  {
    id: 'mesh-work',
    name: 'Work Hub',
    kind: 'mesh',
    meshName: 'Work',
    relayHost: 'relay.test',
    secure: true,
    pairedAt: 2,
    lastSeen: 2,
    order: 1,
  },
]

useEngines.setState({
  engines: PAIRED_MESHES,
  active: LOCAL,
  hydrated: true,
})

const deviceName = query.get('name') ?? 'This iPhone'
const info = {
  name: deviceName,
  default_model: OPUS.id,
  default_effort: 'high',
  favorite_models: [OPUS.id],
}

const ok = <T,>(v: T) => Promise.resolve(v)
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok(info),
  list_models: () => ok(CATALOG),
  list_skills: () => ok([]),
  vision_model: () => ok(null),
  list_sessions: () => ok([]),
  list_projects: () => ok([]),
  project_list: () => ok([]),
  profiles_list: () => ok([]),
  list_mcp: () => ok([]),
  list_acp: () => ok([]),
  memory_defaults: () => ok({ chat: 'epochs', desk: 'endless', meeting: 'epochs' }),
  endless_settings_get: () =>
    ok({
      default_chat: false,
      default_desk: true,
      default_meeting: false,
      view_bytes: 128000,
      meeting_view_bytes: 32000,
      node_bytes: 512,
      slack: 0.125,
      settle_secs: 45,
      jobs: 8,
      tries: 5,
      retry_secs: 10,
      cap_chars: 30000,
      backfill_max_units: 2000,
      model: null,
    }),
  log_index_status: () => ok({ ready: true }),
  log_settings_get: () => ok({}),
  voice_status: () => ok({ model: { state: 'failed' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  mesh_status: () => ok({ self_id: 'local-device', self_name: deviceName, mesh_name: null, peers: [], stats: [], lease: { holder: null } }),
  pause_all_get: () => ok({ paused: false }),
  advisor_status: () => ok({ available: false }),
}

const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) =>
    (t as unknown as typeof base)[name] ??
    (async () => {
      return null
    }),
})

const methodNames = [
  ...modelRequirements.methods,
  'endless_settings_get',
  'session_memory',
  'set_session_memory',
  'log_index_status',
  'log_settings_get',
  'profiles_list',
  'list_skills',
  'use_skill',
  'use_skills',
  'vision_model',
  'voice_status',
  'list_mcp',
  'list_projects',
  'project_list',
  'subscribe_topics',
  'unsubscribe_topics',
]

const discovery = {
  openrpc: '1.3.2',
  info: { title: 'theuth', version: '0.0.0' },
  methods: [
    ...methodNames.map((name) => ({ name, params: [], result: { name: 'result', schema: {} } })),
    {
      name: 'create_session',
      params: [
        {
          name: 'options',
          schema: {
            type: 'object',
            properties: {
              retention: { type: 'string', enum: ['durable', 'private'] },
              view: { type: ['string', 'null'] },
              memory: { type: 'string', enum: ['epochs', 'endless', 'log'] },
            },
          },
        },
      ],
      result: { name: 'result', schema: {} },
    },
  ],
  'x-theuth': {
    protocolVersion: 1,
    plugins: [],
    subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }],
    events: [
      { topic: 'agent.events', version: 1 },
      { topic: 'agent.endless-progress', version: 1 },
    ],
  },
} as never

active().connection.setState({
  state: 'open',
  api,
  client: { lastRx: Date.now() } as RpcClient,
  info: info as never,
  discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() },
})

class Guard extends Component<{ children: ReactNode }, { error: Error | null }> {
  state = { error: null as Error | null }
  static getDerivedStateFromError(error: Error) {
    return { error }
  }
  render() {
    return this.state.error ? <pre className="p-4 text-xs text-destructive">{String(this.state.error.stack)}</pre> : this.props.children
  }
}

function Fixture() {
  return (
    <TooltipProvider>
      <SidebarProvider defaultOpen={false}>
        <div className="flex h-dvh w-screen flex-col overflow-hidden bg-background text-foreground">
          <div className="flex min-h-0 flex-1 flex-col">
            <Guard>
              <NewChat first />
            </Guard>
          </div>
          <PhoneStatusLine />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  )
}

const router = createRouter({
  routeTree: createRootRoute({ component: Fixture }),
  history: createMemoryHistory({ initialEntries: ['/new'] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
