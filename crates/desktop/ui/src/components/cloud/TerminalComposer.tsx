// Floating bottom-right glass composer docked on standalone node terminals (tiles and popouts),
// reusing the exact `FloatingComposerDock` + `Composer` + `HarnessBar` pattern from Whiteboards and New Chat.
// A terminal is never a chat session or a job: this composer only starts or messages sessions on the terminal's engine.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useCallback, useEffect, useMemo, useRef } from 'react'
import { HarnessBar } from '@/components/chat/NewChatPane'
import { FloatingComposerDock } from '@/components/chat/floating/FloatingComposerDock'
import { shortName, useSessionTitle } from '@/components/chat/floating/SessionChip'
import { openFloatingSession } from '@/components/chat/floating/openSession'
import { useLoadedSession, useTurnReply } from '@/components/chat/floating/useTurnReply'
import { useMesh } from '@/components/tasks/queries'
import { useTileHost } from '@/components/tiles/host'
import { activeSpaceDefaultProject } from '@/lib/cross-space'
import { useDrafts } from '@/lib/drafts'
import { useEngineLabel } from '@/lib/owner'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { useSessionField, useSessions } from '@/store/sessions'
import { terminalKey, useTerminalSessions } from '@/store/terminals'
import { sendTerminalMessage, sessionsForEngine, terminalComposerPlaceholder } from './terminal-composer-model'

export { openFloatingSession as openSessionFromTerminal }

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
      void openFloatingSession(targetSession, {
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
        createSession: async (opts) => {
          const project = opts.project ?? activeSpaceDefaultProject()
          return (await api.create_session({ ...opts, ...(project ? { project } : {}) })).session
        },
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
      collapsible={{
        collapsed,
        onCollapsedChange: setCollapsed,
        collapsedLabel: session ? shortName(sessionTitle, 20) : 'New session',
        collapsedMarker: 'data-terminal-composer-collapsed',
        clearanceClassName: 'h-[calc(28px+var(--safe-bottom,0px))] shrink-0',
      }}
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
      inFlow
      autoFocus={false}
      targetEngine={engine}
    />
  )
}
