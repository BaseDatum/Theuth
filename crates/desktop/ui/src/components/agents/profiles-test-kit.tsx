// Test-only: an engine over a recording transport for the agent Profiles tab, and the AgentDetail mount. Import `@/components/settings/test-dom` FIRST in the test file.
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { builtinCategories, skillMetas, summary } from '@/components/profiles/test-kit'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeApi } from '@/rpc/bindings/client'
import type { AgentFile, AgentSummary } from '@/rpc/bindings/method.roster.output'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileMeasureResult, ProfileSummary } from '@/rpc/bindings/method.agent.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { AgentDetail, type Tab } from './AgentDetail'

notifyManager.setScheduler(queueMicrotask)

export type Call = { method: string; params: unknown[] }

export const agentFile = (name: string, over: Partial<AgentFile> = {}): AgentFile => ({
  name,
  title: name === 'theuth' ? 'theuth' : `${name[0]!.toUpperCase()}${name.slice(1)} desk`,
  reports_to: name === 'theuth' ? 'user' : 'theuth',
  model: null,
  effort: null,
  tools: null,
  mcp: null,
  budget: { type: 'none' },
  capabilities: 'Does the work.',
  paused: false,
  proposed_by: null,
  runs_in: 'any',
  isolated_memory: false,
  limits: null,
  memory: null,
  memory_effort: null,
  memory_model: null,
  profile: null,
  streams: 1,
  suggestions: false,
  subagents_exceed_parent: false,
  fallback: [],
  tail_high_bytes: null,
  tail_high_share: null,
  tail_low_bytes: null,
  tail_low_share: null,
  tail_mode: null,
  view_bytes: null,
  body: `Charter of ${name}.`,
  ...over,
})

/** research and ops overlap on files; ops adds shell, a skill, an MCP server and a single tool. */
export const PROFILES = (): ProfileSummary[] => [
  summary('research', { description: 'Reading and web', states: { files: 'included', web: 'on_request' }, token_size: 14_200 }),
  summary('ops', { description: 'Run commands', states: { files: 'on_request', shell: 'included' }, skills: ['rust'], mcp: ['mcp:github'], tools: ['grep'], token_size: 9_800 }),
  summary('minimal', { token_size: 800 }),
]

export type Engine = {
  calls: Call[]
  files: Record<string, AgentFile>
  profiles: ProfileSummary[]
  /** The engine's refusal of `agent_profiles_set`, when set. */
  refuse?: Error
  sent: (method: string) => Call[]
}

/** The engine's reads the tab makes, over the real positional `makeApi`; `agent_profiles_set` rewrites the stored file as the engine does. */
export function engine(files: AgentFile[], profiles: ProfileSummary[] = PROFILES()): Engine {
  const e: Engine = { calls: [], files: Object.fromEntries(files.map((f) => [f.name, f])), profiles, sent: (m) => e.calls.filter((c) => c.method === m) }
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      e.calls.push({ method, params })
      switch (method) {
        case 'agent_get':
          return e.files[String(params[0])] as T
        case 'agents_list':
          return Object.values(e.files).map((file): AgentSummary => ({
            file,
            status: 'idle',
            desk: null,
            error: null,
            held_wakes: 0,
            isolated_memory: false,
            open_tasks: 0,
            spent_month: 0,
            suspended: false,
          })) as T
        case 'profiles_list':
          return e.profiles as T
        case 'profile_measure': {
          const [p] = params as [Profile]
          const inc = Object.values(p.groups ?? {}).filter((s) => s === 'included').length
          const onReq = Object.values(p.groups ?? {}).filter((s) => s === 'on_request').length
          const skills = (p.skills ?? []).length
          const mcp = (p.mcp ?? []).length
          const tools = (p.tools ?? []).length
          const token_size = 2_000 + inc * 3_000 + onReq * 400 + skills * 500 + mcp * 1_000 + tools * 300
          const res: ProfileMeasureResult = {
            token_size,
            measured_bytes: token_size * 4,
            everything_size: 40_000,
            everything_measured_bytes: 160_000,
            token_model: 'claude-sonnet-4',
          }
          return res as T
        }
        case 'agent_profiles_set': {
          if (e.refuse) throw e.refuse
          const [name, p, extra, never] = params as [string, string[] | null, string[] | null, string[] | null]
          const next: AgentFile = { ...e.files[name]!, profiles: p, tools_extra: extra ?? [], never: never ?? [] }
          e.files[name] = next
          return next as T
        }
        case 'list_builtins':
          return builtinCategories() as T
        case 'list_skills':
          return skillMetas() as T
        case 'theuth_agent_model':
          return { id: 'm' } as T
        case 'theuth_agent_effort':
          return 'high' as T
        default:
          return [] as T
      }
    },
  }
  useConnection.setState({ api: makeApi(transport), discovery: legacy() })
  return e
}

export const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })

/** A ready engine that advertises exactly these methods. */
export const advertising = (...methods: string[]): Discovery => ({
  ...disconnected(),
  phase: 'ready',
  document: { methods: methods.map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
})

export type Mounted = { host: HTMLElement; unmount: () => Promise<void> }

/** AgentDetail of `name` on `tab` in its router, as the app mounts it. */
export async function mountDetail(name: string, tab: Tab): Promise<Mounted> {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root: Root = createRoot(host)
  const router = createRouter({ routeTree: createRootRoute({ component: () => h(AgentDetail, { name, tab }) }), history: createMemoryHistory() })
  await act(async () => root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(SidebarProvider, null, h(RouterProvider, { router }))))))
  return {
    host,
    async unmount() {
      await act(async () => root.unmount())
      qc.clear()
      host.remove()
    },
  }
}

/** Let queries settle. */
export async function settle(): Promise<void> {
  for (let i = 0; i < 8; i++) await act(async () => void (await Promise.resolve()))
}

export const q = <T extends HTMLElement = HTMLElement>(root: ParentNode, selector: string): T => {
  const el = root.querySelector<T>(selector)
  if (!el) throw new Error(`nothing matches ${selector}`)
  return el
}

/** The group row of the result for `id`. */
export const row = (root: ParentNode, id: string) => q(root, `[aria-label="Groups in the result"] [data-group="${id}"]`)

/** The profile checkbox of `name`. */
export const profileBox = (root: ParentNode, name: string) =>
  [...root.querySelectorAll<HTMLInputElement>('[aria-label="Profiles"][role=group] input[type=checkbox]')].find((i) => i.closest('label')?.textContent?.includes(name))!

export const chips = (root: ParentNode, label: string): string[] => [...root.querySelectorAll(`[aria-label="${label} in the result"] li`)].map((li) => li.textContent!)
