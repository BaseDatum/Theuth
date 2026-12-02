import { afterEach, expect, test, vi } from 'vitest'
import { EMPTY, useNoteChat } from './note-chat'

afterEach(() => vi.unstubAllGlobals())

test('a note never touched opens with the composer expanded; a saved open:false wins through set', () => {
  expect(EMPTY.open).toBe(true)
  const stored: Record<string, string> = {}
  vi.stubGlobal('localStorage', { getItem: (k: string) => stored[k] ?? null, setItem: (k: string, v: string) => (stored[k] = v) })
  useNoteChat.setState({ notes: {} })
  const st = useNoteChat.getState()
  st.set('n1', { open: false })
  expect(useNoteChat.getState().notes.n1).toEqual({ open: false, session: null })
  // A later patch (the first message binds a session) keeps the user's collapse state.
  useNoteChat.getState().set('n1', { session: 's1' })
  expect(useNoteChat.getState().notes.n1).toEqual({ open: false, session: 's1' })
  expect(JSON.parse(stored['note-chat'] ?? '{}').n1.open).toBe(false)
  expect(useNoteChat.getState().notes.n2 ?? EMPTY).toMatchObject({ open: true, session: null })
})
