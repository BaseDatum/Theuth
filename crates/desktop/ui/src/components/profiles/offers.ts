import { NAME_MAX } from '@/components/profiles/draft'
import type { ProfileOffer, ProfileSummary } from '@/rpc/bindings/method.agent.output'

/** What the engine measured for a profile; the same three fields `profiles_list` carries. */
export type OfferMeasure = Pick<ProfileSummary, 'token_size' | 'measured_bytes' | 'token_model'>

/** `plugin:<name>` / `mcp:<server>` (`ProfileOffer.source`) split into what proposed it and its name. */
export function parseSource(source: string): { kind: 'plugin' | 'mcp' | 'other'; name: string } {
  const i = source.indexOf(':')
  const kind = i < 0 ? '' : source.slice(0, i)
  if (kind === 'plugin' || kind === 'mcp') return { kind, name: source.slice(i + 1) }
  return { kind: 'other', name: source }
}

/** The name the profile would get: the offer's own (the engine fills in one when a plugin or server left it blank). */
export const offerName = (offer: ProfileOffer): string => offer.profile.name

/**
 * `<name>-2`, `<name>-3`, … : the first that is not in `existing` and fits the engine's name rule (at most `NAME_MAX`).
 * Only a suggestion; the engine still decides on accept.
 */
export function freeName(name: string, existing: readonly string[]): string {
  const taken = new Set(existing)
  for (let n = 2; ; n++) {
    const suffix = `-${n}`
    const candidate = `${name.trim().slice(0, NAME_MAX - suffix.length)}${suffix}`
    if (!taken.has(candidate)) return candidate
  }
}

/**
 * Whether an accept refusal is a name clash (a built-in or an existing profile): the engine's messages are
 * "`x` collides with a built-in profile; pass a different `name`…" and "user profile `x` already exists; pass a different `name`…"
 * (`crates/tools/src/profile_offers.rs`). The engine has no error code for it; any other failure just shows its message.
 */
export function isNameClash(message: string): boolean {
  return /collides with a built-in profile|already exists/.test(message)
}
