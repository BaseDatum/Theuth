import { useQuery } from '@tanstack/react-query'
import { mockOn } from '@/components/tasks/mock'
import { keys } from '@/components/tasks/queries'
import type { MethodMap } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'
import { RpcError } from '@/rpc/client'
import { UnsupportedCapability } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

/** The seven counters a health card shows, in the order it shows them; also the `rule` names an anomaly carries. */
export type HealthRule = 'spawns' | 'live_children' | 'model_calls' | 'tokens' | 'tool_errors' | 'stale_doing' | 'repeated_calls'

export interface HealthAnomaly {
  rule: HealthRule
  value: number
  threshold: number
  sessions: string[]
  since_ms: number
}

/** One agent's trailing-window counters. All cover `window_ms` except `live_children` (now) and `stale_doing` (task ids). */
export interface AgentHealth {
  agent: string
  manager: string
  spawns: number
  live_children: number
  model_calls: number
  tokens: number
  tool_errors: number
  stale_doing: string[]
  repeated_calls: number
  sessions: string[]
  anomalies: HealthAnomaly[]
}

export interface TeamHealth {
  window_ms: number
  generated_ms: number
  agents: AgentHealth[]
}

export const TEAM_HEALTH_REFETCH_MS = 60_000

// `team_health` is not in the generated bindings yet (th/01a24df3-5ac9-team-health is unmerged), so `MethodMap` cannot name it.
// Params are positional: `[]` = every agent that has a `reports_to`, `['eng-lead']` = that one manager's reports.
const METHOD = 'team_health' as keyof MethodMap

/** The engine advertises `team_health` (or runs the legacy ABI, where a missing method surfaces as a -32601 error instead). */
export function useTeamHealthSupported(): boolean {
  const can = useQuerySupport([METHOD])
  return can || mockOn()
}

/** An engine that predates `team_health`: the panel is not shown, instead of an error. */
export function isUnsupported(e: unknown): boolean {
  return e instanceof UnsupportedCapability || (e instanceof RpcError && e.code === -32601)
}

/** `team_health` for every agent with a `reports_to`: refetched every minute and whenever the Agents view opens (`staleTime: 0`). */
export function useTeamHealth() {
  const supported = useTeamHealthSupported()
  const client = useConnection((s) => s.client)
  return useQuery({
    enabled: supported,
    queryKey: [...keys.agents, 'health', 'team'],
    staleTime: 0,
    refetchInterval: TEAM_HEALTH_REFETCH_MS,
    queryFn: async (): Promise<TeamHealth> => {
      if (mockOn()) return TEAM_HEALTH_FIXTURE
      if (!client) throw new Error('not connected')
      // swap for api.team_health(manager?) once th/01a24df3-5ac9-team-health lands its wire fixture
      return client.call<TeamHealth>('team_health', [])
    },
  })
}

const COUNTERS: { rule: HealthRule; label: string; value: (a: AgentHealth) => number }[] = [
  { rule: 'spawns', label: 'spawns / h', value: (a) => a.spawns },
  { rule: 'live_children', label: 'live children', value: (a) => a.live_children },
  { rule: 'model_calls', label: 'model calls / h', value: (a) => a.model_calls },
  { rule: 'tokens', label: 'tokens / h', value: (a) => a.tokens },
  { rule: 'tool_errors', label: 'tool errors / h', value: (a) => a.tool_errors },
  { rule: 'stale_doing', label: 'stale doing', value: (a) => a.stale_doing.length },
  { rule: 'repeated_calls', label: 'repeated calls', value: (a) => a.repeated_calls },
]

/** The cells of one card: the label, the number, and the anomaly that fired on it, if any. */
export function counters(a: AgentHealth) {
  return COUNTERS.map((c) => ({ ...c, value: c.value(a), anomaly: a.anomalies.find((x) => x.rule === c.rule) ?? null }))
}

/** True when nothing happened: every counter zero, nothing stale, nothing anomalous. */
export const quiet = (a: AgentHealth): boolean => a.anomalies.length === 0 && counters(a).every((c) => c.value === 0)

/** 412k, 1.2M; below 1000 the number as is. */
export function compact(n: number): string {
  const f = (v: number, unit: string) => `${(v >= 100 ? Math.round(v) : Math.round(v * 10) / 10).toString()}${unit}`
  if (n >= 999_500) return f(n / 1e6, 'M')
  if (n >= 1000) return f(n / 1e3, 'k')
  return String(n)
}

/** "spawns 12 ≥ 10": the rule, the value, the threshold. */
export const anomalyText = (x: HealthAnomaly): string => `${x.rule.replaceAll('_', ' ')} ${compact(x.value)} ≥ ${compact(x.threshold)}`

/** "1 anomaly" / "2 anomalies". */
export const anomalyCount = (n: number): string => `${n} ${n === 1 ? 'anomaly' : 'anomalies'}`

/** HH:MM in the viewer's zone. */
export const hhmm = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })

const H = 3_600_000
const now = Date.now()
/** `?mock=1` fixture: a normal agent, and one with a spawns anomaly. */
export const TEAM_HEALTH_FIXTURE: TeamHealth = {
  window_ms: H,
  generated_ms: now,
  agents: [
    {
      agent: 'ops', manager: 'eng-lead', spawns: 2, live_children: 1, model_calls: 34, tokens: 412_000, tool_errors: 1,
      stale_doing: ['0192a000-0000-7000-8000-000000000001'], repeated_calls: 0,
      sessions: ['01a24f13-aaaa-7000-8000-000000000001', '01a25270-aaaa-7000-8000-000000000002'], anomalies: [],
    },
    {
      agent: 'backend-b', manager: 'eng-lead', spawns: 12, live_children: 3, model_calls: 180, tokens: 1_240_000, tool_errors: 4,
      stale_doing: [], repeated_calls: 2,
      sessions: ['01a24f13-bbbb-7000-8000-000000000003', '01a25270-bbbb-7000-8000-000000000004'],
      anomalies: [{ rule: 'spawns', value: 12, threshold: 10, sessions: ['01a24f13-bbbb-7000-8000-000000000003'], since_ms: now - H / 2 }],
    },
    {
      agent: 'writer', manager: 'eng-lead', spawns: 0, live_children: 0, model_calls: 0, tokens: 0, tool_errors: 0,
      stale_doing: [], repeated_calls: 0, sessions: [], anomalies: [],
    },
  ],
}
