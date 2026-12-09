import type { AgentFile } from '@/lib/agent-memory'
import { classifyEntry } from '@/components/profiles/stack'

/**
 * An agent's profile settings as the editor holds them. `profiles` null means no profiles: the agent runs on Everything.
 * An empty list is something else: the base tools only (`crates/tools/src/profiles.rs` `resolve_for_subject`).
 */
export type AgentProfilesDraft = {
  profiles: string[] | null
  /** Raw `tools_extra` entries: group ids, `tool:<name>` / tool names, `mcp:<server>`. */
  extra: string[]
  /** Raw `never` entries, same grammar. */
  never: string[]
}

/** The draft of what `agent_get` returned. */
export const draftOf = (f: Pick<AgentFile, 'profiles' | 'tools_extra' | 'never'>): AgentProfilesDraft => ({
  profiles: f.profiles ? [...f.profiles] : null,
  extra: [...(f.tools_extra ?? [])],
  never: [...(f.never ?? [])],
})

/** The three lists `agent_profiles_set(name, profiles, tools_extra, never)` takes, in that order. */
export const wireOf = (d: AgentProfilesDraft): [string[] | null, string[], string[]] => [d.profiles, d.extra, d.never]

const sorted = (xs: readonly string[] | null) => (xs ? [...xs].sort() : null)

/** Whether two drafts differ. The order of profiles and entries does not matter to the engine, so it does not count. */
export const changed = (a: AgentProfilesDraft, b: AgentProfilesDraft): boolean =>
  JSON.stringify([sorted(a.profiles), sorted(a.extra), sorted(a.never)]) !== JSON.stringify([sorted(b.profiles), sorted(b.extra), sorted(b.never)])

/** A list of entries split by kind; each keeps the text as stored so an untouched entry is saved back unchanged. */
export type Split = { groups: string[]; tools: string[]; mcp: string[] }

export function splitEntries(entries: readonly string[], groupIds: readonly string[]): Split {
  const out: Split = { groups: [], tools: [], mcp: [] }
  for (const raw of entries) {
    const e = classifyEntry(raw, groupIds)
    if (e?.kind === 'group') out.groups.push(raw)
    else if (e?.kind === 'mcp') out.mcp.push(raw)
    else if (e?.kind === 'tool') out.tools.push(raw)
  }
  return out
}

/** The group id an entry names, or null when it is not a group entry. */
export function groupOfEntry(raw: string, groupIds: readonly string[]): string | null {
  const e = classifyEntry(raw, groupIds)
  return e?.kind === 'group' ? e.id : null
}
