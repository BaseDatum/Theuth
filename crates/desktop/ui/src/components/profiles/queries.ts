import { useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useAction } from '@/components/settings/shared'
import { draftToProfile, loadoutCanonical, type Draft } from '@/components/profiles/draft'
import { queryKeys, useApi } from '@/lib/rpc'
import { METHODS } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileMeasureResult, ProfileOffer } from '@/rpc/bindings/method.agent.output'

/** Whether the generated wire bindings include the profile_draft flow (`profile_draft_decide`). */
export const HAS_PROFILE_DRAFT_BINDING = (METHODS as readonly string[]).includes('profile_draft_decide')

/** Whether the connected engine has profiles (`profiles_list`). Older engines do not: hide the feature, do not call. */
export function useProfilesSupported(): boolean {
  return useQuerySupport(['profiles_list'])
}

/** Whether both the wire bindings and the connected engine support `profile_draft`. */
export function useProfileDraftSupported(): boolean {
  const supported = useQuerySupport(['profile_draft_decide'])
  return HAS_PROFILE_DRAFT_BINDING && supported
}

/** Debounce delay before sending `profile_measure` after a profile edit. */
export const PROFILE_MEASURE_DEBOUNCE_MS = 200

/** Whether the connected engine supports `profile_measure`. */
export function useProfileMeasureSupported(): boolean {
  const supported = useQuerySupport(['profile_measure'])
  const api = useApi()
  return supported && typeof api.profile_measure === 'function'
}

export function isMeasureResult(value: unknown): value is ProfileMeasureResult {
  if (!value || typeof value !== 'object') return false
  const v = value as Record<string, unknown>
  return typeof v.token_size === 'number' && Number.isFinite(v.token_size) && typeof v.everything_size === 'number' && Number.isFinite(v.everything_size)
}

export type LiveMeasure = {
  supported: boolean
  active: boolean
  pending: boolean
  result: ProfileMeasureResult | undefined
  /** Delta from the previous completed measurement in this editing session, when available. */
  stepDelta: number | null
  error: unknown
}

/**
 * Debounced `profile_measure(profile)` for the editor: measures any unsaved loadout change (groups, skills, mcp, tools)
 * against the engine before Save, never estimating locally. Rapid edits coalesce into one RPC and stale replies are dropped.
 */
export function useDebouncedProfileMeasure(draft: Draft, baseline: Draft, baseTokens: number | undefined): LiveMeasure {
  const supported = useProfileMeasureSupported()
  const api = useApi()
  const draftKey = useMemo(() => loadoutCanonical(draft), [draft])
  const baseKey = useMemo(() => loadoutCanonical(baseline), [baseline])
  const changed = draftKey !== baseKey
  const active = supported && changed
  const [state, setState] = useState<{ pending: boolean; result: ProfileMeasureResult | undefined; stepDelta: number | null; error: unknown }>({
    pending: false,
    result: undefined,
    stepDelta: null,
    error: undefined,
  })
  const latestDraft = useRef(draft)
  latestDraft.current = draft
  const prevTokens = useRef<number | undefined>(baseTokens)
  const reqSeq = useRef(0)

  useEffect(() => {
    prevTokens.current = baseTokens
  }, [baseTokens, baseKey])

  useEffect(() => {
    if (!active) {
      reqSeq.current++
      prevTokens.current = baseTokens
      setState({ pending: false, result: undefined, stepDelta: null, error: undefined })
      return
    }
    const seq = ++reqSeq.current
    setState((s) => ({ ...s, pending: true, error: undefined }))
    const timer = setTimeout(() => {
      void api
        .profile_measure(draftToProfile(latestDraft.current))
        .then((res) => {
          if (reqSeq.current !== seq) return
          if (!isMeasureResult(res)) {
            setState((s) => ({ ...s, pending: false }))
            return
          }
          const step = prevTokens.current !== undefined ? res.token_size - prevTokens.current : null
          prevTokens.current = res.token_size
          setState({ pending: false, result: res, stepDelta: step, error: undefined })
        })
        .catch((err: unknown) => {
          if (reqSeq.current !== seq) return
          setState((s) => ({ ...s, pending: false, error: err }))
        })
    }, PROFILE_MEASURE_DEBOUNCE_MS)
    return () => clearTimeout(timer)
  }, [active, draftKey, api, baseTokens])

  return { supported, active, ...state }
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

export type ProfileHolder = { name: string; title: string }

/**
 * Agents holding each profile (`agents_list`), keyed by profile name. Root `theuth` has `profiles: null` (Everything)
 * and never holds a named profile. Disabled on engines without `agents_list`.
 */
export function useProfileHolders(): { byProfile: ReadonlyMap<string, ProfileHolder[]>; loaded: boolean } {
  const supported = useQuerySupport(['agents_list'])
  const api = useApi()
  const hasMethod = typeof api.agents_list === 'function'
  const q = useQuery({
    enabled: supported && hasMethod,
    queryKey: queryKeys.roster,
    queryFn: () => api.agents_list(),
  })
  const byProfile = useMemo(() => {
    const map = new Map<string, ProfileHolder[]>()
    for (const agent of q.data ?? []) {
      const profiles = agent.file.profiles
      if (!profiles) continue
      const holder: ProfileHolder = { name: agent.file.name, title: agent.file.title || agent.file.name }
      for (const name of profiles) {
        const list = map.get(name)
        if (list) list.push(holder)
        else map.set(name, [holder])
      }
    }
    for (const list of map.values()) list.sort((a, b) => a.name.localeCompare(b.name))
    return map
  }, [q.data])
  return { byProfile, loaded: supported && hasMethod && q.isSuccess }
}
