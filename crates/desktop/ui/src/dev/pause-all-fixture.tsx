// Master kill switch visual check, dev only: `bunx vite` then open `/src/dev/pause-all-fixture.html` with
// `?view=bar|phone|settings|chat|routine&state=idle|paused|unknown&theme=light|dark&open=1` (`open=1` opens the bar/phone guard popover;
// `ios=1` styles the bar as the iPad's). `state=unknown`: `pause_all_get` always rejects, as an engine that does not answer.
// The REAL StatusBar, PhoneStatusLine, Settings › Agent loop and Composer against a MOCKED engine: `pause_all_get` /
// `pause_all_set` answer from memory (a set also emits `PauseAllChanged` through the real dispatcher, as the engine
// does). No socket is ever opened and nothing here can reach a real engine. Phone views want a 390 px window.
import '@/openui-devtools-off' // first: OpenUI's dev Inspect bubble is not part of the app and floats over the phone popover
import '@/styles.css'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { modelRequirements } from '@/components/chat/requirements'
import { RoutineChat } from '@/components/routines/RoutineChat'
import { Loop } from '@/components/settings/Loop'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { StatusBar } from '@/components/status/StatusBar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { StoresProvider, active } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import type { PauseAll } from '@/store/pause-all'
import { dispatch, useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
const view = query.get('view') ?? 'bar'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
// `ios=1`: the iPad shell as `main.tsx`'s `markContainer` marks it, with the 20pt home-indicator band it reports.
if (query.get('ios') === '1') {
  document.documentElement.dataset.container = 'ios'
  document.documentElement.style.setProperty('--safe-bottom', '20px')
}

// The mocked engine: today at 14:59, thrown from the machine named 333.
let engine: PauseAll =
  query.get('state') === 'paused' ? { paused: true, since_ms: new Date().setHours(14, 59, 0, 0), set_by: '333' } : { paused: false, since_ms: null, set_by: null }
const emit = () => dispatch([{ key: 'agent.events@1', event: { type: 'PauseAllChanged', ...engine } }] as never)

const ok = <T,>(v: T) => Promise.resolve(v)
const OPUS: ModelInfo = { id: 'anthropic/claude-opus-4-8', name: 'Claude Opus 4.8', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'medium', 'high'], budget_min: null, budget_max: null, local: false }
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  pause_all_get: () => (query.get('state') === 'unknown' ? Promise.reject(new Error('engine busy')) : ok(engine)),
  pause_all_set: (paused: boolean) => {
    engine = paused ? { paused: true, since_ms: Date.now(), set_by: '333' } : { paused: false, since_ms: null, set_by: null }
    setTimeout(emit, 0)
    return ok(engine)
  },
  info: () => ok({ name: '333', default_model: OPUS.id, default_effort: 'high', favorite_models: [] }),
  list_models: () => ok([OPUS]),
  list_skills: () => ok([]),
  list_sessions: () => ok([]),
  vision_model: () => ok(null),
  voice_status: () => ok({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  list_mcp: () => ok([]),
  config_flag_get: (key: string) => ok({ key, enabled: true, running: true, restart_required: false }),
}
const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof base)[name] ?? (() => ok(null)),
})
const methods = [...modelRequirements.methods, 'pause_all_get', 'pause_all_set', 'list_skills', 'vision_model', 'voice_status', 'list_mcp', 'config_flag_get', 'subscribe_topics', 'unsubscribe_topics']
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never
const st = active()
st.connection.setState({
  state: 'open',
  api,
  client: { generation: 1, retryNow() {} } as unknown as RpcClient,
  info: { name: '333' } as never,
  discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() },
})
useEventRate.setState({ buckets: Array.from({ length: 30 }, () => 0) })

const CHAT = '00000000-0000-4000-8000-0000000c0de1'
useSessions.getState().ensure(CHAT)
useSessions.setState((s) => ({ sessions: { ...s.sessions, [CHAT]: { ...s.sessions[CHAT]!, model: OPUS.id, effort: 'high' } } }))

/** The guard popover (idle Pause, or the unknown state's) opens once after mount, clicked as a user would. */
function OpenGuard() {
  useEffect(() => {
    if (query.get('open') !== '1') return
    const t = setTimeout(() => document.querySelector<HTMLElement>('[data-pause-all="pause"], [data-pause-all="unknown"]')?.click(), 500)
    return () => clearTimeout(t)
  }, [])
  return null
}

function Bar() {
  return (
    <div className="flex h-dvh flex-col bg-background">
      <div className="min-h-0 flex-1 p-6 text-sm text-fg-tertiary">Desktop and iPad: the bar under the column.</div>
      <StatusBar />
      <OpenGuard />
    </div>
  )
}

function Phone() {
  // The home-indicator band an iPhone reports; the frame has none of its own.
  document.documentElement.style.setProperty('--safe-bottom', '34px')
  return (
    <div className="relative flex h-dvh flex-col bg-background">
      <div className="flex h-11 shrink-0 items-center justify-center border-b border-border-subtle text-sm font-medium">333</div>
      <div className="flex min-h-0 flex-1 flex-col justify-end gap-3 p-4 text-sm">
        <p className="self-end rounded-2xl bg-layer-2 px-3 py-2">Run the release checks</p>
        <p className="text-fg-secondary">On it. I am running the tests now.</p>
      </div>
      <div className="mx-3 mb-2 flex h-11 shrink-0 items-center rounded-2xl border border-border-subtle px-3 text-sm text-fg-tertiary">Message…</div>
      <PhoneStatusLine />
      <span aria-hidden className="pointer-events-none absolute bottom-2 left-1/2 h-[5px] w-[134px] -translate-x-1/2 rounded-full bg-foreground/80" />
      <OpenGuard />
    </div>
  )
}

function Settings() {
  return (
    <StoresProvider stores={st}>
      <div className="@container/settings mx-auto h-dvh max-w-3xl overflow-y-auto bg-background p-8">
        <h2 className="mb-4 text-lg font-semibold">Agent loop</h2>
        <Loop />
      </div>
    </StoresProvider>
  )
}

function Routine() {
  return (
    <StoresProvider stores={st}>
      <div className="mx-auto h-dvh max-w-xl bg-background">
        <RoutineChat session={null} onSession={() => {}} onClose={() => {}} />
      </div>
    </StoresProvider>
  )
}

function Chat() {
  return (
    <StoresProvider stores={st}>
      <div className="mx-auto flex h-dvh max-w-3xl flex-col bg-background p-4">
        <div className="flex min-h-0 flex-1 flex-col justify-end gap-3 pb-4 text-sm">
          <p className="self-end rounded-2xl bg-layer-2 px-3 py-2">Run the release checks</p>
          <p className="text-fg-secondary">On it. I am running the tests now.</p>
        </div>
        <Composer key={CHAT} session={CHAT} />
      </div>
    </StoresProvider>
  )
}

const root = createRootRoute({
  component: () => <TooltipProvider>{view === 'phone' ? <Phone /> : view === 'settings' ? <Settings /> : view === 'chat' ? <Chat /> : view === 'routine' ? <Routine /> : <Bar />}</TooltipProvider>,
})
const router = createRouter({ routeTree: root, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
)
