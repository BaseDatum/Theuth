// Live proof, dev only: `bunx vite` then open `/src/dev/remote-model-fixture.html` (`?theme=dark`, `?open=1` opens the
// model picker, `?kind=local|owned|node` picks the session: a helper spawned on node P50 (default), a chat homed on P50,
// a local chat). The REAL `Header` and `ComposerModel` against a stub engine: the header names the machine ("on P50"),
// the chip names the model only, and the picker lists P50's own catalog (which carries a stray entry named "P50" that
// must not show up as a group or a model).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { StrictMode, useEffect, useRef } from 'react'
import { createRoot } from 'react-dom/client'
import { Header } from '@/components/chat/Header'
import { ComposerModel } from '@/components/chat/ModelMenu'
import { modelRequirements } from '@/components/chat/requirements'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
const kind = query.get('kind') ?? 'node'

const model = (id: string, name: string, efforts: string[] = []): ModelInfo => ({ id, name, provider: id.split('/')[0]!, context: 200_000, reasoning: efforts.length > 0, image: true, efforts, budget_min: null, budget_max: null, local: false })
const SONNET = model('anthropic/claude-sonnet-5-5', 'Sonnet 5.5', ['low', 'medium', 'high'])
const OPUS = model('anthropic/claude-opus-5-5', 'Opus 5.5', ['low', 'medium', 'high'])
const GPT = model('openai/gpt-5.4', 'GPT-5.4', ['low', 'medium', 'high'])
/** P50's own catalog, with the stray entry named after the machine. */
const P50_CATALOG = [SONNET, OPUS, GPT, model('P50', 'P50')]
const LOCAL_CATALOG = [model('anthropic/claude-opus-4-8', 'Claude Opus 4.8'), GPT]

const P50 = 'engine-p50'
const ME = 'engine-me'
const ID = '00000000-0000-4000-8000-0000000c0de1'
const mesh = { self_id: ME, self_name: 'eng-lead', peers: [{ id: P50, name: 'P50', reachable: true }] }
const rows = {
  node: { agent: 'P50', remote_engine: P50, here: true, owner: ME, model: 'P50' },
  owned: { agent: null, here: false, owner: P50, model: SONNET.id },
  local: { agent: null, here: true, owner: ME, model: LOCAL_CATALOG[0]!.id },
}
const r = rows[kind as keyof typeof rows] ?? rows.node
const row = { id: ID, title: kind === 'node' ? 'Review the flaky test' : 'A chat', created_at: '2026-01-01T00:00:00Z', epoch: 3, running: false, ...r }

const ok = <T,>(v: T) => Promise.resolve(v)
const info = { default_model: LOCAL_CATALOG[0]!.id, default_effort: 'high', favorite_models: [] as string[] }
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok(info),
  list_sessions: () => ok([row]),
  mesh_status: () => ok(mesh),
  list_models: (engine?: string | null) => ok(engine === P50 ? P50_CATALOG : LOCAL_CATALOG),
  set_model: (_s: string, id: string) => ok(P50_CATALOG.find((m) => m.id === id)),
  set_model_favorite: () => ok([]),
  harness_options: () => ok([]),
}
const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof base)[name] ?? (async () => { throw new Error(`fixture: ${name} not answered`) }),
})
const methods = [...modelRequirements.methods, 'list_sessions', 'mesh_status', 'harness_options', 'subscribe_topics', 'unsubscribe_topics']
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never
active().connection.setState({ api, client: {} as RpcClient, info: info as never, discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() } })

useSessions.getState().ensure(ID)
// What `load_session` put in the store: a node child's `agent` and `model` hold the node's name, its own model is `harnessModel`.
useSessions.setState((s) => ({ sessions: { ...s.sessions, [ID]: { ...s.sessions[ID]!, agent: r.agent, model: r.model, harnessModel: kind === 'node' ? SONNET.id : null, title: row.title } } }))

function Fixture() {
  const ref = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (query.get('open') !== '1') return
    const t = setTimeout(() => ref.current?.querySelector<HTMLElement>('[data-tour="chat-model"]')?.click(), 900)
    return () => clearTimeout(t)
  }, [])
  return (
    <TooltipProvider>
      <SidebarProvider>
        <div className="mx-auto flex h-dvh w-[760px] flex-col bg-background">
          <Header session={ID} />
          <div className="flex-1" />
          <div ref={ref} className="flex justify-end px-6 pb-[330px]">
            <ComposerModel session={ID} slash={false} />
          </div>
        </div>
      </SidebarProvider>
    </TooltipProvider>
  )
}

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <Fixture />
    </QueryClientProvider>
  </StrictMode>,
)
