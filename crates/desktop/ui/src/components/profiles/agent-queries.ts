import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import { notify } from '@/lib/notify'
import { useAction } from '@/components/settings/shared'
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
