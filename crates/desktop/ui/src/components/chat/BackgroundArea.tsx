import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { CornerLeftUp } from 'lucide-react'
import { memo, type ReactNode, type RefObject, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useSessionDrag } from '@/components/chat/Panes'
import { motionAllowed } from '@/lib/animations'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { chatName } from '@/lib/attach'
import { cn } from '@/lib/utils'
import { notify as toast } from '@/lib/notify'
import { liveRows, modelLabel } from '@/components/agents/sessions'
import { nonStreamChildren } from '@/lib/streams'
import { backgroundColors } from '@/lib/background-colors'
import { usePanes } from '@/lib/panes'
import { fmtThought } from '@/lib/time'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { PendingReminderView } from '@/rpc/bindings/method.agent.output'
import { useScope } from '@/store/engine-scope'
import { isWaiting } from '@/lib/session-tree'
import { useSessionField } from '@/store/sessions'
import { KernelStrip, useSessionKernels } from '@/components/cells/KernelStrip'
import { BackgroundCard } from './BackgroundCard'
import { BackgroundDashes, SubagentDashes, SubagentLink } from './SubagentStrip'
import { CategoryMark } from './CategoryMark'
import { openSurface, surfaceOf } from './slash'
import { TodoCard } from './TodoCard'
import { TrayTiles, trayHasItems, useTray } from './TrayItems'
import { isSwipeDown, useTrayFit } from './tray-fit'
import { ArtifactsCard } from './ArtifactsCard'
import { LinksCard, LinksDash } from './LinksTray'
import { DocsCards, DocsDashes } from './DocsTray'
import { useChatLinks } from '@/lib/chat-links'
import { useSessionDocs } from '@/lib/chat-docs'
import { DOC_DASH_KINDS } from '@/lib/chat-docs-types'
import { EnvChipsBar } from '@/components/environments/EnvChipsBar'

function useClock(enabled: boolean) {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (!enabled) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [enabled])
  return now
}

export function countdown(firesAt: number, now: number): string {
  const seconds = Math.max(0, Math.ceil(firesAt - now / 1000))
  if (!seconds) return 'due now'
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor(seconds / 60) % 60
  const tail = `${String(minutes).padStart(hours ? 2 : 1, '0')}:${String(seconds % 60).padStart(2, '0')}`
  return hours ? `${hours}:${tail}` : tail
}

/**
 * One grabber, fixed against the composer; every populated category opens above it: the to-dos, the tiles (terminals,
 * kernels, browser, artifacts, subagents, jobs, desktop, CodeMap — the panels moved out of the header), then the cards.
 * The activity dashes grow out of the bar's ends on its row (subagents left, preceded by a subagent's up-to-parent
 * circle; jobs · terminals · kernels · browsers · artifacts · desktop · reminders · links right), the `trailing`
 * Advisor pill last.
 */
export const BackgroundArea = memo(function BackgroundArea({ session, trailing }: { session: string; trailing?: ReactNode }) {
  const { sessions: store } = useScope()
  const api = useApi()
  const canListSessions = useQuerySupport(['list_sessions'])
  const { data: sessions } = useQuery({
    enabled: canListSessions,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
  })
  const parent = useSessionField(session, 'parent')
  const observed = useSessionField(session, 'observed')
  const shown = useSessionField(session, 'todosShown') ?? false
  const todos = useSessionField(session, 'todos')
  const stale = useSessionField(session, 'todosStale')
  const children = useSessionField(session, 'children')
  const agents = useMemo(() => liveRows(nonStreamChildren(children)), [children])
  const jobs = useSessionField(session, 'jobs')
  const terminals = useSessionField(session, 'terminals')
  const ptys = useSessionField(session, 'ptys')
  const reminders = useSessionField(session, 'reminders')
  const details = useSessionField(session, 'reminderDetails')
  const subagentsExpanded = useSessionField(session, 'subagentsExpanded') ?? false
  const jobsExpanded = useSessionField(session, 'jobsExpanded') ?? false
  const links = useChatLinks(session)
  const docs = useSessionDocs(session)
  const hasDocs = DOC_DASH_KINDS.some((k) => docs[k].length > 0)
  const remindersExpanded = useSessionField(session, 'remindersExpanded') ?? false
  const kernelsExpanded = useSessionField(session, 'kernelsExpanded') ?? false
  const kernels = useSessionKernels(session)
  const tray = useTray(session)

  const hasTodos = !!todos && (!!todos.items.length || stale)
  const terminalCount = useMemo(() => {
    if (!terminals?.size && !ptys?.size) return 0
    if (!ptys?.size) return terminals!.size
    if (!terminals?.size) return ptys.size
    return new Set([...terminals, ...ptys]).size
  }, [terminals, ptys])
  const jobCount = jobs?.size ?? 0
  const reminderCount = reminders?.size ?? 0
  const busyKernels = kernels.filter((k) => k.phase !== 'ready').length
  // `agents` (liveRows) is the uncapped stripRows, so every dash the row could show keeps the bar visible; so does any
  // panel (`trayHasItems`), the bar being its only way in.
  const hasActivity = hasTodos || !!agents.length || jobCount > 0 || terminalCount > 0 || kernels.length > 0 || reminderCount > 0 || links.length > 0 || hasDocs || trayHasItems(tray)
  const sessionRow = useMemo(() => sessions?.find((s) => s.id === session), [sessions, session])
  const parentId = parent ?? sessionRow?.parent ?? null
  const isObserved = Boolean(observed ?? sessionRow?.observed)
  const parentRow = useMemo(() => (parentId ? sessions?.find((s) => s.id === parentId) : undefined), [sessions, parentId])
  const parentName = parentRow ? (parentRow.name ?? chatName(parentRow)) : 'Untitled chat'
  const showParent = Boolean(parentId) && !isObserved

  const now = useClock(hasActivity && shown)
  // The opening glide reads the drawer's cap (`useTrayFit`, which needs the stage `useHorizonWarp` makes) through this ref.
  const limitRef = useRef<() => number | null>(() => null)
  const { mounted, phase, shellRef, stageRef, pillRef } = useHorizonWarp(session, hasActivity && shown, limitRef)
  const anchorRef = useRef<HTMLDivElement>(null)
  const { fit, measure } = useTrayFit(hasActivity && mounted, anchorRef, stageRef)
  limitRef.current = measure
  // A capped drawer opens at its bottom: the cards nearest the handle, and the last one clear of the cut at the anchor.
  const settled = phase === 'open'
  useLayoutEffect(() => {
    const shell = shellRef.current
    if (settled && fit.capped && shell) shell.scrollTop = shell.scrollHeight
  }, [settled, fit.capped, shellRef])
  const dashRowRef = useRef<HTMLDivElement>(null)
  // A swipe down on the grabber closes the drawer; the click that may end it is then not a tap. Landing resets it.
  const swipeFrom = useRef<{ x: number; y: number } | null>(null)
  const swiped = useRef(false)
  const focused = usePanes((s) => s.focused === session)
  useEffect(() => {
    if (!focused) return
    const on = (e: Event) => {
      if (surfaceOf(e) === 'todos') store.getState().setTodosShown(session, !store.getState().sessions[session]?.todosShown)
    }
    window.addEventListener('theuth:open', on)
    return () => window.removeEventListener('theuth:open', on)
  }, [session, store, focused])

  useEffect(() => {
    if (!hasActivity || !shown) return
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Element | null
      if (!target) return
      if (shellRef.current?.contains(target)) return
      if (dashRowRef.current?.contains(target)) return
      if (
        target.closest(
          '[data-dash-row], [data-radix-popper-content-wrapper], [data-slot="sheet-content"], [data-slot="sheet-overlay"], [data-slot="dialog-content"], [data-slot="dialog-overlay"]',
        )
      ) {
        return
      }
      store.getState().setTodosShown(session, false)
    }
    document.addEventListener('pointerdown', onPointerDown)
    return () => document.removeEventListener('pointerdown', onPointerDown)
  }, [hasActivity, shown, session, store, shellRef])

  const hasEnvs = tray.environments.length > 0
  if (!hasActivity && !showParent) {
    if (!hasEnvs && !trailing) return null
    return (
      <>
        {hasEnvs && <EnvChipsBar session={session} active={tray.environments} inherited={tray.inheritedEnvironments} />}
        {trailing && <div className="mx-auto flex min-h-7 w-full shrink-0 select-none items-center justify-center px-4 text-xs text-fg-tertiary md:max-w-[768px]">{trailing}</div>}
      </>
    )
  }
  const waiting = agents.filter((a) => a.state.state === 'approval').length
  const pending = [...(reminders ?? [])].map((id) => details?.get(id)).filter((r): r is PendingReminderView => !!r)
  const next = pending.length ? Math.min(...pending.map((r) => r.fires_at)) : null
  const blockId = `background-${session}`
  const label = shown ? 'Hide background activity' : 'Show background activity'
  const exiting = phase === 'exiting'
  return (
    <>
      {/* A zero-height anchor on the transcript's bottom edge: the shell hangs above it, so the cards float over the chat
          instead of pushing it up onto a pane-coloured band. The shell and the gaps between cards let clicks and wheel
          through to the transcript (`pointer-events-none`); only the cards themselves take them. The shell reaches 20px
          below the anchor and the stage pads that back (`pb-6` = the old `pb-1` + 20px), with `pt-3` on top: room for the
          cards' drop shadow inside the shell's clip, the cards themselves where they were. The drawer paints no background of its
          own: the composer's fade and the chat show through it as they always did, and nothing on the shell or above it may
          create a backdrop root (`clip-path`, `filter`, `mask`, ...): the cards' `backdrop-filter` would blur nothing. Only a
          stack taller than the pane (`useTrayFit`) changes the shell: it scrolls, so it takes touch (`pointer-events-auto`) and
          sits on the anchor (`bottom-0`, stage `pb-1`: the overhang and its padding are dropped), so its own scrolling edge
          cuts a scrolled card at the anchor and never over the grabber. */}
      {hasActivity && mounted && (
        <div ref={anchorRef} data-tray-anchor="" className="relative z-20 h-0 w-full shrink-0">
          <div
            id={blockId}
            ref={shellRef}
            aria-hidden={exiting || undefined}
            data-capped={fit.capped || undefined}
            style={fit.max === null ? undefined : { maxHeight: fit.max }}
            className={cn(
              'pointer-events-none absolute inset-x-0 mx-auto w-full max-w-[768px] px-4',
              fit.capped ? 'bottom-0' : '-bottom-5',
              // While gliding, the stage sits on the shell's floor: the growing height reveals it from the grabber up, in one motion.
              // Open, an overflowing stack scrolls inside the shell (`fit.max` caps it to the pane under the header).
              phase === 'open' ? 'max-h-[calc(var(--visible-band,100dvh)/2)] overflow-y-auto overscroll-contain [-webkit-overflow-scrolling:touch]' : 'flex flex-col justify-end overflow-hidden',
              // A capped drawer scrolls, so its shell takes the touch (an uncapped one lets every gap through, as ever).
              fit.capped && 'pointer-events-auto',
            )}
          >
            <div
              ref={stageRef}
              className={cn(
                'horizon-stage flex flex-col gap-1.5 pt-3',
                fit.capped ? 'pb-1' : 'pb-6',
                // Cards take pointer input; the tiles' column is a wrapper too, so only its tiles do.
                !exiting && '[&>*]:pointer-events-auto [&>[data-tray-tiles]]:pointer-events-none [&>[data-tray-tiles]>*]:pointer-events-auto',
                phase === 'entering' && 'horizon-in',
                exiting && 'horizon-out',
              )}
            >
              {hasTodos && <TodoCard session={session} />}
              <TrayTiles tray={tray} />
              {tray.artifacts.length > 0 && <ArtifactsCard session={session} artifacts={tray.artifacts} settled={phase === 'open'} />}
              {!!agents.length && (
                <BackgroundCard title="Subagents" color={backgroundColors.subagents.bg} summary={`${agents.length} live${waiting ? ` · ${waiting} waiting on approval` : ''}`} expanded={subagentsExpanded} onExpanded={(open) => store.getState().setBackgroundExpanded(session, 'subagents', open)}>
                  <ul>
                    {agents.map((row) => (
                      <li key={row.id}>
                        <SubagentLink row={row} className="flex min-h-8 items-center gap-2 rounded py-1 outline-none hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11">
                          <CategoryMark color={backgroundColors[row.state.state === 'approval' ? 'approval' : 'subagents'].bg} />
                          <span className="min-w-0 flex-1"><span className="block truncate font-medium">{row.name}</span><span className="block truncate text-fg-tertiary">{modelLabel(row)}</span></span>
                          <span className="text-fg-secondary">{row.state.state === 'approval' ? 'waiting on approval' : row.state.state === 'awaiting' ? 'waiting on peer' : isWaiting(row) ? 'waiting' : 'running'}</span>
                          <span className="shrink-0 text-fg-tertiary tabular-nums">{row.started_at ? fmtThought(Math.max(0, now - Date.parse(row.started_at))) ?? '0s' : '—'}</span>
                        </SubagentLink>
                      </li>
                    ))}
                  </ul>
                </BackgroundCard>
              )}
              {/* Jobs are non-PTY jobs only: terminals are their own category (the Terminals tile, the terminal dashes). */}
              {jobCount > 0 && (
                <BackgroundCard title="Jobs" color={backgroundColors.jobs.bg} summary={`${jobCount} running`} expanded={jobsExpanded} onExpanded={(open) => store.getState().setBackgroundExpanded(session, 'jobs', open)}>
                  {jobsExpanded && <JobsRows session={session} active={shown} />}
                </BackgroundCard>
              )}
              {kernels.length > 0 && (
                <BackgroundCard title="Kernels" color={backgroundColors.kernels.bg} summary={`${kernels.length} live${busyKernels ? ` · ${busyKernels} busy` : ''}`} expanded={kernelsExpanded} onExpanded={(open) => store.getState().setBackgroundExpanded(session, 'kernels', open)}>
                  {kernelsExpanded && <KernelStrip session={session} inBar />}
                </BackgroundCard>
              )}
              {reminderCount > 0 && (
                <BackgroundCard title="Reminders" color={backgroundColors.reminders.bg} summary={`${reminderCount} pending${next === null ? '' : ` · ${countdown(next, now) === 'due now' ? 'due now' : `in ${countdown(next, now)}`}`}`} expanded={remindersExpanded} onExpanded={(open) => store.getState().setBackgroundExpanded(session, 'reminders', open)}>
                  {remindersExpanded && <ul>{[...(reminders ?? [])].map((id) => <ReminderRow key={id} session={session} id={id} reminder={details?.get(id)} now={now} />)}</ul>}
                </BackgroundCard>
              )}
              {links.length > 0 && <LinksCard session={session} links={links} settled={phase === 'open'} />}
              {hasDocs && <DocsCards session={session} docs={docs} settled={phase === 'open'} />}
            </div>
          </div>
        </div>
      )}
      {/* 1fr auto 1fr keeps the bar centred whatever each side holds. A side that runs out of width wraps upward
          (`flex-wrap-reverse`): the first dashes stay on the bottom row, level with the bar (`items-end`), the rest
          stack above in the same order; nothing overflows the pane sideways. Their -m-3 lets the dashes (and the
          subagent's up-to-parent circle) reach into the button's padding so they sit a dash-gap from the bar's ends. The grabber
          is outside the drawer's scroller (the shell above hangs off the anchor): a 44 px hit box (`h-11`, `-my-2.5` keeps its
          24 px of layout so the pill stays on the fade line), `touch-none` so a swipe down reaches the pointer handlers. */}
      <div ref={dashRowRef} data-dash-row="" data-open={hasActivity && shown ? 'true' : undefined} className="mx-auto grid min-h-6 w-full max-w-[768px] shrink-0 select-none grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] items-end px-4 text-xs text-fg-tertiary">
        <div className="pointer-events-none -mr-3 flex min-w-0 items-end justify-end gap-1.5">
          {showParent && <ParentUpButton id={parentId!} name={parentName} />}
          {hasActivity && agents.length > 0 && (
            <div className="tray-dash-side tray-dash-left pointer-events-none relative z-10 flex min-w-0 items-end justify-end py-1 [&>*]:pointer-events-auto">
              <SubagentDashes session={session} />
            </div>
          )}
        </div>
        {hasActivity ? (
          <button type="button" aria-expanded={shown} aria-controls={blockId} aria-label={label} title={label} {...noSidebarSwipe}
          onPointerDown={(e) => {
            swiped.current = false
            swipeFrom.current = shown ? { x: e.clientX, y: e.clientY } : null
          }}
          onPointerMove={(e) => {
            const from = swipeFrom.current
            if (!from || !isSwipeDown(e.clientX - from.x, e.clientY - from.y)) return
            swipeFrom.current = null
            swiped.current = true
            store.getState().setTodosShown(session, false)
          }}
          onPointerUp={(e) => {
            const from = swipeFrom.current
            swipeFrom.current = null
            if (!from || !isSwipeDown(e.clientX - from.x, e.clientY - from.y)) return
            swiped.current = true
            store.getState().setTodosShown(session, false)
          }}
          onPointerCancel={() => { swipeFrom.current = null }}
          onClick={() => {
            if (swiped.current) {
              swiped.current = false
              return
            }
            // The grabber opens the area with the Links, Artifacts and document cards folded to their headers; only their dashes open them expanded.
            if (!shown) {
              const st = store.getState()
              st.setBackgroundExpanded(session, 'links', false)
              st.setBackgroundExpanded(session, 'artifacts', false)
              for (const kind of DOC_DASH_KINDS) st.setBackgroundExpanded(session, kind, false)
            }
            store.getState().setTodosShown(session, !shown)
          }} className="group relative -my-2.5 flex h-11 w-20 shrink-0 cursor-pointer touch-none select-none items-center justify-center rounded-md outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 after:absolute after:inset-y-0 after:-inset-x-1">
            <span ref={pillRef} className="tray-grabber-pill h-[5px] w-12 rounded-full bg-fg-tertiary/40 group-hover:bg-fg-secondary group-active:bg-fg-secondary" />
          </button>
        ) : (
          <div className="h-6 w-20 shrink-0" aria-hidden="true" />
        )}
        <div className="tray-dash-side tray-dash-right pointer-events-none relative z-10 -ml-3 flex min-w-0 items-end gap-3 [&>*]:pointer-events-auto">
          {hasActivity && (
            <div className="flex min-w-0 flex-wrap-reverse items-end justify-start gap-x-[7px] py-1">
              <BackgroundDashes session={session} tray={tray} />
              <LinksDash session={session} links={links} />
              <DocsDashes session={session} docs={docs} />
            </div>
          )}
          {trailing && <div className="flex shrink-0 items-center">{trailing}</div>}
        </div>
      </div>
      {hasEnvs && <EnvChipsBar session={session} active={tray.environments} inherited={tray.inheritedEnvironments} />}
    </>
  )
})

/** Compact circular up-to-parent control for a subagent view; lives in the same left-side slot as `<SubagentDashes />`. */
function ParentUpButton({ id, name }: { id: string; name: string }) {
  const drag = useSessionDrag(id, name)
  const label = `Open parent: ${name}`
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Link
          to="/c/$session"
          params={{ session: id }}
          {...drag}
          aria-label={label}
          className="pointer-events-auto relative z-10 flex size-6 shrink-0 items-center justify-center rounded-full border border-border-subtle bg-layer-1 text-fg-secondary shadow-xs transition-colors hover:bg-surface-hover hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring touch-manipulation after:absolute after:-inset-2"
        >
          <CornerLeftUp className="size-3.5" />
        </Link>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  )
}

type HorizonPhase = 'closed' | 'entering' | 'open' | 'exiting'
const HORIZON_MS = 320
const HORIZON_CLOSE_EASE = 'cubic-bezier(0.55, 0.05, 0.85, 0.3)'
// Exact time-reversal of `HORIZON_CLOSE_EASE`: (1 - x2, 1 - y2, 1 - x1, 1 - y1).
const HORIZON_OPEN_EASE = 'cubic-bezier(0.15, 0.7, 0.45, 0.95)'

/**
 * 3 · Folded Horizon (1x) lifecycle for the session details drawer above the grabber:
 * - Closing locks the current height, glides `H → 0` while folding flat (`horizon-out`), pulses the grabber pill on
 *   absorption, then unmounts.
 * - Opening plays the exact opposite motion: measures the untransformed layout height and glides `0 → H` with the
 *   time-reversed curve while the inner stage runs `bg-horizon-down` in reverse (`horizon-in`).
 * Under reduced motion or zero-height headless layouts (jsdom), open/close settle instantly.
 */
function useHorizonWarp(session: string, shown: boolean, limit: RefObject<() => number | null>) {
  const [phase, setPhase] = useState<HorizonPhase>(shown ? 'open' : 'closed')
  const shellRef = useRef<HTMLDivElement>(null)
  const stageRef = useRef<HTMLDivElement>(null)
  const pillRef = useRef<HTMLSpanElement>(null)
  const prev = useRef({ session, shown })
  const timers = useRef<number[]>([])

  const clearTimers = () => {
    for (const id of timers.current) clearTimeout(id)
    timers.current = []
  }

  const pulsePill = (cls: 'tray-pill-launch' | 'tray-pill-absorb') => {
    const pill = pillRef.current
    if (!pill || !motionAllowed()) return
    pill.classList.remove('tray-pill-launch', 'tray-pill-absorb')
    void pill.offsetWidth
    pill.classList.add(cls)
  }

  useLayoutEffect(() => {
    const sameSession = prev.current.session === session
    const wasShown = prev.current.shown
    prev.current = { session, shown }

    if (!sameSession) {
      clearTimers()
      if (shellRef.current) {
        shellRef.current.style.transition = ''
        shellRef.current.style.height = ''
      }
      setPhase(shown ? 'open' : 'closed')
      return
    }
    if (wasShown === shown) return
    clearTimers()

    if (shown) {
      if (!motionAllowed()) {
        setPhase('open')
        return
      }
      pulsePill('tray-pill-launch')
      setPhase('entering')
      return
    }

    const shell = shellRef.current
    const startH = shell?.getBoundingClientRect().height ?? 0
    if (!motionAllowed() || !shell || startH <= 0) {
      if (shell) {
        shell.style.transition = ''
        shell.style.height = ''
      }
      setPhase('closed')
      return
    }

    shell.style.transition = 'none'
    shell.style.height = `${startH}px`
    void shell.offsetHeight
    shell.style.transition = `height ${HORIZON_MS}ms ${HORIZON_CLOSE_EASE}`
    shell.style.height = '0px'
    setPhase('exiting')

    timers.current.push(
      window.setTimeout(() => pulsePill('tray-pill-absorb'), HORIZON_MS - 90),
      window.setTimeout(() => {
        if (shellRef.current) {
          shellRef.current.style.transition = ''
          shellRef.current.style.height = ''
        }
        setPhase('closed')
      }, HORIZON_MS + 25),
    )
  }, [session, shown])

  useLayoutEffect(() => {
    if (phase !== 'entering') return
    const shell = shellRef.current
    const stage = stageRef.current
    if (!shell || !stage) return

    shell.style.transition = 'none'
    shell.style.height = 'auto'
    // `offsetHeight` is layout height, unaffected by `.horizon-in`'s 3D transform; fall back to
    // `getBoundingClientRect` for headless layouts (jsdom) where layout height is 0.
    const targetH = stage.offsetHeight || stage.getBoundingClientRect().height
    if (targetH <= 0) {
      shell.style.transition = ''
      shell.style.height = ''
      setPhase('open')
      return
    }

    const maxH = limit.current() ?? (typeof window !== 'undefined' ? Math.max(120, Math.floor(window.innerHeight / 2)) : targetH)
    const clampedH = Math.min(targetH, maxH)
    shell.style.height = '0px'
    void shell.offsetHeight
    shell.style.transition = `height ${HORIZON_MS}ms ${HORIZON_OPEN_EASE}`
    shell.style.height = `${clampedH}px`

    const done = window.setTimeout(() => {
      if (shellRef.current) {
        shellRef.current.style.transition = ''
        shellRef.current.style.height = ''
      }
      setPhase('open')
    }, HORIZON_MS + 25)
    timers.current.push(done)
  }, [phase])

  useEffect(() => () => clearTimers(), [])

  return { mounted: shown || phase !== 'closed', phase, shellRef, stageRef, pillRef }
}

/**
 * The Jobs card's rows: running non-PTY jobs. `list_jobs` returns PTYs too; they belong to the Terminals category alone,
 * as `JobStarted.pty` / `list_live_counts` already split them into `terminals`, never `jobs`.
 */
export const jobRows = <J extends { state: string; pty: boolean }>(jobs: J[] | undefined): J[] => jobs?.filter((j) => j.state === 'running' && !j.pty) ?? []

/** Mounted only while the visible Jobs card is expanded. */
function JobsRows({ session, active }: { session: string; active: boolean }) {
  const api = useApi()
  const canList = useQuerySupport(['list_jobs'])
  const canKill = useQuerySupport(['cancel_job'])
  const [killing, setKilling] = useState<string | null>(null)
  const query = useQuery({ queryKey: queryKeys.jobs(session), queryFn: () => api.list_jobs(session), enabled: canList && active, refetchInterval: active ? 2000 : false, staleTime: 0 })
  const now = useClock(active)
  const kill = async (id: string) => {
    setKilling(id)
    try {
      await api.cancel_job(session, id)
      await query.refetch()
    } catch (e) {
      toast.error(String(e))
    } finally {
      setKilling(null)
    }
  }
  const rows = jobRows(query.data)
  return (
    <>
      {!canList ? <p role="status">Jobs unavailable on this engine.</p> : query.error ? <p role="alert">{query.error.message}</p> : query.isPending ? <p role="status">Loading jobs…</p> : !rows.length ? <p role="status">No running jobs.</p> : (
        <ul>{rows.map((job) => (
          <li key={job.id} className="flex min-h-8 items-center gap-2 py-1">
            <CategoryMark color={backgroundColors.jobs.bg} />
            <span className="min-w-0 flex-1 truncate font-mono" title={job.command}>{job.command}</span>
            <span className="shrink-0 text-fg-tertiary tabular-nums">{fmtThought(Number(job.secs) * 1000 + Math.max(0, now - query.dataUpdatedAt)) ?? '0s'}</span>
            {canKill && <button type="button" disabled={killing !== null} onClick={() => void kill(job.id)} className="relative shrink-0 touch-manipulation rounded border px-1.5 py-0.5 hover:bg-layer-2 disabled:opacity-50 pointer-coarse:min-h-10 pointer-coarse:px-2.5 after:absolute after:-inset-y-1.5 after:-inset-x-1">{killing === job.id ? 'Killing…' : 'Kill'}</button>}
          </li>
        ))}</ul>
      )}
      <button type="button" className="mt-1 block w-full text-right text-fg-tertiary hover:text-foreground pointer-coarse:min-h-10" onClick={() => { usePanes.getState().focus(session); openSurface('jobs') }}>All jobs in ⋯ › Jobs</button>
    </>
  )
}

function ReminderRow({ session, id, reminder, now }: { session: string; id: string; reminder?: PendingReminderView; now: number }) {
  const api = useApi()
  const { sessions: store } = useScope()
  const canCancel = useQuerySupport(['cancel_reminder'])
  const [cancelling, setCancelling] = useState(false)
  const cancel = async () => {
    setCancelling(true)
    try {
      await api.cancel_reminder(session, id)
      store.getState().applyEvents([{ type: 'ReminderCancelled', session, id }])
    } catch (e) {
      toast.error(String(e))
    } finally {
      setCancelling(false)
    }
  }
  return (
    <li className="flex min-h-8 items-center gap-2 py-1">
      <CategoryMark color={backgroundColors.reminders.bg} />
      <span className="min-w-0 flex-1 break-words">{reminder?.message ?? `${id} · details unavailable`}</span>
      <span className="shrink-0 text-fg-tertiary tabular-nums" title={reminder ? new Date(reminder.fires_at * 1000).toLocaleString() : undefined}>{reminder ? countdown(reminder.fires_at, now) : '—'}</span>
      {canCancel && <button type="button" disabled={cancelling} onClick={() => void cancel()} className="relative shrink-0 touch-manipulation rounded border px-1.5 py-0.5 hover:bg-layer-2 disabled:opacity-50 pointer-coarse:min-h-10 pointer-coarse:px-2.5 after:absolute after:-inset-y-1.5 after:-inset-x-1">{cancelling ? 'Cancelling…' : 'Cancel'}</button>}
    </li>
  )
}
