import { useId } from 'react'
import { useQuery } from '@tanstack/react-query'
import { errorText, Row, useAction } from '@/components/settings/shared'
import { keys } from '@/components/tasks/queries'
import { Switch } from '@/components/ui/switch'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { AgentFile } from '@/rpc/bindings/method.roster.output'

/**
 * A subagent never gets more tools than its parent: its profile is intersected with the parent's tools and its risk
 * ceiling with the parent's ceiling. Three owner-only switches lift that, any one enough: harness-wide (Settings › Agent ›
 * Profiles), per session (the session menu's loadout) and per agent (the agent's Profiles tab). The engine accepts them only
 * from the owner's own press: an agent asking is refused.
 */
export const EXCEED_HELP = 'A subagent gets its parent’s tools or fewer: the profile it asks for is cut down to what the parent has, and its risk ceiling to the parent’s.'

const harnessKey = ['subagents-exceed-parent'] as const
export const sessionExceedKey = (session: string) => ['session-subagent-exceed', session] as const

/** Settings › Agent › Profiles: the harness-wide switch (`agent.subagents.exceed_parent`). Hidden on an engine without it. */
export function HarnessSubagentExceed() {
  const supported = useQuerySupport(['subagents_exceed_parent', 'set_subagents_exceed_parent'])
  const api = useApi()
  const q = useQuery({ enabled: supported, queryKey: harnessKey, queryFn: () => api.subagents_exceed_parent() })
  const set = useAction((on: boolean) => api.set_subagents_exceed_parent(on), { keys: [harnessKey], onError: () => undefined })
  if (!supported) return null
  return (
    <div data-subagent-exceed="harness" className="rounded-lg border border-border-subtle bg-layer-1 px-4">
      <Row
        label="Subagents may exceed their parent’s tools"
        description={
          <>
            {EXCEED_HELP} On: every subagent gets the full profile and ceiling it asks for. Only you can change this; agents can read it.
            {set.isError && (
              <span role="alert" className="mt-1 block text-danger">
                {errorText(set.error)}
              </span>
            )}
          </>
        }
      >
        <Switch
          aria-label="Subagents may exceed their parent’s tools"
          checked={set.isPending ? set.variables : (q.data ?? false)}
          disabled={!q.isSuccess || set.isPending}
          onCheckedChange={(on) => set.mutate(on)}
        />
      </Row>
    </div>
  )
}

/** The session menu's loadout: the per-session switch, with what already allows it (harness-wide or the agent). */
export function SessionSubagentExceed({ session }: { session: string }) {
  const supported = useQuerySupport(['session_subagent_exceed', 'set_session_subagent_exceed'])
  const api = useApi()
  const id = useId()
  const q = useQuery({ enabled: supported && !!session, queryKey: sessionExceedKey(session), queryFn: () => api.session_subagent_exceed(session) })
  const set = useAction((on: boolean) => api.set_session_subagent_exceed(session, on), { keys: [sessionExceedKey(session)], onError: () => undefined })
  if (!supported) return null
  const state = q.data
  const also = state?.harness ? 'Already allowed for every session in Settings › Agent › Profiles.' : state?.agent ? `Already allowed for agent ${state.agent}.` : null
  return (
    <div data-subagent-exceed="session" className="flex flex-col gap-1.5 border-t border-border-subtle pt-3">
      <div className="flex items-center justify-between gap-3">
        <label htmlFor={id} className="text-sm">
          Subagents may exceed this chat’s tools
        </label>
        <Switch id={id} checked={set.isPending ? set.variables : (state?.session ?? false)} disabled={!q.isSuccess || set.isPending} onCheckedChange={(on) => set.mutate(on)} />
      </div>
      <p className="text-xs text-fg-secondary">
        {EXCEED_HELP} On: subagents this chat spawns get the full profile and ceiling they ask for.
        {also && ` ${also}`}
      </p>
      {set.isError && (
        <p role="alert" className="text-xs text-danger">
          {errorText(set.error)}
        </p>
      )}
    </div>
  )
}

/** The agent's Profiles tab: the per-agent switch (`subagents_exceed_parent` in its file), saved at once. */
export function AgentSubagentExceed({ file }: { file: AgentFile }) {
  const supported = useQuerySupport(['agent_subagents_exceed_set'])
  const api = useApi()
  const id = useId()
  const set = useAction((on: boolean) => api.agent_subagents_exceed_set(file.name, on), { keys: [keys.agents, queryKeys.roster], onError: () => undefined })
  if (!supported) return null
  const on = set.isPending ? set.variables : (file.subagents_exceed_parent ?? false)
  return (
    <section aria-labelledby="ap-subagents" data-subagent-exceed="agent" className="min-w-0">
      <h4 id="ap-subagents" className="mb-3 text-sm font-semibold">
        Subagents
      </h4>
      <div className="flex items-center justify-between gap-3">
        <label htmlFor={id} className="text-sm">
          May exceed this agent’s tools
        </label>
        <Switch id={id} checked={on} disabled={set.isPending} onCheckedChange={(next) => set.mutate(next)} />
      </div>
      <p className="mt-1.5 text-xs text-fg-secondary">
        {EXCEED_HELP} On: subagents of {file.name}’s sessions get the full profile and ceiling they ask for. Only you can change this, here or in your own chat.
      </p>
      {set.isError && (
        <p role="alert" className="mt-1 text-xs text-danger">
          {errorText(set.error)}
        </p>
      )}
    </section>
  )
}
