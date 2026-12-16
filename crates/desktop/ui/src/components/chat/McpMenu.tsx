import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Layers, Pencil, Search, Settings2, X } from 'lucide-react'
import { useMemo, useState, type KeyboardEvent } from 'react'
import { FunctionIcon } from '@/components/icons/FunctionIcon'
import { formatTokens, profileDisplayName } from '@/components/profiles/format'
import { useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { useDrafts } from '@/lib/drafts'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { DraftToolsInput, GroupState, ToolOverrideKind } from '@/rpc/bindings/method.agent.input'
import type {
  CategorySwitchState,
  EffectiveCategorySection,
  EffectiveGroupRow,
  EffectiveMcpRow,
  SessionEffectiveTools,
  ToolEffectiveReason,
} from '@/rpc/bindings/method.agent.output'
import { useQuerySupport, useSupported } from '@/rpc/capabilities'
import { COMPOSER_ICON, COMPOSER_ICON_BOX, COMPOSER_ICON_STROKE } from './composer-icons'
import { toolsRequirements } from './requirements'
import { useToolsSheet } from './tools-sheet'

/** Filter pills in the unified tools popover header. */
export type ToolsFilter = 'all' | 'on' | 'changed' | 'off'

const FILTERS: readonly { id: ToolsFilter; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'on', label: 'On' },
  { id: 'changed', label: 'Changed' },
  { id: 'off', label: 'Off' },
]

const STATES: readonly { id: GroupState; label: string }[] = [
  { id: 'included', label: 'On' },
  { id: 'on_request', label: 'Ask' },
  { id: 'off', label: 'Off' },
]

/** Maximum off-and-unchanged MCP servers shown inline before folding into "+ N more off". */
const MAX_INLINE_OFF_MCP = 3

const REASON_META: Record<
  ToolEffectiveReason,
  { label: string; tone: 'neutral' | 'you' | 'lock' }
> = {
  profile: { label: 'profile', tone: 'neutral' },
  not_in_profile: { label: 'not in profile', tone: 'neutral' },
  you_on: { label: 'you turned on', tone: 'you' },
  you_off: { label: 'you turned off', tone: 'you' },
  you_ask: { label: 'you set to ask', tone: 'you' },
  always_on: { label: 'always on', tone: 'lock' },
  off_everywhere: { label: 'off everywhere', tone: 'lock' },
}

/** Readable label for the active profile stack in the popover header. */
export function profileHeaderTitle(data: Pick<SessionEffectiveTools, 'profiles' | 'is_everything'>): string {
  if (data.profiles.length > 0) return data.profiles.map(profileDisplayName).join(' + ')
  return data.is_everything ? 'Everything' : 'Minimal'
}

/** Build a `DraftToolsInput` payload from `useDrafts.settings` for engine-side resolution. */
export function buildDraftToolsInput(
  create: { profiles?: string[] | null; tools_extra?: string[]; never?: string[] } | undefined,
  hidden: Record<string, boolean> | undefined,
): DraftToolsInput {
  const overrides: string[] = []
  const unhidden: string[] = []
  for (const [k, v] of Object.entries(hidden ?? {})) {
    if (v) overrides.push(k)
    else unhidden.push(k)
  }
  overrides.sort()
  unhidden.sort()
  return {
    ...(create?.profiles !== undefined ? { profiles: create.profiles } : {}),
    ...(create?.tools_extra?.length ? { tools_extra: [...create.tools_extra] } : {}),
    ...(create?.never?.length ? { never: [...create.never] } : {}),
    ...(overrides.length ? { overrides } : {}),
    ...(unhidden.length ? { unhidden } : {}),
  }
}

/** Update the draft's raw override map (`useDrafts.settings.hidden`) using the engine's latest
 * `SessionEffectiveTools` snapshot; the engine then re-resolves effective state and reasons. */
export function applyDraftToolOverride(
  current: Record<string, boolean> | undefined,
  data: SessionEffectiveTools,
  kind: ToolOverrideKind,
  targetId: string,
  state: GroupState,
): Record<string, boolean> | undefined {
  const next: Record<string, boolean> = { ...(current ?? {}) }
  const drop = (...keys: string[]) => {
    for (const k of keys) delete next[k]
  }

  if (kind === 'category') {
    const cat = data.categories.find((c) => c.id === targetId)
    if (!cat) return next
    for (const g of cat.groups) {
      drop(`cat:${g.id}`, `on:cat:${g.id}`, `ask:cat:${g.id}`, ...g.tools, ...g.tools.map((t) => `on:tool:${t}`))
    }
    const tcat = `tcat:${cat.id}`
    const hasAlwaysOn = cat.groups.some((g) => g.reason === 'always_on')
    if (state === 'off') {
      if (hasAlwaysOn) {
        delete next[tcat]
        for (const g of cat.groups) {
          if (!g.locked && g.profile_state !== 'off') next[`cat:${g.id}`] = true
        }
      } else {
        next[tcat] = true
      }
    } else if (state === 'included') {
      next[tcat] = false
      for (const g of cat.groups) {
        if (!g.locked && g.profile_state !== 'included') next[`on:cat:${g.id}`] = true
      }
    } else {
      next[tcat] = false
      for (const g of cat.groups) {
        if (!g.locked && g.profile_state !== 'on_request') next[`ask:cat:${g.id}`] = true
      }
    }
  } else if (kind === 'group') {
    let foundCat: EffectiveCategorySection | undefined
    let foundRow: EffectiveGroupRow | undefined
    for (const c of data.categories) {
      const g = c.groups.find((x) => x.id === targetId)
      if (g) {
        foundCat = c
        foundRow = g
        break
      }
    }
    if (!foundCat || !foundRow || foundRow.locked) return next
    drop(
      `cat:${targetId}`,
      `on:cat:${targetId}`,
      `ask:cat:${targetId}`,
      ...foundRow.tools,
      ...foundRow.tools.map((t) => `on:tool:${t}`),
    )
    const catHidden = next[`tcat:${foundCat.id}`] === true
    if (state === 'included') {
      if (catHidden || foundRow.profile_state !== 'included') next[`on:cat:${targetId}`] = true
    } else if (state === 'on_request') {
      if (catHidden || foundRow.profile_state !== 'on_request') next[`ask:cat:${targetId}`] = true
    } else {
      if (!catHidden && foundRow.profile_state !== 'off') next[`cat:${targetId}`] = true
    }
  } else {
    const row = data.mcp_servers.find((m) => m.name === targetId)
    if (!row || row.locked) return next
    drop(
      `mcp:${targetId}`,
      `on:mcp:${targetId}`,
      `ask:mcp:${targetId}`,
      ...row.tools,
      ...row.tools.map((t) => `on:tool:${t}`),
    )
    if (state === 'included') {
      if (row.profile_state !== 'included') next[`on:mcp:${targetId}`] = true
    } else if (state === 'on_request') {
      if (row.profile_state !== 'on_request') next[`ask:mcp:${targetId}`] = true
    } else {
      if (row.profile_state !== 'off') next[`mcp:${targetId}`] = true
    }
  }
  return Object.keys(next).length > 0 ? next : undefined
}

function matchesFilter(state: GroupState, changed: boolean, filter: ToolsFilter): boolean {
  if (filter === 'all') return true
  if (filter === 'on') return state === 'included'
  if (filter === 'changed') return changed
  return state === 'off'
}

function matchesSearch(haystacks: readonly string[], query: string): boolean {
  if (!query) return true
  const q = query.toLowerCase()
  return haystacks.some((h) => h.toLowerCase().includes(q))
}

function ReasonPill({ reason }: { reason: ToolEffectiveReason }) {
  const { label, tone } = REASON_META[reason]
  return (
    <span
      data-reason={reason}
      className={cn(
        'shrink-0 rounded-full border px-1.5 py-0.5 text-[10.5px] leading-none whitespace-nowrap',
        tone === 'you' && 'border-fg-accent text-fg-accent',
        tone === 'lock' && 'border-dashed border-border text-fg-secondary',
        tone === 'neutral' && 'border-border text-fg-secondary',
      )}
    >
      {label}
    </span>
  )
}

function ThreeWayControl({
  name,
  value,
  locked,
  busy,
  lockHint,
  onChange,
}: {
  name: string
  value: GroupState
  locked: boolean
  busy: boolean
  lockHint?: string
  onChange: (state: GroupState) => void
}) {
  const disabled = locked || busy
  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>, idx: number) => {
    if (disabled) return
    const last = STATES.length - 1
    const next = {
      ArrowRight: idx === last ? 0 : idx + 1,
      ArrowDown: idx === last ? 0 : idx + 1,
      ArrowLeft: idx === 0 ? last : idx - 1,
      ArrowUp: idx === 0 ? last : idx - 1,
      Home: 0,
      End: last,
    }[e.key]
    if (next === undefined) return
    e.preventDefault()
    onChange(STATES[next]!.id)
  }

  return (
    <div
      role="radiogroup"
      aria-label={`${name} state`}
      aria-disabled={disabled || undefined}
      title={locked ? lockHint : undefined}
      className={cn(
        'inline-flex shrink-0 overflow-hidden rounded-md border border-border bg-layer-1',
        locked && 'opacity-50',
      )}
    >
      {STATES.map((st, idx) => {
        const active = value === st.id
        return (
          <button
            key={st.id}
            type="button"
            role="radio"
            aria-checked={active}
            aria-label={`${name}: ${st.label}`}
            data-state={st.id}
            disabled={disabled}
            tabIndex={active ? 0 : -1}
            onClick={() => {
              if (!active) onChange(st.id)
            }}
            onKeyDown={(e) => onKeyDown(e, idx)}
            className={cn(
              'cursor-pointer px-2 py-0.5 text-[11px] leading-snug font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-default pointer-coarse:min-h-9 pointer-coarse:px-2.5',
              idx > 0 && 'border-l border-border',
              active && st.id === 'included' && 'bg-primary text-primary-foreground',
              active && st.id === 'on_request' && 'bg-info-bg text-foreground',
              active && st.id === 'off' && 'bg-layer-2 text-foreground',
              !active && 'text-fg-secondary hover:bg-accent/60 hover:text-foreground',
            )}
          >
            {st.label}
          </button>
        )
      })}
    </div>
  )
}

function CategorySwitch({
  label,
  state,
  disabled,
  onSelect,
}: {
  label: string
  state: CategorySwitchState
  disabled: boolean
  onSelect: (next: 'included' | 'off') => void
}) {
  return (
    <div
      role="group"
      aria-label={`${label} all tools`}
      className={cn(
        'ml-auto inline-flex shrink-0 overflow-hidden rounded-md border border-border bg-layer-1',
        disabled && 'opacity-50',
      )}
    >
      <button
        type="button"
        aria-pressed={state === 'on'}
        aria-label={`${label}: all on`}
        disabled={disabled}
        onClick={() => onSelect('included')}
        className={cn(
          'cursor-pointer px-2 py-0.5 text-[11px] leading-snug font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-default pointer-coarse:min-h-9 pointer-coarse:px-2.5',
          state === 'on'
            ? 'bg-primary text-primary-foreground'
            : 'text-fg-secondary hover:bg-accent/60 hover:text-foreground',
        )}
      >
        On
      </button>
      <button
        type="button"
        aria-pressed={state === 'off'}
        aria-label={`${label}: all off`}
        disabled={disabled}
        onClick={() => onSelect('off')}
        className={cn(
          'cursor-pointer border-l border-border px-2 py-0.5 text-[11px] leading-snug font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-default pointer-coarse:min-h-9 pointer-coarse:px-2.5',
          state === 'off'
            ? 'bg-layer-2 text-foreground'
            : 'text-fg-secondary hover:bg-accent/60 hover:text-foreground',
        )}
      >
        Off
      </button>
    </div>
  )
}

export type ToolsPopoverPanelProps = {
  data?: SessionEffectiveTools
  isPending?: boolean
  error?: string | null
  busy?: boolean
  /** Set true once a change has been made while this popover is open, to surface the mid-chat prompt-cache note immediately. */
  justChanged?: boolean
  onSetOverride: (kind: ToolOverrideKind, targetId: string, state: GroupState) => void
  onReset: () => void
  onOpenSheet?: () => void
  /** Allow filling an unbounded container (e.g., dev fixture / mobile sheet) without desktop max-h clamp. */
  unbounded?: boolean
}

/** Pure presentational body of the unified composer tools popover. Driven strictly by the engine's
 * `SessionEffectiveTools` payload (never recomputes profile stacking in the client). */
export function ToolsPopoverPanel({
  data,
  isPending = false,
  error = null,
  busy = false,
  justChanged = false,
  onSetOverride,
  onReset,
  onOpenSheet,
  unbounded = false,
}: ToolsPopoverPanelProps) {
  const [query, setQuery] = useState('')
  const [filter, setFilter] = useState<ToolsFilter>('all')
  const [showAllOffMcp, setShowAllOffMcp] = useState(false)

  const trimmed = query.trim()

  const visibleCategories = useMemo(() => {
    if (!data) return []
    const out: { section: EffectiveCategorySection; groups: EffectiveGroupRow[] }[] = []
    for (const section of data.categories) {
      const catMatches = matchesSearch([section.label, section.id, section.description], trimmed)
      const groups = section.groups.filter((g) => {
        if (!matchesFilter(g.effective_state, g.changed, filter)) return false
        if (catMatches) return true
        return matchesSearch([g.label, g.id, g.description, ...g.tools], trimmed)
      })
      if (groups.length > 0) out.push({ section, groups })
    }
    return out
  }, [data, filter, trimmed])

  const { visibleMcp, hiddenOffMcpCount } = useMemo(() => {
    if (!data) return { visibleMcp: [] as EffectiveMcpRow[], hiddenOffMcpCount: 0 }
    const matched = data.mcp_servers.filter((s) => {
      if (!matchesFilter(s.effective_state, s.changed, filter)) return false
      return matchesSearch([s.name, ...s.tools, 'mcp'], trimmed)
    })
    if (filter !== 'all' || trimmed || showAllOffMcp) {
      return { visibleMcp: matched, hiddenOffMcpCount: 0 }
    }
    const activeOrChanged = matched.filter((s) => s.effective_state !== 'off' || s.changed)
    const plainOff = matched.filter((s) => s.effective_state === 'off' && !s.changed)
    if (plainOff.length <= MAX_INLINE_OFF_MCP) {
      return { visibleMcp: matched, hiddenOffMcpCount: 0 }
    }
    return {
      visibleMcp: [...activeOrChanged, ...plainOff.slice(0, MAX_INLINE_OFF_MCP)],
      hiddenOffMcpCount: plainOff.length - MAX_INLINE_OFF_MCP,
    }
  }, [data, filter, trimmed, showAllOffMcp])

  const hasAnyRows = visibleCategories.length > 0 || visibleMcp.length > 0
  const showCacheNote = Boolean(data?.has_messages && (justChanged || (data?.changes_count ?? 0) > 0))

  return (
    <div data-tools-popover="" className="flex flex-col text-[13px] text-foreground">
      {/* Header: profile summary, override banner, search, and filter pills */}
      <div className="border-b border-border-subtle px-3 pt-3 pb-2.5">
        <div className="flex items-center gap-2.5">
          <span
            aria-hidden="true"
            className="grid size-7 shrink-0 place-items-center rounded-md bg-accent/70 text-foreground"
          >
            <Layers className="size-3.5" />
          </span>
          <div className="min-w-0 flex-1">
            <div className="truncate text-[13px] leading-tight font-semibold text-foreground">
              {data ? profileHeaderTitle(data) : 'Tools'}
            </div>
            <div className="mt-0.5 text-[11.5px] leading-tight text-fg-secondary">
              Profile for this chat · fixed at start
            </div>
          </div>
        </div>

        {data && data.changes_count > 0 && (
          <div
            data-override-banner=""
            className="mt-2.5 flex items-center gap-1.5 rounded-lg border border-warning-border/40 bg-warning-bg px-2.5 py-1.5 text-[11.5px]"
          >
            <Pencil className="size-3 shrink-0 text-fg-accent" aria-hidden="true" />
            <span className="min-w-0 text-foreground">
              <strong className="font-semibold tabular-nums">
                {data.changes_count} {data.changes_count === 1 ? 'change' : 'changes'}
              </strong>{' '}
              from your profile
            </span>
            <button
              type="button"
              disabled={busy}
              onClick={onReset}
              className="ml-auto shrink-0 cursor-pointer text-fg-accent underline underline-offset-2 hover:text-fg-accent-hover disabled:opacity-50 pointer-coarse:min-h-9 pointer-coarse:px-1"
            >
              Reset to profile
            </button>
          </div>
        )}

        <div className="relative mt-2.5">
          <Search
            className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-tertiary"
            aria-hidden="true"
          />
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search tools, groups, servers…"
            aria-label="Search tools, groups, servers"
            className="w-full rounded-lg border border-border bg-layer-1 py-1.5 pr-7 pl-8 text-xs text-foreground placeholder:text-fg-tertiary outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-10 pointer-coarse:text-sm"
          />
          {query && (
            <button
              type="button"
              aria-label="Clear search"
              onClick={() => setQuery('')}
              className="absolute top-1/2 right-1.5 grid size-4 -translate-y-1/2 place-items-center rounded text-fg-tertiary hover:bg-accent hover:text-foreground pointer-coarse:size-8"
            >
              <X className="size-3" />
            </button>
          )}
        </div>

        <div role="group" aria-label="Filter tools" className="mt-2 flex flex-wrap gap-1.5">
          {FILTERS.map((f) => {
            const active = filter === f.id
            return (
              <button
                key={f.id}
                type="button"
                aria-pressed={active}
                data-filter={f.id}
                onClick={() => setFilter(f.id)}
                className={cn(
                  'cursor-pointer rounded-full border px-2.5 py-0.5 text-[11.5px] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-9 pointer-coarse:px-3',
                  active
                    ? 'border-primary bg-primary text-primary-foreground'
                    : 'border-border text-fg-secondary hover:bg-accent/60 hover:text-foreground',
                )}
              >
                {f.label}
              </button>
            )
          })}
        </div>
      </div>

      {/* Scrollable list: categories + builtin group rows, then MCP servers */}
      <div
        role="region"
        aria-label="Effective tools for this chat"
        className={cn(
          'min-h-0 flex-1 px-1.5 py-1.5',
          !unbounded && 'max-h-[min(24rem,calc(var(--visible-band,100dvh)-19rem))] overflow-y-auto overscroll-contain',
        )}
      >
        {isPending && !data && <p className="px-2.5 py-3 text-xs text-fg-tertiary">Loading…</p>}
        {error && (
          <p role="alert" className="px-2.5 py-3 text-xs break-words text-destructive">
            {error}
          </p>
        )}
        {data && !hasAnyRows && (
          <p className="px-2.5 py-4 text-center text-xs text-fg-tertiary">
            {trimmed || filter !== 'all' ? 'No matching tools or servers.' : 'No tools available.'}
          </p>
        )}

        {visibleCategories.map(({ section, groups }) => {
          const allLocked = section.groups.every((g) => g.locked)
          return (
            <section key={section.id} data-category={section.id} className="mb-1 last:mb-0">
              <div className="flex items-center gap-2 px-2 pt-2 pb-1 first:pt-1">
                <span className="text-xs font-semibold text-foreground">{section.label}</span>
                <span className="text-[11.5px] font-normal text-fg-tertiary tabular-nums">
                  {section.on_count} of {section.total_count} on
                </span>
                <CategorySwitch
                  label={section.label}
                  state={section.switch_state}
                  disabled={allLocked || busy}
                  onSelect={(next) => onSetOverride('category', section.id, next)}
                />
              </div>
              {groups.map((row) => {
                const dim = row.effective_state === 'off' && !row.changed
                const lockHint =
                  row.reason === 'always_on'
                    ? 'Always on (base tools)'
                    : 'Off everywhere (Settings › Tools)'
                return (
                  <div
                    key={row.id}
                    data-group-row={row.id}
                    className={cn(
                      'flex items-center gap-2 rounded-lg px-2 py-1.5 transition-colors hover:bg-accent/50',
                      dim && 'opacity-55',
                    )}
                  >
                    <div className="min-w-0 flex-1" title={`${row.description} (${row.tool_count} tools)`}>
                      <div className="truncate font-medium text-foreground">{row.label}</div>
                    </div>
                    <ReasonPill reason={row.reason} />
                    <ThreeWayControl
                      name={row.label}
                      value={row.effective_state}
                      locked={row.locked}
                      busy={busy}
                      lockHint={lockHint}
                      onChange={(next) => onSetOverride('group', row.id, next)}
                    />
                  </div>
                )
              })}
            </section>
          )
        })}

        {visibleMcp.length > 0 && (
          <section data-category="mcp" className="mt-1">
            <div className="flex items-center gap-2 px-2 pt-2 pb-1">
              <span className="text-xs font-semibold text-foreground">MCP servers</span>
              <span className="text-[11.5px] font-normal text-fg-tertiary tabular-nums">
                {data?.mcp_on_count ?? 0} of {data?.mcp_total_count ?? 0} on
              </span>
            </div>
            {visibleMcp.map((srv) => {
              const dim = srv.effective_state === 'off' && !srv.changed
              return (
                <div
                  key={srv.name}
                  data-mcp-row={srv.name}
                  className={cn(
                    'flex items-center gap-2 rounded-lg px-2 py-1.5 transition-colors hover:bg-accent/50',
                    dim && 'opacity-55',
                  )}
                >
                  <span
                    aria-label={srv.running ? 'Running' : 'Not running'}
                    title={srv.running ? 'Running' : `Status: ${srv.server_state}`}
                    className={cn(
                      'size-2 shrink-0 rounded-full',
                      srv.running ? 'bg-success' : 'bg-fg-tertiary/50',
                    )}
                  />
                  <div className="min-w-0 flex-1" title={`${srv.name} (${srv.tool_count} tools)`}>
                    <div className="truncate font-medium text-foreground">{srv.name}</div>
                  </div>
                  <ReasonPill reason={srv.reason} />
                  <ThreeWayControl
                    name={srv.name}
                    value={srv.effective_state}
                    locked={srv.locked}
                    busy={busy}
                    lockHint="Off everywhere (Settings › Tools › MCP)"
                    onChange={(next) => onSetOverride('mcp', srv.name, next)}
                  />
                </div>
              )
            })}
            {hiddenOffMcpCount > 0 && (
              <button
                type="button"
                onClick={() => setShowAllOffMcp(true)}
                className="w-full cursor-pointer rounded-lg px-2 py-1.5 pl-6 text-left text-xs text-fg-tertiary hover:bg-accent/50 hover:text-foreground pointer-coarse:min-h-10"
              >
                + {hiddenOffMcpCount} more off
              </button>
            )}
          </section>
        )}
      </div>

      {/* Prompt-cache note when a tool change is made after the first message */}
      {showCacheNote && (
        <div
          data-cache-note=""
          className="border-t border-border-subtle bg-warning-bg px-3 py-1.5 text-[11.5px] leading-snug text-fg-secondary"
        >
          Changing tools updates the tool list, so the next request re-reads the prompt at full price.
        </div>
      )}

      {/* Footer: tools on, tools on request, request size in tokens */}
      {data && (
        <div
          data-tools-footer=""
          className="flex items-center gap-3 border-t border-border-subtle px-3 py-2 text-[11.5px] text-fg-secondary"
        >
          <span>
            <strong className="font-semibold text-foreground tabular-nums">{data.tools_on}</strong> tools on
          </span>
          <span>
            <strong className="font-semibold text-foreground tabular-nums">{data.tools_on_request}</strong> on request
          </span>
          <span
            className="ml-auto font-mono text-foreground tabular-nums"
            title={data.token_model ? `Estimated for ${data.token_model}` : undefined}
          >
            ~{formatTokens(data.token_size)}/req
          </span>
        </div>
      )}

      {onOpenSheet && (
        <div className="border-t border-border-subtle p-1">
          <Button
            variant="ghost"
            size="sm"
            className="w-full justify-start text-xs text-fg-secondary pointer-coarse:min-h-11"
            onClick={onOpenSheet}
          >
            <Settings2 className="size-3.5" /> All tools &amp; servers…
          </Button>
        </div>
      )}
    </div>
  )
}

/** The composer's unified tools popover beside `+`: profile stack, session overrides, effective state
 * and provenance reason for every category, builtin group, and MCP server — computed by the engine. */
export function McpMenu({ session, className }: { session: string; className?: string }) {
  const api = useApi()
  const qc = useQueryClient()
  const supported = useQuerySupport(['session_effective_tools'])
  const canMutateLive = useQuerySupport(['set_session_tool_override', 'reset_session_tool_overrides'])
  const sheet = useSupported(toolsRequirements)
  const [open, setOpen] = useState(false)
  const [justChanged, setJustChanged] = useState(false)

  const draftCreate = useDrafts((s) => s.settings.create)
  const draftHidden = useDrafts((s) => s.settings.hidden)
  const isDraft = session === ''

  const draftInput = useMemo(
    () => (isDraft ? buildDraftToolsInput(draftCreate, draftHidden) : undefined),
    [isDraft, draftCreate, draftHidden],
  )
  const draftKey = useMemo(() => (isDraft ? JSON.stringify(draftInput) : undefined), [isDraft, draftInput])

  const effective = useQuery({
    enabled: supported && open,
    queryKey: queryKeys.effectiveTools(session || null, draftKey),
    queryFn: () => api.session_effective_tools(session || null, draftInput ?? null),
  })

  const invalidate = async () => {
    await Promise.all([
      qc.invalidateQueries({ queryKey: ['effective-tools'] }),
      qc.invalidateQueries({ queryKey: ['builtins'] }),
      qc.invalidateQueries({ queryKey: ['mcp'] }),
      qc.invalidateQueries({ queryKey: ['tool-categories'] }),
    ])
  }

  const overrideMutation = useAction(
    async (v: { kind: ToolOverrideKind; targetId: string; state: GroupState }) => {
      if (isDraft) {
        if (!effective.data) return null
        const next = applyDraftToolOverride(draftHidden, effective.data, v.kind, v.targetId, v.state)
        useDrafts.getState().replaceHidden(next)
        return null
      }
      if (!canMutateLive) return null
      await api.set_session_tool_override(session, v.kind, v.targetId, v.state)
      setJustChanged(true)
      await invalidate()
      return null
    },
  )

  const resetMutation = useAction(async () => {
    if (isDraft) {
      useDrafts.getState().replaceHidden(undefined)
      return null
    }
    if (!canMutateLive) return null
    await api.reset_session_tool_overrides(session)
    setJustChanged(true)
    await invalidate()
    return null
  })

  if (!supported) return null

  const busy = overrideMutation.isPending || resetMutation.isPending

  return (
    <ResponsivePopover
      open={open}
      onOpenChange={(next) => {
        setOpen(next)
        if (!next) setJustChanged(false)
      }}
      side="top"
      align="start"
      title="Tools"
      popoverClassName="w-[min(26.5rem,calc(100vw-2rem))] p-0"
      sheetBodyClassName="p-0"
      trigger={
        <Button
          variant="ghost"
          className={cn(COMPOSER_ICON_BOX, 'text-fg-secondary', className)}
          aria-label="Tools and MCP servers"
        >
          <FunctionIcon className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />
        </Button>
      }
    >
      <ToolsPopoverPanel
        data={effective.data}
        isPending={effective.isPending}
        error={effective.error?.message ?? null}
        busy={busy}
        justChanged={justChanged}
        onSetOverride={(kind, targetId, state) => overrideMutation.mutate({ kind, targetId, state })}
        onReset={() => resetMutation.mutate()}
        onOpenSheet={
          sheet
            ? () => {
                setOpen(false)
                useToolsSheet.getState().show(session, 'categories')
              }
            : undefined
        }
      />
    </ResponsivePopover>
  )
}
