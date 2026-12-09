import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useAction } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Profile } from '@/rpc/bindings/method.agent.input'

/** Whether the connected engine has profiles (`profiles_list`). Older engines do not: hide the feature, do not call. */
export function useProfilesSupported(): boolean {
  return useQuerySupport(['profiles_list'])
}

/** `profiles_list()`: every saved profile, its resolved groups and the engine-measured token size. Disabled on an engine without it. */
export function useProfiles() {
  const supported = useProfilesSupported()
  const api = useApi()
  return useQuery({ enabled: supported, queryKey: queryKeys.profiles, queryFn: () => api.profiles_list() })
}

/**
 * `profile_put(profile)`: create or replace one profile, then refetch `profiles_list` (the token size is re-measured by
 * the engine on every list). A failure is NOT toasted: read it from `.error` and show it next to the form.
 */
export function usePutProfile(opts: { onSuccess?: (saved: Profile) => void } = {}) {
  const api = useApi()
  return useAction((profile: Profile) => api.profile_put(profile), {
    keys: [queryKeys.profiles],
    onSuccess: opts.onSuccess,
    onError: () => undefined,
  })
}

/** `profile_delete(name)`, then refetch `profiles_list`. A failure is not toasted: read it from `.error`. */
export function useDeleteProfile(opts: { onSuccess?: (name: string) => void } = {}) {
  const api = useApi()
  return useAction((name: string) => api.profile_delete(name), {
    keys: [queryKeys.profiles],
    onSuccess: (_, name) => opts.onSuccess?.(name),
    onError: () => undefined,
  })
}

/** What the engine says about its tool groups: `list_builtins` categories carry the same ids as a profile's `groups`. */
export type GroupMeta = {
  /** Display order of the engine's catalog; a profile's own key order is alphabetical. */
  order: readonly string[]
  labels: Readonly<Record<string, string>>
  descriptions: Readonly<Record<string, string>>
  /** Registered tools per group. */
  toolCounts: Readonly<Record<string, number>>
}

const NO_META: GroupMeta = { order: [], labels: {}, descriptions: {}, toolCounts: {} }

/** The engine's own label, one-line description and tool count per group id (`list_builtins(null)`); empty while loading or on an engine without it. */
export function useGroupMeta(): GroupMeta {
  const supported = useQuerySupport(['list_builtins'])
  const api = useApi()
  const { data } = useQuery({ enabled: supported, queryKey: queryKeys.builtins(null), queryFn: () => api.list_builtins(null), staleTime: 60_000 })
  return useMemo(
    () =>
      data
        ? {
            order: data.map((c) => c.id),
            labels: Object.fromEntries(data.map((c) => [c.id, c.label])),
            descriptions: Object.fromEntries(data.map((c) => [c.id, c.description])),
            toolCounts: Object.fromEntries(data.map((c) => [c.id, c.tools.length])),
          }
        : NO_META,
    [data],
  )
}

/** The group ids to edit, in the engine's catalog order: every id any profile resolved, then the catalog's own ids. */
export function groupIds(seen: readonly string[], meta: GroupMeta): string[] {
  const all = new Set([...seen, ...meta.order])
  const rank = (id: string) => {
    const i = meta.order.indexOf(id)
    return i < 0 ? meta.order.length : i
  }
  return [...all].sort((a, b) => rank(a) - rank(b) || a.localeCompare(b))
}

/** Option lists for the pickers; `names` is `undefined` until the engine answered (or when it cannot). */
export type Options = { names: string[] | undefined; loading: boolean }

/** Installed skill names (`list_skills`). */
export function useSkillOptions(): Options {
  const supported = useQuerySupport(['list_skills'])
  const api = useApi()
  const q = useQuery({ enabled: supported, queryKey: queryKeys.skills, queryFn: () => api.list_skills() })
  const names = useMemo(() => q.data?.map((s) => s.name), [q.data])
  return { names, loading: supported && q.isPending }
}

/** Configured MCP server names (`list_mcp`), without the `mcp:` prefix a profile stores. */
export function useMcpOptions(): Options {
  const supported = useQuerySupport(['list_mcp'])
  const api = useApi()
  const q = useQuery({ enabled: supported, queryKey: queryKeys.mcp(null), queryFn: () => api.list_mcp(null) })
  const names = useMemo(() => q.data?.map((s) => s.name), [q.data])
  return { names, loading: supported && q.isPending }
}

/** Every registered tool name (`list_tools`). */
export function useToolOptions(): Options {
  const supported = useQuerySupport(['list_tools'])
  const api = useApi()
  const q = useQuery({ enabled: supported, queryKey: queryKeys.listTools, queryFn: () => api.list_tools(), staleTime: 60_000 })
  const names = useMemo(() => q.data?.map((t) => t.name).sort(), [q.data])
  return { names, loading: supported && q.isPending }
}
