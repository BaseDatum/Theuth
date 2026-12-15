// 218 §8.8: the whiteboard — full window from the route (over sidebar and status bar), or inside a tile. Owns the view
// store, the CanvasHost, the lazy canvas, and the shell around it: the composer dock (the session view's composer),
// cluster, reply bubble, card sheet, outline view, the Pencil gestures and the keyboard. Reads the document through
// `useBoard`, writes through `canvas/ops` and the canvas handle; RPCs through `wbRpc`.

import './glass.css'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Check, ChevronRight, X } from 'lucide-react'
import { Suspense, lazy, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useStore } from 'zustand'
import { useNoteTitle } from '@/components/notes/useNoteTitle'
import { useDocument } from '@/components/editor/useDocument'
import { useIsMobile } from '@/hooks/use-mobile'
import { activeSpaceDefaultProject, resolveTargetProject } from '@/lib/cross-space'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { PLAIN_OPTIONS, useDrafts } from '@/lib/drafts'
import { putAttachment } from '@/lib/files'
import { usePointerCoarse } from '@/lib/mobile'
import { notify } from '@/lib/notify'
import { base64Blob, wbCapture } from '@/lib/wb-capture'
import { queryKeys, useApi } from '@/lib/rpc'
import { listenPencil, recognizeText } from '@/lib/ink-native'
import type { EngineProvider } from '@/lib/doc/provider'
import { useQuerySupport } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'
import { useNotices } from '@/store/notices'
import { useSessionField, useSessions } from '@/store/sessions'
import { useLoadedSession, useTurnReply } from '@/components/chat/floating/useTurnReply'
import { useTerminals } from '@/lib/useTerminals'
import { type AddKind, Cluster, type ClusterProps } from './Cluster'
import { Bubble } from './Bubble'
import { OutlineView, outlineText } from './OutlineView'
import { type SessionPick, WhiteboardComposer, useSessionTitle } from './WhiteboardComposer'
import { asUrl, excerptOf, parseFileRef, place, placeFromClipboard, placeImage } from './add'
import { bubbleAnchor } from './reply'
import type { PlannedImage, SendPlan, View, WhiteboardCanvasHandle, WhiteboardCanvasProps } from './canvas/api'
import { lifeOf, type Board, type Id, type Meta } from './canvas/model'
import * as ops from './canvas/ops'
import { createWhiteboardStore } from './canvas/store'
import { sourceOf, useBoard, useBoardSelector } from './canvas/useBoard'
import { clusterTimer } from './cluster-timer'
import { createHost } from './host'
import { briefMarkdown } from './export'
import { type EdgeMark, FOLLOW_PAUSE_MS, edgeMarks, sameEdgeMarks } from './edges'
import { pencilGestures } from './pencil-gestures'
import { imageKey, sendWhiteboard, withoutImage } from './send/send'
import { type WbTurnInfo, wbRpc } from './wire'
import { awake, CURSOR_IDLE_MS, EXIT_SHOW_MS, presentKey, presentMode, revealsCluster, revealsExit } from './present'
import { addTasks } from './task-cards'
import {
  clampOutlineWidth,
  maxOutlineWidth,
  OUTLINE_WIDTH_DEFAULT,
  OUTLINE_WIDTH_MIN,
  readOutlineWidth,
  writeOutlineWidth,
} from './outline-layout'

const loadCanvas = () => import('./canvas/Canvas')
const Canvas = lazy(loadCanvas)
// Lazy: modal sheets/pickers stay out of whiteboard boot until the owner opens them.
const CardSheet = lazy(() => import('./CardSheet').then((m) => ({ default: m.CardSheet })))
const ViewPicker = lazy(() => import('./ViewPicker').then((m) => ({ default: m.ViewPicker })))
const TasksPicker = lazy(() => import('./TasksPicker').then((m) => ({ default: m.TasksPicker })))
// Lazy: the task store and its queries, only for a board with a task card.
const TaskSync = lazy(() => import('./canvas/cards/TaskCard').then((m) => ({ default: m.TaskSync })))

export type WhiteboardViewProps = {
  doc: string
  session?: string | null
  embedded?: boolean
  /** The target session changed (picked, created by a first send, detached). */
  onSession?(session: string | null): void
  onClose?(): void
}

export function WhiteboardView(props: WhiteboardViewProps) {
  useEffect(() => {
    void loadCanvas()
  }, [])
  const live = useDocument({ doc: props.doc })
  const frame = props.embedded ? 'relative size-full overflow-hidden bg-background' : 'fixed inset-x-0 top-0 z-50 h-band overflow-hidden bg-background'
  if (live.error || live.status.kind === 'closed')
    return (
      <div className={`${frame} grid place-items-center`}>
        <div className="flex flex-col items-center gap-3 text-sm text-fg-secondary">
          <p>{live.error?.message ?? 'This whiteboard could not be opened.'}</p>
          {props.onClose && (
            <button type="button" onClick={props.onClose} className="rounded-lg bg-layer-2 px-3 py-1.5">
              Back to whiteboards
            </button>
          )}
        </div>
      </div>
    )
  if (!live.provider) return <div className={`${frame} animate-pulse`} aria-busy aria-label="Opening the whiteboard" />
  return <WhiteboardShell key={props.doc} {...props} provider={live.provider} frame={frame} />
}

type Chooser = { title: string; items: { key: string; label: string; detail?: string; run(): void }[] } | { title: string; input: string; placeholder: string; run(value: string): void }

const cardsOf = (b: Board) => Object.values(b.cards).filter((c) => c.state !== 'archived').length
const NO_PLAN: SendPlan = { marks: [], images: [], offScreen: 0 }
const NO_ANCHORED: NonNullable<WhiteboardCanvasProps['anchored']> = []
const sameIds = (a: readonly Id[], b: readonly Id[]) => a.length === b.length && a.every((x, i) => x === b[i])

/** Compact signature of active fresh ink strokes and their card geometry; ignores further version updates on already-superseded cards. */
export function freshInkSignature(b: Board): string {
  let sig = ''
  for (const s of Object.values(b.ink)) {
    if (lifeOf(b, s.id) !== 'fresh') continue
    if (!s.card) {
      sig += `${s.id};`
      continue
    }
    const c = b.cards[s.card]
    if (!c || c.state === 'archived') continue
    const sv = s.ver ?? 0
    const active = sv === c.versions.length || (sv === 0 && c.versions.length <= 1)
    if (!active) continue
    sig += `${s.id}:${c.x},${c.y},${c.w},${c.h};`
  }
  return sig
}

function LiveOutline({ provider, ...rest }: { provider: EngineProvider } & Omit<React.ComponentProps<typeof OutlineView>, 'board'>) {
  const board = useBoard(provider)
  return <OutlineView {...rest} board={board} />
}

function LiveTaskSync({ provider }: { provider: EngineProvider }) {
  const board = useBoard(provider)
  return <TaskSync doc={provider.doc} board={board} />
}

/** The whiteboard on an open document (tests and the dev fixture mount it on a local provider). */
export function WhiteboardShell({ doc, session: wanted = null, embedded = false, onSession, onClose, provider, frame }: WhiteboardViewProps & { provider: EngineProvider; frame: string }) {
  const api = useApi()
  const client = useConnection((s) => s.client)
  const qc = useQueryClient()
  const navigate = useNavigate()
  const phone = useIsMobile()
  const coarse = usePointerCoarse()
  const [store] = useState(() => createWhiteboardStore())
  const handle = useRef<WhiteboardCanvasHandle>(null)
  const rpc = useMemo(() => (client ? wbRpc(client) : null), [client])
  const rpcRef = useRef(rpc)
  rpcRef.current = rpc
  const host = useMemo(() => createHost({ doc, rpc: () => rpcRef.current, touch: coarse || phone }), [doc, coarse, phone])
  useEffect(() => () => host.dispose(), [host])
  const getBoard = useCallback(() => sourceOf(provider.doc).get(), [provider.doc])
  const [title, rename] = useNoteTitle(doc, provider)
  const readOnly = useBoardSelector(provider, (b) => b.meta.v > 1)
  // The outline: the phone's full default view; on wider screens a resizable side panel beside the live canvas.
  const [outline, setOutline] = useState(phone)
  const [outlineWidth, setOutlineWidth] = useState(() => readOutlineWidth())
  const [containerWidth, setContainerWidth] = useState(0)
  const [resizingOutline, setResizingOutline] = useState(false)
  const [openCard, setOpenCard] = useState<Id | null>(null)
  const [chooser, setChooser] = useState<Chooser | null>(null)
  const [pickingView, setPickingView] = useState(false)
  const [pickingTasks, setPickingTasks] = useState(false)
  const hasTaskCards = useBoardSelector(provider, (b) => Object.values(b.cards).some((c) => c.kind === 'task'))
  const fileInput = useRef<HTMLInputElement>(null)

  // ── Sessions: the target (R1: none → the first send makes one), the bound list (R12 chip, picker).
  const bound = useQuery({ enabled: !!rpc, queryKey: ['whiteboard', 'sessions', doc], queryFn: () => (rpc as NonNullable<typeof rpc>).sessions(doc), staleTime: 10_000 })
  const boundList = bound.data ?? []
  const [target, setTargetState] = useState<string | null>(wanted)
  const [explicitNone, setExplicitNone] = useState(false)
  useEffect(() => setTargetState(wanted), [wanted])
  const first = boundList[0]?.session ?? null
  const session = target ?? (explicitNone ? null : first)
  const setTarget = useCallback(
    (s: string | null) => {
      setTargetState(s)
      setExplicitNone(s === null)
      onSession?.(s)
    },
    [onSession],
  )
  useLoadedSession(session)
  const running = (useSessionField(session ?? '', 'running') ?? false) as boolean
  const sessionTitle = useSessionTitle(session, boundList)
  const refreshBound = () => void qc.invalidateQueries({ queryKey: ['whiteboard', 'sessions', doc] })
  const pick: SessionPick = {
    session,
    title: sessionTitle,
    bound: boundList,
    busy: running,
    onPick: (s) => {
      setTarget(s)
      if (rpc && !boundList.some((b) => b.session === s)) void rpc.bind(s, doc).then(refreshBound, (e: Error) => notify.error(e.message))
    },
    onNew: () => setTarget(null),
    onDetach: (s) => {
      if (rpc) void rpc.unbind(s, doc).then(refreshBound, (e: Error) => notify.error(e.message))
      if (s === session) setTarget(null)
    },
    onOpen: (s) => void navigate({ to: '/c/$session', params: { session: s } }),
  }

  // ── The composer dock: `FloatingComposerDock` measures `--wb-dock` on `frameEl` so overlays sit above it.
  const frameEl = useRef<HTMLDivElement>(null)
  const dock = useRef<HTMLDivElement>(null)
  const frameRectRef = useRef<DOMRect | null>(null)
  useEffect(() => {
    const el = frameEl.current
    if (!el) return
    const syncWidth = () => {
      const w = el.getBoundingClientRect().width || el.clientWidth
      if (w > 0) setContainerWidth(Math.round(w))
    }
    const invalidate = () => {
      frameRectRef.current = null
      syncWidth()
    }
    syncWidth()
    const ro = new ResizeObserver(invalidate)
    ro.observe(el)
    window.addEventListener('resize', invalidate)
    window.addEventListener('scroll', invalidate, { capture: true, passive: true })
    return () => {
      ro.disconnect()
      window.removeEventListener('resize', invalidate)
      window.removeEventListener('scroll', invalidate, { capture: true })
    }
  }, [])

  // ── Notices while full-window show above the composer (the status bar is covered).
  const notice = useNotices((s) => s.current)
  const [noticeShown, setNoticeShown] = useState<string | null>(null)
  useEffect(() => {
    if (embedded || !notice || notice.dismissed) return setNoticeShown(null)
    setNoticeShown(notice.text)
    const t = setTimeout(() => setNoticeShown(null), Math.max(0, notice.expiresAt - Date.now()))
    return () => clearTimeout(t)
  }, [notice, embedded])

  // ── Cluster: timer (B4) mirrored into the store (B3 reads it for the attribution panel).
  const timer = useMemo(() => clusterTimer({ onChange: (open) => store.getState().set({ clusterOpen: open }) }), [store])
  useEffect(() => () => timer.dispose(), [timer])
  const clusterOpen = useStore(store, (s) => s.clusterOpen)
  const keepControls = useStore(store, (s) => s.keepControls)
  useEffect(() => timer.keep(keepControls), [timer, keepControls])
  useEffect(() => store.subscribe((s, p) => s.penDown && !p.penDown && timer.pen()), [store, timer])

  // ── Present (`present.ts`): every piece of chrome hidden, Hand locked, the cursor gone after 2 s still. The exit
  // button shows only on a move into the top-right corner or a tap on the canvas (no keyboard on an iPad).
  const presenting = useMemo(() => presentMode(store), [store])
  useEffect(() => () => presenting.dispose(), [presenting])
  const present = useStore(store, (s) => s.present)
  const fullOutline = outline && phone
  const sidePanel = outline && !phone && !present
  const effectiveOutlineW = clampOutlineWidth(outlineWidth, containerWidth)
  const outlineMaxW = maxOutlineWidth(containerWidth)
  const outlineInset = sidePanel ? effectiveOutlineW : 0
  const selection = useStore(store, (s) => s.selection)
  // The panel's pointer leaves no highlight behind when it closes.
  useEffect(() => {
    if (!sidePanel) store.getState().set({ hover: null })
  }, [sidePanel, store])
  // The canvas's left edge moves by the panel's live width as it opens, resizes or closes: the view moves back by
  // the delta, so what was on screen stays where it was (the part the panel covers goes under it).
  const prevInset = useRef(outlineInset)
  useLayoutEffect(() => {
    const delta = outlineInset - prevInset.current
    if (delta === 0) return
    prevInset.current = outlineInset
    const h = handle.current
    if (!h) return
    const v = h.view()
    h.setView({ ...v, x: v.x - delta })
  }, [outlineInset])

  const resizeCleanup = useRef<(() => void) | null>(null)
  useEffect(() => () => resizeCleanup.current?.(), [])
  const resetOutlineWidth = (e: React.MouseEvent | React.KeyboardEvent) => {
    e.preventDefault()
    e.stopPropagation()
    const cw = frameEl.current?.getBoundingClientRect().width || frameEl.current?.clientWidth || containerWidth
    const next = clampOutlineWidth(OUTLINE_WIDTH_DEFAULT, cw)
    setOutlineWidth(next)
    writeOutlineWidth(next)
  }
  const startOutlineResize = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return
    e.preventDefault()
    e.stopPropagation()
    resizeCleanup.current?.()
    e.currentTarget.setPointerCapture?.(e.pointerId)
    const startX = e.clientX
    const startW = effectiveOutlineW
    const initialCw = frameEl.current?.getBoundingClientRect().width || frameEl.current?.clientWidth || containerWidth
    let latest = startW
    setResizingOutline(true)
    const prevCursor = document.body.style.cursor
    document.body.style.cursor = 'col-resize'
    const move = (ev: PointerEvent) => {
      const cw = frameEl.current?.getBoundingClientRect().width || frameEl.current?.clientWidth || initialCw
      latest = clampOutlineWidth(startW + (ev.clientX - startX), cw)
      setOutlineWidth(latest)
    }
    const finish = () => {
      window.removeEventListener('pointermove', move)
      window.removeEventListener('pointerup', finish)
      window.removeEventListener('pointercancel', finish)
      document.body.style.cursor = prevCursor
      resizeCleanup.current = null
      setResizingOutline(false)
      writeOutlineWidth(latest)
    }
    resizeCleanup.current = () => {
      window.removeEventListener('pointermove', move)
      window.removeEventListener('pointerup', finish)
      window.removeEventListener('pointercancel', finish)
      document.body.style.cursor = prevCursor
      resizeCleanup.current = null
    }
    window.addEventListener('pointermove', move)
    window.addEventListener('pointerup', finish)
    window.addEventListener('pointercancel', finish)
  }
  const [exitShown, setExitShown] = useState(false)
  const exitPeek = useMemo(() => awake({ ms: EXIT_SHOW_MS, onChange: setExitShown }), [])
  const cursorAwake = useMemo(() => awake({ ms: CURSOR_IDLE_MS, onChange: (on) => frameEl.current?.toggleAttribute('data-cursor-idle', !on) }), [])
  useEffect(
    () => () => {
      exitPeek.dispose()
      cursorAwake.dispose()
    },
    [exitPeek, cursorAwake],
  )
  useEffect(() => {
    if (!present) {
      exitPeek.stop()
      cursorAwake.stop()
      frameEl.current?.removeAttribute('data-cursor-idle')
      return
    }
    timer.hide()
    setOutline(false)
    setOpenCard(null)
    setChooser(null)
    cursorAwake.poke()
  }, [present, timer, exitPeek, cursorAwake])

  // ── Pencil double-tap / squeeze (iPad): the plugin forwards the gesture; the store stays the only writer of the tool.
  useEffect(() => {
    if (readOnly) return
    const gestures = pencilGestures(store, () => !store.getState().present && timer.show())
    let gone = false
    let unlisten: (() => void) | null = null
    void listenPencil(gestures.on).then((u) => {
      if (gone) u()
      else unlisten = u
    })
    return () => {
      gone = true
      unlisten?.()
      gestures.dispose()
    }
  }, [store, timer, readOnly])

  // ── Composer tray: what a send carries besides the words, re-planned as the board and the view change; an image
  // removed from the tray stays removed (by its key) and the off-screen opt-in stays on until the next send.
  const [planned, setPlanned] = useState<SendPlan>(NO_PLAN)
  const [offScreen, setOffScreen] = useState(false)
  const [removed, setRemoved] = useState<ReadonlySet<string>>(() => new Set())
  // Signature of fresh strokes + their anchored cards: edits to unrelated cards skip replan & clustering AND avoid re-rendering WhiteboardShell.
  const freshInkSig = useBoardSelector(provider, freshInkSignature)
  const hasFreshInkRef = useRef(false)
  hasFreshInkRef.current = freshInkSig !== ''
  const replanTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const replan = useCallback(() => {
    clearTimeout(replanTimer.current)
    if (!hasFreshInkRef.current) {
      setPlanned((p) => (p.marks.length === 0 && p.images.length === 0 && p.offScreen === 0 ? p : NO_PLAN))
      return
    }
    replanTimer.current = setTimeout(() => {
      const next = handle.current?.planSend({ offScreen }) ?? NO_PLAN
      setPlanned((p) =>
        p.marks.length === 0 && p.images.length === 0 && p.offScreen === 0 && next.marks.length === 0 && next.images.length === 0 && next.offScreen === 0
          ? p
          : next,
      )
    }, 300)
  }, [offScreen])
  useEffect(() => {
    replan()
    return () => clearTimeout(replanTimer.current)
  }, [replan, freshInkSig])
  const plan = useMemo(() => [...removed].reduce((p, key) => withoutImage(p, p.images.findIndex((i) => imageKey(i) === key)), planned), [planned, removed])
  const composeThumb = useCallback((i: PlannedImage) => handle.current?.composeImage(i, 160) ?? Promise.reject(new Error('no canvas')), [])
  const can = useQuerySupport(['list_models', 'vision_model'])
  const models = useQuery({ enabled: can, queryKey: queryKeys.models, queryFn: () => api.list_models() }).data
  const visionModel = useQuery({ enabled: can, queryKey: queryKeys.visionModel, queryFn: () => api.vision_model() }).data
  // Unbound (R1): the new session's pick from the composer's picker (the new-chat draft's, A2), else the engine default.
  const draftModel = useDrafts((s) => s.pick.model)
  const sessionModel = useSessionField(session ?? '', 'model')
  const model = (session ? sessionModel : draftModel) ?? useConnection.getState().info?.default_model
  const info = models?.find((m) => m.id === model)
  const noVision = !!info && !info.image && !visionModel

  // ── The reply bubble: after a turn of the target session ends.
  const [turnInfo, setTurnInfo] = useState<{ session: string; turn: WbTurnInfo } | null>(null)
  const [undoing, setUndoing] = useState(false)
  const { reply: turnReply, dismiss: dismissReply } = useTurnReply({
    session,
    running,
    onReply: (r) => {
      setTurnInfo(null)
      rpc?.turn(doc, r.session).then(
        (turn) => turn && setTurnInfo({ session: r.session, turn }),
        () => {},
      )
    },
  })
  const bubble = turnReply
    ? { text: turnReply.text, session: turnReply.session, turn: turnInfo?.session === turnReply.session ? turnInfo.turn : null }
    : null
  const anchor = useBoardSelector(provider, (b) => (bubble ? bubbleAnchor(bubble.turn, b) : null))

  // ── Off-screen work (design §4.5): placeholders and the cards the target session's latest turn touched, when out
  // of view, get an edge chevron; tap → pan there. The turn is re-read while the agent works (board changes, ~1 s).
  const [turnCards, setTurnCards] = useState<string[]>([])
  useEffect(() => {
    if (!rpc || !session) return setTurnCards([])
    let t: ReturnType<typeof setTimeout> | undefined
    const schedule = () => {
      clearTimeout(t)
      t = setTimeout(() => {
        rpc.turn(doc, session).then(
          (turn) => setTurnCards(turn && !turn.undone ? turn.cards : []),
          () => {},
        )
      }, 900)
    }
    schedule()
    const off = sourceOf(provider.doc).subscribe(schedule)
    return () => {
      clearTimeout(t)
      off()
    }
  }, [rpc, doc, session, provider.doc, running])
  const work = useBoardSelector(
    provider,
    (b) => {
      const ids = new Set(turnCards)
      for (const c of Object.values(b.cards)) if (c.placeholder !== undefined && c.by !== 'owner') ids.add(c.id)
      return [...ids].filter((id) => b.cards[id] && b.cards[id]?.state !== 'archived')
    },
    sameIds,
  )
  const [edges, setEdges] = useState<EdgeMark[]>([])
  const edgeFrame = useRef(0)
  const recomputeEdges = useCallback(() => {
    cancelAnimationFrame(edgeFrame.current)
    if (work.length === 0) {
      setEdges((prev) => (prev.length === 0 ? prev : []))
      return
    }
    edgeFrame.current = requestAnimationFrame(() => {
      const h = handle.current
      if (!h) {
        setEdges((prev) => (prev.length === 0 ? prev : []))
        return
      }
      const frame = h.frameRect()
      const targets = work.flatMap((id) => {
        const r = h.screenRectOf(id)
        return r ? [{ id, rect: r }] : []
      })
      const next = edgeMarks(frame, targets)
      setEdges((prev) => (sameEdgeMarks(prev, next) ? prev : next))
    })
  }, [work])
  useEffect(() => {
    recomputeEdges()
    return () => cancelAnimationFrame(edgeFrame.current)
  }, [recomputeEdges, outlineInset])
  const recomputeEdgesRef = useRef(recomputeEdges)
  recomputeEdgesRef.current = recomputeEdges
  const replanRef = useRef(replan)
  replanRef.current = replan
  const onCanvasTap = useCallback(() => {
    if (store.getState().present) exitPeek.poke()
    else timer.tap()
  }, [store, exitPeek, timer])
  const onPenActivity = useCallback(
    (down: boolean) => {
      if (down) timer.pen()
    },
    [timer],
  )
  const lastReplanView = useRef<View | null>(null)
  const movingRef = useRef(false)
  const movingEndTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  useEffect(() => () => clearTimeout(movingEndTimer.current), [])
  const setGlassMoving = useCallback((on: boolean) => {
    if (movingRef.current === on) return
    movingRef.current = on
    const el = frameEl.current
    if (!el) return
    for (const g of el.querySelectorAll('.wb-glass')) {
      if (on) g.setAttribute('data-moving', '')
      else g.removeAttribute('data-moving')
    }
  }, [])
  const onViewChange = useCallback((view: View, phase: 'move' | 'end') => {
    if (phase === 'move') {
      clearTimeout(movingEndTimer.current)
      clearTimeout(replanTimer.current)
      setGlassMoving(true)
    } else {
      clearTimeout(movingEndTimer.current)
      movingEndTimer.current = setTimeout(() => setGlassMoving(false), 160)
    }
    recomputeEdgesRef.current()
    if (phase === 'end' && hasFreshInkRef.current) {
      const prev = lastReplanView.current
      if (!prev || Math.round(prev.x) !== Math.round(view.x) || Math.round(prev.y) !== Math.round(view.y) || Math.round(prev.zoom * 100) !== Math.round(view.zoom * 100)) {
        lastReplanView.current = view
        replanRef.current()
      }
    }
  }, [setGlassMoving])

  // ── Follow: any finger or mouse touch on the canvas turns it off for 60 s, then it comes back (design §4.5).
  const followPause = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => () => clearTimeout(followPause.current ?? undefined), [])
  useEffect(() => store.subscribe((s, p) => s.follow !== p.follow && clearTimeout(followPause.current ?? undefined)), [store])
  const pauseFollow = (e: React.PointerEvent) => {
    if (e.pointerType === 'pen' || !store.getState().follow) return
    store.getState().set({ follow: false })
    followPause.current = setTimeout(() => store.getState().set({ follow: true }), FOLLOW_PAUSE_MS)
  }
  const undoTurn = async () => {
    if (!bubble?.turn || !rpc) return
    setUndoing(true)
    try {
      const r = await rpc.undoTurn(doc, bubble.session, bubble.turn.turn)
      const skipped = r.skipped.map((s) => `${s.alias ?? s.id}: ${s.why}`)
      if (skipped.length) notify.warning(`Undid ${r.undone} ${r.undone === 1 ? 'change' : 'changes'}; kept ${skipped.length}`, { description: skipped.join('; ') })
      else notify.success(r.undone ? `Undid the agent's turn (${r.undone} ${r.undone === 1 ? 'change' : 'changes'})` : 'Nothing to undo')
      setTurnInfo((t) => (t ? { ...t, turn: { ...t.turn, undone: true } } : t))
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setUndoing(false)
    }
  }
  const openSession = (s: string | null = session) => s && void navigate({ to: '/c/$session', params: { session: s } })

  /** The composer's plain send (typed, dictated, or a voice note): the words and its attachments go with the
   * whiteboard — the tray's images and marks, handwriting, the selection, the context — into the picked session, or
   * a new one made by this first send (R1). Answers the session it went to; a failure leaves the ink fresh (M2). */
  const deliver = async (m: { text: string; files: string[]; clientId: string }): Promise<string> => {
    const h = handle.current
    if (!h || !rpc) throw new Error('The whiteboard is still opening')
    dismissReply()
    setTurnInfo(null)
    try {
      const r = await sendWhiteboard(
        {
          handle: h,
          capture: host.capture,
          recognize: recognizeText,
          wb: rpc,
          putAttachment: (blob, ext, s) => putAttachment(api, blob, ext, s),
          sendInput: (s, body, files, id) => api.send_input(s, body, files, null, id),
          steer: (s, body, id, files) => api.steer(s, body, id, files),
          createSession: async (p) => {
            const targetProject = activeSpaceDefaultProject({ hostProject: resolveTargetProject('whiteboard', doc) })
            return (await api.create_session({ ...PLAIN_OPTIONS, project: targetProject, model: p.model, effort: p.effort })).session
          },
          dpr: globalThis.devicePixelRatio || 1,
        },
        {
          doc,
          title: title || 'Whiteboard',
          cards: cardsOf(getBoard()),
          text: m.text,
          session,
          running,
          bound: !!session && boundList.some((b) => b.session === session),
          vision: !noVision,
          selection: store.getState().selection,
          clientId: m.clientId,
          // The tray as shown when it was edited; else planned now (the marks in view at the moment of sending).
          plan: removed.size > 0 || offScreen ? plan : undefined,
          frameOf: (c) => getBoard().cards[c]?.frame,
          pick: session ? undefined : useDrafts.getState().pick,
          files: m.files,
        },
      )
      return r.session
    } catch (e) {
      throw new Error(`Not sent — your marks are kept for the next try: ${e instanceof Error ? e.message : String(e)}`)
    }
  }
  const sent = (s: string) => {
    // A first send (R1) made the session: it becomes the target (and `?session=`); the engine's echo fills its rows.
    if (s && s !== session) {
      setTarget(s)
      useSessions.getState().ensure(s)
      // The pick went into this session (as `openDraftSession` spends it).
      useDrafts.getState().resetPick()
    }
    refreshBound()
    setRemoved(new Set())
    setOffScreen(false)
    replan()
  }

  // ── Add.
  const terminals = useTerminals(session ?? '')
  const spot = (w: number, h: number) => handle.current?.freeSpot(w, h) ?? { x: 0, y: 0 }
  const select = (id: Id | null) => id && store.getState().set({ selection: [id] })
  const add = async (kind: AddKind) => {
    const d = provider.doc
    try {
      switch (kind) {
        case 'sticky': {
          // An empty sticky opens for typing at once (entered = its textarea), as a new note would.
          const id = place(d, spot, 'sticky', 'Sticky', { t: 'sticky', text: '' })
          return store.getState().set({ selection: [id], entered: id })
        }
        case 'note': {
          const targetProject = activeSpaceDefaultProject({ hostProject: resolveTargetProject('whiteboard', doc) })
          const n = await api.doc_create('Whiteboard note', null, targetProject)
          return select(place(d, spot, 'note', n.title || 'Note', { t: 'note', doc: n.id }))
        }
        case 'web':
          return setChooser({
            title: 'Add a web page',
            input: '',
            placeholder: 'https://…',
            run: (v) => {
              const url = asUrl(v)
              if (!url) return notify.warning('That is not a web address')
              select(place(d, spot, 'web', new URL(url).hostname, { t: 'web', url }))
            },
          })
        case 'image':
          return fileInput.current?.click()
        case 'view':
          return setPickingView(true)
        case 'tasks':
          return setPickingTasks(true)
        case 'clipboard': {
          const id = await placeFromClipboard(d, spot, host.blobPut)
          return id ? select(id) : notify('The clipboard is empty')
        }
        case 'excerpt':
          if (!session) return
          return setChooser({
            title: 'Add a file excerpt',
            input: '',
            placeholder: 'src/app.ts:10-40',
            run: (v) => {
              const ref = parseFileRef(v)
              if (!ref) return
              api.file_view_read(session, ref.path, null).then(
                (f) => {
                  const source = excerptOf(ref.path, f.text, f.lang || undefined, ref.start, ref.end)
                  const name = ref.path.split('/').pop() || ref.path
                  select(place(d, spot, 'excerpt', `${name} ${source.start}–${source.end}`, source))
                },
                (e: Error) => notify.error(`Could not read ${ref.path}: ${e.message}`),
              )
            },
          })
        case 'diff':
          if (!session) return
          return select(place(d, spot, 'diff', 'Working tree', { t: 'diff', session, spec: { mode: 'worktree' }, as_of: Date.now() }))
        case 'terminal':
          if (!session) return
          return setChooser({
            title: 'Add a terminal',
            items: terminals.map((t) => ({ key: t.id, label: t.name ?? t.command, detail: t.state, run: () => select(place(d, spot, 'terminal', t.name ?? t.command, { t: 'terminal', session, job: t.id })) })),
          })
        case 'artifact': {
          if (!session) return
          const list = await api.list_artifacts(session, null)
          const pages = list.filter((a) => a.mime.startsWith('text/html') || a.mime.startsWith('image/'))
          return setChooser({
            title: 'Add an artifact',
            items: pages.map((a) => ({
              key: a.call_id,
              label: a.title || a.name,
              detail: a.mime.startsWith('image/') ? 'image' : 'page',
              run: () =>
                select(
                  a.mime.startsWith('image/')
                    ? place(d, spot, 'image', a.title || a.name, { t: 'image', session, call_id: a.call_id })
                    : place(d, spot, 'page', a.title || a.name, { t: 'page', session, call_id: a.call_id }),
                ),
            })),
          })
        }
      }
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }
  const addable: Record<AddKind, boolean> = { sticky: true, note: true, web: true, image: true, view: true, tasks: true, clipboard: true, artifact: !!session, excerpt: !!session, diff: !!session, terminal: !!session && terminals.length > 0 }

  // ── Keyboard (desktop, full window): V H P E L F N O, ⌘0, ⌘↵, Esc.
  const keyStateRef = useRef({ add, openCard, readOnly })
  keyStateRef.current = { add, openCard, readOnly }
  useEffect(() => {
    if (embedded) return
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return
      const t = e.target as HTMLElement | null
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return
      const st = store.getState()
      const mod = e.metaKey || e.ctrlKey
      if (mod && e.key === '0') return e.preventDefault(), handle.current?.fit('all')
      if (mod && e.key === 'Enter') return e.preventDefault(), dock.current?.querySelector('textarea')?.focus()
      if (mod || e.altKey) return
      const k = e.key.toLowerCase()
      if (e.key === 'Escape') {
        if (keyStateRef.current.openCard) return setOpenCard(null)
        if (st.entered) return st.set({ entered: null })
        return timer.hide()
      }
      const modes: Record<string, 'select' | 'hand' | 'draw' | 'erase' | 'link' | 'frame'> = { v: 'select', h: 'hand', p: 'draw', e: 'erase', l: 'link', f: 'frame' }
      const m = modes[k]
      if (m) return st.set({ mode: st.mode === m ? 'idle' : m })
      if (k === 'n' && !keyStateRef.current.readOnly) return void keyStateRef.current.add('sticky')
      if (k === 'o') return setOutline((o) => !o)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [embedded, store, timer])

  // Present's keys come first (capture): Shift+P toggles, Esc leaves Present before it reaches the card, the cluster or
  // the ink tool (its latch is untouched), and the single-key shortcuts stay out while presenting. Embedded (a tile):
  // Shift+P only while the focus is inside this whiteboard.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const t = e.target as HTMLElement | null
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))) return
      const on = store.getState().present
      if (embedded && !on && !frameEl.current?.contains(document.activeElement)) return
      const k = presentKey(e, on)
      if (!k) return
      e.stopPropagation()
      if (k === 'swallow') return
      e.preventDefault()
      if (k === 'toggle') presenting.toggle()
      else presenting.off()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [embedded, presenting, store])

  // Desktop: the cluster also rises when the mouse moves toward it (rightwards along the right edge, lower half) — on
  // the move itself, never after a rest, and never with Hand or while presenting (`revealsCluster`).
  const onPointerMove = (e: React.PointerEvent) => {
    const st = store.getState()
    if (!frameRectRef.current) frameRectRef.current = e.currentTarget.getBoundingClientRect()
    const r = frameRectRef.current
    const at = { x: e.clientX, y: e.clientY }
    if (st.present) {
      cursorAwake.poke()
      if (e.pointerType === 'mouse' && revealsExit(at, r)) exitPeek.poke()
      return
    }
    if (e.pointerType !== 'mouse' || coarse) return
    // Not over the composer, which sits in that strip.
    const over = e.target instanceof Element && e.target.closest('[data-whiteboard-composer]') !== null
    if (!over && !st.clusterOpen && revealsCluster(at, r, e.movementX, st.mode, st.present)) timer.show()
    else if (st.clusterOpen) timer.activity()
  }

  // ── Export (P5, cheap parts): a note brief, and the current view as a PNG on the clipboard.
  const exportBrief = async () => {
    try {
      const targetProject = activeSpaceDefaultProject({ hostProject: resolveTargetProject('whiteboard', doc) })
      const n = await api.doc_create(`${title || 'Whiteboard'} — brief`, briefMarkdown(getBoard(), title, doc), targetProject)
      notify.success('Brief saved as a note', { action: { label: 'Open', onClick: () => void navigate({ to: '/notes/$id', params: { id: n.id } }) } })
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }
  /** The ClipboardItem is built inside the click (Safari/WKWebView keep the gesture for a promised blob). */
  const copyViewPng = () => {
    const h = handle.current
    if (!h) return
    timer.hide()
    const png = (async () => {
      // Two frames: the cluster and its menu are gone from the capture.
      for (let i = 0; i < 2; i++) await new Promise<void>((r) => requestAnimationFrame(() => r()))
      const r = h.frameRect()
      const shot = await wbCapture({ x: r.left, y: r.top, width: r.width, height: r.height })
      if (!shot) throw new Error('Copying the view as a picture needs the desktop or iPad app')
      return base64Blob(shot.png)
    })()
    const write = typeof ClipboardItem === 'function' && navigator.clipboard?.write ? navigator.clipboard.write([new ClipboardItem({ 'image/png': png })]) : Promise.reject(new Error('This window cannot copy pictures'))
    write.then(
      () => notify.success('View copied as a picture'),
      (e: unknown) => notify.error(e instanceof Error ? e.message : String(e)),
    )
    png.catch(() => {})
  }

  const more = (
    <MoreMenu
      provider={provider}
      title={title}
      onRename={rename}
      onBg={(bg) => ops.setBg(provider.doc, bg)}
      store={store}
      onRestore={(id) => ops.restore(provider.doc, [id])}
      onCopy={() => void navigator.clipboard?.writeText(outlineText(getBoard(), title)).then(() => notify.success('Outline copied'), () => notify.error('Could not copy'))}
      onBrief={() => void exportBrief()}
      onPng={copyViewPng}
      onClose={onClose}
    />
  )

  const card = useBoardSelector(provider, (b) => (openCard ? b.cards[openCard] : undefined))
  const replyBubbleProps = bubble
    ? {
        text: bubble.text,
        canUndo: !!bubble.turn && !bubble.turn.undone && bubble.turn.writes > 0,
        undoing,
        onUndo: () => void undoTurn(),
        onDismiss: () => {
          dismissReply()
          setTurnInfo(null)
        },
        onOpenSession: () => openSession(bubble.session),
      }
    : null
  const anchoredBubble = replyBubbleProps && anchor && !fullOutline && !present ? <Bubble {...replyBubbleProps} floating={false} /> : null
  const anchored = useMemo(
    () => (anchoredBubble && anchor ? [{ key: 'reply', card: anchor, node: anchoredBubble }] : NO_ANCHORED),
    [anchoredBubble, anchor],
  )
  const controls: Omit<ClusterProps, 'onHold'> = {
    store,
    onActivity: () => timer.activity(),
    onAdd: (k: AddKind) => void add(k),
    onFit: () => handle.current?.fit(store.getState().selection.length ? 'selection' : 'all'),
    onOutline: () => {
      timer.hide()
      setOutline((o) => phone || !o)
    },
    onPresent: () => presenting.on(),
    onUndo: () => handle.current?.undo(),
    onRedo: () => handle.current?.redo(),
    canUndo: handle.current?.canUndo() ?? false,
    canRedo: handle.current?.canRedo() ?? false,
    more,
    addable: readOnly ? { sticky: false, note: false, web: false, image: false, view: false, tasks: false, clipboard: false, artifact: false, excerpt: false, diff: false, terminal: false } : addable,
  }

  /** Side panel: select the item on the canvas and bring it into view (a link: both its ends). */
  const reveal = (id: Id) => {
    const h = handle.current
    store.getState().set({ selection: [id], entered: null })
    const link = getBoard().links[id]
    if (link) h?.fit({ ids: [link.from, link.to] })
    else h?.focus(id, { animate: !matchMedia('(prefers-reduced-motion: reduce)').matches })
  }

  return (
    <div ref={frameEl} className={frame} data-whiteboard={doc} data-present={present ? '' : undefined} onPointerMove={onPointerMove}>
      {fullOutline ? (
        <div className="absolute inset-0 overflow-y-auto">
          <LiveOutline
            provider={provider}
            title={title}
            a={{
              onOpen: setOpenCard,
              onShow: (id) => {
                setOutline(false)
                requestAnimationFrame(() => handle.current?.focus(id, { animate: !matchMedia('(prefers-reduced-motion: reduce)').matches }))
              },
              onDim: readOnly ? undefined : (id) => ops.dim(provider.doc, [id], 'set aside'),
              onUndim: readOnly ? undefined : (id) => ops.patchCard(provider.doc, id, { state: 'live', tag: undefined }),
              onArchive: readOnly ? undefined : (id) => ops.archive(provider.doc, [id]),
              onRestore: readOnly ? undefined : (id) => ops.restore(provider.doc, [id]),
              onPin: readOnly ? undefined : (id, on) => ops.pinMark(provider.doc, id, on),
              toolbar: (
                <>
                  <ToolbarButton onClick={() => setOutline(false)}>Show canvas</ToolbarButton>
                  {!readOnly && <ToolbarButton onClick={() => void add('sticky')}>Add sticky</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('note')}>Add note</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('web')}>Add web page</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('image')}>Add image</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('view')}>Add app view</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('tasks')}>Add tasks</ToolbarButton>}
                  {!readOnly && <ToolbarButton onClick={() => void add('clipboard')}>Paste</ToolbarButton>}
                  <ToolbarButton onClick={() => handle.current?.undo()}>Undo</ToolbarButton>
                  <ToolbarButton onClick={() => handle.current?.redo()}>Redo</ToolbarButton>
                  <ToolbarButton onClick={() => void navigator.clipboard?.writeText(outlineText(getBoard(), title)).then(() => notify.success('Outline copied'))}>Copy outline</ToolbarButton>
                  {onClose && <ToolbarButton onClick={onClose}>Close</ToolbarButton>}
                </>
              ),
            }}
          />
        </div>
      ) : null}
      {sidePanel && (
        // Its own pointer, wheel and keys stay here (the canvas is a sibling, never under it): a drag never pans, the
        // wheel scrolls the list, and no key reaches the canvas or the shell's shortcuts (Delete would archive the
        // picked card). Its own keys: Esc and O close it, ↑/↓ move between rows.
        <aside
          aria-label="Outline"
          data-outline-panel=""
          className="wb-glass absolute inset-y-0 left-0 z-20"
          style={{ width: effectiveOutlineW }}
          onPointerDown={(e) => e.stopPropagation()}
          onWheel={(e) => e.stopPropagation()}
          onKeyUp={(e) => e.stopPropagation()}
          onKeyDown={(e) => {
            e.stopPropagation()
            const plain = !e.metaKey && !e.ctrlKey && !e.altKey
            if (e.key === 'Escape' || (plain && e.key.toLowerCase() === 'o')) {
              e.preventDefault()
              return setOutline(false)
            }
            if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return
            const rows = [...e.currentTarget.querySelectorAll<HTMLElement>('[data-outline-id]')]
            const i = rows.indexOf(document.activeElement as HTMLElement)
            const next = rows[e.key === 'ArrowDown' ? Math.min(rows.length - 1, i + 1) : Math.max(0, i - 1)]
            if (!next) return
            e.preventDefault()
            next.focus()
          }}
        >
          <div className="h-full overflow-y-auto overscroll-contain pt-[var(--safe-top,0px)] pl-[var(--safe-left,0px)]">
            <LiveOutline
              provider={provider}
              panel
              title={title}
              selected={selection}
              a={{
                onOpen: setOpenCard,
                onSelect: reveal,
                onHover: (id) => store.getState().set({ hover: id }),
                onRestore: readOnly ? undefined : (id) => ops.restore(provider.doc, [id]),
                onPin: readOnly ? undefined : (id, on) => ops.pinMark(provider.doc, id, on),
                toolbar: (
                  <>
                    <ToolbarButton onClick={() => setOutline(false)}>Close outline</ToolbarButton>
                    <ToolbarButton onClick={() => void navigator.clipboard?.writeText(outlineText(getBoard(), title)).then(() => notify.success('Outline copied'))}>Copy outline</ToolbarButton>
                  </>
                ),
              }}
            />
          </div>
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label="Resize outline"
            aria-valuenow={effectiveOutlineW}
            aria-valuemin={OUTLINE_WIDTH_MIN}
            aria-valuemax={outlineMaxW}
            tabIndex={0}
            data-outline-resizer=""
            data-dragging={resizingOutline ? '' : undefined}
            title="Drag to resize outline · Double-click to reset"
            className="absolute inset-y-0 -right-1 z-30 w-2.5 cursor-col-resize touch-none select-none after:absolute after:inset-y-0 after:left-1 after:w-px after:bg-transparent after:transition-colors hover:after:w-0.5 hover:after:bg-fg-accent/70 focus-visible:outline-none focus-visible:after:w-0.5 focus-visible:after:bg-fg-accent data-[dragging]:after:w-0.5 data-[dragging]:after:bg-fg-accent"
            onPointerDown={startOutlineResize}
            onDoubleClick={resetOutlineWidth}
            onKeyDown={(e) => {
              if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
                e.preventDefault()
                e.stopPropagation()
                const cw = frameEl.current?.getBoundingClientRect().width || frameEl.current?.clientWidth || containerWidth
                const delta = e.key === 'ArrowRight' ? 20 : -20
                const next = clampOutlineWidth(effectiveOutlineW + delta, cw)
                setOutlineWidth(next)
                writeOutlineWidth(next)
              } else if (e.key === 'Home') {
                resetOutlineWidth(e)
              }
            }}
          />
        </aside>
      )}
      {/* The canvas: beside the side panel; under the phone's full outline it stays mounted (its handle feeds the
       * composer), opacity-0 as well: React Flow sets `visibility: visible` inline on measured nodes, so `invisible`
       * alone leaves cards over the outline. */}
      <div className="absolute inset-y-0 right-0" style={{ left: outlineInset }} data-canvas-region="" {...noSidebarSwipe}>
        <div className={fullOutline ? 'pointer-events-none invisible absolute inset-0 opacity-0' : 'absolute inset-0'} aria-hidden={fullOutline} onPointerDownCapture={pauseFollow}>
          <Suspense fallback={<div className="size-full bg-background" />}>
            <Canvas
              ref={handle}
              provider={provider}
              store={store}
              host={host}
              readOnly={readOnly || phone}
              embedded={embedded}
              className="size-full"
              outlineWidth={outlineInset}
              frameRef={frameEl}
              anchored={anchored}
              onCanvasTap={onCanvasTap}
              onPenActivity={onPenActivity}
              onViewChange={onViewChange}
              onCardOpen={setOpenCard}
            />
          </Suspense>
        </div>
        {!fullOutline &&
          !present &&
          edges.map((m) => {
            const c = getBoard().cards[m.id]
            return (
              <button
                key={m.id}
                type="button"
                aria-label={`Off screen: ${c?.title || 'a card'}${c?.placeholder !== undefined ? ' (being made)' : ''}. Show it`}
                title={c?.title}
                onClick={() => handle.current?.focus(m.id, { animate: !matchMedia('(prefers-reduced-motion: reduce)').matches })}
                className="wb-glass absolute z-10 grid size-9 -translate-x-1/2 -translate-y-1/2 place-items-center rounded-full"
                style={{ left: m.x, top: m.y }}
              >
                <ChevronRight className="size-4" style={{ transform: `rotate(${m.angle}deg)` }} aria-hidden />
              </button>
            )
          })}
      </div>
      {!fullOutline && !present && clusterOpen && <Cluster {...controls} onHold={timer.hold} />}
      {!embedded && onClose && clusterOpen && !fullOutline && !present && (
        <button type="button" aria-label="Close the whiteboard" onClick={onClose} className="wb-glass wb-rise absolute top-[calc(16px+var(--safe-top,0px))] right-[calc(24px+var(--safe-right,0px))] z-20 grid size-11 place-items-center rounded-full">
          <X className="size-5" />
        </button>
      )}
      {present && exitShown && (
        <button
          type="button"
          onClick={() => presenting.off()}
          className="wb-glass wb-rise absolute top-[calc(16px+var(--safe-top,0px))] right-[calc(24px+var(--safe-right,0px))] z-20 flex h-11 items-center gap-2 rounded-full px-4 text-sm"
        >
          <X className="size-4" aria-hidden />
          Stop presenting
        </button>
      )}
      <WhiteboardComposer
        doc={doc}
        pick={pick}
        tools={controls}
        tray={{
          getBoard,
          plan,
          offScreen,
          onOffScreen: setOffScreen,
          onRemove: (i) => {
            const image = plan.images[i]
            if (image) setRemoved((r) => new Set(r).add(imageKey(image)))
          },
          compose: composeThumb,
          noVision,
          status: noticeShown,
        }}
        deliver={deliver}
        onSent={sent}
        dockRef={dock}
        containerRef={frameEl}
        reply={!anchor || fullOutline ? replyBubbleProps : null}
        beside={clusterOpen && !fullOutline}
        hideOverlays={present}
      />
      {card && !present && (
        <Suspense fallback={null}>
          <CardSheet card={card} phone={phone} blobUrl={host.blobUrl} onClose={() => setOpenCard(null)} onSession={(s) => openSession(s)} />
        </Suspense>
      )}
      {chooser && <ChooserDialog c={chooser} onDone={() => setChooser(null)} />}
      {pickingView && (
        <Suspense fallback={null}>
          <ViewPicker onPick={(path, t) => select(place(provider.doc, spot, 'view', t, { t: 'view', path }))} onDone={() => setPickingView(false)} />
        </Suspense>
      )}
      {pickingTasks && (
        <Suspense fallback={null}>
          <TasksPicker
            onPick={(tasks, t) => {
              const r = addTasks(provider.doc, getBoard(), spot, tasks, t)
              if (!r) return notify('Those tasks are already on the whiteboard')
              store.getState().set({ selection: [r.frame] })
              requestAnimationFrame(() => handle.current?.fit({ ids: [r.frame, ...r.cards] }))
            }}
            onDone={() => setPickingTasks(false)}
          />
        </Suspense>
      )}
      {!readOnly && hasTaskCards && (
        <Suspense fallback={null}>
          <LiveTaskSync provider={provider} />
        </Suspense>
      )}
      <input
        ref={fileInput}
        type="file"
        accept="image/*"
        className="hidden"
        onChange={(e) => {
          const f = e.target.files?.[0]
          e.target.value = ''
          if (f) void placeImage(provider.doc, spot, host.blobPut, f, f.name.replace(/\.[^.]+$/, '') || 'Image').then(select, (err: Error) => notify.error(err.message))
        }}
      />
    </div>
  )
}

function ToolbarButton({ onClick, children }: { onClick(): void; children: React.ReactNode }) {
  return (
    <button type="button" onClick={onClick} className="min-h-9 rounded-lg bg-layer-1 px-3 text-sm text-fg-primary hover:bg-layer-2 focus-visible:outline focus-visible:outline-2 focus-visible:outline-fg-accent">
      {children}
    </button>
  )
}

function ChooserDialog({ c, onDone }: { c: Chooser; onDone(): void }) {
  const [value, setValue] = useState('input' in c ? c.input : '')
  return (
    <div className="absolute inset-0 z-50 grid place-items-center bg-black/20" onPointerDown={(e) => e.target === e.currentTarget && onDone()}>
      <div role="dialog" aria-label={c.title} className="wb-glass flex max-h-[70%] w-[min(360px,calc(100vw-32px))] flex-col gap-2 rounded-2xl p-3" onKeyDown={(e) => e.key === 'Escape' && onDone()}>
        <h2 className="px-1 text-sm font-semibold">{c.title}</h2>
        {'items' in c ? (
          c.items.length === 0 ? (
            <p className="wb-muted px-1 text-sm">Nothing to add from this session yet.</p>
          ) : (
            <ul className="flex flex-col overflow-y-auto">
              {c.items.map((i) => (
                <li key={i.key}>
                  <button type="button" onClick={() => (i.run(), onDone())} className="wb-press flex min-h-11 w-full items-center gap-2 rounded-xl px-3 text-left text-sm">
                    <span className="min-w-0 flex-1 truncate">{i.label}</span>
                    {i.detail && <span className="wb-muted text-xs">{i.detail}</span>}
                  </button>
                </li>
              ))}
            </ul>
          )
        ) : (
          <form
            className="flex gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              c.run(value)
              onDone()
            }}
          >
            {/* biome-ignore lint/a11y/noAutofocus: the dialog exists to take this one value */}
            <input autoFocus value={value} onChange={(e) => setValue(e.target.value)} placeholder={c.placeholder} className="wb-well min-w-0 flex-1 rounded-lg px-3 py-2 text-sm outline-none" />
            <button type="submit" className="rounded-lg bg-fg-accent px-3 text-sm font-semibold text-primary-foreground hover:bg-fg-accent-hover">
              Add
            </button>
          </form>
        )}
      </div>
    </div>
  )
}

const BGS: Meta['bg'][] = ['dots', 'grid', 'paper', 'none']

function MoreMenu(p: {
  provider: EngineProvider
  title: string
  onRename(t: string): void
  onBg(bg: Meta['bg']): void
  store: ReturnType<typeof createWhiteboardStore>
  onRestore(id: Id): void
  onCopy(): void
  onBrief(): void
  onPng(): void
  onClose?: () => void
}) {
  const meta = useBoardSelector(p.provider, (b) => b.meta)
  const archived = useBoardSelector(
    p.provider,
    (b) => Object.values(b.cards).filter((c) => c.state === 'archived').map((c) => ({ id: c.id, title: c.title })),
    (a, b) => a.length === b.length && a.every((x, i) => x.id === b[i]!.id && x.title === b[i]!.title),
  )
  const [name, setName] = useState(p.title)
  const v = useStore(p.store)
  const toggle = (label: string, on: boolean, patch: () => void) => (
    <button type="button" role="menuitemcheckbox" aria-checked={on} onClick={patch} className="wb-press flex min-h-11 w-full items-center gap-2 rounded-xl px-3 text-left text-sm">
      <span className="grid size-4 place-items-center">{on && <Check className="size-4" />}</span>
      {label}
    </button>
  )
  return (
    <div className="flex flex-col gap-1" role="menu" aria-label="Whiteboard options">
      <form
        className="px-2 pt-1"
        onSubmit={(e) => {
          e.preventDefault()
          if (name.trim()) p.onRename(name.trim())
        }}
      >
        <label className="wb-muted text-[11px] font-semibold uppercase tracking-wide" htmlFor="wb-title">
          Title
        </label>
        <input id="wb-title" value={name} onChange={(e) => setName(e.target.value)} onBlur={() => name.trim() && p.onRename(name.trim())} className="wb-well mt-1 w-full rounded-lg px-2 py-1.5 text-sm outline-none" />
      </form>
      <div className="px-2">
        <div className="wb-muted pt-1 text-[11px] font-semibold uppercase tracking-wide">Background</div>
        <div className="mt-1 flex gap-1" role="radiogroup" aria-label="Background">
          {BGS.map((bg) => (
            <button key={bg} type="button" role="radio" aria-checked={meta.bg === bg} onClick={() => p.onBg(bg)} className="wb-press rounded-lg px-2 py-1.5 text-xs capitalize" data-on={meta.bg === bg}>
              {bg}
            </button>
          ))}
        </div>
      </div>
      <div className="my-1 h-px bg-current opacity-10" />
      {toggle('Show answered marks', v.showAnswered, () => v.set({ showAnswered: !v.showAnswered }))}
      {toggle('Keep controls open', v.keepControls, () => v.set({ keepControls: !v.keepControls }))}
      {toggle('Draw with finger', v.fingerInk, () => v.set({ fingerInk: !v.fingerInk }))}
      <button type="button" onClick={p.onCopy} className="wb-press flex min-h-11 w-full items-center rounded-xl px-3 pl-9 text-left text-sm">
        Copy outline
      </button>
      <button type="button" onClick={p.onBrief} className="wb-press flex min-h-11 w-full items-center rounded-xl px-3 pl-9 text-left text-sm">
        Export as a note
      </button>
      <button type="button" onClick={p.onPng} className="wb-press flex min-h-11 w-full items-center rounded-xl px-3 pl-9 text-left text-sm">
        Copy view as a picture
      </button>
      {archived.length > 0 && (
        <>
          <div className="my-1 h-px bg-current opacity-10" />
          <div className="wb-muted px-3 text-[11px] font-semibold uppercase tracking-wide">Archived cards</div>
          {archived.map((a) => (
            <button key={a.id} type="button" onClick={() => p.onRestore(a.id)} className="wb-press flex min-h-11 w-full items-center gap-2 rounded-xl px-3 text-left text-sm">
              <span className="min-w-0 flex-1 truncate">{a.title || 'Untitled'}</span>
              <span className="wb-muted text-xs">Restore</span>
            </button>
          ))}
        </>
      )}
      <div className="my-1 h-px bg-current opacity-10" />
      <a href="https://reactflow.dev" target="_blank" rel="noreferrer" className="wb-muted px-3 py-2 text-xs">
        Canvas by React Flow
      </a>
      {p.onClose && (
        <button type="button" onClick={p.onClose} className="wb-press flex min-h-11 w-full items-center rounded-xl px-3 pl-9 text-left text-sm">
          Close the whiteboard
        </button>
      )}
    </div>
  )
}
