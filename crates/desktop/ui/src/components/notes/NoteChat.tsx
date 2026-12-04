import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useCallback, useEffect, useMemo, useRef } from 'react'
import { ToolsSheet } from '@/components/chat/ToolsSheet'
import { FloatingComposerDock } from '@/components/chat/floating/FloatingComposerDock'
import { shortName } from '@/components/chat/floating/SessionChip'
import { openFloatingSession } from '@/components/chat/floating/openSession'
import { useLoadedSession, useTurnReply } from '@/components/chat/floating/useTurnReply'
import { toolsRequirements } from '@/components/chat/requirements'
import { useTileHost } from '@/components/tiles/host'
import { useInsideTile } from '@/components/tiles/tile-context'
import type { AttachRef } from '@/lib/attach'
import { activeSpaceDefaultProject, resolveTargetProject } from '@/lib/cross-space'
import { PLAIN_OPTIONS, useDrafts } from '@/lib/drafts'
import { EMPTY, useNoteChat } from '@/lib/note-chat'
import { isSoloPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { Capability, useQuerySupport } from '@/rpc/capabilities'
import { useSessionField, useSessions } from '@/store/sessions'

const NOTE_DOCK_OFFSET = 'bottom-[calc(40px+var(--safe-bottom,0px))]'

/**
 * Floating bottom-right glass composer docked over a note (or agent charter), matching the terminal composer:
 * collapsible to a compact pill, pinned to `doc` so every message leads with `[attached note …]`, with session
 * switching (locked when `pinnedSession` is set, e.g. a popped meeting note) and a floating reply bubble.
 * Mounts `ToolsSheet` so `/tools` and the composer's MCP button work without a chat header.
 */
export function NoteChat({
  note,
  doc,
  about = 'this note',
  pinnedSession = null,
  dockClassName = NOTE_DOCK_OFFSET,
}: {
  note: string
  doc: AttachRef
  about?: string
  /** When set (e.g. a popped meeting note), binds the composer to that session and hides New/switch. */
  pinnedSession?: string | null
  /** Optional class override for positioning the floating dock / collapsed pill (defaults above the 28 px editor footer). */
  dockClassName?: string
}) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const tileHost = useTileHost()
  const inTile = useInsideTile()
  const popped = isSoloPopout()
  const canList = useQuerySupport(['list_sessions'])

  const state = useNoteChat((s) => s.notes[note] ?? EMPTY)
  const set = useNoteChat((s) => s.set)
  const session = pinnedSession ?? state.session
  const collapsed = !state.open

  const sessionsQuery = useQuery({
    enabled: canList,
    queryKey: queryKeys.sessions,
    queryFn: () => api.list_sessions(),
    staleTime: 15_000,
  })

  const dockRef = useRef<HTMLDivElement | null>(null)
  const focusPendingRef = useRef(false)
  const createdSessionRef = useRef<string | null>(null)
  const justCreatedRef = useRef<string | null>(null)

  // Clear persisted attachment when the loaded session list shows the session is deleted or archived.
  useEffect(() => {
    if (pinnedSession || !session || !sessionsQuery.isSuccess || sessionsQuery.isFetching || !sessionsQuery.data) return
    const match = sessionsQuery.data.find((s) => s.id === session)
    if (match) {
      if (justCreatedRef.current === session) justCreatedRef.current = null
      if (match.archived) set(note, { session: null })
      return
    }
    if (justCreatedRef.current !== session) {
      set(note, { session: null })
    }
  }, [note, pinnedSession, session, sessionsQuery.data, sessionsQuery.isFetching, sessionsQuery.isSuccess, set])

  // 59 §9.3: "Ask theuth…" expands the floating dock and focuses its textarea.
  useEffect(() => {
    const onAsk = (ev: Event) => {
      if ((ev as CustomEvent<{ note?: string }>).detail?.note !== note) return
      focusPendingRef.current = true
      set(note, { open: true })
      const ta = dockRef.current?.querySelector('textarea')
      if (ta) {
        focusPendingRef.current = false
        ta.focus()
      }
    }
    window.addEventListener('theuth:note-ask', onAsk)
    return () => window.removeEventListener('theuth:note-ask', onAsk)
  }, [note, set])

  // Complete a deferred focus once expanding mounts the dock textarea.
  useEffect(() => {
    if (collapsed || !focusPendingRef.current) return
    const ta = dockRef.current?.querySelector('textarea')
    if (ta) {
      focusPendingRef.current = false
      ta.focus()
    }
  }, [collapsed, session])

  useLoadedSession(session)
  const running = (useSessionField(session ?? '', 'running') ?? false) as boolean
  const liveTitle = useSessionField(session ?? '', 'title')
  const listedSession = session ? sessionsQuery.data?.find((s) => s.id === session) : undefined
  const sessionTitle = session ? liveTitle || listedSession?.title || listedSession?.name || null : null
  const bound = useMemo(() => (session ? [{ session, title: sessionTitle }] : []), [session, sessionTitle])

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
    if (!session) {
      const pick = useDrafts.getState().pick
      const targetProject = activeSpaceDefaultProject({ hostProject: resolveTargetProject('note', note) })
      const { session: id } = await api.create_session({
        ...PLAIN_OPTIONS,
        project: targetProject,
        model: pick.model,
        effort: pick.effort,
      })
      if (doc.title) await api.rename_session(id, doc.title)
      await api.send_input(id, m.text, m.files, null, m.clientId)
      createdSessionRef.current = id
      return id
    }
    if (running) {
      await api.steer(session, m.text, m.clientId, m.files)
    } else {
      await api.send_input(session, m.text, m.files, null, m.clientId)
    }
    createdSessionRef.current = null
    return session
  }

  const onSent = (targetSession: string) => {
    const created = createdSessionRef.current === targetSession
    createdSessionRef.current = null
    if (created) {
      justCreatedRef.current = targetSession
      if (!pinnedSession) set(note, { session: targetSession })
      useSessions.getState().ensure(targetSession)
      useDrafts.getState().resetPick()
    } else if (targetSession) {
      useSessions.getState().ensure(targetSession)
    }
    void qc.invalidateQueries({ queryKey: queryKeys.sessions })
  }

  return (
    <>
      <FloatingComposerDock
        dockRef={dockRef}
        session={session}
        draftScope="panel:"
        pinned={doc}
        sessionChip={{
          title: sessionTitle,
          bound,
          boundLabel: `On ${about}`,
          locked: Boolean(pinnedSession),
          onPick: (s) => {
            justCreatedRef.current = null
            set(note, { session: s })
          },
          onNew: () => {
            justCreatedRef.current = null
            set(note, { session: null })
          },
          onOpen: openSession,
          canvasSelector: '.bn-container',
        }}
        collapsible={{
          collapsed,
          onCollapsedChange: (c) => set(note, { open: !c }),
          collapsedLabel: session ? shortName(sessionTitle, 20) : 'New session',
          collapsedMarker: 'data-note-composer-collapsed',
        }}
        placeholder={session ? 'Message session…' : `Ask about ${about}…`}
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
        marker="note"
        autoFocus={false}
        dockClassName={dockClassName}
      />
      <Capability required={toolsRequirements} hide>
        <ToolsSheet session={session ?? ''} />
      </Capability>
    </>
  )
}
