// NewChat must never render a mesh selector at any width, and must let the sidebar's active
// engine/mesh selection be the sole input for where a new chat runs: LOCAL → device-only
// (`mesh_id: null`), remote mesh/engine → unchanged remote behaviour.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, type Mock, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { EMPTY, NO_PICK, load, useDraftTarget, useDrafts } from '@/lib/drafts'
import { usePrivate } from '@/lib/private'
import type * as Rpc from '@/lib/rpc'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'
import { NewChat } from './NewChatPane'
import { modelRequirements } from './requirements'

const catalog: ModelInfo[] = [
  {
    id: 'anthropic/claude-opus-4-1',
    name: 'Claude Opus 4.1',
    provider: 'anthropic',
    context: 200_000,
    reasoning: false,
    image: false,
    efforts: [],
    budget_min: null,
    budget_max: null,
    local: false,
  },
]

const h0 = vi.hoisted(() => {
  const makeApi = () => {
    const calls = {
      list_models: vi.fn(),
      create_session: vi.fn(),
      new_session: vi.fn(),
      send_input: vi.fn(),
    }
    const rest = new Map<string, Mock>()
    const api = new Proxy(calls as Record<string, Mock>, {
      get: (t, k: string) => {
        if (k in t) return t[k]
        if (!rest.has(k)) {
          rest.set(
            k,
            vi.fn(async () => {
              if (k === 'mesh_status') return { self_id: 'self', self_name: 'This iPhone', mesh_name: null, peers: [], stats: [], lease: { holder: null } }
              if (k === 'memory_defaults') return { chat: 'epochs', desk: 'endless', meeting: 'epochs' }
              if (k === 'endless_settings_get') return { default_chat: false, model: null }
              if (k.startsWith('list_') || k.endsWith('_list')) return []
              return null
            }),
          )
        }
        return rest.get(k)
      },
    })
    return { calls, api }
  }
  const byEngine: Record<string, ReturnType<typeof makeApi>> = {
    local: makeApi(),
    m1: makeApi(),
    m2: makeApi(),
    e1: makeApi(),
  }
  const navigate = vi.fn()
  return { byEngine, navigate }
})

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => {
    const active = useEngines.getState().active
    return (h0.byEngine[active] ?? h0.byEngine.local)!.api
  },
}))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => h0.navigate,
  useRouter: () => ({ navigate: h0.navigate }),
  useRouterState: () => '/new',
}))
vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }),
}))
vi.mock('@/lib/speech', async (original) => ({
  ...(await original<object>()),
  useVoice: () => false,
  release: async () => undefined,
}))

window.HTMLElement.prototype.scrollIntoView = () => {}

const meshRow = (id: string, name: string, meshName: string, order: number): Engine => ({
  id,
  name,
  kind: 'mesh',
  meshName,
  relayHost: 'relay.test',
  secure: true,
  pairedAt: order + 1,
  lastSeen: order + 1,
  order,
})

const M1 = meshRow('m1', 'Main Hub', 'Main', 0)
const M2 = meshRow('m2', 'Work Hub', 'Work', 1)
const E1: Engine = {
  id: 'e1',
  name: 'Studio Mac',
  kind: 'engine',
  relayHost: 'relay.test',
  secure: true,
  pairedAt: 3,
  lastSeen: 3,
  order: 2,
}

let root: Root | null = null
let host: HTMLDivElement | null = null
let restoreMatchMedia: (() => void) | null = null

function stubWidth(width: number) {
  restoreMatchMedia?.()
  const prev = window.matchMedia
  const mobile = width < 768
  window.matchMedia = ((query: string) => ({
    matches: query.includes('max-width') ? mobile : false,
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  restoreMatchMedia = () => {
    window.matchMedia = prev
  }
}

function setupConnection() {
  const methods = [
    ...modelRequirements.methods,
    'create_session',
    'new_session',
    'list_sessions',
    'list_skills',
    'vision_model',
    'endless_settings_get',
    'session_memory',
    'set_session_memory',
    'log_index_status',
    'log_settings_get',
    'subscribe_topics',
    'unsubscribe_topics',
  ]
  const document = {
    methods: [
      ...methods.filter((m) => m !== 'create_session').map((name) => ({ name, params: [], result: {} })),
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
        result: {},
      },
    ],
    'x-theuth': {
      subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }],
      events: [
        { topic: 'agent.events', version: 1 },
        { topic: 'agent.endless-progress', version: 1 },
      ],
    },
  } as never
  const discovery = { phase: 'ready' as const, capabilities: null, document, unavailable: new Set<string>() }
  for (const id of ['local', 'm1', 'm2', 'e1']) {
    scope(id).connection.setState({
      state: 'open',
      api: h0.byEngine[id]!.api as never,
      client: { discovery, lastRx: Date.now() } as unknown as RpcClient,
      discovery,
      info: { default_model: 'anthropic/claude-opus-4-1', default_effort: null, favorite_models: [] } as never,
    })
  }
}

async function mountNewChat(props: Parameters<typeof NewChat>[0] = {}) {
  if (root) {
    act(() => root!.unmount())
    root = null
  }
  host?.remove()
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
  await act(async () => {
    root!.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(TooltipProvider, null, h(SidebarProvider, { defaultOpen: false }, h(NewChat, props)) as ReactNode),
      ),
    )
  })
  return host
}

beforeEach(() => {
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  usePrivate.setState({ acknowledged: true })
  useEngines.setState({ active: LOCAL, engines: [], hydrated: true })
  for (const entry of Object.values(h0.byEngine)) {
    entry.calls.list_models.mockReset().mockResolvedValue(catalog)
    entry.calls.create_session.mockReset().mockResolvedValue({ session: 's-created', retention: 'durable', root: 's-created', lease_secret: null })
    entry.calls.new_session.mockReset().mockResolvedValue('s-plain')
    entry.calls.send_input.mockReset().mockResolvedValue('ok')
  }
  h0.navigate.mockReset().mockResolvedValue(undefined)
  setupConnection()
  stubWidth(1280)
})

afterEach(() => {
  if (root) {
    act(() => root!.unmount())
    root = null
  }
  host?.remove()
  host = null
  restoreMatchMedia?.()
  restoreMatchMedia = null
  document.body.innerHTML = ''
})

describe('NewChat has no mesh selector anywhere', () => {
  test.each([
    ['phone (390px)', 390],
    ['iPad (1024px)', 1024],
    ['desktop (1280px)', 1280],
  ])('%s: renders no mesh selector with 0, 1, or 2+ meshes paired for both LOCAL and remote selections', async (_label, width) => {
    stubWidth(width)
    const scenarios: Array<{ active: string; engines: Engine[] }> = [
      { active: LOCAL, engines: [] },
      { active: LOCAL, engines: [M1] },
      { active: LOCAL, engines: [M1, M2] },
      { active: 'm1', engines: [M1] },
      { active: 'm2', engines: [M1, M2] },
      { active: 'e1', engines: [M1, M2, E1] },
    ]
    for (const { active, engines } of scenarios) {
      act(() => useEngines.setState({ active, engines }))
      const el = await mountNewChat()
      expect(el.querySelector('[aria-label^="Mesh:"]')).toBeNull()
      const labels = Array.from(el.querySelectorAll('label')).map((l) => l.textContent?.trim())
      expect(labels).not.toContain('Mesh')
      expect(el.textContent).not.toContain('This device only')
      expect(el.textContent).not.toContain('Choose mesh')
    }
  })

  test('LOCAL selected with 2+ paired meshes creates a device-only chat (mesh_id: null) and ignores any legacy stored mesh_id', async () => {
    useEngines.setState({ active: LOCAL, engines: [M1, M2] })
    // Simulate a pre-fix install that persisted a mesh_id in composer-drafts.
    localStorage.setItem('composer-drafts', JSON.stringify({ drafts: {}, edits: {}, settings: { create: { mesh_id: 'm2' } } }))
    useDrafts.setState(load())
    const el = await mountNewChat()

    await act(async () => useDrafts.getState().setText('', 'hello local'))
    const sendBtn = el.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!
    await act(async () => sendBtn.click())

    await vi.waitFor(() => expect(h0.byEngine.local!.calls.create_session).toHaveBeenCalledTimes(1))
    expect(h0.byEngine.local!.calls.create_session).toHaveBeenCalledWith(expect.objectContaining({ mesh_id: null }))
    expect(h0.byEngine.m1!.calls.create_session).not.toHaveBeenCalled()
    expect(h0.byEngine.m2!.calls.create_session).not.toHaveBeenCalled()
  })

  test('remote mesh or remote engine selected routes to that engine with unchanged remote behaviour (no mesh_id)', async () => {
    // 1. Paired mesh selected, plain draft -> new_session() on that mesh's api.
    useEngines.setState({ active: 'm2', engines: [M1, M2, E1] })
    let el = await mountNewChat()
    await act(async () => useDrafts.getState().setText('', 'hello mesh'))
    await act(async () => el.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click())

    await vi.waitFor(() => expect(h0.byEngine.m2!.calls.new_session).toHaveBeenCalledTimes(1))
    expect(h0.byEngine.m2!.calls.create_session).not.toHaveBeenCalled()
    expect(h0.byEngine.local!.calls.create_session).not.toHaveBeenCalled()
    expect(h0.byEngine.local!.calls.new_session).not.toHaveBeenCalled()

    // 2. Paired mesh selected with a project option -> create_session on m2 without mesh_id.
    useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
    el = await mountNewChat({ preset: 'lab' })
    await act(async () => useDrafts.getState().setText('', 'hello mesh project'))
    await act(async () => el.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click())

    await vi.waitFor(() => expect(h0.byEngine.m2!.calls.create_session).toHaveBeenCalledTimes(1))
    const remoteOpts = h0.byEngine.m2!.calls.create_session.mock.calls[0]![0] as Record<string, unknown>
    expect(remoteOpts.project).toBe('lab')
    expect('mesh_id' in remoteOpts).toBe(false)

    // 3. Standalone remote engine selected -> routes to e1's api.
    useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
    useEngines.setState({ active: 'e1', engines: [M1, M2, E1] })
    el = await mountNewChat()
    await act(async () => useDrafts.getState().setText('', 'hello engine'))
    await act(async () => el.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click())

    await vi.waitFor(() => expect(h0.byEngine.e1!.calls.new_session).toHaveBeenCalledTimes(1))
    expect(h0.byEngine.local!.calls.new_session).not.toHaveBeenCalled()
  })

  test('private chat on LOCAL stays private and device-only (mesh_id: null)', async () => {
    useEngines.setState({ active: LOCAL, engines: [M1, M2] })
    useDrafts.getState().setCreate({ retention: 'private' })
    const el = await mountNewChat()
    await act(async () => useDrafts.getState().setText('', 'secret local'))
    await act(async () => el.querySelector<HTMLButtonElement>('button[aria-label="Send"]')!.click())

    await vi.waitFor(() => expect(h0.byEngine.local!.calls.create_session).toHaveBeenCalledTimes(1))
    const opts = h0.byEngine.local!.calls.create_session.mock.calls[0]![0] as Record<string, unknown>
    expect(opts.retention).toBe('private')
    expect(opts.view).toBeTruthy()
    expect(opts.mesh_id).toBeNull()
  })
})
