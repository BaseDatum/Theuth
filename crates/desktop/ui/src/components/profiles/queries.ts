import { useMemo } from 'react'
import { keepPreviousData, useQuery, useQueryClient } from '@tanstack/react-query'
import { useAction } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import { METHODS } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileOffer } from '@/rpc/bindings/method.agent.output'
import type { ProfileDraftChoice } from '@/rpc/bindings/method.roster.input'
import type { ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'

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

/** Newest offer first; the id breaks a tie so the order never flickers between refetches. */
const newestFirst = (offers: ProfileOffer[]): ProfileOffer[] => [...offers].sort((a, b) => b.offered_at_ms - a.offered_at_ms || a.id.localeCompare(b.id))

/** How often the Attention page re-reads the offers while it is mounted (a plugin can be installed outside this window). */
export const OFFERS_POLL_MS = 30_000

/**
 * `profile_offers_list()`: the pending suggested profiles, newest first. Nothing in them is applied until accepted.
 * `live` (the Attention page): refetch on mount, on window focus and every `OFFERS_POLL_MS`; the engine publishes no
 * offer event, so plugin / MCP install events invalidate the same key (`lib/rpc.ts`). Off on an engine without it.
 */
export function useProfileOffers({ live = false }: { live?: boolean } = {}) {
  const supported = useQuerySupport(['profile_offers_list'])
  const api = useApi()
  return useQuery({
    enabled: supported,
    queryKey: queryKeys.profileOffers,
    queryFn: () => api.profile_offers_list(),
    select: newestFirst,
    ...(live ? { refetchOnMount: 'always' as const, refetchOnWindowFocus: 'always' as const, refetchInterval: OFFERS_POLL_MS } : {}),
  })
}

/** Take an offer out of the cached list now; the invalidation that follows confirms it. */
function dropOffer(qc: ReturnType<typeof useQueryClient>, id: string) {
  qc.setQueryData<ProfileOffer[]>(queryKeys.profileOffers, (old) => old?.filter((o) => o.id !== id))
}

/**
 * `profile_offer_accept(id, name)`: creates the profile (the `profile_put` path; `name` renames it), then refetches both
 * `profile_offers_list` and `profiles_list`. The engine refuses a name that is a built-in or an existing profile and keeps
 * the offer pending: read the message from `.error`, it is not toasted.
 */
export function useAcceptOffer() {
  const api = useApi()
  const qc = useQueryClient()
  return useAction(({ id, name }: { id: string; name: string | undefined }) => api.profile_offer_accept(id, name), {
    keys: [queryKeys.profileOffers, queryKeys.profiles],
    onSuccess: (_, { id }) => dropOffer(qc, id),
    onError: () => undefined,
  })
}

/** `profile_offer_dismiss(id)`: the offer goes and the same source + content is never offered again; no profile changes. Not toasted. */
export function useDismissOffer() {
  const api = useApi()
  const qc = useQueryClient()
  return useAction((id: string) => api.profile_offer_dismiss(id), {
    keys: [queryKeys.profileOffers],
    onSuccess: (_, id) => dropOffer(qc, id),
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

/** Whether the connected engine supports measuring an unsaved profile (`profile_measure`). */
export function useProfileMeasureSupported(): boolean {
  const api = useApi()
  const supported = useQuerySupport(['profile_measure'])
  return supported && typeof api.profile_measure === 'function'
}

/**
 * `profile_measure(profile)`: engine-measured token size of an unsaved profile against `Everything`,
 * computed from an actually assembled request. Never estimates in the UI.
 */
export function useProfileMeasure(profile: Profile | null, enabled = true) {
  const supported = useProfileMeasureSupported()
  const api = useApi()
  const key = useMemo(() => (profile ? JSON.stringify(profile) : null), [profile])
  return useQuery({
    enabled: supported && enabled && profile !== null,
    queryKey: ['profile-measure', key] as const,
    queryFn: () => api.profile_measure(profile!),
    placeholderData: keepPreviousData,
    staleTime: 30_000,
    retry: false,
  })
}

/** Whether the bindings and connected engine support `profile_draft` / `profile_draft_decide`. */
export function useProfileDraftSupported(): boolean {
  const supported = useQuerySupport(['profile_draft_decide'])
  return (METHODS as readonly string[]).includes('profile_draft_decide') && supported
}

export type ProfileDraftDecideVars = {
  draftId: string
  choice: ProfileDraftChoice
  assignTo?: string | null
  edited?: Profile | null
}

/**
 * `profile_draft_decide(draft_id, choice, assign_to, edited)`: save, save & assign, or discard a drafted profile.
 * Invalidates both `profiles_list` and the agent roster when saved. Failures stay inline (not toasted).
 */
export function useProfileDraftDecide(opts: { onSuccess?: (result: ProfileDraftDecideResult) => void } = {}) {
  const api = useApi()
  return useAction(
    (v: ProfileDraftDecideVars) => api.profile_draft_decide(v.draftId, v.choice, v.assignTo ?? null, v.edited ?? null),
    {
      keys: [queryKeys.profiles, queryKeys.roster],
      onSuccess: opts.onSuccess,
      onError: () => undefined,
    },
  )
}

/**
 * Map of `profileName -> sorted agent names` holding that profile (from `agents_list`).
 * Gracefully empty when `agents_list` is unavailable or fails so the Profiles screen never breaks on minimal engines.
 */
export function useProfileAgents(): ReadonlyMap<string, readonly string[]> {
  const api = useApi()
  const supported = useQuerySupport(['agents_list']) && typeof api.agents_list === 'function'
  const q = useQuery({
    enabled: supported,
    queryKey: queryKeys.roster,
    queryFn: () => api.agents_list(),
    staleTime: 30_000,
    retry: false,
  })
  return useMemo(() => {
    const byProfile = new Map<string, string[]>()
    for (const a of q.data ?? []) {
      const profiles = a.file.profiles
      if (!profiles || profiles.length === 0) continue
      for (const name of profiles) {
        const list = byProfile.get(name) ?? []
        if (!list.includes(a.file.name)) list.push(a.file.name)
        byProfile.set(name, list)
      }
    }
    for (const list of byProfile.values()) list.sort((a, b) => a.localeCompare(b))
    return byProfile
  }, [q.data])
}
