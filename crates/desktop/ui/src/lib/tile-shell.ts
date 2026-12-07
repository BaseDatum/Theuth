// A terminal tile whose shell ends with it: the one the sidebar's Open in CLI opens (`endsOnClose`, in the tile's
// props, so a restored layout keeps it, and on its `UserTerminal` record). Closing such a tile (its ×, a tab's close,
// ⌥⌘W, a pane closed by a layout op: every close the user makes reaches `onLeafClosed`) ends the shell with
// `shell_close`, as a standalone popout window or the iOS sheet does, and drops its record so the sidebar does not list
// a dead shell. A remount (the workspace unmounting, a layout restore, a move between panes), a layout-driven close
// (the phone layout) and a tile handed to a popout window end nothing here: the window then owns the shell (its mark
// says `ownsShell`) and ends it when it closes (`endPoppedShell`, from the main window's `popout-closed` handler). An ordinary New terminal is never ended here.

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

/** Whether closing the tile of `engine`:`shell` ends the shell: its own props say it, or the sidebar record when a
 * reopen from the sidebar replaced the props. */
export function endsShellOnClose(engine: string, shell: string, props?: { endsOnClose?: boolean }): boolean {
  if (props?.endsOnClose) return true
  const key = terminalKey({ engine, shell })
  return Boolean(useUserTerminals.getState().terminals.find((r) => terminalKey(r) === key)?.endsOnClose)
}

/** A popout window that owned its shell closed (its mark said `ownsShell`, set when an `endsOnClose` tile was popped
 * out): end the shell and drop its sidebar record, as closing the docked tile does. */
export function endPoppedShell(api: { shell_close(shell: string, engine: string): Promise<unknown> }, shell: string, engine: string): Promise<unknown> {
  useUserTerminals.getState().remove(engine, shell)
  return api.shell_close(shell, engine)
}

onLeafClosed((v) => {
  if (v.type !== tileType('view')) return
  const props = v.params?.props as Partial<ViewProps> | undefined
  const t = terminalOfPath(props?.path)
  if (!t) return
  const key = terminalKey(t)
  const kept = handedOff.delete(key)
  if (!endsShellOnClose(t.engine, t.shell, props)) return
  if (kept) return
  useUserTerminals.getState().remove(t.engine, t.shell)
  void endShell(t.engine, t.shell)
  return true
})
