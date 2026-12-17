// An Attention item names its own one-press actions (`AttentionItem.actions`: id, label, method, params). The inbox draws
// a button per action and runs the action's `method` with the action's `params` through the app's RPC client. Only
// methods listed here can be pressed from an item: the engine's list is data, so a method this app does not know (an
// engine newer than the app) gets no button rather than a blind call.
import type { Api } from '@/rpc/bindings/client'
import type { LimitKind } from '@/rpc/bindings/method.roster.input'
import type { AttentionAction } from '@/rpc/bindings/method.roster.output'

const LIMIT_KINDS: readonly string[] = ['max_spawns_per_hour', 'max_model_calls_per_hour'] satisfies LimitKind[]

type Call = (api: Api) => Promise<unknown>

/** Per method: its named `params` turned into the typed call, or `null` when they do not fit it. */
const METHODS: Record<string, (params: Record<string, string>) => Call | null> = {
  agent_limit_lift: ({ name, limit }) => {
    if (!name || (limit !== undefined && !LIMIT_KINDS.includes(limit))) return null
    return (api) => api.agent_limit_lift(name, (limit as LimitKind | undefined) ?? null)
  },
  // The "Sign in to Microsoft 365" item: raise the desktop's sign-in window on the machine it names.
  m365_signin_show: ({ machine }) => (api) => api.m365_signin_show(machine ?? null),
}

/** The call `action` stands for, or `null` when this app cannot run it (unknown method, params that do not fit). */
export function actionCall(action: Pick<AttentionAction, 'method' | 'params'>): Call | null {
  const build = Object.hasOwn(METHODS, action.method) ? METHODS[action.method] : undefined
  return build?.(action.params ?? {}) ?? null
}

/** Whether `item` is an engine rate-limit breach (`limit:<agent>:<kind>`): its copy comes from the engine, its kind is `budget`. */
export const isLimitItem = (item: { id: string }): boolean => item.id.startsWith('limit:')

/** Whether `item` is a flag-only guardrail detector (`guardrail:<detector>:<scope>`, e.g. pacer, spawn_loop): its kind is `budget` and it names an agent, but the detector never pauses anything and spends no budget. It has no actions; the engine's `detail` says what it saw. */
export const isGuardrailItem = (item: { id: string }): boolean => item.id.startsWith('guardrail:')
