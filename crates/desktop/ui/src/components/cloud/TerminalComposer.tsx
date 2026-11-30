// Floating bottom-right glass composer docked on standalone node terminals (tiles and popouts),
// reusing the exact `FloatingComposerDock` + `Composer` + `HarnessBar` pattern from Whiteboards and New Chat.
// A terminal is never a chat session or a job: this composer only starts or messages sessions on the terminal's engine.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { emitTo } from '@tauri-apps/api/event'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { ChevronDown, ChevronUp, MessageSquare } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef } from 'react'
import { HarnessBar } from '@/components/chat/NewChatPane'
import { FloatingComposerDock } from '@/components/chat/floating/FloatingComposerDock'
import { shortName, useSessionTitle } from '@/components/chat/floating/SessionChip'
import { useLoadedSession, useTurnReply } from '@/components/chat/floating/useTurnReply'
import { useMesh } from '@/components/tasks/queries'
import { useTileHost } from '@/components/tiles/host'
import { useDrafts } from '@/lib/drafts'
import { useEngineLabel } from '@/lib/owner'
import { usePanes } from '@/lib/panes'
import { openPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { isTauri } from '@/lib/tauri'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { useSessionField, useSessions } from '@/store/sessions'
import { terminalKey, useTerminalSessions } from '@/store/terminals'
import { sendTerminalMessage, sessionsForEngine, terminalComposerPlaceholder } from './terminal-composer-model'

export type TerminalComposerProps = {
  /** Mesh engine id running this standalone shell. */
  engine: string
  /** In-memory shell id on `engine`. */
  shell: string
  /** Human-readable machine/terminal title. */
  title: string
  /** True when rendered inside a standalone popout OS window. */
  popped: boolean
  /** True when rendered inside a Trellis workspace tile pane. */
  inTile: boolean
}

/**
 * Open `session` from a node terminal without replacing the terminal:
 * - In a Trellis tile pane: split/place the chat pane right beside the terminal tile and focus it.
 * - In a popout window: navigate and focus the main window in Tauri (falling back to a chat popout window in browsers).
 * - In a standalone full-page route: navigate to `/c/$session`.
 */
export async function openSessionFromTerminal(
  session: string,
  opts: {
    popped: boolean
    inTile: boolean
    tileHost: string | null
    navigate(session: string): void
  },
): Promise<void> {
  if (opts.popped) {
    if (isTauri()) {
      try {
        await emitTo('main', 'navigate', `/c/${encodeURIComponent(session)}`)
        const main = await WebviewWindow.getByLabel('main')
        if (main) {
          await main.show()
          await main.setFocus()
          return
        }
      } catch {
        // Fall back to opening a chat popout window if main window IPC is unavailable.
      }
    }
    void openPopout({ kind: 'chat', session })
    return
  }

  if (opts.inTile) {
    const panes = usePanes.getState()
    if (panes.ws) {
      const anchor =
        (opts.tileHost && panes.leaves.includes(opts.tileHost) ? opts.tileHost : null) ??
        (panes.selected && panes.leaves.includes(panes.selected) ? panes.selected : null) ??
        panes.focused ??
        panes.leaves[0] ??
        null
      if (!panes.leaves.includes(session) && anchor) {
        panes.place(anchor, session, 'right')
      }
      opts.navigate(session)
      return
    }
  }

  opts.navigate(session)
}

export function TerminalComposer({ engine, shell, title, popped, inTile }: TerminalComposerProps) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const tileHost = useTileHost()
  const engineLabel = useEngineLabel(engine)
  const { data: mesh } = useMesh()
  const canList = useQuerySupport(['list_sessions'])

  const sessionsQuery = useQuery({
    enabled: canList,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
    staleTime: 15_000,
  })

  const machineSessions = useMemo(
    () => sessionsForEngine(sessionsQuery.data ?? [], engine, mesh?.self_id),
    [sessionsQuery.data, engine, mesh?.self_id],
  )

  const connState = useConnection((s) => s.state)
  const discovery = useConnection((s) => s.discovery)

  const key = terminalKey({ engine, shell })
  const session = useTerminalSessions((s) => s.byTerminal[key]?.session ?? null)
  const collapsed = useTerminalSessions((s) => s.byTerminal[key]?.collapsed ?? false)
  const setSession = useCallback(
    (next: string | null) => useTerminalSessions.getState().setSession(key, next),
    [key],
  )
  const setCollapsed = useCallback(
    (next: boolean) => useTerminalSessions.getState().setCollapsed(key, next),
    [key],
  )

  const createdSessionRef = useRef<string | null>(null)
  const justCreatedRef = useRef<string | null>(null)
  const sessionsDataRef = useRef(sessionsQuery.data)
  sessionsDataRef.current = sessionsQuery.data
  const selfIdRef = useRef(mesh?.self_id)
  selfIdRef.current = mesh?.self_id
  const watchedRef = useRef<string | null>(null)

  const watchTerminal = useCallback(
    (sessionId: string) => {
      const { state, discovery: currentDiscovery } = useConnection.getState()
      if (state !== 'open') return
      if (
        typeof api.terminal_watch !== 'function' ||
        !supports(currentDiscovery, { methods: ['terminal_watch'] })
      ) {
        return
      }
      const sessionOwner = sessionsDataRef.current?.find((s) => s.id === sessionId)?.owner
      const sessionEngine = sessionOwner || engine || selfIdRef.current || ''
      watchedRef.current = `${engine}:${shell}:${sessionId}`
      try {
        const pending = api.terminal_watch(shell, sessionId, sessionEngine, true, engine || null)
        if (pending && typeof pending.catch === 'function') void pending.catch(() => undefined)
      } catch {
        // Best-effort backend wake-up registration; swallow errors on unsupported/offline peers.
      }
    },
    [api, engine, shell],
  )

  // Clear persisted attachment when the loaded session list shows the session is deleted or archived.
  useEffect(() => {
    if (!session || !sessionsQuery.isSuccess || sessionsQuery.isFetching || !sessionsQuery.data) return
    const match = sessionsQuery.data.find((s) => s.id === session)
    if (match) {
      if (justCreatedRef.current === session) justCreatedRef.current = null
      if (match.archived) setSession(null)
      return
    }
    if (justCreatedRef.current !== session) {
      setSession(null)
    }
  }, [session, sessionsQuery.data, sessionsQuery.isFetching, sessionsQuery.isSuccess, setSession])

  // Re-register backend wake-up when mounting/reconnecting with a persisted attached session.
  useEffect(() => {
    if (connState !== 'open' || !session) {
      watchedRef.current = null
      return
    }
    const watchKey = `${engine}:${shell}:${session}`
    if (watchedRef.current === watchKey) return
    if (sessionsQuery.isSuccess && !sessionsQuery.isFetching && sessionsQuery.data) {
      const match = sessionsQuery.data.find((s) => s.id === session)
      if (match?.archived || (!match && justCreatedRef.current !== session)) return
    }
    watchTerminal(session)
  }, [
    connState,
    discovery,
    engine,
    session,
    sessionsQuery.data,
    sessionsQuery.isFetching,
    sessionsQuery.isSuccess,
    shell,
    watchTerminal,
  ])

  useLoadedSession(session)
  const running = (useSessionField(session ?? '', 'running') ?? false) as boolean
  const sessionTitle = useSessionTitle(session, machineSessions)

  const { reply, dismiss } = useTurnReply({
    session,
    running,
    onTurnEnd: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.sessions })
    },
  })

  const openSession = useCallback(
    (targetSession: string) =>
      void openSessionFromTerminal(targetSession, {
        popped,
        inTile,
        tileHost,
        navigate: (s) => void navigate({ to: '/c/$session', params: { session: s } }),
      }),
    [popped, inTile, tileHost, navigate],
  )

  const deliver = async (m: { text: string; files: string[]; clientId: string }): Promise<string> => {
    dismiss()
    const currentDiscovery = useConnection.getState().discovery
    const canShellCwd =
      typeof api.shell_cwd === 'function' &&
      (currentDiscovery.phase === 'legacy' || supports(currentDiscovery, { methods: ['shell_cwd'] }))
    const draft = useDrafts.getState()
    const harness = draft.settings.create?.harness ?? null

    const result = await sendTerminalMessage(
      {
        shellCwd: canShellCwd ? () => api.shell_cwd(shell, engine || null) : undefined,
        createSession: async (opts) => (await api.create_session(opts)).session,
        harnessOptions: typeof api.harness_options === 'function' ? (s) => api.harness_options(s) : undefined,
        setHarnessOption: typeof api.set_harness_option === 'function' ? (s, id, v) => api.set_harness_option(s, id, v) : undefined,
        sendInput: (s, body, files, id) => api.send_input(s, body, files, null, id),
        steer: (s, body, id, files) => api.steer(s, body, id, files),
      },
      {
        engine,
        shell,
        title,
        node: engineLabel || undefined,
        selfId: mesh?.self_id ?? null,
        session,
        running,
        text: m.text,
        files: m.files,
        clientId: m.clientId,
        pick: session ? undefined : draft.pick,
        harness: session ? null : harness,
      },
    )
    createdSessionRef.current = result.created ? result.session : null
    return result.session
  }

  const onSent = (targetSession: string) => {
    const created = createdSessionRef.current === targetSession
    createdSessionRef.current = null
    if (created) {
      justCreatedRef.current = targetSession
      setSession(targetSession)
      watchTerminal(targetSession)
      useSessions.getState().ensure(targetSession)
      useDrafts.getState().resetPick()
      if (useDrafts.getState().settings.create?.harness) {
        useDrafts.getState().setCreate({ harness: null })
      }
      openSession(targetSession)
    }
    void qc.invalidateQueries({ queryKey: queryKeys.sessions })
  }

  if (collapsed) {
    return (
      <>
        <div data-terminal-composer-clearance="" aria-hidden className="h-[calc(28px+var(--safe-bottom,0px))] shrink-0" />
        <div
          data-terminal-composer-collapsed=""
          className="absolute right-[calc(12px+var(--safe-right,0px))] bottom-[calc(12px+var(--safe-bottom,0px))] z-30"
          onPointerDown={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            aria-label="Expand composer"
            onClick={() => setCollapsed(false)}
            className="wb-glass wb-press flex h-8 items-center gap-1.5 rounded-full px-3 text-[12px] font-semibold"
          >
            <MessageSquare className="size-3.5 shrink-0" aria-hidden />
            <span className="max-w-[10rem] truncate">{session ? shortName(sessionTitle, 20) : 'New session'}</span>
            <ChevronUp className="size-3.5 shrink-0 opacity-60" aria-hidden />
          </button>
        </div>
      </>
    )
  }

  return (
    <FloatingComposerDock
      session={session}
      draftScope={`term:${engine}:${shell}:`}
      sessionChip={{
        title: sessionTitle,
        bound: machineSessions,
        boundLabel: title ? `On ${title}` : 'On this machine',
        recent: [],
        onPick: (s) => {
          justCreatedRef.current = null
          setSession(s)
          watchTerminal(s)
        },
        onNew: () => {
          justCreatedRef.current = null
          setSession(null)
        },
        onOpen: openSession,
        canvasSelector: '.xterm',
      }}
      stripExtra={session === null ? <HarnessBar engine={engine} compact /> : null}
      stripEnd={
        <button
          type="button"
          aria-label="Collapse composer"
          title="Collapse composer"
          onClick={() => setCollapsed(true)}
          className="wb-glass wb-press ml-auto flex size-8 shrink-0 items-center justify-center rounded-full"
        >
          <ChevronDown className="size-4" aria-hidden />
        </button>
      }
      placeholder={terminalComposerPlaceholder(session, title)}
      deliver={deliver}
      onSent={onSent}
      reply={
        reply
          ? {
              text: reply.text,
              onDismiss: dismiss,
              onOpenSession: () => openSession(reply.session),
            }
          : null
      }
      marker="terminal"
      autoFocus={false}
      targetEngine={engine}
    />
  )
}
