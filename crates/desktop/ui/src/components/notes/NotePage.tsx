import { keepLibraryOrigin } from '@/components/library/origin'
import { useQuerySupport } from '@/rpc/capabilities'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { getRouteApi, useNavigate } from '@tanstack/react-router'
import {
  AlertCircle,
  AppWindow,
  BookOpen,
  Check,
  Clock,
  CloudOff,
  FileText,
  History as HistoryIcon,
  Loader2,
  MessageSquare,
  MessageSquarePlus,
  Pencil,
  PenLine,
  RotateCcw,
  TableOfContents,
  Trash2,
} from 'lucide-react'
import { type ComponentProps, type KeyboardEvent, type MouseEvent, type ReactNode, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { type Components, Streamdown } from 'streamdown'
import { openLink } from '@/lib/open-link'
import { notify as toast } from '@/lib/notify'
import { BoardReader } from '@/components/board/BoardReader'
import { NoteKernelPill } from '@/components/cells/NoteKernelPill'
import { CitationLink, CitationsProvider, useOpenCite } from '@/components/chat/Citations'
import { prefillDraft } from '@/components/chat/Composer'
import { markdownComponents, plugins, rehypePlugins, shikiTheme } from '@/components/chat/MessageAssistant'
import { FenceContext } from '@/components/chat/surface/FenceContext'
import { Action, DocumentPage, ownedByMeeting, useNotebookBack } from '@/components/editor/DocumentPage'
import { isAttachmentPath } from '@/components/editor/noteImages'
import { type LiveDocument, useDocument } from '@/components/editor/useDocument'
import { UndoAgentAction } from '@/components/knowledge/Document'
import { ChatPicker } from '@/components/notes/ChatPicker'
import { ExportMenu } from '@/components/notes/ExportMenu'
import { MoveNote } from '@/components/notes/MoveNote'
import { NoteChat } from '@/components/notes/NoteChat'
import { WideLayoutAction, useWidePreference } from '@/components/notes/WideLayout'
import {
  NoteOutline,
  OUTLINE_MIN_HEADINGS,
  useNoteHeadings,
  useNoteStats,
  useOutlinePreference,
  useOutlineWide,
} from '@/components/notes/NoteOutline'
import {
  formatRelativeEdited,
  formatStatsCompact,
  formatStatsFull,
} from '@/components/notes/NoteStats'
import { titleAfter } from '@/components/notes/title'
import { useNotes } from '@/components/notes/useNotes'
import { ago } from '@/components/sidebar/AgentTree'
import { useSetTileTitle, useTileClose } from '@/components/tiles/tile-context'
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
import { Button } from '@/components/ui/button'
import { DictationButton } from '@/components/ui/dictation'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Skeleton } from '@/components/ui/skeleton'
import { type AttachRef, subtitle } from '@/lib/attach'
import { isApple, label as chordLabel, matches as matchesChord } from '@/lib/chord'
import { parseTheuthHref } from '@/lib/citations'
import type { DocStatus, EngineProvider, SaveState } from '@/lib/doc/provider'
import { fmtBytes, pin, resolveFile, unpin } from '@/lib/files'
import { usePointerCoarse } from '@/lib/mobile'
import { EMPTY, useNoteChat } from '@/lib/note-chat'
import { canPopout, closePopout, isSoloPopout, openPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { fullAt } from '@/lib/time'
import { useEngines } from '@/link/engines'
import type { SnapshotInfo } from '@/rpc/bindings/method.document.output'
import { on } from '@/store/sessions'
import { cn } from '@/lib/utils'

const route = getRouteApi('/notes_/$id')

/** `/notes/$id` (59 §7.3): the note in BlockNote, its title inline in the bar, the chat panel below. `?nb` (144 §4): the notebook to go back to. */
export function NotePage() {
  const { id } = route.useParams()
  const { new: isNew, nb } = route.useSearch()
  return <NoteView key={id} id={id} isNew={isNew === true} nb={nb} />
}

/**
 * The note's title as the provider knows it (59 §7.3): `meta` lands with `doc_open`; a rename — this page's, the
 * list row's, another device's — arrives as `DocumentChanged` on the bus, not on the document stream, so the page
 * follows that too. The local rename result sets it first so the bar never flickers back.
 */
function useTitle(provider: EngineProvider | null): [string, (t: string) => void] {
  const [title, setTitle] = useState(provider?.meta?.title ?? '')
  useEffect(() => {
    if (!provider) return
    setTitle(provider.meta?.title ?? '')
    const offStatus = provider.onStatus(() => setTitle(provider.meta?.title ?? ''))
    const offChanged = on("document.changed@1", 'DocumentChanged', (e) => {
      const t = titleAfter(provider, e)
      if (t !== null) setTitle(t)
    })
    return () => {
      offStatus()
      offChanged()
    }
  }, [provider])
  return [
    title,
    (t) => {
      if (provider?.meta) provider.meta.title = t
      setTitle(t)
    },
  ]
}

/**
 * 157 D5: the title as the provider knows it, with its rename (`doc_rename`; the local result sets it first so the
 * bar never flickers back). The note page's bar and the notebook pane's header share it.
 */
export function useNoteTitle(id: string, provider: EngineProvider | null): [string, (t: string) => void] {
  const api = useApi()
  const [title, setTitle] = useTitle(provider)
  const rename = useMutation({
    mutationFn: (t: string) => api.doc_rename(id, t),
    onSuccess: (_, t) => setTitle(t),
    onError: (e) => toast.error(e.message),
  })
  return [title, (t) => t !== title && rename.mutate(t)]
}

/**
 * 157 D5: what fills a note's body — the one rule for the note page and the notebook pane. `deleted`: the provider
 * reports `closed · deleted` (the live document gets a plain error). 71 §2.2: a board opens in its own read mode and
 * `editing` toggles to BlockNote (a board is still a note); until `meta` lands with `doc_open` the kind is unknown,
 * so `fallback` is an empty box rather than an editor that flips. Render `fallback ?? <Live {...live} />`.
 */
export function useNoteBody(live: LiveDocument, editing: boolean): { deleted: boolean; board: boolean; live: LiveDocument; fallback: ReactNode | undefined } {
  const deleted = live.status.kind === 'closed' && live.status.reason === 'deleted'
  const kind = live.provider?.meta?.kind
  const board = kind === 'board' && !deleted
  const fallback =
    board && !editing && live.provider ? <BoardReader provider={live.provider} /> : live.provider && !kind && live.status.kind === 'connecting' ? <div /> : undefined
  return { deleted, board, live: deleted ? { ...live, error: new Error('This note was deleted.') } : live, fallback }
}

/**
 * One note, whole: title, action bar, editor, chat. The route's page, and (156 D1) the meeting page's right pane
 * (`embedded`: no band, no back link, no window title) and the popped meeting note. With `meeting` the note is that
 * meeting's (`manifest.note`): Delete is hidden — the meeting's own Delete owns it — "Open in new window" opens the
 * meeting-note pop-out, and (D2) its chat is the meeting's own session: embedded, "Ask theuth…" prefills the
 * `LiveSession` composer beside the note and focuses it; popped, the chat panel is pinned to that session.
 */
export function NoteView({
  id,
  isNew = false,
  nb,
  embedded = false,
  meeting,
  hidePopout = false,
  onNewConsumed,
  onDeleted,
  onTitleChange,
}: {
  id: string
  isNew?: boolean
  nb?: string
  embedded?: boolean
  meeting?: string
  /** The host draws Open in new window itself (the note tile's header). */
  hidePopout?: boolean
  /** Called once `isNew` has selected the title in embedded mode instead of navigating the outer router. */
  onNewConsumed?: () => void
  /** Called after deleting the note in embedded mode instead of navigating the outer router to `/notes`. */
  onDeleted?: () => void
  /** Called whenever the note's live title changes (e.g. to keep the enclosing tile's tab title in sync). */
  onTitleChange?: (title: string) => void
}) {
  const canQuery1 = useQuerySupport(["meeting_get"])
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const closeTile = useTileClose()
  const setTileTitle = useSetTileTitle()
  const target = useMemo(() => ({ doc: id }), [id])
  const live = useDocument(target)
  const [title, rename] = useNoteTitle(id, live.provider)
  const chat = useNoteChat((s) => s.notes[id] ?? EMPTY)
  const setChat = useNoteChat((s) => s.set)
  const [attaching, setAttaching] = useState(false)
  const [snapshots, setSnapshots] = useState(false)
  const titleInput = useRef<HTMLInputElement>(null)
  const onNewConsumedRef = useRef(onNewConsumed)
  onNewConsumedRef.current = onNewConsumed
  // 66 §3.1: the note as a reference — the live title, the list row's facts for `meta` when the list has it.
  const summary = useNotes().data?.find((n) => n.id === id)
  const doc: AttachRef = { kind: 'note', id, title: title || 'Untitled', meta: summary ? subtitle({ kind: 'note', doc: summary }) : '' }
  // 156 D2: the meeting's session, from the cache the meeting page already holds (no fetch of its own while embedded).
  const manifest = useQuery({ queryKey: queryKeys.meeting(meeting ?? ''), queryFn: () => api.meeting_get(meeting ?? ''), enabled: canQuery1 && (meeting !== undefined) })
  const meetingSession = meeting !== undefined ? (manifest.data?.session ?? null) : null
  useEffect(() => {
    if (!embedded) document.title = title
  }, [title, embedded])
  useEffect(() => {
    if (!title) return
    onTitleChange?.(title)
    setTileTitle?.(title)
  }, [title, onTitleChange, setTileTitle])
  // Popped meeting note: the panel talks in the meeting's session, never a note-chat session of its own.
  useEffect(() => {
    if (meetingSession && !embedded && chat.session !== meetingSession) setChat(id, { session: meetingSession })
  }, [meetingSession, embedded, chat.session, id, setChat])
  // A just-created note (`?new`, from New note): the title is selected for typing over once the document is live
  // (`meta`, and so the title, lands with `doc_open` just before); the flag is dropped from the URL, `?nb` stays.
  const ready = live.status.kind === 'live'
  useEffect(() => {
    if (!isNew || !ready) return
    titleInput.current?.select()
    if (embedded) {
      onNewConsumedRef.current?.()
    } else {
      void navigate({ to: '/notes/$id', params: { id }, search: (prev) => ({ ...keepLibraryOrigin(prev), ...(nb ? { nb } : {}) }), replace: true })
    }
  }, [isNew, ready, id, nb, embedded, navigate])
  // 144 §4: back to the notebook this note was opened from (or belongs to) at every width.
  const wayBack = useNotebookBack('note', id, nb)

  const [editing, setEditing] = useState(false)
  const body = useNoteBody(live, editing)
  const { deleted, board } = body
  const del = useMutation({
    mutationFn: () => api.doc_delete(id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.notes })
      toast(`Deleted ${title || 'the note'}`)
      if (isSoloPopout()) closePopout()
      else if (onDeleted) onDeleted()
      else if (embedded) closeTile?.()
      else void navigate({ to: '/notes' })
    },
    onError: (e) => toast.error(e.message),
  })
  // 59 §9.3: the slash item "Ask theuth…" opens the floating composer with the block named in its draft.
  const ask = (block?: string) => {
    if (embedded) {
      // 156 D2: the meeting chat is beside the note — its composer renders the draft store, so the text lands at once.
      if (meetingSession && block) prefillDraft(meetingSession, `about block ${block}: `)
      window.dispatchEvent(new Event('theuth:focus-composer'))
      return
    }
    if (block) {
      prefillDraft(meetingSession ?? chat.session, `about block ${block}: `, [], true)
    }
    setChat(id, { open: true })
    window.dispatchEvent(new CustomEvent('theuth:note-ask', { detail: { note: id } }))
  }
  // Popped (`lib/popout.ts`): no second "new window"; the document is the one the main window edits, so both editors
  // follow each other through the document actor like two devices. The chat panel is there too (143 D8).
  const popped = isSoloPopout()
  const kind = live.provider?.meta?.kind
  const coarse = usePointerCoarse()
  const outlineWide = useOutlineWide()
  const [outlineOpen, setOutlineOpen] = useOutlinePreference()
  const [widePref, setWide] = useWidePreference()
  const toggleWide = useCallback(() => setWide((prev) => !prev), [setWide])
  const docProvider = deleted || board ? null : live.provider
  const canShowOutline = !deleted && !board && !coarse && !embedded && outlineWide
  const headings = useNoteHeadings(canShowOutline ? docProvider : null)
  const hasEnoughHeadings = headings.length >= OUTLINE_MIN_HEADINGS
  // Wide is a desktop sheet: not on touch devices or the meeting pane's embedded note, where its toggle is not offered either.
  const wide = widePref && !deleted && !board && !coarse && !embedded
  const showOutlineRail = canShowOutline && outlineOpen && hasEnoughHeadings
  const stats = useNoteStats(showOutlineRail ? docProvider : null)
  const outlineShortcut = chordLabel(isApple() ? 'Super+Shift+O' : 'Control+Shift+O')

  // Mod+Shift+O toggles the persisted outline rail preference on desktop/non-touch layouts.
  useEffect(() => {
    if (deleted || board || coarse || embedded) return
    const chord = isApple() ? 'Super+Shift+O' : 'Control+Shift+O'
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.defaultPrevented) return
      if (!matchesChord(chord, e)) return
      e.preventDefault()
      setOutlineOpen((prev) => !prev)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [deleted, board, coarse, embedded, setOutlineOpen])

  const outlineButtonLabel = hasEnoughHeadings
    ? outlineOpen
      ? `Hide outline (${outlineShortcut})`
      : `Show outline (${outlineShortcut})`
    : `Outline (${outlineShortcut}) — add 2+ headings`

  return (
    <DocumentPage
      docId={id}
      backTo="/notes"
      backLabel="Back to notes"
      back={wayBack.back}
      embedded={embedded}
      title={
        // Embedded in a narrow pane the title keeps at least 180 px and the actions wrap under it (`Frame`).
        <span className={cn('flex min-w-0 flex-1 items-center gap-1.5', embedded && 'min-w-[180px]')}>
          <TitleInput
            ref={titleInput}
            value={title}
            disabled={!live.provider || deleted}
            onCommit={rename}
          />
          {!deleted && <DictationButton field={titleInput} />}
          {wayBack.chip}
          {!deleted && <NoteKernelPill doc={id} />}
          {!deleted && live.provider && (
            <SaveStatus
              provider={live.provider}
              status={body.live.status}
              fallbackUpdatedMs={summary?.updated_ms}
            />
          )}
          {!deleted && !board && !showOutlineRail && docProvider && <NoteStatsBadge provider={docProvider} />}
        </span>
      }
      actions={
        <>
          {board && <span className="mr-1 rounded border px-1.5 py-0.5 font-mono text-[10px] tracking-[0.08em] text-fg-tertiary uppercase">board</span>}
          {board && <Action label={editing ? 'Read' : 'Edit'} icon={editing ? BookOpen : PenLine} onClick={() => setEditing((e) => !e)} pressed={editing} />}
          {canShowOutline && (
            <Action
              label={outlineButtonLabel}
              icon={TableOfContents}
              onClick={() => setOutlineOpen((prev) => !prev)}
              pressed={hasEnoughHeadings ? outlineOpen : false}
              disabled={!hasEnoughHeadings}
            />
          )}
          {canShowOutline && <WideLayoutAction wide={widePref} onToggle={toggleWide} />}
          <Action label="Rename" icon={Pencil} onClick={() => titleInput.current?.select()} disabled={deleted} />
          {live.provider && !deleted && <MoveNote provider={live.provider} />}
          <Action label="Attach to chat…" icon={MessageSquarePlus} onClick={() => setAttaching(true)} disabled={deleted} />
          <Action label="Version history…" icon={HistoryIcon} onClick={() => setSnapshots(true)} disabled={deleted} />
          <ExportMenu id={id} title={title} disabled={deleted || !live.provider} />
          <UndoAgentAction provider={live.provider} />
          {!popped && !hidePopout && canPopout() && (
            <Action
              label="Open in new window"
              icon={AppWindow}
              onClick={() => void openPopout(meeting !== undefined ? { kind: 'meeting-note', meeting } : { kind: 'note', doc: id })}
              disabled={deleted}
            />
          )}
          {!ownedByMeeting(kind, meeting) && <Action label="Delete" icon={Trash2} onClick={() => del.mutate()} disabled={del.isPending || deleted} />}
          {!embedded && <Action label="Chat" icon={MessageSquare} onClick={() => setChat(id, { open: !chat.open })} pressed={chat.open} />}
        </>
      }
      live={body.live}
      fallback={body.fallback}
      onAsk={ask}
      wide={wide}
      rail={
        showOutlineRail ? (
          <NoteOutline docId={id} headings={headings} stats={stats} onClose={() => setOutlineOpen(false)} />
        ) : null
      }
      railClassName="w-[236px] bg-layer-1/35"
      overlay={!deleted && !embedded ? <NoteChat note={id} doc={doc} pinnedSession={meetingSession} /> : null}
    >
      <ChatPicker open={attaching} onOpenChange={setAttaching} item={doc} />
      <Snapshots id={id} open={snapshots} onOpenChange={setSnapshots} />
    </DocumentPage>
  )
}

function NoteStatsBadge({ provider }: { provider: EngineProvider }) {
  const stats = useNoteStats(provider)
  if (stats.words <= 0) return null
  return (
    <span
      className="hidden shrink-0 items-center text-[11px] whitespace-nowrap text-fg-tertiary tabular-nums lg:inline-flex"
      title={formatStatsFull(stats)}
    >
      <span aria-hidden className="mr-1.5 text-border-strong">·</span>
      {formatStatsCompact(stats)}
    </span>
  )
}

const IDLE_SAVE: SaveState = Object.freeze({ pending: 0, lastSavedAt: null, error: null })
const noopUnsub = () => () => {}
const JUST_SAVED_MS = 2500

/**
 * Quiet save-status indicator for the note header:
 * - "Saving…" while `doc_update` is in flight
 * - "Saved" briefly after a save settles, fading quietly to relative "Edited 2m ago"
 * - "Offline — changes kept locally" when offline
 * - Error state with one-click Retry when an update fails
 * Sized with stable inline geometry (`whitespace-nowrap tabular-nums`) so state transitions cause no layout shift.
 */
export function SaveStatus({
  provider,
  status,
  fallbackUpdatedMs,
}: {
  provider: EngineProvider
  status: DocStatus
  fallbackUpdatedMs?: number
}) {
  const canSub = typeof provider.onSaveState === 'function'
  const getSaveSnapshot = () => (canSub ? provider.saveState : IDLE_SAVE)
  const save = useSyncExternalStore(
    canSub ? (cb) => provider.onSaveState(cb) : noopUnsub,
    getSaveSnapshot,
    getSaveSnapshot,
  )
  const [justSaved, setJustSaved] = useState(false)
  const lastSeenSave = useRef<number | null>(save.lastSavedAt)
  const [now, setNow] = useState(() => Date.now())

  useEffect(() => {
    if (save.lastSavedAt === null || save.lastSavedAt === lastSeenSave.current) return
    lastSeenSave.current = save.lastSavedAt
    if (save.pending > 0 || save.error) return
    setJustSaved(true)
    const timer = window.setTimeout(() => {
      setJustSaved(false)
      setNow(Date.now())
    }, JUST_SAVED_MS)
    return () => window.clearTimeout(timer)
  }, [save.lastSavedAt, save.pending, save.error])

  useEffect(() => {
    if (save.pending > 0 || save.error) setJustSaved(false)
  }, [save.pending, save.error])

  // Quietly refresh relative "Edited Xm ago" every 30 s while visible.
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') setNow(Date.now())
    }, 30_000)
    return () => window.clearInterval(timer)
  }, [])

  if (status.kind === 'closed') return null

  if (status.kind === 'readonly') {
    return (
      <span className="hidden shrink-0 items-center text-[11px] whitespace-nowrap text-fg-tertiary sm:inline-flex">
        Read only
      </span>
    )
  }

  if (save.error && save.pending === 0) {
    return (
      <span
        role="status"
        aria-live="polite"
        title={save.error}
        className="inline-flex shrink-0 items-center gap-1.5 rounded-md bg-danger-bg px-1.5 py-0.5 text-[11px] whitespace-nowrap text-danger transition-opacity duration-200"
      >
        <AlertCircle className="size-3 shrink-0" aria-hidden />
        <span>Save failed</span>
        {typeof provider.retry === 'function' && (
          <button
            type="button"
            onClick={() => provider.retry()}
            className="inline-flex items-center gap-0.5 rounded px-1 py-0.5 font-medium underline decoration-danger/50 underline-offset-2 transition-colors hover:bg-danger/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            <RotateCcw className="size-2.5" aria-hidden />
            Retry
          </button>
        )}
      </span>
    )
  }

  if (status.kind === 'offline') {
    const queuedHint =
      status.queued > 0 ? `${status.queued} unsynced ${status.queued === 1 ? 'change' : 'changes'} kept locally` : 'Offline — changes kept locally'
    return (
      <span
        role="status"
        aria-live="polite"
        title={queuedHint}
        className="inline-flex shrink-0 items-center gap-1 text-[11px] whitespace-nowrap text-fg-secondary transition-opacity duration-200"
      >
        <CloudOff className="size-3 shrink-0 text-fg-tertiary" aria-hidden />
        <span className="hidden sm:inline">Offline — changes kept locally</span>
        <span className="sm:hidden">Offline</span>
      </span>
    )
  }

  if (save.pending > 0) {
    return (
      <span
        role="status"
        aria-live="polite"
        className="inline-flex min-w-[78px] shrink-0 items-center justify-end gap-1 text-[11px] whitespace-nowrap text-fg-tertiary tabular-nums transition-opacity duration-200"
      >
        <Loader2 className="size-3 shrink-0 animate-spin" aria-hidden />
        <span>Saving…</span>
      </span>
    )
  }

  if (justSaved) {
    return (
      <span
        role="status"
        aria-live="polite"
        className="inline-flex min-w-[78px] shrink-0 items-center justify-end gap-1 text-[11px] whitespace-nowrap text-success tabular-nums transition-opacity duration-200"
      >
        <Check className="size-3 shrink-0" aria-hidden />
        <span>Saved</span>
      </span>
    )
  }

  const metaUpdated = typeof provider.meta?.updated_ms === 'number' && provider.meta.updated_ms > 0 ? provider.meta.updated_ms : null
  const editedAt = save.lastSavedAt ?? metaUpdated ?? (fallbackUpdatedMs && fallbackUpdatedMs > 0 ? fallbackUpdatedMs : null)
  if (!editedAt) return null

  return (
    <span
      title={fullAt(editedAt)}
      className="hidden min-w-[78px] shrink-0 items-center justify-end text-[11px] whitespace-nowrap text-fg-tertiary tabular-nums transition-opacity duration-200 sm:inline-flex"
    >
      {formatRelativeEdited(editedAt, now)}
    </span>
  )
}

/** Inline-editable title: Enter or blur commits, Escape reverts (59 §7.3). Exported for the notebook pane's header (157 D6). */
export function TitleInput({
  ref,
  value,
  disabled,
  onCommit,
}: {
  ref: React.Ref<HTMLInputElement>
  value: string
  disabled: boolean
  onCommit: (title: string) => void
}) {
  const [draft, setDraft] = useState<string | null>(null)
  const commit = () => {
    const t = draft?.trim()
    setDraft(null)
    if (t) onCommit(t)
  }
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') e.currentTarget.blur()
    else if (e.key === 'Escape') {
      setDraft(null)
      e.currentTarget.blur()
    }
  }
  return (
    <input
      ref={ref}
      aria-label="Title"
      className="min-w-0 flex-1 truncate bg-transparent text-sm font-medium outline-none placeholder:text-fg-tertiary focus:underline focus:decoration-border-subtle"
      value={draft ?? value}
      placeholder="Untitled"
      disabled={disabled}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={commit}
      onKeyDown={onKeyDown}
    />
  )
}

const SNAPSHOT_DAY_MS = 86_400_000
const SNAPSHOT_WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const
const SNAPSHOT_MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const

const SNAPSHOT_LABELS: Record<string, string> = {
  auto: 'Automatic snapshot',
  periodic: 'Automatic snapshot',
  idle: 'Auto-saved snapshot',
  'before-import': 'Before import',
  'before-agent': 'Before agent edit',
  'before-summary': 'Before summary',
  'before-restore': 'Before restore',
  manual: 'Manual snapshot',
}

/** Human-friendly display label for a snapshot slug (`auto` → `Automatic snapshot`). */
export function formatSnapshotLabel(label: string): string {
  const key = label.trim().toLowerCase()
  if (!key) return 'Snapshot'
  if (SNAPSHOT_LABELS[key]) return SNAPSHOT_LABELS[key]
  const spaced = label.replace(/[-_]+/g, ' ').trim()
  return spaced.charAt(0).toUpperCase() + spaced.slice(1)
}

export type SnapshotDayGroup = {
  readonly key: string
  readonly label: string
  readonly items: readonly SnapshotInfo[]
}

/** Format a local calendar day header for version history (`Today`, `Yesterday`, `Mon, Nov 30`, `Sep 28`, `Sep 28, 2025`). */
function dayHeading(ms: number, now: number): { key: string; label: string } {
  const d = new Date(ms)
  const n = new Date(now)
  const key = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
  const startToday = new Date(n.getFullYear(), n.getMonth(), n.getDate()).getTime()
  const startItem = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  if (startItem >= startToday) return { key, label: 'Today' }
  if (startItem >= startToday - SNAPSHOT_DAY_MS) return { key, label: 'Yesterday' }
  const md = `${SNAPSHOT_MONTHS[d.getMonth()]} ${d.getDate()}`
  if (startToday - startItem < 7 * SNAPSHOT_DAY_MS) return { key, label: `${SNAPSHOT_WEEKDAYS[d.getDay()]}, ${md}` }
  return { key, label: d.getFullYear() === n.getFullYear() ? md : `${md}, ${d.getFullYear()}` }
}

/** Group snapshots newest-first by local calendar day. */
export function groupSnapshotsByDay(snapshots: readonly SnapshotInfo[], now = Date.now()): SnapshotDayGroup[] {
  const sorted = [...snapshots].sort((a, b) => Number(b.at_ms) - Number(a.at_ms) || b.name.localeCompare(a.name))
  const groups: Array<{ key: string; label: string; items: SnapshotInfo[] }> = []
  let current: { key: string; label: string; items: SnapshotInfo[] } | null = null
  for (const s of sorted) {
    const h = dayHeading(Number(s.at_ms), now)
    if (!current || current.key !== h.key) {
      current = { key: h.key, label: h.label, items: [s] }
      groups.push(current)
    } else {
      current.items.push(s)
    }
  }
  return groups
}

const hhmmLocal = (ms: number): string => {
  const d = new Date(ms)
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

/** True for safety snapshots captured automatically right before a restore (`before-restore`). */
export function isBeforeRestoreSnapshot(label: string): boolean {
  return label.trim().toLowerCase() === 'before-restore'
}

/** Optional markdown content on a snapshot if provided by a newer engine or test fixture. */
function snapshotMarkdownOf(s: SnapshotInfo): string | null {
  const raw = (s as SnapshotInfo & { markdown?: unknown }).markdown
  return typeof raw === 'string' ? raw : null
}

const PREVIEW_SETTLED: FenceContext = { running: false, hasLaterAssistant: false }

const SNAPSHOT_MD_CLASS =
  '[&_h1]:mb-2 [&_h1]:text-xl [&_h1]:leading-7 [&_h1]:font-semibold [&_h2]:mb-1.5 [&_h2]:mt-5 [&_h2]:text-lg [&_h2]:font-semibold [&_h3]:mt-3.5 [&_h3]:text-base [&_h3]:font-semibold [&_p]:my-1.5 [&_p]:leading-relaxed [&_ul]:my-1.5 [&_ol]:my-1.5 [&_li]:my-0.5 [&_li]:leading-relaxed [&_blockquote]:border-l-2 [&_blockquote]:border-border-strong [&_blockquote]:pl-3 [&_blockquote]:text-fg-secondary [&_a]:underline [&_a]:underline-offset-2 [&_pre]:rounded-xl [&_table]:w-max [&_table]:min-w-full [&_table_th]:font-semibold [&_table_th]:wrap-normal'

/** Render locator-free `theuth://notes/<id>` links as readable note-link pills; delegate other links to `CitationLink`. */
function SnapshotLink({ node: _node, href, children, ...rest }: ComponentProps<'a'> & { node?: unknown }) {
  const openCite = useOpenCite()
  const cite = href ? parseTheuthHref(href) : null
  if (cite && cite.kind === 'notes' && cite.locator === null) {
    return (
      <a
        href={href}
        {...rest}
        className="inline-flex items-center gap-1 rounded bg-layer-2/80 px-1.5 py-0.5 align-baseline text-xs font-medium text-foreground no-underline hover:bg-layer-2"
        onClick={(e) => {
          e.preventDefault()
          openCite(cite)
        }}
      >
        <FileText className="size-3 shrink-0 text-fg-secondary" />
        <span>{children}</span>
      </a>
    )
  }
  return (
    <CitationLink href={href} {...rest}>
      {children}
    </CitationLink>
  )
}

/** Resolve relative `attachments/…` image paths through `resolveFile` (pinned while mounted). */
function SnapshotImage({ node: _node, src, alt, ...rest }: ComponentProps<'img'> & { node?: unknown }) {
  const api = useApi()
  const active = useEngines((s) => s.active)
  const attachment = typeof src === 'string' && isAttachmentPath(src) ? src : null
  const [resolved, setResolved] = useState<string | null>(() => {
    if (!attachment) return src ?? null
    const immediate = resolveFile(api, attachment, active)
    return typeof immediate === 'string' ? immediate : null
  })

  useEffect(() => {
    if (!attachment) {
      setResolved(src ?? null)
      return
    }
    let cancelled = false
    pin(attachment)
    const r = resolveFile(api, attachment, active)
    if (typeof r === 'string') {
      setResolved(r)
    } else {
      setResolved(null)
      void r.then(
        (url) => {
          if (!cancelled) setResolved(url)
        },
        () => {
          if (!cancelled) setResolved('')
        },
      )
    }
    return () => {
      cancelled = true
      unpin(attachment)
    }
  }, [api, active, attachment, src])

  if (attachment && !resolved) {
    return (
      <span className="my-2 inline-block rounded-lg border border-border-subtle bg-layer-2/60 px-2.5 py-1 text-xs text-fg-tertiary">
        {alt || attachment}
      </span>
    )
  }
  return <img src={resolved ?? undefined} alt={alt} className="my-4 max-w-full rounded-lg" {...rest} />
}

// Object.assign, not a spread: @react-three/fiber widens JSX.IntrinsicElements (e.g. a three `line`),
// and a spread of `Components` then fails to re-check against `Components` (design 236).
// Built on first use, not at module init: `markdownComponents` is an imported const (release chunk order).
let snapshotMarkdownComponentsCache: Components | undefined
const snapshotMarkdownComponents = (): Components =>
  (snapshotMarkdownComponentsCache ??= Object.assign<Components, Components, Components>({}, markdownComponents, {
    a: SnapshotLink,
    img: SnapshotImage,
  }))

/** Read-only markdown renderer for version-history snapshot previews (matches chat/artifact markdown). */
export function SnapshotMarkdownPreview({ text }: { text: string }) {
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const href = e.target instanceof Element ? e.target.closest('a')?.getAttribute('href') : null
    if (!href || href.startsWith('#') || href.startsWith('theuth://')) return
    e.preventDefault()
    if (!/^https?:/.test(href)) return
    // Once: the chat's link component under this wrapper would open it again.
    e.stopPropagation()
    void openLink(href, { event: e })
  }
  return (
    <div onClickCapture={onClick} className="text-sm text-foreground">
      <CitationsProvider text={text}>
        <FenceContext value={PREVIEW_SETTLED}>
          <Streamdown
            mode="static"
            plugins={plugins}
            rehypePlugins={rehypePlugins}
            components={snapshotMarkdownComponents()}
            shikiTheme={shikiTheme}
            linkSafety={{ enabled: false }}
            className={SNAPSHOT_MD_CLASS}
          >
            {text}
          </Streamdown>
        </FenceContext>
      </CitationsProvider>
    </div>
  )
}

/**
 * Version history panel over `doc_snapshots`, `doc_snapshot_markdown`, and `doc_restore`:
 * - Left pane: snapshots grouped by day with local + relative times, keyboard navigable (↑/↓/Home/End/Enter).
 * - Right pane: cached read-only markdown preview (loading skeleton, error retry, fallback on older engines) and Restore trigger.
 * - Restore confirmation (`AlertDialog`): notes that the current version is saved to history as `Before restore` first,
 *   then the snapshot is applied as one undoable edit.
 */
export function Snapshots({ id, open, onOpenChange }: { id: string; open: boolean; onOpenChange: (o: boolean) => void }) {
  const canQuery2 = useQuerySupport(['doc_snapshots'])
  const canPreview = useQuerySupport(['doc_snapshot_markdown'])
  const api = useApi()
  const qc = useQueryClient()
  const list = useQuery({
    queryKey: ['doc', 'snapshots', id],
    queryFn: () => api.doc_snapshots(id),
    enabled: canQuery2 && open,
  })
  const [selectedName, setSelectedName] = useState<string | null>(null)
  const [confirming, setConfirming] = useState<SnapshotInfo | null>(null)
  const listRef = useRef<HTMLDivElement>(null)

  const groups = useMemo(() => groupSnapshotsByDay(list.data ?? []), [list.data])
  const ordered = useMemo(() => groups.flatMap((g) => g.items), [groups])

  // Select the newest snapshot automatically when the dialog opens or the list refreshes.
  useEffect(() => {
    if (!open) {
      setConfirming(null)
      return
    }
    if (ordered.length === 0) {
      setSelectedName(null)
      return
    }
    setSelectedName((prev) => (prev && ordered.some((s) => s.name === prev) ? prev : ordered[0]!.name))
  }, [open, ordered])

  const selected = useMemo(
    () => ordered.find((s) => s.name === selectedName) ?? ordered[0] ?? null,
    [ordered, selectedName],
  )
  const selectedIndex = selected ? ordered.findIndex((s) => s.name === selected.name) : -1
  const inlineMarkdown = selected ? snapshotMarkdownOf(selected) : null
  const preview = useQuery({
    queryKey: ['doc', 'snapshot-markdown', id, selected?.name ?? ''],
    queryFn: () => api.doc_snapshot_markdown(id, selected!.name),
    enabled: open && selected !== null && inlineMarkdown === null && canPreview,
    staleTime: Infinity,
    gcTime: 10 * 60_000,
  })

  const restore = useMutation({
    mutationFn: (name: string) => api.doc_restore(id, name),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: ['doc', 'snapshots', id] })
      toast('Restored snapshot (previous version saved to history)')
      setConfirming(null)
      onOpenChange(false)
    },
    onError: (e) => toast.error(e.message),
  })

  const selectByIndex = useCallback(
    (nextIndex: number) => {
      if (ordered.length === 0) return
      const clamped = Math.max(0, Math.min(ordered.length - 1, nextIndex))
      const item = ordered[clamped]
      if (!item) return
      setSelectedName(item.name)
      const opt = listRef.current?.querySelector<HTMLElement>(`[data-snapshot-name="${CSS.escape(item.name)}"]`)
      opt?.scrollIntoView({ block: 'nearest' })
    },
    [ordered],
  )

  const onListKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (ordered.length === 0) return
    if (e.key === 'ArrowDown' || e.key === 'j') {
      e.preventDefault()
      selectByIndex(selectedIndex + 1)
    } else if (e.key === 'ArrowUp' || e.key === 'k') {
      e.preventDefault()
      selectByIndex(selectedIndex - 1)
    } else if (e.key === 'Home') {
      e.preventDefault()
      selectByIndex(0)
    } else if (e.key === 'End') {
      e.preventDefault()
      selectByIndex(ordered.length - 1)
    } else if (e.key === 'Enter' && selected) {
      e.preventDefault()
      setConfirming(selected)
    }
  }

  const undoShortcut = chordLabel(isApple() ? 'Super+Z' : 'Control+Z')
  const previewMarkdown = inlineMarkdown ?? (canPreview && preview.isSuccess ? preview.data : null)
  const previewLoading = inlineMarkdown === null && canPreview && preview.isPending
  const previewError = inlineMarkdown === null && canPreview && preview.isError ? preview.error : null

  return (
    <>
      <Dialog open={open} onOpenChange={onOpenChange}>
        <DialogContent className="gap-0 overflow-hidden p-0 sm:max-w-3xl">
          <DialogHeader className="border-b border-border-subtle px-5 py-3.5">
            <DialogTitle className="flex items-center gap-2 text-base">
              <HistoryIcon className="size-4 text-fg-tertiary" aria-hidden />
              <span>Version history</span>
              {ordered.length > 0 && (
                <span className="rounded-md bg-layer-2 px-1.5 py-0.5 font-mono text-[11px] font-normal text-fg-secondary tabular-nums">
                  {ordered.length}
                </span>
              )}
            </DialogTitle>
            <DialogDescription className="text-xs text-fg-tertiary">
              Browse saved snapshots by day. Use ↑/↓ to move between versions and Enter to restore.
            </DialogDescription>
          </DialogHeader>

          {list.isPending ? (
            <div className="grid min-h-[340px] grid-cols-1 sm:grid-cols-[264px_1fr]">
              <div className="space-y-2 border-b border-border-subtle bg-layer-1/40 p-3 sm:border-r sm:border-b-0">
                <Skeleton className="h-3 w-16" />
                <Skeleton className="h-12 w-full rounded-md" />
                <Skeleton className="h-12 w-full rounded-md" />
                <Skeleton className="h-12 w-full rounded-md" />
              </div>
              <div className="space-y-3 p-5">
                <Skeleton className="h-5 w-48" />
                <Skeleton className="h-4 w-64" />
                <Skeleton className="h-28 w-full rounded-lg" />
              </div>
            </div>
          ) : list.isError ? (
            <div className="flex min-h-[260px] flex-col items-center justify-center gap-3 p-6 text-center">
              <AlertCircle className="size-6 text-danger" aria-hidden />
              <p className="max-w-sm text-sm text-danger">{list.error.message}</p>
              <Button variant="outline" size="sm" onClick={() => void list.refetch()}>
                <RotateCcw className="size-3.5" aria-hidden />
                Retry
              </Button>
            </div>
          ) : ordered.length === 0 ? (
            <div className="flex min-h-[260px] flex-col items-center justify-center gap-2.5 p-8 text-center">
              <div className="flex size-10 items-center justify-center rounded-full bg-layer-2/70 text-fg-tertiary">
                <HistoryIcon className="size-5" aria-hidden />
              </div>
              <p className="text-sm font-medium text-foreground">No snapshots yet</p>
              <p className="max-w-xs text-xs leading-relaxed text-fg-tertiary">
                Snapshots are captured automatically as you edit and before major changes.
              </p>
            </div>
          ) : (
            <div className="flex max-h-[68vh] min-h-[360px] flex-col sm:flex-row">
              <div
                ref={listRef}
                role="listbox"
                aria-label="Saved snapshots"
                aria-activedescendant={selected ? `snapshot-opt-${selected.name}` : undefined}
                tabIndex={0}
                onKeyDown={onListKeyDown}
                className="max-h-52 w-full shrink-0 overflow-y-auto border-b border-border-subtle bg-layer-1/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring sm:max-h-none sm:w-[268px] sm:border-r sm:border-b-0"
              >
                {groups.map((g) => (
                  <div key={g.key} role="group" aria-label={g.label}>
                    <div className="sticky top-0 z-10 border-b border-border-subtle/70 bg-layer-1/95 px-3 py-1.5 text-[11px] font-semibold tracking-[0.04em] text-fg-tertiary uppercase backdrop-blur-xs">
                      {g.label}
                    </div>
                    <ul className="py-1">
                      {g.items.map((s) => {
                        const isSelected = selected?.name === s.name
                        const isLatest = ordered[0]?.name === s.name
                        const isBeforeRestore = isBeforeRestoreSnapshot(s.label)
                        const atMs = Number(s.at_ms)
                        const rel = ago(new Date(atMs).toISOString())
                        return (
                          <li key={s.name}>
                            <button
                              id={`snapshot-opt-${s.name}`}
                              type="button"
                              role="option"
                              aria-selected={isSelected}
                              data-snapshot-name={s.name}
                              onClick={() => setSelectedName(s.name)}
                              className={cn(
                                'flex w-full flex-col gap-0.5 border-l-2 px-3 py-2 text-left transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring',
                                isSelected
                                  ? 'border-fg-accent bg-layer-2/80 text-foreground'
                                  : 'border-transparent text-fg-secondary hover:bg-layer-2/40 hover:text-foreground',
                              )}
                            >
                              <span className="flex items-center gap-1.5 text-xs font-medium">
                                {isBeforeRestore ? (
                                  <span
                                    data-before-restore-badge
                                    className="inline-flex shrink-0 items-center gap-1 rounded-sm border border-info-border/30 bg-info-bg px-1.5 py-0.5 text-[10px] font-medium text-info"
                                  >
                                    <RotateCcw className="size-2.5 shrink-0" aria-hidden />
                                    Before restore
                                  </span>
                                ) : (
                                  <span className="min-w-0 flex-1 truncate">{formatSnapshotLabel(s.label)}</span>
                                )}
                                {isLatest && (
                                  <span
                                    className={cn(
                                      'shrink-0 rounded bg-layer-3/60 px-1 py-0.5 text-[10px] font-normal text-fg-secondary',
                                      isBeforeRestore && 'ml-auto',
                                    )}
                                  >
                                    Latest
                                  </span>
                                )}
                              </span>
                              <span className="flex items-center gap-1.5 text-[11px] text-fg-tertiary tabular-nums">
                                <span>{hhmmLocal(atMs)}</span>
                                <span aria-hidden>·</span>
                                <span>{rel ? `${rel} ago` : 'just now'}</span>
                                <span className="ml-auto">{fmtBytes(Number(s.bytes))}</span>
                              </span>
                            </button>
                          </li>
                        )
                      })}
                    </ul>
                  </div>
                ))}
              </div>

              {selected && (
                <div className="flex min-h-0 min-w-0 flex-1 flex-col bg-background">
                  <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border-subtle px-5 py-3">
                    <div className="min-w-0">
                      <div className="flex items-center gap-2">
                        <h3 className="truncate text-sm font-medium text-foreground">
                          {formatSnapshotLabel(selected.label)}
                        </h3>
                        {isBeforeRestoreSnapshot(selected.label) && (
                          <span className="inline-flex shrink-0 items-center gap-1 rounded-sm border border-info-border/30 bg-info-bg px-1.5 py-0.5 text-[10px] font-medium text-info">
                            <RotateCcw className="size-2.5 shrink-0" aria-hidden />
                            Saved before restore
                          </span>
                        )}
                      </div>
                      <p className="mt-0.5 flex flex-wrap items-center gap-1.5 text-xs text-fg-tertiary tabular-nums">
                        <Clock className="size-3 shrink-0" aria-hidden />
                        <span>{fullAt(Number(selected.at_ms))}</span>
                        <span aria-hidden>·</span>
                        <span>{fmtBytes(Number(selected.bytes))}</span>
                      </p>
                    </div>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={restore.isPending}
                      onClick={() => setConfirming(selected)}
                    >
                      <RotateCcw className="size-3.5" aria-hidden />
                      Restore…
                    </Button>
                  </div>

                  <div className="min-h-0 flex-1 overflow-y-auto p-5">
                    {previewLoading ? (
                      <div
                        role="status"
                        aria-label="Loading snapshot preview"
                        className="rounded-lg border border-border-subtle bg-card p-4"
                      >
                        <div className="mb-3 flex items-center justify-between text-[11px] text-fg-tertiary">
                          <span className="font-medium uppercase tracking-[0.04em]">Read-only preview</span>
                          <span className="font-mono">{selected.name}</span>
                        </div>
                        <div className="space-y-2.5">
                          <Skeleton className="h-5 w-2/5" />
                          <Skeleton className="h-3.5 w-full" />
                          <Skeleton className="h-3.5 w-11/12" />
                          <Skeleton className="h-3.5 w-4/5" />
                          <Skeleton className="mt-4 h-16 w-full rounded-md" />
                        </div>
                      </div>
                    ) : previewError ? (
                      <div className="flex h-full flex-col items-center justify-center gap-3 rounded-lg border border-border-subtle bg-layer-1/40 p-6 text-center">
                        <AlertCircle className="size-5 text-danger" aria-hidden />
                        <div className="space-y-1">
                          <p className="text-xs font-medium text-foreground">Couldn&apos;t load snapshot preview</p>
                          <p className="max-w-sm text-xs leading-relaxed text-danger">{previewError.message}</p>
                        </div>
                        <Button variant="outline" size="sm" onClick={() => void preview.refetch()}>
                          <RotateCcw className="size-3.5" aria-hidden />
                          Retry preview
                        </Button>
                      </div>
                    ) : previewMarkdown !== null ? (
                      <div className="rounded-lg border border-border-subtle bg-card p-4">
                        <div className="mb-3 flex items-center justify-between border-b border-border-subtle/70 pb-2 text-[11px] text-fg-tertiary">
                          <span className="font-medium uppercase tracking-[0.04em]">Read-only preview</span>
                          <span className="truncate font-mono" title={selected.name}>{selected.name}</span>
                        </div>
                        {previewMarkdown.trim().length > 0 ? (
                          <SnapshotMarkdownPreview text={previewMarkdown} />
                        ) : (
                          <p className="py-6 text-center text-xs text-fg-tertiary">(Empty document)</p>
                        )}
                      </div>
                    ) : (
                      <div className="flex h-full flex-col justify-between gap-4">
                        <dl className="grid grid-cols-2 gap-3 rounded-lg border border-border-subtle bg-layer-1/50 p-4 text-xs">
                          <div>
                            <dt className="text-[11px] text-fg-tertiary">Captured</dt>
                            <dd className="mt-0.5 font-medium text-foreground tabular-nums">
                              {fullAt(Number(selected.at_ms))}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[11px] text-fg-tertiary">Relative time</dt>
                            <dd className="mt-0.5 font-medium text-foreground tabular-nums">
                              {(() => {
                                const rel = ago(new Date(Number(selected.at_ms)).toISOString())
                                return rel ? `${rel} ago` : 'Just now'
                              })()}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[11px] text-fg-tertiary">Snapshot size</dt>
                            <dd className="mt-0.5 font-medium text-foreground tabular-nums">
                              {fmtBytes(Number(selected.bytes))}
                            </dd>
                          </div>
                          <div>
                            <dt className="text-[11px] text-fg-tertiary">Identifier</dt>
                            <dd className="mt-0.5 truncate font-mono text-[11px] text-fg-secondary" title={selected.name}>
                              {selected.name}
                            </dd>
                          </div>
                        </dl>

                        <div className="flex flex-1 flex-col items-center justify-center gap-2 rounded-lg border border-dashed border-border-default bg-layer-1/25 p-6 text-center">
                          <FileText className="size-5 text-fg-tertiary" aria-hidden />
                          <p className="text-xs font-medium text-fg-secondary">
                            Snapshot content preview unavailable
                          </p>
                          <p className="max-w-sm text-xs leading-relaxed text-fg-tertiary">
                            This engine does not yet expose snapshot text for read-only preview. Restoring applies this snapshot over the current note as a single undoable edit ({undoShortcut}).
                          </p>
                        </div>
                      </div>
                    )}
                  </div>
                </div>
              )}
            </div>
          )}
        </DialogContent>
      </Dialog>

      <AlertDialog open={confirming !== null} onOpenChange={(o) => !o && setConfirming(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Restore this snapshot?</AlertDialogTitle>
            <AlertDialogDescription>
              {confirming && (
                <>
                  The current version will be saved to version history as{' '}
                  <strong className="font-medium text-foreground">Before restore</strong> first, then the note will be
                  updated to{' '}
                  <strong className="font-medium text-foreground">{formatSnapshotLabel(confirming.label)}</strong> from{' '}
                  <span className="tabular-nums">{fullAt(Number(confirming.at_ms))}</span> as one edit. You can also
                  undo it immediately with {undoShortcut}.
                </>
              )}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={restore.isPending}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              disabled={restore.isPending || !confirming}
              onClick={() => confirming && restore.mutate(confirming.name)}
            >
              {restore.isPending ? 'Restoring…' : 'Restore snapshot'}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
