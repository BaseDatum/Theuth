// Where the left sidebar was left: which chat-list groups are folded, whether Archived is open, which subagent trees were
// expanded past their cap, and the scroll offset. On a phone the sidebar is a Sheet that unmounts on every close, so
// this state lives here, not in the components; it also survives a relaunch (localStorage). The active Space is already
// global (`usePanes.activeWorkspaceId`) and the sidebar has no other drill-in level, so it is not repeated here.
// Selection mode and confirm dialogs are deliberately not remembered.

import { create } from 'zustand'

const KEY = 'ui.sidebar-memory'
/** Most ids kept per set; the oldest drop first, so ids of deleted projects/sessions age out. */
export const MEMORY_CAP = 200
const ID_MAX = 256
const SCROLL_SAVE_MS = 300

export type SidebarMemory = {
  /** Project keys folded in the chat list (`''` = the Ungrouped bucket); oldest first. */
  folded: readonly string[]
  archivedOpen: boolean
  /** Subagent parents whose tree shows every child instead of the capped few; oldest first. */
  branches: readonly string[]
  /** The sidebar scroller's offset, valid only for the Space it was measured in. */
  scroll: { space: string; top: number } | null
}

type SidebarMemoryStore = SidebarMemory & {
  toggleFolded(key: string): void
  unfold(key: string): void
  toggleArchived(): void
  toggleBranch(parent: string): void
  setScroll(space: string, top: number): void
  /** Write any pending scroll offset now (the sidebar is closing, or the page is going away). */
  flush(): void
}

const empty: SidebarMemory = { folded: [], archivedOpen: false, branches: [], scroll: null }

const ids = (v: unknown): string[] => {
  if (!Array.isArray(v)) return []
  const out: string[] = []
  for (const x of v) if (typeof x === 'string' && x.length <= ID_MAX && x !== '__proto__' && !out.includes(x)) out.push(x)
  return out.slice(-MEMORY_CAP)
}

/** Parse the persisted document. Malformed JSON, wrong shapes and unknown keys fall back to the empty memory per field. */
export function parseSidebarMemory(raw: string | null | undefined): SidebarMemory {
  if (!raw) return empty
  try {
    const p: unknown = JSON.parse(raw)
    if (!p || typeof p !== 'object' || Array.isArray(p)) return empty
    const o = p as Record<string, unknown>
    const s = o.scroll
    const scroll =
      s && typeof s === 'object' && typeof (s as { space?: unknown }).space === 'string' && (s as { space: string }).space.length <= ID_MAX && Number.isFinite((s as { top?: unknown }).top) && (s as { top: number }).top >= 0
        ? { space: (s as { space: string }).space, top: Math.round((s as { top: number }).top) }
        : null
    return { folded: ids(o.folded), archivedOpen: o.archivedOpen === true, branches: ids(o.branches), scroll }
  } catch {
    return empty
  }
}

function readStored(): SidebarMemory {
  try {
    return parseSidebarMemory(globalThis.localStorage?.getItem(KEY))
  } catch {
    return empty
  }
}

/** `key` flipped in `list`: removed if present, else appended (newest last, capped). */
export function toggleIn(list: readonly string[], key: string): string[] {
  return list.includes(key) ? list.filter((k) => k !== key) : [...list, key].slice(-MEMORY_CAP)
}

let timer: ReturnType<typeof setTimeout> | undefined

function write(): void {
  clearTimeout(timer)
  timer = undefined
  const { folded, archivedOpen, branches, scroll } = useSidebarMemory.getState()
  try {
    globalThis.localStorage?.setItem(KEY, JSON.stringify({ folded, archivedOpen, branches, scroll }))
  } catch {
    // Ignore storage write errors (quota, private browsing).
  }
}

export const useSidebarMemory = create<SidebarMemoryStore>()((set) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  ...readStored(),
  toggleFolded(key) {
    set((s) => ({ folded: toggleIn(s.folded, key) }))
    write()
  },
  unfold(key) {
    set((s) => ({ folded: s.folded.filter((k) => k !== key) }))
    write()
  },
  toggleArchived() {
    set((s) => ({ archivedOpen: !s.archivedOpen }))
    write()
  },
  toggleBranch(parent) {
    set((s) => ({ branches: toggleIn(s.branches, parent) }))
    write()
  },
  setScroll(space, top) {
    const t = Math.max(0, Math.round(top))
    const cur = useSidebarMemory.getState().scroll
    if (cur?.space === space && cur.top === t) return
    set({ scroll: { space, top: t } })
    // A scroll fires at frame rate: memory is exact at once, the disk write follows when it settles.
    clearTimeout(timer)
    timer = setTimeout(write, SCROLL_SAVE_MS)
  },
  flush() {
    if (timer !== undefined) write()
  },
}))

globalThis.addEventListener?.('storage', (e: StorageEvent) => {
  if (e.key === KEY) useSidebarMemory.setState(parseSidebarMemory(e.newValue))
  else if (e.key === null) useSidebarMemory.setState(empty)
})
globalThis.addEventListener?.('pagehide', () => useSidebarMemory.getState().flush())
