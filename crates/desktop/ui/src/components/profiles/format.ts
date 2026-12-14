import type { GroupState } from '@/rpc/bindings/method.agent.input'

/** The states in the order the control shows them, most permissive first. Order of strength is the reverse: off < on_request < included. */
export const GROUP_STATES: readonly GroupState[] = ['included', 'on_request', 'off']

const STATE_LABEL: Readonly<Record<GroupState, string>> = { included: 'Included', on_request: 'On request', off: 'Off' }

/** What each state means, one short line each (the Profiles screen shows them all; part B and C may show one). */
export const STATE_HELP: Readonly<Record<GroupState, string>> = {
  included: 'in the prompt from the first message',
  on_request: 'a one-line menu; loaded when the agent asks',
  off: 'not available',
}

/** `Included`, `On request` or `Off`. */
export function stateLabel(state: GroupState): string {
  return STATE_LABEL[state]
}

/**
 * The engine's token estimate as a short label: `14200` becomes `14.2k tok`, `842` `842 tok`, `1.2M tok` past a million.
 * Formatting only: the number itself is measured by the engine (`ProfileSummary.token_size`), never computed here.
 */
export function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '— tok'
  if (n < 1000) return `${Math.round(n)} tok`
  const unit = n < 1_000_000 ? ['k', 1000] : ['M', 1_000_000]
  const scaled = Math.round((n / (unit[1] as number)) * 10) / 10
  // 999_950 rounds up to 1000k: carry into M instead of printing it.
  if (unit[0] === 'k' && scaled >= 1000) return `${Math.round(scaled) / 1000}M tok`
  return `${scaled}${unit[0]} tok`
}

/**
 * Signed token delta between two engine-measured sizes (`after - before`), e.g. `+1.2k tok`, `-800 tok`, `0 tok`.
 * Formatting only: both operands come from the engine (`profile_measure` / `profiles_list`), never estimated here.
 */
export function formatTokenDelta(delta: number): string {
  if (!Number.isFinite(delta)) return '— tok'
  if (delta === 0) return '0 tok'
  const sign = delta > 0 ? '+' : '−'
  return `${sign}${formatTokens(Math.abs(delta))}`
}

/** Shared three-state chip tones: the same colours the group state control uses in Settings, cards and the Agents tab. */
export const GROUP_CHIP_STYLE: Readonly<Record<GroupState, string>> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'bg-layer-3 text-fg-secondary',
}

/**
 * A readable name for a group id (`web_search` gives `Web search`). The engine's own label wins when the caller has
 * one (`list_builtins` carries a `label` per category id): pass it as `engineLabel`.
 */
export function groupLabel(id: string, engineLabel?: string | null): string {
  if (engineLabel && engineLabel.trim()) return engineLabel.trim()
  const words = id.replace(/^cat:/, '').replace(/[_-]+/g, ' ').trim()
  return words ? words[0]!.toUpperCase() + words.slice(1) : id
}
