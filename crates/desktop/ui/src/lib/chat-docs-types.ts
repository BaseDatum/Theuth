/**
 * Contract for the document dashes on the bar above the composer (Notes, Boards, Whiteboards, Decks, Notebooks).
 * Written by the orchestrator; lane A implements `chat-docs.ts`, lane B renders `DocsTray.tsx`. Do not change shapes
 * without both lanes.
 */
export type DocDashKind = 'note' | 'board' | 'whiteboard' | 'deck' | 'notebook'

/** Dash order on the bar, left to right, after the Links dash. */
export const DOC_DASH_KINDS: readonly DocDashKind[] = ['note', 'board', 'whiteboard', 'deck', 'notebook']

/** What the session did to the document, strongest wins: created > edited > opened. */
export type DocAction = 'created' | 'edited' | 'opened'

export type SessionDoc = {
  kind: DocDashKind
  id: string
  /** Resolved title, or the id when no title is known yet. */
  title: string
  action: DocAction
  /** Entry id of the latest transcript entry that touched it (for jump-to-message), when known. */
  entryId?: string
  /** Epoch ms of the latest touch, when known. */
  at?: number
}

/** Every kind always present (empty array at zero); items newest first. */
export type SessionDocsByKind = Record<DocDashKind, SessionDoc[]>
