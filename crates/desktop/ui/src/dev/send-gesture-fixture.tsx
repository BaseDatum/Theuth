// Dev fixture for the unified send-button gesture:
//   bunx vite --port 5289 --strictPort
//   open /src/dev/send-gesture-fixture.html?theme=light  (or ?theme=dark)
// Shows the real Composer + SendGestureAffordance in 4 states (at rest, holding/interrupt,
// dragged up/new stream armed, and refused fork) at both desktop (680 px) and phone (390 px) widths.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useLayoutEffect, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { SendGestureAffordance } from '@/components/chat/SendGestureButton'
import { modelRequirements } from '@/components/chat/requirements'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useDrafts } from '@/lib/drafts'
import { queryKeys } from '@/lib/rpc'
import { DRAG_UP_PX, HOLD_MS, type SendGestureState } from '@/lib/send-gesture'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'
import { FRESH } from '@/components/chat/slash'

const query = new URLSearchParams(location.search)
const theme = query.get('theme') === 'dark' ? 'dark' : 'light'
document.documentElement.classList.toggle('dark', theme === 'dark')

const OPUS: ModelInfo = {
  id: 'anthropic/claude-opus-4-8',
  name: 'Claude Opus 4.8',
  provider: 'anthropic',
  context: 200_000,
  reasoning: true,
  image: true,
  efforts: ['low', 'medium', 'high'],
  budget_min: null,
  budget_max: null,
  local: false,
}

const LOG_SESSION = '00000000-0000-4000-8000-000000000a01'
const EPOCHS_SESSION = '00000000-0000-4000-8000-000000000a02'

const makeSummary = (id: string, memory: 'log' | 'epochs'): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    created_at: '2026-12-18T00:00:00Z',
    updated_at: '2026-12-18T00:10:00Z',
    title: memory === 'log' ? 'Release checks (log)' : 'Changelog draft (epochs)',
    tags: [],
    model: OPUS.id,
    parent: null,
    name: null,
    effort: 'high',
    agent: null,
    cwd: null,
    pinned: false,
    archived: false,
    project: null,
    notebook: null,
    retention: 'durable',
    running: true,
    owner: '',
    epoch: 1,
    memory,
    here: true,
    observed: null,
    desk: null,
  })

const SESSIONS = [makeSummary(LOG_SESSION, 'log'), makeSummary(EPOCHS_SESSION, 'epochs')]
const info = { default_model: OPUS.id, default_effort: 'high', favorite_models: [OPUS.id] }
const ok = <T,>(v: T) => Promise.resolve(v)

const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok(info),
  list_models: () => ok([OPUS]),
  list_skills: () => ok([]),
  vision_model: () => ok(null),
  list_sessions: () => ok(SESSIONS),
  voice_status: () => ok({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  list_mcp: () => ok([]),
  list_terminals: () => ok([]),
  terminals_list: () => ok([]),
  get_todos: () => ok({ items: [], revision: 0 }),
  mesh_status: () => ok({ joined: false, nodes: [], peers: [], self_id: 'local', self_name: 'local' }),
}

const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) =>
    (t as unknown as typeof base)[name] ?? (async () => (name.startsWith('list_') ? [] : null)),
})

const methods = [
  ...modelRequirements.methods,
  'list_sessions',
  'list_skills',
  'vision_model',
  'voice_status',
  'list_mcp',
  'subscribe_topics',
  'unsubscribe_topics',
]
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': {
    subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }],
    events: [{ topic: 'agent.events', version: 1 }],
  },
} as never

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: info as never,
  state: 'open',
  discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() },
})

const qc = active().qc
qc.setDefaultOptions({ queries: { staleTime: Number.POSITIVE_INFINITY, retry: false } })
qc.setQueryData(queryKeys.sessions, SESSIONS)

for (const id of [LOG_SESSION, EPOCHS_SESSION]) {
  useSessions.getState().loadHistory(id, { ...FRESH, model: OPUS.id, effort: 'high', running: true }, 'replace')
}
useDrafts.getState().setText(LOG_SESSION, 'Check staging TLS expiry while this finishes')
useDrafts.getState().setText(EPOCHS_SESSION, 'Check if any docs links broke')

type Scenario = {
  id: string
  title: string
  subtitle: string
  session: string
  gesture: SendGestureState | null
  canFork: boolean
  forkRefusal: string | null
}

const SCENARIOS: Scenario[] = [
  {
    id: 'rest',
    title: '1. At rest (busy turn)',
    subtitle: 'One send button beside Stop · tap to queue, hold to interrupt, drag up for new stream',
    session: LOG_SESSION,
    gesture: null,
    canFork: true,
    forkRefusal: null,
  },
  {
    id: 'holding',
    title: '2. Holding (interrupt)',
    subtitle: `Held ≥ ${HOLD_MS} ms · vertical affordance rises above send button`,
    session: LOG_SESSION,
    gesture: { phase: 'held', x: 0, y: 0, dx: 0, dy: 14 },
    canFork: true,
    forkRefusal: null,
  },
  {
    id: 'armed',
    title: '3. Dragged up (new stream armed)',
    subtitle: `Dragged up ≥ ${DRAG_UP_PX} px · New stream target highlighted in Egyptian blue`,
    session: LOG_SESSION,
    gesture: { phase: 'armed', x: 0, y: 0, dx: 0, dy: DRAG_UP_PX + 8 },
    canFork: true,
    forkRefusal: null,
  },
  {
    id: 'refused',
    title: '4. Refused (epochs session)',
    subtitle: 'Fork disallowed · disabled target shows refusal reason, release does nothing',
    session: EPOCHS_SESSION,
    gesture: {
      phase: 'refused',
      x: 0,
      y: 0,
      dx: 0,
      dy: DRAG_UP_PX + 6,
      reason: 'desk streams require log memory mode',
    },
    canFork: false,
    forkRefusal: 'desk streams require log memory mode',
  },
]

function ScenarioCard({ scenario, width }: { scenario: Scenario; width: number }) {
  const wrapRef = useRef<HTMLDivElement>(null)
  const [pos, setPos] = useState<{ right: number; bottom: number } | null>(null)

  useLayoutEffect(() => {
    const measure = () => {
      const wrap = wrapRef.current
      const btn = wrap?.querySelector<HTMLElement>('[data-send-gesture]')
      if (!wrap || !btn) return
      const wr = wrap.getBoundingClientRect()
      const br = btn.getBoundingClientRect()
      setPos({
        right: Math.max(8, wr.right - br.right),
        bottom: Math.max(8, wr.bottom - br.top + 10),
      })
    }
    measure()
    const t = setTimeout(measure, 80)
    return () => clearTimeout(t)
  }, [width, scenario.id])

  const hasAffordance = scenario.gesture !== null

  return (
    <div className="flex flex-col gap-1.5" style={{ width }}>
      <div className="flex items-baseline justify-between gap-2">
        <span className="font-mono text-[11px] font-medium text-fg-secondary">{width} px</span>
        <span className="font-mono text-[10px] text-fg-tertiary">{width <= 400 ? 'iPhone' : 'Desktop'}</span>
      </div>
      <div
        ref={wrapRef}
        className="relative overflow-hidden rounded-xl border border-border-default bg-background pb-2"
        style={{ paddingTop: hasAffordance ? 132 : 12 }}
      >
        {scenario.gesture && pos && (
          <div className="pointer-events-none absolute z-20" style={{ right: pos.right, bottom: pos.bottom }}>
            <SendGestureAffordance
              inline
              state={scenario.gesture}
              running
              canFork={scenario.canFork}
              forkRefusal={scenario.forkRefusal}
              showForkTarget
            />
          </div>
        )}
        <Composer session={scenario.session} autoFocus={false} />
      </div>
    </div>
  )
}

function Fixture() {
  return (
    <TooltipProvider>
      <div className="min-h-dvh bg-background px-6 py-5 text-foreground">
        <header className="mb-5 flex flex-wrap items-baseline justify-between gap-2 border-b border-border-subtle pb-3">
          <div>
            <h1 className="text-base font-semibold tracking-tight">Composer send-button gesture</h1>
            <p className="text-xs text-fg-secondary">
              Tap to queue · Hold ({HOLD_MS} ms) to interrupt · Hold &amp; drag up ({DRAG_UP_PX} px) to fork a new stream
            </p>
          </div>
          <span className="rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-[11px] text-fg-tertiary">
            theme: {theme}
          </span>
        </header>

        <div className="flex flex-col gap-6">
          {SCENARIOS.map((scenario) => (
            <section key={scenario.id} className="flex flex-col gap-2.5">
              <div>
                <h2 className="text-sm font-medium text-foreground">{scenario.title}</h2>
                <p className="text-xs text-fg-tertiary">{scenario.subtitle}</p>
              </div>
              <div className="flex flex-wrap items-end gap-6">
                <ScenarioCard scenario={scenario} width={680} />
                <ScenarioCard scenario={scenario} width={390} />
              </div>
            </section>
          ))}
        </div>
      </div>
    </TooltipProvider>
  )
}

const router = createRouter({ routeTree: createRootRoute({ component: Fixture }), history: createMemoryHistory() })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
