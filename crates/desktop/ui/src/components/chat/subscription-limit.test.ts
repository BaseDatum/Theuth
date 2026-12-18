import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { LIMITS_KEY } from '@/lib/costs/queries'
import { when } from '@/lib/costs/format'
import { useInvalidateOn } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type {
  LoginInfo,
  ModelInfo,
  ProviderInfo,
  ProviderLimits,
  SessionCost,
  UsageLimits,
  UsageWindow,
} from '@/rpc/bindings/method.agent.output'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { dispatch, useSessions } from '@/store/sessions'
import { ComposerMeta, useComposerMeta } from './ComposerMeta'
import {
  agyBucketOfModel,
  formatLimitGlance,
  formatLimitTitle,
  formatPaceElapsed,
  formatPaceTooltip,
  isAgyHarness,
  limitTone,
  paceTone,
  pickRelevantWindow,
  resolveSubscriptionLimit,
  resolveWindowPace,
  resolveWindowSecs,
  subscriptionLimitRowId,
  windowElapsedFraction,
} from './subscription-limit'

const navSpy = vi.fn()
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => navSpy }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

// Fixed local anchor: 2026-11-02 10:00 local time.
const NOW = new Date(2026, 10, 2, 10, 0, 0).getTime()
const AT_1420 = new Date(2026, 10, 2, 14, 20, 0).getTime()
const AT_THU_0900 = new Date(2026, 10, 5, 9, 0, 0).getTime()
const AT_NEXT_MONTH = new Date(2026, 11, 2, 0, 0, 0).getTime()

const win = (id: string, label: string, used_fraction: number, resets_at_ms: number | null, window_secs: number | null): UsageWindow => ({
  id,
  label,
  used_fraction,
  resets_at_ms,
  window_secs,
  history: [],
})

const row = (id: string, provider: string, auth: string, over: Partial<ProviderLimits> = {}): ProviderLimits => ({
  id,
  provider,
  label: id,
  auth,
  account: null,
  plan: null,
  status: 'ok',
  message: null,
  windows: [],
  rates: [],
  balance: null,
  source: 'headers + usage endpoint',
  observed_at_ms: NOW - 10_000,
  ...over,
})

const model = (provider: string, id: string): ModelInfo => ({
  id,
  name: id,
  provider,
  context: 200_000,
  reasoning: true,
  image: true,
  efforts: [],
  budget_min: null,
  budget_max: null,
  local: false,
})

const login = (name: string, logged_in = true): LoginInfo => ({ name, logged_in, account: null, expires_at: null })

const providerInfo = (name: string, has_key = false, account_of: string | null = null): ProviderInfo => ({
  name,
  base_url: '',
  builtin: !account_of,
  configured: has_key,
  has_key,
  refreshable: false,
  models: 0,
  account_of,
  local: false,
  runtime: null,
  supports_login: !has_key,
})

const emptyBucket = () => ({
  calls: 0,
  dispatched: 0,
  returned: [],
  estimated_for_unavailable: [],
  tokens: { input: 0, output: 0, cache_read: 0, cache_write: 0, unknown_calls: 0 },
  unavailable: 0,
  unresolved: 0,
})

const costData = (usd = 44.09): SessionCost => {
  const bucket = {
    ...emptyBucket(),
    calls: 1,
    dispatched: 1,
    estimated_for_unavailable: [{ currency: 'USD', nanos: String(Math.round(usd * 1e9)) }],
  }
  return {
    session: 's1',
    direct: bucket,
    descendants: emptyBucket(),
    total: bucket,
    history_coverage: 'complete',
    scope: 'native',
    revision: 1,
    remote_meter_gaps: 0,
    delta_suspected: false,
    remote_tokens: [],
    children: [],
  }
}

const discoveryDoc = (methods: string[]) =>
  ({
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [], events: [] },
  }) as never

let root: ReturnType<typeof createRoot> | null = null
let host: HTMLElement | null = null

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = null
  host = null
  navSpy.mockReset()
  vi.restoreAllMocks()
  useConnection.setState({ api: null, info: null, discovery: { phase: 'connecting', capabilities: null, document: null, unavailable: new Set() } })
  useSessions.setState({ sessions: {} })
})

describe('pickRelevantWindow', () => {
  test('prefers representative_claim match even when another window has higher usage', () => {
    const r = row('anthropic:oauth', 'anthropic', 'oauth', {
      representative_claim: 'five_hour',
      windows: [
        win('five_hour', '5-hour', 0.12, AT_1420, 18_000),
        win('seven_day', 'Weekly', 0.74, AT_THU_0900, 604_800),
      ],
    })
    expect(pickRelevantWindow(r, 'anthropic/claude-opus-4-6', NOW)?.id).toBe('five_hour')
  })

  test('drops windows scoped to a different model family (opus vs sonnet) before claim and ranking', () => {
    const r = row('anthropic:oauth', 'anthropic', 'oauth', {
      representative_claim: 'seven_day_sonnet',
      windows: [
        win('five_hour', '5-hour', 0.3, AT_1420, 18_000),
        win('seven_day', 'Weekly', 0.4, AT_THU_0900, 604_800),
        win('seven_day_opus', 'Weekly · Opus', 0.65, AT_THU_0900, 604_800),
        win('seven_day_sonnet', 'Weekly · Sonnet', 0.95, AT_THU_0900, 604_800),
      ],
    })
    // Opus session drops seven_day_sonnet (even though representative_claim named it and it has 95%) and picks seven_day_opus.
    expect(pickRelevantWindow(r, 'anthropic/claude-opus-4-6', NOW)?.id).toBe('seven_day_opus')
    // Sonnet session keeps seven_day_sonnet and drops seven_day_opus.
    expect(pickRelevantWindow(r, 'anthropic/claude-sonnet-4-6', NOW)?.id).toBe('seven_day_sonnet')
    // Haiku session drops both opus and sonnet windows and picks weekly (40% > 30%).
    expect(pickRelevantWindow(r, 'anthropic/claude-haiku-4-5', NOW)?.id).toBe('seven_day')
  })

  test('without representative_claim picks an exhausted window with the latest reset', () => {
    const r = row('openai:oauth', 'openai', 'oauth', {
      windows: [
        win('primary', '5-hour', 1.0, AT_1420, 18_000),
        win('secondary', 'Weekly', 1.0, AT_THU_0900, 604_800),
      ],
    })
    expect(pickRelevantWindow(r, 'openai/gpt-5.4', NOW)?.id).toBe('secondary')
  })

  test('else picks highest used_fraction, tie-breaking on the shorter window', () => {
    const r = row('openai:oauth', 'openai', 'oauth', {
      windows: [
        win('secondary', 'Weekly', 0.42, AT_THU_0900, 604_800),
        win('primary', '5-hour', 0.42, AT_1420, 18_000),
      ],
    })
    expect(pickRelevantWindow(r, 'openai/gpt-5.4', NOW)?.id).toBe('primary')

    const r2 = row('opencode-go:api_key', 'opencode-go', 'api_key', {
      windows: [
        win('rolling', '5-hour', 0.25, AT_1420, 18_000),
        win('weekly', 'Weekly', 0.68, AT_THU_0900, 604_800),
        win('monthly', 'Monthly', 0.4, AT_NEXT_MONTH, null),
      ],
    })
    expect(pickRelevantWindow(r2, 'opencode-go/kimi-k3', NOW)?.id).toBe('weekly')
  })

  test('treats a window whose reset already passed as unused (0%)', () => {
    const r = row('anthropic:oauth', 'anthropic', 'oauth', {
      windows: [
        win('five_hour', '5-hour', 1.0, NOW - 1_000, 18_000),
        win('seven_day', 'Weekly', 0.55, AT_THU_0900, 604_800),
      ],
    })
    expect(pickRelevantWindow(r, 'anthropic/claude-opus-4-6', NOW)?.id).toBe('seven_day')
  })
})

describe('formatLimitGlance and states', () => {
  test('formats 5h, 7d, 30d spans with when() resets and ok / warn / limited tones', () => {
    const w5 = win('five_hour', '5-hour', 0.42, AT_1420, 18_000)
    expect(formatLimitGlance(w5, NOW, 'ok')).toBe(`5h 42% · ${when(AT_1420, NOW)}`)
    expect(limitTone(w5, 'ok')).toBe('ok')

    const wWarn = win('five_hour', '5-hour', 0.82, AT_1420, 18_000)
    expect(formatLimitGlance(wWarn, NOW, 'ok')).toBe(`5h 82% · ${when(AT_1420, NOW)}`)
    expect(limitTone(wWarn, 'ok')).toBe('warn')
    expect(limitTone(w5, 'warn')).toBe('warn')

    const wLim = win('five_hour', '5-hour', 1.0, AT_1420, 18_000)
    expect(formatLimitGlance(wLim, NOW, 'limited')).toBe(`5h limited · ${when(AT_1420, NOW)}`)
    expect(limitTone(wLim, 'ok')).toBe('limited')
    expect(limitTone(w5, 'limited')).toBe('limited')

    const w7 = win('seven_day', 'Weekly', 0.61, AT_THU_0900, 604_800)
    expect(formatLimitGlance(w7, NOW, 'ok')).toBe(`7d 61% · ${when(AT_THU_0900, NOW)}`)

    const w30 = win('monthly', 'Monthly', 0.3, null, null)
    expect(formatLimitGlance(w30, NOW, 'ok')).toBe('30d 30%')
  })

  test('tooltip lists all row windows with pace info and reset, plus estimated session cost', () => {
    const r = row('anthropic:oauth', 'anthropic', 'oauth', {
      windows: [
        win('five_hour', '5-hour', 0.42, AT_1420, 18_000),
        win('seven_day', 'Weekly', 0.71, AT_THU_0900, 604_800),
      ],
    })
    const tip = formatLimitTitle(r, NOW, { exact: '~$44.09' })
    expect(tip).toBe(
      [
        `5-hour limit · 42% used · 40m of 5h · resets ${when(AT_1420, NOW)}`,
        `Weekly limit · 71% used · day 5 of 7 · resets ${when(AT_THU_0900, NOW)}`,
        'Estimated cost: ~$44.09',
      ].join('\n'),
    )
  })
})

describe('usage pace pure helpers', () => {
  const H = 3_600_000
  const D = 86_400_000
  const MON_0900 = new Date(2026, 10, 9, 9, 0, 0).getTime() // Mon 09:00

  test('resolveWindowSecs reads wire window_secs and derives from kind/label without inventing unknown periods', () => {
    expect(resolveWindowSecs(win('primary', 'Window', 0.5, AT_1420, 18_000))).toBe(18_000)
    expect(resolveWindowSecs(win('five_hour', '5-hour', 0.5, AT_1420, null))).toBe(18_000)
    expect(resolveWindowSecs(win('seven_day', 'Weekly', 0.5, AT_THU_0900, null))).toBe(604_800)
    expect(resolveWindowSecs(win('gemini:weekly', 'Gemini · Weekly', 0.5, AT_THU_0900, null))).toBe(604_800)
    expect(resolveWindowSecs(win('monthly', 'Monthly', 0.5, AT_NEXT_MONTH, null))).toBe(30 * 86_400)
    expect(resolveWindowSecs(win('free_daily', 'Free requests · daily', 0.5, AT_1420, null))).toBe(86_400)
    expect(resolveWindowSecs(win('custom', 'Burst quota', 0.5, AT_1420, null))).toBeNull()
    expect(resolveWindowSecs(win('primary', 'Window', 0.5, AT_1420, null))).toBeNull()
  })

  test('windowElapsedFraction computes elapsed fraction for 7-day day 4, 5h window, unknown length, and past reset', () => {
    // 7-day window on day 4: 3.5 days remaining -> 3.5 days elapsed -> 0.5
    const now7 = MON_0900 - 3.5 * D
    const w7 = win('seven_day', 'Weekly', 0.6, MON_0900, 604_800)
    expect(windowElapsedFraction(w7, now7)).toBeCloseTo(0.5, 6)

    // 5-hour window at 3h 10m elapsed (1h 50m left until 14:20)
    const now5 = AT_1420 - (1 * H + 50 * 60_000)
    const w5 = win('five_hour', '5-hour', 0.42, AT_1420, 18_000)
    expect(windowElapsedFraction(w5, now5)).toBeCloseTo(190 / 300, 6)

    // Unknown window length -> null (no tick)
    const wUnknown = win('custom', 'Burst quota', 0.5, AT_1420, null)
    expect(windowElapsedFraction(wUnknown, NOW)).toBeNull()

    // Missing reset timestamp -> null (no tick)
    const wNoReset = win('five_hour', '5-hour', 0.5, null, 18_000)
    expect(windowElapsedFraction(wNoReset, NOW)).toBeNull()

    // Reset in the past -> null (no stale tick)
    const wPast = win('five_hour', '5-hour', 0.8, NOW - 60_000, 18_000)
    expect(windowElapsedFraction(wPast, NOW)).toBeNull()

    // Reset slightly farther than window length (clock skew) -> clamps to 0
    const wSkew = win('five_hour', '5-hour', 0.0, NOW + 6 * H, 18_000)
    expect(windowElapsedFraction(wSkew, NOW)).toBe(0)
  })

  test('paceTone returns muted at/behind pace, amber ahead, red well ahead (> +0.15) or at 100%', () => {
    // Usage at 0%: always muted
    expect(paceTone(0, 0)).toBe('muted')
    expect(paceTone(0, 0.5)).toBe('muted')
    // Behind or on pace: muted
    expect(paceTone(0.3, 0.5)).toBe('muted')
    expect(paceTone(0.5, 0.5)).toBe('muted')
    // Ahead of pace (<= +0.15): amber (including float boundary 0.3 + 0.15)
    expect(paceTone(0.51, 0.5)).toBe('amber')
    expect(paceTone(0.6, 0.5)).toBe('amber')
    expect(paceTone(0.45, 0.3)).toBe('amber')
    // Well ahead (> +0.15): red
    expect(paceTone(0.66, 0.5)).toBe('red')
    expect(paceTone(0.85, 0.2)).toBe('red')
    // Usage at 100% or limited status: red
    expect(paceTone(1.0, 0.5)).toBe('red')
    expect(paceTone(1.0, 0.95)).toBe('red')
    expect(paceTone(0.4, 0.5, 'limited')).toBe('red')
  })

  test('formatPaceElapsed and formatPaceTooltip format 7-day, 5-hour, unknown, past reset, 0% and 100%', () => {
    // 7-day window on day 4 (3.5 days elapsed -> day 4 of 7)
    const now7 = MON_0900 - 3.5 * D
    const w7 = win('seven_day', 'Weekly', 0.6, MON_0900, 604_800)
    expect(formatPaceElapsed(0.5, 604_800)).toBe('day 4 of 7')
    expect(formatPaceTooltip(w7, now7)).toBe(`Weekly limit · 60% used · day 4 of 7 · resets ${when(MON_0900, now7)}`)

    // 5-hour window at 3h 10m elapsed (1h 50m left until 14:20)
    const now5 = AT_1420 - (1 * H + 50 * 60_000)
    const w5 = win('five_hour', '5-hour', 0.42, AT_1420, 18_000)
    expect(formatPaceElapsed(190 / 300, 18_000)).toBe('3h 10m of 5h')
    expect(formatPaceTooltip(w5, now5)).toBe(`5-hour limit · 42% used · 3h 10m of 5h · resets ${when(AT_1420, now5)}`)

    // Usage at 0% and at 100%
    expect(formatPaceTooltip(win('five_hour', '5-hour', 0, AT_1420, 18_000), now5)).toBe(
      `5-hour limit · 0% used · 3h 10m of 5h · resets ${when(AT_1420, now5)}`,
    )
    expect(formatPaceTooltip(win('five_hour', '5-hour', 1, AT_1420, 18_000), now5)).toBe(
      `5-hour limit · 100% used · 3h 10m of 5h · resets ${when(AT_1420, now5)}`,
    )

    // Unknown window length: no elapsed segment
    const wUnknown = win('custom', 'Burst quota', 0.42, AT_1420, null)
    expect(formatPaceTooltip(wUnknown, now5)).toBe(`Burst quota limit · 42% used · resets ${when(AT_1420, now5)}`)

    // Reset in the past: effective usage 0%, no elapsed segment, no past reset time
    const wPast = win('five_hour', '5-hour', 0.9, NOW - 60_000, 18_000)
    expect(formatPaceTooltip(wPast, NOW)).toBe('5-hour limit · 0% used')
  })

  test('resolveWindowPace returns null when period cannot be known or reset passed, and LimitPace otherwise', () => {
    const w5 = win('five_hour', '5-hour', 0.42, AT_1420, 18_000)
    const now5 = AT_1420 - (1 * H + 50 * 60_000)
    expect(resolveWindowPace(w5, now5)).toEqual({
      used: 0.42,
      elapsed: 190 / 300,
      tone: 'muted',
      pctText: '42%',
    })
    expect(resolveWindowPace(win('custom', 'Burst', 0.5, AT_1420, null), NOW)).toBeNull()
    expect(resolveWindowPace(win('five_hour', '5-hour', 0.9, NOW - 1_000, 18_000), NOW)).toBeNull()
    expect(resolveWindowPace(win('five_hour', '5-hour', 0, AT_1420, 18_000), now5)).toMatchObject({
      used: 0,
      tone: 'muted',
      pctText: '0%',
    })
    expect(resolveWindowPace(win('five_hour', '5-hour', 1, AT_1420, 18_000), now5)).toMatchObject({
      used: 1,
      tone: 'red',
      pctText: '100%',
    })
  })
})

describe('subscription routing and fallbacks', () => {
  test('routes Claude, Codex, OpenCode Go, and OAuth account instances, while excluding API-key and missing-data providers', () => {
    const logins = [login('anthropic'), login('openai'), login('anthropic-work'), login('cursor')]
    const providers = [
      providerInfo('anthropic', false),
      providerInfo('openai', false),
      providerInfo('anthropic-work', false, 'anthropic'),
      providerInfo('opencode-go', true),
      providerInfo('cursor', false),
      providerInfo('google', true),
    ]
    expect(subscriptionLimitRowId('anthropic', logins, providers)).toBe('anthropic:oauth')
    expect(subscriptionLimitRowId('openai', logins, providers)).toBe('openai:oauth')
    expect(subscriptionLimitRowId('opencode-go', logins, providers)).toBe('opencode-go:api_key')
    expect(subscriptionLimitRowId('anthropic-work', logins, providers)).toBe('anthropic-work:oauth')
    expect(subscriptionLimitRowId('google', logins, providers)).toBeNull()

    // Provider with an API key set routes as API-key (even if logged in).
    const keyedProviders = [providerInfo('anthropic', true)]
    expect(subscriptionLimitRowId('anthropic', logins, keyedProviders)).toBeNull()

    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          label: 'Claude · subscription',
          representative_claim: 'five_hour',
          windows: [
            win('five_hour', '5-hour', 0.42, AT_1420, 18_000),
            win('seven_day_sonnet', 'Weekly · Sonnet', 0.91, AT_THU_0900, 604_800),
          ],
        }),
        row('anthropic-work:oauth', 'anthropic-work', 'oauth', {
          label: 'anthropic-work',
          windows: [win('five_hour', '5-hour', 0.85, AT_1420, 18_000)],
        }),
        row('openai:oauth', 'openai', 'oauth', {
          label: 'ChatGPT · Codex',
          status: 'limited',
          windows: [win('primary', '5-hour', 1.0, AT_1420, 18_000)],
        }),
        row('opencode-go:api_key', 'opencode-go', 'api_key', {
          label: 'OpenCode Go',
          windows: [win('rolling', '5-hour', 0.35, AT_1420, 18_000)],
        }),
        row('cursor', 'cursor', 'login', {
          label: 'Cursor',
          status: 'unavailable',
          windows: [],
        }),
      ],
    }
    const models = [
      model('anthropic', 'anthropic/claude-opus-4-6'),
      model('anthropic-work', 'anthropic-work/claude-opus-4-6'),
      model('openai', 'openai/gpt-5.4'),
      model('opencode-go', 'opencode-go/kimi-k3'),
      model('cursor', 'cursor/auto'),
    ]

    expect(
      resolveSubscriptionLimit({ modelId: 'anthropic/claude-opus-4-6', models, logins, providers, limits, now: NOW, cost: { exact: '~$12.00' } }),
    ).toMatchObject({ text: `5h 42% · ${when(AT_1420, NOW)}`, tone: 'ok', rowId: 'anthropic:oauth', windowId: 'five_hour' })

    expect(
      resolveSubscriptionLimit({ modelId: 'anthropic-work/claude-opus-4-6', models, logins, providers, limits, now: NOW }),
    ).toMatchObject({ text: `5h 85% · ${when(AT_1420, NOW)}`, tone: 'warn', rowId: 'anthropic-work:oauth' })

    expect(
      resolveSubscriptionLimit({ modelId: 'openai/gpt-5.4', models, logins, providers, limits, now: NOW }),
    ).toMatchObject({ text: `5h limited · ${when(AT_1420, NOW)}`, tone: 'limited', rowId: 'openai:oauth' })

    expect(
      resolveSubscriptionLimit({ modelId: 'opencode-go/kimi-k3', models, logins, providers, limits, now: NOW }),
    ).toMatchObject({ text: `5h 35% · ${when(AT_1420, NOW)}`, tone: 'ok', rowId: 'opencode-go:api_key' })

    // Cursor has no usable windows -> falls back to null (price).
    expect(resolveSubscriptionLimit({ modelId: 'cursor/auto', models, logins, providers, limits, now: NOW })).toBeNull()
  })
})

function Harness({ session }: { session: string }) {
  const meta = useComposerMeta(session)
  return meta ? h(ComposerMeta, { session, meta }) : h('div', { 'data-empty': 'true' })
}

async function mountSession(opts: {
  sessionId?: string
  modelId: string
  agent?: string | null
  harnessModel?: string | null
  models: ModelInfo[]
  logins: LoginInfo[]
  providers: ProviderInfo[]
  limits: UsageLimits | Error
  cost?: SessionCost
  remoteEngine?: string
  proxyRemoteEngine?: string
  remoteLimits?: UsageLimits | Error
}) {
  vi.spyOn(Date, 'now').mockReturnValue(NOW)
  const sessionId = opts.sessionId ?? 's1'
  const selfId = 'eng-local'
  const remote = opts.remoteEngine
  const proxyRemote = opts.proxyRemoteEngine
  const peers = [
    ...(remote ? [{ id: remote, name: 'remote-box', reachable: true }] : []),
    ...(proxyRemote ? [{ id: proxyRemote, name: 'P50', reachable: true }] : []),
  ]
  const sessions = [
    {
      id: sessionId,
      here: !remote,
      owner: remote ?? selfId,
      agent: opts.agent ?? null,
      remote_engine: proxyRemote ?? null,
    },
  ]
  const fakeApi = {
    session_cost: vi.fn(async () => opts.cost ?? costData(44.09)),
    list_sessions: vi.fn(async () => sessions),
    mesh_status: vi.fn(async () => ({
      self_id: selfId,
      self_name: 'local',
      peers,
    })),
    list_models: vi.fn(async () => opts.models),
    list_logins: vi.fn(async () => opts.logins),
    list_providers: vi.fn(async () => opts.providers),
    usage_limits: vi.fn(async () => {
      if (opts.limits instanceof Error) throw opts.limits
      return opts.limits
    }),
    usage_limits_refresh: vi.fn(async () => null),
    engine_call: vi.fn(async (_target: string, method: string) => {
      if (method === 'list_logins') return opts.logins
      if (method === 'list_providers') return opts.providers
      if (method === 'usage_limits_refresh') return null
      if (method === 'usage_limits') {
        if (opts.remoteLimits instanceof Error) throw opts.remoteLimits
        return opts.remoteLimits
      }
      throw new RpcError(-32601, 'method not found')
    }),
  } as unknown as Api

  useConnection.setState({
    api: fakeApi,
    info: null,
    discovery: {
      phase: 'ready',
      capabilities: null,
      document: discoveryDoc([
        'session_cost',
        'list_sessions',
        'mesh_status',
        'list_models',
        'list_logins',
        'list_providers',
        'usage_limits',
        'usage_limits_refresh',
        'engine_call',
      ]),
      unavailable: new Set(),
    },
  })
  useSessions.setState({
    sessions: {
      [sessionId]: {
        model: opts.modelId,
        effort: null,
        agent: opts.agent ?? null,
        harnessModel: opts.harnessModel ?? null,
        kind: 'normal',
        running: false,
      } as never,
    },
  })

  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(Harness, { session: sessionId })))
  })
  return { fakeApi, qc }
}

describe('useComposerMeta and ComposerMeta integration', () => {
  test('subscription session shows the binding limit with ok/warn/limited styling, tooltip, and click opens /costs', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          label: 'Claude · subscription',
          status: 'warn',
          representative_claim: 'five_hour',
          windows: [
            win('five_hour', '5-hour', 0.84, AT_1420, 18_000),
            win('seven_day', 'Weekly', 0.45, AT_THU_0900, 604_800),
          ],
        }),
      ],
    }
    await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', false)],
      limits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('84%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(btn()!.querySelector('[data-pace-tick]')).not.toBeNull()
    expect(btn()!.dataset.limitTone).toBe('warn')
    expect(btn()!.dataset.paceTone).toBe('red')
    expect(btn()!.className).toContain('text-danger')
    expect(btn()!.title).toContain('5-hour limit · 84% used')
    expect(btn()!.title).toContain('Weekly limit · 45% used')
    expect(btn()!.title).toContain('Estimated cost: ~$44.09')

    const openCostSpy = vi.fn()
    window.addEventListener('theuth:open-cost', openCostSpy)
    act(() => void btn()!.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    window.removeEventListener('theuth:open-cost', openCostSpy)
    expect(openCostSpy).not.toHaveBeenCalled()
    expect(navSpy).toHaveBeenCalledWith({ to: '/costs' })
  })

  test('limited state styles text-danger font-medium and renders pace bar at 100%', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('openai:oauth', 'openai', 'oauth', {
          label: 'ChatGPT · Codex',
          status: 'limited',
          windows: [win('primary', '5-hour', 1.0, AT_1420, 18_000)],
        }),
      ],
    }
    await mountSession({
      modelId: 'openai/gpt-5.4',
      models: [model('openai', 'openai/gpt-5.4')],
      logins: [login('openai')],
      providers: [providerInfo('openai', false)],
      limits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('100%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(btn()!.dataset.limitTone).toBe('limited')
    expect(btn()!.dataset.paceTone).toBe('red')
    expect(btn()!.className).toContain('text-danger')
    expect(btn()!.className).toContain('font-medium')
  })

  test('OpenCode Go routes to opencode-go:api_key and shows its pace bar', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('opencode-go:api_key', 'opencode-go', 'api_key', {
          label: 'OpenCode Go',
          status: 'ok',
          windows: [win('rolling', '5-hour', 0.31, AT_1420, 18_000)],
        }),
      ],
    }
    await mountSession({
      modelId: 'opencode-go/kimi-k3',
      models: [model('opencode-go', 'opencode-go/kimi-k3')],
      logins: [],
      providers: [providerInfo('opencode-go', true)],
      limits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('31%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(btn()!.dataset.limitTone).toBe('ok')
  })

  test('API-key session still shows the price and preserves theuth:open-cost click', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          windows: [win('five_hour', '5-hour', 0.5, AT_1420, 18_000)],
        }),
      ],
    }
    const { fakeApi } = await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', true)], // API key takes precedence
      limits,
    })

    const costBtn = () => host!.querySelector<HTMLButtonElement>('[data-meta="cost"]')
    await vi.waitFor(() => expect(costBtn()).not.toBeNull())
    expect(costBtn()!.textContent).toBe('~$44')
    expect(host!.querySelector('[data-meta="limit"]')).toBeNull()
    expect(fakeApi.usage_limits).not.toHaveBeenCalled()

    const openCostSpy = vi.fn()
    window.addEventListener('theuth:open-cost', openCostSpy)
    act(() => void costBtn()!.dispatchEvent(new MouseEvent('click', { bubbles: true })))
    window.removeEventListener('theuth:open-cost', openCostSpy)
    expect(openCostSpy).toHaveBeenCalledTimes(1)
    expect(navSpy).not.toHaveBeenCalled()
  })

  test('subscription without limit data (stale with no windows) falls back to showing the price', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          status: 'stale',
          windows: [],
        }),
      ],
    }
    await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', false)],
      limits,
    })

    const costBtn = () => host!.querySelector<HTMLButtonElement>('[data-meta="cost"]')
    await vi.waitFor(() => expect(costBtn()).not.toBeNull())
    expect(costBtn()!.textContent).toBe('~$44')
    expect(host!.querySelector('[data-meta="limit"]')).toBeNull()
  })

  test('remote-engine session forwards usage_limits via engine_call and falls back to price if remote lacks RPC', async () => {
    const remoteLimits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          windows: [win('five_hour', '5-hour', 0.48, AT_1420, 18_000)],
        }),
      ],
    }
    const { fakeApi } = await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', false)],
      limits: { generated_at_ms: NOW, budgets: [], providers: [] },
      remoteEngine: 'eng-remote',
      remoteLimits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('48%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(fakeApi.engine_call).toHaveBeenCalledWith('eng-remote', 'usage_limits', {})

    // Now mount a remote session whose remote engine lacks `usage_limits` -> falls back to price.
    act(() => root?.unmount())
    host?.remove()
    await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', false)],
      limits: { generated_at_ms: NOW, budgets: [], providers: [] },
      remoteEngine: 'eng-old',
      remoteLimits: new RpcError(-32601, 'Method not found'),
    })
    const costBtn = () => host!.querySelector<HTMLButtonElement>('[data-meta="cost"]')
    await vi.waitFor(() => expect(costBtn()).not.toBeNull())
    expect(costBtn()!.textContent).toBe('~$44')
  })

  test('ModelUsageChanged invalidates LIMITS_KEY as well as session-cost', async () => {
    const qc = new QueryClient()
    const inv = vi.spyOn(qc, 'invalidateQueries')
    function Listener() {
      useInvalidateOn()
      return null
    }
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    await act(async () => {
      root!.render(h(QueryClientProvider, { client: qc }, h(Listener)))
    })
    act(() => {
      dispatch([{ key: 'agent.events@1', event: { type: 'ModelUsageChanged', session: 's1', revision: 1 } } as never])
    })
    expect(inv).toHaveBeenCalledWith({ queryKey: ['session-cost', 's1'] })
    expect(inv).toHaveBeenCalledWith({ queryKey: LIMITS_KEY })
  })

  test('Claude opus session ignores seven_day_sonnet and picks seven_day_opus through useComposerMeta', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('anthropic:oauth', 'anthropic', 'oauth', {
          label: 'Claude · subscription',
          status: 'ok',
          windows: [
            win('five_hour', '5-hour', 0.2, AT_1420, 18_000),
            win('seven_day_opus', 'Weekly · Opus', 0.55, AT_THU_0900, 604_800),
            win('seven_day_sonnet', 'Weekly · Sonnet', 0.96, AT_THU_0900, 604_800),
          ],
        }),
      ],
    }
    await mountSession({
      modelId: 'anthropic/claude-opus-4-6',
      models: [model('anthropic', 'anthropic/claude-opus-4-6')],
      logins: [login('anthropic')],
      providers: [providerInfo('anthropic', false)],
      limits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('55%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(btn()!.dataset.limitTone).toBe('ok')
  })

  test('agy harness picks Gemini vs Claude & GPT bucket, formats % remaining + reset, and supports mesh agy@P50', async () => {
    expect(isAgyHarness('agy')).toBe(true)
    expect(isAgyHarness('agy@P50')).toBe(true)
    expect(isAgyHarness('antigravity-acp')).toBe(true)
    expect(isAgyHarness('claude-acp')).toBe(false)
    expect(agyBucketOfModel('gemini-4-neon')).toBe('gemini')
    expect(agyBucketOfModel('gemini-pro-orchestrator-neon')).toBe('gemini')
    expect(agyBucketOfModel('claude-opus-5-5')).toBe('claude_gpt')
    expect(agyBucketOfModel('gpt-oss-120b-medium')).toBe('claude_gpt')

    const agyRow = row('agy:cli', 'agy', 'cli', {
      label: 'Antigravity',
      plan: 'Google AI Ultra',
      source: 'agy cli',
      status: 'warn', // Suppose Gemini is warn while Claude & GPT is untouched.
      observed_at_ms: NOW - 120_000,
      windows: [
        win('gemini:weekly', 'Gemini · Weekly', 0.23, AT_THU_0900, 604_800),
        win('gemini:five_hour', 'Gemini · 5-hour', 0.06, AT_1420, 18_000),
        win('claude_gpt:weekly', 'Claude & GPT · Weekly', 0.0, null, 604_800),
        win('claude_gpt:five_hour', 'Claude & GPT · 5-hour', 0.0, null, 18_000),
      ],
    })
    const limits: UsageLimits = { generated_at_ms: NOW, budgets: [], providers: [agyRow] }

    // 1. Gemini model picks Gemini Weekly (77% remaining < 94% remaining) with reset time.
    const gem = resolveSubscriptionLimit({
      agent: 'agy',
      modelId: 'gemini-4-neon',
      models: [],
      logins: [],
      providers: [],
      limits,
      now: NOW,
    })
    expect(gem).toMatchObject({
      text: `7d 77% left · ${when(AT_THU_0900, NOW)}`,
      tone: 'ok',
      windowId: 'gemini:weekly',
      rowId: 'agy:cli',
    })
    expect(gem!.title).toContain('Gemini · Weekly limit · 23% used')
    expect(gem!.title).toContain('Claude & GPT · Weekly limit · 0% used · unused')
    expect(gem!.title).toContain('Updated 2 min ago')

    // 2. Claude model picks Claude & GPT bucket (untouched -> no reset -> fallback text, no pace bar).
    const claude = resolveSubscriptionLimit({
      agent: 'agy',
      modelId: 'claude-opus-5-5',
      models: [],
      logins: [],
      providers: [],
      limits,
      now: NOW,
    })
    expect(claude).toMatchObject({
      text: '5h 100% left',
      tone: 'ok',
      windowId: 'claude_gpt:five_hour',
      rowId: 'agy:cli',
      pace: null,
    })

    // 3. Local agy session in useComposerMeta shows the binding Gemini pace bar and kicks agy refresh.
    const { fakeApi } = await mountSession({
      modelId: 'agy',
      agent: 'agy',
      harnessModel: 'gemini-4-neon',
      models: [],
      logins: [],
      providers: [],
      limits,
    })
    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('23%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(fakeApi.usage_limits).toHaveBeenCalled()
    expect(fakeApi.usage_limits_refresh).toHaveBeenCalledWith('agy')

    // 4. Remote mesh agy@P50 forwards usage_limits + refresh to P50 and picks Claude & GPT bucket.
    act(() => root?.unmount())
    host?.remove()
    const p50Limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('agy:cli', 'agy', 'cli', {
          label: 'Antigravity',
          source: 'agy cli',
          windows: [
            win('gemini:weekly', 'Gemini · Weekly', 0.1, AT_THU_0900, 604_800),
            win('claude_gpt:five_hour', 'Claude & GPT · 5-hour', 0.4, AT_1420, 18_000),
            win('claude_gpt:weekly', 'Claude & GPT · Weekly', 0.15, AT_THU_0900, 604_800),
          ],
        }),
      ],
    }
    const { fakeApi: remoteApi } = await mountSession({
      modelId: 'agy@P50',
      agent: 'agy@P50',
      harnessModel: 'claude-opus-5-5',
      proxyRemoteEngine: 'eng-p50',
      models: [],
      logins: [],
      providers: [],
      limits: { generated_at_ms: NOW, budgets: [], providers: [] },
      remoteLimits: p50Limits,
    })
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe('40%')
    expect(btn()!.querySelector('[data-pace-bar]')).not.toBeNull()
    expect(remoteApi.engine_call).toHaveBeenCalledWith('eng-p50', 'usage_limits', {})
    expect(remoteApi.engine_call).toHaveBeenCalledWith('eng-p50', 'usage_limits_refresh', { provider: 'agy' })
  })

  test('unknown window length renders fallback text with no pace bar or tick', async () => {
    const limits: UsageLimits = {
      generated_at_ms: NOW,
      budgets: [],
      providers: [
        row('openai:oauth', 'openai', 'oauth', {
          label: 'ChatGPT · Codex',
          status: 'ok',
          windows: [win('primary', 'Window', 0.42, AT_1420, null)],
        }),
      ],
    }
    await mountSession({
      modelId: 'openai/gpt-5.4',
      models: [model('openai', 'openai/gpt-5.4')],
      logins: [login('openai')],
      providers: [providerInfo('openai', false)],
      limits,
    })

    const btn = () => host!.querySelector<HTMLButtonElement>('[data-meta="limit"]')
    await vi.waitFor(() => expect(btn()).not.toBeNull())
    expect(btn()!.textContent).toBe(`Window 42% · ${when(AT_1420, NOW)}`)
    expect(btn()!.querySelector('[data-pace-bar]')).toBeNull()
    expect(btn()!.querySelector('[data-pace-tick]')).toBeNull()
  })
})
