import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { useEffect } from 'react'
import { messagingSearch, type MessagingSearch, useMessagingSheet, withoutMessaging } from '@/components/chat/messaging-sheet'
import { PANE_ICONS, PANE_KINDS, renderPaneLeaf } from '@/components/chat/pane-leaf'
import { Panes } from '@/components/chat/Panes'
import { SearchSession } from '@/components/chat/SearchSession'
import { useRoutedPane } from '@/lib/panes'

/** `seq`: a search hit's stored message seq (49 §7); anything but a safe non-negative integer is dropped.
 * `cell` (171 §14.3): `theuth://c/<session>?cell=<name|ordinal>` — the cell to scroll to and focus.
 * `messaging=1` (188): open this chat's Messaging… sheet; `peer` also focuses that pending peer request (a message id). */
type Search = { seq?: number; cell?: string } & MessagingSearch

export const Route = createFileRoute('/c/$session')({
  validateSearch: (s: Record<string, unknown>): Search => ({
    ...(typeof s.seq === 'number' && Number.isSafeInteger(s.seq) && s.seq >= 0 ? { seq: s.seq } : {}),
    ...((typeof s.cell === 'string' || typeof s.cell === 'number') && /^[a-z0-9-]{1,48}$/.test(String(s.cell)) ? { cell: String(s.cell) } : {}),
    ...messagingSearch(s),
  }),
  component: SessionRoute,
})

/** One chat. With a validated `seq` the route is the read-only Earlier messages inspection ending at that message (49 §7),
 * keyed so another target remounts it; otherwise the live chat, tiled with any other panes the user split off. The live
 * tree is not mounted under `seq`, so nothing loads or appends to the canonical tail behind the preview. */
function SessionRoute() {
  const { session } = Route.useParams()
  const { seq, cell, messaging, peer } = Route.useSearch()
  const navigate = useNavigate()
  // The URL names the focused pane: a sidebar click lands in it, a pane press moves the URL to it.
  useRoutedPane(session)
  useEffect(() => (cell === undefined ? undefined : scrollToCell(cell)), [session, cell])
  // 188: open the chat's Messaging… sheet once, then drop the params so a reload does not reopen it.
  useEffect(() => {
    if (messaging !== '1') return
    useMessagingSheet.getState().show(session, peer)
    void navigate({ to: '/c/$session', params: { session }, search: withoutMessaging, replace: true })
  }, [session, messaging, peer, navigate])
  if (seq !== undefined) return <SearchSession key={`${session}:${seq}`} session={session} seq={seq} />
  // A draft leaf (a dropped New chat) has no session yet; it renders the `/` body until its first send.
  return <Panes session={session} kinds={PANE_KINDS} icons={PANE_ICONS} render={renderPaneLeaf} />
}

/** 171 §14.3: scroll to and focus the newest cell named `cell` (or with that ordinal) once the transcript has mounted it; gives up after 10 s. */
function scrollToCell(cell: string): () => void {
  const find = () => {
    const all = [...document.querySelectorAll<HTMLElement>(/^\d+$/.test(cell) ? `[data-cell-ordinal="${cell}"]` : `[data-cell-name="${cell}"]`)]
    const el = all.at(-1)
    if (!el) return false
    el.scrollIntoView({ block: 'center' })
    ;(el.querySelector<HTMLElement>('.cm-content') ?? el).focus({ preventScroll: true })
    return true
  }
  if (find()) return () => undefined
  const watch = new MutationObserver(() => find() && stop())
  const timer = setTimeout(() => stop(), 10_000)
  const stop = () => {
    watch.disconnect()
    clearTimeout(timer)
  }
  watch.observe(document.body, { childList: true, subtree: true })
  return stop
}
