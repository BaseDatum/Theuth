import { useQuerySupport } from '@/rpc/capabilities'
import { rememberPage } from '@/lib/boot-snapshot'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { FoldHorizontal, HatGlasses, UnfoldHorizontal } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { useSidebarIsMobile } from '@/components/ui/sidebar'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useLiveTasks } from '@/components/tasks/queries'
import { AdvisorPill } from '@/components/chat/AdvisorPill'
import { useAdvisor } from '@/components/chat/advisor'
import { Composer } from '@/components/chat/Composer'
import { Header } from '@/components/chat/Header'
import { ObservedBar } from '@/components/chat/ObservedBar'
import { LinkBanner } from '@/components/link/LinkFailure'
import { lastCode } from '@/components/chat/MessageAssistant'
import { relistArtifacts } from '@/components/chat/ArtifactCard'
import { OrphansBanner } from '@/components/chat/OrphansBanner'
import { ResumeBanner } from '@/components/chat/ResumeBanner'
import { BackgroundArea } from '@/components/chat/BackgroundArea'
import { relistReminders, relistTerminals } from '@/components/chat/background'
import { Transcript } from '@/components/chat/Transcript'
import { STREAM_DRAWER_DOCK_PX, StreamDrawer } from '@/components/chat/StreamDrawer'
import { StreamInspectContext } from '@/components/chat/StreamNoteRow'
import { StreamRail } from '@/components/chat/StreamRail'
import { SearchReturn } from '@/components/sidebar/SearchReturn'
import { chatName } from '@/lib/attach'
import { streamTaskLabel, useDeskStreams } from '@/lib/streams'
import { chatLeaves, usePanes } from '@/lib/panes'
import { WebPill } from '@/components/chat/WebPill'
import { reportLoadError, useRemoteStart } from '@/lib/remote-start'
import { disconnectText, inTree, remaining, resumed, usePrivate } from '@/lib/private'
import { ownedElsewhere } from '@/lib/owner'
import { queryKeys, useApi } from '@/lib/rpc'
import { type SearchDestination, isSearchDestination, useSearchOrigin } from '@/lib/search'
import { TRANSCRIPT_MAX_WIDTH, useTranscriptWidth } from '@/lib/transcript-width'
import { isTransportError } from '@/rpc/client'
import { connectionLost, useConnection } from '@/store/connection'
import { useScope } from '@/store/engine-scope'
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { freshness, on, useSessionField, useSessions } from '@/store/sessions'
import { type StampTries, stampTried, stampWanted, unstampedKey } from '@/store/reduce'
import { ContactAllowStrip } from '@/components/chat/ContactAllowStrip'
import { SharedBanner } from '@/components/chatshare/SharedBanner'

const PAGE = 60
/** cells-midturn D2: rows of the newest page read for a running turn's stored replies; a round is a reply and its tool rows. */
const STAMP_PAGE = 16
/** Settled reloads refused because an event raced the read are retried at most this often before waiting for the next notification. */
const SETTLE_TRIES = 3

/** `theuth:reload-session` detail: `session` narrows it to one chat; `settled` asks for the mutation-refresh path (48 §5). A bare `Event` reloads in full. */
type ReloadDetail = { session?: string; settled?: boolean }

/** Header, transcript, todo card, composer. Loads the newest page and the agent subtree on first visit; events keep both live.
 * `first`: the top-left pane, the only one that inserts the sidebar toggle and macOS traffic-light inset. Also the chat a
 * meeting page embeds under its transcript (`ControlCenter`), which passes `first={false}`. */
export function LiveSession({ session, first, aboveComposer }: { session: string; first: boolean; /** 151 R1: a host's strip right above the composer (the setup pane's phone "Draft n of m" pill). */ aboveComposer?: ReactNode }) {
  const canQuery1 = useQuerySupport(["list_sessions"])
  const api = useApi()
  const navigate = useNavigate()
  const isMobile = useSidebarIsMobile()
  const focused = usePanes((s) => s.focused) === session
  // A chat beside web tiles only is the URL's chat: it has no close (it would come straight back, `useRoutedPane`).
  // On phone (`isMobile`), the single visible chat is never a split pane even if persisted layout mirrors multiple leaves.
  const split = usePanes((s) => !isMobile && chatLeaves(s.leaves).length > 1)
  // The engine this route mounted under: an RPC landing after a switch writes to its own stores, never the new engine's (48 §5).
  const { sessions: store } = useScope()
  const title = useSessionField(session, 'title')
  const running = useSessionField(session, 'running')
  // 141 §9.2(d): a watch-only harness subagent has a transcript but nothing to say to — the bar stands where the composer would.
  const watching = useSessionField(session, 'kind') === 'observed'
  // A title hit opened this chat (49 §7): offer the way back to the results; any other origin belongs to another destination.
  const origin = useSearchOrigin()
  const destination = useMemo<SearchDestination>(() => ({ category: 'sessions', session, seq: null }), [session])
  const fromSearch = isSearchDestination(origin, destination)

  // Same fallback as the header: the list row until `TitleChanged` fills the slice (the query is shared with it).
  const sessions = useQuery({ enabled: canQuery1, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const row = sessions.data?.find((s) => s.id === session)
  const deskStreams = useDeskStreams(session)
  const hasLiveStreams = deskStreams.liveStreams.length > 0
  const [openStreamId, setOpenStreamId] = useState<string | null>(null)
  const [rowOffsets, setRowOffsetsRaw] = useState<Map<string, number> | null>(null)
  const stageRowRef = useRef<HTMLDivElement>(null)
  const [canDockDrawer, setCanDockDrawer] = useState(true)

  useEffect(() => {
    setOpenStreamId(null)
    setRowOffsetsRaw(null)
  }, [session])

  useLayoutEffect(() => {
    const el = stageRowRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const update = () => {
      const w = el.clientWidth
      if (w > 0) setCanDockDrawer(w >= STREAM_DRAWER_DOCK_PX)
    }
    update()
    const ro = new ResizeObserver(update)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const setRowOffsets = useCallback((next: Map<string, number>) => {
    setRowOffsetsRaw((prev) => {
      if (prev && prev.size === next.size) {
        let same = true
        for (const [k, v] of next) {
          const old = prev.get(k)
          if (old === undefined || Math.abs(old - v) > 2) {
            same = false
            break
          }
        }
        if (same) return prev
      }
      return next
    })
  }, [])

  const openStream = useMemo(
    () => (openStreamId ? deskStreams.allStreams.find((s) => s.id === openStreamId) ?? null : null),
    [openStreamId, deskStreams.allStreams],
  )

  const inspectByLabel = useCallback(
    (label: string) => {
      const hit = deskStreams.allStreams.find((s) => s.label === label)
      if (hit) setOpenStreamId(hit.id)
    },
    [deskStreams.allStreams],
  )

  const deskTaskLabel = useMemo(
    () => streamTaskLabel(deskStreams.deskTask, ''),
    [deskStreams.deskTask],
  )

  const headerStreams = useMemo(
    () =>
      hasLiveStreams
        ? {
            deskRunning: deskStreams.deskRunning,
            deskTaskLabel,
            streams: deskStreams.liveStreams,
            selectedId: openStreamId,
            onSelect: (id: string | null) => setOpenStreamId(id),
          }
        : null,
    [hasLiveStreams, deskStreams.deskRunning, deskTaskLabel, deskStreams.liveStreams, openStreamId],
  )
  useEffect(() => {
    if (focused) document.title = `${title || (row ? chatName(row) : '')}${running ? ' ·' : ''}`
  }, [title, row, running, focused])
  useEffect(() => {
    if (import.meta.env.DEV && import.meta.env.VITE_CODEMAP_MOCK === '1') void import('@/dev/codemap-fixture').then((m) => m.play(session))
  }, [session])
  useSessionLoad(session)
  // 183 §5.6: a chat just created on another machine that still cannot be read after the route's retries.
  const lost = useRemoteStart((s) => (s.by[session]?.unreachable ? s.by[session].machine : null))
  // 125 §8.2: the pill joins the strip's row only while an advisor exists, so the row stays absent when all is quiet.
  const advisorState = useAdvisor(session)?.state
  const advised = advisorState !== undefined && advisorState !== 'off'

  // ⇧⌘C / ⇧⌘; address the focused pane only.
  useEffect(() => {
    if (!focused) return
    const last = () => store.getState().sessions[session]?.entries.findLast((e) => e.kind === 'assistant')
    const response = () => {
      const e = last()
      if (e) void navigator.clipboard.writeText(e.text)
    }
    const code = () => {
      const e = last()
      const block = e && lastCode(e.text)
      if (block) void navigator.clipboard.writeText(block)
    }
    window.addEventListener('theuth:copy-last-response', response)
    window.addEventListener('theuth:copy-last-code', code)
    return () => {
      window.removeEventListener('theuth:copy-last-response', response)
      window.removeEventListener('theuth:copy-last-code', code)
    }
  }, [session, store, focused])

  const close = () => {
    const to = usePanes.getState().close(session)
    if (to) void navigate({ to: '/c/$session', params: { session: to } })
  }

  // Keyed so refs/drafts reset per session; the keys must differ between siblings.
  return (
    <>
      {hasLiveStreams && deskStreams.isDesk && <DeskStreamsLiveTasks />}
      <Header session={session} first={first} onClose={split ? close : undefined} streams={headerStreams} />
      <LinkBanner />
      <PrivateStrip session={session} />
      <OrphansBanner session={session} />
      <ResumeBanner session={session} />
      <SharedBanner session={session} />
      <div ref={stageRowRef} className="flex min-h-0 min-w-0 flex-1">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          {fromSearch && (
            <div className="mx-auto flex w-full shrink-0 justify-end md:max-w-[768px] px-4">
              <SearchReturn />
            </div>
          )}
          <StreamInspectContext value={deskStreams.isDesk || deskStreams.allStreams.length > 0 ? inspectByLabel : null}>
            <div data-composer-above="" className="flex min-h-0 min-w-0 flex-1">
              {hasLiveStreams && (
                <StreamRail
                  deskId={session}
                  deskRunning={deskStreams.deskRunning}
                  streams={deskStreams.allStreams}
                  entries={deskStreams.entries}
                  rowOffsets={rowOffsets}
                  selectedId={openStreamId}
                  onSelect={(id) => setOpenStreamId(id)}
                />
              )}
              {/* `next`: the "Next:" suggestions scroll with the chat as its last item; a pick is sent by the composer below. */}
              <Transcript
                key={`t:${session}`}
                session={session}
                next={!watching}
                onRowOffsets={hasLiveStreams ? setRowOffsets : undefined}
              />
            </div>
          </StreamInspectContext>
          <div data-composer-dock="" className="relative flex w-full shrink-0 flex-col">
            {lost && <UnreachableCard session={session} machine={lost} />}
            <BackgroundArea key={`d:${session}`} session={session} trailing={advised ? <AdvisorPill session={session} /> : undefined} />
            <WebPill session={session} />
            {aboveComposer}
            <ComposerRow session={session}>
              {watching ? (
                <ObservedBar session={session} />
              ) : (
                <Composer key={`c:${session}`} session={session} strip={<ContactAllowStrip session={session} embedded />} />
              )}
            </ComposerRow>
          </div>
        </div>
        {openStream && (
          <StreamDrawer
            stream={openStream}
            docked={!isMobile && canDockDrawer}
            onClose={() => setOpenStreamId(null)}
          />
        )}
      </div>
    </>
  )
}

/** Mounted only while a desk has ≥ 1 live stream so task checkout updates land within 250 ms (`liveTasksRegistry`). */
function DeskStreamsLiveTasks() {
  useLiveTasks()
  return null
}

/** Minimum pane width (px) where widening past `TRANSCRIPT_MAX_WIDTH` makes a difference. */
export const WIDE_MIN_PANE_WIDTH = 800
/** Minimum left gutter (px) beside the 768 px composer column for the 24 px (`size-6`) button at `left-3` (12 px) + 12 px clearance. */
export const WIDE_BUTTON_GUTTER = 48

/**
 * Whether the pane is wide enough both for widening to matter (`> 800 px`) and for the left gutter beside the
 * centred 768 px composer box to hold the 24 px toggle button without overlapping it (`>= 48 px`, i.e. pane `>= 864 px`).
 */
export function canShowWideToggle(paneWidth: number): boolean {
  return paneWidth > WIDE_MIN_PANE_WIDTH && (paneWidth - TRANSCRIPT_MAX_WIDTH) / 2 >= WIDE_BUTTON_GUTTER
}

/**
 * Bottom row of a chat pane (composer or watch-only bar) with the per-session wide-layout toggle anchored to its
 * bottom-left gutter, clear of the transcript scroller, thinking indicator, status dashes, and composer box.
 */
export function ComposerRow({ session, children }: { session: string; children: ReactNode }) {
  const rowRef = useRef<HTMLDivElement>(null)
  const [canWiden, setCanWiden] = useState(false)
  const wide = useTranscriptWidth((s) => s.by[session] === true)
  const toggleWide = useTranscriptWidth((s) => s.toggle)

  useLayoutEffect(() => {
    const el = rowRef.current
    if (!el) return
    const update = () => setCanWiden(canShowWideToggle(el.clientWidth))
    update()
    const ro = new ResizeObserver(update)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const widthLabel = wide ? 'Standard width' : 'Wide layout'
  return (
    <div ref={rowRef} className="relative flex w-full shrink-0 flex-col">
      {children}
      {canWiden && (
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-pressed={wide}
              aria-label={widthLabel}
              onClick={() => toggleWide(session)}
              className="absolute bottom-3 left-3 z-10 flex size-6 items-center justify-center rounded-full border border-border-subtle bg-layer-1/80 text-fg-tertiary shadow-xs backdrop-blur-sm transition-colors hover:bg-surface-hover hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring touch-manipulation after:absolute after:-inset-2"
            >
              {wide ? <FoldHorizontal className="size-3.5" /> : <UnfoldHorizontal className="size-3.5" />}
            </button>
          </TooltipTrigger>
          <TooltipContent side="right">{widthLabel}</TooltipContent>
        </Tooltip>
      )}
    </div>
  )
}

/**
 * Keep `session`'s slice loaded while a view of it is mounted: the newest page, agents and artifacts on first
 * visit, the settled path (48 §5) on `ContextChanged`, a full reload on reconnect. Shared by the chat and the
 * talk view (76 §0.12); either may be the first to open the session.
 *
 * Every RPC is bound to the effect that issued it (`signal`): one settling after the effect was cleaned up — the
 * route unmounted, the session or the engine changed — is dropped, no toast and no store write. "no such session"
 * for this session (a deleted chat, a stale deep link, a notification for another engine's session) replaces the
 * route with `/` silently; every other failure toasts. 183 §5.6: a chat this window just created on another
 * machine is never sent home: its reads are retried with backoff for `YOUNG_MS`, then it shows the unreachable card.
 */
export function useSessionLoad(session: string): void {
  const api = useApi()
  const canReminders = useQuerySupport(['list_reminders'])
  const canTerminals = useQuerySupport(['list_terminals'])
  const navigate = useNavigate()
  // The engine this route mounted under: an RPC landing after a switch writes to its own stores, never the new engine's (48 §5).
  const { sessions: store, connection } = useScope()
  const connDown = useConnection((s) => connectionLost(s))
  const tries = useRef(0)
  const report = useCallback(
    (e: unknown, signal: AbortSignal) => {
      if (signal.aborted) return
      if (isTransportError(e) && connectionLost(connection.getState())) return
      reportLoadError(e, session, tries, {
        home: () => void navigate({ to: '/', replace: true }),
        toast: (message) => toast.error(message),
        retry: (ms) =>
          setTimeout(() => {
            if (!signal.aborted) window.dispatchEvent(new CustomEvent<ReloadDetail>('theuth:reload-session', { detail: { session } }))
          }, ms),
      })
    },
    [connection, navigate, session],
  )

  const refreshBackground = useCallback((signal: AbortSignal) => {
    if (canReminders) void relistReminders(api, store, session, signal).catch((e: unknown) => report(e, signal))
    if (canTerminals) void relistTerminals(api, store, session, signal).catch((e: unknown) => report(e, signal))
  }, [api, store, session, canReminders, canTerminals, report])

  // The plan (47 §5.4): one `get_todos` when the page carried none (an older engine, a refused read) or a gap
  // marked it stale. `setTodos` only moves forward, so a cached list is never wiped; a failed read leaves the
  // list labelled stale (the card says so) rather than silently reading as empty.
  const refreshTodos = useCallback(
    (signal: AbortSignal) => {
      api.get_todos(session).then(
        (t) => {
          if (!signal.aborted) store.getState().setTodos(session, t)
        },
        (e) => {
          if (signal.aborted) return
          store.getState().markTodosStale(session)
          report(e, signal)
        },
      )
    },
    [api, session, store, report],
  )

  const load = useCallback(
    async (signal: AbortSignal) => {
      // A reconnect rebinds an owned private tree first (51 §4.3); a read before that lands on the old peer and is refused.
      await resumed()
      if (signal.aborted) return
      refreshBackground(signal)
      const before = store.getState().sessions[session]
      const fresh = before && freshness(before)
      const [page, agents] = await Promise.all([api.load_session(session, null, PAGE), api.list_agents(session), relistArtifacts(api, store, session)])
      if (signal.aborted) return
      const { loadHistory, setChildren } = store.getState()
      loadHistory(session, page, 'replace', fresh)
      // 254 P3: the newest page of this session, for the next boot snapshot.
      rememberPage(session, page)
      setChildren(session, agents)
      const s = store.getState().sessions[session]
      if (!s?.todos || s.todosStale) refreshTodos(signal)
    },
    [api, session, store, refreshTodos, refreshBackground],
  )

  // The mutation refresh (48 §5): a settled-only page, installed only when nothing raced it. Calls
  // while one is in flight coalesce into one more pass. A refusal from the actor (busy) waits for its
  // handback's `ContextChanged`; a refusal from the store (an event landed meanwhile) retries while idle.
  const settling = useRef(false)
  const again = useRef(false)
  const settle = useCallback(
    (signal: AbortSignal) => {
      if (settling.current) {
        again.current = true
        return
      }
      settling.current = true
      void relistArtifacts(api, store, session, 'settle')
      refreshBackground(signal)
      void (async () => {
        for (let tries = 0; tries < SETTLE_TRIES; tries++) {
          const s = store.getState().sessions[session]
          // Nothing to reconcile. A running turn is the engine's call, not this slice's `running` (stale after a gap,
          // 129 D3): a busy actor answers `settled: false` and its `TurnDone` publishes the `ContextChanged` that comes back here.
          if (!s?.contextStale) break
          const fresh = freshness(s)
          try {
            const page = await api.load_session(session, null, PAGE, true)
            if (signal.aborted) break
            if (store.getState().loadHistory(session, page, 'settled', fresh) || !page.settled || page.running) break
          } catch (e) {
            report(e, signal)
            break
          }
        }
        settling.current = false
        if (again.current && !signal.aborted) {
          again.current = false
          settle(signal)
        }
      })()
    },
    [api, session, store, report, refreshBackground],
  )

  // cells-midturn D2: the running turn's stored replies give their cells a stored seq, so they run before the turn
  // ends. The engine publishes `ContextUsed` just before it stores the round and the tool, injection events after, so
  // each asks when a closed reply lacks its row; one read in flight, calls meanwhile coalesce into one more. R1: reads
  // that stamp nothing for the same replies give up after two (`stampWanted`) until a reply closes or gets stamped.
  // Another client's send arrives as a `TurnStarted` echo without its attachments; its opener row is stored by then, so
  // the same read lands that row's `context` and its images show at once (`stampEcho`), not after the turn.
  const stamping = useRef(false)
  const restamp = useRef(false)
  const stampTries = useRef<StampTries | undefined>(undefined)
  const stamp = useCallback(
    (signal: AbortSignal) => {
      const s = store.getState().sessions[session]
      const key = s ? unstampedKey(s) : null
      if (!s || key === null || !stampWanted(stampTries.current, key)) return
      if (stamping.current) {
        restamp.current = true
        return
      }
      stamping.current = true
      const fresh = freshness(s)
      void api
        .load_session(session, null, STAMP_PAGE)
        .then(
          (page) => {
            if (signal.aborted) return
            store.getState().stampTail(session, page, fresh)
            const after = store.getState().sessions[session]
            stampTries.current = stampTried(stampTries.current, key, after ? unstampedKey(after) : null)
          },
          (e: unknown) => report(e, signal),
        )
        .finally(() => {
          stamping.current = false
          if (restamp.current && !signal.aborted) {
            restamp.current = false
            stamp(signal)
          }
        })
    },
    [api, session, store, report],
  )

  useEffect(() => {
    const ctl = new AbortController()
    const st = store.getState()
    st.ensure(session)
    if (connDown) return () => ctl.abort()
    const s = st.sessions[session]
    if (!s?.loaded) {
      load(ctl.signal).catch((e: unknown) => report(e, ctl.signal))
    } else {
      refreshBackground(ctl.signal)
      api.list_agents(session).then(
        (a) => {
          if (!ctl.signal.aborted) store.getState().setChildren(session, a)
        },
        (e: unknown) => report(e, ctl.signal),
      )
      // A `ContextChanged` reached this slice while another chat was shown.
      if (s.contextStale) settle(ctl.signal)
      // The plan went stale (reconnect / `Lagged`) or never arrived while hidden: refresh before display (47 §5.4).
      if (!s.todos || s.todosStale) refreshTodos(ctl.signal)
    }
    return () => ctl.abort()
  }, [api, session, connDown, load, settle, store, refreshTodos, refreshBackground, report])

  // Reconnect (bare event): everything between is lost, so the visible session is re-fetched in full. A context
  // edit (`ContextChanged`, or the picker's `settled` event) and 129's `Lagged` resync go through the settled path instead.
  // 183 §5.1: a session owned elsewhere streams relayed events whose seq is its owner's, so the replicated rows are the
  // truth: its `TurnFinished` settles too (a local turn's own `ContextChanged` does that already).
  const qc = useQueryClient()
  useEffect(() => {
    const ctl = new AbortController()
    const reload = (ev: Event) => {
      const detail: ReloadDetail | undefined = ev instanceof CustomEvent ? ev.detail : undefined
      if (detail?.session !== undefined && detail.session !== session) return
      if (detail?.settled) settle(ctl.signal)
      else void load(ctl.signal).catch((e: unknown) => report(e, ctl.signal))
    }
    window.addEventListener('theuth:reload-session', reload)
    const offs = [
      on("agent.events@1", 'ContextChanged', (e) => {
        if (e.session === session) settle(ctl.signal)
      }),
      on("agent.events@1", 'TurnFinished', (e) => {
        if (e.session !== session || !ownedElsewhere(qc.getQueryData<SessionSummary[]>(queryKeys.sessions), session)) return
        store.getState().markStale(session)
        settle(ctl.signal)
      }),
      ...(['TurnStarted', 'ContextUsed', 'ToolCallStarted', 'ToolCallFinished', 'InputInjected'] as const).map((type) =>
        on("agent.events@1", type, (e) => {
          if (e.session === session) stamp(ctl.signal)
        }),
      ),
    ]
    return () => {
      ctl.abort()
      window.removeEventListener('theuth:reload-session', reload)
      for (const off of offs) off()
    }
  }, [load, settle, stamp, session, report, qc, store])
}

/** `Private` badge for a chat in the owned tree, plus the bounded reconnect countdown while its transport is down (51 §4.3). */
function PrivateStrip({ session }: { session: string }) {
  const p = usePrivate((s) => s.current)
  const member = useSessions((s) => p !== null && inTree(p.root, session, s.sessions))
  const lost = p?.disconnectedAt
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (lost === undefined) return
    setNow(Date.now())
    const t = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(t)
  }, [lost])
  if (!member) return null
  return (
    <div className="mx-auto flex w-full shrink-0 items-center gap-3 px-4 py-1 text-xs md:max-w-[768px]">
      <Badge variant="outline"><HatGlasses aria-hidden />Private</Badge>
      {lost !== undefined && (
        <span role="status" className="text-warning">
          {disconnectText(remaining(lost, now))}
        </span>
      )}
    </div>
  )
}

/** 183 §5.6: a chat just created on `machine` whose reads still fail after `YOUNG_MS` is said in place, never a silent
 * trip home. Try again restarts the route's retries. */
function UnreachableCard({ session, machine }: { session: string; machine: string }) {
  return (
    <div className="mx-auto w-full shrink-0 px-4 md:max-w-[768px]">
      <div role="alert" className="mb-2 flex items-center gap-2 rounded-xl border border-warning-border/30 bg-warning-bg/40 px-3 py-2 text-sm">
        <span className="min-w-0 flex-1 text-fg-secondary">This chat isn&apos;t reachable: {machine} has not answered for it.</span>
        <Button
          size="sm"
          variant="outline"
          onClick={() => {
            useRemoteStart.getState().begin(session, machine)
            window.dispatchEvent(new CustomEvent<ReloadDetail>('theuth:reload-session', { detail: { session } }))
          }}
        >
          Try again
        </Button>
      </div>
    </div>
  )
}
