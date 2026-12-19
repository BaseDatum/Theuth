import { Link } from '@tanstack/react-router'
import { AlertTriangle, ChevronDown, Lock } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import { ChipPicker, mcpName, mcpValue } from '@/components/profiles/pickers'
import { type AgentProfilesDraft, changed, draftOf, groupOfEntry, splitEntries, wireOf } from '@/components/profiles/agent-draft'
import { type AgentLoadoutMeasure, useAgentLoadoutMeasure, useSetAgentProfiles, useToolGroups } from '@/components/profiles/agent-queries'
import { STATE_HELP, formatTokens, groupLabel, stateLabel } from '@/components/profiles/format'
import { AgentSubagentExceed } from '@/components/profiles/SubagentExceed'
import { groupIds, useGroupMeta, useMcpOptions, useProfiles, useSkillOptions, useToolOptions } from '@/components/profiles/queries'
import { type GroupRow, type GroupSourceDetail, type Source, type Stacked, type StackInput, type StackProfile, groupSourceDetail, stackLoadout } from '@/components/profiles/stack'
import { THEUTH } from '@/components/tasks/helpers'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import type { AgentFile } from '@/lib/agent-memory'
import { cn } from '@/lib/utils'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'

const NEXT_SESSION = "A change applies from the agent's next session; running sessions keep their loadout."

/** Same tones as the group control, so a state reads the same colour here and in Settings. */
const PILL: Record<GroupState, string> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'bg-layer-3 text-fg-primary',
}

/**
 * The agent's Profiles tab. `theuth` always runs on Everything and shows no controls; a hired agent edits its
 * `profiles`, `tools_extra` and `never` here (saved with `agent_profiles_set`, never through `agent_put`).
 * The form restarts from the file whenever any of the three lists changes underneath it (a save, an edit elsewhere).
 */
export function AgentProfilesTab({ file }: { file: AgentFile }) {
  if (file.name === THEUTH) return <EverythingLocked />
  return <AgentProfiles key={JSON.stringify([file.profiles ?? null, file.tools_extra ?? [], file.never ?? []])} file={file} />
}

function EverythingLocked() {
  return (
    <div className="flex max-w-2xl flex-col gap-3 p-4">
      <div className="flex flex-wrap items-center gap-2">
        <h4 className="text-sm font-semibold">Tools</h4>
        <Badge variant="outline">Everything</Badge>
        <Badge variant="outline" className="gap-1 text-fg-secondary">
          <Lock className="size-3" aria-hidden />
          Locked
        </Badge>
      </div>
      <div data-loadout-bar="locked" className="flex flex-col gap-1.5 rounded-lg border border-border-subtle bg-layer-1 p-3">
        <div className="flex items-center justify-between text-xs text-fg-secondary">
          <span className="font-medium text-fg-primary">Everything</span>
          <span className="inline-flex items-center gap-1 text-fg-tertiary">
            <Lock className="size-3" aria-hidden />
            100% · locked
          </span>
        </div>
        <div className="h-2.5 w-full overflow-hidden rounded-full bg-layer-2">
          <div className="h-full w-full bg-fg-accent/70" />
        </div>
      </div>
      <p className="text-[13px] text-fg-secondary">theuth always runs on Everything: every tool group, every skill and every MCP server. Profiles cannot narrow the root theuth desk.</p>
    </div>
  )
}

const toStack = (p: ProfileSummary): StackProfile => ({ name: p.name, groups: p.groups, skills: p.skills, mcp: p.mcp, tools: p.tools })

function AgentProfiles({ file }: { file: AgentFile }) {
  const saved = useMemo(() => draftOf(file), [file])
  const [d, setD] = useState<AgentProfilesDraft>(saved)
  // Switching to Everything and back brings the chosen profiles back.
  const stash = useRef<string[]>(saved.profiles ?? [])
  const profiles = useProfiles()
  const meta = useGroupMeta()
  const skills = useSkillOptions()
  const groupOfTool = useToolGroups()
  const save = useSetAgentProfiles()

  const list = profiles.data
  const byName = useMemo(() => new Map((list ?? []).map((p) => [p.name, p])), [list])
  const chosen = d.profiles ?? []
  const missing = chosen.filter((n) => !byName.has(n))
  const ids = useMemo(
    () =>
      groupIds(
        (list ?? []).flatMap((p) => Object.keys(p.groups)),
        meta,
      ),
    [list, meta],
  )
  const stackInput = useMemo<StackInput>(
    () => ({
      profiles: d.profiles === null ? null : d.profiles.flatMap((n) => (byName.has(n) ? [toStack(byName.get(n)!)] : [])),
      extra: d.extra,
      never: d.never,
      groupIds: ids,
      installedSkills: skills.names,
      groupOfTool,
    }),
    [d, byName, ids, skills.names, groupOfTool],
  )
  const stacked = useMemo(() => stackLoadout(stackInput), [stackInput])
  const detailsByGroup = useMemo(() => {
    const map = new Map<string, GroupSourceDetail>()
    for (const row of stacked.groups) {
      map.set(row.id, groupSourceDetail(row.id, stackInput.profiles, stackInput.extra, stackInput.never, stackInput.groupIds))
    }
    return map
  }, [stacked.groups, stackInput])
  const measure = useAgentLoadoutMeasure(stackInput, list !== undefined && missing.length === 0)
  const singleChosenSummary = d.profiles !== null && chosen.length === 1 && d.extra.length === 0 && d.never.length === 0 ? byName.get(chosen[0]!) : undefined
  const dirty = changed(d, saved)
  const edit = (patch: Partial<AgentProfilesDraft>) => {
    save.reset()
    setD((x) => ({ ...x, ...patch }))
  }
  const toggle = (name: string, on: boolean) => edit({ profiles: on ? [...chosen, name] : chosen.filter((n) => n !== name) })

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="@container p-4">
        <p className="mb-6 max-w-3xl text-[13px] text-fg-secondary">Profiles decide which tool groups, skills and MCP servers this agent's sessions start with. {NEXT_SESSION}</p>
        {/* Narrow: profiles, result, extra, never, so the result sits under what changes it. Wide: the result is the right column. */}
        <div className="grid gap-8 @4xl:grid-cols-2 @4xl:items-start">
          <section aria-labelledby="ap-profiles" className="min-w-0">
            <h4 id="ap-profiles" className="mb-3 text-sm font-semibold">
              Profiles
            </h4>
            <div className="flex flex-col gap-3">
              <ToggleGroup
                type="single"
                variant="outline"
                size="sm"
                value={d.profiles === null ? 'everything' : 'profiles'}
                aria-label="Profile mode"
                onValueChange={(v) => {
                  if (v === 'everything' && d.profiles !== null) {
                    stash.current = d.profiles
                    edit({ profiles: null })
                  } else if (v === 'profiles' && d.profiles === null) edit({ profiles: stash.current })
                }}
              >
                <ToggleGroupItem value="everything">Everything</ToggleGroupItem>
                <ToggleGroupItem value="profiles">Only these profiles</ToggleGroupItem>
              </ToggleGroup>
              {d.profiles === null && <p className="text-xs text-fg-tertiary">No profiles: runs on Everything: every tool group, skill and MCP server, minus what Never forbids.</p>}
              {d.profiles !== null && (
                <>
                  <ProfilePicker list={list} loading={profiles.isPending} error={profiles.isError ? profiles.error.message : undefined} chosen={chosen} missing={missing} onToggle={toggle} />
                  {chosen.length === 0 && list && list.length > 0 && (
                    <p className="text-xs text-fg-tertiary">
                      No profile chosen: sessions get only the base tools (web search, reading URLs, skills, knowledge search, todo, asking you), plus what Extra adds.
                    </p>
                  )}
                  <p className="text-xs text-fg-tertiary">
                    Order does not matter: per group, the most permissive state across the chosen profiles wins.
                  </p>
                </>
              )}
            </div>
          </section>

          <section aria-labelledby="ap-result" className="min-w-0 @4xl:col-start-2 @4xl:row-span-3 @4xl:row-start-1">
            <h4 id="ap-result" className="mb-3 flex flex-wrap items-center gap-2 text-sm font-semibold">
              Result
              <Badge variant="outline" className="font-normal">
                preview of the next session
              </Badge>
            </h4>
            {list === undefined ? (
              <p className="text-[13px] text-fg-tertiary">{profiles.isError ? 'Not available until the profiles load.' : 'Loading…'}</p>
            ) : (
              <Result
                stacked={stacked}
                detailsByGroup={detailsByGroup}
                groupOfTool={groupOfTool}
                measure={measure}
                singleChosenSummary={singleChosenSummary}
                labels={meta.labels}
                missing={missing}
              />
            )}
          </section>
          <EntrySection
            id="ap-extra"
            title="Extra"
            hint="Added on top of the profiles: a group is raised to Included, a single tool or MCP server is added."
            kind="extra"
            entries={d.extra}
            onChange={(extra) => edit({ extra })}
            ids={ids}
            labels={meta.labels}
            disabled={d.profiles === null}
            note={d.profiles === null ? 'Everything already includes all of these.' : undefined}
          />
          <EntrySection
            id="ap-never"
            title="Never"
            hint="Forbidden whatever the profiles and Extra say: never always wins. A small base set of tools (web search, skills, todo) cannot be removed."
            kind="never"
            entries={d.never}
            onChange={(never) => edit({ never })}
            ids={ids}
            labels={meta.labels}
          />
          <AgentSubagentExceed file={file} />
        </div>
      </div>
      <footer className="sticky bottom-0 mt-auto flex shrink-0 flex-wrap items-center gap-2 border-t border-border-subtle bg-background px-4 py-2">
        {save.isError && (
          <p role="alert" className="w-full break-words text-[13px] text-danger">
            {save.error.message}
          </p>
        )}
        <span className="min-w-0 flex-1 text-[13px] text-fg-tertiary">{dirty && 'You have unsaved changes.'}</span>
        <Button
          variant="ghost"
          size="sm"
          disabled={!dirty || save.isPending}
          onClick={() => {
            setD(saved)
            stash.current = saved.profiles ?? []
            save.reset()
          }}
        >
          Discard
        </Button>
        <Button
          size="sm"
          disabled={!dirty || save.isPending || profiles.isPending}
          onClick={() => {
            const [profiles, tools_extra, never] = wireOf(d)
            save.mutate({ name: file.name, profiles, tools_extra, never })
          }}
        >
          {save.isPending ? 'Saving…' : 'Save changes'}
        </Button>
      </footer>
    </div>
  )
}

function ProfilePicker({
  list,
  loading,
  error,
  chosen,
  missing,
  onToggle,
}: {
  list: ProfileSummary[] | undefined
  loading: boolean
  error: string | undefined
  chosen: readonly string[]
  missing: readonly string[]
  onToggle: (name: string, on: boolean) => void
}) {
  if (error)
    return (
      <p role="alert" className="text-[13px] text-danger">
        Could not load profiles: {error}
      </p>
    )
  if (loading)
    return (
      <p role="status" className="text-[13px] text-fg-tertiary">
        Loading profiles…
      </p>
    )
  return (
    <div className="flex flex-col gap-2">
      {list?.length === 0 && missing.length === 0 && (
        <p className="text-[13px] text-fg-tertiary">
          No profiles yet. Create one in{' '}
          <Link to="/settings/$tab" params={{ tab: 'profiles' }} className="text-primary hover:underline">
            Settings › Agent › Profiles
          </Link>
          .
        </p>
      )}
      <ul role="group" aria-label="Profiles" className="flex flex-col gap-1.5">
        {missing.map((name) => (
          <li key={name}>
            <label className="flex min-h-11 cursor-pointer items-start gap-3 rounded-lg border border-warning-border/60 bg-warning-bg px-3 py-2 text-sm">
              <input type="checkbox" checked onChange={() => onToggle(name, false)} className="mt-0.5 size-4 shrink-0 accent-[var(--fg-accent)]" />
              <span className="min-w-0 flex-1">
                <span className="flex flex-wrap items-center gap-2">
                  <span className="font-mono text-[13px]">{name}</span>
                  <Badge variant="outline" className="border-warning/60 text-warning">
                    <AlertTriangle aria-hidden /> missing
                  </Badge>
                </span>
                <span role="status" className="mt-1 block text-xs text-fg-secondary">
                  No profile named “{name}” exists on this engine. The engine refuses to start sessions, and to save, while it is listed: untick it, or recreate it in Settings › Agent › Profiles.
                </span>
              </span>
            </label>
          </li>
        ))}
        {(list ?? []).map((p) => {
          const on = chosen.includes(p.name)
          return (
            <li key={p.name}>
              <label className={cn('flex min-h-11 cursor-pointer items-start gap-3 rounded-lg border px-3 py-2 text-sm', on ? 'border-border bg-layer-1' : 'border-border-subtle hover:bg-layer-1')}>
                <input type="checkbox" checked={on} onChange={(e) => onToggle(p.name, e.target.checked)} className="mt-0.5 size-4 shrink-0 accent-[var(--fg-accent)]" />
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-mono text-[13px]">{p.name}</span>
                  {p.description && <span className="block text-xs text-fg-secondary">{p.description}</span>}
                </span>
                <span className="shrink-0 text-xs tabular-nums text-fg-tertiary" title={`Measured by the engine with ${p.token_model}`}>
                  {formatTokens(p.token_size)}
                </span>
              </label>
            </li>
          )
        })}
      </ul>
    </div>
  )
}

function EntrySection({
  id,
  title,
  hint,
  kind,
  entries,
  onChange,
  ids,
  labels,
  disabled = false,
  note,
}: {
  id: string
  title: 'Extra' | 'Never'
  hint: string
  kind: 'extra' | 'never'
  entries: string[]
  onChange: (next: string[]) => void
  ids: readonly string[]
  labels: Readonly<Record<string, string>>
  disabled?: boolean
  note?: string
}) {
  const tools = useToolOptions()
  const mcp = useMcpOptions()
  const { groups, tools: single, mcp: servers } = splitEntries(entries, ids)
  const chosen = groups.flatMap((g) => groupOfEntry(g, ids) ?? [])
  const on = new Set(chosen)
  // `mcp:*` is the wire's "all servers" in `tools_extra` and `never`; the picker's switch speaks `*`.
  const toPicker = (v: string) => (v === 'mcp:*' ? '*' : v)
  const fromPicker = (v: string) => (v === '*' ? 'mcp:*' : v)
  // A tool named like a group is spelled `tool:<name>`, or the engine would read the group.
  const toolValue = (name: string) => (name.startsWith('tool:') || ids.includes(name) ? `tool:${name.replace(/^tool:/, '')}` : name)
  const toolName = (value: string) => value.replace(/^tool:/, '')
  const replace = (next: Partial<{ groups: string[]; tools: string[]; mcp: string[] }>) => onChange([...(next.groups ?? groups), ...(next.tools ?? single), ...(next.mcp ?? servers)])
  return (
    <section aria-labelledby={id} className="min-w-0">
      <h4 id={id} className="mb-1 text-sm font-semibold">
        {title}
      </h4>
      <p className="mb-3 text-xs text-fg-tertiary">{hint}</p>
      {note && <p className="mb-3 text-xs text-fg-tertiary">{note}</p>}
      <div className="flex flex-col gap-4">
        <div className="flex flex-col gap-1.5">
          <span className="text-[13px] font-medium">Groups</span>
          {ids.length === 0 ? (
            <p className="text-xs text-fg-tertiary">The engine has not listed its groups.</p>
          ) : (
            <details className="group/groups rounded-lg border border-border-subtle">
              <summary className="flex min-h-9 cursor-pointer items-center gap-2 rounded-lg px-3 py-1.5 text-[13px] outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11">
                <span className="min-w-0 flex-1 break-words">
                  {chosen.length === 0 ? <span className="text-fg-tertiary">None chosen. Open to choose.</span> : chosen.map((g) => groupLabel(g, labels[g])).join(', ')}
                </span>
                <ChevronDown aria-hidden className="size-4 shrink-0 text-fg-tertiary transition-transform group-open/groups:rotate-180" />
              </summary>
              <div role="group" aria-label={`${title} groups`} className="flex flex-wrap gap-1.5 border-t border-border-subtle p-2">
                {ids.map((g) => {
                  const pressed = on.has(g)
                  return (
                    <button
                      key={g}
                      type="button"
                      aria-pressed={pressed}
                      disabled={disabled}
                      onClick={() => replace({ groups: pressed ? groups.filter((e) => groupOfEntry(e, ids) !== g) : [...groups, g] })}
                      className={cn(
                        'min-h-9 rounded-full border px-3 py-1 text-[13px] outline-none transition-colors pointer-coarse:min-h-11 focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-50',
                        pressed
                          ? kind === 'never'
                            ? 'border-danger bg-danger/10 text-danger'
                            : 'border-transparent bg-fg-accent text-primary-foreground'
                          : 'border-border bg-layer-1 text-fg-secondary hover:bg-layer-2 hover:text-fg-primary',
                      )}
                    >
                      {groupLabel(g, labels[g])}
                    </button>
                  )
                })}
              </div>
            </details>
          )}
        </div>
        <div className="flex flex-col gap-1.5">
          <span className="text-[13px] font-medium">Single tools</span>
          <ChipPicker
            label={`${title} single tools`}
            noun="tool"
            options={tools}
            values={single}
            onChange={(next) => replace({ tools: next })}
            toValue={toolValue}
            toName={toolName}
            disabled={disabled}
          />
        </div>
        <div className="flex flex-col gap-1.5">
          <span className="text-[13px] font-medium">MCP servers</span>
          <ChipPicker
            label={`${title} MCP servers`}
            noun="MCP server"
            allLabel="All MCP servers"
            options={mcp}
            values={servers.map(toPicker)}
            onChange={(next) => replace({ mcp: next.map(fromPicker) })}
            toValue={mcpValue}
            toName={mcpName}
            disabled={disabled}
          />
        </div>
      </div>
    </section>
  )
}

function sourceName(s: Source): string {
  return s.kind === 'profile' ? s.name : s.kind === 'everything' ? 'Everything' : s.kind === 'extra' ? 'extra' : 'never'
}

function sourceText(why: readonly Source[], state: GroupState, detail?: GroupSourceDetail): string {
  if (why.length === 0) return state === 'off' ? 'no chosen profile turns it on' : ''
  const base = why.map((s) => (s.kind === 'everything' ? 'no profiles: runs on Everything' : sourceName(s))).join(', ')
  if (detail?.overriddenByNever && detail.overriddenByNever.length > 0) {
    return `${base} · overrides ${detail.overriddenByNever.map(sourceName).join(', ')}`
  }
  if (detail?.raisedFrom && detail.raisedFrom.sources.length > 0) {
    return `${base} · raised from ${detail.raisedFrom.sources.map(sourceName).join(', ')} (${stateLabel(detail.raisedFrom.state)})`
  }
  return base
}

function LoadoutSizeBar({
  measure,
  singleChosenSummary,
  missing,
}: {
  measure: AgentLoadoutMeasure
  singleChosenSummary: ProfileSummary | undefined
  missing: readonly string[]
}) {
  if (missing.length > 0) return null
  if (measure.mode === 'loading') {
    return (
      <p role="status" className="text-xs text-fg-tertiary">
        Measuring prompt size against Everything…
      </p>
    )
  }
  if (measure.mode === 'error') {
    return (
      <p className="text-xs text-fg-tertiary">Could not measure loadout size: {measure.message}</p>
    )
  }
  if (measure.mode === 'unsupported') {
    return (
      <div data-loadout-bar="fallback" className="flex flex-col gap-1 rounded-md border border-border-subtle bg-background p-2.5 text-xs text-fg-secondary">
        {singleChosenSummary ? (
          <>
            <div className="flex items-baseline justify-between gap-2">
              <span className="font-medium text-fg-primary">Measured total ({singleChosenSummary.name})</span>
              <span className="font-medium text-fg-primary tabular-nums" title={`Measured for ${singleChosenSummary.token_model}`}>
                {formatTokens(singleChosenSummary.token_size)}
              </span>
            </div>
            <p className="text-fg-tertiary">This engine does not expose a base / profiles / extras split; showing the profile&apos;s measured total.</p>
          </>
        ) : (
          <p className="text-fg-tertiary">This engine does not expose a base / profiles / extras split or stacked total against Everything.</p>
        )}
      </div>
    )
  }

  const denom = Math.max(measure.everything, measure.total, 1)
  const pct = (n: number) => Math.min(100, Math.max(0, (n / denom) * 100))
  const totalPct = measure.everything > 0 ? Math.round((measure.total / measure.everything) * 100) : 100
  const baseW = pct(measure.base)
  const profilesW = pct(measure.profiles)
  const extrasW = pct(measure.extras)

  return (
    <div
      data-loadout-bar="stacked"
      className="flex flex-col gap-2 rounded-md border border-border-subtle bg-background p-2.5"
      title={`Measured by the engine for ${measure.tokenModel}`}
    >
      <div className="flex flex-wrap items-baseline justify-between gap-2 text-xs">
        <span className="font-medium text-fg-primary tabular-nums">{formatTokens(measure.total)}</span>
        <span className="text-fg-secondary tabular-nums">
          {totalPct}% of Everything ({formatTokens(measure.everything)})
        </span>
      </div>
      <div
        role="img"
        aria-label={`Base ${formatTokens(measure.base)}, Profiles ${formatTokens(measure.profiles)}, Extras ${formatTokens(measure.extras)} out of ${formatTokens(measure.everything)} Everything`}
        className="flex h-2.5 w-full overflow-hidden rounded-full bg-layer-2"
      >
        {measure.base > 0 && <div data-segment="base" style={{ width: `${baseW}%` }} className="h-full bg-fg-secondary/60" title={`Base: ${formatTokens(measure.base)}`} />}
        {measure.profiles > 0 && (
          <div data-segment="profiles" style={{ width: `${profilesW}%` }} className="h-full bg-fg-accent" title={`${measure.isEverything ? 'All groups & tools' : 'Profiles'}: ${formatTokens(measure.profiles)}`} />
        )}
        {measure.extras > 0 && <div data-segment="extras" style={{ width: `${extrasW}%` }} className="h-full bg-amber-500" title={`Extras: ${formatTokens(measure.extras)}`} />}
      </div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-fg-secondary tabular-nums">
        <span className="inline-flex items-center gap-1">
          <span aria-hidden className="size-2 rounded-full bg-fg-secondary/60" />
          Base {formatTokens(measure.base)}
        </span>
        <span className="inline-flex items-center gap-1">
          <span aria-hidden className="size-2 rounded-full bg-fg-accent" />
          {measure.isEverything ? 'Everything groups' : 'Profiles'} {formatTokens(measure.profiles)}
        </span>
        <span className="inline-flex items-center gap-1">
          <span aria-hidden className="size-2 rounded-full bg-amber-500" />
          Extras {formatTokens(measure.extras)}
        </span>
      </div>
      {measure.hasUnmeasuredNever && (
        <p className="text-[11px] text-fg-tertiary">Engine profile_measure does not subtract single-tool or wildcard-MCP never exclusions.</p>
      )}
    </div>
  )
}

function Result({
  stacked,
  detailsByGroup,
  groupOfTool,
  measure,
  singleChosenSummary,
  labels,
  missing,
}: {
  stacked: Stacked
  detailsByGroup: ReadonlyMap<string, GroupSourceDetail>
  groupOfTool?: (tool: string) => string | undefined
  measure: AgentLoadoutMeasure
  singleChosenSummary: ProfileSummary | undefined
  labels: Readonly<Record<string, string>>
  missing: readonly string[]
}) {
  const toolNotesByGroup = useMemo(() => {
    const map = new Map<string, { kind: 'extra' | 'never'; name: string }[]>()
    if (!groupOfTool) return map
    const add = (g: string, item: { kind: 'extra' | 'never'; name: string }) => {
      const list = map.get(g)
      if (list) list.push(item)
      else map.set(g, [item])
    }
    for (const t of stacked.tools) {
      if (!t.blocked && t.why.some((s) => s.kind === 'extra')) {
        const g = groupOfTool(t.name)
        if (g) add(g, { kind: 'extra', name: t.name })
      }
    }
    for (const t of stacked.neverTools) {
      const g = groupOfTool(t)
      if (g) add(g, { kind: 'never', name: t })
    }
    return map
  }, [stacked.tools, stacked.neverTools, groupOfTool])

  return (
    <div className="@container flex flex-col gap-5 rounded-lg border border-border-subtle bg-layer-1 p-3">
      <p className="text-xs text-fg-tertiary">What the next session would get, worked out here from the lists above. The engine resolves it again when the session starts.</p>
      <LoadoutSizeBar measure={measure} singleChosenSummary={singleChosenSummary} missing={missing} />
      {missing.length > 0 && (
        <div role="alert" className="flex items-start gap-2 rounded-lg border border-warning-border/60 bg-warning-bg px-3 py-2 text-[13px]">
          <AlertTriangle aria-hidden className="mt-0.5 size-4 shrink-0 text-warning" />
          <p className="min-w-0 break-words">
            <b>The next session will refuse to start</b> until {missing.length === 1 ? 'this profile is' : 'these profiles are'} removed or created. Not counted, the engine does not know: {missing.join(', ')}.
          </p>
        </div>
      )}
      {stacked.everything ? (
        <p className="text-[13px]">
          <b>Everything</b>: every tool group, every skill and every MCP server.
        </p>
      ) : (
        <>
          <GroupList rows={stacked.groups} detailsByGroup={detailsByGroup} toolNotesByGroup={toolNotesByGroup} labels={labels} />
          <ChipList label="Skills" empty="none">
            {stacked.skills.all ? [stacked.skills.names.length ? `every installed skill (${stacked.skills.names.length})` : 'every skill'] : stacked.skills.names}
          </ChipList>
          <ChipList label="MCP servers" empty="none">
            {stacked.mcp.all ? [stacked.mcp.neverServers.length ? `all servers except ${stacked.mcp.neverServers.join(', ')}` : 'all servers'] : stacked.mcp.servers}
          </ChipList>
          {(stacked.mcp.neverAll || (!stacked.mcp.all && stacked.mcp.neverServers.length > 0)) && (
            <p className="-mt-3 text-xs text-danger">never: {stacked.mcp.neverAll ? 'all MCP servers' : stacked.mcp.neverServers.join(', ')}</p>
          )}
          <ChipList label="Single tools" empty="none">
            {stacked.tools.map((t) => (t.blocked ? `${t.name} (never)` : `${t.name} (${sourceText(t.why, 'included')})`))}
          </ChipList>
          {stacked.neverTools.length > 0 && <p className="-mt-3 text-xs text-danger">never: {stacked.neverTools.join(', ')}</p>}
        </>
      )}
    </div>
  )
}

const RANK: Record<GroupState, number> = { included: 0, on_request: 1, off: 2 }

/** Included and On request groups first, then the ones `never` forced off; every other Off group sits in a closed list below. */
function GroupList({
  rows,
  detailsByGroup,
  toolNotesByGroup,
  labels,
}: {
  rows: readonly GroupRow[]
  detailsByGroup: ReadonlyMap<string, GroupSourceDetail>
  toolNotesByGroup: ReadonlyMap<string, { kind: 'extra' | 'never'; name: string }[]>
  labels: Readonly<Record<string, string>>
}) {
  const shown = rows.filter((g) => g.state !== 'off' || g.never || (toolNotesByGroup.get(g.id)?.length ?? 0) > 0).sort((a, b) => RANK[a.state] - RANK[b.state])
  const rest = rows.filter((g) => g.state === 'off' && !g.never && (toolNotesByGroup.get(g.id)?.length ?? 0) === 0)
  const line = (g: GroupRow) => (
    <GroupLine key={g.id} row={g} detail={detailsByGroup.get(g.id)} toolNotes={toolNotesByGroup.get(g.id)} label={groupLabel(g.id, labels[g.id])} />
  )
  return (
    <div aria-label="Groups in the result" role="group" className="flex flex-col gap-1">
      <ul className="flex flex-col divide-y divide-border-subtle">{shown.map(line)}</ul>
      {rest.length > 0 && (
        <details className="group/off">
          <summary className="flex min-h-9 cursor-pointer items-center gap-2 text-[13px] text-fg-secondary outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11">
            <ChevronDown aria-hidden className="size-4 -rotate-90 transition-transform group-open/off:rotate-0" />
            {rest.length} {rest.length === 1 ? 'group' : 'groups'} off
          </summary>
          <ul className="flex flex-col divide-y divide-border-subtle">{rest.map(line)}</ul>
        </details>
      )}
    </div>
  )
}

function GroupLine({
  row,
  detail,
  toolNotes,
  label,
}: {
  row: GroupRow
  detail?: GroupSourceDetail
  toolNotes?: readonly { kind: 'extra' | 'never'; name: string }[]
  label: string
}) {
  const why = sourceText(row.why, row.state, detail)
  const fromExtra = !row.never && row.why.some((s) => s.kind === 'extra')
  return (
    <li data-group={row.id} data-state={row.state} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-0.5 py-1.5 @md:grid-cols-[minmax(0,9rem)_minmax(0,1fr)_auto]">
      <span className="min-w-0 break-words text-[13px] font-medium">{label}</span>
      <span className="col-start-2 flex items-center justify-end gap-1.5 @md:col-start-3">
        {row.never && (
          <Badge variant="outline" className="border-danger/60 text-danger">
            never
          </Badge>
        )}
        {fromExtra && (
          <Badge variant="outline" className="border-amber-500/50 text-amber-700 dark:text-amber-300">
            extra
          </Badge>
        )}
        <span title={STATE_HELP[row.state]} className={cn('rounded-md px-2 py-0.5 text-xs font-medium whitespace-nowrap', PILL[row.state])}>
          {stateLabel(row.state)}
        </span>
      </span>
      <span className="col-span-2 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs text-fg-secondary @md:col-span-1 @md:col-start-2 @md:row-start-1">
        {why && <span>because {why}</span>}
        {toolNotes?.map((n) => (
          <span key={`${n.kind}:${n.name}`} className={cn('font-mono text-[11px]', n.kind === 'never' ? 'text-danger' : 'text-amber-700 dark:text-amber-300')}>
            {n.kind === 'never' ? `− ${n.name} (never)` : `+ ${n.name} (extra)`}
          </span>
        ))}
      </span>
    </li>
  )
}

function ChipList({ label, empty, children }: { label: string; empty: string; children: readonly string[] }) {
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-[13px] font-medium">{label}</span>
      {children.length === 0 ? (
        <span className="text-xs text-fg-tertiary">{empty}</span>
      ) : (
        <ul aria-label={`${label} in the result`} className="flex flex-wrap gap-1.5">
          {children.map((c) => (
            <li key={c} className="max-w-full rounded-full border border-border bg-background px-2.5 py-0.5 font-mono text-xs break-words">
              {c}
            </li>
          ))}
        </ul>
      )}
    </div>
  )
}
