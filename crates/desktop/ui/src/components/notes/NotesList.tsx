import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  AlertCircle,
  AppWindow,
  FolderInput,
  LayoutPanelTop,
  MoreHorizontal,
  Pencil,
  Pin,
  PinOff,
  Plus,
  RotateCcw,
  StickyNote,
  Trash2,
} from 'lucide-react'
import { type KeyboardEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { dragSource } from '@/components/chat/AttachChip'
import { ProjectPicker } from '@/components/chat/ProjectPicker'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { createNote } from '@/components/notes/create'
import { groupNotes, newNoteProject } from '@/components/notes/groups'
import { useNotes } from '@/components/notes/useNotes'
import { ago } from '@/components/sidebar/AgentTree'
import { ProjectHeader } from '@/components/sidebar/SessionList'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DictationButton } from '@/components/ui/dictation'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Skeleton } from '@/components/ui/skeleton'
import { toRef } from '@/lib/attach'
import { resolveDefaultProject } from '@/lib/cross-space'
import { inLens, lastProject, useActiveLens } from '@/lib/lens'
import { canPopout, openPopout } from '@/lib/popout'
import { queryKeys, useApi } from '@/lib/rpc'
import { fullAt } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { DocSummary } from "@/rpc/bindings/method.agent.output"

const PINNED_STORAGE_KEY = 'theuth:notes-pinned'
const DAY_MS = 86_400_000

/** Header and menu label of a project's new-note action; `null` is the ungrouped bucket. */
const newNoteLabel = (project: string | null) => (project === null ? 'New note (no project)' : `New note in “${project}”`)

function readPinnedIds(): ReadonlySet<string> {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage?.getItem !== 'function') return new Set()
    const raw = window.localStorage.getItem(PINNED_STORAGE_KEY)
    if (!raw) return new Set()
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return new Set()
    return new Set(parsed.filter((x): x is string => typeof x === 'string'))
  } catch {
    return new Set()
  }
}

function writePinnedIds(ids: ReadonlySet<string>): void {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage?.setItem !== 'function') return
    window.localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify([...ids]))
  } catch {
    // Ignore storage quota or restricted-context errors.
  }
}

/** Today / Yesterday / Previous 7 days / Older, by local calendar day of `updated_ms` (matches SessionList). */
function recencyBucket(ms: number, now: number): string {
  const d = new Date(now)
  const start = new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  if (ms >= start) return 'Today'
  if (ms >= start - DAY_MS) return 'Yesterday'
  if (ms >= start - 7 * DAY_MS) return 'Previous 7 days'
  return 'Older'
}

/** Friendly compact relative timestamp (`just now`, `2m ago`, `3h ago`, `5d ago`). */
function relativeUpdated(ms: number, now: number): string {
  if (now - ms < 60_000) return 'just now'
  const short = ago(new Date(ms).toISOString(), now)
  return short ? `${short} ago` : 'just now'
}

type ListItem =
  | { key: string; section: string; pinned?: true }
  | { key: string; project: string | null; collapsed: boolean }
  | { key: string; note: DocSummary; pinned: boolean }

/**
 * `/notes` (59 §7.3): every note, newest update first, with locally pinned notes first, then collapsible project
 * headers (or recency headers `Today` / `Yesterday` / `Previous 7 days` / `Older` when no note has a project);
 * New note; per-row Pin, Rename (inline), Move to project… and Delete.
 */
export function NotesList() {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const notes = useNotes()
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => new Set())
  const [pinnedIds, setPinnedIds] = useState<ReadonlySet<string>>(readPinnedIds)
  const [now, setNow] = useState(() => Date.now())

  // Keep relative timestamps fresh while the tab is visible.
  useEffect(() => {
    const timer = window.setInterval(() => {
      if (document.visibilityState !== 'hidden') setNow(Date.now())
    }, 30_000)
    return () => window.clearInterval(timer)
  }, [])

  const togglePin = useCallback((id: string) => {
    setPinnedIds((prev) => {
      const next = new Set(prev)
      if (!next.delete(id)) next.add(id)
      writePinnedIds(next)
      return next
    })
  }, [])

  const activeLens = useActiveLens()
  const allNotes = useMemo(
    () => (notes.data ?? []).filter((n) => inLens(activeLens, n.project ?? null)),
    [notes.data, activeLens],
  )
  const projects = useMemo(() => [...new Set(allNotes.flatMap((n) => (n.project ? [n.project] : [])))], [allNotes])
  const unpinnedNotes = useMemo(() => allNotes.filter((n) => !pinnedIds.has(n.id)), [allNotes, pinnedIds])
  const grouped = useMemo(() => groupNotes(unpinnedNotes, collapsed), [unpinnedNotes, collapsed])
  const here = newNoteProject(grouped) ?? resolveDefaultProject(activeLens, { lastProject: lastProject(activeLens.id) })

  const items = useMemo<ListItem[]>(() => {
    const out: ListItem[] = []
    const pinned = allNotes.filter((n) => pinnedIds.has(n.id))
    if (pinned.length > 0) {
      out.push({ key: 's:pinned', section: 'Pinned', pinned: true })
      for (const note of pinned) out.push({ key: note.id, note, pinned: true })
    }
    const hasProjectHeaders = grouped.some((r) => 'project' in r)
    if (hasProjectHeaders) {
      for (const r of grouped) {
        if ('project' in r) out.push(r)
        else out.push({ key: r.key, note: r.note, pinned: false })
      }
    } else {
      let lastBucket = ''
      for (const r of grouped) {
        if (!('note' in r)) continue
        const bucket = recencyBucket(Number(r.note.updated_ms), now)
        if (bucket !== lastBucket) {
          lastBucket = bucket
          out.push({ key: `s:${bucket}`, section: bucket })
        }
        out.push({ key: r.key, note: r.note, pinned: false })
      }
    }
    return out
  }, [allNotes, pinnedIds, grouped, now])

  // The note opens with its title focused (`?new`) as soon as it exists (`create.ts`); a create that fails before that toasts and stays.
  const create = useMutation({
    mutationFn: (project: string | null) => createNote(api, qc, allNotes, project),
    onSuccess: (n) => void navigate({ to: '/notes/$id', params: { id: n.id }, search: { new: true } }),
    onError: (e) => toast.error(e.message),
  })

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="library" />
      <SectionRow>
        {allNotes.length > 0 && (
          <span className="pl-1 text-xs text-fg-tertiary tabular-nums">
            {allNotes.length} {allNotes.length === 1 ? 'note' : 'notes'}
          </span>
        )}
        <Button variant="ghost" size="sm" className="ml-auto" disabled={create.isPending} onClick={() => create.mutate(here)}>
          <Plus /> {here === null ? 'New note' : newNoteLabel(here)}
        </Button>
      </SectionRow>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[768px] p-3">
          {notes.isPending && (
            <div className="space-y-2 p-2" aria-label="Loading notes">
              <Skeleton className="h-9 w-full rounded-[10px]" />
              <Skeleton className="h-9 w-5/6 rounded-[10px]" />
              <Skeleton className="h-9 w-2/3 rounded-[10px]" />
              <Skeleton className="h-9 w-3/4 rounded-[10px]" />
            </div>
          )}
          {notes.isError && (
            <div className="flex flex-col items-center justify-center gap-3 rounded-xl border border-danger-border/30 bg-danger-bg/40 p-6 text-center">
              <AlertCircle className="size-5 text-danger" aria-hidden />
              <p className="text-sm text-danger">{notes.error.message}</p>
              <Button variant="outline" size="sm" onClick={() => void notes.refetch()}>
                <RotateCcw className="size-3.5" aria-hidden />
                Retry
              </Button>
            </div>
          )}
          {notes.data?.length === 0 && (
            <div className="mx-auto my-10 flex max-w-sm flex-col items-center gap-3 rounded-xl border border-dashed border-border-default bg-layer-1/40 px-6 py-10 text-center">
              <div className="flex size-10 items-center justify-center rounded-full bg-layer-2/70 text-fg-tertiary">
                <StickyNote className="size-5" aria-hidden />
              </div>
              <div className="space-y-1">
                <p className="text-sm font-medium text-foreground">No notes yet</p>
                <p className="text-xs leading-relaxed text-fg-tertiary">
                  Start a blank note here, or ask theuth to draft one from any chat.
                </p>
              </div>
              <Button size="sm" className="mt-1" disabled={create.isPending} onClick={() => create.mutate(null)}>
                <Plus className="size-4" aria-hidden />
                New note
              </Button>
            </div>
          )}
          {items.length > 0 && (
            <ul className="space-y-0.5">
              {items.map((r) =>
                'note' in r ? (
                  <Row
                    key={r.key}
                    note={r.note}
                    pinned={r.pinned}
                    now={now}
                    projects={projects}
                    onTogglePin={() => togglePin(r.note.id)}
                  />
                ) : 'section' in r ? (
                  <li key={r.key} className="flex items-center gap-1.5 px-2.5 pt-4 pb-1 text-[11px] font-semibold tracking-[0.04em] text-fg-tertiary uppercase first:pt-1">
                    {r.pinned && <Pin className="size-3" aria-hidden />}
                    <span>{r.section}</span>
                  </li>
                ) : (
                  <li key={r.key}>
                    <ProjectHeader
                      project={r.project}
                      collapsed={r.collapsed}
                      toggle={() =>
                        setCollapsed((prev) => {
                          const next = new Set(prev)
                          const k = r.project ?? ''
                          if (!next.delete(k)) next.add(k)
                          return next
                        })
                      }
                      create={{ label: newNoteLabel(r.project), run: () => create.mutate(r.project) }}
                    />
                  </li>
                ),
              )}
            </ul>
          )}
        </div>
      </div>
    </article>
  )
}

/** Row menu's Move to project…: an existing project (the chats' and the notes'), a new one typed inline, or none. Mounted while open. */
function MoveToProject({ note, projects, onClose }: { note: DocSummary; projects: readonly string[]; onClose(): void }) {
  const api = useApi()
  const qc = useQueryClient()
  const [value, setValue] = useState<string | null>(note.project ?? null)
  const move = useMutation({
    mutationFn: (project: string | null) => api.doc_set_project(note.id, project),
    onSuccess: (row) => {
      qc.setQueryData<DocSummary[]>(queryKeys.notes, (rows = []) => rows.map((r) => (r.id === row.id ? { ...r, project: row.project ?? null } : r)))
      void qc.invalidateQueries({ queryKey: queryKeys.notes })
      onClose()
    },
    onError: (e) => toast.error(e.message),
  })
  const target = value?.trim() || null
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-w-sm gap-3 p-4">
        <DialogHeader>
          <DialogTitle className="truncate text-sm">Move “{note.title || 'Untitled'}” to project</DialogTitle>
        </DialogHeader>
        <ProjectPicker value={value} onChange={setValue} extra={projects} />
        <DialogFooter>
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button size="sm" disabled={move.isPending || target === (note.project ?? null)} onClick={() => move.mutate(target)}>
            {target === null ? 'Remove from project' : 'Move'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function Row({
  note,
  pinned,
  now,
  projects,
  onTogglePin,
}: {
  note: DocSummary
  pinned: boolean
  now: number
  projects: readonly string[]
  onTogglePin: () => void
}) {
  const api = useApi()
  const qc = useQueryClient()
  const [renaming, setRenaming] = useState<string | null>(null)
  const [moving, setMoving] = useState(false)
  const rename = useMutation({
    mutationFn: (t: string) => api.doc_rename(note.id, t),
    onSuccess: () => void qc.invalidateQueries({ queryKey: queryKeys.notes }),
    onError: (e) => toast.error(e.message),
  })
  const del = useMutation({
    mutationFn: () => api.doc_delete(note.id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.notes })
      toast(`Deleted ${note.title || 'the note'}`)
    },
    onError: (e) => toast.error(e.message),
  })
  const renameInput = useRef<HTMLInputElement>(null)
  const commit = () => {
    const t = renaming?.trim()
    setRenaming(null)
    if (t && t !== note.title) rename.mutate(t)
  }
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') e.currentTarget.blur()
    else if (e.key === 'Escape') {
      setRenaming(null)
      e.currentTarget.blur()
    }
  }
  const updatedMs = Number(note.updated_ms)
  return (
    <li className="group flex items-center gap-2 rounded-[10px] px-2.5 transition-colors duration-150 hover:bg-layer-2/70 has-[a[aria-current=page]]:bg-layer-2/85">
      {note.kind === 'board' ? (
        <LayoutPanelTop className="size-4 shrink-0 text-fg-tertiary transition-colors group-hover:text-fg-secondary" aria-label="Board" />
      ) : (
        <StickyNote className="size-4 shrink-0 text-fg-tertiary transition-colors group-hover:text-fg-secondary" aria-hidden />
      )}
      {renaming !== null ? (
        <>
          <input
            ref={renameInput}
            autoFocus
            aria-label="Title"
            className="my-1 min-w-0 flex-1 rounded-md border border-ring/60 bg-layer-1 px-2 py-1 text-sm text-foreground outline-none"
            value={renaming}
            onChange={(e) => setRenaming(e.target.value)}
            onBlur={commit}
            onKeyDown={onKeyDown}
          />
          <DictationButton field={renameInput} />
        </>
      ) : (
        <Link
          to="/notes/$id"
          params={{ id: note.id }}
          activeProps={{ 'aria-current': 'page' as const }}
          className="flex min-w-0 flex-1 items-baseline gap-2 rounded-md py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring [&[aria-current=page]]:font-medium"
          {...dragSource(() => toRef({ kind: 'note', doc: note }))}
        >
          <span className={cn('min-w-0 flex-1 truncate', !note.title && 'italic text-fg-secondary')}>
            {note.title || 'Untitled'}
          </span>
          {pinned && note.project && (
            <span className="hidden shrink-0 rounded-md bg-layer-2/80 px-1.5 py-0.5 text-[10.5px] text-fg-secondary sm:inline">
              {note.project}
            </span>
          )}
          {note.kind !== 'note' && (
            <span className="shrink-0 rounded-md bg-layer-2 px-1.5 py-0.5 text-[10.5px] text-fg-secondary">
              {note.kind}
            </span>
          )}
          <span
            className="shrink-0 text-xs text-fg-tertiary tabular-nums"
            title={fullAt(updatedMs)}
          >
            {relativeUpdated(updatedMs, now)}
          </span>
        </Link>
      )}
      {canPopout() && (
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Open in new window"
          className="opacity-0 transition-opacity duration-150 group-focus-within:opacity-100 group-hover:opacity-100 focus:opacity-100 pointer-coarse:opacity-100"
          onClick={() => void openPopout({ kind: 'note', doc: note.id })}
        >
          <AppWindow />
        </Button>
      )}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`Actions for ${note.title || 'Untitled'}`}
            className="opacity-0 transition-opacity duration-150 group-focus-within:opacity-100 group-hover:opacity-100 focus:opacity-100 data-[state=open]:opacity-100 pointer-coarse:opacity-100"
          >
            <MoreHorizontal />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem onSelect={onTogglePin}>
            {pinned ? <PinOff /> : <Pin />} {pinned ? 'Unpin' : 'Pin to top'}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setRenaming(note.title)}>
            <Pencil /> Rename
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setMoving(true)}>
            <FolderInput /> Move to project…
          </DropdownMenuItem>
          {canPopout() && (
            <DropdownMenuItem onSelect={() => void openPopout({ kind: 'note', doc: note.id })}>
              <AppWindow /> Open in new window
            </DropdownMenuItem>
          )}
          <DropdownMenuSeparator />
          <DropdownMenuItem variant="destructive" disabled={del.isPending} onSelect={() => del.mutate()}>
            <Trash2 /> Delete now
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {moving && <MoveToProject note={note} projects={projects} onClose={() => setMoving(false)} />}
    </li>
  )
}
