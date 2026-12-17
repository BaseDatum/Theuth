import { Capability } from '@/rpc/capabilities'
import { useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { Archive, Brain, Check, Cog, Eye, type LucideIcon, MoreHorizontal, Network, PencilLine, Pin, Shrink, Timer, Trash2, Wrench } from 'lucide-react'
import { type ComponentType, memo, type ReactNode, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { HarvestIndicator, PtyIcon, ThinkingIndicator } from '@/components/chat/Indicators'
import { useSessionDrag } from '@/components/chat/Panes'
import { ChatPicker } from '@/components/notes/ChatPicker'
import { type AttachRef, chatName, toRef } from '@/lib/attach'
import { backgroundColors } from '@/lib/background-colors'
import { previewText } from '@/lib/channel-origin'
import { useProjects } from '@/components/chat/ProjectPicker'
import { customSpaces, spacesOfProject, useSpaces } from '@/lib/lens'
import { parseSpoken } from '@/lib/injected'
import { parseNote } from '@/lib/voice-note'
import { Input } from '@/components/ui/input'
import { SidebarMenuAction, SidebarMenuButton, useSidebarActions, useSidebarIsMobile } from '@/components/ui/sidebar'
import { touch } from '@/lib/hotkeys'
import { openMeeting, useMeetingForSession } from '@/lib/meeting-link'
import { chatLeaves, openTabInActivePane, usePanes } from '@/lib/panes'
import { canPopout, openPopout } from '@/lib/popout'
import { useApi, queryKeys } from '@/lib/rpc'
import { isHarnessSession } from '@/lib/sessionCaps'
import { finishedSubagentCount } from '@/lib/session-tree'
import { HarnessGlyph } from './harnessGlyph'
import type { SelectMode } from '@/lib/selection'
import { useRowSwipe } from '@/lib/use-row-swipe'
import { cn } from '@/lib/utils'
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { type Activity, type SessionSlice, shownActivity, statusLine, useSessionField, useSessions } from '@/store/sessions'
import { routed, useEngineLabel } from '@/lib/owner'
import { type PlacedRow } from '@/lib/remote-model'
import { locationName, rowMachineName, useSessionLocation } from '@/lib/session-location'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import { useMesh } from '@/components/tasks/queries'
import { useApprovals } from '@/store/approvals'
import { lastActiveIsoFor, SessionMetaChips } from './SessionMetaChips'
import { SidebarPopoutButton } from './SidebarPopoutButton'

/** One glyph per non-idle `Activity`: what the session is doing right now, readable at a glance in the list. */
const ACTIVITY: Record<Exclude<Activity, 'idle'>, [LucideIcon | ComponentType<{ className?: string; 'aria-label'?: string; role?: string }>, string]> = {
  thinking: [ThinkingIndicator, 'Thinking'],
  reasoning: [Brain, 'Reasoning'],
  streaming: [PencilLine, 'Replying'],
  tool: [Wrench, 'Running a tool'],
  compacting: [Shrink, 'Compacting context'],
  harvesting: [HarvestIndicator, 'Harvesting'],
  vision: [Eye, 'Inspecting images'],
}

/** Live activity glyph for a session row; nothing while idle. 183 W-7: a session owned elsewhere streams only while
 * focused, so for it `list_sessions.running` (refetched on replicated commits) gates the glyph; the slice's activity
 * only refines which one. `remoteRunning` is `undefined` for a row owned here. */
export const rowActivity = (shown: Activity, remoteRunning?: boolean): Activity =>
  remoteRunning === undefined ? shown : !remoteRunning ? 'idle' : shown === 'idle' ? 'thinking' : shown

/** The row's own turn glyph. A row owned here reads its slice, but `list_sessions.running` also counts: a turn already
 * running when this client (re)loaded has no `TurnStarted` in its slice (ACTIVE-TOP). */
export const turnActivity = (s: Pick<SessionSummary, 'here' | 'running'>, slice: SessionSlice | undefined): Activity =>
  rowActivity(shownActivity(slice?.activity, slice?.harvesting), s.here && !s.running ? undefined : s.running)

export function SessionActivity({ id, here, running }: { id: string; here: boolean; running: boolean }) {
  const activity = useSessions((s) => turnActivity({ here, running }, s.sessions[id]))
  const reported = useSessionField(id, 'statusText')
  if (activity === 'idle') return null
  const [Icon, word] = ACTIVITY[activity]
  // 212 §12: the agent's own status line, when it reported one, names the activity (not while compacting).
  const status = statusLine(activity, reported)
  const label = status || word
  // The lucide glyphs pulse in malachite (every pulsing sidebar glyph is); the loading-dev ones (thinking, harvesting)
  // animate on their own and keep the info tone.
  const pulsing = activity !== 'thinking' && activity !== 'harvesting'
  const glyph = (
    <Icon
      className={cn('size-3.5 shrink-0', pulsing ? 'animate-pulse text-success' : 'text-info')}
      aria-label={label}
      role="img"
    />
  )
  return status ? (
    <span className="inline-flex shrink-0" title={status}>
      {glyph}
    </span>
  ) : (
    glyph
  )
}

/** The terminal glyph's tooltip: `open` terminals, `live` of them with a changing screen. */
const terminalLabel = (open: number, live: number): string =>
  open === 1 ? `Terminal ${live ? 'running' : 'idle'}` : !live ? `${open} terminals idle` : live === open ? `${open} terminals running` : `${open} terminals, ${live} running`

/** Pending-work glyphs, shown whether or not a turn runs: a cog per session with non-PTY background jobs still running, a terminal per
 * session with an open PTY (animated while a screen is changing, still while all are quiet: an idle terminal still wakes the agent on
 * its schedule), a timer (not pulsing: waiting, not working) per session with a reminder pending.
 * LIVE-GLYPHS (2026-10-07): the sets are seeded by `list_live_counts` and kept by `JobEvent`/`ReminderEvent`. */
export function SessionPending({ id }: { id: string }) {
  const jobs = useSessionField(id, 'jobs')?.size ?? 0
  const ptys = useSessionField(id, 'ptys')
  const terminals = useSessionField(id, 'terminals')
  const open = new Set([...(terminals ?? []), ...(ptys ?? [])]).size
  const live = ptys?.size ?? 0
  const reminders = useSessionField(id, 'reminders')?.size ?? 0
  const pty = terminalLabel(open, live)
  return (
    <>
      {jobs > 0 && <Cog className="size-3.5 shrink-0 animate-pulse text-success" aria-label={`${jobs} background job${jobs === 1 ? '' : 's'}`} role="img" />}
      {open > 0 && (
        <PtyIcon live={live > 0} className={cn('size-3.5 shrink-0', live > 0 ? 'text-success' : backgroundColors.terminals.text)} aria-label={pty} role="img">
          <title>{pty}</title>
        </PtyIcon>
      )}
      {reminders > 0 && <Timer className={cn('size-3.5 shrink-0', backgroundColors.reminders.text)} aria-label={`${reminders} reminder${reminders === 1 ? '' : 's'} pending`} role="img" />}
    </>
  )
}

const NONE: SessionSummary[] = []

/** A descendant with a turn in flight: the live slice (`TurnStarted`…`TurnFinished`, every session is subscribed) or, before this client saw one, the `list_sessions` snapshot.
 * A watch-only child (141) has no turn of its own; the harness's state (`running` / `requires_action`, live from `ObservedChildChanged`, else the snapshot) is its live bit. */
export const subagentRunning = (d: SessionSummary, slices: Record<string, SessionSlice>): boolean => {
  const observed = slices[d.id]?.observed ?? d.observed
  if (observed) return observed.state === 'running' || observed.state === 'requires_action'
  return !!(slices[d.id]?.running || d.running)
}

export const runningSubagents = (subagents: readonly SessionSummary[], slices: Record<string, SessionSlice>): number =>
  subagents.filter((d) => subagentRunning(d, slices)).length

/**
 * ACTIVE-TOP: which of `roots` the list floats into its `Active` section. A root counts when its own turn runs (a tool
 * call or an approval happens inside one), it holds a background job, open terminal (quiet included) or pending reminder, or a prompt
 * of its waits on the user (`prompting`); or when any descendant (`subs`) runs or holds any of those. The same
 * predicates as the row's glyphs, so the section and the glyphs cannot disagree.
 */
export function activeRoots(
  roots: readonly SessionSummary[],
  subs: ReadonlyMap<string, readonly SessionSummary[]>,
  slices: Record<string, SessionSlice>,
  prompting: ReadonlySet<string>,
): string[] {
  // A non-PTY background job, an open terminal or a pending reminder (what `SessionPending` shows), or a prompt.
  const busy = (d: SessionSummary) => {
    const s = slices[d.id]
    return (!!s && (s.jobs.size > 0 || s.terminals.size > 0 || s.ptys.size > 0 || s.reminders.size > 0)) || prompting.has(d.id)
  }
  return roots
    .filter((r) => turnActivity(r, slices[r.id]) !== 'idle' || busy(r) || (subs.get(r.id) ?? NONE).some((d) => subagentRunning(d, slices) || busy(d)))
    .map((r) => r.id)
}

/** Subagent glyph: shown while any descendant (any depth) is running; the tree below a selected row (or a desk) shows which. */
export function SessionSubagents({ subagents = NONE }: { subagents: readonly SessionSummary[] | undefined }) {
  const n = useSessions((s) => runningSubagents(subagents, s.sessions))
  const approval = useApprovals((s) => s.pending.some((p) => subagents.some((d) => d.id === p.session)))
  const observedApproval = useSessions((s) => subagents.some((d) => (s.sessions[d.id]?.observed ?? d.observed)?.state === 'requires_action'))
  if (n === 0) return null
  const label = `${n} subagent${n === 1 ? '' : 's'} running`
  // Running pulses in malachite; an approval in the subtree holds still in the approval tone.
  const waiting = approval || observedApproval
  return <Network className={cn('size-3.5 shrink-0', waiting ? backgroundColors.approval.text : 'animate-pulse text-success')} aria-label={label} role="img" />
}

/** Submenu width: `w-48` on a phone (two nested menus must fit 390 px), up to 16rem where there is room; never wider than the space Radix leaves it. */
const SUB = 'w-48 max-w-(--radix-dropdown-menu-content-available-width) sm:w-64'

/** Muted right-aligned hint inside a menu row: truncates with an ellipsis (the row's `title` carries the full text). */
const HINT = 'max-w-[55%] shrink-0 truncate text-xs text-fg-tertiary'

/** Submenu body: the other known projects, each with the custom Spaces that show it (`in 4aDay, Work`), then a new one (typed inline). Mounted only while the submenu is open. */
function ProjectItems({ current, onPick, onNew }: { current: string | null; onPick(p: string): void; onNew(): void }) {
  const { spaces } = useSpaces()
  const others = useProjects().filter((p) => p !== current)
  return (
    <>
      {others.map((p) => {
        const inSpaces = spacesOfProject(spaces, p)
        const hint = inSpaces.length > 0 ? `in ${inSpaces.join(', ')}` : null
        return (
          <DropdownMenuItem key={p} onSelect={() => onPick(p)} title={hint ? `${p}, ${hint}` : undefined} aria-label={hint ? `${p}, ${hint}` : undefined}>
            <span className="min-w-0 flex-1 truncate">{p}</span>
            {hint && <span className={HINT}>{hint}</span>}
          </DropdownMenuItem>
        )
      })}
      {others.length > 0 && <DropdownMenuSeparator />}
      <DropdownMenuItem onSelect={onNew}>New project…</DropdownMenuItem>
    </>
  )
}

/**
 * Submenu body of "Move to space": each active custom Space with a muted hint. A one-project Space moves the chat straight to that
 * project (disabled, "already here", when the chat is in it); a several-project Space opens its projects (the chat's own is disabled,
 * "current"); an empty Space is disabled. Moving to a project IS how a chat lands in a Space. Mounted only while the submenu is open.
 */
function SpaceItems({ current, onPick }: { current: string | null; onPick(p: string): void }) {
  return (
    <>
      {customSpaces(useSpaces().spaces).map((s) => {
        const projects = s.projects ?? []
        const only = projects.length === 1 ? projects[0]! : null
        if (projects.length > 1)
          return (
            <DropdownMenuSub key={s.id}>
              <DropdownMenuSubTrigger title={`${s.name}, ${projects.length} projects`}>
                <span className="min-w-0 flex-1 truncate">{s.name}</span>
                <span className={HINT}>{projects.length} projects</span>
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent className={SUB}>
                {projects.map((p) => (
                  <DropdownMenuItem key={p} disabled={p === current} onSelect={() => onPick(p)} title={p === current ? `${p}, current` : p}>
                    <span className="min-w-0 flex-1 truncate">{p}</span>
                    {p === current && <span className={HINT}>current</span>}
                  </DropdownMenuItem>
                ))}
              </DropdownMenuSubContent>
            </DropdownMenuSub>
          )
        const hint = only === null ? 'no projects' : only === current ? 'already here' : only
        return (
          <DropdownMenuItem key={s.id} disabled={only === null || only === current} onSelect={() => only !== null && onPick(only)} title={`${s.name}, ${hint}`}>
            <span className="min-w-0 flex-1 truncate">{s.name}</span>
            <span className={HINT}>{hint}</span>
          </DropdownMenuItem>
        )
      })}
    </>
  )
}

const CHIP = 'inline-flex shrink-0 items-center gap-1 rounded-[4px] bg-sidebar-accent px-1 text-[10px] leading-4 text-fg-tertiary'

/** Engine chip (68 §5): the engine's mesh name, muted, on a session that runs elsewhere; hover names it and the epoch.
 * `home`: the engine holding the record when that is not the one it runs on (a node child's proxy), added to the hover.
 * `prefix`: the chat header's `on ` (181 D4). 183 §12.1: `state` adds `· live` with a green dot (follow stream up), or `· offline`; `connected` adds nothing. */
export function EngineChip({ owner, epoch, home, className, prefix = '', state }: { owner: string; epoch: number; home?: string | null; className?: string; prefix?: string; state?: 'live' | 'connected' | 'offline' }) {
  const label = useEngineLabel(owner)
  const mesh = useMesh().data
  const homeLabel = home ? locationName({ engine: home }, mesh) : null
  return (
    <span title={engineChipTitle(owner, epoch, homeLabel ?? null)} className={cn(CHIP, className)}>
      {state === 'live' && <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />}
      {prefix}
      {label}
      {(state === 'live' || state === 'offline') && ` · ${state}`}
    </span>
  )
}

/** The chip's hover: who owns the session and its epoch; a node child's record engine is named beside where it runs. */
export const engineChipTitle = (engine: string, epoch: number, home: string | null): string =>
  home ? `runs on ${engine || '?'} · record on ${home} · epoch ${epoch}` : `owned by ${engine || '?'} · epoch ${epoch}`

/**
 * Every sidebar row's machine badge (chat, Active, subagent and rail rows): the machine the session RUNS on
 * (`useSessionLocation`), styled as `EngineChip`. The hover names the record's engine too when it is another one.
 */
export function MachineChip({ row, agent, className }: { row: PlacedRow & { epoch: number }; agent?: string | null; className?: string }) {
  const mesh = useMesh().data
  const where = useSessionLocation(row, agent)
  const name = rowMachineName(where, mesh)
  if (!name) return null
  const home = where.home ? locationName({ engine: where.home }, mesh) : undefined
  return (
    <span title={`runs on ${name}${home ? ` · record on ${home}` : ''} · epoch ${row?.epoch}`} className={cn(CHIP, 'max-w-28 min-w-0', className)}>
      <span className="truncate">{name}</span>
    </span>
  )
}

/**
 * Shape A multi-mesh scoping: when viewing the local engine (`active === LOCAL`), resolve a session's `mesh_id` to
 * its paired mesh's display name (`meshName ?? name`); `undefined` outside `LOCAL`, when `meshId` is absent, or if
 * the mesh is no longer in `engines`.
 */
export function meshBadgeName(active: string, engines: readonly Engine[], meshId: string | null | undefined): string | undefined {
  if (active !== LOCAL || !meshId) return undefined
  const m = engines.find((e) => e.id === meshId)
  return m ? (m.meshName ?? m.name) : undefined
}

/** Subtle mesh badge for an on-device chat scoped to a paired mesh (`SessionSummary.mesh_id`). */
export function MeshChip({ meshId, className }: { meshId?: string | null; className?: string }) {
  const active = useEngines((s) => s.active)
  const engines = useEngines((s) => s.engines)
  const name = meshBadgeName(active, engines, meshId)
  if (!name) return null
  return (
    <span title={`mesh ${name}`} data-mesh-chip="" className={cn(CHIP, 'max-w-28 min-w-0', className)}>
      <span className="truncate">{name}</span>
    </span>
  )
}

/** A row's shown title: live from `TitleChanged`, else the listed one (or the chat's name by date); a voice note's, a
 * talk's or a Slack message's marker becomes its text (45 §7.4, 172). */
export function useRowTitle(id: string, title: string, created: string): string {
  const live = useSessionField(id, 'title')
  const raw = live || chatName({ title, created_at: created })
  return parseNote(raw)?.body || parseSpoken(raw)?.text || previewText(raw)
}

/** An inline edit of a row: its title (rename) or the name of a new project (move). */
export type RowEdit = { field: 'title' | 'project'; value: string }

/**
 * A chat's menu actions (rename, move, pin, archive, continue here, delete), routed to the owning engine (183 §4.4);
 * a failure toasts. `shown` is the title on screen (a rename to it is no change); deleting the `active` chat goes home.
 */
export function useSessionActions(id: string, { shown, project, pinned, archived, active }: { shown: string; project: string | null; pinned: boolean; archived: boolean; active: boolean }) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const run = async (fn: () => Promise<unknown>) => {
    try {
      await fn()
      void qc.invalidateQueries({ queryKey: queryKeys.sessions })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }
  return {
    remove: async () => {
      try {
        // 183 §4.4: a parked delete (owner offline) leaves the chat open — `routed` resolves undefined.
        const done = await routed(id, async () => (await api.delete_session(id), true))
        if (done && active) void navigate({ to: '/' })
      } catch (e) {
        toast.error(e instanceof Error ? e.message : String(e))
      }
    },
    rename: async (value: string) => {
      if (!value.trim() || value === shown) return
      await run(() => routed(id, () => api.rename_session(id, value.trim())))
    },
    move: async (value: string | null) => {
      const next = value?.trim() || null
      if (next === project) return
      await run(() => routed(id, () => api.set_session_project(id, next)))
    },
    pin: () => run(() => routed(id, () => api.pin_session(id, !pinned))),
    archive: () => run(() => routed(id, () => api.archive_session(id, !archived))),
    archiveFinishedSubagents: () =>
      run(async () => {
        const res = await routed(id, () => api.archive_finished_subagents(id))
        if (!res) return
        if (res.archived.length > 0) {
          const archivedSet = new Set(res.archived)
          const st = useSessions.getState()
          const cur = st.sessions[id]?.children
          if (cur) st.setChildren(id, Object.values(cur).filter((c) => !archivedSet.has(c.id)))
        }
        toast(
          res.count === 0
            ? 'No finished subagents to archive'
            : `Archived ${res.count} finished subagent${res.count === 1 ? '' : 's'}`,
        )
      }),
    take: () => run(() => api.session_take(id, 'user')),
  }
}
export type SessionActions = ReturnType<typeof useSessionActions>

/** The inline editor `RowEdit` puts in place of a row: Enter commits (rename or move), Esc or leaving cancels. */
export function SessionEdit({ editing, setEditing, actions, className }: { editing: RowEdit; setEditing(e: RowEdit | null): void; actions: SessionActions; className?: string }) {
  const commit = () => {
    setEditing(null)
    void (editing.field === 'title' ? actions.rename(editing.value) : actions.move(editing.value))
  }
  return (
    <Input
      autoFocus
      placeholder={editing.field === 'project' ? 'New project' : undefined}
      maxLength={editing.field === 'project' ? 128 : undefined}
      value={editing.value}
      onChange={(e) => setEditing({ field: editing.field, value: e.target.value })}
      onBlur={() => setEditing(null)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') commit()
        if (e.key === 'Escape') {
          // Only the edit: an enclosing popover stays.
          e.stopPropagation()
          setEditing(null)
        }
      }}
      className={cn('h-9 rounded-[10px] text-sm', className)}
    />
  )
}

/**
 * A chat's ⋯ menu (the sidebar row's, the rail popover's): rename, open in a window, its meeting, pin, archive, continue
 * here, move to project (existing or new), move to space (when custom Spaces exist), remove from project, select (where the list selects), attach, copy id,
 * delete — with its attach picker and delete confirmation. Controlled (`open`) so a right-click can open it; the
 * confirmation too (`confirming`), so a swipe can ask it. `trigger` is the ⋯ button.
 */
export function SessionMenu({
  id,
  shown,
  pinned,
  archived,
  project,
  here,
  actions,
  open,
  onOpenChange,
  confirming,
  onConfirmingChange,
  onEdit,
  select,
  trigger,
}: {
  id: string
  shown: string
  pinned: boolean
  archived: boolean
  project: string | null
  here: boolean
  actions: SessionActions
  open: boolean
  onOpenChange(open: boolean): void
  confirming: boolean
  onConfirmingChange(open: boolean): void
  onEdit(edit: RowEdit): void
  /** The list's multi-selection: the Select / Deselect item. */
  select?: { selected: boolean; toggle(): void }
  trigger: ReactNode
}) {
  const qc = useQueryClient()
  const navigate = useNavigate()
  const [attaching, setAttaching] = useState(false)
  const meeting = useMeetingForSession(id)
  const hasSpaces = customSpaces(useSpaces().spaces).length > 0
  const children = useSessionField(id, 'children')
  const finishedSubagents = open
    ? finishedSubagentCount(id, children, qc.getQueryData<SessionSummary[]>(queryKeys.sessions))
    : 0
  /** 66 §7.8: this chat as a reference — the list row's record when the sessions query has it. */
  const asRef = (): AttachRef => {
    const row = qc.getQueryData<SessionSummary[]>(queryKeys.sessions)?.find((x) => x.id === id)
    return row ? toRef({ kind: 'session', session: row }) : { kind: 'session', id, title: shown, meta: `chat · ${project ?? 'no project'}${archived ? ' · archived' : ''}` }
  }
  return (
    <>
      <DropdownMenu open={open} onOpenChange={onOpenChange}>
        <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
        <DropdownMenuContent side="right" align="start" className="w-48">
          <DropdownMenuItem onSelect={() => onEdit({ field: 'title', value: shown })}>Rename</DropdownMenuItem>
          {canPopout() && <DropdownMenuItem onSelect={() => void openPopout({ kind: 'chat', session: id })}>Open in new window</DropdownMenuItem>}
          {meeting && (
            <>
              <DropdownMenuItem onClick={(e) => openMeeting(meeting, e.altKey, () => void navigate({ to: '/meetings/$id', params: { id: meeting } }))}>
                Open meeting
              </DropdownMenuItem>
              {canPopout() && <DropdownMenuItem onSelect={() => void openPopout({ kind: 'meeting', meeting })}>Open meeting in new window</DropdownMenuItem>}
            </>
          )}
          <DropdownMenuItem onSelect={() => void actions.pin()}>{pinned ? 'Unpin' : 'Pin'}</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void actions.archive()}>{archived ? 'Unarchive' : 'Archive'}</DropdownMenuItem>
          {finishedSubagents > 0 && (
            <Capability required={{ methods: ['archive_finished_subagents'] }} hide>
              <DropdownMenuItem onSelect={() => void actions.archiveFinishedSubagents()}>
                Archive finished subagents ({finishedSubagents})
              </DropdownMenuItem>
            </Capability>
          )}
          <DropdownMenuItem
            disabled={here}
            title={here ? 'This session already runs on this node' : undefined}
            onSelect={() => void actions.take()}
          >
            Continue here
          </DropdownMenuItem>
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>Move to project</DropdownMenuSubTrigger>
            <DropdownMenuSubContent className={SUB}>
              <ProjectItems current={project} onPick={(p) => void actions.move(p)} onNew={() => onEdit({ field: 'project', value: '' })} />
            </DropdownMenuSubContent>
          </DropdownMenuSub>
          {hasSpaces && (
            <DropdownMenuSub>
              <DropdownMenuSubTrigger>Move to space</DropdownMenuSubTrigger>
              <DropdownMenuSubContent className={SUB}>
                <SpaceItems current={project} onPick={(p) => void actions.move(p)} />
              </DropdownMenuSubContent>
            </DropdownMenuSub>
          )}
          {project && <DropdownMenuItem onSelect={() => void actions.move(null)}>Remove from project</DropdownMenuItem>}
          {select && <DropdownMenuItem onSelect={select.toggle}>{select.selected ? 'Deselect' : 'Select'}</DropdownMenuItem>}
          <DropdownMenuItem onSelect={() => setAttaching(true)}>Attach to chat…</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void navigator.clipboard.writeText(id)}>
            Copy id
          </DropdownMenuItem>
          <DropdownMenuItem variant="destructive" onSelect={() => onConfirmingChange(true)}>
            Delete
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {attaching && <ChatPicker open onOpenChange={setAttaching} item={asRef()} />}
      <AlertDialog open={confirming} onOpenChange={onConfirmingChange}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete chat?</AlertDialogTitle>
            <AlertDialogDescription>
              “{shown}” and any subagent chats under it are removed for good.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => void actions.remove()}>Delete</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

/** A pinned chat's muted pin, leftmost in its list row (the sidebar's, the rail popover's). */
export function PinnedGlyph() {
  return (
    <span role="img" aria-label="Pinned" title="Pinned" className="flex shrink-0 text-fg-tertiary/70">
      <Pin className="size-3.5" />
    </span>
  )
}

/**
 * One chat in the list: title (live from `TitleChanged`; the tooltip adds its tags), project pill (51 §3), active
 * highlight, hover `…` menu (`SessionMenu`) with pin, archive, inline rename, move to project (existing or new) and
 * delete. ⌘-click / ⇧-click / menu > Select feed the list's multi-selection. An archived row (51 §3) renders muted and
 * its menu offers Unarchive.
 */
export const SessionItem = memo(function SessionItem({
  id,
  title,
  created,
  updatedAt,
  finishedAt,
  tags,
  pinned,
  archived,
  project,
  owner,
  epoch,
  here,
  remoteEngine,
  meshId,
  running,
  endless,
  log = false,
  memory,
  agent,
  model,
  harnessModel,
  subagents,
  active,
  inActiveSection = false,
  openInPane = false,
  selected,
  selecting,
  select,
  ticked = false,
  tick,
}: {
  id: string
  title: string
  created: string
  /** Last message/update timestamp (`SessionSummary.updated_at`). */
  updatedAt?: string
  /** Last turn finish timestamp (`SessionSummary.finished_at`). */
  finishedAt?: string | null
  tags: string[]
  pinned: boolean
  archived: boolean
  project: string | null
  /** Owner engine id, its epoch and whether that is this engine (68 §5). */
  owner: string
  epoch: number
  here: boolean
  /** The node running a helper this engine holds a proxy row for (`SessionSummary.remote_engine`); where it runs, not `owner`. */
  remoteEngine?: string | null
  /** Shape A: paired mesh id this on-device session is scoped to, if any. */
  meshId?: string | null
  /** 183 W-7: `list_sessions.running` — for a row owned elsewhere, the replica's open turn. */
  running: boolean
  /** 137 §11.3: `SessionSummary.memory === 'endless'`; the ∞ glyph after the title. */
  endless: boolean
  /** 235 §9: `SessionSummary.memory === 'log'`; compact `log` marker after the title. */
  log?: boolean
  /** Context / memory mode (`SessionSummary.memory`). */
  memory?: string
  /** External ACP harness name (`SessionSummary.agent`), or `null`/`undefined` for native theuth sessions. */
  agent?: string | null
  /** Session model id (`SessionSummary.model`). */
  model?: string
  /** Model reported by an external harness (`SessionSummary.harness_model`). */
  harnessModel?: string | null
  /** Its subtree from `list_sessions` (all depths); absent when it has none. */
  subagents: readonly SessionSummary[] | undefined
  active: boolean
  /** Whether the sidebar listed this row under its Active section (running, busy, or lingering). */
  inActiveSection?: boolean
  /** Whether the session is open in any desktop pane (`SessionList` split panes). */
  openInPane?: boolean
  selected: boolean
  selecting: boolean
  select(id: string, mode: SelectMode): void
  /** Tick mode (`Ticks`, the broadcast picker): an always-shown checkbox leads the row and a click ticks it; no link,
   * menu, drag, swipe or pop-out. */
  ticked?: boolean
  tick?(id: string): void
}) {
  const liveTags = useSessionField(id, 'tags') ?? tags
  const liveAgent = useSessionField(id, 'agent') ?? agent
  const liveModel = useSessionField(id, 'model') ?? model
  const isMobile = useSidebarIsMobile()
  const { setOpenMobile } = useSidebarActions()
  const shown = useRowTitle(id, title, created)
  const tip = liveTags.length ? `${shown} · ${liveTags.join(', ')}` : shown
  const drag = useSessionDrag(id, shown)
  const hasMeshChip = useEngines((s) => meshBadgeName(s.active, s.engines, meshId) !== undefined)
  const liveTurn = useSessions((s) => turnActivity({ here, running }, s.sessions[id]) !== 'idle' || Boolean(s.sessions[id]?.running))
  const inPane = usePanes((s) => !isMobile && chatLeaves(s.leaves).includes(id))
  const twoRow = pinned || active || inActiveSection || openInPane || inPane || liveTurn
  const showChips = !tick && twoRow
  const resolvedMemory = memory ?? (endless ? 'endless' : log ? 'log' : 'epochs')
  const lastActive = lastActiveIsoFor({ finishedAt, updatedAt, created, running: liveTurn })
  // Inline editor: the title, or the name of a new project.
  const [editing, setEditing] = useState<RowEdit | null>(null)
  const [confirming, setConfirming] = useState(false)
  const [menuOpen, setMenuOpen] = useState(false)
  const actions = useSessionActions(id, { shown, project, pinned, archived, active })

  // Touch: swipe left (right to left) archives; swipe right opens the same Delete confirmation as the menu.
  const swipe = useRowSwipe({ onSwipeLeft: () => void actions.archive(), onSwipeRight: () => setConfirming(true) })

  const body = (
    <>
      {pinned && <PinnedGlyph />}
      {isHarnessSession(liveAgent) && (
        <span role="img" aria-label={liveAgent} title={liveAgent} className="flex shrink-0 text-fg-tertiary">
          <HarnessGlyph agent={liveAgent} className="size-3.5" />
        </span>
      )}
      <SessionActivity id={id} here={here} running={running} />
      <SessionPending id={id} />
      <SessionSubagents subagents={subagents} />
      <span className="min-w-0 truncate">{shown}</span>
      {!showChips && endless && (
        <span role="img" aria-label="Fractal context" className="shrink-0 text-sm leading-4 text-fg-tertiary">
          ∞
        </span>
      )}
      {!showChips && log && (
        <span role="img" aria-label="Log context" className="shrink-0 font-mono text-[10px] leading-4 text-fg-tertiary">
          log
        </span>
      )}
      <MeshChip meshId={meshId} className="ml-auto" />
      <MachineChip row={{ owner, epoch, here, remote_engine: remoteEngine }} agent={liveAgent} className={hasMeshChip ? undefined : 'ml-auto'} />
    </>
  )

  if (tick)
    return (
      <SidebarMenuButton asChild className={cn('h-9 cursor-pointer rounded-[10px] px-2.5', archived && 'text-fg-tertiary')}>
        <label title={tip}>
          <input type="checkbox" className="size-4 shrink-0 accent-foreground" checked={ticked} onChange={() => tick(id)} />
          {body}
        </label>
      </SidebarMenuButton>
    )

  return (
    <div className="group/menu-item group/popout-row relative min-w-0 overflow-x-clip">
      {swipe.dx !== 0 && (
        <div aria-hidden className={cn('absolute inset-0 flex items-center rounded-[10px] px-3', swipe.dx > 0 ? 'justify-start bg-danger-bg text-danger' : 'justify-end bg-warning-bg text-warning')}>
          {swipe.dx > 0 ? <Trash2 className="size-4" /> : <Archive className="size-4" />}
        </div>
      )}
      {editing !== null ? (
        <SessionEdit editing={editing} setEditing={setEditing} actions={actions} />
      ) : (
        <div {...swipe.handlers} style={swipe.style} className={cn('relative rounded-[10px]', swipe.dx !== 0 && 'bg-sidebar')}>
          <SidebarMenuButton
            asChild
            isActive={active}
            aria-selected={selected}
            className={cn(
              twoRow
                ? 'grid h-auto grid-cols-1 gap-1 rounded-[10px] px-2.5 py-1.5 pointer-coarse:h-auto group-has-data-[sidebar=menu-action]/menu-item:pr-2.5!'
                : cn('h-9 rounded-[10px] px-2.5', canPopout() && !isMobile && 'pointer-fine:pr-16!'),
              selected && 'bg-sidebar-accent',
              archived && 'text-fg-tertiary',
            )}
          >
            <Link
              to="/c/$session"
              params={{ session: id }}
              title={tip}
              {...drag}
              onContextMenu={(e) => {
                // A long press that became a drag is eaten by `drag.onContextMenuCapture` before this runs.
                e.preventDefault()
                setMenuOpen(true)
              }}
              onClick={(e) => {
                if (!touch() && (selecting || e.metaKey || e.shiftKey)) {
                  e.preventDefault()
                  select(id, e.shiftKey ? 'range' : 'toggle')
                } else {
                  select(id, 'clear')
                  if (isMobile) {
                    usePanes.getState().show(id)
                    setOpenMobile(false)
                  } else if (!e.defaultPrevented && e.button === 0 && !e.ctrlKey && !e.altKey) {
                    openTabInActivePane({ kind: 'chat', session: id })
                  }
                }
              }}
            >
              {twoRow ? (
                <>
                  <div
                    data-session-line="1"
                    className={cn(
                      'flex min-w-0 items-center gap-2 pr-6',
                      canPopout() && !isMobile && 'pointer-fine:pr-14',
                    )}
                  >
                    {selecting && (
                      <span
                        className={cn(
                          'flex size-4 shrink-0 items-center justify-center rounded-[4px] border border-fg-tertiary',
                          selected && 'border-foreground bg-foreground text-background',
                        )}
                      >
                        {selected && <Check className="size-3 stroke-[3]" />}
                      </span>
                    )}
                    {body}
                  </div>
                  <SessionMetaChips
                    project={project}
                    memory={resolvedMemory}
                    lastActive={lastActive}
                    agent={liveAgent}
                    model={liveModel}
                    harnessModel={harnessModel}
                  />
                </>
              ) : (
                <>
                  {selecting && (
                    <span
                      className={cn(
                        'flex size-4 shrink-0 items-center justify-center rounded-[4px] border border-fg-tertiary',
                        selected && 'border-foreground bg-foreground text-background',
                      )}
                    >
                      {selected && <Check className="size-3 stroke-[3]" />}
                    </span>
                  )}
                  {body}
                </>
              )}
            </Link>
          </SidebarMenuButton>
          <SidebarPopoutButton target={{ kind: 'chat', session: id }} className={twoRow ? 'top-1.5 right-8' : 'top-2 right-8'} />
          <SessionMenu
            id={id}
            shown={shown}
            pinned={pinned}
            archived={archived}
            project={project}
            here={here}
            actions={actions}
            open={menuOpen}
            onOpenChange={setMenuOpen}
            confirming={confirming}
            onConfirmingChange={setConfirming}
            onEdit={setEditing}
            select={{ selected, toggle: () => select(id, 'toggle') }}
            trigger={
              <SidebarMenuAction showOnHover className={twoRow ? 'top-1.5 right-2' : 'top-2 right-2'} aria-label="Chat options">
                <MoreHorizontal />
              </SidebarMenuAction>
            }
          />
        </div>
      )}
    </div>
  )
})
