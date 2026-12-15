import { ALL } from '@/components/profiles/pickers'
import type { GroupState, Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'

/** A profile as the editor holds it. */
export type Draft = {
  name: string
  description: string
  /** Every group the engine returned; a group missing here is off. */
  groups: Record<string, GroupState>
  /** `['*']` = all skills, `[]` = none. */
  skills: string[]
  /** `mcp:<server>` entries, or `['*']`. */
  mcp: string[]
  tools: string[]
}

export const emptyDraft = (): Draft => ({ name: '', description: '', groups: {}, skills: [], mcp: [], tools: [] })

/**
 * The editor's starting point for a listed profile. `ProfileSummary.skills` is the RESOLVED skills index, not the stored
 * entry: a profile stored as `['*']` lists every installed skill. When `installedSkills` are all in it (and there is at
 * least one), it is shown as "all skills", so saving does not freeze the set; `mcp` and `tools` come back as stored.
 */
export function draftFromSummary(s: ProfileSummary, installedSkills: readonly string[] = []): Draft {
  const resolved = new Set(s.skills)
  const all = installedSkills.length > 0 && installedSkills.every((n) => resolved.has(n))
  return { name: s.name, description: s.description ?? '', groups: { ...s.groups }, skills: all ? [ALL] : [...s.skills], mcp: [...s.mcp], tools: [...s.tools] }
}

/** The draft of what the engine stored (`profile_put`'s reply). */
export function draftFromProfile(p: Profile): Draft {
  return { name: p.name ?? '', description: p.description ?? '', groups: { ...p.groups }, skills: [...(p.skills ?? [])], mcp: [...(p.mcp ?? [])], tools: [...(p.tools ?? [])] }
}

const only = (values: string[]): string[] => (values.includes(ALL) ? [ALL] : values)

/**
 * `profile_put`'s one parameter: only groups that are not off are listed (unlisted = off, as the engine stores it);
 * an empty description is sent as `null`.
 */
export function draftToProfile(d: Draft): Profile {
  const groups: Record<string, GroupState> = {}
  for (const [id, state] of Object.entries(d.groups)) if (state !== 'off') groups[id] = state
  return { name: d.name.trim(), description: d.description.trim() || null, groups, skills: only(d.skills), mcp: only(d.mcp), tools: d.tools }
}

/** Order- and `off`-insensitive form of a draft, for the dirty check. */
export function canonical(d: Draft): string {
  const p = draftToProfile(d)
  const sorted = (v: string[] | undefined) => [...(v ?? [])].sort()
  return JSON.stringify({ name: p.name, description: p.description, groups: Object.entries(p.groups ?? {}).sort(([a], [b]) => a.localeCompare(b)), skills: sorted(p.skills), mcp: sorted(p.mcp), tools: sorted(p.tools) })
}

/** Order- and `off`-insensitive form of only the fields that affect measured prompt tokens (groups, skills, mcp, tools). */
export function loadoutCanonical(d: Draft): string {
  const p = draftToProfile(d)
  const sorted = (v: string[] | undefined) => [...(v ?? [])].sort()
  return JSON.stringify({ groups: Object.entries(p.groups ?? {}).sort(([a], [b]) => a.localeCompare(b)), skills: sorted(p.skills), mcp: sorted(p.mcp), tools: sorted(p.tools) })
}

export const NAME_MAX = 64
const NAME = /^[a-z0-9][a-z0-9_-]*$/

/** Why `name` cannot be a new profile's name, or `null` when it can (the engine's own rule: `[a-z0-9][a-z0-9_-]*`, at most 64, unique). */
export function nameProblem(name: string, existing: readonly string[]): string | null {
  const n = name.trim()
  if (!n) return 'Give the profile a name.'
  if (n.length > NAME_MAX) return `At most ${NAME_MAX} characters.`
  if (!NAME.test(n)) return 'Use lowercase letters, digits, - and _, starting with a letter or digit.'
  if (existing.includes(n)) return `A profile named “${n}” already exists.`
  return null
}

/** Pick a valid, unused profile name derived from `baseName` (e.g. `research-copy`, `research-copy-2`). */
export function suggestCopyName(baseName: string, existing: readonly string[], suffix = 'copy'): string {
  const taken = new Set(existing)
  const clean = baseName
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/^[^a-z0-9]+/, '') || 'profile'
  const build = (tail: string) => {
    const maxBase = Math.max(1, NAME_MAX - tail.length)
    return `${clean.slice(0, maxBase)}${tail}`
  }
  const first = build(`-${suffix}`)
  if (!taken.has(first)) return first
  for (let i = 2; i < 1000; i++) {
    const candidate = build(`-${suffix}-${i}`)
    if (!taken.has(candidate)) return candidate
  }
  return build(`-${Date.now()}`)
}

/** A new unsaved draft copied from an existing profile or built-in template, with a unique suggested name. */
export function duplicateDraft(s: ProfileSummary, existing: readonly string[], installedSkills: readonly string[] = [], suffix = 'copy'): Draft {
  return { ...draftFromSummary(s, installedSkills), name: suggestCopyName(s.name, existing, suffix) }
}
