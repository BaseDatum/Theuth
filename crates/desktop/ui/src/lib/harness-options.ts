// Shared ACP harness config-option helpers (`harness_options` / `set_harness_option`, 75 §8), used by the model
// picker (`ModelMenu.tsx`), slash commands (`slash.ts`), and draft session creation (`drafts.ts`).

import type { ConfigOption } from '@/rpc/bindings/method.agent.output'

/** Query key for `harness_options(session)` (75 §8); refetched on `HarnessModelChanged` and at every turn end. */
export const harnessOptionsKey = (session: string) => ['harness-options', session] as const

/** The two options the harness picker and slash commands address: the `model` select and the `thought_level` select. */
export function harnessGroups(options: readonly ConfigOption[]): { model?: ConfigOption; effort?: ConfigOption } {
  return {
    model: options.find((o) => o.category === 'model') ?? options.find((o) => /model/i.test(o.id) || /model/i.test(o.name)),
    effort: options.find((o) => o.category === 'thought_level'),
  }
}

/** The label of `option`'s current value (its name, else the raw value); `pending` overrides it as `→ value (after this turn)`. */
export function harnessCurrent(option: ConfigOption | undefined, pending: string | undefined): string | undefined {
  if (!option) return undefined
  if (pending !== undefined) return `→ ${pending} (after this turn)`
  return option.options.find((v) => v.value === option.current)?.name ?? option.current
}

/**
 * Match a user-typed value against `option.options`: exact value, case-insensitive value, exact name, then
 * case-insensitive name. Returns `null` when nothing in `option.options` matches.
 */
export function matchHarnessOptionValue(option: ConfigOption, arg: string): string | null {
  const trimmed = arg.trim()
  if (!trimmed) return null
  const lower = trimmed.toLowerCase()
  const exactVal = option.options.find((v) => v.value === trimmed)
  if (exactVal) return exactVal.value
  const ciVal = option.options.find((v) => v.value.toLowerCase() === lower)
  if (ciVal) return ciVal.value
  const exactName = option.options.find((v) => v.name === trimmed)
  if (exactName) return exactName.value
  const ciName = option.options.find((v) => v.name.toLowerCase() === lower)
  if (ciName) return ciName.value
  return null
}

/**
 * Resolve a user-typed value against `option.options`: exact value, case-insensitive value, exact name, then
 * case-insensitive name. Falls back to `arg` verbatim so the harness itself can accept aliases or report an error.
 */
export function resolveHarnessOptionValue(option: ConfigOption, arg: string): string {
  return matchHarnessOptionValue(option, arg) ?? arg.trim()
}
