// 118: what the Tasks board remembers between visits. Filters per device (localStorage; the URL stays the source of
// truth while the board is open), the horizontal position and the last opened card per window (module memory, gone
// on reload). Pure functions, no React, so the rules are unit-tested in node.

import type { TaskState } from "@/rpc/bindings/method.roster.output"
import { STATES } from './helpers'

/** Board filters live in the URL so a board survives reload and can be linked. `project: ''` = all projects. */
export type BoardView = 'board' | 'list'
export type BoardSearch = { project?: string; agent?: string; engine?: string; machine?: string; state?: TaskState; cancelled?: boolean; view?: BoardView }

/** The one set of rules behind the route's `validateSearch` and `recallBoard`: known keys, no empty agent/node, a real state. */
export function parseBoardSearch(s: Record<string, unknown>): BoardSearch {
  return {
    ...(typeof s.project === 'string' && { project: s.project }),
    ...(typeof s.agent === 'string' && s.agent !== '' && { agent: s.agent }),
    ...(typeof s.engine === 'string' && s.engine !== '' && { engine: s.engine }),
    ...(typeof s.machine === 'string' && s.machine !== '' && { machine: s.machine }),
    ...(typeof s.state === 'string' && (STATES as readonly string[]).includes(s.state) && { state: s.state as TaskState }),
    ...(s.cancelled === true && { cancelled: true }),
    ...((s.view === 'board' || s.view === 'list') && { view: s.view }),
  }
}

/**
 * Board or list: the URL's choice, else the remembered one, else the list on a phone (the board's 64 rem of columns is
 * no use there) and the board everywhere else. Only an explicit toggle is remembered, so a phone first visit stays
 * "unsaved" and a later desktop visit with no choice still opens the board.
 */
export const resolveView = (search: BoardSearch, recalled: BoardSearch, isPhone: boolean): BoardView =>
  search.view ?? recalled.view ?? (isPhone ? 'list' : 'board')

export const BOARD_KEY = 'theuth_tasks_board'

/** Storage key scoped by Space id (`main` / omitted keeps `BOARD_KEY` so existing devices stay compatible). */
export const boardStorageKey = (spaceId?: string | null): string =>
  spaceId && spaceId !== 'main' ? `${BOARD_KEY}:${spaceId}` : BOARD_KEY

/** The slice of Web Storage the board uses; tests pass a Map-backed one. */
export type BoardStore = { getItem(key: string): string | null; setItem(key: string, value: string): void }

const device = (): BoardStore | null => {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

/** Keep the board's RAW URL search per Space: `{}` is a legitimate "no filters" and a never-picked project stays "first project". */
export function rememberBoard(search: BoardSearch, storage = device(), spaceId?: string | null): void {
  try {
    storage?.setItem(boardStorageKey(spaceId), JSON.stringify(search))
  } catch {
    // Private mode or a full quota: the board simply forgets.
  }
}

/** The remembered filters for `spaceId`, re-validated by `parseBoardSearch`; `{}` for anything missing or unreadable. */
export function recallBoard(storage = device(), spaceId?: string | null): BoardSearch {
  try {
    const raw = storage?.getItem(boardStorageKey(spaceId))
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    return parsed !== null && typeof parsed === 'object' && !Array.isArray(parsed) ? parseBoardSearch(parsed as Record<string, unknown>) : {}
  } catch {
    return {}
  }
}

/** The router's `beforeLoad` cause: a new match, the same match with other search/params, or a hover preload. */
export type EntryCause = 'preload' | 'enter' | 'stay'

/**
 * Where a bare entry to `/tasks` should land: the remembered filters when the board is being ENTERED with no search
 * of its own and there is something to restore; otherwise nowhere. Explicit entries (AgentDetail's `agent`, the Hud's
 * `state`) keep their search, in-place filter edits (`stay`) never snap back — clearing the last filter is `{}` with
 * `stay` — and preloads do not redirect. When `allowedProjects` is supplied (a non-Main Space), a remembered `project`
 * outside that Space is dropped so switching Spaces never redirects to a globally remembered project.
 */
export function boardEntryRedirect(
  cause: EntryCause,
  search: BoardSearch,
  remembered: BoardSearch,
  allowedProjects?: readonly string[] | null,
): BoardSearch | null {
  if (cause !== 'enter' || Object.keys(search).length > 0) return null
  const sanitized: BoardSearch = { ...remembered }
  if (
    allowedProjects !== undefined &&
    allowedProjects !== null &&
    sanitized.project &&
    !allowedProjects.includes(sanitized.project)
  ) {
    delete sanitized.project
  }
  return Object.keys(sanitized).length > 0 ? sanitized : null
}

// Per window, never persisted: a reload or a new window starts at the left like any fresh visit.
const boardScroll: { left: number } = { left: 0 }
let lastOpenedTask: string | null = null

export const rememberBoardScroll = (left: number): void => {
  boardScroll.left = left
}
export const recallBoardScroll = (): number => boardScroll.left
export const rememberOpenedTask = (id: string): void => {
  lastOpenedTask = id
}
/** The task page the user came from, once: the board reads it on its first render and the memory is cleared. */
export function takeOpenedTask(): string | null {
  const id = lastOpenedTask
  lastOpenedTask = null
  return id
}
