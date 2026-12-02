import type { BlockNoteEditor } from '@blocknote/core'
import { SuggestionMenuController, type SuggestionMenuProps } from '@blocknote/react'
import { useQueryClient } from '@tanstack/react-query'
import { FilePlus2, LayoutPanelTop, StickyNote } from 'lucide-react'
import type { Transaction } from 'prosemirror-state'
import { type JSX, useCallback, useEffect, useRef } from 'react'
import { cn } from 'cn'
import { createNote } from '@/components/notes/create'
import { useNotes } from '@/components/notes/useNotes'
import { ago } from '@/components/sidebar/AgentTree'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'

const DEFAULT_LIMIT = 15

export type NoteLinkItem =
  | {
      readonly kind: 'note'
      readonly id: string
      readonly title: string
      readonly docKind: DocSummary['kind']
      readonly project: string | null
      readonly updatedMs: number | bigint
    }
  | {
      readonly kind: 'create'
      readonly id: '__create__'
      /** Trimmed query to title the new note with, or `""` for a default Untitled note. */
      readonly title: string
    }

/** Build the canonical internal link href for a note (`Editor.tsx` routes clicks on `theuth://notes/<id>`). */
export function noteLinkHref(id: string): string {
  return `theuth://notes/${id}`
}

/**
 * Inline content payload inserted when a note link is picked:
 * an inline link `[title](theuth://notes/<id>)` followed by an unlinked trailing space.
 */
export function buildNoteLinkContent(title: string, id: string) {
  const label = title.trim() || 'Untitled'
  return [
    {
      type: 'link' as const,
      href: noteLinkHref(id),
      content: label,
    },
    {
      type: 'text' as const,
      text: ' ',
      styles: {},
    },
  ]
}

/**
 * Guard for `SuggestionMenuController`'s `shouldOpen`: prevent `[[` from triggering inside code
 * blocks (e.g. bash `[[ -f ... ]]` or indexing `a[[0]]`) or the YAML frontmatter block.
 */
export function shouldOpenNoteLinks(tr: Pick<Transaction, 'selection'>): boolean {
  const { $from } = tr.selection
  for (let d = $from.depth; d > 0; d--) {
    const name = $from.node(d).type.name
    if (name === 'codeBlock' || name === 'frontmatter') return false
  }
  return true
}

/** Score how strongly a note matches a normalized (trimmed, lowercased) query; lower is better, `null` = no match. */
function matchRank(note: Pick<DocSummary, 'title' | 'project'>, q: string): number | null {
  const title = (note.title || 'Untitled').toLowerCase()
  if (title === q) return 0
  if (title.startsWith(q)) return 1
  const words = title.split(/[\s\-_/]+/)
  if (words.some((w) => w.startsWith(q))) return 2
  if (title.includes(q)) return 3
  if (note.project && note.project.toLowerCase().includes(q)) return 4
  return null
}

/**
 * Filter and rank candidate notes for `[[` autocomplete:
 * - Excludes `currentNoteId`.
 * - Empty query: most recently updated first.
 * - Non-empty query: ranked by title/project match quality, breaking ties by most recently updated.
 */
export function filterNoteLinkCandidates(
  notes: readonly DocSummary[],
  query: string,
  currentNoteId?: string | null,
  limit = DEFAULT_LIMIT,
): DocSummary[] {
  const q = query.trim().toLowerCase()
  const eligible = currentNoteId ? notes.filter((n) => n.id !== currentNoteId) : [...notes]

  if (!q) {
    return eligible
      .sort((a, b) => Number(b.updated_ms) - Number(a.updated_ms))
      .slice(0, limit)
  }

  const scored: Array<{ note: DocSummary; rank: number }> = []
  for (const note of eligible) {
    const rank = matchRank(note, q)
    if (rank !== null) scored.push({ note, rank })
  }

  scored.sort((a, b) => {
    if (a.rank !== b.rank) return a.rank - b.rank
    return Number(b.note.updated_ms) - Number(a.note.updated_ms)
  })

  return scored.slice(0, limit).map((s) => s.note)
}

/**
 * Build the complete menu item list: matched existing notes followed by a final
 * `"Create note “<query>”"` action whenever `query` is non-empty (or when no notes exist yet).
 */
export function buildNoteLinkItems(
  notes: readonly DocSummary[],
  query: string,
  currentNoteId?: string | null,
  limit = DEFAULT_LIMIT,
): NoteLinkItem[] {
  const matched = filterNoteLinkCandidates(notes, query, currentNoteId, limit)
  const items: NoteLinkItem[] = matched.map((n) => ({
    kind: 'note',
    id: n.id,
    title: n.title || 'Untitled',
    docKind: n.kind,
    project: n.project ?? null,
    updatedMs: n.updated_ms,
  }))

  const trimmed = query.trim()
  if (trimmed.length > 0 || items.length === 0) {
    items.push({
      kind: 'create',
      id: '__create__',
      title: trimmed,
    })
  }

  return items
}

/** Format a note's `updated_ms` timestamp as a compact relative age (`3m`, `2h`, `5d`). */
export function formatNoteRelativeDate(updatedMs: number | bigint, now = Date.now()): string {
  const ms = Number(updatedMs)
  if (!Number.isFinite(ms) || ms <= 0) return ''
  return ago(new Date(ms).toISOString(), now)
}

/** Menu item label for the create action (`Create note “<query>”` or `Create new note`). */
export function createNoteItemLabel(query: string): string {
  const trimmed = query.trim()
  return trimmed ? `Create note “${trimmed}”` : 'Create new note'
}

/** Resolve the project to file a newly created note under: explicit prop, else the current note's project. */
export function resolveCreatedNoteProject(
  explicitProject: string | null | undefined,
  notes: readonly Pick<DocSummary, 'id' | 'project'>[],
  currentNoteId?: string | null,
): string | null {
  if (explicitProject !== undefined && explicitProject !== null) return explicitProject
  if (!currentNoteId) return null
  return notes.find((n) => n.id === currentNoteId)?.project ?? null
}

/** Insert a note link followed by a trailing space into the editor and restore focus. */
export function insertNoteLink(editor: BlockNoteEditor<any, any, any>, title: string, id: string): void {
  editor.insertInlineContent(buildNoteLinkContent(title, id))
  editor.focus()
}

/** Custom suggestion menu list for `[[` note links with icons, relative timestamps, and create footer. */
function NoteLinkMenu({ items, loadingState, selectedIndex, onItemClick }: SuggestionMenuProps<NoteLinkItem>) {
  const listRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (selectedIndex === undefined || !listRef.current) return
    const active = listRef.current.querySelector<HTMLElement>(`#bn-suggestion-menu-item-${selectedIndex}`)
    active?.scrollIntoView({ block: 'nearest' })
  }, [selectedIndex])

  const hasNotes = items.some((i) => i.kind === 'note')

  return (
    <div
      ref={listRef}
      id="bn-suggestion-menu"
      role="listbox"
      aria-label="Link to note"
      className={cn(
        'z-50 max-h-72 w-72 overflow-y-auto rounded-xl border border-[var(--border-default)]',
        'bg-[var(--bg-elevated)] p-1 text-[var(--fg-primary)] shadow-lg',
      )}
    >
      {items.length === 0 && loadingState === 'loaded' && (
        <div className="px-2.5 py-2 text-xs text-[var(--fg-tertiary)]">No matching notes</div>
      )}

      {items.map((item, i) => {
        const selected = i === selectedIndex
        const isCreate = item.kind === 'create'
        const showDivider = isCreate && hasNotes
        const rel = item.kind === 'note' ? formatNoteRelativeDate(item.updatedMs) : ''

        return (
          <div key={item.id}>
            {showDivider && <div className="my-1 border-t border-[var(--border-subtle)]" role="separator" />}
            <button
              type="button"
              id={`bn-suggestion-menu-item-${i}`}
              role="option"
              aria-selected={selected}
              onMouseDown={(e) => {
                // Keep ProseMirror selection intact before BlockNote's click handler runs.
                e.preventDefault()
              }}
              onClick={() => onItemClick?.(item)}
              className={cn(
                'flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors outline-none',
                selected
                  ? 'bg-[var(--bg-layer-2)] text-[var(--fg-primary)]'
                  : 'text-[var(--fg-primary)] hover:bg-[var(--bg-layer-2)]/70',
              )}
            >
              {isCreate ? (
                <FilePlus2 aria-hidden="true" className="size-3.5 shrink-0 text-[var(--fg-accent)]" />
              ) : item.docKind === 'board' ? (
                <LayoutPanelTop aria-hidden="true" className="size-3.5 shrink-0 text-[var(--fg-tertiary)]" />
              ) : (
                <StickyNote aria-hidden="true" className="size-3.5 shrink-0 text-[var(--fg-tertiary)]" />
              )}

              <span className={cn('min-w-0 flex-1 truncate', isCreate && 'font-medium text-[var(--fg-accent)]')}>
                {isCreate ? createNoteItemLabel(item.title) : item.title}
              </span>

              {item.kind === 'note' && item.project && (
                <span className="max-w-20 shrink-0 truncate rounded bg-[var(--bg-layer-2)] px-1.5 py-0.5 text-[10px] text-[var(--fg-secondary)]">
                  {item.project}
                </span>
              )}

              {rel && (
                <span className="shrink-0 font-mono text-[10px] tabular-nums text-[var(--fg-tertiary)]">
                  {rel}
                </span>
              )}
            </button>
          </div>
        )
      })}
    </div>
  )
}

export interface NoteLinkSuggestionsProps {
  editor: BlockNoteEditor<any, any, any>
  currentNoteId?: string | null
  /** Optional project to file notes created via `"Create note …"` under. */
  project?: string | null
}

/**
 * Wiki-style `[[` note link autocomplete controller for BlockNote (`0.54.2` natively supports
 * multi-character triggers and removes both `[` characters plus the typed query on pick).
 *
 * Renders inside `<BlockNoteView>` alongside the `/` `SuggestionMenuController`.
 */
export function NoteLinkSuggestions({
  editor,
  currentNoteId,
  project = null,
}: NoteLinkSuggestionsProps): JSX.Element {
  const api = useApi()
  const qc = useQueryClient()
  const notesQuery = useNotes()
  const notesRef = useRef<readonly DocSummary[]>(notesQuery.data ?? [])
  notesRef.current = notesQuery.data ?? []

  const getItems = useCallback(
    async (query: string): Promise<NoteLinkItem[]> =>
      buildNoteLinkItems(notesRef.current, query, currentNoteId),
    [currentNoteId],
  )

  const handleItemClick = useCallback(
    (item: NoteLinkItem) => {
      if (item.kind === 'note') {
        insertNoteLink(editor, item.title, item.id)
        return
      }

      const desiredTitle = item.title.trim()
      const targetProject = resolveCreatedNoteProject(project, notesRef.current, currentNoteId)
      void (async () => {
        try {
          const created = await createNote(api, qc, notesRef.current, targetProject)
          const linkTitle = desiredTitle || created.title || 'Untitled'
          insertNoteLink(editor, linkTitle, created.id)

          if (desiredTitle && desiredTitle !== created.title) {
            try {
              await api.doc_rename(created.id, desiredTitle)
              qc.setQueryData<DocSummary[]>(queryKeys.notes, (rows = []) =>
                rows.map((r) => (r.id === created.id ? { ...r, title: desiredTitle } : r)),
              )
            } catch (err) {
              toast.error(err instanceof Error ? err.message : 'Failed to rename new note')
            }
          }
        } catch (err) {
          toast.error(err instanceof Error ? err.message : 'Failed to create note')
        }
      })()
    },
    [api, currentNoteId, editor, project, qc],
  )

  return (
    <SuggestionMenuController
      triggerCharacter="[["
      shouldOpen={shouldOpenNoteLinks}
      getItems={getItems}
      suggestionMenuComponent={NoteLinkMenu}
      onItemClick={handleItemClick}
    />
  )
}
