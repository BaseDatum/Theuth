// Where a `show_pty` job, a `show_note` document (211 §3, §5) or a `show_file` file / `show_diff` diff (212 §4) lands:
// a tile beside its chat when that chat is on screen in a tiling layout; anywhere else nothing opens and the transcript
// card is the way in. `openTile` does the placement, the selected-pane takeover and the dedupe (the same job, document,
// file or diff again retargets its tile).

import { openDiffTile, openFileTile, openJobLogTile, openJobTerminalTile, openNoteTile, openWhiteboardTile, openWindowTile } from '@/components/tiles/open'
import type { WhiteboardViewOpened } from '@/components/whiteboard/wire'
import { queuePendingTileArrival } from '@/lib/cross-space'
import { tileable } from '@/lib/tiles'
import type { DiffSpec } from '@/rpc/bindings/method.artifact.input'

/** `PtyViewOpened`: job `job` beside `session`'s chat, labelled `title`: a PTY as its interactive terminal tile, a
 * background (`shell()`) job as its read-only live log tile. */
export function ptyViewOpened(
  e: { session: string; job: string; title: string; pty: boolean; engine?: string | null; owner_terminal?: boolean },
  visible: boolean,
): void {
  const open = () => {
    if (!tileable(e.session)) return
    const ref = { session: e.session, job: e.job }
    if (e.pty) openJobTerminalTile(e.session, ref, e.title, { engine: e.engine ?? undefined, ownerTerminal: e.owner_terminal })
    else openJobLogTile(e.session, ref, e.title)
  }
  if (!visible) {
    queuePendingTileArrival(e.session, `pty:${e.job}`, open, { title: e.title })
    return
  }
  open()
}

/** `NoteViewOpened`: document `doc`'s note tile beside `session`'s chat, scrolled to `block` when given. */
export function noteViewOpened(e: { session: string; doc: string; title: string; block?: string | null }, visible: boolean): void {
  const open = () => {
    if (!tileable(e.session)) return
    openNoteTile(e.session, { doc: e.doc, title: e.title, ...(e.block ? { block: e.block } : {}) })
  }
  if (!visible) {
    queuePendingTileArrival(e.session, `note:${e.doc}`, open, { title: e.title })
    return
  }
  open()
}

/**
 * `WhiteboardViewOpened` (218 §8.8): whiteboard `doc`'s tile beside `session`'s chat when that chat is on screen in a
 * tiling layout; from a chat on screen where no tile can open (a phone, no pane) the whiteboard's own page, bound to
 * `session`. When the chat is hidden / in another Space, queue the arrival and post a status-bar notice.
 */
export function whiteboardViewOpened(e: WhiteboardViewOpened, visible: boolean, go: (href: string) => void): void {
  const open = () => {
    if (tileable(e.session) && openWhiteboardTile(e.session, { doc: e.doc, title: e.title }) !== null) return
    go(`/whiteboards/${encodeURIComponent(e.doc)}?session=${encodeURIComponent(e.session)}`)
  }
  if (!visible) {
    queuePendingTileArrival(e.session, `whiteboard:${e.doc}`, open, { title: e.title, navigate: go })
    return
  }
  open()
}

/** `FileViewOpened` (212 §4): the file's tile beside `session`'s chat, keyed by the descriptor id, scrolled to `line`
 * and marking `line..end_line` when given (a null bound is left out). */
export function fileViewOpened(
  e: { session: string; id: string; path: string; title: string; lang: string; line?: number | null; end_line?: number | null },
  visible: boolean,
): void {
  const open = () => {
    if (!tileable(e.session)) return
    openFileTile(e.session, {
      session: e.session,
      path: e.path,
      id: e.id,
      title: e.title,
      lang: e.lang,
      ...(e.line != null ? { line: e.line } : {}),
      ...(e.end_line != null ? { end_line: e.end_line } : {}),
    })
  }
  if (!visible) {
    queuePendingTileArrival(e.session, `file:${e.id}`, open, { title: e.title })
    return
  }
  open()
}

/** `DiffViewOpened` (212 §4): the diff's tile beside `session`'s chat, keyed by the descriptor id; it fetches `spec`. */
export function diffViewOpened(e: { session: string; id: string; title: string; spec: DiffSpec }, visible: boolean): void {
  const open = () => {
    if (!tileable(e.session)) return
    openDiffTile(e.session, { session: e.session, id: e.id, title: e.title, spec: e.spec })
  }
  if (!visible) {
    queuePendingTileArrival(e.session, `diff:${e.id}`, open, { title: e.title })
    return
  }
  open()
}

/** `WindowViewOpened` (240 §4.1): a `show_window` live native window tile beside `session`'s chat when visible and
 * tileable; when hidden or in another Space, queue the arrival so it opens once that Space becomes visible. */
export function windowViewOpened(
  e: { session: string; window_id: string; title: string; app: string; engine?: string | null; interactive?: boolean },
  visible: boolean,
): void {
  const open = () => {
    if (!tileable(e.session)) return
    openWindowTile(e.session, {
      windowId: e.window_id,
      title: e.title,
      app: e.app,
      ...(e.engine ? { engine: e.engine } : {}),
      ...(e.interactive !== undefined ? { interactive: e.interactive } : {}),
    })
  }
  if (!visible) {
    const key = e.engine ? `window:${e.engine}:${e.window_id}` : `window:${e.window_id}`
    queuePendingTileArrival(e.session, key, open, { title: e.title || e.app })
    return
  }
  open()
}
