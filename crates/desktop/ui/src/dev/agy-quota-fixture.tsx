// Dev-only visual proof for `agy` quota in the composer chip (local `agy` Gemini + mesh `agy@P50` Claude)
// and in the Costs view (`LimitsPanel` + `SubscriptionValue`). Open `/src/dev/agy-quota-fixture.html` (`?theme=dark`).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { Composer } from '@/components/chat/Composer'
import { modelRequirements } from '@/components/chat/requirements'
import { LimitsPanel } from '@/components/costs/LimitsPanel'
import { SubscriptionValue } from '@/components/costs/SubscriptionValue'
import { TooltipProvider } from '@/components/ui/tooltip'
import { costsFixture, limitsFixture } from '@/dev/costs-fixture'
import { index } from '@/lib/costs/cube'
import { LIMITS_KEY } from '@/lib/costs/queries'
import { useDrafts } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import type { UsageLimits } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const NOW = Date.parse('2026-12-16T12:00:00Z')
const LOCAL_AGY = '00000000-0000-4000-8000-0000000a6701'
const REMOTE_AGY = '00000000-0000-4000-8000-0000000a6702'
const SELF_ID = 'eng-333'
const P50_ID = 'eng-p50'

const localLimits: UsageLimits = limitsFixture(NOW)
const p50Limits: UsageLimits = {
  generated_at_ms: NOW,
  budgets: [],
  providers: [
    {
      id: 'agy:cli',
      provider: 'agy',
      label: 'Antigravity',
      auth: 'cli',
      account: null,
      plan: 'Google AI Ultra',
      status: 'ok',
      message: null,
      source: 'agy cli',
      observed_at_ms: NOW - 120_000,
      windows: [
        { id: 'gemini:weekly', label: 'Gemini · Weekly', used_fraction: 0.12, resets_at_ms: NOW + 4 * 86_400_000, window_secs: 604_800, history: [] },
        { id: 'claude_gpt:five_hour', label: 'Claude & GPT · 5-hour', used_fraction: 0.4, resets_at_ms: NOW + 150 * 60_000, window_secs: 18_000, history: [] },
        { id: 'claude_gpt:weekly', label: 'Claude & GPT · Weekly', used_fraction: 0.18, resets_at_ms: NOW + 5 * 86_400_000, window_secs: 604_800, history: [] },
      ],
      rates: [],
      balance: null,
    },
  ],
}

const sessions = [
  { id: LOCAL_AGY, here: true, owner: SELF_ID, agent: 'agy', remote_engine: null },
  { id: REMOTE_AGY, here: true, owner: SELF_ID, agent: 'agy@P50', remote_engine: P50_ID },
]

const ok = <T,>(v: T) => Promise.resolve(v)
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  info: () => ok({ default_model: 'anthropic/claude-opus-4-8', default_effort: 'high', favorite_models: [] }),
  list_models: () => ok([]),
  list_skills: () => ok([]),
  vision_model: () => ok(null),
  list_sessions: () => ok(sessions),
  mesh_status: () => ok({ self_id: SELF_ID, self_name: '333', peers: [{ id: P50_ID, name: 'P50', reachable: true }] }),
  list_logins: () => ok([{ name: 'anthropic', logged_in: true, account: 'user@example.com', expires_at: null }]),
  list_providers: () => ok([{ name: 'anthropic', has_key: false, configured: false, builtin: true, local: false, models: 0, base_url: '', refreshable: false, runtime: null }]),
  usage_limits: () => ok(localLimits),
  usage_limits_refresh: () => ok(null),
  harness_options: (sid: string) =>
    ok([
      {
        id: 'model',
        name: 'Model',
        category: 'model',
        current: sid === REMOTE_AGY ? 'claude-opus-5-5' : 'gemini-4-neon',
        options: [
          { value: 'gemini-4-neon', name: 'Gemini 4 Neon' },
          { value: 'claude-opus-5-5', name: 'Claude Opus 5.5' },
        ],
      },
    ]),
  engine_call: (_target: string, method: string) => {
    if (method === 'usage_limits') return ok(p50Limits)
    if (method === 'usage_limits_refresh') return ok(null)
    return ok(null)
  },
  voice_status: () => ok({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  list_mcp: () => ok([]),
  session_cost: () => ok(null),
}

const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof base)[name] ?? (async () => null),
})

const methods = [
  ...modelRequirements.methods,
  'list_skills',
  'vision_model',
  'voice_status',
  'list_mcp',
  'mesh_status',
  'list_logins',
  'list_providers',
  'usage_limits',
  'usage_limits_refresh',
  'engine_call',
  'harness_options',
  'session_cost',
]
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [], events: [] },
} as never

const scope = active()
scope.connection.setState({
  api,
  client: {} as RpcClient,
  info: { default_model: 'anthropic/claude-opus-4-8', default_effort: 'high', favorite_models: [] } as never,
  discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() },
})
scope.qc.setQueryData(LIMITS_KEY, localLimits)

for (const [id, agent, harnessModel, text] of [
  [LOCAL_AGY, 'agy', 'gemini-4-neon', 'Review the Rust limits poller and check the Gemini bucket quota.'],
  [REMOTE_AGY, 'agy@P50', 'claude-opus-5-5', 'Run the integration suite on P50 using Claude Opus.'],
] as const) {
  useSessions.getState().ensure(id)
  useSessions.setState((s) => ({
    sessions: {
      ...s.sessions,
      [id]: { ...s.sessions[id]!, model: agent, agent, harnessModel, effort: null },
    },
  }))
  useDrafts.getState().setText(id, text)
}

const cubeIndex = index(costsFixture(NOW), 'UTC')

function Fixture() {
  return (
    <TooltipProvider>
      <div className="min-h-dvh bg-background p-6 text-foreground">
        <div className="mx-auto flex max-w-5xl flex-col gap-6">
          <div className="flex flex-col gap-1">
            <h1 className="text-sm font-semibold">Antigravity (agy) Quota — Composer &amp; Costs</h1>
            <p className="font-mono text-xs text-fg-tertiary">Real Composer, LimitsPanel, and SubscriptionValue against agy CLI fixture data</p>
          </div>
          <div className="grid gap-4 md:grid-cols-2">
            <div className="flex flex-col gap-1.5">
              <span className="font-mono text-[11px] text-fg-tertiary">Local agy · gemini-4-neon (Gemini bucket: 77% left)</span>
              <div className="rounded-xl border border-border p-3">
                <Composer session={LOCAL_AGY} />
              </div>
            </div>
            <div className="flex flex-col gap-1.5">
              <span className="font-mono text-[11px] text-fg-tertiary">Mesh agy@P50 · claude-opus-5-5 (Claude &amp; GPT bucket: 60% left)</span>
              <div className="rounded-xl border border-border p-3">
                <Composer session={REMOTE_AGY} />
              </div>
            </div>
          </div>
          <LimitsPanel now={NOW} visible />
          <SubscriptionValue ix={cubeIndex} now={NOW} />
        </div>
      </div>
    </TooltipProvider>
  )
}

const router = createRouter({ routeTree: createRootRoute({ component: Fixture }), history: createMemoryHistory() })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={scope.qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
