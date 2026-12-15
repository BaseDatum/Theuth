import { create } from 'zustand'
import type { Draft } from '@/components/profiles/draft'
import { useAction } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import type { GroupState, Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileDraftChoice, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'

/** Outcome recorded after the owner decides on a `profile_draft` card. */
export type ProfileDraftOutcome =
  | { kind: 'saved'; profileName: string }
  | { kind: 'saved_and_assigned'; profileName: string; agent: string }
  | { kind: 'discarded' }

/** Draft handed from a chat `ProfileDraftCard` to Settings › Profiles when the owner clicks Edit. */
export type PendingProfileDraftEdit = {
  draftId: string
  draft: Draft
  assignTo: string | null
  cardKey: string
}

/** Normalized view of a `profile_draft` tool call, combining tool output (JSON or engine text receipt) and args. */
export type ParsedProfileDraft = {
  draftId: string | null
  name: string
  description: string | null
  groups: Record<string, GroupState>
  skills: string[]
  mcp: string[]
  tools: string[]
  assignTo: string | null
  exists: boolean
  builtinClash: boolean
  /** Engine-measured token count for the drafted profile (`null` until the engine replies). */
  tokenSize: number | null
  measuredBytes: number | null
  /** Engine-measured token count for the unrestricted `Everything` profile (`null` until the engine replies). */
  everythingTokenSize: number | null
  everythingMeasuredBytes: number | null
  tokenModel: string | null
}

type ProfileDraftStoreState = {
  outcomes: Record<string, ProfileDraftOutcome>
  pendingEdit: PendingProfileDraftEdit | null
  setOutcome: (key: string, outcome: ProfileDraftOutcome) => void
  startEdit: (edit: PendingProfileDraftEdit) => void
  clearEdit: () => void
  reset: () => void
}

/**
 * Shared client state for `profile_draft` cards:
 * - `outcomes`: persists the owner's decision (`saved` / `saved_and_assigned` / `discarded`) across chat remounts
 *   and across navigating to Settings › Profiles for Edit.
 * - `pendingEdit`: single prefill handoff slot read by Settings › Profiles when opened via Edit.
 */
export const useProfileDraftStore = create<ProfileDraftStoreState>((set) => ({
  outcomes: {},
  pendingEdit: null,
  setOutcome: (key, outcome) => set((s) => ({ outcomes: { ...s.outcomes, [key]: outcome } })),
  startEdit: (edit) => set({ pendingEdit: edit }),
  clearEdit: () => set({ pendingEdit: null }),
  reset: () => set({ outcomes: {}, pendingEdit: null }),
}))

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

function isGroupState(v: unknown): v is GroupState {
  return v === 'included' || v === 'on_request' || v === 'off'
}

function readString(v: unknown): string | null {
  return typeof v === 'string' && v.trim().length > 0 ? v.trim() : null
}

function readFiniteNumber(v: unknown): number | null {
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? v : null
}

function readStringList(v: unknown): string[] {
  if (!Array.isArray(v)) return []
  return v.filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map((x) => x.trim())
}

function normalizeMcpList(items: string[]): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const raw of items) {
    const val = raw === '*' || raw === 'mcp:*' ? '*' : raw.startsWith('mcp:') ? raw : `mcp:${raw}`
    if (!seen.has(val)) {
      seen.add(val)
      out.push(val)
    }
  }
  return out
}

function readGroups(v: unknown): Record<string, GroupState> {
  if (!isRecord(v)) return {}
  const out: Record<string, GroupState> = {}
  for (const [rawKey, rawVal] of Object.entries(v)) {
    if (!isGroupState(rawVal)) continue
    const key = rawKey.trim().replace(/^cat:/, '')
    if (key) out[key] = rawVal
  }
  return out
}

function parseNonNegInt(raw: string | undefined): number | null {
  if (!raw) return null
  const n = Number.parseInt(raw, 10)
  return Number.isFinite(n) && n >= 0 ? n : null
}

/**
 * Parse a `profile_draft` tool call from its `args` and `result.output`.
 * Handles both full `ProfileDraftCard` JSON payloads and the engine's formatted text receipt
 * (`drafted profile \`name\` (pd-...) ... measured X tokens vs Y for Everything ...`),
 * plus pending calls where only `args` are available. Token numbers are strictly read from
 * the engine's output and never computed in the UI.
 */
export function parseProfileDraft(args: unknown, output: string | undefined): ParsedProfileDraft {
  const argObj = isRecord(args) ? args : {}
  const argName = readString(argObj.name) ?? ''
  const argDesc = readString(argObj.description)
  const argGroups = readGroups(argObj.groups)
  const argSkills = readStringList(argObj.skills)
  const argMcp = normalizeMcpList(readStringList(argObj.mcp))
  const argTools = readStringList(argObj.tools)
  const argAssign = readString(argObj.assign_to)

  if (typeof output === 'string' && output.trim().length > 0) {
    const trimmed = output.trim()
    if (trimmed.startsWith('{')) {
      try {
        const parsed: unknown = JSON.parse(trimmed)
        if (isRecord(parsed)) {
          const draftId = readString(parsed.draft_id)
          const name = readString(parsed.name) ?? argName
          const groups = Object.keys(readGroups(parsed.groups)).length > 0 ? readGroups(parsed.groups) : argGroups
          const skills = Array.isArray(parsed.skills) ? readStringList(parsed.skills) : argSkills
          const mcp = Array.isArray(parsed.mcp) ? normalizeMcpList(readStringList(parsed.mcp)) : argMcp
          const tools = Array.isArray(parsed.tools) ? readStringList(parsed.tools) : argTools
          return {
            draftId,
            name,
            description: readString(parsed.description) ?? argDesc,
            groups,
            skills,
            mcp,
            tools,
            assignTo: readString(parsed.assign_to) ?? argAssign,
            exists: parsed.exists === true,
            builtinClash: false,
            tokenSize: readFiniteNumber(parsed.token_size),
            measuredBytes: readFiniteNumber(parsed.measured_bytes),
            everythingTokenSize: readFiniteNumber(parsed.everything_token_size),
            everythingMeasuredBytes: readFiniteNumber(parsed.everything_measured_bytes),
            tokenModel: readString(parsed.token_model),
          }
        }
      } catch {
        // Fall through to engine text receipt parser.
      }
    }

    // Engine text receipt (`crates/roster/src/profile_draft.rs`):
    // "drafted profile `<name>` (<draft_id>)[ (exists: ...)|(built-in name: ...)][ · assign_to `<agent>`] · measured <N> tokens vs <M> for Everything (<pct>%). ..."
    const head = /drafted profile `([^`]+)` \((pd-[^)\s]+)\)/.exec(trimmed)
    const assignMatch = /assign_to `([^`]+)`/.exec(trimmed)
    const sizeMatch = /measured (\d+) tokens vs (\d+) for Everything/.exec(trimmed)
    const builtinClash = trimmed.includes('(built-in name:')
    const exists = trimmed.includes('(exists:')

    return {
      draftId: head?.[2] ?? null,
      name: head?.[1] ?? argName,
      description: argDesc,
      groups: argGroups,
      skills: argSkills,
      mcp: argMcp,
      tools: argTools,
      assignTo: assignMatch?.[1] ?? argAssign,
      exists,
      builtinClash,
      tokenSize: parseNonNegInt(sizeMatch?.[1]),
      measuredBytes: null,
      everythingTokenSize: parseNonNegInt(sizeMatch?.[2]),
      everythingMeasuredBytes: null,
      tokenModel: null,
    }
  }

  return {
    draftId: null,
    name: argName,
    description: argDesc,
    groups: argGroups,
    skills: argSkills,
    mcp: argMcp,
    tools: argTools,
    assignTo: argAssign,
    exists: false,
    builtinClash: false,
    tokenSize: null,
    measuredBytes: null,
    everythingTokenSize: null,
    everythingMeasuredBytes: null,
    tokenModel: null,
  }
}

/** Build an editor `Draft` prefilled from a parsed `profile_draft` payload. */
export function draftFromParsed(parsed: ParsedProfileDraft): Draft {
  return {
    name: parsed.name,
    description: parsed.description ?? '',
    groups: { ...parsed.groups },
    skills: [...parsed.skills],
    mcp: [...parsed.mcp],
    tools: [...parsed.tools],
  }
}

/** Convert an engine `ProfileDraftDecideResult` to a card `ProfileDraftOutcome`. */
export function outcomeFromResult(result: ProfileDraftDecideResult): ProfileDraftOutcome {
  if (result.choice === 'discard') return { kind: 'discarded' }
  const profileName = result.saved_profile ?? result.card.name
  if (result.choice === 'save_and_assign' && result.assigned_to) {
    return { kind: 'saved_and_assigned', profileName, agent: result.assigned_to }
  }
  return { kind: 'saved', profileName }
}

/** Human-readable outcome line shown after a button press. */
export function outcomeLabel(outcome: ProfileDraftOutcome, originalName?: string): string {
  switch (outcome.kind) {
    case 'saved':
      return originalName && outcome.profileName !== originalName ? `Saved as ${outcome.profileName}` : 'Saved'
    case 'saved_and_assigned':
      return originalName && outcome.profileName !== originalName
        ? `Saved as ${outcome.profileName} and assigned to ${outcome.agent}`
        : `Saved and assigned to ${outcome.agent}`
    case 'discarded':
      return 'Discarded'
  }
}

export type DecideDraftInput = {
  draftId: string
  choice: ProfileDraftChoice
  assignTo?: string | null
  edited?: Profile | null
  cardKey: string
}

/**
 * Call the generated `profile_draft_decide` RPC with exact positional params, record the outcome in
 * `useProfileDraftStore`, and invalidate `profiles_list` (and `roster` when assigned).
 * Errors are not toasted: read `.error` and render inline.
 */
export function useDecideProfileDraft(opts: { onSuccess?: (result: ProfileDraftDecideResult) => void } = {}) {
  const api = useApi()
  return useAction(
    async ({ draftId, choice, assignTo, edited }: DecideDraftInput) => {
      if (edited !== undefined) {
        return api.profile_draft_decide(draftId, choice, assignTo ?? null, edited)
      }
      if (assignTo !== undefined && assignTo !== null) {
        return api.profile_draft_decide(draftId, choice, assignTo)
      }
      return api.profile_draft_decide(draftId, choice)
    },
    {
      keys: [queryKeys.profiles, queryKeys.roster],
      onSuccess: (result, vars) => {
        const outcome = outcomeFromResult(result)
        const store = useProfileDraftStore.getState()
        store.setOutcome(vars.cardKey, outcome)
        if (vars.draftId !== vars.cardKey) store.setOutcome(vars.draftId, outcome)
        opts.onSuccess?.(result)
      },
      onError: () => undefined,
    },
  )
}
