// 59 §7.3: what the note page remembers about its floating chat composer — open (expanded) and the last
// session it talked in — per note. `localStorage` + zustand like `meeting-settings.ts`; nothing is pinned server-side.

import { create } from 'zustand'

const KEY = 'note-chat'

export type NoteChat = { open: boolean; session: string | null }

type Saved = Record<string, NoteChat>

type Store = {
  notes: Saved
  set(note: string, patch: Partial<NoteChat>): void
}

function load(): Saved {
  try {
    return JSON.parse(localStorage.getItem(KEY) ?? '{}') as Saved
  } catch {
    return {}
  }
}

/** 143 D9: a note the user never touched opens with the composer expanded; a saved `open: false` wins through `set`'s merge. */
export const EMPTY: NoteChat = { open: true, session: null }

export const useNoteChat = create<Store>()((set, get) => ({
  notes: load(),
  set(note, patch) {
    const prev = get().notes[note]
    const next: NoteChat = {
      open: patch.open ?? prev?.open ?? EMPTY.open,
      session: patch.session !== undefined ? patch.session : (prev?.session ?? EMPTY.session),
    }
    const notes = { ...get().notes, [note]: next }
    localStorage.setItem(KEY, JSON.stringify(notes))
    set({ notes })
  },
}))
