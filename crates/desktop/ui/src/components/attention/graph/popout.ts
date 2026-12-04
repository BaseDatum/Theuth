// The Inbox's agent graph in its own window: a page window on `/agent-graph`. While that window is open the graph leaves
// the Inbox; closing it brings the graph back. The window marks itself in localStorage (every window of the origin sees
// the `storage` event); the desktop shell's `popout-closed` clears a mark a window could not (a crash, a force quit).
import { useEffect, useState } from 'react'
import { openPopout, popoutLabel, popoutOpen, type PopoutTarget } from '@/lib/popout'
import { isTauri, onPopoutClosed } from '@/lib/tauri'

export const GRAPH_WINDOW: PopoutTarget = { kind: 'page', path: '/agent-graph' }
/** localStorage key present while the graph window is open. */
export const GRAPH_WINDOW_KEY = 'attention-graph-window'

const store = (): Storage | undefined => (typeof localStorage === 'undefined' ? undefined : localStorage)
const marked = (): boolean => store()?.getItem(GRAPH_WINDOW_KEY) === '1'
const listeners = new Set<() => void>()
const notify = () => listeners.forEach((l) => l())

export function markGraphWindow(open: boolean): void {
  const s = store()
  if (!s) return
  if (open) s.setItem(GRAPH_WINDOW_KEY, '1')
  else s.removeItem(GRAPH_WINDOW_KEY)
  notify()
}

/** Open the graph's window; the Inbox drops its graph at once (the window confirms the mark when it mounts). */
export async function popOutGraph(): Promise<void> {
  markGraphWindow(true)
  try {
    await openPopout(GRAPH_WINDOW)
  } catch (e) {
    markGraphWindow(false)
    throw e
  }
}

/** Whether the graph is in its own window right now (the Inbox hides its graph while it is). */
export function useGraphPoppedOut(): boolean {
  const [popped, setPopped] = useState(marked)
  useEffect(() => {
    const sync = () => setPopped(marked())
    const onStorage = (e: StorageEvent) => {
      if (e.key === GRAPH_WINDOW_KEY || e.key === null) sync()
    }
    listeners.add(sync)
    window.addEventListener('storage', onStorage)
    const label = popoutLabel(GRAPH_WINDOW)
    const off = onPopoutClosed((closed) => {
      if (closed === label) markGraphWindow(false)
    })
    // A mark left behind by a window that died without its pagehide: the shell knows whether the window is there.
    if (marked() && isTauri()) void popoutOpen(GRAPH_WINDOW).then((open) => !open && markGraphWindow(false))
    sync()
    return () => {
      listeners.delete(sync)
      window.removeEventListener('storage', onStorage)
      void off.then((f) => f())
    }
  }, [])
  return popped
}

/** In the graph's own window: hold the mark while mounted, drop it when the window goes away. */
export function useGraphWindowMark(): void {
  useEffect(() => {
    markGraphWindow(true)
    const drop = () => markGraphWindow(false)
    window.addEventListener('pagehide', drop)
    return () => {
      window.removeEventListener('pagehide', drop)
      drop()
    }
  }, [])
}
