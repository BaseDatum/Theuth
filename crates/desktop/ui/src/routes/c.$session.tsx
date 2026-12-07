import { useQuery } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { useEffect, useRef } from 'react'
import { messagingSearch, type MessagingSearch, useMessagingSheet, withoutMessaging } from '@/components/chat/messaging-sheet'
import { paneIcons, paneKinds, renderPaneLeaf } from '@/components/chat/pane-leaf'
import { Panes } from '@/components/chat/Panes'
import { SearchSession } from '@/components/chat/SearchSession'
import { openAcrossLenses, resolveSessionRootProject } from '@/lib/cross-space'
import { inLens, type Lens, MAIN_ID, useActiveLens } from '@/lib/lens'
import { isDraft, usePanes, useRoutedPane } from '@/lib/panes'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'

/** `seq`: a search hit's stored message seq (49 §7); anything but a safe non-negative integer is dropped.
 * `cell` (171 §14.3): `theuth://c/<session>?cell=<name|ordinal>` — the cell to scroll to and focus.
 * `messaging=1` (188): open this chat's Messaging… sheet; `peer` also focuses that pending peer request (a message id). */
type Search = { seq?: number; cell?: string } & MessagingSearch

export const Route = createFileRoute('/c/$session')({
  validateSearch: (s: Record<string, unknown>): Search => ({
    ...(typeof s.seq === 'number' && Number.isSafeInteger(s.seq) && s.seq >= 0 ? { seq: s.seq } : {}),
    ...((typeof s.cell === 'string' || typeof s.cell === 'number') && /^[a-z0-9-]{1,48}$/.test(String(s.cell)) ? { cell: String(s.cell) } : {}),
    ...messagingSearch(s),
  }),
  component: SessionRoute,
})

export type SessionRouteResolution =
  | { kind: 'mount' }
  | { kind: 'wait' }
  | { kind: 'cross-space'; project: string | null }

/**
 * 233 m12b: decide whether `/c/$session` may mount `RoutedSessionPanes` (mutating the active Space)
 * or must wait / route via `openAcrossLenses`.
 *
 * When `sessions` are loaded but `session` is absent from cache, never fall through to `useRoutedPane`:
 * wait for the single-session RPC (`load_session`) to resolve its project; if it fails or stays unknown,
 * route cross-space with `project: null` (which opens as a Peek without mutating the active Space).
 */
export function classifySessionRoute(input: {
  activeLens: Lens
  session: string
  leaves: readonly string[]
  sessions: readonly Pick<SessionSummary, 'id' | 'parent' | 'project'>[] | undefined
  rpcPending: boolean
  rpcSettled: boolean
  rpcProject: string | null | undefined
}): SessionRouteResolution {
  const { activeLens, session, leaves, sessions, rpcPending, rpcSettled, rpcProject } = input
  if (activeLens.id === MAIN_ID || isDraft(session) || leaves.includes(session)) {
    return { kind: 'mount' }
  }
  if (sessions === undefined) {
    return { kind: 'wait' }
  }
  const cachedProject = resolveSessionRootProject(session, sessions)
  if (cachedProject !== undefined) {
    return inLens(activeLens, cachedProject)
      ? { kind: 'mount' }
      : { kind: 'cross-space', project: cachedProject }
  }
  if (rpcPending || !rpcSettled) {
    return { kind: 'wait' }
  }
  const finalProject = rpcProject ?? null
  return inLens(activeLens, finalProject)
    ? { kind: 'mount' }
    : { kind: 'cross-space', project: finalProject }
}

/** One chat. With a validated `seq` the route is the read-only Earlier messages inspection ending at that message (49 §7),
 * keyed so another target remounts it; otherwise the live chat, tiled with any other panes the user split off. The live
 * tree is not mounted under `seq`, so nothing loads or appends to the canonical tail behind the preview. */
function SessionRoute() {
  const { session } = Route.useParams()
  const { seq, cell, messaging, peer } = Route.useSearch()
  const navigate = useNavigate()
  const api = useApi()
  const canLoadSession = useQuerySupport(['load_session'])
  const canListSessions = useQuerySupport(['list_sessions'])
  const activeLens = useActiveLens()
  const leaves = usePanes((s) => s.leaves)
  const focused = usePanes((s) => s.focused)
  const needSpaceCheck = activeLens.id !== MAIN_ID && !isDraft(session) && !leaves.includes(session)
  const sessionsQuery = useQuery<SessionSummary[]>({
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
    enabled: needSpaceCheck && canListSessions,
  })
  const sessions = !canListSessions || sessionsQuery.isError ? [] : sessionsQuery.data
  const cachedProject = sessions ? resolveSessionRootProject(session, sessions) : undefined
  const missingFromCache =
    needSpaceCheck &&
    sessions !== undefined &&
    cachedProject === undefined
  const lookup = useQuery({
    queryKey: ['session-space-lookup', session],
    queryFn: () => api.load_session(session, null, 1),
    enabled: missingFromCache && canLoadSession,
    retry: false,
  })
  const resolution = classifySessionRoute({
    activeLens,
    session,
    leaves,
    sessions,
    rpcPending: missingFromCache && canLoadSession && lookup.fetchStatus === 'fetching',
    rpcSettled: !canLoadSession || lookup.status === 'success' || lookup.status === 'error',
    rpcProject: lookup.status === 'success' ? (lookup.data.project ?? null) : null,
  })
  const crossSpaceProject = resolution.kind === 'cross-space' ? resolution.project : undefined
  // a068: the Space this route landed in. A chat route is "followed into another Space" only if it lands there with
  // the wrong Space active; when the active Space changes under a route that already landed, the user picked that
  // Space (popover, ⌘N, swipe) and the route is merely stale until its caller navigates: never switch back.
  // The landed Space is refreshed whenever the route mounts in the active Space (not only on a session change): after a
  // deep link auto-switches here, switching back to the Space it came from is then a chosen Space, not a stale route.
  const landed = useRef({ session, lens: activeLens.id })
  if (landed.current.session !== session || resolution.kind === 'mount') landed.current = { session, lens: activeLens.id }
  const spaceChosen = landed.current.lens !== activeLens.id

  useEffect(() => {
    if (resolution.kind !== 'cross-space' || spaceChosen) return
    const decision = openAcrossLenses(
      {
        kind: 'session',
        id: session,
        project: resolution.project,
        open: () => void navigate({ to: '/c/$session', params: { session }, replace: true }),
      },
      { navigate: (href) => void navigate({ href }) },
    )
    if (decision.action === 'peek') {
      const back =
        focused && !isDraft(focused) && focused !== session
          ? { to: '/c/$session' as const, params: { session: focused } }
          : { to: '/workspace' as const }
      void navigate({ ...back, replace: true })
    }
  }, [resolution.kind, crossSpaceProject, session, navigate, focused, spaceChosen])

  useEffect(() => (cell === undefined ? undefined : scrollToCell(cell)), [session, cell])
  // 188: open the chat's Messaging… sheet once, then drop the params so a reload does not reopen it.
  useEffect(() => {
    if (messaging !== '1') return
    useMessagingSheet.getState().show(session, peer)
    void navigate({ to: '/c/$session', params: { session }, search: withoutMessaging, replace: true })
  }, [session, messaging, peer, navigate])
  if (seq !== undefined) return <SearchSession key={`${session}:${seq}`} session={session} seq={seq} />
  if (resolution.kind !== 'mount') {
    // Keep the active Space's panes mounted untouched while waiting or while PeekHost / Space switch handles the cross-Space target.
    return <Panes session={focused ?? leaves[0] ?? null} kinds={paneKinds()} icons={paneIcons()} render={renderPaneLeaf} />
  }
  return <RoutedSessionPanes session={session} />
}

/** Mounted only when `session` belongs to the active Space so `useRoutedPane` never mutates another Space's layout. */
function RoutedSessionPanes({ session }: { session: string }) {
  // The URL names the focused pane: a sidebar click lands in it, a pane press moves the URL to it.
  useRoutedPane(session)
  // A draft leaf (a dropped New chat) has no session yet; it renders the `/` body until its first send.
  return <Panes session={session} kinds={paneKinds()} icons={paneIcons()} render={renderPaneLeaf} />
}

/** 171 §14.3: scroll to and focus the newest cell named `cell` (or with that ordinal) once the transcript has mounted it; gives up after 10 s. */
function scrollToCell(cell: string): () => void {
  const find = () => {
    const all = [...document.querySelectorAll<HTMLElement>(/^\d+$/.test(cell) ? `[data-cell-ordinal="${cell}"]` : `[data-cell-name="${cell}"]`)]
    const el = all.at(-1)
    if (!el) return false
    el.scrollIntoView({ block: 'center' })
    ;(el.querySelector<HTMLElement>('.cm-content') ?? el).focus({ preventScroll: true })
    return true
  }
  if (find()) return () => undefined
  const watch = new MutationObserver(() => find() && stop())
  const timer = setTimeout(() => stop(), 10_000)
  const stop = () => {
    watch.disconnect()
    clearTimeout(timer)
  }
  watch.observe(document.body, { childList: true, subtree: true })
  return stop
}
