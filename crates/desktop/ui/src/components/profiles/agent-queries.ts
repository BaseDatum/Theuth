import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import { notify } from '@/lib/notify'
import { useAction } from '@/components/settings/shared'
import { isMeasureResult, useProfileMeasureSupported } from '@/components/profiles/queries'
import { buildStackMeasurePlan, type StackInput } from '@/components/profiles/stack'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'

/** Both methods the agent's Profiles tab needs; an older engine has neither, and the tab stays hidden. */
export function useAgentProfilesSupported(): boolean {
  return useQuerySupport(['profiles_list', 'agent_profiles_set'])
}

type SetVars = { name: string; profiles: string[] | null; tools_extra: string[]; never: string[] }

/**
 * `agent_profiles_set(name, profiles, tools_extra, never)`, then refetch the roster (the agent file carries the three
 * lists). The engine rewrites the agent file, so these never go through `agent_put`. A failure is not toasted: read it
 * from `.error` and show it next to the form.
 */
export function useSetAgentProfiles(opts: { onSuccess?: () => void } = {}) {
  const api = useApi()
  return useAction((v: SetVars) => api.agent_profiles_set(v.name, v.profiles, v.tools_extra, v.never), {
    keys: [queryKeys.roster],
    onSuccess: (_, v) => {
      notify(`Saved profiles for ${v.name}`)
      opts.onSuccess?.()
    },
    onError: () => undefined,
  })
}

/**
 * The group each native tool belongs to (`list_builtins`, the cache `useGroupMeta` fills), to tell which extra tools a never
 * group removes. A tool the inventory does not list is undefined here; `undefined` instead of a function = no inventory yet.
 */
export function useToolGroups(): ((tool: string) => string | undefined) | undefined {
  const supported = useQuerySupport(['list_builtins'])
  const api = useApi()
  const { data } = useQuery({ enabled: supported, queryKey: queryKeys.builtins(null), queryFn: () => api.list_builtins(null), staleTime: 60_000 })
  return useMemo(() => {
    if (!data) return undefined
    const byTool = new Map(data.flatMap((c) => c.tools.map((t): [string, string] => [t.name, c.id])))
    return (tool) => byTool.get(tool)
  }, [data])
}

export type AgentLoadoutMeasure =
  | { mode: 'unsupported' }
  | { mode: 'loading' }
  | { mode: 'error'; message: string }
  | {
      mode: 'stacked'
      base: number
      profiles: number
      extras: number
      total: number
      everything: number
      tokenModel: string
      isEverything: boolean
      hasUnmeasuredNever: boolean
    }

/**
 * Measure an agent's effective loadout split (Base / Profiles / Extras) against Everything using engine `profile_measure`
 * calls only — never estimated locally. When the engine lacks `profile_measure`, returns `{ mode: 'unsupported' }` and makes
 * no call so the UI can show the honest fallback.
 */
export function useAgentLoadoutMeasure(input: StackInput, enabled: boolean): AgentLoadoutMeasure {
  const supported = useProfileMeasureSupported()
  const api = useApi()
  const plan = useMemo(() => buildStackMeasurePlan(input), [input])
  const key = useMemo(() => JSON.stringify(plan), [plan])

  const q = useQuery({
    enabled: enabled && supported,
    queryKey: ['agent-loadout-measure', key],
    staleTime: 30_000,
    queryFn: async () => {
      const baseRes = await api.profile_measure(plan.base)
      if (!isMeasureResult(baseRes)) return null
      if (plan.everythingCut) {
        const cutRes = await api.profile_measure(plan.everythingCut)
        if (!isMeasureResult(cutRes)) return null
        return {
          base: baseRes.token_size,
          profiles: Math.max(0, cutRes.token_size - baseRes.token_size),
          extras: 0,
          total: cutRes.token_size,
          everything: baseRes.everything_size,
          tokenModel: baseRes.token_model,
          isEverything: false,
          hasUnmeasuredNever: plan.hasUnmeasuredNever,
        }
      }
      if (input.profiles === null) {
        return {
          base: baseRes.token_size,
          profiles: Math.max(0, baseRes.everything_size - baseRes.token_size),
          extras: 0,
          total: baseRes.everything_size,
          everything: baseRes.everything_size,
          tokenModel: baseRes.token_model,
          isEverything: true,
          hasUnmeasuredNever: plan.hasUnmeasuredNever,
        }
      }
      const [profilesRes, extrasRes] = await Promise.all([
        plan.profilesOnly ? api.profile_measure(plan.profilesOnly) : Promise.resolve(baseRes),
        plan.withExtras ? api.profile_measure(plan.withExtras) : Promise.resolve(null),
      ])
      if (!isMeasureResult(profilesRes)) return null
      const finalRes = extrasRes ? (isMeasureResult(extrasRes) ? extrasRes : null) : profilesRes
      if (!finalRes) return null
      return {
        base: baseRes.token_size,
        profiles: Math.max(0, profilesRes.token_size - baseRes.token_size),
        extras: Math.max(0, finalRes.token_size - profilesRes.token_size),
        total: finalRes.token_size,
        everything: baseRes.everything_size,
        tokenModel: baseRes.token_model,
        isEverything: false,
        hasUnmeasuredNever: plan.hasUnmeasuredNever,
      }
    },
  })

  if (!supported) return { mode: 'unsupported' }
  if (!enabled || q.isPending) return { mode: 'loading' }
  if (q.isError) return { mode: 'error', message: q.error instanceof Error ? q.error.message : String(q.error) }
  if (!q.data) return { mode: 'unsupported' }
  return { mode: 'stacked', ...q.data }
}
