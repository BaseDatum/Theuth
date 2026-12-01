import type { Entry } from '@/store/sessions'
import type { DocDashKind, SessionDoc, SessionDocsByKind } from './chat-docs-types'

export type NoteMeta = { id: string; kind: 'note' | 'board'; title: string }
export type WhiteboardMeta = { doc: string; title: string }
export type NamedMeta = { id: string; title: string }

export type SessionDocMeta = {
  /** Notes and boards known to the client (from `useNotes()`), used for titles and note-vs-board disambiguation. */
  notes?: ReadonlyMap<string, NoteMeta> | readonly NoteMeta[]
  /** Whiteboards associated with the session (from `useSessionWhiteboards(session)`). */
  whiteboards?: readonly WhiteboardMeta[]
  /** Decks known to the client, used for title resolution. */
  decks?: ReadonlyMap<string, NamedMeta> | readonly NamedMeta[]
  /** Notebooks known to the client, used for title resolution. */
  notebooks?: ReadonlyMap<string, NamedMeta> | readonly NamedMeta[]
  /** Notebook id bound to the session (`SessionSummary.notebook`). */
  boundNotebook?: string | null
}

const EMPTY_DOCS: SessionDocsByKind = {
  note: [],
  board: [],
  whiteboard: [],
  deck: [],
  notebook: [],
}

export function emptySessionDocs(): SessionDocsByKind {
  return {
    note: [],
    board: [],
    whiteboard: [],
    deck: [],
    notebook: [],
  }
}

export function collectSessionDocs(_entries: readonly Entry[], _meta?: SessionDocMeta): SessionDocsByKind {
  return emptySessionDocs()
}

export function useSessionDocs(_session: string): SessionDocsByKind {
  return EMPTY_DOCS
}

export type { DocDashKind, SessionDoc, SessionDocsByKind }
