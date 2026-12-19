import { useMemo, type ReactNode } from 'react'
import { cn } from 'cn'
import { errorText } from '@/components/settings/shared'
import { groupLabel, stateLabel } from '@/components/profiles/format'
import { groupIds, useGroupMeta } from '@/components/profiles/queries'
import { SessionSubagentExceed } from '@/components/profiles/SubagentExceed'
import { Button } from '@/components/ui/button'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { SessionLoadoutInfo } from '@/rpc/bindings/method.agent.output'
import { loadoutLabel, useLoadoutSupported, useSessionLoadout } from './queries'

export const LOCKED_REASON = 'This chat always runs on Everything'

/** The copy next to the restart action. */
export const APPLY_NOTE = 'A change applies from the next session: this chat keeps its loadout as is. Restart starts a new chat on the profiles you pick and archives this one.'

const STATE_STYLE: Record<GroupState, string> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'text-fg-secondary ring-1 ring-inset ring-border',
}

/** A wall-clock time for a unix-ms stamp; the `<time>` element carries the exact instant. */
export function When({ ms }: { ms: number }) {
  const d = new Date(ms)
  const text = Number.isNaN(d.getTime()) ? '—' : d.toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' })
  return Number.isNaN(d.getTime()) ? <span>{text}</span> : <time dateTime={d.toISOString()}>{text}</time>
}

function Chips({ values, label }: { values: readonly string[]; label: string }) {
  return (
    <ul aria-label={label} className="flex min-w-0 flex-wrap gap-1.5">
      {values.map((v) => (
        <li key={v} className="max-w-full truncate rounded-full border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-xs text-fg-primary" title={v}>
          {v}
        </li>
      ))}
    </ul>
  )
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex min-w-0 flex-col gap-1.5">
      <h3 className="text-[11px] font-medium tracking-wide text-fg-tertiary uppercase">{title}</h3>
      {children}
    </section>
  )
}

const None = ({ children = 'None' }: { children?: string }) => <p className="text-[13px] text-fg-secondary">{children}</p>

/** What a loadout says, read-only. `info` is the engine's reply; the labels come from the engine's own group catalog. */
export function LoadoutBody({ info }: { info: SessionLoadoutInfo }) {
  const { loadout, events } = info
  const meta = useGroupMeta()
  const ids = useMemo(() => groupIds(Object.keys(loadout.groups), meta), [loadout.groups, meta])
  const label = (id: string) => groupLabel(id, meta.labels[id])
  // The event log adds a detail line to a load; the loadout's own list is the one source of which loads there were.
  const detail = new Map(events.filter((e) => e.detail).map((e) => [`${e.group_name}@${e.loaded_at_ms}`, e.detail as string]))
  const anyOnRequest = ids.some((id) => loadout.groups[id] === 'on_request')
  const never = loadout.never_groups.length + loadout.never_tools.length + loadout.never_mcp.length > 0 || loadout.never_all_mcp

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-col gap-1.5">
        {loadout.is_everything ? (
          <p className="text-sm font-medium">This chat runs on Everything</p>
        ) : loadout.profiles.length > 0 ? (
          <>
            <p className="text-[13px] text-fg-secondary">Started with {loadout.profiles.length === 1 ? 'this profile' : 'these profiles, stacked'}</p>
            <Chips values={loadout.profiles} label="Profiles" />
          </>
        ) : (
          <p className="text-sm font-medium">A restricted loadout, not from a saved profile</p>
        )}
        <p className="text-xs text-fg-tertiary">
          {loadout.is_everything ? 'Every tool group, skill and MCP server is available. ' : ''}Frozen at <When ms={loadout.frozen_at_ms} />; it does not change for the rest of this chat.
        </p>
      </div>

      {!loadout.is_everything && (
        <Section title="Tool groups">
          <ul className="flex flex-col divide-y divide-border-subtle rounded-lg border border-border-subtle">
            {ids.map((id) => {
              const state = loadout.groups[id] ?? 'off'
              return (
                <li key={id} data-group={id} className="flex min-w-0 items-center justify-between gap-3 px-3 py-1.5 text-sm">
                  <span className="min-w-0 truncate" title={meta.descriptions[id]}>{label(id)}</span>
                  <span data-state={state} className={cn('shrink-0 rounded-md px-2 py-0.5 text-xs font-medium', STATE_STYLE[state])}>
                    {stateLabel(state)}
                  </span>
                </li>
              )
            })}
          </ul>
        </Section>
      )}

      {(loadout.loaded_on_request.length > 0 || (!loadout.is_everything && anyOnRequest)) && (
        <Section title="Loaded on request">
          {loadout.loaded_on_request.length === 0 ? (
            <None>Nothing loaded yet. On-request groups load when the agent asks.</None>
          ) : (
            <ul className="flex flex-col gap-1">
              {loadout.loaded_on_request.map((e) => (
                <li key={`${e.group}@${e.loaded_at_ms}`} data-loaded={e.group} className="flex min-w-0 flex-col text-sm">
                  <span className="flex min-w-0 items-baseline justify-between gap-3">
                    <span className="min-w-0 truncate">{label(e.group)}</span>
                    <span className="shrink-0 text-xs text-fg-secondary tabular-nums">
                      <When ms={e.loaded_at_ms} />
                    </span>
                  </span>
                  {detail.get(`${e.group}@${e.loaded_at_ms}`) && <span className="text-xs text-fg-tertiary">{detail.get(`${e.group}@${e.loaded_at_ms}`)}</span>}
                </li>
              ))}
            </ul>
          )}
        </Section>
      )}

      {never && (
        <Section title="Never available">
          <div className="flex flex-col gap-1.5">
            {loadout.never_groups.length > 0 && <Chips values={loadout.never_groups.map(label)} label="Never groups" />}
            {loadout.never_tools.length > 0 && <Chips values={loadout.never_tools} label="Never tools" />}
            {loadout.never_all_mcp ? <Chips values={['All MCP servers']} label="Never MCP" /> : loadout.never_mcp.length > 0 && <Chips values={loadout.never_mcp} label="Never MCP servers" />}
          </div>
        </Section>
      )}

      {loadout.extra_tools.length > 0 && (
        <Section title="Extra tools">
          <Chips values={loadout.extra_tools} label="Extra tools" />
        </Section>
      )}

      {!loadout.is_everything && (
        <>
          <Section title="Skills">{loadout.all_skills ? <None>All skills</None> : loadout.skills.length > 0 ? <Chips values={loadout.skills} label="Skills" /> : <None />}</Section>
          <Section title="MCP servers">{loadout.all_mcp ? <None>All MCP servers</None> : loadout.mcp_servers.length > 0 ? <Chips values={loadout.mcp_servers} label="MCP servers" /> : <None />}</Section>
        </>
      )}
    </div>
  )
}

/**
 * The session's frozen loadout plus the restart action. `locked` (a chat the engine keeps on Everything) disables the
 * action with the reason beside it; `onRestart` is absent on an engine that cannot restart.
 */
export function LoadoutPanel({ session, locked, onRestart, className }: { session: string; locked: boolean; onRestart?: () => void; className?: string }) {
  const supported = useLoadoutSupported()
  const q = useSessionLoadout(session)
  const why = 'loadout-restart-why'
  if (!supported) return <p role="status" className="py-2 text-sm text-fg-tertiary">The loadout needs a newer engine. Update the engine this app is connected to.</p>
  return (
    <div className={cn('flex min-w-0 flex-col gap-4', className)}>
      {q.isPending ? (
        <p role="status" className="py-2 text-sm text-fg-tertiary">Loading the loadout…</p>
      ) : q.isError ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm">
          <p className="text-danger">Could not load the loadout: {errorText(q.error)}</p>
          <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={() => void q.refetch()}>
            Try again
          </Button>
        </div>
      ) : (
        <LoadoutBody info={q.data} />
      )}
      <SessionSubagentExceed session={session} />
      {onRestart && (
        <div className="flex flex-col items-start gap-2 border-t border-border-subtle pt-3">
          <p id={why} className="text-xs text-fg-secondary">{locked ? `${LOCKED_REASON}: restarting on other profiles is not possible here.` : APPLY_NOTE}</p>
          <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" disabled={locked} aria-describedby={why} onClick={onRestart}>
            Restart with profiles…
          </Button>
        </div>
      )}
    </div>
  )
}

/** The chip's and the menu row's text: `Everything`, the profile names, or `…` while the engine answers. */
export function useLoadoutText(session: string): string | undefined {
  const q = useSessionLoadout(session)
  return q.data ? loadoutLabel(q.data.loadout) : undefined
}
