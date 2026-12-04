import { useQuerySupport } from '@/rpc/capabilities'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { AppWindow, MoreHorizontal, Plus, X } from 'lucide-react'
import { type DragEvent, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { citationCount } from '@/components/chat/Citations'
import { useNotebookSession } from '@/components/notebooks/NotebookContext'
import { OverviewsSection } from '@/components/notebooks/OverviewsSection'
import { firstLine, useContextEstimate, useNotebook, useNotebookItems } from '@/components/notebooks/useNotebook'
import { createNote } from '@/components/notes/create'
import { useNotes } from '@/components/notes/useNotes'
import { ago } from '@/components/sidebar/AgentTree'
import { Dial } from '@/components/sources/SourceCard'
import { BulkRow } from '@/components/sources/SourcesColumn'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { DRAG_TYPE, droppedRef } from '@/lib/attach'
import { provenanceOf } from '@/lib/citations'
import { resolveDefaultProject } from '@/lib/cross-space'
import { inLens, lastProject, MAIN_ID, useActiveLens } from '@/lib/lens'
import type { EstimateItem } from '@/lib/notebook-context'
import { notebookKeys, useNotebooksApi } from '@/lib/notebooks-rpc'
import { canPopout, openPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { DocSummary } from "@/rpc/bindings/method.agent.output"

/**
 * 144 §12.1 Notes: the notebook's notes, newest added first — paper glyph, title, `edited <ago>`, an `AI · from chat ·
 * N citations kept` line for a saved answer (§8), kind badges. **+ New note** creates and adds; a note dragged from
 * Library onto the column is added. Below, the Overviews (U2's `OverviewsSection`).
 * 157 D4: in the columns layout the page passes `onOpen` and a row or a new note opens in the right-hand pane
 * (`?note=`; `fresh` = just created, the title gets selected). Without it (the phone's Notes tab) a row is a link to
 * `/notes/$id?nb` and a new note navigates there with `?new` (144 §4: every link out carries `?nb` so the note page
 * keeps the way back). Wave 2 §5.1: a dial per row, bulk in the header row.
 */
export function NotesColumn({ notebook, onOpen }: { notebook: string; onOpen?: (id: string, fresh: boolean) => void }) {
  const api = useApi()
  const nb = useNotebooksApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const activeLens = useActiveLens()
  const nbQuery = useNotebook(notebook)
  const notebookProject = nbQuery.data?.project ?? nbQuery.data?.doc.project ?? null
  const items = useNotebookItems(notebook)
  const notes = useNotes()
  const session = useNotebookSession(notebook)
  const estimate = useContextEstimate(notebook, session).data
  const byItem = new Map((estimate?.items ?? []).map((i) => [i.id, i]))
  const byId = new Map((notes.data ?? []).map((n) => [n.id, n]))
  const rows = (items.data ?? [])
    .filter((i) => i.kind === 'note')
    .sort((a, b) => Number(b.added_ms - a.added_ms))
    .map((i) => ({ id: i.item, summary: byId.get(i.item) }))
  const refresh = () => void qc.invalidateQueries({ queryKey: notebookKeys.items(notebook) })
  const add = useMutation({
    mutationFn: (id: string) => nb.notebook_item_add(notebook, 'note', id),
    onSuccess: refresh,
    onError: (e) => toast.error(e.message),
  })
  const create = useMutation({
    mutationFn: async () => {
      const targetProject = resolveDefaultProject(activeLens, {
        hostProject: notebookProject,
        lastProject: lastProject(activeLens.id),
      })
      const n = await createNote(api, qc, notes.data ?? [], targetProject)
      await nb.notebook_item_add(notebook, 'note', n.id)
      return n
    },
    onSuccess: (n) => {
      refresh()
      if (onOpen) onOpen(n.id, true)
      else void navigate({ to: '/notes/$id', params: { id: n.id }, search: { new: true, nb: notebook } })
    },
    onError: (e) => toast.error(e.message),
  })
  const [over, setOver] = useState(false)
  const onDragOver = (e: DragEvent) => {
    if (!e.dataTransfer.types.includes(DRAG_TYPE)) return
    e.preventDefault()
    setOver(true)
  }
  const onDrop = (e: DragEvent) => {
    setOver(false)
    const r = droppedRef(e.dataTransfer)
    if (!r || r.kind !== 'note') return
    e.preventDefault()
    if (!rows.some((row) => row.id === r.id)) add.mutate(r.id)
  }
  return (
    <section
      className={cn('flex min-h-0 min-w-0 flex-1 flex-col', over && 'ring-1 ring-primary/40 ring-inset')}
      aria-label="Notes"
      onDragOver={onDragOver}
      onDragLeave={() => setOver(false)}
      onDrop={onDrop}
    >
      <header className="flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle px-3 text-xs font-semibold">
        <span>
          Notes <span className="font-normal text-fg-tertiary">· {rows.length}</span>
        </span>
        <Button size="sm" variant="ghost" className="ml-auto" disabled={create.isPending} onClick={() => create.mutate()}>
          <Plus /> New note
        </Button>
      </header>
      <BulkRow notebook={notebook} kind="note" label="all notes:" items={rows.map((r) => r.id)} estimate={estimate?.items} />
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {items.isError && <p className="p-2 text-sm text-danger">{items.error.message}</p>}
        {items.isSuccess && rows.length === 0 && <p className="p-4 text-center text-sm text-fg-tertiary">No notes yet {'\u2014'} save an answer from the chat, or New note.</p>}
        <ul className="flex flex-col gap-1.5">
          {rows.map((r) => (
            <Row
              key={r.id}
              id={r.id}
              notebook={notebook}
              summary={r.summary}
              onOpen={onOpen && (() => onOpen(r.id, false))}
              context={byItem.get(r.id)}
              onRemove={() => nb.notebook_item_remove(notebook, 'note', r.id).then(refresh, (e: Error) => toast.error(e.message))}
            />
          ))}
        </ul>
        <OverviewsSection notebook={notebook} />
      </div>
    </section>
  )
}

/** The mock's `.paper`: a sheet with three ruled lines. */
function Paper() {
  return (
    <span aria-hidden className="flex h-[30px] w-[22px] shrink-0 flex-col gap-[3px] rounded-sm border border-border-subtle bg-background px-1 pt-[5px]">
      <span className="h-0.5 bg-border-subtle" />
      <span className="h-0.5 bg-border-subtle" />
      <span className="h-0.5 bg-border-subtle" />
    </span>
  )
}

function Row({ id, notebook, summary, context, onRemove, onOpen }: { id: string; notebook: string; summary: DocSummary | undefined; context: EstimateItem | undefined; onRemove: () => void; onOpen?: () => void }) {
  const canQuery1 = useQuerySupport(["doc_markdown"])
  const api = useApi()
  const md = useQuery({ enabled: canQuery1, queryKey: ['doc', 'markdown', id], queryFn: () => api.doc_markdown(id) })
  const title = summary?.title || firstLine(md.data) || 'Untitled'
  const saved = md.data ? provenanceOf(md.data) : null
  const kind = summary?.kind
  return (
    <li id={`item-${id}`} className="group flex flex-col gap-1.5 rounded-lg border border-border-subtle bg-background px-2.5 py-2">
      <div className="flex items-center gap-2.5">
        <Paper />
        {onOpen ? (
          <button type="button" className="flex min-w-0 flex-1 flex-col text-left" onClick={onOpen}>
            <RowText title={title} saved={saved} md={md.data} summary={summary} kind={kind} context={context} />
          </button>
        ) : (
          <Link to="/notes/$id" params={{ id }} search={{ nb: notebook }} className="flex min-w-0 flex-1 flex-col">
            <RowText title={title} saved={saved} md={md.data} summary={summary} kind={kind} context={context} />
          </Link>
        )}
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon-sm" aria-label={`Actions for ${title}`} className="opacity-0 group-hover:opacity-100 focus:opacity-100 data-[state=open]:opacity-100">
              <MoreHorizontal />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            {canPopout() && (
              <DropdownMenuItem onSelect={() => void openPopout({ kind: 'note', doc: id })}>
                <AppWindow /> Open in new window
              </DropdownMenuItem>
            )}
            <DropdownMenuItem variant="destructive" onSelect={onRemove}>
              <X /> Remove from notebook
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <Dial notebook={notebook} item={id} kind="note" context={context} />
    </li>
  )
}

/** The row's two lines: the title, then the saved-answer or edited line with the kind and context badges. */
function RowText({ title, saved, md, summary, kind, context }: { title: string; saved: string | null; md: string | undefined; summary: DocSummary | undefined; kind: DocSummary['kind'] | undefined; context: EstimateItem | undefined }) {
  const activeLens = useActiveLens()
  const outOfSpace = activeLens.id !== MAIN_ID && !inLens(activeLens, summary?.project ?? null)
  return (
    <>
      <span className="truncate text-[12.5px] font-semibold">{title}</span>
      <span className="flex flex-wrap items-center gap-1 text-[11px] text-fg-tertiary">
        {saved ? (
          <>
            <span className="rounded-full border border-emerald-700/50 px-1.5 text-emerald-700">AI</span> from {saved} · {citationCount(md ?? '')} citations kept
          </>
        ) : (
          summary && <span>edited {ago(new Date(Number(summary.updated_ms)).toISOString())}</span>
        )}
        {outOfSpace && (
          <span
            className="rounded-md border border-border-subtle bg-layer-2 px-1.5 text-fg-secondary"
            title={`Outside ${activeLens.name}`}
            data-testid="out-of-space-badge"
          >
            {summary?.project ?? 'Unfiled'}
          </span>
        )}
        {kind === 'meeting_note' && <span className="rounded-md bg-layer-2 px-1.5 text-fg-secondary">meeting note</span>}
        {kind === 'board' && <span className="rounded-md bg-layer-2 px-1.5 text-fg-secondary">board</span>}
        {context?.status === 'truncated' && <span className="rounded-full border border-warning-border/50 px-1.5 text-warning">truncated</span>}
        {context?.status === 'omitted' && <span className="rounded-full border border-border-subtle px-1.5">omitted</span>}
      </span>
    </>
  )
}
