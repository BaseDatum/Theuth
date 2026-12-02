// Open a floating dock's session in chat without clobbering the host view (popout, tile pane, or full-page route).

import { emitTo } from '@tauri-apps/api/event'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { usePanes } from '@/lib/panes'
import { openPopout } from '@/lib/popout'
import { isTauri } from '@/lib/tauri'

/**
 * Open `session` from a floating composer dock without replacing the host view:
 * - In a popout window: navigate and focus the main window in Tauri (falling back to a chat popout window in browsers).
 * - In a Trellis tile pane: split/place the chat pane right beside the host tile and focus it.
 * - In a standalone full-page route: navigate to `/c/$session`.
 */
export async function openFloatingSession(
  session: string,
  opts: {
    popped: boolean
    inTile: boolean
    tileHost: string | null
    navigate(session: string): void
  },
): Promise<void> {
  if (opts.popped) {
    if (isTauri()) {
      try {
        await emitTo('main', 'navigate', `/c/${encodeURIComponent(session)}`)
        const main = await WebviewWindow.getByLabel('main')
        if (main) {
          await main.show()
          await main.setFocus()
          return
        }
      } catch {
        // Fall back to opening a chat popout window if main window IPC is unavailable.
      }
    }
    void openPopout({ kind: 'chat', session })
    return
  }

  if (opts.inTile) {
    const panes = usePanes.getState()
    if (panes.ws) {
      const anchor =
        (opts.tileHost && panes.leaves.includes(opts.tileHost) ? opts.tileHost : null) ??
        (panes.selected && panes.leaves.includes(panes.selected) ? panes.selected : null) ??
        panes.focused ??
        panes.leaves[0] ??
        null
      if (!panes.leaves.includes(session) && anchor) {
        panes.place(anchor, session, 'right')
      }
      opts.navigate(session)
      return
    }
  }

  opts.navigate(session)
}
