// Design 255: Pure presentation-only org grouping, validation, and collapse persistence for the Agents view.
// Frozen contract stubs — implemented by L3-ui-agents-view.

import type { RemoteAgent } from '@/components/tasks/home'
import type { AgentSummary } from '@/rpc/bindings/method.roster.output'
import type { Node } from './tree'

/** Canonical group key for agents without an `org` tag. */
export const UNGROUPED_KEY = ''

/** Display label for the final section holding agents without an `org` tag. */
export const UNGROUPED_LABEL = 'Ungrouped'

/** `localStorage` key storing the JSON array of collapsed org group keys (`string[]`). */
export const ORG_COLLAPSED_KEY = 'theuth.agents-org-collapsed'

/** Maximum length of an `org` tag in Unicode scalar values (matches `roster::ORG_MAX_CHARS`). */
export const ORG_MAX_CHARS = 64

/** UI validation error when `org` contains ASCII or Unicode control characters. */
export const ERR_ORG_CONTROL_CHARS = 'Organisation cannot contain control characters.'

/** UI validation error when `org` exceeds `ORG_MAX_CHARS`. */
export const ERR_ORG_TOO_LONG = 'Organisation must be 64 characters or fewer.'

/** One collapsible section in the Agents view. */
export interface OrgGroup {
  /** Lowercase canonical key (`UNGROUPED_KEY` = `""` for Ungrouped). */
  key: string
  /** Display heading (`UNGROUPED_LABEL` = `"Ungrouped"`, or canonical org name). */
  label: string
  /** `true` only for the final Ungrouped section. */
  isUngrouped: boolean
  /** Intra-org reporting forest (depth-0 roots within this group). */
  nodes: Node[]
  /** Total number of agents in this group (recursively across `nodes`). */
  count: number
}

/** Trim whitespace; empty/null/undefined returns `null`. */
export function normalizeOrg(org: string | null | undefined): string | null {
  void org
  throw new Error('TODO: L3-ui-agents-view')
}

/** Lowercase grouping key (`UNGROUPED_KEY` when absent or blank). */
export function orgKey(org: string | null | undefined): string {
  void org
  throw new Error('TODO: L3-ui-agents-view')
}

/** Client-side validation mirroring `roster::normalize_org`; returns `null` when valid or empty. */
export function orgError(org: string | null | undefined): string | null {
  void org
  throw new Error('TODO: L3-ui-agents-view')
}

/** Normalized display org of a local or remote `Node`, or `null`. */
export function nodeOrg(node: Node): string | null {
  void node
  throw new Error('TODO: L3-ui-agents-view')
}

/** `true` when at least one local or remote agent carries a non-empty `org` tag. */
export function hasAnyOrg(agents: readonly AgentSummary[], remote: readonly RemoteAgent[] = []): boolean {
  void agents
  void remote
  throw new Error('TODO: L3-ui-agents-view')
}

/** Sorted canonical org labels across local and remote agents (for form `<datalist>` suggestions). */
export function distinctOrgs(agents: readonly AgentSummary[], remote: readonly RemoteAgent[] = []): string[] {
  void agents
  void remote
  throw new Error('TODO: L3-ui-agents-view')
}

/**
 * Group local + remote agents by case-insensitive `org` tag, preserving intra-org `reports_to` hierarchy.
 * Named org groups sort alphabetically (case-insensitive, numeric); agents without `org` land in a final
 * `"Ungrouped"` section (omitted if empty).
 */
export function groupNodesByOrg(
  agents: readonly AgentSummary[],
  remote: readonly RemoteAgent[] = [],
  self: string | null = null,
): OrgGroup[] {
  void agents
  void remote
  void self
  throw new Error('TODO: L3-ui-agents-view')
}

/** Flatten an `OrgGroup['nodes']` forest in pre-order DFS with indentation depth for table rendering. */
export function flattenGroupRows(nodes: readonly Node[]): { node: Node; depth: number }[] {
  void nodes
  throw new Error('TODO: L3-ui-agents-view')
}

/** Read persisted collapsed group keys from `localStorage`; fails safe to an empty set. */
export function loadCollapsedOrgs(): Set<string> {
  throw new Error('TODO: L3-ui-agents-view')
}

/** Persist collapsed group keys to `localStorage`; fails safe if storage is unavailable. */
export function saveCollapsedOrgs(keys: ReadonlySet<string>): void {
  void keys
  throw new Error('TODO: L3-ui-agents-view')
}

/** Return a new `Set<string>` with `key` toggled. */
export function toggleCollapsedOrg(prev: ReadonlySet<string>, key: string): Set<string> {
  void prev
  void key
  throw new Error('TODO: L3-ui-agents-view')
}
