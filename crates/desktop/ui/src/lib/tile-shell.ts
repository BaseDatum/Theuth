// A terminal tile whose shell ends with it: the one the sidebar's Open in CLI opens (`endsOnClose`, in the tile's
// props, so a restored layout keeps it, and on its `UserTerminal` record). Closing such a tile (its ×, a tab's close,
// ⌥⌘W, a pane closed by a layout op: every close the user makes reaches `onLeafClosed`) ends the shell with
// `shell_close`, as a standalone popout window or the iOS sheet does, and drops its record so the sidebar does not list
// a dead shell. A remount (the workspace unmounting, a layout restore, a move between panes), a layout-driven close
// (the phone layout) and a tile handed to a popout window end nothing. An ordinary New terminal is never ended here.

import type { ViewProps } from '@/components/tiles/open'
import { onLeafClosed, tileType } from '@/lib/panes'
import { useConnection } from '@/store/connection'
import { terminalKey, useUserTerminals } from '@/store/terminals'

/** `<engine>:<shell>` of every shell already ended; a second end (Stop, then the close) issues no second `shell_close`. */
const ended = new Set<string>()
/** Shells whose tile is being handed to a popout window: that tile's close must not end the shell the window shows. */
const handedOff = new Set<string>()

/** The engine and shell a `/terminal/<engine>/<shell>` tile path names, or `null`. */
function terminalOfPath(path: unknown): { engine: string; shell: string } | null {
  if (typeof path !== 'string') return null
  const m = /^\/terminal\/([^/?#]+)\/([^/?#]+)/.exec(path)
  if (!m) return null
  try {
    return { engine: decodeURIComponent(m[1]!), shell: decodeURIComponent(m[2]!) }
  } catch {
    return null
  }
}

/** End `shell` on `engine`, once; a failure (already exited, peer gone) is swallowed: the tile closes regardless. */
export async function endShell(engine: string, shell: string): Promise<void> {
  const key = terminalKey({ engine, shell })
  if (ended.has(key)) return
  ended.add(key)
  try {
    await useConnection.getState().api?.shell_close(shell, engine)
  } catch {
    // Already exited or unreachable.
  }
}

/** The tile of `shell` is about to close because a popout window takes the shell over: its close ends nothing. Returns
 * the undo for a pop-out that failed (the tile stays and keeps ending its shell when it is closed). */
export function keepShellOnClose(engine: string, shell: string): () => void {
  const key = terminalKey({ engine, shell })
  handedOff.add(key)
  return () => void handedOff.delete(key)
}

onLeafClosed((v) => {
  if (v.type !== tileType('view')) return
  const props = v.params?.props as Partial<ViewProps> | undefined
  const t = terminalOfPath(props?.path)
  if (!t) return
  const key = terminalKey(t)
  const record = useUserTerminals.getState().terminals.find((r) => terminalKey(r) === key)
  const kept = handedOff.delete(key)
  // The tile's own props say it; the record says it when a reopen from the sidebar replaced the props.
  if (!props?.endsOnClose && !record?.endsOnClose) return
  if (kept) return
  useUserTerminals.getState().remove(t.engine, t.shell)
  void endShell(t.engine, t.shell)
  return true
})
