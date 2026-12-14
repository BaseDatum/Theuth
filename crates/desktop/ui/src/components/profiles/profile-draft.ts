import type { Draft } from '@/components/profiles/draft'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { ProfileDraftCard } from '@/rpc/bindings/method.roster.output'

const VALID_STATE = new Set<GroupState>(['included', 'on_request', 'off'])

function isGroupState(v: unknown): v is GroupState {
  return typeof v === 'string' && VALID_STATE.has(v as GroupState)
}

function asStringList(v: unknown): string[] {
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []
}

function asGroupMap(v: unknown, groupIds: readonly string[]): Record<string, GroupState> {
  const out: Record<string, GroupState> = {}
  for (const id of groupIds) out[id] = 'off'
  if (typeof v === 'object' && v !== null && !Array.isArray(v)) {
    for (const [k, state] of Object.entries(v)) {
      if (isGroupState(state)) out[k] = state
    }
  }
  return out
}

function isProfileDraftCard(v: unknown): v is ProfileDraftCard {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) return false
  const rec = v as Record<string, unknown>
  return (
    typeof rec.draft_id === 'string' &&
    typeof rec.name === 'string' &&
    typeof rec.token_size === 'number' &&
    typeof rec.everything_token_size === 'number' &&
    typeof rec.groups === 'object' &&
    rec.groups !== null &&
    !Array.isArray(rec.groups)
  )
}

/**
 * Extract a `ProfileDraftCard` payload from a `profile_draft` tool call.
 *
 * Accepts either:
 * 1. JSON-encoded `ProfileDraftCard` in `output` (wire/structured payload), or
 * 2. The engine's formatted receipt line (`drafted profile `<name>` (<draft_id>)... · measured <N> tokens vs <M> for Everything...`)
 *    combined with the validated `tool.args` (`name`, `description`, `groups`, `skills`, `mcp`, `tools`, `assign_to`).
 *
 * Never computes or estimates token counts: `token_size` and `everything_token_size` come strictly from the engine output.
 */
export function parseProfileDraftCard(args: unknown, output: string | undefined, groupIds: readonly string[] = []): ProfileDraftCard | null {
  if (output) {
    try {
      const parsed: unknown = JSON.parse(output)
      if (isProfileDraftCard(parsed)) {
        return {
          ...parsed,
          groups: asGroupMap(parsed.groups, groupIds),
          skills: asStringList(parsed.skills),
          mcp: asStringList(parsed.mcp),
          tools: asStringList(parsed.tools),
        }
      }
    } catch {
      // Fall through to text receipt parsing.
    }
  }

  const argObj = typeof args === 'object' && args !== null && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
  if (!output) return null

  // Matches crates/roster/src/profile_draft.rs:
  // "drafted profile `<name>` (<draft_id>)[ (built-in name: ...)|(exists: ...)][ · assign_to `<agent>`] · measured <tok> tokens vs <all> for Everything (<pct>%). ..."
  const head = /^drafted profile `([^`]+)` \(([^)]+)\)/.exec(output)
  if (!head) return null
  const name = head[1]!
  const draftId = head[2]!
  const measured = /measured (\d+) tokens vs (\d+) for Everything/.exec(output)
  if (!measured) return null
  const tokenSize = Number(measured[1])
  const everythingTokenSize = Number(measured[2])
  const assignMatch = /· assign_to `([^`]+)`/.exec(output)
  const assignFromArgs = typeof argObj.assign_to === 'string' && argObj.assign_to.trim() ? argObj.assign_to.trim() : null
  const assignTo = assignMatch ? assignMatch[1]! : assignFromArgs
  const exists = /\((?:built-in name:|exists:)/.test(output)
  const description = typeof argObj.description === 'string' && argObj.description.trim() ? argObj.description.trim() : null

  return {
    draft_id: draftId,
    name,
    description,
    groups: asGroupMap(argObj.groups, groupIds),
    skills: asStringList(argObj.skills),
    mcp: asStringList(argObj.mcp).map((m) => (m === '*' || m === 'mcp:*' ? '*' : m.startsWith('mcp:') ? m : `mcp:${m}`)),
    tools: asStringList(argObj.tools),
    assign_to: assignTo,
    exists,
    token_size: tokenSize,
    measured_bytes: 0,
    everything_token_size: everythingTokenSize,
    everything_measured_bytes: 0,
    token_model: '',
  }
}

/** Prefill the reusable Settings › Profiles editor from a `ProfileDraftCard`. */
export function draftFromDraftCard(card: ProfileDraftCard): Draft {
  return {
    name: card.name,
    description: card.description ?? '',
    groups: { ...card.groups },
    skills: [...card.skills],
    mcp: [...card.mcp],
    tools: [...card.tools],
  }
}
