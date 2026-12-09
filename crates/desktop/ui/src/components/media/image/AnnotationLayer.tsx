import '@annotorious/react/annotorious-react.css'
import {
  ShapeType,
  boundsFromPoints,
  simplifyPoints,
  type DrawingStyle,
  type ImageAnnotation,
  type ImageAnnotator as AnnotoriousImageAnnotator,
  type Polygon,
} from '@annotorious/annotorious'
import {
  Annotorious,
  ImageAnnotationPopup,
  ImageAnnotator,
  useAnnotator,
  type PopupProps,
} from '@annotorious/react'
import {
  Bot,
  MousePointer2,
  Pencil,
  Pentagon,
  Send,
  Square,
  Tag,
  Trash2,
  User,
  X,
} from 'lucide-react'
import {
  cloneElement,
  isValidElement,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactElement,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { notify as toast } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  annotoriousToMediaNote,
  formatMediaFeedbackMessage,
  loadCardNotes,
  mediaNoteToAnnotorious,
  saveCardNotes,
  sendMediaFeedbackToChat,
  subscribeCardNotes,
} from './notesAdapter'
import type { MediaNote } from './types'

export type AnnotationTool = 'select' | 'rectangle' | 'polygon' | 'freehand'

export interface AnnotationLayerProps {
  /** Artifact call_id / card id that owns these annotations. */
  card: string
  /** Chat session id used by "Send feedback to agent" and RPC note scoping. */
  session?: string
  /** Optional artifact blob path for Tauri sidecar IPC fallback. */
  artifactPath?: string
  /** Optional video timestamp in ms (used by Lane B on paused video frames). */
  tMs?: number
  /** Optional image src when `children` is not provided. */
  src?: string
  /** Optional alt text when `src` is used. */
  alt?: string
  /** Optional `<img>` (or `<canvas>`) child wrapped by Annotorious. */
  children?: ReactElement<HTMLImageElement>
  /** Intrinsic media width in pixels (auto-detected from loaded `<img>` when omitted). */
  naturalWidth?: number
  /** Intrinsic media height in pixels (auto-detected from loaded `<img>` when omitted). */
  naturalHeight?: number
  /** Controlled notes list; when omitted, loads/saves through `notesAdapter`. */
  notes?: MediaNote[]
  /** Fired whenever notes are loaded or mutated. */
  onNotesChange?: (notes: MediaNote[]) => void
  /** Optional override for "Send feedback to agent". */
  onSendFeedback?: (message: string, notes: MediaNote[]) => void | Promise<void>
  /** Enable interactive drawing toolbar and popups (default `true`). */
  enabled?: boolean
  /** Disallow creating/editing annotations while still displaying existing notes. */
  readOnly?: boolean
  /** Compact layout for inline chat cards. */
  compact?: boolean
  /** Show the "Send feedback to agent" action button (default `true`). */
  showSendButton?: boolean
  /** Initial active drawing tool (default `'rectangle'` when enabled). */
  defaultTool?: AnnotationTool
  className?: string
  imageClassName?: string
}

function isAgentAnnotation(annotation: ImageAnnotation): boolean {
  if (annotation.target.creator?.id === 'agent') return true
  return annotation.bodies.some((b) => b.purpose === 'authoring' && b.value === 'agent')
}

/** Distinct visual styles for agent-authored pins (warm amber) vs user-authored pins (Egyptian blue accent). */
function annotationStyle(annotation: ImageAnnotation, state?: { selected?: boolean; hovered?: boolean }): DrawingStyle {
  const isAgent = isAgentAnnotation(annotation)
  const highlighted = Boolean(state?.selected || state?.hovered)
  if (isAgent) {
    return {
      stroke: '#d99a2b',
      strokeOpacity: 1,
      strokeWidth: highlighted ? 3 : 2.25,
      fill: '#d99a2b',
      fillOpacity: highlighted ? 0.24 : 0.14,
    }
  }
  return {
    stroke: '#1d5f82',
    strokeOpacity: 1,
    strokeWidth: highlighted ? 3 : 2,
    fill: '#1d5f82',
    fillOpacity: highlighted ? 0.22 : 0.12,
  }
}

function formatTimestamp(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000))
  const m = Math.floor(totalSec / 60)
  const s = totalSec % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

function generateId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `note-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
}

interface CommentPopupContentProps {
  popup: PopupProps<ImageAnnotation>
  readOnly?: boolean
  onDeleteAnnotation: (id: string) => void
  onClosePopup: () => void
}

function CommentPopupContent({
  popup,
  readOnly,
  onDeleteAnnotation,
  onClosePopup,
}: CommentPopupContentProps) {
  const { annotation, onCreateBody, onUpdateBody, onDeleteBody } = popup
  const isAgent = isAgentAnnotation(annotation)
  const existingComment = annotation.bodies.find((b) => b.purpose === 'commenting' || !b.purpose)
  const existingTags = annotation.bodies.filter((b) => b.purpose === 'tagging' && typeof b.value === 'string')

  const [text, setText] = useState(typeof existingComment?.value === 'string' ? existingComment.value : '')
  const [tagDraft, setTagDraft] = useState('')
  const [tags, setTags] = useState<string[]>(() =>
    existingTags.map((b) => String(b.value ?? '').trim()).filter(Boolean),
  )

  useEffect(() => {
    setText(typeof existingComment?.value === 'string' ? existingComment.value : '')
    setTags(existingTags.map((b) => String(b.value ?? '').trim()).filter(Boolean))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [annotation.id])

  const commitTag = (raw: string) => {
    const cleaned = raw.trim().replace(/^#/, '')
    if (!cleaned || tags.includes(cleaned)) {
      setTagDraft('')
      return
    }
    setTags((prev) => [...prev, cleaned])
    setTagDraft('')
  }

  const handleTagKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault()
      commitTag(tagDraft)
    } else if (e.key === 'Backspace' && !tagDraft && tags.length > 0) {
      setTags((prev) => prev.slice(0, -1))
    }
  }

  const handleSave = () => {
    const trimmed = text.trim()
    const pendingTag = tagDraft.trim().replace(/^#/, '')
    const finalTags = pendingTag && !tags.includes(pendingTag) ? [...tags, pendingTag] : tags

    if (existingComment) {
      if (existingComment.value !== trimmed) {
        onUpdateBody(existingComment, { purpose: 'commenting', value: trimmed })
      }
    } else if (trimmed) {
      onCreateBody({ purpose: 'commenting', value: trimmed })
    }

    const oldTagMap = new Map(existingTags.map((b) => [String(b.value).trim(), b]))
    for (const [val, body] of oldTagMap) {
      if (!finalTags.includes(val) && body.id) {
        onDeleteBody(body.id)
      }
    }
    for (const t of finalTags) {
      if (!oldTagMap.has(t)) {
        onCreateBody({ purpose: 'tagging', value: t })
      }
    }
    setTagDraft('')
    onClosePopup()
  }

  return (
    <div
      className="z-40 w-64 rounded-xl border border-border-default bg-elevated p-2.5 text-xs text-foreground shadow-lg"
      onClick={(e) => e.stopPropagation()}
      onPointerDown={(e) => e.stopPropagation()}
    >
      <div className="mb-1.5 flex items-center justify-between gap-2">
        <span
          className={cn(
            'inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium',
            isAgent
              ? 'border border-[var(--share-amber)]/40 bg-[var(--share-amber)]/15 text-[var(--share-amber)]'
              : 'bg-layer-2 text-fg-secondary',
          )}
        >
          {isAgent ? <Bot className="size-3" /> : <User className="size-3" />}
          {isAgent ? 'Agent note' : 'Your note'}
        </span>
        <button
          type="button"
          className="inline-flex size-5 items-center justify-center rounded text-fg-tertiary hover:bg-layer-2 hover:text-foreground"
          aria-label="Close note editor"
          onClick={onClosePopup}
        >
          <X className="size-3.5" />
        </button>
      </div>

      {readOnly || isAgent ? (
        <div className="space-y-1.5">
          <p className="m-0 whitespace-pre-wrap text-xs text-foreground">{text || '(no comment)'}</p>
          {tags.length > 0 && (
            <div className="flex flex-wrap gap-1">
              {tags.map((tag) => (
                <span
                  key={tag}
                  className="inline-flex items-center gap-0.5 rounded-md bg-layer-2 px-1.5 py-0.5 text-[10px] text-fg-secondary"
                >
                  #{tag}
                </span>
              ))}
            </div>
          )}
          {!readOnly && (
            <div className="flex justify-end pt-1">
              <button
                type="button"
                className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-danger hover:bg-danger-bg"
                onClick={() => onDeleteAnnotation(annotation.id)}
              >
                <Trash2 className="size-3" />
                Remove
              </button>
            </div>
          )}
        </div>
      ) : (
        <div className="space-y-2">
          <textarea
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
                e.preventDefault()
                handleSave()
              }
            }}
            rows={2}
            placeholder="Add feedback comment…"
            className="w-full resize-none rounded-lg border border-border-default bg-layer-1 px-2 py-1.5 text-xs text-foreground placeholder:text-fg-tertiary focus:border-fg-accent focus:outline-none"
          />

          <div className="space-y-1">
            <div className="flex flex-wrap items-center gap-1">
              {tags.map((tag) => (
                <span
                  key={tag}
                  className="inline-flex items-center gap-0.5 rounded-md bg-layer-2 px-1.5 py-0.5 text-[10px] text-fg-secondary"
                >
                  #{tag}
                  <button
                    type="button"
                    className="ml-0.5 hover:text-foreground"
                    aria-label={`Remove tag ${tag}`}
                    onClick={() => setTags((prev) => prev.filter((t) => t !== tag))}
                  >
                    <X className="size-2.5" />
                  </button>
                </span>
              ))}
            </div>
            <div className="flex items-center gap-1 rounded-lg border border-border-subtle bg-layer-1 px-2 py-1">
              <Tag className="size-3 shrink-0 text-fg-tertiary" />
              <input
                type="text"
                value={tagDraft}
                onChange={(e) => setTagDraft(e.target.value)}
                onKeyDown={handleTagKeyDown}
                onBlur={() => {
                  if (tagDraft.trim()) commitTag(tagDraft)
                }}
                placeholder="Add tag + Enter"
                className="min-w-0 flex-1 bg-transparent text-[11px] text-foreground placeholder:text-fg-tertiary focus:outline-none"
              />
            </div>
          </div>

          <div className="flex items-center justify-between gap-2 pt-0.5">
            <button
              type="button"
              className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] text-danger hover:bg-danger-bg"
              onClick={() => onDeleteAnnotation(annotation.id)}
            >
              <Trash2 className="size-3" />
              Delete
            </button>
            <button
              type="button"
              className="rounded-md bg-fg-accent px-2.5 py-1 text-[11px] font-medium text-fg-inverse hover:opacity-90"
              onClick={handleSave}
            >
              Save
            </button>
          </div>
        </div>
      )}
    </div>
  )
}

interface InnerProps extends AnnotationLayerProps {
  dims: { width: number; height: number }
  onDimsDetected: (w: number, h: number) => void
}

function AnnotationLayerInner({
  card,
  session,
  artifactPath,
  tMs,
  src,
  alt,
  children,
  dims,
  onDimsDetected,
  notes: controlledNotes,
  onNotesChange,
  onSendFeedback,
  enabled = true,
  readOnly = false,
  compact = false,
  showSendButton = true,
  defaultTool = 'rectangle',
  className,
  imageClassName,
}: InnerProps) {
  const anno = useAnnotator<AnnotoriousImageAnnotator>()
  const [tool, setTool] = useState<AnnotationTool>(enabled && !readOnly ? defaultTool : 'select')
  const [localNotes, setLocalNotes] = useState<MediaNote[]>(controlledNotes ?? [])
  const [sending, setSending] = useState(false)
  const [freehandPoints, setFreehandPoints] = useState<[number, number][] | null>(null)

  const stageRef = useRef<HTMLDivElement>(null)
  const syncingFromExternal = useRef(false)
  const lastEmittedSigRef = useRef<string>('')
  const lastHydratedDimsRef = useRef<{ width: number; height: number }>({ width: 0, height: 0 })
  const notesRef = useRef<MediaNote[]>(controlledNotes ?? [])
  const dimsRef = useRef(dims)
  dimsRef.current = dims

  const notes = controlledNotes ?? localNotes
  notesRef.current = notes

  const updateNotes = useCallback(
    (next: MediaNote[], persist: boolean, fromAnnotorious = false) => {
      if (fromAnnotorious) {
        lastEmittedSigRef.current = JSON.stringify(next)
      }
      if (!controlledNotes) setLocalNotes(next)
      notesRef.current = next
      onNotesChange?.(next)
      if (persist) {
        void saveCardNotes(card, next, { session, artifactPath })
      }
    },
    [card, session, artifactPath, controlledNotes, onNotesChange],
  )

  // Load persisted notes on mount / card change and subscribe to live `media:notes@1` updates (uncontrolled mode).
  useEffect(() => {
    if (controlledNotes) return
    let live = true
    void loadCardNotes(card, { session, artifactPath }).then((loaded) => {
      if (!live) return
      lastEmittedSigRef.current = ''
      setLocalNotes(loaded)
      notesRef.current = loaded
      onNotesChange?.(loaded)
    })
    const off = subscribeCardNotes(card, (updated) => {
      if (!live) return
      lastEmittedSigRef.current = ''
      setLocalNotes(updated)
      notesRef.current = updated
      onNotesChange?.(updated)
    })
    return () => {
      live = false
      off()
    }
  }, [card, session, artifactPath, controlledNotes, onNotesChange])

  // Hydrate Annotorious canvas whenever external notes or intrinsic media dimensions update.
  useEffect(() => {
    if (!anno || dims.width <= 0 || dims.height <= 0) return
    const sig = JSON.stringify(notes)
    const dimsChanged =
      lastHydratedDimsRef.current.width !== dims.width ||
      lastHydratedDimsRef.current.height !== dims.height
    if (!dimsChanged && sig === lastEmittedSigRef.current) return
    lastHydratedDimsRef.current = { width: dims.width, height: dims.height }
    syncingFromExternal.current = true
    try {
      const hydrated: ImageAnnotation[] = []
      for (const note of notes) {
        const a = mediaNoteToAnnotorious(note, dims.width, dims.height)
        if (a) hydrated.push(a)
      }
      anno.setAnnotations(hydrated, true)
    } finally {
      syncingFromExternal.current = false
    }
  }, [anno, notes, dims.width, dims.height])

  // Sync Annotorious user mutations -> normalized MediaNote[] -> IPC adapter.
  useEffect(() => {
    if (!anno) return

    const syncAll = () => {
      if (syncingFromExternal.current) return
      const { width, height } = dimsRef.current
      if (width <= 0 || height <= 0) return
      const prevById = new Map(notesRef.current.map((n) => [n.id, n]))
      const all = anno.getAnnotations()
      const next: MediaNote[] = all.map((a) => {
        const prev = prevById.get(a.id)
        return annotoriousToMediaNote(a, {
          card,
          naturalWidth: width,
          naturalHeight: height,
          tMs: prev?.t_ms ?? tMs,
          author: prev?.author,
          created: prev?.created,
        })
      })
      updateNotes(next, true, true)
    }

    anno.on('createAnnotation', syncAll)
    anno.on('updateAnnotation', syncAll)
    anno.on('deleteAnnotation', syncAll)
    return () => {
      anno.off('createAnnotation', syncAll)
      anno.off('updateAnnotation', syncAll)
      anno.off('deleteAnnotation', syncAll)
    }
  }, [anno, card, tMs, updateNotes])

  // Freehand pointer-drag drawing overlay (converts to simplified Polygon annotation inside Annotorious).
  const toNaturalPoint = (e: ReactPointerEvent<SVGSVGElement>): [number, number] | null => {
    const svg = e.currentTarget
    const rect = svg.getBoundingClientRect()
    if (rect.width <= 0 || rect.height <= 0 || dims.width <= 0 || dims.height <= 0) return null
    const nx = Math.min(rect.width, Math.max(0, e.clientX - rect.left)) / rect.width
    const ny = Math.min(rect.height, Math.max(0, e.clientY - rect.top)) / rect.height
    return [nx * dims.width, ny * dims.height]
  }

  const onFreehandDown = (e: ReactPointerEvent<SVGSVGElement>) => {
    if (e.button !== 0 && e.pointerType === 'mouse') return
    const pt = toNaturalPoint(e)
    if (!pt) return
    e.stopPropagation()
    e.currentTarget.setPointerCapture?.(e.pointerId)
    setFreehandPoints([pt])
  }

  const onFreehandMove = (e: ReactPointerEvent<SVGSVGElement>) => {
    if (!freehandPoints) return
    const pt = toNaturalPoint(e)
    if (!pt) return
    const last = freehandPoints[freehandPoints.length - 1]
    if (last && Math.hypot(pt[0] - last[0], pt[1] - last[1]) < 3) return
    setFreehandPoints((prev) => (prev ? [...prev, pt] : [pt]))
  }

  const finishFreehand = () => {
    if (!freehandPoints) return
    const stroke = freehandPoints
    setFreehandPoints(null)
    if (!anno || stroke.length < 3) return
    const simplified = simplifyPoints(stroke, Math.max(1.5, Math.min(dims.width, dims.height) * 0.004))
    if (simplified.length < 3) return

    const id = generateId()
    const polyShape: Polygon = {
      type: ShapeType.POLYGON,
      geometry: {
        points: simplified,
        bounds: boundsFromPoints(simplified),
      },
    }
    const created: ImageAnnotation = {
      id,
      bodies: [{ id: `${id}:author`, annotation: id, purpose: 'authoring', value: 'user' }],
      target: {
        annotation: id,
        selector: polyShape,
        creator: { id: 'user', name: 'You' },
        created: new Date(),
      },
    }
    anno.addAnnotation(created)
    anno.setSelected(id)
    // Manually persist because `addAnnotation` is programmatic and does not always emit `createAnnotation`.
    const note = annotoriousToMediaNote(created, {
      card,
      naturalWidth: dims.width,
      naturalHeight: dims.height,
      tMs,
      author: 'user',
    })
    updateNotes([...notesRef.current.filter((n) => n.id !== id), note], true, true)
  }

  const handleDeleteNote = (id: string) => {
    if (anno) {
      anno.removeAnnotation(id)
      anno.cancelSelected()
    }
    const next = notesRef.current.filter((n) => n.id !== id)
    updateNotes(next, true, true)
  }

  const handleSendFeedback = async () => {
    if (notes.length === 0 || sending) return
    setSending(true)
    try {
      const msg = formatMediaFeedbackMessage(card, notes)
      if (onSendFeedback) {
        await onSendFeedback(msg, notes)
      } else if (session) {
        await sendMediaFeedbackToChat(session, card, notes)
      } else {
        throw new Error('No active chat session for feedback')
      }
      toast.success(`Sent ${notes.length} note${notes.length === 1 ? '' : 's'} to agent`)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'Could not send feedback')
    } finally {
      setSending(false)
    }
  }

  const mediaElement = useMemo((): ReactElement<HTMLImageElement> => {
    if (children && isValidElement(children)) {
      const origOnLoad = (children.props as { onLoad?: (e: unknown) => void }).onLoad
      return cloneElement(children as unknown as ReactElement<Record<string, unknown>>, {
        onLoad: (e: React.SyntheticEvent<HTMLImageElement>) => {
          origOnLoad?.(e)
          const el = e.currentTarget
          const w = el.naturalWidth || el.width || el.clientWidth
          const h = el.naturalHeight || el.height || el.clientHeight
          if (w > 0 && h > 0) onDimsDetected(w, h)
        },
      }) as unknown as ReactElement<HTMLImageElement>
    }
    return (
      <img
        src={src ?? ''}
        alt={alt ?? ''}
        draggable={false}
        onLoad={(e) => {
          const el = e.currentTarget
          if (el.naturalWidth > 0 && el.naturalHeight > 0) {
            onDimsDetected(el.naturalWidth, el.naturalHeight)
          }
        }}
        className={cn('block max-w-full select-none rounded-lg object-contain', imageClassName)}
      />
    )
  }, [children, src, alt, imageClassName, onDimsDetected])

  const drawingEnabled = enabled && !readOnly && (tool === 'rectangle' || tool === 'polygon')
  const freehandActive = enabled && !readOnly && tool === 'freehand'

  const toolButtons: Array<{ id: AnnotationTool; label: string; icon: typeof Square }> = [
    { id: 'select', label: 'Select / inspect', icon: MousePointer2 },
    { id: 'rectangle', label: 'Rectangle', icon: Square },
    { id: 'polygon', label: 'Polygon', icon: Pentagon },
    { id: 'freehand', label: 'Freehand', icon: Pencil },
  ]

  const agentCount = notes.filter((n) => n.author === 'agent').length

  return (
    <div className={cn('flex flex-col gap-1.5', className)} data-annotation-layer={card}>
      {/* Compact drawing toolbar */}
      {enabled && (
        <div
          className={cn(
            'flex flex-wrap items-center justify-between gap-1.5 rounded-lg border border-border-subtle bg-layer-1/90 px-2 py-1 text-xs',
            compact && 'py-0.5',
          )}
          onClick={(e) => e.stopPropagation()}
        >
          {!readOnly ? (
            <div className="flex items-center gap-0.5" role="toolbar" aria-label="Annotation tools">
              {toolButtons.map(({ id, label, icon: Icon }) => (
                <button
                  key={id}
                  type="button"
                  title={label}
                  aria-label={label}
                  aria-pressed={tool === id}
                  onClick={() => setTool(id)}
                  className={cn(
                    'inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] transition-colors',
                    tool === id
                      ? 'bg-fg-accent text-fg-inverse'
                      : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  <Icon className="size-3.5" />
                  {!compact && <span className="hidden sm:inline">{label.split(' ')[0]}</span>}
                </button>
              ))}
            </div>
          ) : (
            <span className="text-[11px] text-fg-secondary">Annotations</span>
          )}

          <div className="flex items-center gap-1.5">
            <span className="text-[11px] text-fg-tertiary tabular-nums">
              {notes.length} {notes.length === 1 ? 'note' : 'notes'}
              {agentCount > 0 && (
                <span className="ml-1 text-[var(--share-amber)]">({agentCount} agent)</span>
              )}
            </span>

            {showSendButton && (session || onSendFeedback) && (
              <button
                type="button"
                disabled={notes.length === 0 || sending}
                onClick={() => void handleSendFeedback()}
                className="inline-flex h-6 items-center gap-1 rounded-md bg-fg-accent px-2 text-[11px] font-medium text-fg-inverse transition-opacity hover:opacity-90 disabled:pointer-events-none disabled:opacity-40"
              >
                <Send className="size-3" />
                <span>{sending ? 'Sending…' : 'Send feedback to agent'}</span>
              </button>
            )}
          </div>
        </div>
      )}

      {/* Annotated media stage */}
      <div
        ref={stageRef}
        className="relative inline-flex max-w-full items-center justify-center overflow-hidden rounded-lg"
        onClick={(e) => e.stopPropagation()}
      >
        <ImageAnnotator
          drawingEnabled={drawingEnabled}
          tool={tool === 'polygon' ? 'polygon' : 'rectangle'}
          style={annotationStyle}
          theme="auto"
          containerClassName="relative inline-block max-w-full"
        >
          {mediaElement}
        </ImageAnnotator>

        <ImageAnnotationPopup
          popup={(popupProps) => (
            <CommentPopupContent
              popup={popupProps}
              readOnly={readOnly}
              onDeleteAnnotation={handleDeleteNote}
              onClosePopup={() => anno?.cancelSelected()}
            />
          )}
        />

        {/* Drag-to-draw freehand SVG capture layer */}
        {freehandActive && dims.width > 0 && dims.height > 0 && (
          <svg
            viewBox={`0 0 ${dims.width} ${dims.height}`}
            preserveAspectRatio="none"
            className="absolute inset-0 z-20 size-full cursor-crosshair touch-none"
            {...noSidebarSwipe}
            onPointerDown={onFreehandDown}
            onPointerMove={onFreehandMove}
            onPointerUp={finishFreehand}
            onPointerCancel={finishFreehand}
          >
            {freehandPoints && freehandPoints.length > 1 && (
              <polyline
                points={freehandPoints.map(([x, y]) => `${x},${y}`).join(' ')}
                fill="rgba(29, 95, 130, 0.14)"
                stroke="var(--fg-accent)"
                strokeWidth={Math.max(2, Math.min(dims.width, dims.height) * 0.004)}
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            )}
          </svg>
        )}
      </div>

      {/* Compact notes list strip */}
      {notes.length > 0 && (
        <div
          className="flex max-h-28 flex-col gap-1 overflow-y-auto rounded-lg border border-border-subtle bg-layer-1/60 p-1.5 text-[11px]"
          onClick={(e) => e.stopPropagation()}
        >
          {notes.map((note) => {
            const isAgent = note.author === 'agent'
            return (
              <div
                key={note.id}
                role="button"
                tabIndex={0}
                onClick={() => anno?.setSelected(note.id)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    anno?.setSelected(note.id)
                  }
                }}
                className={cn(
                  'group flex items-start gap-1.5 rounded-md border px-2 py-1 text-left transition-colors',
                  isAgent
                    ? 'border-[var(--share-amber)]/35 bg-[var(--share-amber)]/10 hover:bg-[var(--share-amber)]/15'
                    : 'border-border-subtle bg-elevated/80 hover:bg-layer-2/60',
                )}
              >
                <span
                  className={cn(
                    'mt-0.5 inline-flex shrink-0 items-center gap-0.5 rounded px-1 py-0.5 text-[9px] font-medium uppercase tracking-wide',
                    isAgent
                      ? 'bg-[var(--share-amber)]/20 text-[var(--share-amber)]'
                      : 'bg-fg-accent/15 text-fg-accent',
                  )}
                >
                  {isAgent ? <Bot className="size-2.5" /> : <User className="size-2.5" />}
                  {isAgent ? 'Agent' : 'You'}
                </span>
                <div className="min-w-0 flex-1">
                  <div className="truncate text-foreground">{note.body.text || '(region selected)'}</div>
                  <div className="mt-0.5 flex flex-wrap items-center gap-1 text-[10px] text-fg-tertiary">
                    {typeof note.t_ms === 'number' && (
                      <span className="rounded bg-layer-2 px-1 font-mono tabular-nums">
                        {formatTimestamp(note.t_ms)}
                      </span>
                    )}
                    {note.body.tags?.map((tag) => (
                      <span key={tag} className="rounded bg-layer-2 px-1 text-fg-secondary">
                        #{tag}
                      </span>
                    ))}
                  </div>
                </div>
                {!readOnly && (
                  <button
                    type="button"
                    aria-label="Delete note"
                    onClick={(e) => {
                      e.stopPropagation()
                      handleDeleteNote(note.id)
                    }}
                    className="shrink-0 rounded p-0.5 text-fg-tertiary opacity-0 transition-opacity hover:bg-danger-bg hover:text-danger group-hover:opacity-100 focus-visible:opacity-100"
                  >
                    <Trash2 className="size-3" />
                  </button>
                )}
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}

/**
 * Shared annotation layer using `@annotorious/react` with rectangle, polygon, and freehand tools,
 * comment + tag editor popup, distinct agent-authored note styling, W3C normalized persistence,
 * and "Send feedback to agent" chat posting. Exported for both Lane C (images) and Lane B (paused video frames).
 */
export function AnnotationLayer(props: AnnotationLayerProps) {
  const [detectedDims, setDetectedDims] = useState<{ width: number; height: number }>({
    width: props.naturalWidth ?? 0,
    height: props.naturalHeight ?? 0,
  })

  useEffect(() => {
    if (props.naturalWidth && props.naturalHeight) {
      setDetectedDims({ width: props.naturalWidth, height: props.naturalHeight })
    }
  }, [props.naturalWidth, props.naturalHeight])

  const onDimsDetected = useCallback((width: number, height: number) => {
    setDetectedDims((prev) => (prev.width === width && prev.height === height ? prev : { width, height }))
  }, [])

  const dims =
    props.naturalWidth && props.naturalHeight
      ? { width: props.naturalWidth, height: props.naturalHeight }
      : detectedDims

  return (
    <Annotorious>
      <AnnotationLayerInner {...props} dims={dims} onDimsDetected={onDimsDetected} />
    </Annotorious>
  )
}

export default AnnotationLayer
