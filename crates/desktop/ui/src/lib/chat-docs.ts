// Document dashes above the composer (Notes, Boards, Whiteboards, Decks, Notebooks):
// every document touched in a chat's transcript (tool calls, python-runtime child calls,
// user attachments) merged with session metadata (bound whiteboards, bound notebook, titles,
// note-vs-board kind). Pure collector + memoized hook; `DocsTray` renders it.
import { useQuery } from '@tanstack/react-query'
import { useMemo, useRef } from 'react'
import { useDecksList } from '@/components/decks/useDeckLive'
import { useNotebooks } from '@/components/notebooks/useNotebooks'
import { useNotes } from '@/components/notes/useNotes'
import { useSessionWhiteboards } from '@/components/whiteboard/useSessionWhiteboards'
import { parse as parseAttach } from '@/lib/attach'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { type Entry, type ToolResult, useSessions } from '@/store/sessions'
import { DOC_DASH_KINDS, type DocAction, type DocDashKind, type SessionDoc, type SessionDocsByKind } from './chat-docs-types'

export type NoteMeta = { id: string; kind: string; title: string }
export type WhiteboardMeta = { doc: string; title: string }
export type NamedMeta = { id: string; title: string }
export type NotebookMeta = NamedMeta | { doc: NamedMeta }

export type SessionDocMeta = {
  /** Notes and boards known to the client (from `useNotes()`), used for titles and note-vs-board disambiguation. */
  notes?: ReadonlyMap<string, NoteMeta> | readonly NoteMeta[]
  /** Whiteboards associated with the session (from `useSessionWhiteboards(session)`). */
  whiteboards?: readonly WhiteboardMeta[]
  /** Decks known to the client (from `useDecksList()`), used for title resolution. */
  decks?: ReadonlyMap<string, NamedMeta> | readonly NamedMeta[]
  /** Notebooks known to the client (from `useNotebooks()`), used for title resolution. */
  notebooks?: ReadonlyMap<string, NotebookMeta> | readonly NotebookMeta[]
  /** Notebook id bound to the session (`SessionSummary.notebook`). */
  boundNotebook?: string | null
}

const ACTION_RANK: Record<DocAction, number> = {
  opened: 1,
  edited: 2,
  created: 3,
}

const EMPTY_DOCS: SessionDocsByKind = {
  note: [],
  board: [],
  whiteboard: [],
  deck: [],
  notebook: [],
}

const EMPTY_ENTRIES: readonly Entry[] = []

function emptySessionDocs(): SessionDocsByKind {
  return {
    note: [],
    board: [],
    whiteboard: [],
    deck: [],
    notebook: [],
  }
}

type RawKind = DocDashKind | 'note_or_board'

type RawTouch = {
  kind: RawKind
  id: string
  action: DocAction
  title?: string
  entryId: string
  at?: number
}

// ---- Tool argument & output parsing ---------------------------------------------------------------------------------

const NOTE_EDIT_TOOLS = new Set(['doc_insert', 'doc_replace', 'doc_delete', 'doc_move'])
const WB_EDIT_TOOLS = new Set(['wb_place', 'wb_update', 'wb_link', 'wb_frame', 'wb_dim', 'wb_remove', 'wb_resolve'])
const DECK_EDIT_TOOLS = new Set([
  'deck_section_add',
  'deck_section_patch',
  'deck_section_move',
  'deck_section_archive',
  'deck_section_delete',
  'deck_script_propose',
  'deck_archived_purge',
])
const DECK_OPEN_TOOLS = new Set([
  'deck_read',
  'deck_render',
  'deck_focus',
  'deck_runtime',
  'deck_interact',
  'deck_script_check',
  'deck_script_read',
  'deck_script_run',
  'show_deck',
])

const DOC_CREATED_RE = /\bcreated\s+(note|board)\s+([^\s()]+)/
const NOTE_LINK_RE = /theuth:\/\/notes\/([^\s)#?]+)/
const NOTE_RECEIPT_RE = /^note view opened · (.*) · tile note:([^\s]+)$/m

const WB_CREATED_RE = /^created whiteboard ("(?:[^"\\]|\\.)*") ([^\s]+)(?:\s|$)/m
const WB_SHOWN_RE = /^opened whiteboard ("(?:[^"\\]|\\.)*")$/m
const WB_LINK_RE = /theuth:\/\/whiteboards\/([^\s)#?]+)/

const DECK_CREATED_RE = /Created Deck "((?:[^"\\]|\\.)*)" \(([^)\s]+)\)/
const DECK_LINK_RE = /(?:theuth:\/\/|\/)decks\/([^\s)#?/]+)/

const NB_CREATED_RE = /\bcreated\s+notebook\s+([^\s()]+)/
const NB_LINK_RE = /theuth:\/\/notebooks\/([^\s)#?]+)/
const NB_PATH_RE = /^\/notebooks\/([^/?#]+)/

const VIEW_RECEIPT_RE = /^view (?:opened|reused) · (.*) · (\/\S*) · tile \S+$/m
const VIEW_LEGACY_RE = /^(?:Opened|Reused) (.*) \((\/\S*)\) in pane \S+$/m

function parseArgs(raw: unknown): Record<string, unknown> {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw as Record<string, unknown>
  if (typeof raw === 'string') {
    try {
      const parsed: unknown = JSON.parse(raw)
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) return parsed as Record<string, unknown>
    } catch {
      return {}
    }
  }
  return {}
}

function strArg(args: Record<string, unknown>, key: string): string | undefined {
  const v = args[key]
  return typeof v === 'string' && v.trim() !== '' ? v.trim() : undefined
}

function titleArg(args: Record<string, unknown>, key = 'title'): string | undefined {
  const v = args[key]
  return typeof v === 'string' && v.trim() !== '' ? v : undefined
}

function unquote(s: string): string {
  try {
    const v: unknown = JSON.parse(s)
    return typeof v === 'string' ? v : s
  } catch {
    return s.slice(1, -1)
  }
}

function unescapeQuotes(s: string): string {
  return s.replace(/\\(.)/g, '$1')
}

function safeDecode(s: string): string {
  try {
    return decodeURIComponent(s)
  } catch {
    return s
  }
}

function normalizeDeckId(raw: string): string {
  let s = raw.trim()
  if (s.startsWith('theuth://decks/')) s = s.slice('theuth://decks/'.length)
  else if (s.startsWith('/decks/')) s = s.slice('/decks/'.length)
  const cut = s.search(/[?#]/)
  if (cut >= 0) s = s.slice(0, cut)
  return safeDecode(s)
}

function parseJsonObject(text: string): Record<string, unknown> | null {
  const trimmed = text.trim()
  if (!trimmed.startsWith('{')) return null
  try {
    const v: unknown = JSON.parse(trimmed)
    return v && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null
  } catch {
    return null
  }
}

function classifyDocTarget(doc: string, action: DocAction): { kind: RawKind; id: string; action: DocAction } | null {
  const trimmed = doc.trim()
  if (!trimmed) return null
  if (trimmed.startsWith('knowledge:') || trimmed.startsWith('source:') || trimmed.startsWith('meeting:')) return null
  if (trimmed.startsWith('notebook:')) {
    const id = trimmed.slice('notebook:'.length).trim()
    return id ? { kind: 'notebook', id, action: 'opened' } : null
  }
  return { kind: 'note_or_board', id: trimmed, action }
}

function extractWhiteboardCreated(result: unknown): { id?: string; title?: string } {
  const res = result as { output?: string; structured?: unknown } | undefined
  if (res?.structured && typeof res.structured === 'object' && !Array.isArray(res.structured)) {
    const st = res.structured as Record<string, unknown>
    const id = strArg(st, 'whiteboard') ?? strArg(st, 'doc') ?? strArg(st, 'id')
    if (id) return { id, title: titleArg(st) }
  }
  const output = res?.output ?? ''
  if (!output) return {}
  const created = WB_CREATED_RE.exec(output)
  if (created) return { id: created[2], title: unquote(created[1]!) }
  const link = WB_LINK_RE.exec(output)
  if (link) return { id: link[1] }
  const json = parseJsonObject(output)
  if (json) {
    const id = strArg(json, 'whiteboard') ?? strArg(json, 'doc') ?? strArg(json, 'id')
    if (id) return { id, title: titleArg(json) }
  }
  return {}
}

function extractEntryTouches(e: Entry): RawTouch[] {
  if (e.kind === 'user') {
    const { refs } = parseAttach(e.text)
    if (refs.length === 0) return []
    const out: RawTouch[] = []
    for (const ref of refs) {
      if (ref.kind === 'note') {
        const classified = classifyDocTarget(ref.id, 'opened')
        if (classified) {
          out.push({
            ...classified,
            title: ref.title || undefined,
            entryId: e.id,
            at: e.at,
          })
        }
      } else if (ref.kind === 'whiteboard' || ref.kind === 'notebook') {
        if (ref.id) {
          out.push({
            kind: ref.kind,
            id: ref.id,
            action: 'opened',
            title: ref.title || undefined,
            entryId: e.id,
            at: e.at,
          })
        }
      }
    }
    return out
  }

  if (e.kind !== 'tool') return []
  if (e.result?.isError) return []

  const args = parseArgs(e.args)
  const output = e.result?.output ?? ''
  const name = e.name
  const at = e.at ?? e.finishedAt ?? e.startedAt
  const out: RawTouch[] = []

  const push = (kind: RawKind, id: string | undefined, action: DocAction, title?: string) => {
    if (!id) return
    out.push({ kind, id, action, title: title || undefined, entryId: e.id, at })
  }

  if (name === 'doc_create') {
    const m = DOC_CREATED_RE.exec(output)
    const id = m?.[2] ?? NOTE_LINK_RE.exec(output)?.[1]
    const kind: DocDashKind = args.kind === 'board' || m?.[1] === 'board' ? 'board' : 'note'
    push(kind, id, 'created', titleArg(args))
    const nb = strArg(args, 'notebook')
    if (nb) push('notebook', nb, 'edited')
    return out
  }

  if (NOTE_EDIT_TOOLS.has(name)) {
    const doc = strArg(args, 'doc')
    if (doc) {
      const classified = classifyDocTarget(doc, 'edited')
      if (classified) push(classified.kind, classified.id, classified.action)
    }
    return out
  }

  if (name === 'doc_read' || name === 'show_note') {
    const doc = strArg(args, 'doc')
    const receipt = name === 'show_note' ? NOTE_RECEIPT_RE.exec(output) : null
    if (doc) {
      const classified = classifyDocTarget(doc, 'opened')
      if (classified) {
        push(classified.kind, classified.id, classified.action, receipt?.[1] || titleArg(args))
      }
    } else if (receipt) {
      push('note_or_board', receipt[2], 'opened', receipt[1] || titleArg(args))
    }
    return out
  }

  if (name === 'wb_create') {
    const parsed = extractWhiteboardCreated(e.result)
    push('whiteboard', parsed.id, 'created', titleArg(args) ?? parsed.title)
    return out
  }

  if (WB_EDIT_TOOLS.has(name)) {
    push('whiteboard', strArg(args, 'whiteboard'), 'edited')
    return out
  }

  if (name === 'show_whiteboard' || name === 'wb_read') {
    const argId = strArg(args, 'whiteboard')
    const linkId = WB_LINK_RE.exec(output)?.[1]
    const json = !argId && !linkId ? parseJsonObject(output) : null
    const id = argId ?? linkId ?? (json ? strArg(json, 'whiteboard') ?? strArg(json, 'doc') : undefined)
    const shown = name === 'show_whiteboard' ? WB_SHOWN_RE.exec(output) : null
    const title = (shown ? unquote(shown[1]!) : undefined) ?? titleArg(args) ?? (json ? titleArg(json) : undefined)
    push('whiteboard', id, 'opened', title)
    return out
  }

  if (name === 'deck_create') {
    const m = DECK_CREATED_RE.exec(output)
    let id = m?.[2]
    let outTitle = m ? unescapeQuotes(m[1]!) : undefined
    if (!id) {
      const link = DECK_LINK_RE.exec(output)
      if (link) id = safeDecode(link[1]!)
    }
    if (!id) {
      const json = parseJsonObject(output)
      if (json) {
        id = strArg(json, 'deck_id') ?? strArg(json, 'id')
        outTitle = outTitle ?? titleArg(json)
      }
    }
    push('deck', id ? normalizeDeckId(id) : undefined, 'created', titleArg(args) ?? outTitle)
    return out
  }

  if (DECK_EDIT_TOOLS.has(name)) {
    const rawId = strArg(args, 'deck_id')
    push('deck', rawId ? normalizeDeckId(rawId) : undefined, 'edited')
    return out
  }

  if (DECK_OPEN_TOOLS.has(name)) {
    const rawId = strArg(args, 'deck_id')
    const receipt = name === 'show_deck' ? VIEW_RECEIPT_RE.exec(output) ?? VIEW_LEGACY_RE.exec(output) : null
    let id = rawId ? normalizeDeckId(rawId) : undefined
    if (!id && receipt) {
      const link = DECK_LINK_RE.exec(receipt[2]!)
      if (link) id = safeDecode(link[1]!)
    }
    push('deck', id, 'opened', titleArg(args) ?? receipt?.[1])
    return out
  }

  if (name === 'notebook_create') {
    const m = NB_CREATED_RE.exec(output)
    let id = m?.[1] ?? NB_LINK_RE.exec(output)?.[1]
    if (!id) {
      const json = parseJsonObject(output)
      if (json) id = strArg(json, 'id') ?? strArg(json, 'notebook')
    }
    push('notebook', id, 'created', titleArg(args))
    return out
  }

  if (name === 'notebook_add' || name === 'notebook_remove') {
    push('notebook', strArg(args, 'notebook'), 'edited')
    return out
  }

  if (name === 'notebook_get') {
    push('notebook', strArg(args, 'id'), 'opened')
    return out
  }

  if (name === 'show_view') {
    const receipt = VIEW_RECEIPT_RE.exec(output) ?? VIEW_LEGACY_RE.exec(output)
    const path = strArg(args, 'path') ?? receipt?.[2]
    if (path) {
      const m = NB_PATH_RE.exec(path)
      if (m?.[1]) {
        push('notebook', safeDecode(m[1]), 'opened', titleArg(args) ?? receipt?.[1])
      }
    }
    return out
  }

  return out
}

// ---- Per-entry & per-entries WeakMap caches -------------------------------------------------------------------------

type EntryCache =
  | { kind: 'user'; text: string; at?: number; touches: RawTouch[] }
  | { kind: 'tool'; name: string; args: unknown; result: ToolResult | undefined; at?: number; touches: RawTouch[] }

const perEntry = new WeakMap<Entry, EntryCache>()
const byEntries = new WeakMap<readonly Entry[], RawTouch[]>()

function entryTouches(e: Entry): RawTouch[] {
  if (e.kind === 'user') {
    const hit = perEntry.get(e)
    if (hit && hit.kind === 'user' && hit.text === e.text && hit.at === e.at) return hit.touches
    const touches = extractEntryTouches(e)
    perEntry.set(e, { kind: 'user', text: e.text, at: e.at, touches })
    return touches
  }
  if (e.kind === 'tool') {
    const at = e.at ?? e.finishedAt ?? e.startedAt
    const hit = perEntry.get(e)
    if (hit && hit.kind === 'tool' && hit.name === e.name && hit.args === e.args && hit.result === e.result && hit.at === at) {
      return hit.touches
    }
    const touches = extractEntryTouches(e)
    perEntry.set(e, { kind: 'tool', name: e.name, args: e.args, result: e.result, at, touches })
    return touches
  }
  return []
}

function collectRawTouches(entries: readonly Entry[]): RawTouch[] {
  const cached = byEntries.get(entries)
  if (cached) return cached
  const all: RawTouch[] = []
  for (const e of entries) {
    const touches = entryTouches(e)
    for (let i = 0; i < touches.length; i++) all.push(touches[i]!)
  }
  byEntries.set(entries, all)
  return all
}

// ---- Meta normalization ---------------------------------------------------------------------------------------------

function toNoteMap(notes: SessionDocMeta['notes']): ReadonlyMap<string, NoteMeta> | null {
  if (!notes) return null
  if (notes instanceof Map) return notes
  const map = new Map<string, NoteMeta>()
  for (const item of notes as readonly NoteMeta[]) {
    if (item.id) map.set(item.id, item)
  }
  return map
}

function toNamedMap(items: ReadonlyMap<string, NamedMeta> | readonly NamedMeta[] | undefined): ReadonlyMap<string, NamedMeta> | null {
  if (!items) return null
  if (items instanceof Map) return items
  const map = new Map<string, NamedMeta>()
  for (const item of items as readonly NamedMeta[]) {
    if (item.id) map.set(item.id, item)
  }
  return map
}

function toNotebookMap(items: SessionDocMeta['notebooks']): ReadonlyMap<string, NamedMeta> | null {
  if (!items) return null
  if (items instanceof Map) {
    const map = new Map<string, NamedMeta>()
    for (const [k, v] of items) {
      const inner = 'doc' in v ? v.doc : v
      map.set(k, inner)
    }
    return map
  }
  const map = new Map<string, NamedMeta>()
  for (const item of items as readonly NotebookMeta[]) {
    const inner = 'doc' in item ? item.doc : item
    if (inner.id) map.set(inner.id, inner)
  }
  return map
}

function toWhiteboardTitleMap(whiteboards: SessionDocMeta['whiteboards']): ReadonlyMap<string, string> | null {
  if (!whiteboards || whiteboards.length === 0) return null
  const map = new Map<string, string>()
  for (const wb of whiteboards) {
    if (wb.doc && wb.title) map.set(wb.doc, wb.title)
  }
  return map
}

// ---- Pure collector -------------------------------------------------------------------------------------------------

type AccDoc = {
  kind: DocDashKind
  id: string
  transcriptTitle?: string
  action: DocAction
  entryId?: string
  at?: number
}

/**
 * Collect every document touched in `entries` plus session metadata `meta`, grouped by dash kind,
 * deduplicated per `(kind, id)` with strongest action (`created > edited > opened`) and latest
 * `entryId`/`at`, ordered newest first.
 */
export function collectSessionDocs(entries: readonly Entry[], meta?: SessionDocMeta): SessionDocsByKind {
  const raw = entries.length > 0 ? collectRawTouches(entries) : []
  const noteMap = toNoteMap(meta?.notes)
  const deckMap = toNamedMap(meta?.decks)
  const nbMap = toNotebookMap(meta?.notebooks)
  const wbTitles = toWhiteboardTitleMap(meta?.whiteboards)

  // Track ids explicitly created as boards in this transcript so subsequent `doc_insert`/`doc_read`
  // calls resolve to `board` even when `meta.notes` has not loaded yet.
  const createdBoards = new Set<string>()
  for (const t of raw) {
    if (t.kind === 'board') createdBoards.add(t.id)
  }

  const maps: Record<DocDashKind, Map<string, AccDoc>> = {
    note: new Map(),
    board: new Map(),
    whiteboard: new Map(),
    deck: new Map(),
    notebook: new Map(),
  }

  for (const t of raw) {
    const kind: DocDashKind =
      t.kind === 'note_or_board'
        ? noteMap?.get(t.id)?.kind === 'board' || createdBoards.has(t.id)
          ? 'board'
          : 'note'
        : t.kind

    const bucket = maps[kind]
    const prev = bucket.get(t.id)
    if (prev) {
      bucket.delete(t.id)
      const action = ACTION_RANK[t.action] > ACTION_RANK[prev.action] ? t.action : prev.action
      bucket.set(t.id, {
        kind,
        id: t.id,
        transcriptTitle: t.title ?? prev.transcriptTitle,
        action,
        entryId: t.entryId,
        at: t.at ?? prev.at,
      })
    } else {
      bucket.set(t.id, {
        kind,
        id: t.id,
        transcriptTitle: t.title,
        action: t.action,
        entryId: t.entryId,
        at: t.at,
      })
    }
  }

  const resolveTitle = (kind: DocDashKind, id: string, transcriptTitle?: string): string => {
    let metaTitle: string | undefined
    if (kind === 'note' || kind === 'board') metaTitle = noteMap?.get(id)?.title
    else if (kind === 'whiteboard') metaTitle = wbTitles?.get(id)
    else if (kind === 'deck') metaTitle = deckMap?.get(id)?.title
    else if (kind === 'notebook') metaTitle = nbMap?.get(id)?.title
    return (metaTitle && metaTitle.trim() ? metaTitle : undefined) ?? transcriptTitle ?? id
  }

  const toSessionDoc = (acc: AccDoc): SessionDoc => {
    const doc: SessionDoc = {
      kind: acc.kind,
      id: acc.id,
      title: resolveTitle(acc.kind, acc.id, acc.transcriptTitle),
      action: acc.action,
    }
    if (acc.entryId !== undefined) doc.entryId = acc.entryId
    if (acc.at !== undefined) doc.at = acc.at
    return doc
  }

  const out = emptySessionDocs()
  for (const kind of DOC_DASH_KINDS) {
    const list = [...maps[kind].values()].reverse().map(toSessionDoc)
    out[kind] = list
  }

  // Merge unseen whiteboards from `meta.whiteboards` as `opened`.
  if (meta?.whiteboards) {
    const seenWb = new Set(out.whiteboard.map((d) => d.id))
    for (const wb of meta.whiteboards) {
      if (!wb.doc || seenWb.has(wb.doc)) continue
      seenWb.add(wb.doc)
      out.whiteboard.push({
        kind: 'whiteboard',
        id: wb.doc,
        title: (wb.title && wb.title.trim() ? wb.title : undefined) ?? wb.doc,
        action: 'opened',
      })
    }
  }

  // Merge unseen bound notebook (`SessionSummary.notebook`) as `opened`.
  const boundNb = meta?.boundNotebook?.trim()
  if (boundNb && !maps.notebook.has(boundNb)) {
    out.notebook.push({
      kind: 'notebook',
      id: boundNb,
      title: resolveTitle('notebook', boundNb),
      action: 'opened',
    })
  }

  return out
}

// ---- Stability helpers & React hook ---------------------------------------------------------------------------------

function sameList(a: readonly SessionDoc[], b: readonly SessionDoc[]): boolean {
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!
    const y = b[i]!
    if (x.kind !== y.kind || x.id !== y.id || x.title !== y.title || x.action !== y.action || x.entryId !== y.entryId || x.at !== y.at) {
      return false
    }
  }
  return true
}

function stabilize(prev: SessionDocsByKind, next: SessionDocsByKind): SessionDocsByKind {
  let allEmpty = true
  let allSame = true
  const merged = emptySessionDocs()
  for (const kind of DOC_DASH_KINDS) {
    if (next[kind].length > 0) allEmpty = false
    if (sameList(prev[kind], next[kind])) {
      merged[kind] = prev[kind]
    } else {
      allSame = false
      merged[kind] = next[kind]
    }
  }
  if (allSame) return prev
  if (allEmpty) return EMPTY_DOCS
  return merged
}

/**
 * Reactive session documents for the composer bar, skipping 60 Hz streaming deltas while the
 * tail assistant entry is open and preserving object/array identity when nothing changed.
 */
export function useSessionDocs(session: string): SessionDocsByKind {
  const lastSession = useRef(session)
  const lastVer = useRef(-1)
  const lastTailOpen = useRef(false)
  const prevEntries = useRef<readonly Entry[]>(EMPTY_ENTRIES)
  const prevDocs = useRef<SessionDocsByKind>(EMPTY_DOCS)

  if (lastSession.current !== session) {
    lastSession.current = session
    lastVer.current = -1
    lastTailOpen.current = false
    prevEntries.current = EMPTY_ENTRIES
    prevDocs.current = EMPTY_DOCS
  }

  const entries = useSessions((s) => {
    const slice = s.sessions[session]
    const list = slice?.entries
    if (!list || list.length === 0) {
      lastVer.current = slice?.entriesVersion ?? -1
      lastTailOpen.current = false
      prevEntries.current = EMPTY_ENTRIES
      return EMPTY_ENTRIES
    }
    const ver = slice.entriesVersion
    const tail = list[list.length - 1]
    const tailOpen = tail?.kind === 'assistant' && tail.open === true
    if (tailOpen && ver === lastVer.current && lastTailOpen.current) {
      return prevEntries.current
    }
    lastVer.current = ver
    lastTailOpen.current = tailOpen
    prevEntries.current = list
    return list
  })

  const notesData = useNotes().data
  const whiteboards = useSessionWhiteboards(session)
  const canDecks = useQuerySupport(['deck_list'])
  const decksData = useDecksList(50, canDecks).data
  const notebooksData = useNotebooks().data
  const canSessions = useQuerySupport(['list_sessions'])
  const api = useApi()
  const boundNotebook =
    useQuery({
      enabled: canSessions,
      queryKey: queryKeys.sessions,
      queryFn: () => api.list_sessions(),
      select: (rows) => rows.find((r) => r.id === session)?.notebook ?? null,
    }).data ?? null

  const noteMap = useMemo(() => {
    if (!notesData || notesData.length === 0) return undefined
    const m = new Map<string, NoteMeta>()
    for (const d of notesData) m.set(d.id, { id: d.id, kind: d.kind, title: d.title })
    return m
  }, [notesData])

  const deckMap = useMemo(() => {
    if (!decksData || decksData.length === 0) return undefined
    const m = new Map<string, NamedMeta>()
    for (const d of decksData) m.set(d.id, { id: d.id, title: d.title })
    return m
  }, [decksData])

  const notebookMap = useMemo(() => {
    if (!notebooksData || notebooksData.length === 0) return undefined
    const m = new Map<string, NamedMeta>()
    for (const n of notebooksData) m.set(n.doc.id, { id: n.doc.id, title: n.doc.title })
    return m
  }, [notebooksData])

  return useMemo(() => {
    const next = collectSessionDocs(entries, {
      notes: noteMap,
      whiteboards,
      decks: deckMap,
      notebooks: notebookMap,
      boundNotebook,
    })
    const stable = stabilize(prevDocs.current, next)
    prevDocs.current = stable
    return stable
  }, [entries, noteMap, whiteboards, deckMap, notebookMap, boundNotebook])
}

export type { DocAction, DocDashKind, SessionDoc, SessionDocsByKind }
