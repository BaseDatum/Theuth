/**
 * Single adapter registry for the unified Library view (`/library`).
 *
 * How to add a new Library source:
 * 1. Create a new adapter file in `./sources/<name>.ts` exporting a `LibrarySource` object.
 *    - Put capability gating and data fetching inside `useRows(ctx)`.
 *    - ALWAYS call React hooks (`useQuerySupport`, `useQuery`, `useState`, `useMemo`, ...)
 *      unconditionally inside `useRows(ctx)` (never short-circuit `&& useQuerySupport(...)`);
 *      pass `enabled` flags to queries and guard results with booleans afterwards.
 *    - Multiple sources may share the same `type` (e.g. live terminals + terminal history both
 *      using `type: 'terminal'` with distinct `sub` values such as `'live'` and `'history'`).
 *      They automatically merge into one type chip with combined counts and unioned `subTypes`.
 *    - Never register a source with `type: 'secret'` or `'secrets'` — secrets stay on `/secrets`.
 * 2. Import your adapter below and add ONE entry to `librarySources`.
 *    Chips, counts, `type:` / `sub:` omnibox parsing & suggestions, icons, and row opening all
 *    derive automatically from `librarySources`.
 */

import type { QueryClient } from '@tanstack/react-query'
import type { LucideIcon } from 'lucide-react'
import type { AttachRef } from '@/lib/attach'
import type { useApi } from '@/lib/rpc'
import type { Discovery } from '@/rpc/discovery'
import type { LibraryNavigate } from './origin'
import { artifactsSource } from './sources/artifacts'
import { asksSource } from './sources/asks'
import { boardsSource } from './sources/boards'
import { briefsSource } from './sources/briefs'
import { decksSource } from './sources/decks'
import { knowledgeSource } from './sources/knowledge'
import { meetingsSource } from './sources/meetings'
import { notebooksSource } from './sources/notebooks'
import { notesSource } from './sources/notes'
import { skillsSource } from './sources/skills'
import { terminalsSource } from './sources/terminals'
import { terminalHistorySource } from './sources/terminalHistory'
import { webArchivesSource } from './sources/webArchives'
import { whiteboardsSource } from './sources/whiteboards'

/** Normalized row produced by a `LibrarySource` and rendered in the unified Library list. */
export interface LibraryRow {
  /** Underlying item identifier. */
  id: string
  /** Canonical source type (e.g. `'note'`, `'artifact'`, `'terminal'`). */
  type: string
  /** Optional sub-type identifier used for `sub:` filtering and row pill display (e.g. `'live'`, `'history'`). */
  sub?: string
  /** Display title (matched case-insensitively by free-text search). */
  title: string
  /** Optional project name (omitted when unassigned). */
  project?: string
  /** Last updated / created timestamp in Unix ms (`0` when unknown, e.g. skills). */
  updatedAt: number
  /** Optional status badge / pill text (e.g. `'active'`, `'running'`, `'always'`). */
  badge?: string
  /** Handler invoked when the user clicks the row or chooses Open. */
  open: () => void
  /** Optional globally unique key across all sources (defaults to `${type}:${sub ? `${sub}:` : ''}${id}`). */
  key?: string
  /** Optional compact metadata line (size, section count, duration, bullets preview, etc.). */
  meta?: string | null
  /** Optional status tone for the badge pill (`'live'` | `'warn'` | `'error'`). */
  statusTone?: 'live' | 'warn' | 'error' | null
  /** Optional tags associated with the item. */
  tags?: readonly string[]
  /** Optional handler for "Open in new window" when popout windows are supported. */
  popout?: () => void
  /** Optional attachment reference for "Attach to chat…". */
  attachRef?: AttachRef | null
  /** Optional direct delete handler (including query cache invalidation). */
  onDelete?: () => Promise<void>
  /** When true, replaces the row's type icon with a spinner (e.g. launching a node shell). */
  busy?: boolean
  /** When set, shows a "Copy ID" overflow action that copies `row.id` and toasts this message. */
  copyIdToast?: string
  /** Optional underlying source payload retained for inspection/tests. */
  raw?: unknown
}

export interface LibrarySubType {
  /** Machine sub-type value matched against `row.sub` (e.g. `'live'`, `'history'`). */
  value: string
  /** Human-readable label shown in sub-type pills and suggestions (e.g. `'Live'`, `'History'`). */
  label: string
}

export interface LibrarySourceContext {
  /** True when this source's type chip/token is selected OR no type filter is active (All view). */
  active: boolean
  /** True only when this source's type chip/token is explicitly selected (useful for lazy RPCs). */
  typeSelected: boolean
  /** Currently active `sub:` filter values (empty when unfiltered). */
  activeSubs: ReadonlySet<string>
  /** Session ID -> trimmed project name map (e.g. used to attach projects to session artifacts). */
  projectsBySession: ReadonlyMap<string, string>
  /** RPC discovery state for capability gating (`supports(ctx.discovery, ...)`). */
  discovery: Discovery
  /** RPC API client. */
  api: ReturnType<typeof useApi>
  /** React Query client (for cache invalidation on delete). */
  queryClient: QueryClient
  /** Router navigation function for `row.open()`. */
  navigate: LibraryNavigate
  /** Whether popout windows are supported in this environment. */
  canPopout: boolean
}

export interface LibrarySourceResult {
  rows: LibraryRow[]
  loading: boolean
  error?: unknown
  /** Whether this source's backend capabilities are currently available (defaults to `true`). */
  available?: boolean
  /** True while background refetching (defaults to `false`). */
  fetching?: boolean
  /** Optional inline footer loading notice (e.g. lazy mesh terminal discovery). */
  loadingNotice?: string | null
}

/**
 * Adapter describing one Library data source.
 * Register instances in `librarySources` below; `useLibraryItems`, `libraryFilter`, and
 * `UnifiedLibrary` derive everything from that single array.
 */
export interface LibrarySource {
  type: string
  label: string
  /** Singular label for row pills and icon tooltips (defaults to `label`). */
  singular?: string
  icon: LucideIcon
  /** Optional Tailwind tint classes for row icon badges. */
  tint?: string
  /** Optional `type:<alias>` shortcuts accepted by the omnibox parser. */
  aliases?: readonly string[]
  /** When true, rows from this source are harness-wide and never filtered out by the active Space lens. */
  global?: boolean
  subTypes?: { value: string; label: string }[]
  useRows(ctx: LibrarySourceContext): LibrarySourceResult
}

/** Stable globally unique key for a `LibraryRow`. */
export function rowKey(row: Pick<LibraryRow, 'key' | 'type' | 'sub' | 'id'>): string {
  if (row.key) return row.key
  return row.sub ? `${row.type}:${row.sub}:${row.id}` : `${row.type}:${row.id}`
}

/**
 * Ordered registry of every non-secret Library source.
 * `useLibraryItems` iterates this array unconditionally in fixed order (Rules of Hooks).
 * To add a new source (e.g. terminal history), append one entry here.
 */
export const librarySources: LibrarySource[] = [
  artifactsSource,
  webArchivesSource,
  knowledgeSource,
  skillsSource,
  notesSource,
  boardsSource,
  whiteboardsSource,
  decksSource,
  terminalsSource,
  terminalHistorySource,
  notebooksSource,
  asksSource,
  meetingsSource,
  briefsSource,
]
