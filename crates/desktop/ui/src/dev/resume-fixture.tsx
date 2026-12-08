// Resume without a splash, dev only: `bunx vite` then open `/src/dev/resume-fixture.html` with
// `?scenario=a|b|c|d1|d2&theme=light|dark` in a 390x844 window. The REAL `routerMounted`, `mirror`, `watchDrops`, `Composer`,
// `PhoneStatusLine` and outbox against a MOCKED engine and a fake client: no socket is ever opened. The scenario plays on
// a timeline (so a headless `--virtual-time-budget` run lands on one frame):
//   a  engine up, a chat on screen                                      (t 0)
//   b  the socket drops at 0.5 s and is still down at 12 s (> the old 10 s grace): the chat stays, the line says offline
//   c  down at 0.5 s, back at 12 s: the line says connected again
//   d1 down at 0.5 s, a message is sent at 1 s: pending row, "queued" on the line, nothing reached the engine
//   d2 as d1, the socket returns at 3 s: the engine received the message, the queue is empty, the line is connected
// `splash` in the corner names the screen `Shell` would have shown instead of the chat (never, for a booted app).
import '@/openui-devtools-off'
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { FRESH } from '@/components/chat/slash'
import { modelRequirements } from '@/components/chat/requirements'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useDrafts } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import type { ConnState, RpcClient } from '@/rpc/client'
import { mirror, routerMounted, useConnection, watchDrops } from '@/store/connection'
import { StoresProvider, active } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
const scenario = query.get('scenario') ?? 'a'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
document.documentElement.style.setProperty('--safe-bottom', '34px')
// Headless Chrome will not lay out narrower than 500 px: the phone is a 390 px column 55 px in (so a centred 390 px
// crop of a 500 px window is exactly it), still under a mobile-width viewport.
const frame = document.getElementById('root') as HTMLElement
frame.style.cssText = 'width:390px;height:100dvh;margin-left:55px;overflow:hidden;position:relative;transform:translateZ(0)'

const CHAT = '00000000-0000-4000-8000-0000000c0de1'
const received: string[] = []
const ok = <T,>(v: T) => Promise.resolve(v)
const info = { name: 'Studio', default_model: 'anthropic/claude-opus-4-8', default_effort: 'high', favorite_models: [] } as unknown as Info
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  send_input: (session: string, text: string) => {
    received.push(`send_input(${text})`)
    return ok(session)
  },
  info: () => ok(info),
  list_models: () => ok([]),
  list_skills: () => ok([]),
  list_sessions: () => ok([]),
  vision_model: () => ok(null),
}
const api = new Proxy(base as unknown as Api, { get: (t, name: string) => (t as unknown as typeof base)[name] ?? (() => ok(null)) })
const methods = [...modelRequirements.methods, 'list_skills', 'vision_model', 'subscribe_topics', 'unsubscribe_topics']
const document_ = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never

// A fake client the page drives; the REAL `mirror` and `watchDrops` carry its state into the store.
const listeners = new Set<(s: ConnState) => void>()
const client = {
  state: 'open' as ConnState,
  retry: { at: null as number | null, attempt: 0 },
  generation: 1,
  retryNow() {},
  onState(cb: (s: ConnState) => void) {
    listeners.add(cb)
    cb(client.state)
    return () => listeners.delete(cb)
  },
  onRetry: () => () => true,
}
const drive = (s: ConnState) => {
  client.state = s
  if (s === 'reconnecting') client.retry = { at: Date.now() + 4_000, attempt: 2 }
  for (const cb of listeners) cb(s)
}
const st = active()
const drops = watchDrops()
st.connection.setState({ state: 'open', api, client: client as unknown as RpcClient, info, discovery: { phase: 'ready', capabilities: null, document: document_, unavailable: new Set() } })
mirror(st.connection, client as never, new AbortController().signal, (s) => void drops.next(s))
useEventRate.setState({ buckets: Array.from({ length: 30 }, () => 0) })

useSessions.getState().loadHistory(CHAT, { ...FRESH, model: 'anthropic/claude-opus-4-8', effort: 'high' }, 'replace')
useSessions.setState((s) => {
  const cur = s.sessions[CHAT]!
  const at = Date.now()
  return {
    sessions: {
      ...s.sessions,
      [CHAT]: {
        ...cur,
        entries: [
          { id: 1, kind: 'user', text: 'Run the release checks', at, turn: 1 },
          { id: 2, kind: 'assistant', text: 'On it. Tests pass on main; the lint step flagged two files in `crates/desktop`. Want me to fix them?', at, turn: 1 },
        ] as never,
        entriesVersion: cur.entriesVersion + 1,
      },
    },
  }
})

const at = (ms: number, f: () => void) => void setTimeout(f, ms)
const send = (text: string) => {
  useDrafts.getState().setText(CHAT, text)
  setTimeout(() => document.querySelector<HTMLButtonElement>('button[aria-label="Send"]')?.click(), 50)
}
if (scenario !== 'a') at(500, () => drive('reconnecting'))
if (scenario === 'c') at(12_000, () => drive('open'))
if (scenario === 'd1' || scenario === 'd2') at(1_000, () => send('Yes, fix both and push a branch'))
if (scenario === 'd2') at(3_000, () => drive('open'))

function Chat() {
  const rows = useSessions((s) => s.sessions[CHAT]?.entries ?? [])
  const [, tick] = useState(0)
  useEffect(() => {
    const t = setInterval(() => tick((n) => n + 1), 250)
    return () => clearInterval(t)
  }, [])
  return (
    <div className="relative flex h-dvh flex-col bg-background">
      <div className="flex h-11 shrink-0 items-center justify-center border-b border-border-subtle text-sm font-medium">Release checks</div>
      <div className="flex min-h-0 flex-1 flex-col justify-end gap-3 p-4 text-sm">
        {rows.map((e) =>
          e.kind === 'user' ? (
            <p key={e.id} className="self-end rounded-2xl bg-layer-2 px-3 py-2">{e.text}</p>
          ) : e.kind === 'assistant' ? (
            <p key={e.id} className="text-fg-secondary">{e.text}</p>
          ) : null,
        )}
      </div>
      <p data-engine-log className="mx-4 mb-1 font-mono text-[10px] text-fg-tertiary">engine received: {received.length ? received.join(', ') : 'nothing new'}</p>
      <StoresProvider stores={st}>
        <Composer session={CHAT} pane={null} />
      </StoresProvider>
      <PhoneStatusLine />
      <span aria-hidden className="pointer-events-none absolute bottom-2 left-1/2 h-[5px] w-[134px] -translate-x-1/2 rounded-full bg-foreground/80" />
    </div>
  )
}

function Shell() {
  const mounted = useConnection((s) => routerMounted(s, false))
  return mounted ? (
    <Chat />
  ) : (
    <div className="flex h-dvh items-center justify-center bg-background text-sm">Reconnecting to theuth (the splash)</div>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <QueryClientProvider client={st.qc}>
        <Shell />
      </QueryClientProvider>
    </TooltipProvider>
  ),
})
const router = createRouter({ routeTree: root, history: createMemoryHistory({ initialEntries: ['/'] }) })
createRoot(frame).render(
  <StrictMode>
    <RouterProvider router={router} />
  </StrictMode>,
)
