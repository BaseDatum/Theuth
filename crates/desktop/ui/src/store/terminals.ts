import { create } from 'zustand'

/** A user-created standalone node terminal (an engine shell, never a chat and never a job). */
export type UserTerminal = {
  /** Mesh id (`mesh_status.self_id` or a peer id). */
  engine: string
  /** Fresh shell id (never `"main"`), so two terminals on the same node never collide. */
  shell: string
  /** Display label the owner sees: the node name plus "terminal". */
  name: string
  /** Node display name. */
  node: string
  /** Closing this terminal's tile ends its shell (set only by Open in CLI; an ordinary New terminal outlives its tile). */
  endsOnClose?: boolean
}

/** Stable `<engine>:<shell>` identity for keys, deduping, and attach markers. */
export const terminalKey = (t: Pick<UserTerminal, 'engine' | 'shell'>): string => `${t.engine}:${t.shell}`

/** Default display label: `<node> terminal`. */
export const terminalName = (node: string): string => `${node.trim() || 'This machine'} terminal`

/** Existing route `/terminal/$engine/$shell` with `?name=` for opening a workspace pane. */
export const terminalPath = (t: Pick<UserTerminal, 'engine' | 'shell' | 'name'>): string =>
  `/terminal/${encodeURIComponent(t.engine)}/${encodeURIComponent(t.shell)}${t.name ? `?name=${encodeURIComponent(t.name)}` : ''}`

let shellSeq = 0

/** Generate a fresh shell id (never `"main"`), so two terminals on one node never collide. */
export function freshShellId(): string {
  const suffix =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 8)
      : `${Date.now().toString(36)}-${(++shellSeq).toString(36)}`
  return `term-${suffix}`
}

export const TERMINAL_SESSIONS_STORAGE_KEY = 'theuth.terminal-sessions'
const MAX_TERMINAL_SESSIONS = 100

/** Per-terminal UI preferences persisted across reloads, remounts, and workspace switches. */
export type TerminalSessionPrefs = {
  session: string | null
  collapsed: boolean
}

export const EMPTY_TERMINAL_SESSION: TerminalSessionPrefs = {
  session: null,
  collapsed: false,
}

type SavedTerminalSessions = Record<string, TerminalSessionPrefs>

function isDefaultPrefs(prefs: TerminalSessionPrefs): boolean {
  return prefs.session === null && !prefs.collapsed
}

function sanitizePrefs(raw: unknown): TerminalSessionPrefs | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const record = raw as Record<string, unknown>
  const session = typeof record.session === 'string' && record.session.length > 0 ? record.session : null
  const collapsed = Boolean(record.collapsed)
  const prefs: TerminalSessionPrefs = { session, collapsed }
  return isDefaultPrefs(prefs) ? null : prefs
}

function trimToCap(map: SavedTerminalSessions, cap = MAX_TERMINAL_SESSIONS): SavedTerminalSessions {
  const keys = Object.keys(map)
  if (keys.length <= cap) return map
  const trimmed: SavedTerminalSessions = {}
  for (const key of keys.slice(keys.length - cap)) {
    const value = map[key]
    if (value) trimmed[key] = value
  }
  return trimmed
}

function loadTerminalSessions(): SavedTerminalSessions {
  try {
    if (typeof localStorage === 'undefined') return {}
    const raw = localStorage.getItem(TERMINAL_SESSIONS_STORAGE_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: SavedTerminalSessions = {}
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!key) continue
      const prefs = sanitizePrefs(value)
      if (prefs) out[key] = prefs
    }
    return trimToCap(out)
  } catch {
    return {}
  }
}

function saveTerminalSessions(byTerminal: SavedTerminalSessions): void {
  try {
    if (typeof localStorage === 'undefined') return
    if (Object.keys(byTerminal).length === 0) {
      localStorage.removeItem(TERMINAL_SESSIONS_STORAGE_KEY)
    } else {
      localStorage.setItem(TERMINAL_SESSIONS_STORAGE_KEY, JSON.stringify(byTerminal))
    }
  } catch {
    // Ignore storage quota or private-mode failures.
  }
}

function updatePrefs(
  current: SavedTerminalSessions,
  key: string,
  patch: Partial<TerminalSessionPrefs>,
): SavedTerminalSessions {
  const prev = current[key] ?? EMPTY_TERMINAL_SESSION
  const rawSession = patch.session !== undefined ? patch.session : prev.session
  const next: TerminalSessionPrefs = {
    session: typeof rawSession === 'string' && rawSession.length > 0 ? rawSession : null,
    collapsed: patch.collapsed !== undefined ? Boolean(patch.collapsed) : prev.collapsed,
  }
  const rest: SavedTerminalSessions = {}
  for (const [k, v] of Object.entries(current)) {
    if (k !== key) rest[k] = v
  }
  if (isDefaultPrefs(next)) return rest
  rest[key] = next
  return trimToCap(rest)
}

type TerminalSessionsStore = {
  byTerminal: SavedTerminalSessions
  setSession(key: string, session: string | null): void
  setCollapsed(key: string, collapsed: boolean): void
  remove(key: string): void
  hydrate(): void
  reset(): void
}

/**
 * LocalStorage-backed store of each standalone terminal's attached chat session and collapsed
 * composer state, keyed by `terminalKey({ engine, shell })` (`${engine}:${shell}`).
 */
export const useTerminalSessions = create<TerminalSessionsStore>()((set, get) => ({
  byTerminal: loadTerminalSessions(),
  setSession: (key, session) => {
    const byTerminal = updatePrefs(get().byTerminal, key, { session })
    saveTerminalSessions(byTerminal)
    set({ byTerminal })
  },
  setCollapsed: (key, collapsed) => {
    const byTerminal = updatePrefs(get().byTerminal, key, { collapsed })
    saveTerminalSessions(byTerminal)
    set({ byTerminal })
  },
  remove: (key) => {
    const current = get().byTerminal
    if (!(key in current)) return
    const { [key]: _, ...byTerminal } = current
    saveTerminalSessions(byTerminal)
    set({ byTerminal })
  },
  hydrate: () => set({ byTerminal: loadTerminalSessions() }),
  reset: () => {
    saveTerminalSessions({})
    set({ byTerminal: {} })
  },
}))

type UserTerminalsStore = {
  terminals: UserTerminal[]
  add(terminal: UserTerminal): void
  remove(engine: string, shell: string): void
  clear(): void
}

/** Client store of user terminals created this session, shared by the sidebar and composer attach picker. */
export const useUserTerminals = create<UserTerminalsStore>()((set) => ({
  terminals: [],
  add: (terminal) =>
    set((state) => ({
      terminals: [
        terminal,
        ...state.terminals.filter((t) => !(t.engine === terminal.engine && t.shell === terminal.shell)),
      ],
    })),
  remove: (engine, shell) => {
    useTerminalSessions.getState().remove(terminalKey({ engine, shell }))
    set((state) => ({
      terminals: state.terminals.filter((t) => !(t.engine === engine && t.shell === shell)),
    }))
  },
  clear: () => set({ terminals: [] }),
}))
