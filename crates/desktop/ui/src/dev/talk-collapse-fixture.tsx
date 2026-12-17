// Dev visual proof for phone-collapsible Talk-mode composer at 390x844 (`data-container="ios"`).
// Query params: ?state=listening|thinking|speaking&collapsed=0|1&theme=light|dark
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { modelRequirements } from '@/components/chat/requirements'
import { TooltipProvider } from '@/components/ui/tooltip'
import * as talk from '@/lib/talk'
import { useTalkSettings } from '@/lib/talk-settings'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.dataset.container = 'ios'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
document.documentElement.style.setProperty('--safe-top', '54px')
document.documentElement.style.setProperty('--safe-bottom', '34px')

const SESSION = '00000000-0000-4000-8000-00000007a1c0'
const TALK_ID = 'talk-fixture-1'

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

const info = { default_model: OPUS.id, default_effort: 'high', favorite_models: [OPUS.id] }
const ok = <T,>(v: T) => Promise.resolve(v)
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok(info),
  list_models: () => ok([OPUS]),
  list_skills: () => ok([]),
  vision_model: () => ok(null),
  list_sessions: () => ok([]),
  voice_status: () => ok({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  list_mcp: () => ok([]),
  talk_stop: () => ok(null),
}
const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof base)[name] ?? (async () => null),
})
const methods = [...modelRequirements.methods, 'list_skills', 'use_skill', 'use_skills', 'vision_model', 'voice_status', 'list_mcp', 'set_mcp_hidden', 'subscribe_topics', 'unsubscribe_topics', 'talk_start', 'talk_stop']
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never
active().connection.setState({ api, client: {} as RpcClient, info: info as never, discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() } })

useSessions.getState().ensure(SESSION)
useSessions.setState((s) => ({
  sessions: {
    ...s.sessions,
    [SESSION]: { ...s.sessions[SESSION]!, title: 'Morning standup', model: OPUS.id, effort: 'high' },
  },
}))

const mode = query.get('state') ?? 'listening'
const collapsed = query.get('collapsed') === '1'
useTalkSettings.getState().setComposerCollapsed(collapsed)

talk.handle({ type: 'TalkStarted', id: TALK_ID, session: SESSION, aec: 'vpio', since_ms: Date.now(), sink: 'client' })
if (mode === 'listening') {
  talk.handle({ type: 'TalkState', id: TALK_ID, state: 'listening' })
  talk.handle({
    type: 'Heard',
    id: TALK_ID,
    utterance: 0,
    text: 'Can you summarize the open PRs on BaseDatum/Theuth and highlight anything blocking the iOS release?',
    final: false,
  })
} else if (mode === 'thinking') {
  talk.handle({ type: 'TalkState', id: TALK_ID, state: 'thinking' })
  talk.handle({
    type: 'Heard',
    id: TALK_ID,
    utterance: 0,
    text: 'Check which commits landed after v2.49.0 and whether any migrations need attention.',
    final: true,
  })
} else if (mode === 'speaking') {
  talk.handle({ type: 'TalkState', id: TALK_ID, state: 'speaking' })
  talk.handle({
    type: 'Saying',
    id: TALK_ID,
    speech: 'sp-1',
    text: 'The v2.49.0 release pipeline is running cleanly and two follow-up UI fixes are queued for review once it finishes.',
  })
}

const MESSAGES = [
  { role: 'user', text: 'Hey, let’s walk through the mobile checklist before we ship.' },
  { role: 'assistant', text: 'Sure — I have the iOS layout, Talk mode, and safe-area checks pulled up. Where do you want to start?' },
  { role: 'user', text: 'Let’s test Talk mode on the phone while scrolling back through earlier messages.' },
  { role: 'assistant', text: 'Sounds good. On a phone you can now collapse the Talk composer into a compact bar at the bottom so more of the transcript stays visible while keeping the orb, live preview, status, and waveform right at your thumb.' },
  { role: 'user', text: 'Nice, and tapping the preview or chevron brings the full composer back?' },
  { role: 'assistant', text: 'Exactly — and tapping the small orb on the left keeps the exact same stop/start behavior as the full orb.' },
] as const

function PhoneShell() {
  useEffect(() => {
    let phase = 0
    const timer = setInterval(() => {
      phase += 0.35
      const level = (i: number) =>
        mode === 'thinking'
          ? 0.02
          : Math.min(1, 0.28 + 0.5 * Math.abs(Math.sin(phase + i * 0.65)) + 0.22 * Math.abs(Math.sin(phase * 2.3 + i)))
      const rms: [number, number, number, number, number, number, number, number] = [
        level(0), level(1), level(2), level(3), level(4), level(5), level(6), level(7),
      ]
      talk.handle({ type: 'TalkLevel', id: TALK_ID, rms })
    }, 50)
    return () => clearInterval(timer)
  }, [])

  return (
    <div className="flex h-dvh w-full flex-col bg-page text-foreground">
      {/* Simulated iOS status bar safe-top */}
      <div className="flex h-[var(--safe-top)] shrink-0 items-end justify-between px-6 pb-2 text-xs font-semibold">
        <span>9:46</span>
        <span className="h-5 w-24 rounded-full bg-foreground/90" aria-hidden />
        <span>5G</span>
      </div>
      {/* Header */}
      <header className="flex h-11 shrink-0 items-center justify-between border-b border-border-subtle px-4">
        <span className="text-sm font-medium">Morning standup</span>
        <span className="text-xs text-fg-tertiary">Talk active</span>
      </header>
      {/* Transcript above composer dock */}
      <div data-composer-above="" className="relative flex min-h-0 flex-1 flex-col">
        <div className="flex-1 space-y-4 overflow-y-auto px-4 pt-4">
          {MESSAGES.map((m, i) => (
            <div key={i} className={m.role === 'user' ? 'flex justify-end' : 'flex justify-start'}>
              <div
                className={
                  m.role === 'user'
                    ? 'max-w-[82%] rounded-2xl bg-surface-subtle px-3.5 py-2 text-sm leading-relaxed text-foreground'
                    : 'max-w-[92%] text-sm leading-relaxed text-foreground'
                }
              >
                {m.text}
              </div>
            </div>
          ))}
        </div>
      </div>
      {/* Composer dock */}
      <div data-composer-dock="" className="relative flex w-full shrink-0 flex-col">
        <Composer session={SESSION} />
      </div>
      {/* Home-indicator phone status line */}
      <div className="flex h-[max(var(--safe-bottom),16px)] w-full shrink-0 flex-col items-center justify-between pt-1 pb-2">
        <div className="flex items-center gap-1.5 text-[10px] text-fg-tertiary">
          <span className="size-1.5 rounded-full bg-emerald-500" />
          <span>0.4 ev/s</span>
        </div>
        <div className="h-[5px] w-[134px] rounded-full bg-foreground/25" aria-hidden />
      </div>
    </div>
  )
}

const rootRoute = createRootRoute({ component: PhoneShell })
const router = createRouter({ routeTree: rootRoute, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <TooltipProvider>
        <RouterProvider router={router} />
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
)
